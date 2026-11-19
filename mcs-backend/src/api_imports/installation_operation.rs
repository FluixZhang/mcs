//! Post-registration installation history. Unbound jobs stay in actor-owned tasks.
//!
//! This adapter is called ONLY with the result of this attempt's successful
//! durable registration, never with a lookup by the requested instance name/ID.
use super::*;
use crate::application::{Operation, StoredInstance};
use crate::application::operation::{Issue, OperationLog, Progress};

fn warning(code: &str) -> Issue {
    Issue { code: code.into(), payload: json!({"instance_created": true}) }
}

impl Coordinator {
    /// Registration is already committed: every failure here is a warning, not
    /// permission to roll back the installed tree or report an absent instance.
    pub(super) async fn record_registered_install(&self, task_id: &str, stored: &StoredInstance) -> Value {
        let source = self.jobs.lock().ok().and_then(|jobs| jobs.get(task_id)
            .filter(|record| record.kind == "installation")
            .map(|record| (record.owner.clone(), record.created, record.snapshot["import_id"].is_string())));
        let Some((owner, created, pack)) = source else {
            return json!({"instance_created": true, "issues": [warning("installation_history_source_unavailable")]});
        };
        let mut operation = Operation::new(&stored.metadata.id, "installation", task_id, "installation", &format!("{:020}", created.saturating_mul(1000)));
        operation.owner_sub = Some(owner);
        operation.context = json!({"source_task_id": task_id, "installation_type": if pack {"modpack"} else {"base"}});
        operation.phase = "retaining_installation_result".into();
        operation.progress = Some(Progress { completed: 100, total: Some(100), unit: "percent".into() });
        if self.app.persist_operation(operation.clone()).await.is_err() {
            return json!({"instance_created": true, "issues": [warning("installation_history_unavailable")]});
        }

        let mut issues = Vec::new();
        // Exclusive creation establishes ownership; never claim an existing file
        // merely because its name looks like an installation log.
        let log_id = crate::mod_operations::operation_id("installation");
        let mut event_log = None;
        if self.app.begin_scan_log(&stored.metadata.id, &log_id, "Installation result (sanitized semantic summary)\n").await.is_ok() {
            operation.logs.push(OperationLog { kind: "scan".into(), id: log_id.clone(), owned: true });
            if self.app.persist_operation(operation.clone()).await.is_err() {
                issues.push(warning("installation_log_reference_unavailable"));
            }
            // No provider responses, download URLs, owner tokens, JVM paths or
            // arbitrary installer output are copied into globally visible logs.
            let lines = vec![
                "Installer pipeline completed; files were verified before registration".into(),
                "Registering the instance durably: completed".into(),
                "实例注册已完成；未启动游戏进程".into(),
            ];
            if self.app.append_scan_log(&stored.metadata.id, &log_id, &lines).await.is_err() {
                issues.push(warning("installation_log_append_failed"));
            }
            if self.app.finish_scan_log(&stored.metadata.id, &log_id, &["Installation result retained".into()]).await.is_err() {
                issues.push(warning("installation_log_finish_failed"));
            }
            event_log = Some(log_id);
        } else {
            issues.push(warning("installation_log_create_failed"));
        }
        let payload = json!({"instance_created": true, "instance_id": stored.metadata.id,
            "source_task_id": task_id, "started_game": false});
        if self.app.record_mod_event(&stored.metadata.id, "installation", "安装结果已归入实例操作历史", event_log,
            json!({"unified_operation_id": operation.id, "source_task_id": task_id, "instance_created": true})).await.is_err() {
            issues.push(warning("installation_event_failed"));
        }
        // All operation-owned writers have drained before the terminal write.
        operation.finish("succeeded", payload, &crate::application::now());
        operation.result.as_mut().expect("finished result").issues = issues.clone();
        if self.app.persist_operation(operation.clone()).await.is_err() {
            issues.push(warning("installation_history_finish_failed"));
        }
        json!({"operation_id": operation.id, "instance_created": true, "issues": issues})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{OperationQuery, OperationStatus};

    fn input(id: &str) -> BaseInstallInput {
        BaseInstallInput { kind: "vanilla".into(), mc_version: "1.20.4".into(), loader_version: None,
            name: id.into(), instance_id: id.into(), agree_eula: true }
    }

    #[tokio::test]
    async fn successful_install_retains_safe_owned_history_after_task_eviction_and_delete_preserves_instance() {
        let harness = super::super::tests::base_harness().await;
        let state = &harness.coordinator;
        let source = state.create("user:test".into(), "import", json!({})).unwrap();
        let source_id = source["id"].as_str().unwrap();
        std::fs::write(state.dir(source_id).join("archive.zip"), b"shared archive").unwrap();
        state.finish(source_id, Ok(json!({})));
        let task = state.create("user:test".into(), "installation", json!({"import_id": source_id})).unwrap();
        let task_id = task["id"].as_str().unwrap();
        state.log(task_id, "download", 1.0, "DO-NOT-PUBLISH owner-token signed-url private-path").unwrap();
        let result = state.run_base_install(task_id, input("retained-install"), None, None).await.unwrap();
        state.finish(task_id, Ok(result.clone()));
        assert_eq!(result["instance_created"], true);
        assert_eq!(result["installation_history"]["issues"], json!([]));
        let operation_id = result["installation_history"]["operation_id"].as_str().unwrap();
        let detail = state.app.operation("retained-install", operation_id).await.unwrap();
        let operation = &detail.operation;
        assert_eq!(operation.kind, "installation");
        assert_eq!(operation.source_id, task_id);
        assert_eq!(operation.owner_sub.as_deref(), Some("user:test"));
        assert_eq!(operation.status, OperationStatus::Finished);
        assert_eq!(operation.result.as_ref().unwrap().code, "succeeded");
        assert_eq!(operation.result.as_ref().unwrap().payload["instance_created"], true);
        assert_eq!(operation.context["installation_type"], "modpack");
        assert_eq!(operation.logs.len(), 1);
        assert!(operation.logs[0].owned);
        assert_eq!(detail.events.len(), 1);
        assert_eq!(detail.events[0].details["unified_operation_id"], operation_id);
        let directory = state.app.config().instances_root.join("retained-install");
        let log = directory.join(".mcs/scan-logs").join(format!("{}.log", operation.logs[0].id));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("实例注册已完成"));
        assert!(!text.contains("DO-NOT-PUBLISH"));
        let wire = serde_json::to_string(operation).unwrap();
        assert!(!wire.contains("user:test"));
        assert!(!wire.contains("DO-NOT-PUBLISH"));
        let other = state.app.operations(OperationQuery { actor_sub: Some("user:other".into()), ..Default::default() }).await.unwrap();
        assert!(other.items.is_empty());
        assert!(state.app.operation_for_actor("retained-install", operation_id, "user:other").await.is_err());
        assert!(state.app.delete_operation_for_actor("retained-install", operation_id, "user:other").await.is_err());
        assert!(log.is_file());
        state.jobs.lock().unwrap().remove(task_id);
        assert!(state.app.operation("retained-install", operation_id).await.is_ok());
        state.app.delete_operation("retained-install", operation_id).await.unwrap();
        assert!(!log.exists());
        assert!(directory.join("server.jar").is_file());
        assert!(state.app.get("retained-install").await.is_ok());
        assert_eq!(std::fs::read(state.dir(source_id).join("archive.zip")).unwrap(), b"shared archive");
        assert!(state.app.operation("retained-install", operation_id).await.is_err());
    }

    #[tokio::test]
    async fn log_postprocessing_failure_keeps_confirmed_created_result_and_warning() {
        let harness = super::super::tests::base_harness().await;
        let state = &harness.coordinator;
        let first = state.create("user:test".into(), "installation", json!({})).unwrap();
        let result = state.run_base_install(first["id"].as_str().unwrap(), input("log-warning"), None, None).await.unwrap();
        // Exercise the post-registration adapter with that exact returned result,
        // not a same-name lookup. Corrupt only scratch-owned log storage.
        let committed: StoredInstance = serde_json::from_value(result["instance"].clone()).unwrap();
        let logs = committed.metadata.instance_dir.join(".mcs/scan-logs");
        std::fs::remove_dir_all(&logs).unwrap();
        std::fs::write(&logs, b"blocks log directory").unwrap();
        let task = state.create("user:test".into(), "installation", json!({})).unwrap();
        let task_id = task["id"].as_str().unwrap();
        let history = state.record_registered_install(task_id, &committed).await;
        assert_eq!(history["instance_created"], true);
        assert_eq!(history["issues"][0]["code"], "installation_log_create_failed");
        let detail = state.app.operation("log-warning", history["operation_id"].as_str().unwrap()).await.unwrap();
        let outcome = detail.operation.result.unwrap();
        assert_eq!(outcome.code, "succeeded");
        assert_eq!(outcome.payload["instance_created"], true);
        assert_eq!(outcome.issues[0].code, "installation_log_create_failed");
        assert!(detail.operation.logs.is_empty());
        assert!(committed.metadata.instance_dir.join("server.jar").is_file());
    }

    #[tokio::test]
    async fn failed_or_cancelled_unbound_jobs_never_fabricate_instance_operations() {
        let harness = super::super::tests::base_harness().await;
        let state = &harness.coordinator;
        let task = state.create("user:test".into(), "installation", json!({})).unwrap();
        state.finish(task["id"].as_str().unwrap(), Err("real installer failure".into()));
        assert_eq!(state.jobs.lock().unwrap()[task["id"].as_str().unwrap()].snapshot["status"], "failed");
        let task = state.create("user:test".into(), "installation", json!({})).unwrap();
        let task_id = task["id"].as_str().unwrap();
        state.mutate(task_id, |record| { record.worker_active = false; record.snapshot["status"] = json!("blocked"); }).unwrap();
        let Json(cancelled) = manual::cancel(State(state.clone()), Extension(Actor { sub: "user:test".into(), username: "test".into() }), Path(task_id.to_owned())).await.unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert!(state.app.operations(OperationQuery::default()).await.unwrap().items.is_empty());
        assert!(state.app.list().await.unwrap().is_empty());
    }
}
