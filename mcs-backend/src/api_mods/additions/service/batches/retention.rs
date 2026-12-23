//! Bounded durable request history, independent of artifact staging. The global
//! index is private metadata under instances_root, never exposed by GET.
use super::{runtime::*, types::BatchPhase};
use crate::api_mods::additions::storage::StorageDir;
use serde::{Deserialize, Serialize};
use std::{fs::File, os::unix::fs::MetadataExt, path::PathBuf};

pub(super) const MAX_LIVE: usize = 32;
pub(super) const MAX_INSTANCE_LIVE: usize = 4;
pub(super) const MAX_BATCH_REQUESTS: usize = 128; // last slot reserved for cancellation
const MAX_HISTORY: usize = 128;
const MAX_INSTANCE_HISTORY: usize = 32;
const MAX_REQUESTS: usize = 8192;
const MAX_INSTANCE_REQUESTS: usize = 1024;
const HISTORY_MS: u64 = 24 * 60 * 60 * 1000;
const LEDGER_CAP: usize = 2 * 1024 * 1024;
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Ledger { entries: Vec<Entry> }
#[derive(Serialize, Deserialize)]
struct Entry {
    batch_id: String, instance_id: String, created_at: String, root: PathBuf, dev: u64, ino: u64,
    runtime_id: String, reserved: bool, keep_until_ms: u64, requests: Vec<String>,
}
impl super::super::Service {
    fn retention_dir(&self) -> Result<StorageDir, String> {
        let app = self.app()?;
        StorageDir::open(&app.config().instances_root, true).map_err(|e| e.to_string())?.ok_or_else(|| "无法打开批次接收记录索引".into())
    }
    fn sweep_history(&self, ledger: &mut Ledger, admitted_instance: &str) -> Result<(), String> {
        let now = super::super::now_ms();
        let mut removed = 0usize;
        let mut index = 0usize;
        while index < ledger.entries.len() && removed < 8 {
            let entry = &ledger.entries[index];
            if entry.keep_until_ms > now { index += 1; continue; }
            // Serialize against every task admission/commit in that instance.
            // Our caller already holds its own instance plan lock; never await a
            // different one while holding the ledger (opportunistic sweep only).
            let plan_lock = self.plan_lock(&entry.instance_id);
            let _other_instance = if entry.instance_id != admitted_instance {
                match plan_lock.try_lock() { Ok(guard) => Some(guard), Err(_) => { index += 1; continue; } }
            } else { None };
            if self.busy(&entry.instance_id) { index += 1; continue; }
            if self.batches.live.lock().unwrap().get(&entry.batch_id).is_some_and(|batch| {
                let record = batch.record.lock().unwrap();
                record.worker_active || (record.expires_at_ms > now && !matches!(record.phase,
                    BatchPhase::Completed | BatchPhase::Failed | BatchPhase::Cancelled | BatchPhase::Stale | BatchPhase::Unavailable))
            }) { index += 1; continue; }
            // Deletion is descriptor-relative and only under the original root
            // identity. A replacement instance is never a cleanup destination.
            match crate::instance::manager::open_directory_nofollow(&entry.root) {
                Ok(root) => {
                    let stat = root.metadata().map_err(|e| e.to_string())?;
                    if (stat.dev(), stat.ino()) == (entry.dev, entry.ino) {
                        if let Some(dir) = StorageDir::open_with_root(&root, false).map_err(|e| e.to_string())? {
                            let record = dir.read_json::<Record>(&format!("batch-{}.json", entry.batch_id), RECORD_CAP as u64).map_err(|e| e.to_string())?;
                            if record.as_ref().is_some_and(|r| r.batch_id != entry.batch_id || r.instance_created_at != entry.created_at) {
                                return Err("历史批次身份冲突，拒绝清理".into());
                            }
                            if let Some(record) = &record {
                                if let Some(plan) = &record.plan_id {
                                    if crate::api_mods::additions::storage::load_commit_journal_with_root(&root)?.is_some_and(|j| j.in_progress && j.plan_id == *plan) {
                                        index += 1; continue;
                                    }
                                }
                            }
                            let mut tasks = std::collections::BTreeSet::new();
                            for request in &entry.requests {
                                if let Some(receipt) = dir.read_json::<Receipt>(&format!("request-{request}.json"), 16 * 1024).map_err(|e| e.to_string())? {
                                    if receipt.view.batch_id != entry.batch_id || receipt.instance_created_at != entry.created_at
                                        || (receipt.instance_dev, receipt.instance_ino) != (entry.dev, entry.ino)
                                        || !crate::api_mods::additions::staging::is_valid_task_id(&receipt.view.task_id) {
                                        return Err("历史接收记录身份冲突，拒绝清理".into());
                                    }
                                    tasks.insert(receipt.view.task_id);
                                }
                            }
                            for task_id in tasks {
                                if let Some(mut task) = dir.read_json::<crate::api_mods::additions::types::Task>(&format!("{task_id}.json"), 128 * 1024).map_err(|e| e.to_string())? {
                                    if task.kind != crate::api_mods::additions::types::TaskKind::CommunityBatch
                                        || task.instance_id != entry.instance_id || task.batch_id.as_ref() != Some(&entry.batch_id) { continue; }
                                    // An interrupted raw latest-stage record must not
                                    // outlive its owner link as permanently running.
                                    if task.status.active() {
                                        task.status = crate::api_mods::additions::types::TaskStatus::Failed;
                                        task.phase = "batch_unavailable".into();
                                        task.error = Some("获取阶段进程租约已失效，历史接收记录已到期".into());
                                    }
                                    if dir.read_json::<crate::api_mods::additions::types::Task>("latest-task.json", 128 * 1024).map_err(|e| e.to_string())?.is_some_and(|latest| latest.id == task_id) {
                                        dir.write_json("latest-task.json", &task, 128 * 1024).map_err(|e| e.to_string())?;
                                    }
                                    unlink(&dir, &format!("{task_id}.json"))?;
                                }
                            }
                            if let Some(plan_id) = record.as_ref().and_then(|r| r.plan_id.as_ref()) {
                                let name = format!("plan-{plan_id}.json");
                                if dir.read_json::<crate::api_mods::additions::types::InternalPlan>(&name, RECORD_CAP as u64).map_err(|e| e.to_string())?
                                    .is_some_and(|p| p.source_batch_id.as_ref() == Some(&entry.batch_id) && p.instance_created_at == entry.created_at
                                        && !p.committed && p.execution_task_id.is_none() && p.plan.expires_at_ms <= now) { unlink(&dir, &name)?; }
                            }
                            for request in &entry.requests { unlink(&dir, &format!("request-{request}.json"))?; }
                            unlink(&dir, &format!("batch-{}.json", entry.batch_id))?;
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(format!("历史目录无法安全核对: {error}")),
            }
            ledger.entries.remove(index); removed += 1;
        }
        Ok(())
    }
    pub(super) fn retain_request(&self, instance: &crate::application::StoredInstance, root: &File,
        batch_id: &str, request_id: &str, cancellation: bool) -> Result<(), String> {
        let dir = self.retention_dir()?;
        let mut state = self.batches.retention.lock().unwrap();
        if state.is_none() {
            let ledger = dir.read_json::<Ledger>("retention-index.json", LEDGER_CAP as u64).map_err(outcome_unknown)?.unwrap_or_default();
            if ledger.entries.len() > MAX_HISTORY || ledger.entries.iter().any(|e| e.requests.len() > MAX_BATCH_REQUESTS
                || !super::types::valid_request_id(&e.batch_id) || e.requests.iter().any(|id| !super::types::valid_request_id(id))) {
                return Err("接收记录索引超过限制或格式无效".into());
            }
            *state = Some(ledger);
        }
        let ledger = state.as_mut().unwrap();
        self.sweep_history(ledger, &instance.metadata.id)?;
        let now = super::super::now_ms();
        let found = ledger.entries.iter().position(|e| e.batch_id == batch_id);
        if let Some(index) = found {
            let entry = &mut ledger.entries[index];
            if entry.runtime_id != self.batches.runtime_id || entry.instance_id != instance.metadata.id
                || entry.created_at != instance.metadata.created_at { return Err("接收记录所有权不匹配".into()); }
            if entry.requests.iter().any(|id| id == request_id) { return Err("request_id_conflict".into()); }
            let maximum = MAX_BATCH_REQUESTS - usize::from(!cancellation);
            if entry.requests.len() >= maximum { return Err("本批次接收记录达到上限，请取消后创建新批次".into()); }
            entry.requests.push(request_id.into()); entry.keep_until_ms = now + HISTORY_MS;
        } else {
            let charge = |entry: &Entry| if entry.reserved && entry.runtime_id == self.batches.runtime_id { MAX_BATCH_REQUESTS } else { entry.requests.len() };
            if ledger.entries.len() >= MAX_HISTORY || ledger.entries.iter().filter(|e| e.instance_id == instance.metadata.id).count() >= MAX_INSTANCE_HISTORY
                || ledger.entries.iter().map(charge).sum::<usize>() + MAX_BATCH_REQUESTS > MAX_REQUESTS
                || ledger.entries.iter().filter(|e| e.instance_id == instance.metadata.id).map(charge).sum::<usize>() + MAX_BATCH_REQUESTS > MAX_INSTANCE_REQUESTS {
                return Err("批次历史/接收记录保留配额已满，请等待到期清理".into());
            }
            let metadata = root.metadata().map_err(|e| e.to_string())?;
            ledger.entries.push(Entry { batch_id: batch_id.into(), instance_id: instance.metadata.id.clone(),
                created_at: instance.metadata.created_at.clone(), root: instance.metadata.instance_dir.clone(), dev: metadata.dev(), ino: metadata.ino(),
                runtime_id: self.batches.runtime_id.clone(), reserved: true, keep_until_ms: now + HISTORY_MS, requests: vec![request_id.into()] });
        }
        // A failed save is fail-closed: the reservation stays charged in memory.
        dir.write_json("retention-index.json", ledger, LEDGER_CAP).map_err(outcome_unknown)
    }
    pub(super) fn release_request_reservation(&self, batch_id: &str) {
        let Ok(dir) = self.retention_dir() else { return };
        let mut state = self.batches.retention.lock().unwrap();
        if let Some(ledger) = state.as_mut() {
            if let Some(entry) = ledger.entries.iter_mut().find(|e| e.batch_id == batch_id && e.runtime_id == self.batches.runtime_id) {
                entry.reserved = false;
                let _ = dir.write_json("retention-index.json", ledger, LEDGER_CAP);
            }
        }
    }
}
fn unlink(dir: &StorageDir, name: &str) -> Result<(), String> {
    // StorageDir::path is pinned via /proc/self/fd; leaves are server-generated.
    match std::fs::remove_file(dir.path().join(name)) {
        Ok(()) => Ok(()), Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()), Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{api_mods::additions::{tests::application_fixture, types::secure_random_token}, modpack::ModLoaderType};
    #[tokio::test]
    async fn bounded_receipts_reserve_final_slot_for_cancel_without_any_artifact_staging() {
        let (app,_temp)=application_fixture(ModLoaderType::Fabric).await;
        let svc=&app.mod_operations().additions; let instance=app.get("instance").await.unwrap();
        let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap(); let batch=secure_random_token();
        for _ in 0..MAX_BATCH_REQUESTS-1 { svc.retain_request(&instance,&root,&batch,&secure_random_token(),false).unwrap(); }
        assert!(svc.retain_request(&instance,&root,&batch,&secure_random_token(),false).is_err());
        svc.retain_request(&instance,&root,&batch,&secure_random_token(),true).unwrap();
        assert!(svc.retain_request(&instance,&root,&batch,&secure_random_token(),true).is_err());
        assert!(!instance.metadata.instance_dir.join(".mcs/mod-additions/staging").exists());
        assert_eq!(svc.batches.retention.lock().unwrap().as_ref().unwrap().entries[0].requests.len(),MAX_BATCH_REQUESTS);
        app.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn reserved_receipt_capacity_and_history_count_both_bound_new_batches() {
        let (app,_temp)=application_fixture(ModLoaderType::Fabric).await;
        let svc=&app.mod_operations().additions; let instance=app.get("instance").await.unwrap();
        let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap(); let mut ids=Vec::new();
        for _ in 0..MAX_INSTANCE_REQUESTS/MAX_BATCH_REQUESTS { let id=secure_random_token();svc.retain_request(&instance,&root,&id,&secure_random_token(),false).unwrap();ids.push(id); }
        assert!(svc.retain_request(&instance,&root,&secure_random_token(),&secure_random_token(),false).is_err());
        for id in &ids { svc.release_request_reservation(id); }
        for _ in ids.len()..MAX_INSTANCE_HISTORY { let id=secure_random_token();svc.retain_request(&instance,&root,&id,&secure_random_token(),false).unwrap();svc.release_request_reservation(&id); }
        assert!(svc.retain_request(&instance,&root,&secure_random_token(),&secure_random_token(),false).is_err());
        app.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn history_sweep_is_bounded_and_never_deletes_in_a_replacement_root() {
        let (app,_temp)=application_fixture(ModLoaderType::Fabric).await;
        let svc=&app.mod_operations().additions; let instance=app.get("instance").await.unwrap();
        let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap(); let mut ids=Vec::new();
        for _ in 0..10 { let id=secure_random_token();svc.retain_request(&instance,&root,&id,&secure_random_token(),false).unwrap();svc.release_request_reservation(&id);ids.push(id); }
        let dir=StorageDir::open_with_root(&root,true).unwrap().unwrap();
        dir.write_json(&format!("batch-{}.json",ids[0]),&serde_json::json!({"replacement":"must survive"}),512*1024).unwrap();
        {
            let mut state=svc.batches.retention.lock().unwrap(); let ledger=state.as_mut().unwrap();
            for entry in &mut ledger.entries { entry.keep_until_ms=0; entry.ino=entry.ino.wrapping_add(1); }
            svc.sweep_history(ledger, "").unwrap(); assert_eq!(ledger.entries.len(),2,"at most eight expired batches per sweep");
            assert!(dir.path().join(format!("batch-{}.json",ids[0])).exists());
        }
        app.shutdown().await.unwrap();
    }
    #[tokio::test]
    async fn retirement_reclaims_linked_stage_tasks_and_unconsumed_plan_but_never_pending_journal() {
        use super::super::{tests::{jar,catalog,preview,start,router,upload,wait},types::*};
        use crate::api_mods::additions::{self as additions, types::{InternalPlan,CommitJournal}};
        let _validation=additions::community::lock_validation_fixture().await;
        let (app,_temp)=application_fixture(ModLoaderType::Fabric).await;
        let bytes=jar("selection_root",serde_json::json!({}));
        let (_,_,view)=preview(&app,catalog(&[("Root",&bytes,serde_json::json!([]))])).await;
        let waiting=start(&app,&view).await;
        let (status,body)=upload(&router(app.clone()),&waiting,&secure_random_token(),&bytes).await;
        assert_eq!(status,axum::http::StatusCode::ACCEPTED,"{body}");
        let svc=&app.mod_operations().additions;let ready=wait(svc,&app,&view.batch_id).await;let plan_id=ready.plan.unwrap().plan_id;
        svc.cancel_batch("instance",&view.batch_id,CancelBatchRequest {client_request_id:secure_random_token()},"owner").await.unwrap();
        let instance=app.get("instance").await.unwrap();let root=crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).unwrap();
        let dir=StorageDir::open_with_root(&root,false).unwrap().unwrap();let plan_name=format!("plan-{plan_id}.json");
        let mut plan=dir.read_json::<InternalPlan>(&plan_name,512*1024).unwrap().unwrap();plan.plan.expires_at_ms=0;dir.write_json(&plan_name,&plan,512*1024).unwrap();
        let journal=CommitJournal { includes_squaremap_config: false,task_id:"retirement-fixture".into(),plan_id:plan_id.clone(),started_ms:0,finished_ms:None,in_progress:true,
            planned_files:vec!["root.jar".into()],changed_files:vec![],failed_files:vec![],refresh_error:None};
        additions::storage::save_commit_journal_with_root(&root,&journal).unwrap();
        {
            let mut state=svc.batches.retention.lock().unwrap();let ledger=state.as_mut().unwrap();ledger.entries[0].keep_until_ms=0;
            let receipts=ledger.entries[0].requests.clone();
            let tasks:Vec<_>=receipts.iter().filter_map(|id|dir.read_json::<Receipt>(&format!("request-{id}.json"),16*1024).unwrap().map(|r|r.view.task_id)).collect();
            svc.sweep_history(ledger,"").unwrap();assert_eq!(ledger.entries.len(),1);assert!(dir.path().join(&plan_name).exists());
            additions::storage::clear_commit_journal_with_root(&root).unwrap();
            svc.sweep_history(ledger,"").unwrap();assert!(ledger.entries.is_empty());
            assert!(!dir.path().join(&plan_name).exists());assert!(!dir.path().join(format!("batch-{}.json",view.batch_id)).exists());
            for id in receipts {assert!(!dir.path().join(format!("request-{id}.json")).exists());}
            for id in tasks {assert!(!dir.path().join(format!("{id}.json")).exists());}
        }
        app.shutdown().await.unwrap();
    }
}
