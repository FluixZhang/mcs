//! Explicit user mutations: lifecycle-guarded, audited and diagnosis-invalidating.
use crate::instance::paths::{MOD_DIAGNOSTICS, MOD_METADATA};
use super::*;
use std::os::fd::AsRawFd;

pub(super) mod audit;

pub(super) struct ChangedFile { pub target: String, pub warnings: Vec<&'static str> }
#[cfg(test)]
static FAIL_CHANGE: std::sync::Mutex<Option<(std::path::PathBuf, String)>> = std::sync::Mutex::new(None);
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action { Enable, Disable, Delete }
impl Action {
    pub(super) fn kind(self) -> &'static str { match self { Self::Enable => "mod_enable", Self::Disable => "mod_disable", Self::Delete => "mod_delete" } }
    pub(super) fn label(self) -> &'static str { match self { Self::Enable => "启用模组", Self::Disable => "停用模组", Self::Delete => "删除模组" } }
}

pub(super) fn change_file(ctx: &ModsContext, file: &str, action: Action, reason: &str) -> Result<ChangedFile, ApiError> {
    sanitize_file(file)?;
    let (enabled_name, state) = split_state(file).ok_or_else(|| ApiError::Mods(ModsError::Invalid("模组文件名不合法".into())))?;
    if enabled_name == BRIDGE_COMPANION { return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" })); }
    #[cfg(test)]
    {
        let mut failure = FAIL_CHANGE.lock().unwrap();
        if failure.as_ref().is_some_and(|(dir, name)| dir == &ctx.dir && name == file) {
            failure.take();
            return Err(api_error("injected pre-publication failure".into()));
        }
    }
    let source = resolve_mod_file(ctx, file)?;
    if !source.is_file() { return Err(ApiError::Mods(ModsError::NotFound)); }
    if matches!(action, Action::Enable) && state.enabled() { return Err(ApiError::Mods(ModsError::AlreadyInState { enabled: true })); }
    if matches!(action, Action::Disable) && !state.enabled() { return Err(ApiError::Mods(ModsError::AlreadyInState { enabled: false })); }
    let target = match action { Action::Enable => enabled_name, Action::Disable => format!("{enabled_name}{USER_SUFFIX}"), Action::Delete => file.into() };
    let mods = crate::instance::manager::open_directory_nofollow(&ctx.mods_dir()).map_err(|e| api_error(e.to_string()))?;
    let from = std::ffi::CString::new(file).map_err(|e| api_error(e.to_string()))?;
    let to = std::ffi::CString::new(target.as_str()).map_err(|e| api_error(e.to_string()))?;
    let result = unsafe {
        if matches!(action, Action::Delete) { libc::unlinkat(mods.as_raw_fd(), from.as_ptr(), 0) }
        else { libc::renameat2(mods.as_raw_fd(), from.as_ptr(), mods.as_raw_fd(), to.as_ptr(), libc::RENAME_NOREPLACE) }
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::AlreadyExists { return Err(ApiError::App(AppError::Conflict("目标文件已存在，拒绝覆盖".into()))); }
        return Err(api_error(error.to_string()));
    }
    // Publication already happened. Durability/metadata failures cannot be
    // reported as though the rename/unlink never occurred.
    let mut warnings = Vec::new();
    if mods.sync_all().is_err() { warnings.push("mod_directory_durability_unknown"); }
    let mut state = load_state(&ctx.dir);
    state.remove(file);
    if matches!(action, Action::Disable) {
        state.insert(target.clone(), ModStateRecord { by: "user".into(), reason: reason.into(), detail: Some(match reason { "client_only" => "按依赖分析报告停用客户端模组", "missing_dependency" => "按已确认计划级联停用：必需依赖将被停用", _ => "用户手动停用" }.into()), at_ms: Some(now_ms()) });
    }
    if write_state(&ctx.dir, &state).is_err() { warnings.push("mod_state_write_failed"); }
    Ok(ChangedFile { target, warnings })
}

pub(super) async fn invalidate(ctx: &ModsContext) -> Result<(), ApiError> {
    let root = ctx.dir.clone();
    tokio::task::spawn_blocking(move || Directory::clear(&root, MOD_DIAGNOSTICS)).await.map_err(|e| api_error(e.to_string()))?.map_err(|e| api_error(e.to_string()))
}

pub(super) async fn note(cache: Option<&Arc<Cache>>, ctx: &ModsContext, from: &str, to: &str, action: Action) -> Result<(), ApiError> {
    if let Some(cache) = cache {
        if matches!(action, Action::Delete) { cache.scanner.note_delete(&ctx.id, from).await?; }
        else { cache.scanner.note_rename_with_dir(&ctx.id, &ctx.mods_dir(), from, to, if matches!(action, Action::Enable) { FileState::Enabled } else { FileState::DisabledUser }).await?; }
    }
    Ok(())
}

async fn mutate(state: Arc<ModsState>, id: String, file: String, action: Action, force: bool) -> Result<Json<Value>, ApiError> {
    // Continue local writes, audit footer and follow-up admission after disconnect.
    tokio::spawn(async move {
        let _admission = state.app.mod_edit_lease(&id).await?;
        let pinned = state.app.pin_mod_write_instance(&id).await?;
        let ops = state.app.mod_operations();
        let (result, mut audit) = state.app.mod_files_write(&id, &pinned, |instance| async {
            let ctx = context_from_instance(instance);
            let mut audit = audit::Audit::begin(&state.app, &id, action.kind()).await?;
            let result: Result<String, ApiError> = async {
                sanitize_file(&file)?;
                audit.plan(&[file.clone()]);
                if split_state(&file).is_some_and(|(name, _)| name == BRIDGE_COMPANION) { return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" })); }
                let cache = ops.native.cache(&ctx, false).await.map_err(api_error)?;
                if matches!(action, Action::Enable) && !force {
                    let platform_disabled = split_state(&file).is_some_and(|(_, state)| state.platform());
                    let mut client_only = false;
                    if let Some(cache) = &cache {
                        if let Some(row) = cache.scanner.list_files(&id).await?.into_iter().find(|row| row.file == file) {
                            let path = resolve_mod_file(&ctx, &file)?;
                            let actual = tokio::task::spawn_blocking(move || hash_file(&path)).await.map_err(|e| api_error(e.to_string()))?.map_err(|e| api_error(e.to_string()))?;
                            if actual.sha512 != row.hashes.sha512 { return Err(ApiError::App(AppError::Conflict("文件已变化，请重新同步模组信息".into()))); }
                            client_only = row.metadata.environment == Some(ModEnvironment::Client) || row.enrichment.file_metadata.iter().filter_map(|matched| crate::mod_platform::verified_file_facts(matched, &row.hashes.sha1, &row.hashes.sha512, row.size)).any(|facts| facts.environment.as_deref() == Some("client_only"));
                        }
                    }
                    let incompatible = ops.native.diagnostic(&ctx).await.map_err(api_error)?.and_then(|report| report["mods"].as_array().and_then(|rows| rows.iter().find(|row| row["file"] == file && row["compatible"] == false)).cloned()).is_some();
                    if platform_disabled || client_only || incompatible { return Err(ApiError::Mods(ModsError::ForceRequired { message: "该文件被标记为仅客户端或不兼容，确认后才能启用".into(), reason: "client_or_incompatible".into() })); }
                }
                audit.start_log(&state.app, &id, &format!("{}：{file:?}\n", action.label())).await?;
                state.app.record_mod_event(&id, action.kind(), format!("{}：{file}", action.label()), Some(audit.log.clone()), json!({"log_kind":"scan","file":file,"unified_operation_id":audit.id()})).await?;
                let cloned = ctx.clone(); let source = file.clone();
                let step = tokio::task::spawn_blocking(move || change_file(&cloned, &source, action, "user")).await.map_err(|e| api_error(e.to_string())).and_then(|r| r);
                let changed = match step {
                    Ok(changed) => changed,
                    Err(error) => { audit.failed(&file, &error); return Err(error); }
                };
                audit.changed(&file, &changed.target, action.kind());
                for warning in changed.warnings { audit.warning(warning); }
                if invalidate(&ctx).await.is_err() { audit.warning("diagnostic_invalidation_failed"); }
                if note(cache.as_ref(), &ctx, &file, &changed.target, action).await.is_err() { audit.warning("metadata_refresh_failed"); }
                Ok(changed.target)
            }.await;
            if let Err(error) = &result { audit.rejected(error); }
            audit.close_log(&state.app, &id).await;
            Ok::<_, ApiError>((result, audit))
        }).await?;
        let refresh_task = if !audit.changed.is_empty() {
            match state.app.request_mod_operation(&id, Kind::Diagnose, "mod_enable").await {
                Ok(task) => { audit.follow_up = Some(task.id.clone()); Some(task) }
                Err(_) => { audit.warning("diagnosis_admission_failed"); None }
            }
        } else { None };
        let operation = audit.log.clone();
        let unified_operation_id = audit.id().to_owned();
        audit.finish(&state.app).await;
        let target = result?;
        Ok(Json(json!({"file":target,"enabled":matches!(action, Action::Enable),"deleted":matches!(action, Action::Delete),"log_id":operation,"unified_operation_id":unified_operation_id,"refresh_task":refresh_task})))
    }).await.map_err(|_| ApiError::App(AppError::Unavailable))?
}

pub(in crate::api_mods) async fn disable(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
    payload: Result<Json<impact::ImpactCommitBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    sanitize_file(&file)?;
    if split_state(&file).is_some_and(|(name, _)| name == BRIDGE_COMPANION) {
        return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" }));
    }
    let Ok(Json(body)) = payload else {
        return Err(conflict("请先预览依赖影响并确认"));
    };
    if body.confirmation_token.trim().is_empty() {
        return Err(conflict("请先预览依赖影响并确认"));
    }
    if body.file != file {
        return Err(conflict("提交文件与请求路径不一致"));
    }
    if body.action != impact::ImpactAction::Disable {
        return Err(conflict("提交操作与请求路径不一致"));
    }
    impact::commit(State(state), Path(id), Ok(Json(body))).await
}

pub(in crate::api_mods) async fn enable(State(state): State<Arc<ModsState>>, Path((id, file)): Path<(String, String)>, payload: Result<Json<EnableBody>, JsonRejection>) -> Result<Json<Value>, ApiError> {
    let body = payload.map_err(|e| ApiError::Mods(ModsError::Invalid(e.body_text())))?;
    mutate(state, id, file, Action::Enable, body.force).await
}

pub(in crate::api_mods) async fn delete(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
    payload: Result<Json<impact::ImpactCommitBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    sanitize_file(&file)?;
    if split_state(&file).is_some_and(|(name, _)| name == BRIDGE_COMPANION) {
        return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" }));
    }
    let Ok(Json(body)) = payload else {
        return Err(conflict("请先预览依赖影响并确认"));
    };
    if body.confirmation_token.trim().is_empty() {
        return Err(conflict("请先预览依赖影响并确认"));
    }
    if body.file != file {
        return Err(conflict("提交文件与请求路径不一致"));
    }
    if body.action != impact::ImpactAction::Delete {
        return Err(conflict("提交操作与请求路径不一致"));
    }
    impact::commit(State(state), Path(id), Ok(Json(body))).await
}

pub(super) fn descriptor_matches_loader_or_library(meta: &ModMetadata, loader: Option<crate::modpack::ModLoaderType>) -> bool {
    if modmeta::descriptor_matches_loader(meta, loader) { return true; }
    if meta.parse_error.is_none() && modmeta::is_declared_library(meta) {
        use crate::modpack::ModLoaderType::*;
        return matches!(loader, Some(Forge | NeoForge));
    }
    false
}
// Snapshot all mandatory edges with every suitable enabled provider. This is
// independent of required_by: that policy still defines the initial candidates.
pub(super) fn diagnostic_graph(ctx: &ModsContext, records: &[ModRecord]) -> Result<Value, String> {
    use std::collections::BTreeMap;
    let mut work = 0usize;
    let mut ids: BTreeMap<String, Vec<(&str, Option<&str>)>> = BTreeMap::new();
    let mut platform: BTreeMap<(&str, &str, &str), Vec<(&str, &crate::mod_enrichment::ProviderMatch)>> = BTreeMap::new();
    for record in records.iter().filter(|r| r.state.enabled()) {
        budget(&mut work, 1)?;
        if descriptor_matches_loader_or_library(&record.metadata, ctx.loader) {
            // Client descriptors have no server_provided declarations, but
            // their own IDs still identify the targets of reverse edges.
            if record.metadata.environment == Some(ModEnvironment::Client) {
                for id in record.metadata.mod_id.iter().chain(&record.metadata.provides) {
                    budget(&mut work, 1)?;
                    ids.entry(id.to_ascii_lowercase()).or_default().push((&record.file, record.metadata.version.as_deref()));
                }
            }
            for p in record.metadata.server_provided.as_deref().unwrap_or(&record.provided) {
                budget(&mut work, 1)?;
                ids.entry(p.id.to_ascii_lowercase()).or_default().push((&record.file, p.provider_version.as_deref()));
            }
        }
        for matched in &record.enrichment.file_metadata {
            budget(&mut work, 1)?;
            if crate::mod_platform::verified_file_facts(matched, &record.hashes.sha1, &record.hashes.sha512, record.size).is_none() { continue; }
            let provider = matched.provider.as_str();
            platform.entry((provider, "project", &matched.project_id)).or_default().push((&record.file, matched));
            if let Some(id) = &matched.version_id { platform.entry((provider, "version", id)).or_default().push((&record.file, matched)); }
            if provider == "curseforge" { if let Some(id) = &matched.file_id { platform.entry((provider, "version", id)).or_default().push((&record.file, matched)); } }
        }
    }
    let mut rows = Vec::new();
    for record in records.iter().filter(|r| r.state.enabled()) {
        let mut dependencies = Vec::new();
        if descriptor_matches_loader_or_library(&record.metadata, ctx.loader) {
            for dep in record.metadata.server_dependencies.as_deref().unwrap_or(&record.metadata.depends) {
                let id = dep.mod_id.to_ascii_lowercase();
                if matches!(id.as_str(), "minecraft" | "java" | "fabricloader" | "forge" | "neoforge") { continue; }
                let possible = ids.get(&id).map(Vec::as_slice).unwrap_or(&[]);
                budget(&mut work, possible.len() + 1)?;
                let mut providers: Vec<_> = possible.iter().filter(|(_, version)| requirement_verdict(dep.version_range.as_deref(), *version) == modmeta::RangeMatch::Match).map(|(file, _)| *file).collect();
                providers.sort(); providers.dedup();
                let mut uncertain: Vec<_> = possible.iter().filter(|(_, version)| requirement_verdict(dep.version_range.as_deref(), *version) == modmeta::RangeMatch::Unknown).map(|(file, _)| *file).collect();
                uncertain.sort(); uncertain.dedup();
                dependencies.push(json!({"dependency":dep.mod_id,"providers":providers,"uncertain_providers":uncertain}));
            }
        }
        let matches: Vec<_> = record.enrichment.file_metadata.iter().collect();
        let assessment = crate::mod_platform::assess(&matches, &record.hashes.sha1, &record.hashes.sha512, record.size, &record.metadata, &ctx.mc_version, ctx.loader, ctx.loader_version.as_deref());
        for dep in assessment.platform.dependencies.iter().filter(|d| d.kind == crate::mod_platform::DependencyKind::Required) {
            let key = if let Some(id) = &dep.version_id { (dep.provider.as_str(), "version", id.as_str()) }
                else if let Some(id) = &dep.project_id { (dep.provider.as_str(), "project", id.as_str()) } else { continue; };
            let possible = platform.get(&key).map(Vec::as_slice).unwrap_or(&[]);
            budget(&mut work, possible.len() + 1)?;
            let mut providers: Vec<_> = possible.iter().filter(|(_, m)| dep.project_id.as_ref().is_none_or(|id| id == &m.project_id)
                && dep.version_id.as_ref().is_none_or(|id| m.version_id.as_ref() == Some(id) || (dep.provider == "curseforge" && m.file_id.as_ref() == Some(id)))).map(|(file, _)| *file).collect();
            providers.sort(); providers.dedup();
            dependencies.push(json!({"dependency":format!("{}:{}{}", dep.provider, dep.project_id.as_deref().unwrap_or("version"), dep.version_id.as_ref().map(|id| format!("@{id}")).unwrap_or_default()),"providers":providers}));
        }
        dependencies.sort_by_key(Value::to_string); dependencies.dedup();
        rows.push(json!({"file":record.file,"is_bridge":record.enabled_name == BRIDGE_COMPANION,"dependencies":dependencies}));
    }
    rows.sort_by_key(|row| row["file"].as_str().unwrap_or_default().to_owned());
    Ok(json!(rows))
}

pub(super) fn budget(work: &mut usize, amount: usize) -> Result<(), String> {
    *work = work.saturating_add(amount);
    if *work > 131072 { Err("依赖计划超过安全分析预算，拒绝批量停用".into()) } else { Ok(()) }
}

pub(super) fn conflict(message: &str) -> ApiError { ApiError::App(AppError::Conflict(message.into())) }

fn plan(report: &Value) -> Result<Value, ApiError> {
    use std::collections::{BTreeMap, BTreeSet};
    let graph = report["disable_graph"].as_array().ok_or_else(|| conflict("依赖分析缺少依赖计划，请重新分析模组依赖"))?;
    let candidates: BTreeSet<String> = report["candidates"].as_array().ok_or_else(|| conflict("依赖分析缺少停用清单"))?.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| conflict("依赖分析目标无效"))).collect::<Result<_, _>>()?;
    if candidates.is_empty() { return Err(conflict("报告中没有可停用的客户端模组")); }
    let mut work = 0usize;
    budget(&mut work, graph.len() + candidates.len()).map_err(|e| conflict(&e))?;
    let mut by_file = BTreeMap::new();
    for row in graph {
        let file = row["file"].as_str().ok_or_else(|| conflict("依赖分析文件无效"))?;
        if by_file.insert(file, row).is_some() { return Err(conflict("依赖分析文件重复")); }
    }
    let mut removed = candidates.clone();
    loop {
        budget(&mut work, removed.len() + graph.len()).map_err(|e| conflict(&e))?;
        let mut next = removed.clone();
        for row in graph {
            let file = row["file"].as_str().ok_or_else(|| conflict("依赖分析文件无效"))?;
            for dep in row["dependencies"].as_array().ok_or_else(|| conflict("分析报告的依赖信息无效"))? {
                let providers = dep["providers"].as_array().ok_or_else(|| conflict("依赖分析提供者无效"))?;
                let uncertain = dep["uncertain_providers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                budget(&mut work, providers.len() + uncertain.len() + 1).map_err(|e| conflict(&e))?;
                let affected = providers.iter().chain(uncertain).any(|p| p.as_str().is_some_and(|p| removed.contains(p)));
                let known_survivor = providers.iter().any(|p| p.as_str().is_some_and(|p| !removed.contains(p)));
                if !removed.contains(file) && affected && !known_survivor && !uncertain.is_empty() { return Err(conflict("必需依赖提供者版本不确定，无法安全确认级联计划")); }
                if !providers.is_empty() && providers.iter().all(|p| p.as_str().is_some_and(|p| removed.contains(p))) { next.insert(file.into()); }
            }
        }
        if next == removed { break; }
        removed = next;
    }
    let mut files = Vec::new();
    for file in &removed {
        sanitize_file(file)?;
        let row = by_file.get(file.as_str()).ok_or_else(|| conflict("依赖分析目标不再启用"))?;
        if row["is_bridge"] == true || split_state(file).is_some_and(|(name, _)| name == BRIDGE_COMPANION) { return Err(ApiError::Mods(ModsError::BridgeProtected { action: "批量停用" })); }
        if !split_state(file).is_some_and(|(_, state)| state.enabled()) { return Err(conflict("依赖分析目标不可修改")); }
        let mut causes = BTreeMap::new();
        for dep in row["dependencies"].as_array().unwrap() {
            let providers = dep["providers"].as_array().unwrap();
            budget(&mut work, providers.len() + 1).map_err(|e| conflict(&e))?;
            if !providers.is_empty() && providers.iter().all(|p| p.as_str().is_some_and(|p| removed.contains(p))) {
                for provider in providers { let name = provider.as_str().unwrap(); causes.insert((name.to_owned(), dep["dependency"].to_string()), json!({"file":name,"dependency":dep["dependency"]})); }
            }
        }
        files.push(json!({"file":file,"reason":if candidates.contains(file) { "client_candidate" } else { "mandatory_dependency" },"causes":causes.into_values().collect::<Vec<_>>()}));
    }
    Ok(json!({"report_id":report["operation_id"],"revision":report["revision"],"candidate_count":candidates.len(),"cascade_count":removed.len()-candidates.len(),"total_count":removed.len(),"files":files}))
}

pub(super) fn digest(value: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value))
}

pub(super) fn generation(ctx: &ModsContext) -> Result<Value, String> {
    use std::os::unix::fs::MetadataExt;
    let stat = std::fs::metadata(&ctx.dir).map_err(|e| e.to_string())?;
    Ok(json!({"device":stat.dev(),"inode":stat.ino()}))
}

pub(super) fn process_secret() -> Result<&'static [u8; 32], ApiError> {
    static SECRET: std::sync::OnceLock<Result<[u8; 32], String>> = std::sync::OnceLock::new();
    SECRET.get_or_init(|| {
        use std::io::Read;
        let mut bytes = [0u8; 32];
        std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
        Ok(bytes)
    }).as_ref().map_err(|e| api_error(e.clone()))
}
async fn checked_plan(ctx: &ModsContext, report: &Value) -> Result<Value, ApiError> {
    if report["instance_generation"] != generation(ctx).map_err(api_error)? { return Err(conflict("实例世代已变化，请重新分析模组依赖")); }
    let expected: Vec<(String, String)> = report["files"].as_array().ok_or_else(|| conflict("依赖分析格式不完整"))?.iter().map(|row| {
        Ok((row["file"].as_str().ok_or_else(|| conflict("依赖分析缺少文件名"))?.into(), row["sha512"].as_str().ok_or_else(|| conflict("依赖分析缺少文件哈希"))?.into()))
    }).collect::<Result<_, ApiError>>()?;
    let mods = ctx.mods_dir();
    let mut expected = expected;
    expected.sort();
    let inventory_hash = digest(&serde_json::to_vec(&expected).map_err(|e| api_error(e.to_string()))?);
    tokio::task::spawn_blocking(move || verify_inventory(&mods, &expected)).await.map_err(|e| api_error(e.to_string()))?.map_err(|message| conflict(&message))?;
    let mut plan = plan(report)?;
    for row in plan["files"].as_array().unwrap() {
        let target = format!("{}{USER_SUFFIX}", row["file"].as_str().unwrap());
        if resolve_mod_file(ctx, &target)?.exists() { return Err(conflict(&format!("停用目标已存在：{target}"))); }
    }
    plan["inventory_hash"] = json!(inventory_hash);
    // An opaque, process-scoped commitment: no persistent preview writes. A
    // restart expires tokens; all report contents and the exact plan are bound.
    let secret = process_secret()?;
    let token = digest(&serde_json::to_vec(&(secret, &ctx.id, &ctx.dir, report, &plan)).map_err(|e| api_error(e.to_string()))?);
    plan["confirmation_token"] = json!(token);
    Ok(plan)
}

pub(in crate::api_mods) async fn preview(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    // Do not initialize the scanner on a cold GET: opening its SQLite cache
    // can perform recovery/schema writes. Read only the published snapshot;
    // checked_plan validates every physical hash rather than cache stat hints.
    let root = ctx.dir.clone();
    let owner_id = ctx.id.clone();
    let report = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let missing = "依赖分析不存在或已过期，请重新分析模组依赖";
        let metadata = Directory::instance(&root, MOD_METADATA, false).map_err(|e| e.to_string())?.ok_or(missing)?;
        let owner = metadata.read::<Value>("owner.json", 4096).map_err(|e| e.to_string())?.ok_or(missing)?;
        if owner["instance_id"] != owner_id || owner["schema"] != 1 { return Err(missing.into()); }
        let revision = metadata.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())?.ok_or(missing)?;
        let diagnostics = Directory::instance(&root, MOD_DIAGNOSTICS, false).map_err(|e| e.to_string())?.ok_or(missing)?;
        let report = diagnostics.read::<Value>("latest.json", REPORT_CAP as u64).map_err(|e| e.to_string())?.ok_or(missing)?;
        if report["revision"] != revision["id"] { return Err(missing.into()); }
        Ok(report)
    }).await.map_err(|e| api_error(e.to_string()))?.map_err(|e| conflict(&e))?;
    Ok(Json(checked_plan(&ctx, &report).await?))
}

#[derive(Deserialize)]
pub(in crate::api_mods) struct ConfirmBody { confirmation_token: Option<String> }

pub(in crate::api_mods) async fn disable_clients(State(state): State<Arc<ModsState>>, Path(id): Path<String>, payload: Result<Json<ConfirmBody>, JsonRejection>) -> Result<Json<Value>, ApiError> {
    let token = payload.ok().and_then(|body| body.0.confirmation_token).filter(|token| !token.is_empty()).ok_or_else(|| conflict("请先预览并确认停用计划"))?;
    tokio::spawn(async move {
        let _admission = state.app.mod_edit_lease(&id).await?;
        let pinned = state.app.pin_mod_write_instance(&id).await?;
        let ops = state.app.mod_operations();
        let (result, mut audit) = state.app.mod_files_write(&id, &pinned, |instance| async {
            let ctx = context_from_instance(instance);
            let mut audit = audit::Audit::begin(&state.app, &id, "mod_disable_clients").await?;
            let result: Result<_, ApiError> = async {
                let report = ops.native.diagnostic(&ctx).await.map_err(api_error)?.ok_or_else(|| conflict("依赖分析不存在或已过期，请重新分析模组依赖"))?;
                let plan = checked_plan(&ctx, &report).await?;
                if plan["confirmation_token"].as_str() != Some(token.as_str()) { return Err(conflict("预览已失效，请重新预览并确认")); }
                let mut audit_plan = plan.clone();
                if let Some(object) = audit_plan.as_object_mut() { object.remove("confirmation_token"); }
                let candidates: Vec<String> = plan["files"].as_array().unwrap().iter().map(|row| row["file"].as_str().unwrap().to_owned()).collect();
                audit.plan(&candidates);
                audit.start_log(&state.app, &id, &format!("按依赖分析停用 {} 个客户端模组\n", candidates.len())).await?;
                // Never persist the confirmation token in history or scan logs.
                state.app.append_scan_log(&id, &audit.log, &[format!("已确认 {} 个文件", candidates.len())]).await?;
                let cache = ops.native.cache(&ctx, false).await.map_err(api_error)?;
                let mut changed = Vec::new();
                let mut partial_err = None;
                for (index, source) in candidates.iter().enumerate() {
                    let cloned = ctx.clone(); let source_owned = source.clone();
                    let reason = if report["candidates"].as_array().unwrap().iter().any(|v| v == source) { "client_only" } else { "missing_dependency" };
                    let step = tokio::task::spawn_blocking(move || change_file(&cloned, &source_owned, Action::Disable, reason)).await.map_err(|e| api_error(e.to_string())).and_then(|r| r);
                    match step {
                        Ok(change) => {
                            audit.changed(source, &change.target, "mod_disable");
                            let stop_after = !change.warnings.is_empty();
                            for warning in change.warnings { audit.warning(warning); }
                            changed.push(change.target.clone());
                            if invalidate(&ctx).await.is_err() { audit.warning("diagnostic_invalidation_failed"); }
                            if note(cache.as_ref(), &ctx, source, &change.target, Action::Disable).await.is_err() { audit.warning("metadata_refresh_failed"); }
                            if state.app.append_scan_log(&id, &audit.log, &[format!("已停用 {source:?}")]).await.is_err() { audit.warning("scan_log_write_failed"); }
                            if stop_after { audit.skip(&candidates[index + 1..]); partial_err = Some(conflict("文件已改动，但持久化或状态记录未完成；请刷新核对")); break; }
                        }
                        Err(error) => {
                            audit.failed(source, &error); audit.skip(&candidates[index + 1..]);
                            partial_err = Some(error); break;
                        }
                    }
                }
                let actual_cascade_count = candidates.iter().take(changed.len()).filter(|file| !report["candidates"].as_array().unwrap().iter().any(|v| v == *file)).count();
                if state.app.record_mod_event(&id, "mod_disable_clients", format!("停用 {} 个模组（级联 {} 个）", changed.len(), actual_cascade_count), Some(audit.log.clone()), json!({"log_kind":"scan","diagnosis":report["operation_id"],"files":candidates,"plan":audit_plan,"actual_count":changed.len(),"actual_cascade_count":actual_cascade_count,"unified_operation_id":audit.id()})).await.is_err() { audit.warning("event_write_failed"); }
                if changed.is_empty() { if let Some(error) = partial_err.take() { return Err(error); } }
                Ok((changed, actual_cascade_count, partial_err.is_some()))
            }.await;
            if let Err(error) = &result { audit.rejected(error); }
            audit.close_log(&state.app, &id).await;
            Ok::<_, ApiError>((result, audit))
        }).await?;
        let refresh_task = if !audit.changed.is_empty() {
            match state.app.request_mod_operation(&id, Kind::Diagnose, "diagnostic_apply").await {
                Ok(task) => { audit.follow_up = Some(task.id.clone()); Some(task) }
                Err(_) => { audit.warning("diagnosis_admission_failed"); None }
            }
        } else { None };
        let operation = audit.log.clone();
        let unified_operation_id = audit.id().to_owned();
        audit.finish(&state.app).await;
        let (changed, actual_cascade_count, partial) = result?;
        let mut body = json!({"disabled":changed,"log_id":operation,"unified_operation_id":unified_operation_id,"refresh_task":refresh_task});
        if partial { body["partial"] = json!(true); body["actual_cascade_count"] = json!(actual_cascade_count); }
        Ok(Json(body))
    }).await.map_err(|_| ApiError::App(AppError::Unavailable))?
}

#[path = "impact.rs"]
pub mod impact;

#[cfg(test)]
#[path = "mutations/small_mod_tests.rs"]
mod small_mod_tests;
