//! Narrow terminal-operation cleanup: exact stage IDs, never journals/history/cache.
use super::runtime::*;
use super::super::Service;
use crate::application::{StoredInstance,Operation,OperationStatus};
use std::{fs::File,io,os::unix::fs::MetadataExt,collections::BTreeSet};

impl Service {
    pub(super) fn batch_operation_resource_ids(&self,instance:&StoredInstance,root:&File,batch:&str,actor:&str)->Result<Vec<String>,String> {
        if let Some(live)=self.batches.live.lock().unwrap().get(batch) {
            let record=live.record.lock().unwrap();
            if !record.matches(instance,root,actor) { return Err("batch resource identity mismatch".into()); }
            return Ok(record.staging_task_ids.clone());
        }
        let dir=crate::api_mods::additions::storage::StorageDir::open_with_root(root,false).map_err(|e|e.to_string())?.ok_or("batch history unavailable")?;
        let record:Record=dir.read_json(&format!("batch-{batch}.json"),RECORD_CAP as u64).map_err(|e|e.to_string())?.ok_or("batch history unavailable")?;
        if record.batch_id!=batch || !record.matches(instance,root,actor) { return Err("batch resource identity mismatch".into()); }
        Ok(record.staging_task_ids)
    }

    /// Caller holds the application's lifecycle gate. Never wait on plan_lock:
    /// an admission holding it may itself be waiting for that lifecycle gate.
    pub(crate) fn cleanup_batch_operation(&self,instance:&StoredInstance,op:&Operation)->io::Result<()> {
        if op.kind!="mod_install_batch" { return Ok(()); }
        if op.status!=OperationStatus::Finished || self.busy(&op.instance_id) { return Err(io::Error::other("batch writer still owns resources")); }
        let lock=self.plan_lock(&op.instance_id);
        let _guard=lock.try_lock().map_err(|_|io::Error::other("batch admission in progress"))?;
        let actor=op.owner_sub.as_deref().ok_or_else(||io::Error::other("batch resource owner missing"))?;
        let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)?;
        let meta=root.metadata()?;
        let identity=&op.context["instance_identity"];
        if identity["created_at"].as_str()!=Some(instance.metadata.created_at.as_str())
            || identity["dev"].as_u64()!=Some(meta.dev()) || identity["ino"].as_u64()!=Some(meta.ino()) { return Err(io::Error::other("batch resource incarnation mismatch")); }
        if self.batches.live.lock().unwrap().get(&op.source_id).is_some_and(|batch| {
            let record=batch.record.lock().unwrap(); record.worker_active || batch.staging.lock().unwrap().is_some()
        }) { return Err(io::Error::other("batch staging lease remains live")); }
        let journal=crate::api_mods::additions::storage::load_commit_journal_with_root(&root).map_err(io::Error::other)?;
        if journal.as_ref().is_some_and(|j|j.in_progress) { return Err(io::Error::other("publication recovery remains pending")); }
        let mut ids:BTreeSet<String>=op.context["staging_task_ids"].as_array().ok_or_else(||io::Error::other("batch resource manifest missing"))?
            .iter().map(|id|id.as_str().map(str::to_owned).ok_or_else(||io::Error::other("invalid stage resource ID"))).collect::<Result<_,_>>()?;
        // When source history still exists, revalidate its owner and exact binding.
        let dir=crate::api_mods::additions::storage::StorageDir::open_with_root(&root,false)?;
        if let Some(record)=dir.as_ref().map(|d|d.read_json::<Record>(&format!("batch-{}.json",op.source_id),RECORD_CAP as u64)).transpose()?.flatten() {
            if record.batch_id!=op.source_id || !record.matches(instance,&root,actor) { return Err(io::Error::other("batch record binding mismatch")); }
            ids.extend(record.staging_task_ids);
        }
        crate::api_mods::additions::staging::cleanup_operation_tasks(&root,&ids)
    }
}
