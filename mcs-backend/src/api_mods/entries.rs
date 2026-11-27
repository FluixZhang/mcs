use super::*;

pub(super) fn apply_hints_to_records(
    records: &mut [ModRecord],
    hints: Option<&crate::installer::staging::ModProviderHints>,
) {
    let Some(hints) = hints else { return };
    for rec in records.iter_mut() {
        for hint in hints.lookup_all(&rec.hashes.sha1, &rec.hashes.sha512) {
            if !rec.enrichment.platforms.iter().any(|p| p.provider.eq_ignore_ascii_case(&hint.provider) && p.project_id == hint.project_id) {
                let provider = hint.provider.to_ascii_lowercase();
                rec.enrichment.platforms.push(PlatformAssociation {
                    provider: provider.clone(),
                    project_id: hint.project_id.clone(),
                    file_id: Some(hint.file_id.clone()),
                    version_id: hint.version_id.clone(),
                    url: None,
                });
                if rec.enrichment.preferred_provider.is_none() {
                    rec.enrichment.preferred_provider = Some(provider.clone());
                }
                if rec.enrichment.provider.is_none() {
                    rec.enrichment.provider = Some(provider);
                }
                if rec.enrichment.provider_mod_id.is_none() {
                    rec.enrichment.provider_mod_id = Some(hint.project_id.clone());
                }
                if rec.enrichment.provider_file_id.is_none() {
                    rec.enrichment.provider_file_id = Some(hint.file_id.clone());
                }
            }
        }
    }
}

pub(super) fn cached_to_records(
    ctx: &ModsContext,
    cached: Vec<CachedFile>,
    hints: Option<&crate::installer::staging::ModProviderHints>,
) -> Vec<ModRecord> {
    let mods_dir = ctx.mods_dir();
    let mut records: Vec<ModRecord> = cached
        .into_iter()
        .map(|item| {
            let state = split_state(&item.file)
                .map(|(_, s)| s)
                .unwrap_or(if item.enabled {
                    FileState::Enabled
                } else if item.platform {
                    FileState::DisabledPlatform
                } else {
                    FileState::DisabledUser
                });
            let path = mods_dir.join(&item.file);
            ModRecord {
                file: item.file,
                enabled_name: item.enabled_name,
                state,
                path,
                size: item.size,
                modified_ms: item.mtime_ns / 1_000_000,
                hashes: item.hashes,
                metadata: item.metadata,
                provided: item.provided,
                enrichment: item.enrichment,
            }
        })
        .collect();
    apply_hints_to_records(&mut records, hints);
    records.sort_by(|a, b| {
        let name_a = a
            .enrichment
            .title
            .clone()
            .or_else(|| a.metadata.name.clone())
            .or_else(|| modmeta::jar_stem(&a.path))
            .unwrap_or_default()
            .to_lowercase();
        let name_b = b
            .enrichment
            .title
            .clone()
            .or_else(|| b.metadata.name.clone())
            .or_else(|| modmeta::jar_stem(&b.path))
            .unwrap_or_default()
            .to_lowercase();
        name_a.cmp(&name_b).then_with(|| a.file.cmp(&b.file))
    });
    records
}

#[derive(Clone)]
pub(super) struct PlatformProvider {
    pub(super) file: String,
    pub(super) enabled: bool,
    pub(super) version: Option<String>,
    pub(super) project: String,
}
#[derive(Default)]
pub(super) struct PlatformInventory {
    pub(super) projects: HashMap<String, Vec<PlatformProvider>>,
    pub(super) versions: HashMap<String, Vec<PlatformProvider>>,
    pub(super) complete: bool,
}
fn platform_inventory(records: &[ModRecord]) -> PlatformInventory {
    let mut out = PlatformInventory { complete: true, ..Default::default() };
    for record in records.iter().filter(|r| r.enabled_name != BRIDGE_COMPANION) {
        let mut identified = false;
        for matched in record.enrichment.file_metadata.iter().filter(|m| m.provider == EnrichProvider::Modrinth) {
            if crate::mod_platform::verified_file_facts(matched, &record.hashes.sha1, &record.hashes.sha512, record.size).is_none() { continue }
            identified = true;
            let item = PlatformProvider { file: record.file.clone(), project: matched.project_id.clone(), enabled: record.state.enabled(), version: matched.version_id.clone() };
            out.projects.entry(matched.project_id.clone()).or_default().push(item.clone());
            if let Some(version) = &item.version { out.versions.entry(version.clone()).or_default().push(item); }
        }
        // Neither CF nor a Jar descriptor identifies a Modrinth project.
        out.complete &= identified;
    }
    out
}
pub(super) fn platform_dependencies(assessment: &crate::mod_platform::EffectiveMetadata, inventory: &PlatformInventory, source_enabled: bool) -> Vec<DependencyEntry> {
    use crate::mod_platform::DependencyKind::*;
    assessment.platform.dependencies.iter().map(|dep| {
        let candidates = if let Some(version) = &dep.version_id { inventory.versions.get(version) }
            else { dep.project_id.as_ref().and_then(|id| inventory.projects.get(id)) };
        fn choose(items: Option<&Vec<PlatformProvider>>) -> Option<&PlatformProvider> { items.and_then(|items| items.iter().find(|p| p.enabled).or_else(|| items.first())) }
        let exact = if dep.kind == Incompatible {
            // Only active files matching *both* declared identifiers conflict.
            candidates.into_iter().flatten().find(|p| p.enabled && dep.project_id.as_ref().is_none_or(|id| id == &p.project))
        } else { choose(candidates) };
        let project_candidates = dep.project_id.as_ref().and_then(|id| inventory.projects.get(id));
        let project = choose(project_candidates);
        let mut active = candidates.into_iter().chain(project_candidates).flatten().filter(|p| p.enabled).map(|p| &p.file);
        let ambiguous = dep.kind != Incompatible && active.next().is_some_and(|first| active.any(|file| file != first));
        let project_conflict = exact.is_some_and(|p| dep.project_id.as_ref().is_some_and(|id| *id != p.project));
        let wrong_version = dep.version_id.is_some() && exact.is_none() && project.is_some();
        let found = exact.or(project.filter(|_| wrong_version && dep.kind != Incompatible)).filter(|_| !ambiguous);
        let optional = matches!(dep.kind, Optional | Embedded | Tool | Include);
        let (status, status_label, satisfied) = if dep.kind == Incompatible {
                if !source_enabled { ("no_problem", "声明冲突的模组已停用", true) }
                else if exact.is_some() { ("conflict", "已启用声明中列出的冲突模组", false) }
                else { ("no_problem", "未检测到已启用的冲突目标", true) }
            } else if project_conflict || dep.kind == Unknown || assessment.dependency_source == "conflict" { ("unknown", "平台关系不确定", false) }
            else if ambiguous { ("ambiguous_provider", "多个文件提供此模组", false) }
            else if wrong_version { ("release_id_mismatch", "本地文件对应的是另一个发布版本", false) }
            else if let Some(item) = found {
                if item.enabled { ("satisfied", if dep.version_id.is_some() { "已安装指定版本" } else { "已安装；未指定版本" }, true) } else if optional { ("no_problem", "可选提供者已禁用", false) } else { ("disabled", "平台依赖已禁用", false) }
            } else if optional { ("no_problem", if dep.kind == Embedded { "平台声明嵌入依赖" } else { "非必需平台关系" }, false) }
            else if assessment.platform.dependencies_complete && inventory.complete { ("missing", "未匹配到声明的依赖", false) }
            else { ("unknown", "未找到已验证提供者（可能嵌入或信息不全）", false) };
        DependencyEntry { mod_id: format!("{}:{}{}", dep.provider, dep.project_id.as_deref().unwrap_or("version"), dep.version_id.as_ref().map(|id| format!("@{id}")).unwrap_or_default()),
            kind: if dep.kind == Incompatible { "breaks" } else if optional { "recommends" } else { "depends" }, satisfied, version_range: None,
            satisfied_by: found.filter(|p| dep.kind != Incompatible && p.enabled && satisfied).map(|p| p.file.clone()), status, status_label,
            provider_file: found.map(|p| p.file.clone()), provider_version: found.and_then(|p| p.version.clone()), provider_enabled: found.map(|p| p.enabled) }
    }).collect()
}

pub(super) fn build_entries(ctx: &ModsContext, records: &[ModRecord], state: &ModsStateFile) -> BuiltEntries {
    let platform_inventory = platform_inventory(records);

    // First file wins as the canonical owner of a duplicated mod id.
    let mut canonical: HashMap<String, String> = HashMap::new();


    let mut entries = Vec::with_capacity(records.len());
    let mut counts = Counts {
        total: records.len(),
        ..Counts::default()
    };

    let inventory: Vec<_> = records.iter().map(|record| crate::mod_platform::InventoryFile {
        file: &record.file, sha1: &record.hashes.sha1, sha512: &record.hashes.sha512, size: record.size,
        metadata: &record.metadata, provided: &record.provided, matches: record.enrichment.file_metadata.iter().collect(), enabled: record.state.enabled(),
    }).collect();
    let assessments = crate::mod_platform::assess_inventory(&inventory, &ctx.mc_version, ctx.loader, ctx.loader_version.as_deref());
    for (record, assessment) in records.iter().zip(assessments) {
        let enabled = record.state.enabled();
        let is_bridge = record.enabled_name == BRIDGE_COMPANION;

        let matches: Vec<_> = record.enrichment.file_metadata.iter().collect();
        // Preserve the legacy permissive bool; nullable assessment carries uncertainty.
        let compatible = assessment.compatible != Some(false);
        let incompatible_reason = assessment.incompatible_reason.clone();

        // Disable reason/by: persisted record wins, else derive from suffix.
        let (disabled_by, disabled_reason, disabled_detail, disabled_at_ms) = if enabled {
            (None, None, None, None)
        } else {
            let record_state = state.get(&record.file);
            let by = record_state
                .map(|record| record.by.as_str())
                .unwrap_or(if record.state.platform() {
                    "platform"
                } else {
                    "user"
                });
            let reason = record_state
                .map(|record| record.reason.as_str())
                .unwrap_or(if record.state.platform() {
                    "platform"
                } else {
                    "user"
                });
            let detail = record_state.and_then(|record| record.detail.clone());
            let at_ms = record_state.and_then(|record| record.at_ms);
            (non_empty_static(by), non_empty_static(reason), detail, at_ms)
        };
        let disabled_reason_label = disabled_reason.and_then(disabled_reason_label);

        let dependencies = platform_dependencies(&assessment, &platform_inventory, enabled);
        let dependency_graphs = matches.iter().filter(|m| m.provider == EnrichProvider::Modrinth && crate::mod_platform::verified_file_facts(m, &record.hashes.sha1, &record.hashes.sha512, record.size).is_some()).filter_map(|m| m.dependency_graph.clone()).collect();
        // One mod is counted once per problem class, however many edges it has.
        let has_status = |status: &str| dependencies.iter().any(|dep| dep.status == status);

        let mod_id_key = record.metadata.mod_id.as_ref().map(|id| id.to_lowercase());
        let duplicate_of = match &mod_id_key {
            Some(key) => {
                if let Some(first) = canonical.get(key) {
                    Some(first.clone())
                } else {
                    canonical.insert(key.clone(), record.file.clone());
                    None
                }
            }
            None => None,
        };

        let duplicate = duplicate_of.is_some();
        let unparsed = record.metadata.parse_error.is_some();

        if enabled {
            counts.enabled += 1;
        }
        if !enabled {
            if disabled_by == Some("platform") {
                counts.disabled_platform += 1;
            } else {
                counts.disabled_user += 1;
            }
        }
        if !compatible {
            counts.incompatible += 1;
        }
        // Dependency-problem classes are server diagnostics: only an ENABLED
        // requester can actually load and hit them, so a disabled requester's
        // edges are still detailed per-mod but never inflate the counts.
        if enabled {
            // Genuinely missing providers only; disabled/mismatched/conflicting
            // edges are counted in their own classes so a wrong count can never
            // masquerade as a missing mod.
            if has_status("missing") {
                counts.missing_deps += 1;
            }
            if has_status("disabled") {
                counts.disabled_deps += 1;
            }
            if has_status("version_mismatch") {
                counts.version_mismatch_deps += 1;
            }
            if has_status("conflict") {
                counts.conflicts += 1;
            }
        }
        if duplicate {
            counts.duplicate += 1;
        }
        if unparsed {
            counts.unparsed += 1;
        }

        let source = if is_bridge {
            "platform"
        } else if ctx.has_pack_provenance {
            "pack"
        } else {
            "manual"
        };

        let enrich = &record.enrichment;
        let icon_url = enrich.icon_asset_key.as_deref().map(icon_route);

        let entry = ModEntry {
            file: record.file.clone(),
            path: format!("mods/{}", record.file),
            size: record.size,
            modified_ms: record.modified_ms,
            sha256: record.hashes.sha256.clone(),
            hashes: record.hashes.clone(),
            enabled,
            disabled_reason,
            disabled_reason_label,
            disabled_by,
            disabled_detail,
            disabled_at_ms,
            mod_id: record.metadata.mod_id.clone(),
            name: record
                .metadata
                .name
                .clone()
                .or_else(|| modmeta::jar_stem(&record.path)),
            version: record.metadata.version.clone(),
            authors: record.metadata.authors.clone(),
            description: record.metadata.description.clone(),
            environment: assessment.environment.map(environment_str),
            source,
            pack_project_id: None,
            pack_file_id: None,
            dependencies,
            mc_range: record.metadata.mc_range.clone(),
            loader_range: record.metadata.loader_range.clone(),
            compatible,
            incompatible_reason,
            metadata_assessment: assessment,
            dependency_graphs,
            duplicate_of,
            parse_error: record.metadata.parse_error.clone(),
            is_bridge,
            // The bridge companion is read-only here; controls are locked while
            // the instance is live or mid-transition (or awaiting recovery).
            deletable: ctx.writable() && !is_bridge,
            toggleable: ctx.writable() && !is_bridge,
            platforms: enrich.platforms.clone(),
            preferred_provider: enrich.preferred_provider.clone(),
            icon_url,
            provider: enrich.provider.clone(),
            provider_mod_id: enrich.provider_mod_id.clone(),
            provider_file_id: enrich.provider_file_id.clone(),
            provider_url: enrich.provider_url.clone(),
            provider_title: enrich.title.clone(),
            provider_author: enrich.author.clone(),
            provider_summary: enrich.summary.clone(),
            downloads: enrich.downloads,
            categories: enrich.categories.clone(),
            provider_updated_ms: enrich.updated_ms,
            provider_checked_ms: enrich.checked_ms,
        };
        entries.push(entry);
    }

    BuiltEntries { entries, counts }
}

fn environment_str(environment: ModEnvironment) -> &'static str {
    match environment {
        ModEnvironment::Client => "client",
        ModEnvironment::Server => "server",
        ModEnvironment::Both => "both",
    }
}

fn non_empty_static(value: &str) -> Option<&'static str> {
    match value {
        "platform" => Some("platform"),
        "user" => Some("user"),
        "client_only" => Some("client_only"),
        "missing_dependency" => Some("missing_dependency"),
        "incompatible" => Some("incompatible"),
        _ => None,
    }
}

pub(super) fn disabled_reason_label(reason: &'static str) -> Option<&'static str> {
    match reason {
        "platform" => Some("平台禁用（历史原因未记录）"),
        "client_only" => Some("客户端专属模组"),
        "missing_dependency" => Some("缺少前置依赖"),
        "incompatible" => Some("与当前版本不兼容"),
        "user" => Some("用户手动禁用"),
        _ => None,
    }
}
