//! Exact release identities occupy their own namespace. A JAR mod ID, filename,
//! title or truncated enrichment graph can never satisfy a platform project pin.
#[cfg(test)]
mod tests;
use super::*;
use crate::mod_platform::{verified_file_facts, DependencyKind, PlatformDependency};

#[derive(Debug, Clone)]
pub struct Release {
    provider: String,
    project: String,
    version: String,
    verified: bool,
    dependencies: Option<Vec<PlatformDependency>>,
}
impl Release {
    pub fn candidate(
        provider: &str,
        project: &str,
        version: &str,
        dependencies: Option<Vec<PlatformDependency>>,
    ) -> Result<Self, String> {
        let provider = match provider {
            "mr" => "modrinth",
            "cf" => "curseforge",
            _ => return Err("未知候选平台".into()),
        };
        Ok(Self {
            provider: provider.into(),
            project: project.into(),
            version: version.into(),
            verified: true,
            dependencies,
        })
    }
    pub(super) fn pin(&self) -> String {
        format!("{}:{}@{}", self.provider, self.project, self.version)
    }
}

pub(super) fn installed(row: &CachedFile) -> Vec<Release> {
    // Keep unverified matches only as hints for an explicit uncertainty. They
    // must not become providers or authoritative empty dependency lists.
    let mut releases: Vec<_> = row
        .enrichment
        .file_metadata
        .iter()
        .map(|m| {
            let version = match m.provider {
                crate::mod_enrichment::Provider::Modrinth => &m.version_id,
                crate::mod_enrichment::Provider::CurseForge => &m.file_id,
            };
            Release {
                provider: m.provider.as_str().into(),
                project: m.project_id.clone(),
                version: version.clone().unwrap_or_default(),
                verified: verified_file_facts(m, &row.hashes.sha1, &row.hashes.sha512, row.size)
                    .is_some(),
                dependencies: m.exact_file.as_ref().and_then(|f| f.dependencies.clone()),
            }
        })
        .collect();
    // Old snapshots may only have display associations. Do not grant these an
    // identity or silently treat their missing dependency lists as empty.
    for a in &row.enrichment.platforms {
        if !releases
            .iter()
            .any(|r| r.provider == a.provider && r.project == a.project_id)
        {
            releases.push(Release {
                provider: a.provider.clone(),
                project: a.project_id.clone(),
                version: a
                    .version_id
                    .as_ref()
                    .or(a.file_id.as_ref())
                    .cloned()
                    .unwrap_or_default(),
                verified: false,
                dependencies: None,
            });
        }
    }
    if releases.is_empty() {
        if let Some(name) = &row.enrichment.provider {
            releases.push(Release {
                provider: name.clone(),
                project: row.enrichment.provider_mod_id.clone().unwrap_or_default(),
                version: row.enrichment.provider_file_id.clone().unwrap_or_default(),
                verified: false,
                dependencies: None,
            });
        }
    }
    releases.sort_by_key(|r| if r.provider == "modrinth" { 0 } else { 1 });
    releases
}

pub(super) fn inspect(
    inv: &Inventory<'_>,
    edits: &[Edit],
    out: &mut Snapshot,
) -> Result<(), String> {
    let mut projects: BTreeMap<(&str, &str), Vec<Provider>> = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut known = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut active = 0;
    for (&file, jar) in inv.iter().filter(|(_, j)| j.enabled) {
        active += 1;
        for r in jar.releases.iter().filter(|r| r.verified) {
            known.entry(&r.provider).or_default().insert(file);
            let p = Provider {
                file: file.into(),
                sha512: jar.sha.into(),
                version: Some(r.version.clone()),
            };
            projects
                .entry((&r.provider, &r.project))
                .or_default()
                .push(p.clone());
            versions
                .entry((r.provider.as_str(), r.version.as_str()))
                .or_insert_with(Vec::new)
                .push(p);
        }
    }
    let edited: BTreeSet<_> = edits.iter().map(|e| e.file.as_str()).collect();
    let mut work = 0usize;
    let mut charge = |n: usize| {
        work = work.saturating_add(n);
        if work > GRAPH_BUDGET {
            Err("平台依赖分析超出预算，不能确认完整影响".to_string())
        } else {
            Ok(())
        }
    };
    // For an installed release whose declarations can't be verified, we cannot
    // rule out a reverse constraint on the changed files. Pin this uncertainty
    // to the actual edit(s), even if both JARs have no local dependencies.
    let mut edit_pins: Vec<_> = edits
        .iter()
        .filter(|e| e.enabled)
        .map(|e| Provider {
            file: e.file.clone(),
            sha512: e.sha512.clone(),
            version: e.releases.first().map(Release::pin),
        })
        .collect();
    edit_pins.sort();
    for (&file, jar) in inv {
        if !jar.enabled && !edited.contains(file) {
            continue;
        }
        // Same field-by-field precedence as mod_platform::decide. A verified
        // CF declaration can fill a missing MR field; never trust aliases across providers.
        let source = jar
            .releases
            .iter()
            .find(|r| r.verified && r.dependencies.is_some())
            .or_else(|| jar.releases.iter().find(|r| r.dependencies.is_some()))
            .or_else(|| jar.releases.first());
        let pin = source.map(Release::pin).unwrap_or_default();
        let fingerprint = format!("{}:{pin}", jar.sha);
        let own_edit = edited.contains(file);
        let uncertainty_pins = if own_edit {
            &[][..]
        } else {
            edit_pins.as_slice()
        };
        if !source.is_some_and(|r| r.verified && r.dependencies.is_some()) {
            charge(1 + uncertainty_pins.len())?;
            out.issue(
                file,
                &fingerprint,
                "platform_declarations_unknown",
                &pin,
                "",
                uncertainty_pins,
                "无法核实此平台版本的依赖声明",
            );
        }
        let Some(source) = source.filter(|r| r.verified) else { continue };
        for dep in source.dependencies.iter().flatten() {
            charge(1)?;
            let project = dep.project_id.as_deref();
            let version = dep.version_id.as_deref();
            let target = format!("{}:{}", source.provider, project.unwrap_or("版本"));
            let range = version.unwrap_or("*");
            let kind = match dep.kind {
                DependencyKind::Required => "required",
                DependencyKind::Optional => "optional",
                DependencyKind::Incompatible => "incompatible",
                DependencyKind::Embedded => "embedded",
                DependencyKind::Tool => "tool",
                DependencyKind::Include => "include",
                DependencyKind::Unknown => "unknown",
            };
            if kind == "unknown" || (project.is_none() && version.is_none()) {
                charge(uncertainty_pins.len())?;
                out.issue(
                    file,
                    &fingerprint,
                    "platform_relation_unknown",
                    &target,
                    &format!("{kind} {range}"),
                    uncertainty_pins,
                    "无法核实平台关系",
                );
                continue;
            }
            let by_project = project.and_then(|p| projects.get(&(source.provider.as_str(), p)));
            let by_version = version.and_then(|v| versions.get(&(source.provider.as_str(), v)));
            let providers = if project.is_some() {
                by_project
            } else {
                by_version
            }
            .map(Vec::as_slice)
            .unwrap_or_default();
            charge(providers.len() + by_version.map_or(0, Vec::len))?;
            let matches = providers
                .iter()
                .filter(|p| version.is_none() || p.version.as_deref() == version)
                .count();
            if project.is_some() {
                charge(
                    by_version
                        .map_or(0, Vec::len)
                        .saturating_mul(providers.len()),
                )?;
            }
            let conflicting_pin = project.is_some()
                && by_version.is_some_and(|ps| ps.iter().any(|p| !providers.contains(p)));
            let unidentified =
                known.get(source.provider.as_str()).map_or(0, BTreeSet::len) < active;
            let reason = if !jar.enabled {
                Some((
                    "platform_inactive_relation",
                    "停用文件的平台关系未在启用清单中验证",
                ))
            } else if conflicting_pin {
                Some(("platform_relation_unknown", "平台项目和版本标识归属冲突"))
            } else if kind == "required" && providers.len() > 1 {
                Some(("platform_ambiguous", "多个文件对应所需平台项目"))
            } else if kind == "required" && matches == 0 {
                if !providers.is_empty() {
                    Some(("platform_version_mismatch", "已启用项目不满足平台指定版本"))
                } else if unidentified {
                    Some((
                        "platform_required_unknown",
                        "缺少精确身份，无法验证平台依赖",
                    ))
                } else {
                    Some(("platform_missing_required", "未启用所需平台版本"))
                }
            } else if kind == "incompatible" && matches > 0 {
                Some(("platform_incompatible", "平台声明与已启用文件不兼容"))
            } else if kind == "incompatible" && unidentified {
                Some((
                    "platform_incompatible_unknown",
                    "部分启用文件的平台身份未知，无法排除冲突",
                ))
            } else {
                None
            };
            if let Some((code, label)) = reason {
                // When the edited release has no verified identity in the source's
                // namespace, an already-unresolved edge could be affected. Don't
                // discard that reverse uncertainty as unchanged baseline noise.
                let mut binding = fingerprint.clone();
                if !own_edit
                    && matches!(
                        code,
                        "platform_required_unknown" | "platform_incompatible_unknown"
                    )
                {
                    charge(edit_pins.len())?;
                    let uncertain: Vec<_> = edit_pins
                        .iter()
                        .filter(|p| {
                            !inv[p.file.as_str()]
                                .releases
                                .iter()
                                .any(|r| r.verified && r.provider == source.provider)
                        })
                        .collect();
                    if !uncertain.is_empty() {
                        binding = serde_json::to_string(&(&binding, uncertain))
                            .expect("serialize release pins");
                    }
                }
                out.issue(file, &binding, code, &target, range, providers, label);
            }
            // An exact embedded declaration describes bundled content, not a
            // missing external project. Keep separately installed copies visible.
            // Never infer platform pins from a JAR alias or project label.
            let self_satisfied = matches!(providers, [p] if p.file == file)
                && match kind {
                    "required" | "optional" | "embedded" | "include" | "tool" => matches == 1,
                    "incompatible" => matches == 0,
                    _ => false,
                };
            let internal = reason.is_none()
                && (self_satisfied || (kind == "embedded" && providers.is_empty()));
            out.relation(
                internal,
                Relation {
                    file: file.into(),
                    dependency: target,
                    range: range.into(),
                    kind: kind.into(),
                    providers: providers.to_vec(),
                },
            );
        }
    }
    Ok(())
}
