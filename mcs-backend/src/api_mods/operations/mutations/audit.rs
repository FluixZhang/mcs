//! One user mutation/batch, one operation, one exclusively owned scan log.
use super::*;
use crate::short_operation::{Outcome, ShortOperation};

pub(in crate::api_mods) struct Audit {
    operation: ShortOperation,
    pub log: String,
    started: bool,
    pub changed: Vec<Value>,
    failed: Vec<Value>,
    skipped: Vec<Value>,
    issues: Vec<&'static str>,
    rejected: bool,
    planned: Vec<String>,
    pub follow_up: Option<String>,
}
impl Audit {
    pub async fn begin(app: &Application, id: &str, kind: &'static str) -> Result<Self, AppError> {
        let prefix = match kind {
            "mod_disable_clients" => "modbulk",
            "mod_disable" | "mod_impact_disable" => "moddis",
            "mod_delete" | "mod_impact_delete" => "moddel",
            "mod_enable" => "modenable",
            "mod_metadata_clear" => "modclear",
            _ => "modchange",
        };
        let log = crate::mod_operations::operation_id(prefix);
        let operation = ShortOperation::begin(app, id, kind).await?;
        Ok(Self { operation, log, started: false, changed: vec![], failed: vec![], skipped: vec![], issues: vec![], rejected: false, planned: vec![], follow_up: None })
    }
    pub fn id(&self) -> &str { self.operation.id() }
    pub fn plan(&mut self, files: &[String]) { self.planned = files.to_vec(); }
    pub async fn start_log(&mut self, app: &Application, id: &str, header: &str) -> Result<(), AppError> {
        app.begin_scan_log(id, &self.log, header).await?;
        self.started = true;
        self.operation.claim_created_scan(app, &self.log).await
    }
    pub fn warning(&mut self, code: &'static str) {
        if !self.issues.contains(&code) { self.issues.push(code); }
    }
    pub fn changed(&mut self, from: &str, to: &str, action: &str) {
        self.changed.push(json!({"file":from,"target":to,"action":action,"status":"changed"}));
    }
    pub fn failed(&mut self, file: &str, error: &ApiError) {
        self.failed.push(json!({"file":file,"status":"failed","code":reason(error)}));
        self.warning(reason(error));
    }
    pub fn skip(&mut self, files: &[String]) {
        self.skipped.extend(files.iter().map(|file| json!({"file":file,"status":"skipped","code":"prior_item_failed"})));
    }
    pub fn rejected(&mut self, error: &ApiError) { self.rejected = true; self.warning(reason(error)); }
    pub async fn close_log(&mut self, app: &Application, id: &str) {
        for file in &self.planned {
            if !self.changed.iter().chain(&self.failed).chain(&self.skipped).any(|item| item["file"] == file.as_str()) {
                self.skipped.push(json!({"file":file,"status":"skipped","code":"not_executed"}));
            }
        }
        if self.started {
            let label = if self.rejected || !self.failed.is_empty() { "操作未完成" } else { "操作完成" };
            let footer = format!("{label}：已改动 {} 项，失败 {} 项，跳过 {} 项；请按结构化结果核对", self.changed.len(), self.failed.len(), self.skipped.len());
            if app.finish_scan_log(id, &self.log, &[footer]).await.is_err() { self.warning("log_footer_failed"); }
        }
    }
    pub async fn finish(mut self, app: &Application) {
        for file in &self.planned {
            if !self.changed.iter().chain(&self.failed).chain(&self.skipped).any(|item| item["file"] == file.as_str()) {
                self.skipped.push(json!({"file":file,"status":"skipped","code":"not_executed"}));
            }
        }
        let partial = !self.changed.is_empty() && (!self.failed.is_empty() || self.rejected || !self.skipped.is_empty());
        let total = self.changed.len() + self.failed.len() + self.skipped.len();
        let truncated = total > 64;
        if truncated { self.warning("item_results_truncated"); }
        let payload = json!({
            "changed": &self.changed[..self.changed.len().min(64)],
            "failed": &self.failed[..self.failed.len().min(64)],
            "skipped": &self.skipped[..self.skipped.len().min(64)],
            "changed_count":self.changed.len(),"failed_count":self.failed.len(),"skipped_count":self.skipped.len(),
            "partial":partial,"diagnosis_task_id":self.follow_up,"items_truncated":truncated,"per_list_limit":64,
            "requires_reload":self.issues.iter().any(|code| matches!(*code, "mod_directory_durability_unknown" | "mod_state_write_failed" | "executor_failed_verify_state" | "metadata_clear_outcome_unknown")),
        });
        let mut outcome = if self.rejected || !self.failed.is_empty() || !self.skipped.is_empty() {
            Outcome::failed(if partial { "partial_mutation" } else { "mutation_rejected" }, payload)
        } else { Outcome::succeeded(payload) };
        for issue in self.issues { outcome = outcome.warning(issue); }
        let items = self.changed.into_iter().chain(self.failed).chain(self.skipped).take(64).collect();
        self.operation.finish_with_items(app, outcome, items).await;
    }
}
fn reason(error: &ApiError) -> &'static str {
    match error {
        ApiError::App(AppError::Conflict(_)) => "state_or_confirmation_conflict",
        ApiError::App(AppError::NotFound) | ApiError::Mods(ModsError::NotFound) => "resource_not_found",
        ApiError::App(AppError::Invalid(_)) | ApiError::Mods(ModsError::Invalid(_)) => "invalid_request",
        ApiError::Mods(ModsError::BridgeProtected { .. }) => "managed_bridge_protected",
        ApiError::Mods(ModsError::ForceRequired { .. }) => "force_confirmation_required",
        ApiError::Mods(ModsError::AlreadyInState { .. }) => "already_in_requested_state",
        _ => "executor_failed_verify_state",
    }
}
