//! Process-wide registry and live broadcast hub for System Tasks.
//!
//! Feeds `/api/tasks` and `/api/tasks/stream` alongside user import/installation
//! jobs and `ServerMetadataTaskHub` so all system-level background tasks
//! (Bridge validation sync/auto-match/verify, foundation cache clear, lab
//! storage cleanup, global data cleanup) are visible and controllable in the
//! top Global Task Manager without altering any domain-specific HTTP contracts.

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

const MAX_SYSTEM_TASKS: usize = 24;
const MAX_TASK_LOGS: usize = 200;
const BROADCAST_CAPACITY: usize = 256;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_active_status(status: &str) -> bool {
    matches!(
        status,
        "queued"
            | "pending"
            | "waiting_for_sync"
            | "waiting_for_prerequisite"
            | "running"
            | "cancelling"
            | "blocked"
    )
}

#[derive(Clone, Debug)]
pub struct SystemTaskLog {
    pub stage: String,
    pub level: String,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct SystemTaskUpdate {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub stage: String,
    pub progress: Option<f64>,
    pub progress_detail: Option<Value>,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub cancel_url: Option<String>,
    pub cancel_method: Option<String>,
    pub mc_version: Option<String>,
    pub loader: Option<String>,
    pub loader_version: Option<String>,
    /// Prerequisite task IDs that must complete before this task runs.
    pub depends_on: Vec<String>,
    /// Parent task ID when this task is a sub-task of a larger orchestration.
    pub parent_task_id: Option<String>,
    /// Concise human-readable reason while waiting on prerequisites.
    pub waiting_reason: Option<String>,
    /// Optional single log entry to append to existing logs.
    pub append_log: Option<SystemTaskLog>,
    /// Optional full replacement log list (e.g. projected from Bridge stage_logs).
    pub replace_logs: Option<Vec<SystemTaskLog>>,
}

#[derive(Clone, Debug)]
struct SystemTaskRecord {
    id: String,
    kind: String,
    name: String,
    status: String,
    stage: String,
    progress: Option<f64>,
    progress_detail: Option<Value>,
    created: u64,
    updated_at: u64,
    next_seq: u64,
    logs: Vec<Value>,
    result: Option<Value>,
    error: Option<String>,
    cancel_url: Option<String>,
    cancel_method: Option<String>,
    mc_version: Option<String>,
    loader: Option<String>,
    loader_version: Option<String>,
    depends_on: Vec<String>,
    parent_task_id: Option<String>,
    waiting_reason: Option<String>,
}

impl SystemTaskRecord {
    fn push_log(&mut self, entry: SystemTaskLog) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.logs.len() >= MAX_TASK_LOGS {
            self.logs.remove(0);
        }
        self.logs.push(json!({
            "seq": seq,
            "stage": entry.stage,
            "level": entry.level,
            "message": entry.message.chars().take(1000).collect::<String>(),
        }));
    }

    fn to_snapshot(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "kind": self.kind,
            "scope": "system",
            "name": self.name,
            "status": self.status,
            "stage": self.stage,
            "created": self.created,
            "updated_at": self.updated_at,
            "logs": self.logs,
        });
        if let Some(progress) = self.progress {
            obj["progress"] = json!(progress);
        }
        if let Some(detail) = &self.progress_detail {
            obj["progress_detail"] = detail.clone();
        }
        if let Some(result) = &self.result {
            obj["result"] = result.clone();
        }
        if let Some(error) = &self.error {
            obj["error"] = json!(error);
        }
        if let Some(url) = &self.cancel_url {
            obj["cancel_url"] = json!(url);
        }
        if let Some(method) = &self.cancel_method {
            obj["cancel_method"] = json!(method);
        }
        if let Some(mc) = &self.mc_version {
            obj["mc_version"] = json!(mc);
        }
        if let Some(loader) = &self.loader {
            obj["loader"] = json!(loader);
        }
        if let Some(lv) = &self.loader_version {
            obj["loader_version"] = json!(lv);
        }
        if !self.depends_on.is_empty() {
            obj["depends_on"] = json!(self.depends_on);
        }
        if let Some(parent) = &self.parent_task_id {
            obj["parent_task_id"] = json!(parent);
        }
        if let Some(reason) = &self.waiting_reason {
            obj["waiting_reason"] = json!(reason);
        }
        obj
    }
}

pub struct SystemTaskHub {
    tasks: Mutex<Vec<SystemTaskRecord>>,
    broadcast: broadcast::Sender<Value>,
}

impl SystemTaskHub {
    pub fn new() -> Arc<Self> {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Arc::new(Self {
            tasks: Mutex::new(Vec::new()),
            broadcast: tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.broadcast.subscribe()
    }

    pub fn snapshot_tasks(&self) -> Vec<Value> {
        self.tasks
            .lock()
            .map(|list| list.iter().map(SystemTaskRecord::to_snapshot).collect())
            .unwrap_or_default()
    }

    pub fn upsert(&self, update: SystemTaskUpdate) {
        let now = now_ms();
        let (snapshot, removed_ids) = {
            let Ok(mut list) = self.tasks.lock() else {
                return;
            };
            let snapshot = if let Some(existing) = list.iter_mut().find(|t| t.id == update.id) {
                existing.name = update.name;
                existing.status = update.status;
                existing.stage = update.stage;
                existing.progress = update.progress;
                existing.progress_detail = update.progress_detail;
                existing.updated_at = now;
                existing.result = update.result;
                existing.error = update.error;
                existing.cancel_url = update.cancel_url;
                existing.cancel_method = update.cancel_method;
                if update.mc_version.is_some() {
                    existing.mc_version = update.mc_version;
                }
                if update.loader.is_some() {
                    existing.loader = update.loader;
                }
                if update.loader_version.is_some() {
                    existing.loader_version = update.loader_version;
                }
                if !update.depends_on.is_empty() {
                    existing.depends_on = update.depends_on;
                }
                if update.parent_task_id.is_some() {
                    existing.parent_task_id = update.parent_task_id;
                }
                existing.waiting_reason = update.waiting_reason;
                if let Some(entries) = update.replace_logs {
                    existing.logs.clear();
                    existing.next_seq = 1;
                    let start = entries.len().saturating_sub(MAX_TASK_LOGS);
                    for entry in entries.into_iter().skip(start) {
                        existing.push_log(entry);
                    }
                } else if let Some(entry) = update.append_log {
                    existing.push_log(entry);
                }
                existing.to_snapshot()
            } else {
                let mut record = SystemTaskRecord {
                    id: update.id,
                    kind: update.kind,
                    name: update.name,
                    status: update.status,
                    stage: update.stage,
                    progress: update.progress,
                    progress_detail: update.progress_detail,
                    created: now,
                    updated_at: now,
                    next_seq: 1,
                    logs: Vec::new(),
                    result: update.result,
                    error: update.error,
                    cancel_url: update.cancel_url,
                    cancel_method: update.cancel_method,
                    mc_version: update.mc_version,
                    loader: update.loader,
                    loader_version: update.loader_version,
                    depends_on: update.depends_on,
                    parent_task_id: update.parent_task_id,
                    waiting_reason: update.waiting_reason,
                };
                if let Some(entries) = update.replace_logs {
                    let start = entries.len().saturating_sub(MAX_TASK_LOGS);
                    for entry in entries.into_iter().skip(start) {
                        record.push_log(entry);
                    }
                } else if let Some(entry) = update.append_log {
                    record.push_log(entry);
                }
                let snap = record.to_snapshot();
                list.insert(0, record);
                snap
            };

            let mut removed = Vec::new();
            while list.len() > MAX_SYSTEM_TASKS {
                if let Some(pos) = list
                    .iter()
                    .rposition(|t| !is_active_status(&t.status))
                {
                    removed.push(list.remove(pos).id);
                } else {
                    break;
                }
            }
            (snapshot, removed)
        };

        let _ = self
            .broadcast
            .send(json!({ "type": "task", "task": snapshot }));
        for id in removed_ids {
            let _ = self.broadcast.send(json!({ "type": "removed", "id": id }));
        }
    }

    pub fn record_short(
        &self,
        kind: &str,
        name: impl Into<String>,
        status: &str,
        stage: &str,
        result: Option<Value>,
        error: Option<String>,
        log_message: impl Into<String>,
    ) {
        let id = crate::operation_id(kind);
        self.upsert(SystemTaskUpdate {
            id,
            kind: kind.to_string(),
            name: name.into(),
            status: status.to_string(),
            stage: stage.to_string(),
            progress: Some(100.0),
            progress_detail: None,
            result,
            error,
            cancel_url: None,
            cancel_method: None,
            mc_version: None,
            loader: None,
            loader_version: None,
            depends_on: Vec::new(),
            parent_task_id: None,
            waiting_reason: None,
            append_log: Some(SystemTaskLog {
                stage: stage.to_string(),
                level: if status == "failed" { "error" } else { "info" }.to_string(),
                message: log_message.into(),
            }),
            replace_logs: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_preserves_created_and_broadcasts_updates() {
        let hub = SystemTaskHub::new();
        let mut rx = hub.subscribe();
        hub.upsert(SystemTaskUpdate {
            id: "bridge-sync-1".into(),
            kind: "bridge_validation_sync".into(),
            name: "同步 Bridge 目录".into(),
            status: "running".into(),
            stage: "syncing".into(),
            progress: Some(25.0),
            cancel_url: Some("/api/admin/bridge-validation/sync/bridge-sync-1/cancel".into()),
            cancel_method: Some("POST".into()),
            append_log: Some(SystemTaskLog {
                stage: "syncing".into(),
                level: "info".into(),
                message: "开始同步".into(),
            }),
            ..Default::default()
        });
        let first = rx.try_recv().unwrap();
        assert_eq!(first["type"], "task");
        assert_eq!(first["task"]["scope"], "system");
        assert_eq!(first["task"]["status"], "running");
        let created = first["task"]["created"].as_u64().unwrap();

        hub.upsert(SystemTaskUpdate {
            id: "bridge-sync-1".into(),
            kind: "bridge_validation_sync".into(),
            name: "同步 Bridge 目录".into(),
            status: "completed".into(),
            stage: "completed".into(),
            progress: Some(100.0),
            append_log: Some(SystemTaskLog {
                stage: "completed".into(),
                level: "info".into(),
                message: "同步完成".into(),
            }),
            ..Default::default()
        });
        let second = rx.try_recv().unwrap();
        assert_eq!(second["task"]["created"].as_u64().unwrap(), created);
        assert_eq!(second["task"]["status"], "completed");
        assert!(second["task"].get("cancel_url").is_none());
        assert_eq!(second["task"]["logs"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn dependency_fields_serialize_when_present_and_omit_when_empty() {
        let hub = SystemTaskHub::new();
        hub.upsert(SystemTaskUpdate {
            id: "bridge-auto-1".into(),
            kind: "bridge_auto_match".into(),
            name: "Bridge 自动匹配".into(),
            status: "waiting_for_sync".into(),
            stage: "waiting_for_sync".into(),
            depends_on: vec!["bridge-sync-1".into()],
            waiting_reason: Some("等待前置目录同步完成".into()),
            ..Default::default()
        });
        hub.upsert(SystemTaskUpdate {
            id: "bridge-run-1".into(),
            kind: "bridge_verify_run".into(),
            name: "Bridge 实测验证".into(),
            status: "running".into(),
            stage: "probing".into(),
            parent_task_id: Some("bridge-auto-1".into()),
            ..Default::default()
        });

        let tasks = hub.snapshot_tasks();
        let auto = tasks.iter().find(|t| t["id"] == "bridge-auto-1").unwrap();
        assert_eq!(auto["depends_on"], json!(["bridge-sync-1"]));
        assert_eq!(auto["waiting_reason"], "等待前置目录同步完成");
        assert!(auto.get("parent_task_id").is_none());

        let run = tasks.iter().find(|t| t["id"] == "bridge-run-1").unwrap();
        assert_eq!(run["parent_task_id"], "bridge-auto-1");
        assert!(run.get("depends_on").is_none());
        assert!(run.get("waiting_reason").is_none());

        // Transitioning out of waiting clears waiting_reason while preserving depends_on
        hub.upsert(SystemTaskUpdate {
            id: "bridge-auto-1".into(),
            kind: "bridge_auto_match".into(),
            name: "Bridge 自动匹配".into(),
            status: "running".into(),
            stage: "running".into(),
            ..Default::default()
        });
        let updated = hub
            .snapshot_tasks()
            .into_iter()
            .find(|t| t["id"] == "bridge-auto-1")
            .unwrap();
        assert_eq!(updated["depends_on"], json!(["bridge-sync-1"]));
        assert!(updated.get("waiting_reason").is_none());
    }
}
