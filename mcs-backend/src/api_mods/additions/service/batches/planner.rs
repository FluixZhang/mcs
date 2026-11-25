//! Bounded metadata-only closure planner. Deliberately has no ArtifactFetcher,
//! staging, CAS, filesystem inspection, or publication dependency.
use super::{candidate::Candidate, types::*};
use crate::{api_mods::additions::{resolver::parse_dependency, types::{secure_random_token, MAX_PLAN_ITEMS, MAX_PLAN_TOTAL_BYTES}},
    catalog::Catalog, mod_scanner::CachedFile, modpack::ModLoaderType};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Reference { pub relation: String, pub project: Option<String>, pub version: Option<String> }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Node {
    pub item: SelectionItem,
    pub optional_candidate: bool,
    #[serde(default)]
    pub optional_offered: bool,
    pub candidate: Option<Candidate>,
    pub references: Vec<Reference>,
    #[serde(default)]
    pub source_risks: Vec<IssueView>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Graph {
    pub platform: Platform,
    pub nodes: Vec<Node>,
    pub issues: Vec<IssueView>,
    pub complete: bool,
}
pub(super) const NO_COMPATIBLE_DEPENDENCY: &str = "没有可确认兼容的依赖版本";
impl Node {
    fn new(project: Option<String>, version: Option<String>, role: Role) -> Self {
        Self { item: SelectionItem {
            item_id: secure_random_token(), identity: None, project_id: project, declared_version_id: version,
            name: None, role, selected: false, user_selected: false, locked: role != Role::Optional, locked_by: vec![],
            metadata_state: MetadataState::Unresolved, installed_state: InstalledState::Unknown,
            satisfied_by: None, needs_acquisition: None, file_id: None,
        }, optional_candidate: role == Role::Optional, optional_offered: role == Role::Optional, candidate: None, references: vec![], source_risks: vec![] }
    }
}
impl Graph {
    /// Deterministic display fallback, including for graphs saved before labels existed.
    /// Never resolve a version, mark the dependency installed, or expand its closure here.
    pub fn fill_publisher_names(&mut self) {
        for node in &mut self.nodes {
            if node.item.name.is_none() {
                node.item.name = node.item.project_id.as_deref()
                    .and_then(|p| crate::mod_enrichment::publisher_project(self.platform.name(), p))
                    .map(|(_, title)| title.to_owned());
            }
        }
    }
    pub fn items(&self) -> Vec<SelectionItem> {
        self.nodes.iter().filter(|n| n.item.role == Role::Root || n.item.selected || n.optional_offered || n.item.user_selected)
            .map(|n| n.item.clone()).collect()
    }
    fn installed_version(&self, project: &str, records: &[CachedFile], work: &mut usize) -> Result<Option<String>, String> {
        let mut choices = BTreeSet::new();
        let mut has_disabled = false;
        for record in records {
            *work += 1; if *work > 131072 { return Err("本地身份匹配超过检查预算".into()); }
            for association in &record.enrichment.file_metadata {
                *work += 1; if *work > 131072 { return Err("本地身份匹配超过检查预算".into()); }
                if association.provider.as_str() != self.platform.name() || association.project_id != project { continue; }
                if !crate::mod_enrichment::ProjectName::valid_root(association)
                    || crate::mod_platform::verified_file_facts(association, &record.hashes.sha1, &record.hashes.sha512, record.size).is_none() { continue; }
                if !record.enabled { has_disabled = true; continue; }
                let version = if self.platform == Platform::Modrinth { &association.version_id } else { &association.file_id };
                choices.insert((record.file.clone(), version.clone().ok_or("已安装项目缺少精确版本")?));
            }
        }
        if choices.is_empty() && has_disabled { return Err("已有关联项目处于禁用状态，不能隐式启用".into()); }
        if choices.len() > 1 { return Err("关联项目对应多个已安装文件或版本，身份存在歧义".into()); }
        Ok(choices.pop_first().map(|(_, version)| version))
    }
    pub fn new(request: &CreateBatchRequest) -> Result<Self, String> {
        for id in [&request.project_id, &request.version_id] {
            crate::catalog::query::id(request.provider.catalog(), id).map_err(|_| "不是规范的平台项目/版本 ID")?;
        }
        Ok(Self { platform: request.provider,
            nodes: vec![Node::new(Some(request.project_id.clone()), Some(request.version_id.clone()), Role::Root)],
            issues: vec![], complete: false })
    }
    pub fn validate_intent(&self, ids: &[String]) -> Result<(), String> {
        if ids.len() > 128 { return Err("可选项数量超过限制".into()); }
        let mut unique = BTreeSet::new();
        for id in ids {
            if !unique.insert(id) || !self.nodes.iter().skip(1).any(|n| n.item.item_id == *id && n.optional_candidate) {
                return Err("选择包含不属于本批次的可选项或重复项".into());
            }
        }
        Ok(())
    }
    fn reference_node(&mut self, reference: &Reference) -> Result<usize, String> {
        if let Some(index) = self.nodes.iter().position(|n| {
            reference.project.as_ref().is_some_and(|p| n.item.project_id.as_ref() == Some(p))
                || reference.version.as_ref().is_some_and(|v| n.item.identity.as_ref().is_some_and(|i| &i.version_id == v)
                    || n.item.declared_version_id.as_ref() == Some(v))
        }) {
            let node = &mut self.nodes[index];
            if reference.project.is_some() && node.item.project_id.is_some() && node.item.project_id != reference.project {
                return Err("版本的项目归属与声明矛盾".into());
            }
            if let Some(pin) = &reference.version {
                if node.item.identity.as_ref().is_some_and(|i| i.version_id != *pin)
                    || node.item.declared_version_id.as_ref().is_some_and(|v| v != pin) {
                    return Err("必需闭包包含互相冲突的精确版本，未切换候选版本".into());
                }
                node.item.declared_version_id = Some(pin.clone());
            }
            node.optional_candidate |= reference.relation == "optional";
            return Ok(index);
        }
        if self.nodes.len() >= 128 { return Err("依赖预览超过 128 节点限制".into()); }
        self.nodes.push(Node::new(reference.project.clone(), reference.version.clone(),
            if reference.relation == "optional" { Role::Optional } else { Role::Required }));
        Ok(self.nodes.len() - 1)
    }
    async fn resolve_node(&mut self, index: usize, catalog: &Catalog, mc: &str, loader: Option<ModLoaderType>,
        records: &[CachedFile], known: bool, installed_work: &mut usize) -> Result<(), String> {
        if self.nodes[index].candidate.is_some() { return Ok(()); }
        let provider = self.platform.catalog();
        let node = &self.nodes[index];
        let version = match (&node.item.project_id, &node.item.declared_version_id) {
            (Some(project), Some(version)) => catalog.raw_install_version(provider, project, version).await,
            (None, Some(version)) => catalog.raw_version_by_id(provider, version).await,
            (Some(project), None) => {
                // Unversioned declarations do not authorize an implicit upgrade.
                // Reuse the unique verified installed version first; its canonical
                // metadata and all candidate hashes still have to pass below.
                if let Some(version) = if known { self.installed_version(project, records, installed_work)? } else { None } {
                    catalog.raw_install_version(provider, project, &version).await
                } else {
                    catalog.raw_find_compatible_file(provider, project, mc, loader).await
                        .and_then(|v| v.ok_or_else(|| crate::catalog::Error::bad(NO_COMPATIBLE_DEPENDENCY)))
                }
            },
            _ => return Err("依赖缺少规范项目或版本标识".into()),
        }.map_err(|e| e.message.to_string())?;
        let (project, version_id) = if self.platform == Platform::Modrinth {
            (version["project_id"].as_str().ok_or("版本缺少项目归属")?.to_owned(), version["id"].as_str().ok_or("版本缺少 ID")?.to_owned())
        } else {
            (version["modId"].as_u64().ok_or("文件缺少项目归属")?.to_string(), version["id"].as_u64().ok_or("文件缺少 ID")?.to_string())
        };
        if node.item.project_id.as_ref().is_some_and(|p| p != &project)
            || node.item.declared_version_id.as_ref().is_some_and(|v| v != &version_id) { return Err("依赖精确身份不匹配".into()); }
        if !Catalog::install_version_compatible(provider, &version, mc, loader) { return Err("平台元数据未明确支持当前 Minecraft/Loader 环境".into()); }
        let project_value = catalog.raw_project(provider, &project).await.map_err(|e| e.message.to_owned())?;
        let declarations = version["dependencies"].as_array().ok_or("平台没有提供完整依赖声明")?;
        if declarations.len() > 512 { return Err("依赖声明超过 512 项限制".into()); }
        let references = declarations.iter().map(|v| {
            let (relation, project, version) = parse_dependency(provider, v)?;
            Ok(Reference { relation: relation.into(), project, version })
        }).collect::<Result<Vec<_>, String>>()?;
        let identity = PlatformIdentity { provider: self.platform, project_id: project.clone(), version_id };
        // Version-only references can resolve onto an existing project. Do not create
        // two publication candidates or silently resolve contradictory pins.
        if self.nodes.iter().enumerate().any(|(other, n)| other != index && n.item.project_id.as_ref() == Some(&project)) {
            return Err("多个声明解析为相同项目；需要合并后重新确认，未生成重复候选".into());
        }
        let candidate = Candidate::parse(identity.clone(), &project_value, &version, &self.nodes[index].item.item_id)?;
        let node = &mut self.nodes[index];
        node.item.name = project_value[if self.platform == Platform::Modrinth { "title" } else { "name" }].as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)).map(str::to_owned);
        node.item.identity = Some(identity);
        node.item.project_id = Some(project);
        node.item.file_id = Some(candidate.file.file_id.clone());
        node.item.metadata_state = MetadataState::Resolved;
        let side = version["environment"].as_str().or_else(|| project_value["server_side"].as_str());
        if self.platform == Platform::Modrinth && matches!(side, Some("unsupported" | "client_only")) {
            node.source_risks.push(IssueView { code: "client_only_environment".into(),
                message: format!("{}：平台声明仅客户端支持；在服务端可能无效或引发崩溃，仍需核对实际版本与文件", node.item.name.as_deref().unwrap_or("名称暂未确认的项目")),
                severity: Severity::Warning, scope: Scope::Commit, item_ids: vec![node.item.item_id.clone()], requires_acknowledgement: true });
        }
        node.references = references;
        node.candidate = Some(candidate);
        Ok(())
    }
    pub async fn rebuild(&mut self, catalog: &Catalog, optional: &[String], mc: &str, loader: Option<ModLoaderType>,
        records: &[CachedFile], inventory_known: bool, cancel: &tokio::sync::watch::Receiver<bool>) -> Result<(), String> {
        self.validate_intent(optional)?;
        self.complete = false;
        self.issues.clear();
        for (index, node) in self.nodes.iter_mut().enumerate() {
            node.item.selected = false;
            if node.candidate.is_none() { node.item.metadata_state = MetadataState::Unresolved; }
            node.optional_offered = false;
            node.item.user_selected = optional.contains(&node.item.item_id);
            node.item.locked = index == 0;
            node.item.locked_by.clear();
            node.item.role = if index == 0 { Role::Root } else { Role::Optional };
            node.item.needs_acquisition = None;
            node.item.satisfied_by = None;
            node.item.installed_state = InstalledState::Unknown;
        }
        let mut queue = VecDeque::from([(0, 0)]);
        queue.extend(self.nodes.iter().enumerate().filter(|(_, n)| n.item.user_selected).map(|(i, _)| (i, 0)));
        let mut expanded = BTreeSet::new();
        let mut declarations = 0usize;
        let mut installed_work = 0usize;
        while let Some((index, depth)) = queue.pop_front() {
            if *cancel.borrow() { return Err("操作已取消".into()); }
            self.nodes[index].item.selected = true;
            if !expanded.insert(index) { continue; }
            if depth > 8 { return Err("必需依赖闭包超过 8 层限制".into()); }
            if let Err(error) = self.resolve_node(index, catalog, mc, loader, records, inventory_known, &mut installed_work).await {
                self.nodes[index].item.metadata_state = MetadataState::Failed;
                return Err(error);
            }
            self.issues.extend(self.nodes[index].source_risks.clone());
            let parent = self.nodes[index].item.item_id.clone();
            for reference in self.nodes[index].references.clone() {
                declarations += 1;
                if declarations > 512 { return Err("依赖声明超过 512 项限制".into()); }
                match reference.relation.as_str() {
                    "required" | "optional" => {
                        let child = self.reference_node(&reference)?;
                        if reference.relation == "optional" { self.nodes[child].optional_offered = true; }
                        if reference.relation == "required" {
                            let item = &mut self.nodes[child].item;
                            item.locked = true;
                            if child != 0 { item.role = Role::Required; }
                            if !item.locked_by.contains(&parent) { item.locked_by.push(parent.clone()); }
                            queue.push_back((child, depth + 1));
                        }
                    }
                    "embedded" => self.issues.push(IssueView { code: "embedded_dependency_unverified".into(),
                        message: "平台声明随包提供的依赖，是否实际包含将在 JAR 检查时核对".into(), severity: Severity::Info,
                        scope: Scope::Commit, item_ids: vec![parent.clone()], requires_acknowledgement: false }),
                    "incompatible" => (), // checked against the completed selection below
                    _ => unreachable!("parse_dependency rejects unknown relationships"),
                }
            }
        }
        self.check_installed(records, inventory_known)?;
        self.check_conflicts(records, inventory_known)?;
        let selected: Vec<_> = self.nodes.iter().filter(|n| n.item.selected && n.item.needs_acquisition == Some(true)).collect();
        if selected.len() > MAX_PLAN_ITEMS { return Err("新增文件超过 32 项限制".into()); }
        let mut total = 0u64;
        let mut filenames = BTreeSet::new();
        for node in selected {
            let candidate = node.candidate.as_ref().ok_or("候选信息不完整")?;
            if !filenames.insert(&candidate.file.filename) { return Err("所选候选文件名冲突".into()); }
            if let Some(size) = candidate.file.expected_size { total = total.saturating_add(size); }
            if candidate.file.allowed_methods.is_empty() {
                self.issues.push(IssueView { code: "identity_unverifiable".into(), message: "候选缺少可信的精确文件身份；独立上传不能填充此社区需求".into(),
                    severity: Severity::Blocker, scope: Scope::Acquisition, item_ids: vec![node.item.item_id.clone()], requires_acknowledgement: false });
            }
        }
        if total > MAX_PLAN_TOTAL_BYTES { return Err("新增文件超过 512 MiB 限制".into()); }
        self.complete = true;
        Ok(())
    }
    pub fn check_conflicts(&self, records: &[CachedFile], known: bool) -> Result<(), String> {
        let mut work = 0usize;
        for node in self.nodes.iter().filter(|n| n.item.selected) {
            for conflict in node.references.iter().filter(|r| r.relation == "incompatible") {
                let matches = |project: &str, version: &str| conflict.project.as_deref().is_none_or(|p| p == project)
                    && conflict.version.as_deref().is_none_or(|v| v == version);
                if self.nodes.iter().filter(|n| n.item.selected).any(|n| n.item.identity.as_ref().is_some_and(|i| matches(&i.project_id,&i.version_id))) {
                    return Err("所选集合包含平台明确声明的冲突对象".into());
                }
                if !known { continue; }
                for record in records {
                    work += 1; if work > 131072 { return Err("本地冲突匹配超过检查预算".into()); }
                    if !record.enabled { continue; }
                    for association in &record.enrichment.file_metadata {
                        work += 1; if work > 131072 { return Err("本地冲突匹配超过检查预算".into()); }
                        if association.provider.as_str() != self.platform.name() || !crate::mod_enrichment::ProjectName::valid_root(association)
                            || crate::mod_platform::verified_file_facts(association,&record.hashes.sha1,&record.hashes.sha512,record.size).is_none() { continue; }
                        let version = if self.platform == Platform::Modrinth { &association.version_id } else { &association.file_id };
                        if version.as_deref().is_some_and(|v| matches(&association.project_id,v)) {
                            return Err("平台明确声明的冲突对象已启用，不能忽略该冲突继续获取".into());
                        }
                    }
                }
            }
        }
        Ok(())
    }
    pub fn check_installed(&mut self, records: &[CachedFile], known: bool) -> Result<(), String> {
        let mut work = 0usize;
        for node in self.nodes.iter_mut().filter(|n| n.item.selected) {
            let candidate = node.candidate.as_ref().ok_or("候选未解析")?;
            let identity = &candidate.file.identity;
            node.item.needs_acquisition = Some(true);
            node.item.installed_state = if known { InstalledState::NotMatched } else { InstalledState::Unknown };
            node.item.satisfied_by = None;
            if !known { continue; }
            let mut matches = Vec::new();
            let mut has_disabled = false;
            for record in records {
                work += 1;
                if work > 131072 { return Err("本地身份匹配超过检查预算".into()); }
                for association in &record.enrichment.file_metadata {
                    work += 1;
                    if work > 131072 { return Err("本地身份匹配超过检查预算".into()); }
                    if association.provider.as_str() != identity.provider.name() || association.project_id != identity.project_id { continue; }
                    if !crate::mod_enrichment::ProjectName::valid_root(association) { continue; }
                    if crate::mod_platform::verified_file_facts(association, &record.hashes.sha1, &record.hashes.sha512, record.size).is_none() { continue; }
                    let version = if identity.provider == Platform::Modrinth { &association.version_id } else { &association.file_id };
                    if !record.enabled { has_disabled = true; continue; }
                    if version.as_deref() != Some(&identity.version_id) {
                        // An explicitly selected root may coexist with other versions. Never
                        // implicitly replace/enable them or use them to satisfy dependencies.
                        if node.item.role == Role::Root { continue; }
                        return Err("已有关联项目处于禁用或不同精确版本，不能隐式启用、升级或并排新增".into());
                    }
                    if !candidate.matches(record.size, &record.hashes.sha1, &record.hashes.sha512) {
                        return Err("关联版本与候选文件校验值不一致".into());
                    }
                    // Dependencies can be satisfied by any unambiguous physical provider;
                    // the explicitly requested root is a file to add at its canonical name.
                    if node.item.role == Role::Root && !record.file.eq_ignore_ascii_case(&candidate.file.filename) { continue; }
                    matches.push(record.file.clone());
                }
            }
            if matches.is_empty() && has_disabled && node.item.role != Role::Root { return Err("已有关联项目处于禁用状态，不能隐式启用".into()); }
            matches.sort(); matches.dedup();
            if matches.len() > 1 { return Err("同一精确项目对应多个已安装文件，身份存在歧义".into()); }
            if let Some(file) = matches.pop() {
                node.item.installed_state = InstalledState::VerifiedCachedMatch;
                node.item.needs_acquisition = Some(false);
                node.item.satisfied_by = Some(file);
            }
        }
        Ok(())
    }
    pub async fn supplement_names(&mut self, catalog: &Catalog, records: &[CachedFile]) {
        use crate::mod_enrichment::ProjectName;
        let mut cached = std::collections::BTreeMap::<String, Option<String>>::new();
        let mut work = 0usize;
        'records: for record in records {
            work += 1; if work > 131072 { break; }
            for association in &record.enrichment.file_metadata {
                work += 1; if work > 131072 { break 'records; }
                if association.provider.as_str() != self.platform.name() || !ProjectName::valid_root(association) { continue; }
                let Some(facts) = crate::mod_platform::verified_file_facts(association, &record.hashes.sha1, &record.hashes.sha512, record.size) else { continue; };
                for label in &association.dependency_names {
                    work += 1; if work > 131072 { break 'records; }
                    if label.provider != association.provider || !ProjectName::valid_id(label.provider, &label.project_id)
                        || !self.nodes.iter().any(|n| (n.optional_offered || n.item.metadata_state == MetadataState::Failed) && n.item.project_id.as_ref() == Some(&label.project_id))
                        || !facts.dependencies.as_ref().is_some_and(|deps| deps.iter().any(|d| d.project_id.as_ref() == Some(&label.project_id))) { continue; }
                    let Some(name) = label.name.as_deref().and_then(ProjectName::clean_name) else { continue; };
                    cached.entry(label.project_id.clone()).and_modify(|old| { if old.as_ref() != Some(&name) { *old = None; } }).or_insert(Some(name));
                }
            }
        }
        let mut lookups = 0usize;
        for node in self.nodes.iter_mut().filter(|n| (n.optional_offered || n.item.metadata_state == MetadataState::Failed) && n.item.name.is_none()) {
            let Some(project) = &node.item.project_id else { continue; };
            if let Some(name) = cached.get(project) { node.item.name = name.clone(); }
            if node.item.name.is_some() || lookups >= 8 || !catalog.acquisition_names_have_headroom() { continue; }
            lookups += 1;
            // Direct project display label only: never resolve an unselected version
            // or recurse into its dependency closure. Failure is non-blocking.
            if let Ok(value) = catalog.raw_project(self.platform.catalog(), project).await {
                node.item.name = value[if self.platform == Platform::Modrinth { "title" } else { "name" }]
                    .as_str().and_then(ProjectName::clean_name);
            }
        }
    }
    pub fn files(&self) -> Vec<AcquisitionFile> {
        self.nodes.iter().filter(|n| n.item.selected && n.item.needs_acquisition == Some(true))
            .filter_map(|n| n.candidate.as_ref().map(|c| c.file.clone())).collect()
    }
}
