//! Production adapter for the explicit sync -> diagnose workflow.
use crate::instance::paths::{
    operation_dir, DIAGNOSTIC_REPORT, MOD_METADATA, OPERATION_LATEST,
};
use super::*;
pub(super) mod mutations;
mod unified;
mod dependency_views;
mod duplicates;
mod installed_facts;
pub(crate) mod watch;
use crate::mod_operations::{self, Backend, Context, Kind, Status, View};
use crate::mod_operations::storage::Directory;
use crate::mod_scanner::{EnrichmentInput, EnrichmentOutput, ModEnrichment};
use crate::mod_enrichment::{ApiKeyProvider, EnvApiKeyProvider};
use futures_util::StreamExt as _;
use serde_json::Value;
use std::sync::{Weak, RwLock};
use tokio::sync::Mutex;

const TASK_CAP: usize = 128 * 1024;
const REPORT_CAP: usize = 16 * 1024 * 1024;
/// Schema 4 excludes CurseForge from installed-file dependency decisions.
/// Schema 3 graphs could authorize mutations using CurseForge evidence.
const DIAGNOSTIC_GRAPH_SCHEMA: u64 = 4;
// Older reports only advertised automatic recommendations. Require a fresh
// analysis before exposing the broader, explicit all-client batch scope.
const CLIENT_BATCH_SCOPE_SCHEMA: u64 = 1;

fn report_is_current(report: &Value, revision: &Value, ctx: &ModsContext, generation: &Value) -> bool {
    report["schema"] == 1 && report["graph_schema"] == DIAGNOSTIC_GRAPH_SCHEMA
        && revision["id"].as_str().is_some_and(|id| !id.is_empty())
        && report["revision"] == revision["id"]
        && report["operation_id"].as_str().is_some_and(|id| !id.is_empty())
        && report["instance_generation"] == *generation
        && report["facts_schema"] == 1
        && report["facts_parser_version"] == crate::mod_scanner::PARSER_VERSION
        && report["facts_context"] == installed_facts::context_key(ctx)
}

fn report_inventory_matches(report: &Value, records: &[CachedFile]) -> bool {
    let Some(files) = report["files"].as_array() else { return false; };
    if files.len() != records.len() { return false; }
    let hashes: HashMap<_, _> = records.iter().map(|record| (record.file.as_str(), record.hashes.sha512.as_str())).collect();
    if hashes.len() != records.len() { return false; }
    let mut seen = std::collections::HashSet::new();
    files.iter().all(|file| {
        let Some(name) = file["file"].as_str() else { return false; };
        let Some(hash) = file["sha512"].as_str() else { return false; };
        seen.insert(name) && hash.len() == 128 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && hashes.get(name).copied() == Some(hash)
    })
}

pub(crate) struct Operations {
    pub tasks: Arc<mod_operations::Service>,
    pub additions: Arc<crate::api_mods::additions::Service>,
    pub(super) native: Arc<Native>,
}

impl Operations {
    pub fn new(app: Weak<Application>) -> Arc<Self> {
        let additions = crate::api_mods::additions::Service::new(app.clone());
        let native = Arc::new(Native {
            app, handles: Mutex::new(HashMap::new()), operation_parents:std::sync::Mutex::new(HashMap::new()),external_operation_parents:std::sync::Mutex::new(HashMap::new()),owned_logs:std::sync::Mutex::new(HashMap::new()),
            #[cfg(test)]
            progress_write_gate: std::sync::Mutex::new(None),
        });
        Arc::new(Self { tasks: mod_operations::Service::new(native.clone()), native, additions })
    }
    pub(crate) fn bind_external_parent(&self, source:&str, parent:Option<&str>) {
        let mut parents=self.native.external_operation_parents.lock().unwrap();
        if let Some(parent)=parent {parents.insert(source.into(),parent.into());} else {parents.remove(source);}
    }
    pub(crate) fn bind_native_parent(&self, view: &View, parent: Option<String>) {
        if let Some(parent) = parent {
            let mut parents = self.native.operation_parents.lock().unwrap_or_else(|e| e.into_inner());
            parents.entry(view.id.clone()).or_insert_with(|| Some(parent.clone()));
            if let Some(sync_id) = &view.depends_on {
                parents.entry(sync_id.clone()).or_insert_with(|| Some(parent));
            }
        }
    }
    pub(crate) async fn forget_instance(&self, id: &str) {
        self.additions.forget(id);
        self.tasks.forget(id);
        self.native.handles.lock().await.remove(id);
    }
}

struct Keys(RwLock<Option<String>>);
impl ApiKeyProvider for Keys {
    fn curseforge_api_key(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|error| error.into_inner()).clone().or_else(|| EnvApiKeyProvider.curseforge_api_key())
    }
}

pub(super) struct Cache {
    pub scanner: Arc<ModScanner>,
    pub enrichment: Arc<EnrichmentService>,
    keys: Arc<Keys>,
    directory: Arc<Directory>,
}

pub(super) struct Native {
    app: Weak<Application>,
    handles: Mutex<HashMap<String, Arc<Cache>>>,
    operation_parents:std::sync::Mutex<HashMap<String,Option<String>>>,
    external_operation_parents:std::sync::Mutex<HashMap<String,String>>,
    /// Entry exists only after exclusive creation; bool means durable link recorded.
    owned_logs:std::sync::Mutex<HashMap<String,bool>>,
    #[cfg(test)]
    progress_write_gate: std::sync::Mutex<Option<Arc<tests::ProgressWriteGate>>>,
}

impl Native {
    fn app(&self) -> Result<Arc<Application>, String> { self.app.upgrade().ok_or_else(|| "服务正在关闭".into()) }

    pub async fn cache(&self, ctx: &ModsContext, create: bool) -> Result<Option<Arc<Cache>>, String> {
        let mut handles = self.handles.lock().await;
        if let Some(cache) = handles.get(&ctx.id) { return Ok(Some(cache.clone())); }
        let dir = ctx.dir.clone();
        let id = ctx.id.clone();
        let prepared = tokio::task::spawn_blocking(move || -> Result<Option<Directory>, String> {
            let Some(directory) = Directory::instance(&dir, MOD_METADATA, create).map_err(|e| e.to_string())? else { return Ok(None); };
            let owner = directory.read::<Value>("owner.json", 4096).map_err(|e| e.to_string())?;
            if let Some(owner) = owner {
                if owner["instance_id"] != id || owner["schema"] != 1 { return Err("模组信息来源不匹配，请先点击“清除缓存”".into()); }
            } else {
                if !create { return Ok(None); }
                if directory.path().join("index.sqlite3").exists() { return Err("模组信息来源不明，请先点击“清除缓存”".into()); }
                directory.write("owner.json", &json!({"instance_id":id,"schema":1}), 4096).map_err(|e| e.to_string())?;
            }
            if !create && !directory.path().join("index.sqlite3").exists() { return Ok(None); }
            for file in ["index.sqlite3", "index.sqlite3-wal", "index.sqlite3-shm", "index.sqlite3-journal"] {
                directory.check_regular_if_present(file).map_err(|e| e.to_string())?;
            }
            Ok(Some(directory))
        }).await.map_err(|e| e.to_string())??;
        let Some(directory) = prepared else { return Ok(None); };
        let app = self.app()?;
        let mut config = ScannerConfig::from_database_path(&app.config().database_path);
        // Native sync must record a completed local-only attempt even when the
        // enrichment master switch is off; the adapter enforces that policy.
        config.enrich_enabled = true;
        config.db_path = directory.path().join("index.sqlite3");
        config.asset_root = directory.path().join("assets");
        let mut enrich_config = EnrichmentConfig::from_env(directory.path());
        enrich_config.apply_store(app.config_store().as_ref()).await;
        enrich_config.assets_dir = config.asset_root.clone();
        enrich_config.cache_dir = directory.path().join("provider-cache");
        let keys = Arc::new(Keys(RwLock::new(None)));
        let enrichment = Arc::new(EnrichmentService::new(enrich_config).map_err(|e| e.to_string())?.with_api_keys(keys.clone()));
        let scanner = ModScanner::open(config);
        scanner.recover_interrupted().await.map_err(|e| e.to_string())?;
        let cache = Arc::new(Cache { scanner, enrichment, keys, directory: Arc::new(directory) });
        handles.insert(ctx.id.clone(), cache.clone());
        Ok(Some(cache))
    }

    pub async fn records(&self, ctx: &ModsContext) -> Result<Vec<CachedFile>, String> {
        match self.cache(ctx, false).await? {
            Some(cache) => cache.scanner.list_files(&ctx.id).await.map_err(|e| e.to_string()),
            None => Ok(Vec::new()),
        }
    }
    /// Used only after the caller verified the complete physical SHA512 inventory.
    /// A facts-only refresh can reuse a valid published sync revision, not an
    /// absent/failed snapshot. No provider/network work is performed here.
    pub async fn has_sync_revision(&self, ctx: &ModsContext) -> Result<bool, String> {
        let Some(cache) = self.cache(ctx, false).await? else { return Ok(false); };
        let revision = cache.directory.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())?;
        let latest = self.last_task(ctx, Kind::Sync).await?;
        Ok(revision.zip(latest).is_some_and(|(revision, task)|
            task.status == Status::Succeeded && revision["id"].as_str() == Some(task.id.as_str())))
    }

    pub async fn clear(&self, ctx: &ModsContext) -> Result<(), String> {
        // Serialize eviction and filesystem cleanup with every cache initializer,
        // including GETs, so none can reinstall a handle to the removed tree.
        let mut handles = self.handles.lock().await;
        handles.remove(&ctx.id);
        let root = ctx.dir.clone();
        tokio::task::spawn_blocking(move || {
            Directory::clear(&root, MOD_METADATA)?;
            Directory::clear_diagnostic_report(&root)
        }).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        drop(handles);
        Ok(())
    }

    async fn save_task(&self, view: &View) -> Result<(), String> {
        let app = self.app()?;
        let root = app.get(&view.instance_id).await.map_err(|e| e.to_string())?.metadata.instance_dir;
        let original=view.clone();
        let view = view.clone();
        #[cfg(test)]
        let progress_gate = self.progress_write_gate.lock().unwrap().clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            #[cfg(test)]
            if let Some(gate) = &progress_gate { gate.before_write(&view); }
            let category = match view.kind { Kind::Sync => operation_dir::SYNC, Kind::Diagnose => operation_dir::DIAGNOSE };
            let dir = Directory::operation(&root, category, true).map_err(|e| e.to_string())?.ok_or("操作目录不可用")?;
            dir.write(&format!("{}.json", view.id), &view, TASK_CAP).map_err(|e| e.to_string())?;
            dir.write(OPERATION_LATEST, &view, TASK_CAP).map_err(|e| e.to_string())?;
            if !view.active() { dir.prune_operations(50, &format!("{}.json", view.id)).map_err(|e| e.to_string())?; }
            #[cfg(test)]
            if let Some(gate) = &progress_gate { gate.writes.lock().unwrap().push((view.id.clone(), view.status)); }
            Ok(())
        }).await.map_err(|e| e.to_string())??;
        if original.active() { self.save_unified(&original).await?; }
        Ok(())
    }

    pub async fn last_task(&self, ctx: &ModsContext, kind: Kind) -> Result<Option<View>, String> {
        let root = ctx.dir.clone();
        tokio::task::spawn_blocking(move || -> Result<Option<View>, String> {
            let category = match kind { Kind::Sync => operation_dir::SYNC, Kind::Diagnose => operation_dir::DIAGNOSE };
            let Some(dir) = Directory::operation(&root, category, false).map_err(|e| e.to_string())? else { return Ok(None); };
            let mut view: Option<View> = dir.read(OPERATION_LATEST, TASK_CAP as u64).map_err(|e| e.to_string())?;
            // No live slot owns a record loaded through this method after a
            // restart. Never present an orphaned 'running' record as success.
            if let Some(task) = view.as_mut().filter(|task| task.active()) {
                task.status = Status::Interrupted;
                task.phase = "finished".into();
                task.error = Some(format!("服务重启，任务已中断；请重新运行“{}”", task.kind.label()));
            }
            Ok(view)
        }).await.map_err(|e| e.to_string())?
    }

    pub async fn diagnostic(&self, ctx: &ModsContext) -> Result<Option<Value>, String> {
        let Some(cache) = self.cache(ctx, false).await? else { return Ok(None); };
        let Some(revision) = cache.directory.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())? else { return Ok(None); };
        let snapshot = ctx.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<Option<Value>, String> {
            let generation = mutations::generation(&snapshot)?;
            let Some(dir) = Directory::operation(&snapshot.dir, operation_dir::DIAGNOSE, false).map_err(|e| e.to_string())? else { return Ok(None); };
            let report: Option<Value> = dir.read(DIAGNOSTIC_REPORT, REPORT_CAP as u64).map_err(|e| e.to_string())?;
            Ok(report.filter(|report| report_is_current(report, &revision, &snapshot, &generation)).map(|mut report| {
                duplicates::refresh(&mut report);
                report
            }))
        }).await.map_err(|e| e.to_string())??;
        // Both the persisted inventory and the scanner snapshot must still agree
        // with the physical directory. No parsing or provider requests on GET.
        if let Some(report) = &result {
            let records = cache.scanner.list_files(&ctx.id).await.map_err(|e| e.to_string())?;
            if !report_inventory_matches(report, &records) { return Ok(None); }
            let empty = records.is_empty() && physical_names(&ctx.mods_dir())?.is_empty();
            if !empty && cache.scanner.stale(&ctx.id, &ctx.mods_dir()).await.map_err(|e| e.to_string())?.stale { return Ok(None); }
        }
        Ok(result)
    }
}

#[async_trait]
impl Backend for Native {
    async fn begin(&self, task: &View) -> Result<(), String> {
        self.save_task(task).await?;
        let app = self.app()?;
        let title = task.kind.label();
        app.begin_scan_log(&task.instance_id, &task.id, &format!("{title}\n")).await.map_err(|e| e.to_string())?;
        self.owned_logs.lock().unwrap().insert(task.id.clone(),false);
        app.mod_operations().additions.note_local_log_created(&task.source,&task.id)?;
        self.save_unified(task).await?;
        let linked=app.record_mod_event(&task.instance_id,
            match task.kind { Kind::Sync => "mod_sync", Kind::Diagnose => "mod_diagnose" },
            title, Some(task.id.clone()), json!({"log_kind":"scan","operation_id":task.id,"source":task.source,"depends_on":task.depends_on,"unified_operation_id":self.unified_id(task)?,"operation_log_owned":true}))
            .await.map_err(|e| e.to_string());
        if linked.is_ok() { self.owned_logs.lock().unwrap().insert(task.id.clone(),true); }
        linked
    }

    async fn progress(&self, task: &View, line: &str) -> Result<(), String> {
        if !self.owned_logs.lock().unwrap().contains_key(&task.id) { return Err("native task does not own this log".into()); }
        self.app()?.append_scan_log(&task.instance_id, &task.id, &[line.into()]).await.map_err(|e| e.to_string())?;
        self.save_task(task).await
    }

    async fn finish(&self, task: &View) -> Result<(), String> {
        self.save_task(task).await?;
        let label = match task.status { Status::Succeeded => "操作完成", Status::Cancelled => "操作已取消", _ => "操作失败" };
        let line = match task.error.as_deref() { Some(error) => format!("{label}：{error}"), None => label.into() };
        let owned=self.owned_logs.lock().unwrap().get(&task.id).copied();
        if let Some(linked)=owned {
            if !linked {
                self.app()?.record_mod_event(&task.instance_id,"operation_log_created","原生任务专属日志",Some(task.id.clone()),
                    json!({"log_kind":"scan","unified_operation_id":self.unified_id(task)?,"operation_log_owned":true})).await.map_err(|e|e.to_string())?;
                self.owned_logs.lock().unwrap().insert(task.id.clone(),true);
            }
            self.app()?.finish_scan_log(&task.instance_id, &task.id, &[line]).await.map_err(|e| e.to_string())?;
        }
        self.save_unified(task).await?;
        self.operation_parents.lock().unwrap().remove(&task.id);
        self.owned_logs.lock().unwrap().remove(&task.id);
        Ok(())
    }

    async fn sync(&self, context: &Context) -> Result<(), String> {
        let app = self.app()?;
        let ctx = load_context(&app, &context.view().instance_id).await.map_err(|_| "无法读取实例状态".to_string())?;
        let cache = self.cache(&ctx, true).await?.ok_or("模组信息目录不可用")?;
        let key = if cache.enrichment.config().provider_enabled(crate::mod_enrichment::Provider::CurseForge) {
            app.config_store().get("fetcher", "curseforge_api_key").await.ok().and_then(|v| v.as_str().filter(|v| !v.trim().is_empty()).map(str::to_owned))
        } else { None };
        *cache.keys.0.write().unwrap_or_else(|e| e.into_inner()) = key;
        let mods = ctx.mods_dir();
        let total = tokio::task::spawn_blocking(move || physical_names(&mods)).await.map_err(|e| e.to_string())??.len();
        context.report("开始核对模组文件", |view| { view.phase = "hashing".into(); view.total = total; }).await?;
        let scanner = cache.scanner.clone()
            .with_enrichment(Arc::new(TaskEnrichment { native: cache.enrichment.clone(), context: context.clone() }))
            .with_journal(Arc::new(TaskJournal::new(context.clone())));
        if ctx.mods_dir().exists() {
            scanner.scan_now(ScanRequest { loader: ctx.loader, instance_id: ctx.id.clone(), mods_dir: ctx.mods_dir(), instance_dir: ctx.dir.clone(), mode: ScanMode::Sync, trigger: ScanTrigger::Manual })
                .await.map_err(|e| e.to_string())?;
        } else {
            // Vanilla/empty instances legitimately have no mods directory. Do
            // not create one, fabricate files or weaken scanner I/O failures.
            let _publication = context.publication()?;
            for row in scanner.list_files(&ctx.id).await.map_err(|e| e.to_string())? {
                scanner.note_delete(&ctx.id, &row.file).await.map_err(|e| e.to_string())?;
            }
        }
        context.checkpoint()?;
        let files = scanner.list_files(&ctx.id).await.map_err(|e| e.to_string())?;
        let actual = physical_names(&ctx.mods_dir())?;
        if actual.len() != files.len() || files.iter().any(|row| !actual.contains(&row.file)) {
            return Err("模组目录在同步期间变化，请重试".into());
        }
        let failed = files.iter().filter(|file| file.enrichment.fetch_error.is_some() || file.enrichment.checked_ms.is_none()).count();
        context.report("模组文件核对完成", |view| { view.completed = total; view.failed = failed; }).await?;
        if failed != 0 { return Err(format!("{failed} 个模组的信息未能完整同步，请查看逐项日志并重试")); }
        context.checkpoint()?;
        let _publication = context.publication()?;
        cache.directory.write("revision.json", &json!({"id":context.view().id}), 4096).map_err(|e| e.to_string())
    }

    async fn diagnose(&self, context: &Context) -> Result<(), String> {
        let app = self.app()?;
        let ctx = load_context(&app, &context.view().instance_id).await.map_err(|_| "无法读取实例状态".to_string())?;
        let cache = self.cache(&ctx, false).await?.ok_or("请先更新模组信息")?;
        let instance_generation = mutations::generation(&ctx)?;
        let revision = cache.directory.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())?.ok_or("同步快照不存在")?;
        let rows = cache.scanner.list_files(&ctx.id).await.map_err(|e| e.to_string())?;
        let mut records = cached_to_records(&ctx, rows, None);
        let total = records.len();
        context.report("开始模组信息分析", |view| { view.phase = "diagnosing".into(); view.total = total; }).await?;
        let concurrency = std::thread::available_parallelism().map(|n| n.get().clamp(4, 8)).unwrap_or(4);
        let loader = ctx.loader;
        let inputs: Vec<_> = records.iter().enumerate()
            .map(|(index, record)| (index, record.path.clone(), record.hashes.sha512.clone(), record.file.clone()))
            .collect();
        let jobs = inputs.into_iter().map(|(index, path, expected, file)| {
            async move {
                let res = tokio::task::spawn_blocking(move || -> Result<_, String> {
                    if crate::mod_scanner::hash_file_sha512(&path).map_err(|e| e.to_string())? != expected {
                        return Err("模组文件已变化，请重新运行“模组信息分析”".into());
                    }
                    let metadata = modmeta::read_diagnostic_metadata(&path, loader);
                    let provided = metadata.server_provided.clone().unwrap_or_default();
                    Ok((metadata, provided))
                }).await.map_err(|e| e.to_string())??;
                Ok::<_, String>((index, file, res.0, res.1))
            }
        });
        let mut completed = 0usize;
        let mut last_flush: Option<std::time::Instant> = None;
        let mut stream = futures_util::stream::iter(jobs).buffer_unordered(concurrency);
        while let Some(item) = stream.next().await {
            context.checkpoint()?;
            let (index, file, metadata, provided) = item?;
            records[index].metadata = metadata;
            records[index].provided = provided;
            completed += 1;
            let now = std::time::Instant::now();
            let should_flush = completed == total
                || last_flush.is_none_or(|prev| now.duration_since(prev) >= std::time::Duration::from_millis(250));
            if should_flush {
                last_flush = Some(now);
                context.report(&format!("已读取 {completed}/{total} 个模组（{file:?}）"), |view| {
                    view.current_file = Some(file.clone());
                    view.completed = completed;
                }).await?;
            } else {
                context.update_progress(|view| {
                    view.current_file = Some(file.clone());
                    view.completed = completed;
                })?;
            }
        }
        context.checkpoint()?;
        let result = build_entries(&ctx, &records, &load_state(&ctx.dir));
        let candidates: Vec<_> = result.entries.iter().filter(|row| row.enabled && row.metadata_assessment.auto_disable && !row.is_bridge).map(|row| row.file.clone()).collect();
        for row in &result.entries {
            if row.enabled && row.metadata_assessment.auto_disable && !row.is_bridge {
                context.report(&format!("仅客户端：{:?}", row.file), |_| {}).await?;
            } else if !row.metadata_assessment.required_by.is_empty() {
                context.report(&format!("依赖保留：{:?}", row.file), |_| {}).await?;
            }
            if let Some(issue) = records.iter().find(|record| record.file == row.file).and_then(|record| record.metadata.server_fact_issues.first()) {
                context.report(&format!("本地文件事实读取未完成 {:?}：{issue}", row.file), |_| {}).await?;
            }
        }
        let hashes: Vec<_> = records.iter().map(|row| json!({"file":row.file,"sha512":row.hashes.sha512})).collect();
        let expected: Vec<_> = records.iter().map(|row| (row.file.clone(), row.hashes.sha512.clone())).collect();
        let mods = ctx.mods_dir();
        tokio::task::spawn_blocking(move || verify_inventory(&mods, &expected)).await.map_err(|e| e.to_string())??;
        context.checkpoint()?;
        let graph = mutations::diagnostic_graph(&ctx, &records)?;
        // Persist the result of explicit nested reads; sync deliberately has no
        // server facts, so absence in the sync cache is not an incomplete read.
        let local_facts: Vec<_> = records.iter().map(|row| json!({
            "file":row.file,"complete":row.metadata.server_facts_complete,
            "issues":row.metadata.server_fact_issues,
            "provided":row.metadata.server_provided,
            "parse_error":row.metadata.parse_error,
            "metadata":row.metadata,
            "archive_kind":if modmeta::is_declared_library(&row.metadata) {"loader_library"} else if row.metadata.mod_id.is_some() {"mod"} else {"unknown"},
        })).collect();
        if mutations::generation(&ctx)? != instance_generation { return Err("实例世代在分析期间变化，请重新分析".into()); }
        let platform_complete = result.entries.iter().filter(|r| r.enabled).all(|r| r.metadata_assessment.platform.dependencies_complete
            && !r.dependencies.iter().any(|d| matches!(d.status, "unknown" | "ambiguous_provider")));
        let mut report = json!({"schema":1,"graph_schema":DIAGNOSTIC_GRAPH_SCHEMA,"client_batch_scope_schema":CLIENT_BATCH_SCOPE_SCHEMA,"platform_dependencies_complete":platform_complete,"operation_id":context.view().id,"revision":revision["id"],"files":hashes,"candidates":candidates,"counts":result.counts,"mods":result.entries,"disable_graph":graph,"local_facts":local_facts,"instance_generation":instance_generation,
            "facts_schema":1,"facts_parser_version":crate::mod_scanner::PARSER_VERSION,"facts_context":installed_facts::context_key(&ctx)});
        duplicates::refresh(&mut report);
        context.report(&format!("平台依赖证据{}：{} 个客户端模组可停用，{} 个模组缺少必需依赖，{} 组重复文件或模组标识", if platform_complete { "完整" } else { "不完整" }, candidates.len(), result.counts.missing_deps, report["duplicate_groups"].as_array().map_or(0, Vec::len)), |_| {}).await?;
        let root = ctx.dir.clone();
        let write_context = context.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            write_context.checkpoint()?;
            let _publication = write_context.publication()?;
            let dir = Directory::operation(&root, operation_dir::DIAGNOSE, true).map_err(|e| e.to_string())?.ok_or("依赖分析目录不可用")?;
            publish_report(&dir, report, REPORT_CAP).map_err(|e| e.to_string())
        }).await.map_err(|e| e.to_string())?
    }
}

// Client inventory is optional display evidence. If it alone makes the report
// too large, preserve the original server diagnosis, not a partial client index.
fn publish_report(dir: &Directory, mut report: Value, cap: usize) -> std::io::Result<()> {
    match dir.write(DIAGNOSTIC_REPORT, &report, cap) {
        Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
            let mut removed = false;
            for row in report["local_facts"].as_array_mut().into_iter().flatten() {
                if let Some(meta) = row.get_mut("metadata").and_then(Value::as_object_mut) {
                    removed |= meta.remove("client_provider_inventory").is_some();
                }
            }
            if !removed { return Err(error); }
            tracing::warn!("Client file inventory omitted: diagnostic report size limit");
            dir.write(DIAGNOSTIC_REPORT, &report, cap)
        }
        result => result,
    }
}

fn physical_names(mods: &FsPath) -> Result<Vec<String>, String> {
    if !mods.exists() { return Ok(Vec::new()); }
    let _directory = crate::instance::manager::open_directory_nofollow(mods).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    for entry in std::fs::read_dir(mods).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue; };
        if split_state(&name).is_some() {
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() { return Err(format!("模组清单包含非普通文件：{name:?}")); }
            sanitize_file(&name).map_err(|_| "模组文件名不合法".to_string())?; names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

pub(super) fn verify_inventory(mods: &FsPath, expected: &[(String, String)]) -> Result<(), String> {
    let actual = physical_names(mods)?;
    let mut names: Vec<_> = expected.iter().map(|(name, _)| name.clone()).collect();
    names.sort();
    if actual != names { return Err("模组目录已变化，请重新运行“模组信息分析”".into()); }
    for (name, expected) in expected {
        sanitize_file(name).map_err(|_| "模组文件名不合法".to_string())?;
        if crate::mod_scanner::hash_file_sha512(&mods.join(name)).map_err(|e| e.to_string())? != *expected { return Err(format!("{name:?} 已变化，请重新运行“模组信息分析”")); }
    }
    Ok(())
}

struct TaskJournal {
    context: Context,
    last_hashing_flush: std::sync::Mutex<Option<std::time::Instant>>,
}
impl TaskJournal {
    fn new(context: Context) -> Self {
        Self { context, last_hashing_flush: std::sync::Mutex::new(None) }
    }
}
#[async_trait]
impl ScanJournal for TaskJournal {
    async fn enriched(&self, _instance: &str, file: &str, error: Option<&str>) -> Result<(), String> {
        let line = match error { Some(error) => format!("同步失败 {file:?}：{error}"), None => format!("已同步 {file:?}") };
        self.context.report(&line, |view| {
            view.phase = "syncing".into();
            view.current_file = Some(file.into());
            view.completed += 1;
            if error.is_some() { view.failed += 1; }
        }).await
    }
    fn cancelled(&self) -> bool { self.context.is_cancelled() }
    fn publication(&self) -> Result<Box<dyn Send>, String> { self.context.publication().map(|guard| Box::new(guard) as Box<dyn Send>) }
    async fn record(&self, _event: ScanEvent) -> Result<(), String> { Ok(()) }
    async fn begin_log(&self, _instance: &str, _id: &str, _header: &str) -> Result<(), String> { self.context.checkpoint() }
    async fn append_log(&self, _instance: &str, _id: &str, lines: &[String]) -> Result<(), String> { self.context.report(&lines.join("\n"), |_| {}).await }
    // The coordinator, not the internal cache scanner, publishes terminal logs.
    async fn finish_log(&self, _instance: &str, _id: &str, _lines: &[String]) -> Result<(), String> { Ok(()) }
    async fn progress(&self, _instance: &str, file: &str, phase: &str) -> Result<(), String> {
        if phase == "hashing" {
            let now = std::time::Instant::now();
            let should_flush = {
                let mut last = self.last_hashing_flush.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_none_or(|prev| now.duration_since(prev) >= std::time::Duration::from_millis(250)) {
                    *last = Some(now);
                    true
                } else {
                    false
                }
            };
            if should_flush {
                let mut hashed = 0usize;
                let mut total = 0usize;
                self.context.update_progress(|view| {
                    view.phase = "hashing".into();
                    view.current_file = Some(file.into());
                    view.hashed += 1;
                    hashed = view.hashed;
                    total = view.total;
                })?;
                self.context.report(&format!("已核对 {hashed}/{total} 个模组（{file:?}）"), |_| {}).await
            } else {
                self.context.update_progress(|view| {
                    view.phase = "hashing".into();
                    view.current_file = Some(file.into());
                    view.hashed += 1;
                }).map(|_| ())
            }
        } else {
            self.context.report(&format!("核对 {file:?}"), |view| {
                view.phase = phase.into();
                view.current_file = Some(file.into());
            }).await
        }
    }
}

struct TaskEnrichment { native: Arc<EnrichmentService>, context: Context }
#[async_trait]
impl ModEnrichment for TaskEnrichment {
    fn file_concurrency(&self) -> usize { self.native.file_concurrency() }
    fn provider_policy(&self) -> Option<u8> { self.native.provider_policy() }
    async fn enrich_release_labels(&self, cache: crate::mod_enrichment::ReleaseCache) -> crate::mod_enrichment::ReleaseCache {
        // Scanner's journal cancellation drops the whole buffered batch future.
        self.native.enrich_release_labels(cache).await
    }
    async fn enrich_dependency_names(&self, projects: Vec<crate::mod_enrichment::ProjectName>) -> Result<Vec<crate::mod_enrichment::ProjectName>, String> {
        self.context.checkpoint()?;
        tokio::select! {
            biased;
            _ = self.context.cancelled() => Err("操作已取消".into()),
            result = self.native.enrich_dependency_names(projects) => result,
        }
    }
    async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
        self.context.checkpoint()?;
        // No Context.report in this cancellable network future. The scanner
        // awaits all journal writes itself, before draining on cancellation.
        tokio::select! {
            biased;
            _ = self.context.cancelled() => Err("操作已取消".into()),
            result = self.native.enrich_file(input) => result,
        }
    }
    async fn enrich_files(&self, inputs: Vec<EnrichmentInput>) -> Vec<Result<EnrichmentOutput, String>> {
        self.native.enrich_files(inputs).await
    }
}

fn api_error(message: String) -> ApiError { ApiError::Mods(ModsError::Io(message)) }

pub(super) async fn sync(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<(StatusCode, Json<View>), ApiError> {
    Ok((StatusCode::ACCEPTED, Json(state.app.request_mod_operation(&id, Kind::Sync, "manual").await?)))
}

pub(super) async fn diagnose(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<(StatusCode, Json<View>), ApiError> {
    Ok((StatusCode::ACCEPTED, Json(state.app.request_mod_operation(&id, Kind::Diagnose, "manual").await?)))
}

pub(super) async fn status(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let ops = state.app.mod_operations();
    let sync = match ops.tasks.current(&id, Kind::Sync) { Some(view) => Some(view), None => ops.native.last_task(&ctx, Kind::Sync).await.map_err(api_error)? };
    let diagnosis = match ops.tasks.current(&id, Kind::Diagnose) { Some(view) => Some(view), None => ops.native.last_task(&ctx, Kind::Diagnose).await.map_err(api_error)? };
    Ok(Json(json!({"sync":sync,"diagnosis":diagnosis,"syncing_mod_info":ops.tasks.is_syncing(&id)})))
}

pub(super) async fn report(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let report = state.app.mod_operations().native.diagnostic(&ctx).await.map_err(api_error)?;
    Ok(Json(json!({"report":report})))
}

pub(super) async fn cancel(State(state): State<Arc<ModsState>>, Path((id, operation)): Path<(String, String)>) -> Result<Json<View>, ApiError> {
    load_context(&state.app, &id).await?;
    state.app.mod_operations().tasks.cancel(&id, &operation).map(Json)
        .map_err(|message| ApiError::App(AppError::Conflict(message)))
}

pub(super) async fn clear(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    // Keep the lifecycle lease and cleanup alive if the HTTP caller leaves.
    tokio::spawn(async move {
        let _admission = state.app.mod_edit_lease(&id).await?;
        let pinned = state.app.pin_mod_write_instance(&id).await?;
        let ops = state.app.mod_operations();
        state.app.mod_metadata_write(&id, &pinned, |instance| async {
            let ctx = context_from_instance(instance);
            let mut audit = mutations::audit::Audit::begin(&state.app, &id, "mod_metadata_clear").await?;
            let result: Result<_, AppError> = async {
                audit.start_log(&state.app, &id, "清除模组识别缓存\n").await?;
                state.app.record_mod_event(&id, "mod_metadata_clear", "清除模组识别缓存", Some(audit.log.clone()), json!({"log_kind":"scan","unified_operation_id":audit.id()})).await?;
                if let Err(error) = ops.native.clear(&ctx).await {
                    audit.warning("metadata_clear_outcome_unknown");
                    return Err(AppError::Invalid(error));
                }
                audit.changed("mod-metadata", "mod-metadata", "clear_metadata");
                audit.changed("mod-diagnostics", "mod-diagnostics", "clear_metadata");
                Ok(Json(json!({"cleared":true,"log_id":audit.log,"unified_operation_id":audit.id(),"mod_files_changed":false})))
            }.await;
            if result.is_err() { audit.rejected(&ApiError::App(AppError::Unavailable)); }
            audit.close_log(&state.app, &id).await;
            audit.finish(&state.app).await;
            result
        }).await.map_err(ApiError::App)
    }).await.map_err(|_| ApiError::App(AppError::Unavailable))?
}

pub(super) async fn information(State(state): State<Arc<ModsState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let ops = state.app.mod_operations();
    let rows = ops.native.records(&ctx).await.map_err(api_error)?;
    let diagnostic = ops.native.diagnostic(&ctx).await.map_err(api_error)?;
    let dir = ctx.mods_dir();
    let names = tokio::task::spawn_blocking(move || physical_names(&dir)).await
        .map_err(|error| api_error(error.to_string()))?.map_err(api_error)?;
    let mut mods = Vec::new();
    for row in &rows {
        if !names.contains(&row.file) || row.enrichment.checked_ms.is_none() || row.enrichment.fetch_error.is_some() { continue; }
        let path = ctx.mods_dir().join(&row.file);
        let stat = match std::fs::symlink_metadata(&path) { Ok(stat) if stat.is_file() && !stat.file_type().is_symlink() => stat, _ => continue };
        let mtime_ns = stat.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map(|time| time.as_nanos().min(i64::MAX as u128) as i64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ctime_ns = stat.ctime().saturating_mul(1_000_000_000).saturating_add(stat.ctime_nsec());
            if row.inode.is_some_and(|inode| inode != stat.ino()) || row.ctime_ns != Some(ctime_ns) { continue; }
        }
        if stat.len() != row.size || mtime_ns != Some(row.mtime_ns) { continue; }
        let diagnosis = diagnostic.as_ref().and_then(|report| report["mods"].as_array()).and_then(|rows| rows.iter().find(|item| item["file"] == row.file)).cloned();
        let icon_url = row.enrichment.icon_asset_key.as_ref().map(|key| format!("/api/instances/{}/mod-assets/{key}", ctx.id));
        let meta = &row.metadata;
        let mut facts: Vec<_> = row.enrichment.file_metadata.iter().filter_map(|matched| crate::mod_platform::verified_file_facts(matched, &row.hashes.sha1, &row.hashes.sha512, row.size).map(|facts| (matched, facts))).collect();
        facts.sort_by_key(|(matched, _)| if matched.provider == EnrichProvider::Modrinth { 0 } else { 1 });
        let environment = facts.iter().find_map(|(_, facts)| facts.environment.clone()).or_else(|| meta.environment.map(|env| match env { ModEnvironment::Client => "client".into(), ModEnvironment::Server => "server".into(), ModEnvironment::Both => "both".into() }));
        // Display labels may include project-level metadata; only exact side
        // evidence (or a loader-coherent descriptor) admits a batch target.
        let verified_client_only = diagnosis.as_ref().map_or_else(|| {
            let matches: Vec<_> = row.enrichment.file_metadata.iter().collect();
            crate::mod_platform::assess(&matches, &row.hashes.sha1, &row.hashes.sha512, row.size, meta,
                &ctx.mc_version, ctx.loader, ctx.loader_version.as_deref()).environment == Some(ModEnvironment::Client)
        }, |entry| entry["environment"] == "client");
        mods.push(json!({
            "file":row.file,"name":row.enrichment.title.as_ref().or(meta.name.as_ref()),"mod_id":meta.mod_id,"version":meta.version,
            "verified_modrinth_release":facts.iter().find(|(m,_)| m.provider == EnrichProvider::Modrinth)
                .map(|(m,_)| json!({"version_number":m.modrinth_release_number()})),
            "catalog_projects":row.enrichment.catalog_projects,
            "upgrade_projects":facts.iter().map(|(m,_)| json!({"provider":m.provider.as_str(),"project_id":m.project_id})).collect::<Vec<_>>(),
            "authors":meta.authors,"description":row.enrichment.summary.as_ref().or(meta.description.as_ref()),"enabled":row.enabled,
            "disabled_by":if row.enabled { None } else { Some(if row.platform { "platform" } else { "user" }) },
            "disabled_reason":if row.enabled { None } else { Some(if row.platform { "platform" } else { "user" }) },
            "environment":environment,"verified_client_only":verified_client_only,"size":row.size,"hashes":row.hashes,"sha256":row.hashes.sha256,
            "is_bridge":row.is_bridge,"toggleable":ctx.writable() && !row.is_bridge,"deletable":ctx.writable() && !row.is_bridge,
            "icon_url":icon_url,"platforms":row.enrichment.platforms,"preferred_provider":row.enrichment.preferred_provider,
            "provider_title":row.enrichment.title,"provider_summary":row.enrichment.summary,"provider_author":row.enrichment.author,
            "provider_url":row.enrichment.provider_url,"provider":row.enrichment.provider,"provider_mod_id":row.enrichment.provider_mod_id,
            "provider_file_id":row.enrichment.provider_file_id,"mc_range":meta.mc_range,"loader_range":meta.loader_range,
            "parse_error":meta.parse_error,"synced_ms":row.enrichment.checked_ms,"diagnosis":diagnosis,
            "metadata_assessment":diagnosis.as_ref().and_then(|value| value.get("metadata_assessment")),
            "dependencies":diagnosis.as_ref().and_then(|value| value.get("dependencies")).cloned().unwrap_or(json!([])),
            "compatible":diagnosis.as_ref().and_then(|value| value.get("compatible")),
        }));
    }
    let settings = crate::relation_settings::RelationSettings::from_store(state.app.config_store().as_ref()).await;
    dependency_views::attach(&mut mods, &rows, diagnostic.as_ref(), settings);
    let pending = names.len().saturating_sub(mods.len());
    Ok(Json(json!({"instance_id":id,"mc_version":ctx.mc_version,"loader":ctx.loader,"loader_version":ctx.loader_version,"mods":mods,"mods_dir_exists":ctx.mods_dir().is_dir(),"counts":{"total":names.len(),"pending":pending,"synced":mods.len(),"enabled":names.iter().filter(|name| name.ends_with(".jar")).count(),"disabled_user":names.iter().filter(|name| name.ends_with(".jar.disabled")).count(),"disabled_platform":names.iter().filter(|name| name.ends_with(".jar.client-only-disabled")).count()},"diagnostic":diagnostic,"syncing_mod_info":ops.tasks.is_syncing(&id)})))
}

pub(super) async fn asset(State(state): State<Arc<ModsState>>, Path((id, key)): Path<(String, String)>) -> Result<Response, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    let cache = state.app.mod_operations().native.cache(&ctx, false).await.map_err(api_error)?.ok_or(ApiError::Mods(ModsError::NotFound))?;
    let Some((mime, bytes)) = cache.scanner.get_asset(&key).await? else { return Err(ApiError::Mods(ModsError::NotFound)); };
    let etag = format!("\"{key}\"");
    Ok((StatusCode::OK, [
        (header::CONTENT_TYPE, HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))),
        (header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=31536000, immutable")),
        (header::ETAG, HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"\""))),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
    ], Body::from(bytes)).into_response())
}

/// Explicit provider requests never fall through to another namespace. Without a
/// preference from the caller, prefer MR then CF. Catalog-only evidence may
/// select a description, never an installed release or an upgrade target.
fn description_project<'a>(row: &'a CachedFile, requested: Option<&str>) -> Result<(EnrichProvider, &'a str), ApiError> {
    let providers: &[EnrichProvider] = match requested {
        None => &[EnrichProvider::Modrinth, EnrichProvider::CurseForge],
        Some("modrinth") => &[EnrichProvider::Modrinth],
        Some("curseforge") => &[EnrichProvider::CurseForge],
        Some(_) => return Err(ApiError::Mods(ModsError::Invalid("平台不受支持".into()))),
    };
    for &provider in providers {
        let mut ids = row.enrichment.file_metadata.iter().filter(|m| m.provider == provider
            && crate::mod_platform::verified_file_facts(m, &row.hashes.sha1, &row.hashes.sha512, row.size).is_some())
            .map(|m| m.project_id.as_str())
            .chain(row.enrichment.catalog_projects.iter().filter(|p| p.provider == provider).map(|p| p.project_id.as_str()));
        if let Some(id) = ids.next() {
            if ids.all(|other| other == id) { return Ok((provider, id)); }
        }
    }
    Err(ApiError::Mods(ModsError::NotAssociated))
}

pub(super) async fn description(State(state): State<Arc<ModsState>>, Path((id, file)): Path<(String, String)>, Query(query): Query<DescriptionQuery>) -> Result<Json<crate::mod_enrichment::ModDescription>, ApiError> {
    let ctx = load_context(&state.app, &id).await?;
    sanitize_file(&file)?;
    let ops = state.app.mod_operations();
    let cache = ops.native.cache(&ctx, false).await.map_err(api_error)?.ok_or(ApiError::Mods(ModsError::NotAssociated))?;
    let rows = cache.scanner.list_files(&id).await?;
    let row = rows.into_iter().find(|row| row.file == file).ok_or(ApiError::Mods(ModsError::NotFound))?;
    let path = resolve_mod_file(&ctx, &file)?;
    let actual = tokio::task::spawn_blocking(move || crate::mod_scanner::hash_file_sha512(&path)).await.map_err(|error| api_error(error.to_string()))?.map_err(|error| api_error(error.to_string()))?;
    if actual != row.hashes.sha512 { return Err(ApiError::Mods(ModsError::Invalid("文件已变化，请先更新模组信息".into()))); }
    let (provider, project_id) = description_project(&row, query.provider.as_deref())?;
    Ok(Json(cache.enrichment.fetch_description(provider, project_id).await.map_err(|error| ApiError::Mods(ModsError::Enrichment(error)))?))
}

pub(super) async fn download(
    State(state): State<Arc<ModsState>>,
    Path((id, file)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    use tokio::io::AsyncReadExt as _;
    let ctx = load_context(&state.app, &id).await?;
    let path = resolve_mod_file(&ctx, &file)?;
    let (std_file, size) = tokio::task::spawn_blocking(move || -> Result<(std::fs::File, u64), ModsError> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let opened = options.open(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ModsError::NotFound,
            _ => ModsError::Io(error.to_string()),
        })?;
        let meta = opened.metadata().map_err(|error| ModsError::Io(error.to_string()))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(ModsError::Invalid("目标不是有效的普通模组文件".into()));
        }
        Ok((opened, meta.len()))
    })
    .await
    .map_err(|error| api_error(error.to_string()))??;

    let stream = futures_util::stream::try_unfold(
        (tokio::fs::File::from_std(std_file), size),
        |(mut handle, left)| async move {
            if left == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            let want = left.min(64 * 1024) as usize;
            let mut buf = vec![0u8; want];
            let n = handle.read(&mut buf).await?;
            if n == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "file changed"));
            }
            buf.truncate(n);
            Ok(Some((buf, (handle, left - n as u64))))
        },
    );

    let ascii_name: String = file
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(180)
        .collect();
    let encoded_name: String = file.as_bytes().iter().map(|b| format!("%{b:02X}")).collect();
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"{ascii_name}\"; filename*=UTF-8''{encoded_name}"
    ))
    .map_err(|_| ApiError::Mods(ModsError::Invalid("模组文件名不合法".into())))?;

    let mut response = Body::from_stream(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_DISPOSITION, disposition);
    headers.insert(header::CONTENT_LENGTH, size.into());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}
pub(super) async fn one(State(state): State<Arc<ModsState>>, Path((id, file)): Path<(String, String)>) -> Result<Json<Value>, ApiError> {
    let Json(body) = information(State(state), Path(id)).await?;
    body["mods"].as_array().and_then(|rows| rows.iter().find(|row| row["file"] == file)).cloned().map(Json).ok_or(ApiError::Mods(ModsError::NotFound))
}

pub(super) async fn retired() -> (StatusCode, Json<Value>) {
    (StatusCode::GONE, Json(json!({"message":"请使用“更新模组信息”或“模组信息分析”"})))
}


#[cfg(test)]
mod tests;

#[cfg(test)]
mod provider_policy_tests {
    use super::*;
    use crate::config::ConfigValue;
    use crate::mod_enrichment::{HttpResponse, HttpTransport, TransportError};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PolicyTransport(AtomicUsize);
    #[async_trait]
    impl HttpTransport for PolicyTransport {
        async fn post_json(&self, url: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
            assert!(url.ends_with("/version_files"), "disabled CF must never be requested");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse { status: 200, headers: vec![], body: b"{}".to_vec() })
        }
        async fn get(&self, _: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> {
            panic!("unmatched local jars must not fetch remote details/icons");
        }
    }
    struct ForbiddenKeys;
    impl ApiKeyProvider for ForbiddenKeys {
        fn curseforge_api_key(&self) -> Option<String> { panic!("disabled CF credentials accessed") }
    }

    #[tokio::test]
    async fn schema_provider_policy_allows_native_local_sync_and_dependent_diagnosis_without_cf_key() {
        for mr_enabled in [false, true] {
            let (_base, app, _store, _temp) = crate::api_mods::tests::http_fixture().await;
            app.config_store().set("fetcher", "mods_modrinth_enabled", ConfigValue::Boolean(mr_enabled)).await.unwrap();
            app.config_store().set("fetcher", "mods_curseforge_enabled", ConfigValue::Boolean(false)).await.unwrap();
            let ctx = load_context(&app, "inst").await.unwrap();
            let ops = app.mod_operations();
            let cache = ops.native.cache(&ctx, true).await.unwrap().unwrap();
            assert_eq!(cache.enrichment.config().modrinth_enabled, mr_enabled);
            assert!(!cache.enrichment.config().curseforge_enabled);
            let transport = Arc::new(PolicyTransport(AtomicUsize::new(0)));
            let enrichment = Arc::new(EnrichmentService::new(cache.enrichment.config().clone()).unwrap()
                .with_transport(transport.clone()).with_api_keys(Arc::new(ForbiddenKeys)));
            ops.native.handles.lock().await.insert("inst".into(), Arc::new(Cache {
                scanner: cache.scanner.clone(), enrichment, keys: cache.keys.clone(), directory: cache.directory.clone(),
            }));
            app.request_mod_operation("inst", Kind::Diagnose, "policy-test").await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(10), ops.tasks.wait_idle()).await.unwrap();
            let sync = ops.tasks.current("inst", Kind::Sync).unwrap();
            let diagnosis = ops.tasks.current("inst", Kind::Diagnose).unwrap();
            assert_eq!(sync.status, Status::Succeeded, "{sync:?}");
            assert_eq!(diagnosis.status, Status::Succeeded, "{diagnosis:?}");
            assert_eq!(sync.hashed, 3);
            assert_eq!(transport.0.load(Ordering::SeqCst), if mr_enabled { 3 } else { 0 });
            let rows = ops.native.records(&ctx).await.unwrap();
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|row| row.enrichment.fetch_error.is_none()
                && row.enrichment.checked_ms.is_some() && row.enrichment.platforms.is_empty()
                && row.metadata.mod_id.is_some() && !row.hashes.sha512.is_empty()));
            assert!(ops.native.diagnostic(&ctx).await.unwrap().is_some());
        }
    }
}
