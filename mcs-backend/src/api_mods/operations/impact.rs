//! Plan-to-confirm mod impact analysis and audited cascading mutation.
use crate::instance::paths::{MOD_DIAGNOSTICS, MOD_METADATA};
use super::*;
use super::mutations::{
    budget, change_file, conflict, digest,
    generation, invalidate, note, process_secret, verify_inventory, Action,
};
use crate::api_mods::{split_state, ApiError, FileState, BRIDGE_COMPANION, USER_SUFFIX};
use crate::application::AppError;
use crate::mod_operations::Kind;
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[cfg(test)]
pub(in crate::api_mods) use crate::api_mods::operations::tests::install_test_transport;

// These HTTP tests assert business outcomes, not overload admission. Separate
// fixtures still share both process-wide capacity limits; serialize only those
// fixtures, leaving tasks and concurrent requests within each fixture untouched.
#[cfg(test)]
pub(in crate::api_mods) async fn lock_impact_http_fixture() -> tokio::sync::MutexGuard<'static, ()> {
    static FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    tokio::time::timeout(std::time::Duration::from_secs(30), FIXTURE.lock())
        .await.expect("impact HTTP fixture must release its capacity isolation lock")
}
pub const REQUIRED_GRAPH_SCHEMA: u64 = 2;

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImpactAction {
    Disable,
    Delete,
}

impl ImpactAction {
    #[allow(dead_code)]
    pub(super) fn to_mutation_action(self) -> Action {
        match self {
            Self::Disable => Action::Disable,
            Self::Delete => Action::Delete,
        }
    }

    #[allow(dead_code)]
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Disable => "停用模组",
            Self::Delete => "删除模组",
        }
    }

    #[allow(dead_code)]
    pub(super) fn past_label(self) -> &'static str {
        match self {
            Self::Disable => "停用",
            Self::Delete => "删除",
        }
    }

    #[allow(dead_code)]
    pub(super) fn event_kind(self) -> &'static str {
        match self {
            Self::Disable => "mod_impact_disable",
            Self::Delete => "mod_impact_delete",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(dead_code)]
pub struct ImpactPreviewBody {
    pub action: ImpactAction,
    pub file: String,
    #[serde(default)]
    pub cascade_files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(dead_code)]
pub struct ImpactCommitBody {
    pub action: ImpactAction,
    pub file: String,
    #[serde(default)]
    pub cascade_files: Option<Vec<String>>,
    pub confirmation_token: String,
    #[serde(default)]
    pub acknowledge_risks: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct DependentItem {
    pub file: String,
    pub name: Option<String>,
    pub icon_url: Option<String>,
    pub reason: String,
    pub direct: bool,
    pub selected: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct Plan {
    pub confirmation_token: String,
    pub action: ImpactAction,
    pub file: String,
    pub cascade_files: Vec<String>,
    pub dependents: Vec<DependentItem>,
    /// Direct declarations by disabled consumers. Never part of the mutation plan.
    pub dormant_required_consumers: Vec<String>,
    pub warnings: Vec<String>,
    pub unknown: Vec<String>,
    pub residual_risks: Vec<String>,
    pub requires_ack: bool,
    pub revision: Value,
    pub total: usize,
    pub selected_files: Vec<String>,
}

/// Rewrite any legacy /api/mod-assets/:key into instance-scoped /api/instances/:id/mod-assets/:key
/// after validating the key syntax.
pub fn sanitize_icon_url(instance_id: &str, raw_icon: Option<&str>) -> Option<String> {
    let raw = raw_icon?;
    let key = if let Some(stripped) = raw.strip_prefix("/api/mod-assets/") {
        stripped
    } else if let Some(idx) = raw.find("/mod-assets/") {
        &raw[idx + "/mod-assets/".len()..]
    } else {
        raw
    };
    let trimmed = key.trim_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains("..")
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return None;
    }
    Some(format!("/api/instances/{instance_id}/mod-assets/{trimmed}"))
}

/// Load the latest diagnosis report only if it is complete, matches the physical inventory,
/// instance generation has not changed, and graph schema is current (2).
fn preview_hash_semaphore() -> Arc<tokio::sync::Semaphore> {
    static SEMAPHORE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
}

fn commit_semaphore() -> Arc<tokio::sync::Semaphore> {
    static SEMAPHORE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
}

// Read the published owner/revision-bound snapshot without scanner stat hints.
// Both callers verify its full physical inventory before using the plan.
async fn load_diagnostic_snapshot(ctx: &ModsContext) -> Result<Option<Value>, ApiError> {
    let root = ctx.dir.clone();
    let owner_id = ctx.id.clone();
    let report_opt = tokio::task::spawn_blocking(move || -> Result<Option<Value>, String> {
        let Some(metadata) = Directory::instance(&root, MOD_METADATA, false).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(owner) = metadata.read::<Value>("owner.json", 4096).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if owner["instance_id"] != owner_id || owner["schema"] != 1 {
            return Ok(None);
        }
        let Some(revision) = metadata.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(diagnostics) = Directory::instance(&root, MOD_DIAGNOSTICS, false).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let Some(report) = diagnostics.read::<Value>("latest.json", REPORT_CAP as u64).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if report["revision"] != revision["id"] {
            return Ok(None);
        }
        Ok(Some(report))
    })
    .await
    .map_err(|e| api_error(e.to_string()))?
    .map_err(api_error)?;
    Ok(report_opt)
}
#[allow(dead_code)]
async fn load_valid_diagnostic_report(
    state: &Arc<ModsState>,
    ctx: &ModsContext,
) -> Result<Option<Value>, ApiError> {
    let ops = state.app.mod_operations();
    if ops.tasks.is_syncing(&ctx.id) || ops.tasks.current(&ctx.id, Kind::Diagnose).is_some_and(|t| t.active()) {
        return Ok(None);
    }

    let report_opt = load_diagnostic_snapshot(ctx).await?;

    let Some(report) = report_opt else {
        return Ok(None);
    };

    if report.get("graph_schema").and_then(Value::as_u64) != Some(REQUIRED_GRAPH_SCHEMA) {
        return Ok(None);
    }

    let current_gen = generation(ctx).map_err(api_error)?;
    if report["instance_generation"] != current_gen {
        return Ok(None);
    }

    let expected: Result<Vec<(String, String)>, _> = report["files"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|row| {
                    let file = row["file"].as_str().ok_or("缺少文件名")?;
                    let sha = row["sha512"].as_str().ok_or("缺少哈希")?;
                    Ok((file.to_string(), sha.to_string()))
                })
                .collect()
        })
        .unwrap_or_else(|| Err("files 格式错误"));

    let Ok(expected) = expected else {
        return Ok(None);
    };

    let mods_dir = ctx.mods_dir();
    let permit = preview_hash_semaphore()
        .try_acquire_owned()
        .map_err(|_| conflict("服务正忙，请稍后重试"))?;
    let inventory_valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        verify_inventory(&mods_dir, &expected).is_ok()
    })
    .await
    .unwrap_or(false);

    if !inventory_valid {
        return Ok(None);
    }

    Ok(Some(report))
}

/// Positive evidence only, from the same inventory-verified diagnosis as the preview.
/// A named match is not evidence that the target is the only possible provider.
fn dormant_required_consumers(
    report: &Value, inventory: &[(String, String)], target: &str, enabled: bool,
) -> Vec<String> {
    let mut consumers = BTreeSet::new();
    for row in report["mods"].as_array().into_iter().flatten() {
        let Some(file) = row["file"].as_str() else { continue };
        if file == target || row["enabled"] != false
            || !split_state(file).is_some_and(|(_, state)| !state.enabled())
            || inventory.binary_search_by(|(name, _)| name.as_str().cmp(file)).is_err()
        { continue; }
        if row["dependencies"].as_array().into_iter().flatten().any(|dep| {
            dep["kind"] == "depends" && dep["provider_file"] == target
                && dep["provider_enabled"] == enabled
                && if enabled { dep["status"] == "satisfied" } else {
                    // `disabled` alone does not establish a local version match.
                    dep["status"] == "disabled" && requirement_verdict(
                        dep["version_range"].as_str(), dep["provider_version"].as_str(),
                    ) == modmeta::RangeMatch::Match
                }
        }) { consumers.insert(file.to_owned()); }
    }
    consumers.into_iter().collect()
}

/// Compute the reverse impact plan according to the contract.
pub fn build_impact_plan(
    ctx: &ModsContext,
    report: &Value,
    action: ImpactAction,
    target_file: &str,
    cascade_files: Option<&[String]>,
) -> Result<Plan, ApiError> {
    sanitize_file(target_file)?;
    let (enabled_name, state) = split_state(target_file)
        .ok_or_else(|| ApiError::Mods(ModsError::Invalid("模组文件名不合法".into())))?;
    if enabled_name == BRIDGE_COMPANION {
        return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" }));
    }

    let is_enabled = state.enabled();
    if matches!(action, ImpactAction::Disable) && !is_enabled {
        return Err(ApiError::Mods(ModsError::AlreadyInState { enabled: false }));
    }

    if report.get("graph_schema").and_then(Value::as_u64) != Some(REQUIRED_GRAPH_SCHEMA) {
        return Err(conflict("依赖分析图架构版本不匹配（需要 graph_schema: 2），请重新分析模组依赖"));
    }

    let mut work = 0usize;
    let expected: Vec<(String, String)> = report["files"]
        .as_array()
        .ok_or_else(|| conflict("依赖分析格式不完整"))?
        .iter()
        .map(|row| {
            Ok((
                row["file"].as_str().ok_or_else(|| conflict("依赖分析缺少文件名"))?.into(),
                row["sha512"].as_str().ok_or_else(|| conflict("依赖分析缺少文件哈希"))?.into(),
            ))
        })
        .collect::<Result<_, ApiError>>()?;

    if !expected.iter().any(|(f, _)| f == target_file) {
        return Err(conflict(&format!("目标文件 {target_file} 不在当前依赖分析清单中，请先同步并分析模组依赖")));
    }

    let mut expected_sorted = expected;
    expected_sorted.sort();
    let inventory_hash = digest(&serde_json::to_vec(&expected_sorted).map_err(|e| api_error(e.to_string()))?);

    let mut mod_meta_map: HashMap<&str, (&str, Option<&str>, Option<String>)> = HashMap::new();
    if let Some(mods_array) = report["mods"].as_array() {
        for m in mods_array {
            if let Some(f) = m["file"].as_str() {
                let name = m["name"].as_str();
                let icon_url = sanitize_icon_url(&ctx.id, m["icon_url"].as_str());
                mod_meta_map.insert(f, (f, name, icon_url));
            }
        }
    }

    let dormant_required_consumers = if action == ImpactAction::Delete {
        dormant_required_consumers(report, &expected_sorted, target_file, is_enabled)
    } else { Vec::new() };

    // If target file is already disabled and action is delete:
    // It has no running impact on the server.
    if !is_enabled {
        let token = generate_token(
            ctx,
            report,
            action,
            target_file,
            &[],
            &[],
            &inventory_hash,
        )?;
        let selected_files = vec![target_file.to_string()];
        return Ok(Plan {
            confirmation_token: token,
            action,
            file: target_file.to_string(),
            cascade_files: Vec::new(),
            dependents: Vec::new(),
            dormant_required_consumers,
            warnings: Vec::new(),
            unknown: Vec::new(),
            residual_risks: Vec::new(),
            requires_ack: false,
            revision: report["revision"].clone(),
            total: selected_files.len(),
            selected_files,
        });
    }

    let graph = report["disable_graph"]
        .as_array()
        .ok_or_else(|| conflict("依赖分析缺少依赖图，请重新分析模组依赖"))?;
    budget(&mut work, graph.len() + 1).map_err(|e| conflict(&e))?;

    let mut by_file = BTreeMap::new();
    for row in graph {
        let file = row["file"].as_str().ok_or_else(|| conflict("依赖分析图节点无效"))?;
        if by_file.insert(file, row).is_some() {
            return Err(conflict("依赖分析图存在重复文件"));
        }
    }

    // Global inspection of local_facts for incomplete metadata across the instance.
    let mut warnings = Vec::new();
    let mut unknown = Vec::new();

    match report.get("local_facts").and_then(Value::as_array) {
        None => {
            unknown.push("依赖分析报告缺少本地事实详情（可能由旧版本生成），反向依赖关系可能不完整".into());
        }
        Some(local_facts) => {
            for fact in local_facts {
                let f = fact["file"].as_str().unwrap_or("unknown");
                // A disabled consumer cannot introduce an unknown *active* reverse edge.
                if action == ImpactAction::Delete && split_state(f).is_some_and(|(_, state)| !state.enabled()) {
                    continue;
                }
                let parse_error = fact["parse_error"].as_str();
                let complete = fact["complete"].as_bool().unwrap_or(true);
                let issues = fact["issues"].as_array();

                if let Some(err) = parse_error {
                    if f == target_file {
                        warnings.push(format!("目标文件 {f} 元数据解析异常: {err}"));
                    } else {
                        unknown.push(format!("模组 {f} 元数据解析异常: {err}，可能遗漏反向依赖边"));
                    }
                }
                if !complete {
                    let issue_text = issues
                        .map(|arr| arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "))
                        .unwrap_or_default();
                    if !issue_text.is_empty() {
                        unknown.push(format!("模组 {f} 依赖事实读取不完整: {issue_text}，可能遗漏反向依赖边"));
                    } else {
                        unknown.push(format!("模组 {f} 依赖事实读取未完成，可能遗漏反向依赖边"));
                    }
                }
            }
        }
    }

    // Identify reverse dependency closure.
    let mut removed = BTreeSet::new();
    removed.insert(target_file.to_string());

    let mut direct_affected = BTreeSet::new();
    let mut indirect_affected = BTreeSet::new();
    let mut causes_by_file: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    // Round 0: Direct dependents on target_file
    for row in graph {
        let file = row["file"].as_str().unwrap();
        if file == target_file {
            continue;
        }
        let dependencies = row["dependencies"].as_array().ok_or_else(|| conflict("分析报告依赖信息无效"))?;
        for dep in dependencies {
            let dep_name = dep["dependency"].as_str().unwrap_or("unknown");
            let providers = dep["providers"].as_array().ok_or_else(|| conflict("依赖分析提供者无效"))?;
            let uncertain = dep["uncertain_providers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            budget(&mut work, providers.len() + uncertain.len() + 1).map_err(|e| conflict(&e))?;

            let target_is_provider = providers.iter().any(|p| p.as_str() == Some(target_file));
            let target_is_uncertain = uncertain.iter().any(|p| p.as_str() == Some(target_file));

            if target_is_provider {
                let remaining_providers: Vec<_> = providers
                    .iter()
                    .filter_map(|p| p.as_str())
                    .filter(|p| !removed.contains(*p))
                    .collect();

                if remaining_providers.is_empty() {
                    // No certain provider left!
                    direct_affected.insert(file.to_string());
                    removed.insert(file.to_string());
                    causes_by_file
                        .entry(file.to_string())
                        .or_default()
                        .push((target_file.to_string(), dep_name.to_string()));

                    if !uncertain.is_empty() {
                        let unc_names: Vec<_> = uncertain.iter().filter_map(Value::as_str).collect();
                        unknown.push(format!(
                            "模组 {file} 依赖的 {dep_name} 仅剩版本不确定的提供者 ({})",
                            unc_names.join(", ")
                        ));
                    }
                }
            } else if target_is_uncertain && providers.is_empty() {
                unknown.push(format!("目标文件是模组 {file} 的潜在依赖提供者 ({dep_name})"));
            }
        }
    }

    // Subsequent rounds: Transitive / indirect dependents
    loop {
        budget(&mut work, removed.len() + graph.len()).map_err(|e| conflict(&e))?;
        let mut next = removed.clone();
        for row in graph {
            let file = row["file"].as_str().unwrap();
            if next.contains(file) {
                continue;
            }
            let dependencies = row["dependencies"].as_array().unwrap();
            for dep in dependencies {
                let dep_name = dep["dependency"].as_str().unwrap_or("unknown");
                let providers = dep["providers"].as_array().unwrap();
                let uncertain = dep["uncertain_providers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                budget(&mut work, providers.len() + uncertain.len() + 1).map_err(|e| conflict(&e))?;

                if !providers.is_empty() && providers.iter().all(|p| p.as_str().is_some_and(|p| next.contains(p))) {
                    indirect_affected.insert(file.to_string());
                    next.insert(file.to_string());
                    let causes = causes_by_file.entry(file.to_string()).or_default();
                    for p in providers {
                        if let Some(p_str) = p.as_str() {
                            if !causes.iter().any(|(f, d)| f == p_str && d == dep_name) {
                                causes.push((p_str.to_string(), dep_name.to_string()));
                            }
                        }
                    }

                    if !uncertain.is_empty() {
                        let unc_names: Vec<_> = uncertain.iter().filter_map(Value::as_str).collect();
                        unknown.push(format!(
                            "模组 {file} 间接依赖的 {dep_name} 存在版本不确定的提供者 ({})",
                            unc_names.join(", ")
                        ));
                    }
                }
            }
        }
        if next == removed {
            break;
        }
        removed = next;
    }

    // Bridge protection check
    for file in direct_affected.iter().chain(indirect_affected.iter()) {
        let (enabled_name, _) = split_state(file).unwrap_or_else(|| (file.clone(), FileState::Enabled));
        let is_bridge = by_file.get(file.as_str()).map(|r| r["is_bridge"] == true).unwrap_or(false);
        if enabled_name == BRIDGE_COMPANION || is_bridge {
            return Err(ApiError::Mods(ModsError::BridgeProtected { action: "停用联动依赖" }));
        }
    }

    let mut all_affected: Vec<_> = direct_affected.iter().chain(indirect_affected.iter()).cloned().collect();
    all_affected.sort();
    all_affected.dedup();
    let all_affected_set: HashSet<&str> = all_affected.iter().map(String::as_str).collect();

    // Strict validation of cascade_files
    let selected_set: HashSet<String> = match cascade_files {
        Some(list) => {
            if list.len() > 2048 {
                return Err(conflict("级联选择清单超出安全数量上限"));
            }
            let mut set = HashSet::new();
            for f in list {
                sanitize_file(f)?;
                let (enabled, _) = split_state(f).ok_or_else(|| ApiError::Mods(ModsError::Invalid("文件名无效".into())))?;
                if enabled == BRIDGE_COMPANION {
                    return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" }));
                }
                if !all_affected_set.contains(f.as_str()) {
                    return Err(conflict(&format!("级联文件 {f} 不属于当前目标模组的反向依赖影响范围，拒绝提交")));
                }
                if !set.insert(f.clone()) {
                    return Err(conflict(&format!("级联文件列表包含重复项：{f}")));
                }
            }
            set
        }
        None => all_affected.iter().cloned().collect(),
    };

    // Calculate actual set of files that will be disabled/deleted
    let mut actual_removed_set = HashSet::new();
    actual_removed_set.insert(target_file);
    for file in &all_affected {
        if selected_set.contains(file) {
            actual_removed_set.insert(file.as_str());
        }
    }

    let mut dependents = Vec::new();
    let mut residual_risks = Vec::new();

    for file in &all_affected {
        let is_direct = direct_affected.contains(file);
        let selected = selected_set.contains(file);
        let causes = causes_by_file.get(file).cloned().unwrap_or_default();
        let dep_names: Vec<_> = causes.iter().map(|(_, d)| d.as_str()).collect();
        let dep_summary = dep_names.join(", ");
        let reason = if is_direct {
            format!("缺少必需依赖：{dep_summary}（由目标模组提供）")
        } else {
            format!("间接级联缺少必需依赖：{dep_summary}")
        };

        let meta = mod_meta_map.get(file.as_str());
        let name = meta.and_then(|(_, n, _)| *n).map(str::to_owned);
        let icon_url = meta.and_then(|(_, _, icon)| icon.clone());

        let dep_item = DependentItem {
            file: file.clone(),
            name: name.clone(),
            icon_url,
            reason,
            direct: is_direct,
            selected,
        };
        dependents.push(dep_item);

        if !selected {
            // Recompute accurate residual risk reasons based on the actual surviving set!
            let mut provider_summaries = Vec::new();
            for (p, d) in &causes {
                if actual_removed_set.contains(p.as_str()) {
                    provider_summaries.push(format!("依赖 {d} 的提供者 {p} 将被{}", action.past_label()));
                } else {
                    provider_summaries.push(format!("依赖 {d} 的提供者 {p} 虽然被保留但其自身依赖受损无法正常加载"));
                }
            }
            provider_summaries.sort();
            provider_summaries.dedup();
            residual_risks.push(format!(
                "模组 {file} 将被保留，但其运行条件受损（{}），可能导致游戏或服务端崩溃",
                provider_summaries.join("; ")
            ));
        }
    }

    let mut selected_cascade: Vec<_> = dependents.iter().filter(|m| m.selected).map(|m| m.file.clone()).collect();
    selected_cascade.sort();

    let mut residual_files: Vec<_> = dependents.iter().filter(|m| !m.selected).map(|m| m.file.clone()).collect();
    residual_files.sort();

    let confirmation_token = generate_token(
        ctx,
        report,
        action,
        target_file,
        &selected_cascade,
        &residual_files,
        &inventory_hash,
    )?;

    let mut selected_files = vec![target_file.to_string()];
    selected_files.extend(selected_cascade.clone());
    let total = selected_files.len();

    warnings.sort();
    warnings.dedup();
    unknown.sort();
    unknown.dedup();

    let requires_ack = !residual_risks.is_empty() || !warnings.is_empty() || !unknown.is_empty();

    Ok(Plan {
        confirmation_token,
        action,
        file: target_file.to_string(),
        cascade_files: selected_cascade,
        dependents,
        dormant_required_consumers,
        warnings,
        unknown,
        residual_risks,
        requires_ack,
        revision: report["revision"].clone(),
        total,
        selected_files,
    })
}

fn generate_token(
    ctx: &ModsContext,
    report: &Value,
    action: ImpactAction,
    target_file: &str,
    selected_cascade: &[String],
    residual_files: &[String],
    inventory_hash: &str,
) -> Result<String, ApiError> {
    let secret = process_secret()?;
    let payload = (
        secret,
        &ctx.id,
        &ctx.dir,
        match action {
            ImpactAction::Disable => "disable",
            ImpactAction::Delete => "delete",
        },
        target_file,
        selected_cascade,
        residual_files,
        inventory_hash,
        &report["instance_generation"],
        &report["operation_id"],
        &report["revision"],
    );
    let bytes = serde_json::to_vec(&payload).map_err(|e| api_error(e.to_string()))?;
    Ok(digest(&bytes))
}

/// Handler for POST /api/instances/:id/mods/impact/preview
#[allow(dead_code)]
pub async fn preview(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
    payload: Result<Json<ImpactPreviewBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = payload.map_err(|e| ApiError::Mods(ModsError::Invalid(e.body_text())))?.0;
    let ctx = load_context(&state.app, &id).await?;

    // Pre-check target file
    sanitize_file(&body.file)?;
    let (enabled_name, state_file) = split_state(&body.file)
        .ok_or_else(|| ApiError::Mods(ModsError::Invalid("模组文件名不合法".into())))?;
    if enabled_name == BRIDGE_COMPANION {
        return Err(ApiError::Mods(ModsError::BridgeProtected { action: "修改" }));
    }
    let source = resolve_mod_file(&ctx, &body.file)?;
    if !source.is_file() {
        return Err(ApiError::Mods(ModsError::NotFound));
    }
    if matches!(body.action, ImpactAction::Disable) && !state_file.enabled() {
        return Err(ApiError::Mods(ModsError::AlreadyInState { enabled: false }));
    }

    // Check diagnosis
    let report = match load_valid_diagnostic_report(&state, &ctx).await? {
        Some(rep) => rep,
        None => {
            // Trigger Diagnose (which syncs if needed)
            let task = state.app.request_mod_operation(&id, Kind::Diagnose, "impact_preview").await?;
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({
                    "preparing": true,
                    "task": task
                })),
            ));
        }
    };

    let plan = build_impact_plan(
        &ctx,
        &report,
        body.action,
        &body.file,
        body.cascade_files.as_deref(),
    )?;

    Ok((StatusCode::OK, Json(json!(plan))))
}

/// Handler for POST /api/instances/:id/mods/impact/commit
#[allow(dead_code)]
fn api_error_message(err: &ApiError) -> String {
    match err {
        ApiError::App(AppError::Conflict(m)) => m.clone(),
        ApiError::App(AppError::Invalid(m)) => m.clone(),
        ApiError::App(AppError::NotFound) => "实例不存在".into(),
        ApiError::App(AppError::Preflight(_)) => "预检查未通过".into(),
        ApiError::App(AppError::Unavailable) => "服务暂不可用".into(),
        ApiError::Mods(ModsError::NotFound) => "模组文件不存在".into(),
        ApiError::Mods(ModsError::Invalid(m)) => m.clone(),
        ApiError::Mods(ModsError::BridgeProtected { action }) => format!("MCS 平台桥接模组不可{action}"),
        ApiError::Mods(ModsError::AlreadyInState { enabled }) => {
            if *enabled { "模组已处于启用状态".into() } else { "模组已处于停用状态".into() }
        }
        ApiError::Mods(ModsError::Io(m)) => m.clone(),
        ApiError::Mods(other) => format!("{other:?}"),
    }
}
pub async fn commit(
    State(state): State<Arc<ModsState>>,
    Path(id): Path<String>,
    payload: Result<Json<ImpactCommitBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let body = payload.map_err(|e| ApiError::Mods(ModsError::Invalid(e.body_text())))?.0;
    if body.confirmation_token.trim().is_empty() {
        return Err(conflict("请先预览并确认操作计划"));
    }

    let token = body.confirmation_token.clone();
    let action_enum = body.action;
    let mutation_action = action_enum.to_mutation_action();

    let task_state = state.clone();
    let task_id = id.clone();

    let commit_permit = commit_semaphore()
        .try_acquire_owned()
        .map_err(|_| conflict("服务正忙，请稍后重试"))?;

    tokio::spawn(async move {
        let _permit = commit_permit;
        let _admission = task_state.app.mod_edit_lease(&task_id).await?;
        let pinned = task_state.app.pin_mod_write_instance(&task_id).await?;
        let ops = task_state.app.mod_operations();
        let (result, mut audit) = task_state.app.mod_files_write(&task_id, &pinned, |instance| async {
            let ctx = context_from_instance(instance);
            let mut audit = super::audit::Audit::begin(&task_state.app, &task_id, action_enum.event_kind()).await?;
            let result: Result<_, ApiError> = async {

            // Stat changes alone are not authoritative: a restored archive can
            // still match the confirmed bytes. Verify every actual hash below,
            // under this lifecycle lease, before any mutation or audit event.
            let report = load_diagnostic_snapshot(&ctx)
                .await?
                .ok_or_else(|| conflict("依赖分析不存在或已过期，请重新分析模组依赖"))?;

            if report.get("graph_schema").and_then(Value::as_u64) != Some(REQUIRED_GRAPH_SCHEMA) {
                return Err(conflict("依赖分析图架构版本不匹配（需要 graph_schema: 2），请重新分析模组依赖"));
            }

            if report["instance_generation"] != generation(&ctx).map_err(api_error)? {
                return Err(conflict("实例世代已变化，请重新预览并确认"));
            }

            // Inside the write gate: verify physical inventory before mutating any files!
            let expected: Vec<(String, String)> = report["files"]
                .as_array()
                .ok_or_else(|| conflict("依赖分析缺少物理文件清单"))?
                .iter()
                .map(|row| {
                    Ok((
                        row["file"].as_str().ok_or_else(|| conflict("缺少文件名"))?.into(),
                        row["sha512"].as_str().ok_or_else(|| conflict("缺少哈希"))?.into(),
                    ))
                })
                .collect::<Result<_, ApiError>>()?;
            let mods_dir = ctx.mods_dir();
            let verify_res = tokio::task::spawn_blocking(move || {
                verify_inventory(&mods_dir, &expected)
            })
            .await
            .map_err(|e| api_error(e.to_string()))?;

            if let Err(err) = verify_res {
                return Err(conflict(&format!("物理文件清单校验失败：{err}；请重新分析模组依赖")));
            }

            let plan = build_impact_plan(
                &ctx,
                &report,
                action_enum,
                &body.file,
                body.cascade_files.as_deref(),
            )?;

            if plan.confirmation_token != token {
                return Err(conflict("确认凭据已失效或计划已变更，请重新预览并确认"));
            }

            if plan.requires_ack && !body.acknowledge_risks {
                return Err(conflict("存在未确认的依赖风险或警告，请确认风险后提交"));
            }

            // Gather files to modify: target + selected cascade files
            let mut files_to_modify = vec![body.file.clone()];
            for item in &plan.dependents {
                if item.selected && item.file != body.file {
                    files_to_modify.push(item.file.clone());
                }
            }

            // Target collision check for disable
            if matches!(mutation_action, Action::Disable) {
                for file in &files_to_modify {
                    let (enabled_name, _) = split_state(file).ok_or_else(|| ApiError::Mods(ModsError::Invalid("文件名无效".into())))?;
                    let target = format!("{enabled_name}{USER_SUFFIX}");
                    if resolve_mod_file(&ctx, &target)?.exists() {
                        return Err(conflict(&format!("停用目标文件已存在：{target}")));
                    }
                }
            }

            let mut audit_plan = serde_json::to_value(&plan).map_err(|e| api_error(e.to_string()))?;
            if let Some(object) = audit_plan.as_object_mut() { object.remove("confirmation_token"); }
            audit.plan(&files_to_modify);
            let operation = audit.log.clone();

            audit.start_log(&task_state.app, &task_id, &format!("按影响计划{} {} 个模组\n", action_enum.label(), files_to_modify.len())).await?;

            task_state
                .app
                .record_mod_event(
                    &task_id,
                    action_enum.event_kind(),
                    format!("{} {} 个模组", action_enum.label(), files_to_modify.len()),
                    Some(operation.clone()),
                    json!({
                        "log_kind": "scan",
                        "target_file": body.file,
                        "files": files_to_modify,
                        "plan": audit_plan,
                        "unified_operation_id": audit.id(),
                    }),
                )
                .await?;

            let cache = ops.native.cache(&ctx, false).await.map_err(api_error)?;
            let mut changed = Vec::new();
            let mut partial_error = None;

            for (index, source) in files_to_modify.iter().enumerate() {
                let cloned = ctx.clone();
                let source_owned = source.clone();
                let reason = if *source == body.file {
                    "user"
                } else {
                    "missing_dependency"
                };
                let step = tokio::task::spawn_blocking(move || {
                    change_file(&cloned, &source_owned, mutation_action, reason)
                })
                .await
                .map_err(|e| api_error(e.to_string()))
                .and_then(|r| r);

                match step {
                    Ok(change) => {
                        audit.changed(source, &change.target, mutation_action.kind());
                        let stop_after = !change.warnings.is_empty();
                        for warning in change.warnings { audit.warning(warning); }
                        changed.push(change.target.clone());
                        if invalidate(&ctx).await.is_err() { audit.warning("diagnostic_invalidation_failed"); }
                        if note(cache.as_ref(), &ctx, source, &change.target, mutation_action).await.is_err() { audit.warning("metadata_refresh_failed"); }
                        if task_state.app.append_scan_log(&task_id, &operation, &[format!("已{} {source:?}", action_enum.past_label())]).await.is_err() { audit.warning("scan_log_write_failed"); }
                        if stop_after { audit.skip(&files_to_modify[index + 1..]); partial_error = Some("文件已改动，但持久化或状态记录未完成；请刷新核对".into()); break; }
                    }
                    Err(err) => {
                        audit.failed(source, &err);
                        audit.skip(&files_to_modify[index + 1..]);
                        partial_error = Some(api_error_message(&err));
                        break;
                    }
                }
            }


            if let Some(err_msg) = &partial_error {
                if changed.is_empty() {
                    return Err(conflict(err_msg));
                }
            }

            Ok((changed, operation, partial_error))
            }.await;
            if let Err(error) = &result { audit.rejected(error); }
            audit.close_log(&task_state.app, &task_id).await;
            Ok::<_, ApiError>((result, audit))
        }).await?;
        // Follow-up admission is also disconnect-owned, but never holds the
        // publication lease and never rewrites committed file changes as failure.
        let refresh_task = if !audit.changed.is_empty() {
            match task_state.app.request_mod_operation(&task_id, Kind::Diagnose, "impact_commit").await {
                Ok(task) => { audit.follow_up = Some(task.id.clone()); Some(task) }
                Err(_) => { audit.warning("diagnosis_admission_failed"); None }
            }
        } else { None };
        let unified_operation_id = audit.id().to_owned();
        audit.finish(&task_state.app).await;
        let (changed, operation, partial_error) = result?;
        Ok(Json(json!({
            "changed": changed, "log_id": operation, "unified_operation_id": unified_operation_id,
            "partial": partial_error.is_some(), "error": partial_error, "refresh_task": refresh_task,
        })))
    }).await.map_err(|_| ApiError::App(AppError::Unavailable))?
}

#[cfg(test)]
#[path = "impact/tests.rs"]
mod impact_tests;
