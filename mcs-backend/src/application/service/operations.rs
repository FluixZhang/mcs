//! Operation read/delete facade. No executor, cancellation or process ownership here.
use super::*;
use crate::application::operation::*;
use crate::instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular};
use std::{io, os::fd::AsRawFd};

impl Application {
    pub(crate) fn workspace_revision(&self) -> u64 { self.store.workspace_revision() }

    pub(crate) async fn workspace_rows(&self, actor: String, requested: Option<String>) -> Result<crate::application::store::WorkspaceRows, AppError> {
        // The supervisor already reconciles at 100ms. A read must never drive it.
        let mut rows = self.store.workspace_rows(actor, requested).await?;
        for instance in &mut rows.instances { normalize_synthetic_origin(&mut instance.metadata); }
        let selected = rows.instances.iter().find(|i| Some(&i.metadata.id) == rows.selected_instance_id.as_ref());
        let active_run = if let Some(id) = &rows.selected_instance_id {
            self.active.lock().await.get(id).map(|run| run.id.clone())
        } else { None };
        for op in rows.recent_operations.iter_mut().chain(rows.lifecycle_operation.iter_mut()) {
            self.project_executor_capabilities(op, selected);
            if op.kind == "run" && (selected.is_some_and(|i| i.recovery_required) || active_run.as_ref() == Some(&op.source_id)) {
                op.capabilities.delete = false;
            }
        }
        Ok(rows)
    }

    /// Adapter-only snapshot: no lifecycle reconciliation/gate recursion.
    pub(crate) async fn operation_snapshot(&self,instance:&str,id:&str)->Result<OperationDetail,AppError> {
        Ok(self.store.operation_detail(instance,id).await?)
    }
    /// Executors call this before publication and persist Finished only after all
    /// owned writes/log footers have drained. SQLite refuses writes during cleanup.
    /// Does not acquire the lifecycle gate: callers may already hold its lease.
    pub async fn persist_operation(&self, operation: Operation) -> Result<(), AppError> {
        self.store.save_operation(operation).await.map_err(Into::into)
    }

    fn project_executor_capabilities(&self,op:&mut Operation,instance:Option<&StoredInstance>) {
        if let Some(ops)=self.mod_operations.get() {
            if let Some(instance)=instance { ops.additions.refresh_batch_operation_capabilities(op,instance); ops.additions.refresh_local_operation_capabilities(op,instance); }
            let kind=match op.kind.as_str() { "mod_sync"=>Some(crate::mod_operations::Kind::Sync),"mod_diagnose"=>Some(crate::mod_operations::Kind::Diagnose),_=>None };
            if let Some(kind)=kind {
                let cancel=ops.tasks.current(&op.instance_id,kind).is_some_and(|v|v.id==op.source_id && v.active() && !v.cancel_requested && !matches!(v.phase.as_str(),"saving"|"publishing"));
                if !cancel { op.capabilities.cancel_url=None; op.capabilities.cancel_action=None; }
            }
        } else { op.capabilities.cancel_url=None; op.capabilities.cancel_action=None; }
    }

    pub async fn operations(&self, query: OperationQuery) -> Result<OperationPage, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        if let Some(instance) = &query.instance_id { self.store.get_instance(instance).await?; }
        let mut page = self.store.list_operations(query).await?;
        let instances: HashMap<_,_> = self.store.list_instances().await?.into_iter().map(|i|(i.metadata.id.clone(),i)).collect();
        let active = self.active.lock().await;
        for op in &mut page.items {
            self.project_executor_capabilities(op,instances.get(&op.instance_id));
            if op.kind=="run" && (instances.get(&op.instance_id).is_some_and(|i|i.recovery_required)
                || active.get(&op.instance_id).is_some_and(|run|run.id==op.source_id)) { op.capabilities.delete=false; }
        }
        Ok(page)
    }

    pub async fn operation_for_actor(&self, instance:&str,id:&str,actor:&str)->Result<OperationDetail,AppError> {
        let detail=self.operation(instance,id).await?;
        if detail.operation.owner_sub.as_deref().is_some_and(|owner|owner!=actor) { return Err(AppError::NotFound); }
        Ok(detail)
    }

    pub async fn operation(&self, instance: &str, id: &str) -> Result<OperationDetail, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let record = self.store.get_instance(instance).await?;
        let mut detail = self.store.operation_detail(instance,id).await?;
        self.project_executor_capabilities(&mut detail.operation,Some(&record));
        if detail.operation.kind=="run" && (record.recovery_required
            || self.active.lock().await.get(instance).is_some_and(|run|run.id==detail.operation.source_id)) { detail.operation.capabilities.delete=false; }
        Ok(detail)
    }

    pub async fn operation_activity(&self) -> Result<ActivitySummary, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        Ok(self.store.activity_summary().await?)
    }

    pub async fn operation_activity_scoped(&self, query:ActivityQuery)->Result<ActivitySummary,AppError> {
        let _guard=self.gate.lock().await; self.reconcile().await?;
        if let Some(instance)=&query.instance_id { self.store.get_instance(instance).await?; }
        Ok(self.store.scoped_activity_summary(query).await?)
    }

    /// Walk terminal records by stable sequence (not offset). Release the gate
    /// between records so a large clear cannot starve supervision or live work.
    pub async fn clear_operation_history(&self, instance: String, actor: String) -> Result<ClearHistoryResult, AppError> {
        let _lease = self.mutation_lease(&instance)?;
        let through = {
            let _guard = self.gate.lock().await;
            self.writable()?;
            self.reconcile().await?;
            self.store.get_instance(&instance).await?;
            self.store.list_events(&instance, 1).await?.first().map(|e| e.id)
        };
        let mut query = OperationQuery { instance_id: Some(instance.clone()), actor_sub: Some(actor.clone()),
            status: Some(OperationStatus::Finished), ..Default::default() };
        let mut result = ClearHistoryResult::default();
        loop {
            let page = self.store.list_operations(query.clone()).await?;
            for op in page.items {
                match self.delete_operation_as(&op.instance_id, &op.id, Some(&actor), true).await {
                    Ok(Some(events)) => { result.cleared_operations += 1; result.cleared_events += events; }
                    Ok(None) => result.skipped_operations += 1,
                    Err(AppError::NotFound) => {} // Concurrent clear already removed it.
                    Err(e) => return Err(e),
                }
            }
            query.before = page.next_before;
            if query.before.is_none() { break; }
        }
        if let Some(through) = through {
            let _guard = self.gate.lock().await;
            self.writable()?;
            let record = self.store.get_instance(&instance).await?;
            // Without reliable writer ownership, leave legacy evidence for retry.
            if !record.recovery_required && !self.mod_operations.get().is_some_and(|ops| ops.tasks.busy(&instance) || ops.additions.busy(&instance)) {
                let active = self.active.lock().await.contains_key(&instance);
                let live_log = self.manager.current_run_log(&instance).await.map(|info| info.id);
                if !active || live_log.is_some() {
                    result.cleared_events += self.store.clear_legacy_events(&instance, through, live_log).await?;
                }
            }
        }
        Ok(result)
    }

    pub async fn delete_operation_for_actor(&self, instance:&str,id:&str,actor:&str)->Result<(),AppError> {
        self.delete_operation_as(instance,id,Some(actor),false).await.map(|_| ())
    }
    pub async fn delete_operation(&self, instance: &str, id: &str) -> Result<(), AppError> {
        self.delete_operation_as(instance,id,None,false).await.map(|_| ())
    }
    async fn delete_operation_as(&self, instance: &str, id: &str, actor:Option<&str>, bulk:bool) -> Result<Option<usize>, AppError> {
        let _lease = self.mutation_lease(instance)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let instance_record = self.store.get_instance(instance).await?;
        // Conservative admission: no cleanup while an executor still owns any
        // instance-local writer (including publication, footer or cancellation).
        if self.mod_operations.get().is_some_and(|ops| ops.tasks.busy(instance) || ops.additions.busy(instance)) {
            if bulk { return Ok(None); }
            return Err(AppError::Conflict("请先等待实例操作完全退出，再删除操作记录".into()));
        }
        let detail = self.store.operation_detail(instance,id).await?;
        if actor.is_some_and(|actor|detail.operation.owner_sub.as_deref().is_some_and(|owner|owner!=actor)) { return Err(AppError::NotFound); }
        if detail.operation.kind=="run" && (instance_record.recovery_required
            || self.active.lock().await.get(instance).is_some_and(|run|run.id==detail.operation.source_id)) {
            if bulk { return Ok(None); }
            return Err(AppError::Conflict("运行所有权仍未确认；请先停止或完成显式恢复，再删除该运行记录".into()));
        }
        let mut operation = self.store.prepare_operation_delete(instance,id).await?;
        // Bulk history cleanup leaves the independent runtime-log collection intact.
        if bulk { operation.logs.retain(|log| log.kind != "run"); }
        let workspace_root = self.config.database_path.parent().ok_or(AppError::Unavailable)?.join("operation-workspaces");
        let executor=self.mod_operations.get().cloned();
        let result = tokio::task::spawn_blocking(move || {
            if let Some(executor)=executor { executor.additions.cleanup_batch_operation(&instance_record,&operation)?; executor.additions.cleanup_local_operation(&instance_record,&operation)?; }
            cleanup_owned(&instance_record.metadata.instance_dir, &workspace_root, &operation)
        })
            .await.map_err(|_| AppError::Unavailable);
        let success = matches!(result, Ok(Ok(())));
        let events = self.store.complete_operation_delete(instance,id,success).await?;
        if !success { return Err(AppError::Conflict("操作专属资源清理未完成，记录已保留；请处理权限或链接问题后重试删除".into())); }
        Ok(Some(events))
    }
}

fn optional_child(parent: &File, name: &str) -> io::Result<Option<File>> {
    match open_relative(parent,name.as_ref(),libc::O_RDONLY|libc::O_DIRECTORY|libc::O_NOFOLLOW) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn unlink_owned_log(root: &File, dirs: &[&str], name: &str) -> io::Result<()> {
    let mut current: Option<File> = None;
    for dir_name in dirs {
        let parent = current.as_ref().unwrap_or(root);
        let Some(next) = optional_child(parent, dir_name)? else { return Ok(()); };
        current = Some(next);
    }
    let parent = current.as_ref().unwrap_or(root);
    let file = match open_relative(parent, name.as_ref(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    require_single_link_regular(&file)?;
    let cname = CString::new(name).map_err(io::Error::other)?;
    if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::NotFound { return Err(e); }
    }
    parent.sync_all()
}

fn cleanup_owned(instance: &Path, workspaces: &Path, operation: &Operation) -> io::Result<()> {
    let root = open_directory_nofollow(instance)?;
    for log in operation.logs.iter().filter(|log| log.owned) {
        let name = format!("{}.log", log.id);
        match log.kind.as_str() {
            "run" => {
                if !crate::instance::manager::valid_run_log_id(&log.id) {
                    return Err(io::Error::other("invalid owned log ID"));
                }
                unlink_owned_log(&root, &[".mcs", "runs"], &name)?;
            }
            "scan" => {
                if !crate::application::model::valid_scan_log_id(&log.id) {
                    return Err(io::Error::other("invalid owned log ID"));
                }
                let category = crate::application::model::operation_log_subdir(&log.id);
                unlink_owned_log(
                    &root,
                    &[crate::application::model::SCAN_LOG_DIR, crate::application::model::OPERATIONS_SUBDIR, category],
                    &name,
                )?;
                unlink_owned_log(
                    &root,
                    &[crate::application::model::SCAN_LOG_DIR, crate::application::model::LEGACY_SCAN_LOG_SUBDIR],
                    &name,
                )?;
            }
            _ => return Err(io::Error::other("unsupported owned log")),
        }
    }
    // The ONLY workspace namespace admitted by this API. Legacy/shared staging
    // is intentionally not recursively deleted; adapters must migrate ownership.
    operation.validate().map_err(io::Error::other)?;
    let workspace_root=match open_directory_nofollow(workspaces) {
        Ok(file)=>file, Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(()), Err(e)=>return Err(e),
    };
    if optional_child(&workspace_root,&operation.id)?.is_none() { return Ok(()); }
    // Parent is pinned; Rust's Unix recursive removal does not follow child links.
    let path=PathBuf::from(format!("/proc/self/fd/{}",workspace_root.as_raw_fd())).join(&operation.id);
    std::fs::remove_dir_all(path)?;
    workspace_root.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn run_cleanup_only_removes_owned_managed_log_not_minecraft_or_legacy_logs() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        for directory in [".mcs/runs", "logs/runs"] {
            std::fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        for name in [".mcs/runs/1.log", ".mcs/runs/2.log", "logs/runs/1.log", "logs/latest.log"] {
            std::fs::write(root.path().join(name), b"log").unwrap();
        }
        let mut op = Operation::new("one", "run", "run", "start", "1");
        op.finish("succeeded", json!({}), "2");
        op.logs = vec![OperationLog { kind: "run".into(), id: "1".into(), owned: true }];
        cleanup_owned(root.path(), workspace.path(), &op).unwrap();
        assert!(!root.path().join(".mcs/runs/1.log").exists());
        for name in [".mcs/runs/2.log", "logs/runs/1.log", "logs/latest.log"] {
            assert_eq!(std::fs::read(root.path().join(name)).unwrap(), b"log");
        }
    }

    #[test]
    fn operation_cleanup_removes_only_owned_resources() {
        let root=tempfile::tempdir().unwrap();
        let workspace=tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".mcs/operations/sync")).unwrap();
        std::fs::create_dir_all(root.path().join("mods")).unwrap();
        std::fs::write(root.path().join("mods/installed.jar"),b"keep").unwrap();
        let owned=root.path().join(".mcs/operations/sync/modsync-1-1.log");
        let shared=root.path().join(".mcs/operations/sync/modsync-1-2.log");
        std::fs::write(&owned,b"log").unwrap(); std::fs::write(&shared,b"keep").unwrap();
        let mut op=Operation::new("one","sync","task","sync","1");
        op.finish("succeeded",json!({}),"2");
        op.logs=vec![OperationLog{kind:"scan".into(),id:"modsync-1-1".into(),owned:true},OperationLog{kind:"scan".into(),id:"modsync-1-2".into(),owned:false}];
        let scratch=workspace.path().join(&op.id);
        std::fs::create_dir(&scratch).unwrap(); std::fs::write(scratch.join("temp"),b"scratch").unwrap();
        cleanup_owned(root.path(),workspace.path(),&op).unwrap();
        assert!(!owned.exists()); assert!(!scratch.exists()); assert!(shared.exists());
        assert_eq!(std::fs::read(root.path().join("mods/installed.jar")).unwrap(),b"keep");
        cleanup_owned(root.path(),workspace.path(),&op).unwrap();
    }

    #[test]
    fn operation_cleanup_rejects_links_and_is_retryable() {
        let root=tempfile::tempdir().unwrap(); let outside=tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("modsync-1-1.log"),b"keep").unwrap();
        std::fs::create_dir(root.path().join(".mcs")).unwrap();
        symlink(outside.path(),root.path().join(".mcs/operations")).unwrap();
        let mut op=Operation::new("one","sync","task","sync","1");
        op.finish("succeeded",json!({}),"2");
        op.logs.push(OperationLog{kind:"scan".into(),id:"modsync-1-1".into(),owned:true});
        assert!(cleanup_owned(root.path(),&root.path().join("missing"),&op).is_err());
        assert_eq!(std::fs::read(outside.path().join("modsync-1-1.log")).unwrap(),b"keep");
        std::fs::remove_file(root.path().join(".mcs/operations")).unwrap();
        cleanup_owned(root.path(),&root.path().join("missing"),&op).unwrap();
    }
}
