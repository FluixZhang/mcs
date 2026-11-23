//! Safety-grade installed metadata comes from explicit Diagnose, never info-only
//! Sync rows or the bounded presentation graph. Call under the lifecycle gate.
use crate::instance::paths::{MOD_DIAGNOSTICS, MOD_METADATA};
use super::*;
use std::fs::File;
use std::os::unix::fs::MetadataExt;

pub(super) fn context_key(ctx: &ModsContext) -> Value {
    json!({"instance_id": ctx.id, "mc_version": ctx.mc_version, "loader": ctx.loader, "loader_version": ctx.loader_version})
}

impl Native {
    pub async fn installed_facts(&self, ctx: &ModsContext, root: &File, records: Vec<CachedFile>, physical: &HashMap<String, String>) -> Result<Vec<CachedFile>, String> {
        if physical.is_empty() && records.is_empty() { return Ok(records); }
        static READERS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
        let permit = READERS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
            .try_acquire_owned().map_err(|_| "已安装事实核对繁忙，请稍后重试".to_string())?;
        let root = root.try_clone().map_err(|e| e.to_string())?;
        let ctx = ctx.clone();
        let physical = physical.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let metadata = Directory::instance_with_root(&root, MOD_METADATA, false).map_err(|e| e.to_string())?
                .ok_or("缺少模组信息，请先同步并分析模组依赖")?;
            let owner = metadata.read::<Value>("owner.json", 4096).map_err(|e| e.to_string())?.ok_or("缺少模组信息来源，请重新同步")?;
            let revision = metadata.read::<Value>("revision.json", 4096).map_err(|e| e.to_string())?.ok_or("缺少同步版本，请重新同步")?;
            let diagnostics = Directory::instance_with_root(&root, MOD_DIAGNOSTICS, false).map_err(|e| e.to_string())?
                .ok_or("缺少完整已安装事实，请先分析模组依赖")?;
            let report = diagnostics.read::<Value>("latest.json", REPORT_CAP as u64).map_err(|e| e.to_string())?
                .ok_or("缺少依赖分析报告，请先分析模组依赖")?;
            let stat = root.metadata().map_err(|e| e.to_string())?;
            let generation = json!({"device": stat.dev(), "inode": stat.ino()});
            restore(&ctx, &generation, &owner, &revision, &report, records, &physical)
        }).await.map_err(|e| e.to_string())?
    }
}

fn restore(ctx: &ModsContext, generation: &Value, owner: &Value, revision: &Value, report: &Value,
           mut records: Vec<CachedFile>, physical: &HashMap<String, String>) -> Result<Vec<CachedFile>, String> {
    let bad = || "已安装事实来源、版本或清单不匹配，请重新同步并分析模组依赖".to_string();
    if owner["schema"] != 1 || owner["instance_id"] != ctx.id
        || revision["id"].as_str().is_none_or(str::is_empty)
        || report["revision"] != revision["id"] || report["schema"] != 1
        || report["operation_id"].as_str().is_none_or(str::is_empty)
        || report["instance_generation"] != *generation
        || report["facts_schema"] != 1 || report["facts_parser_version"] != crate::mod_scanner::PARSER_VERSION
        || report["facts_context"] != context_key(ctx) {
        return Err(bad());
    }
    let files = report["files"].as_array().ok_or_else(bad)?;
    let facts = report["local_facts"].as_array().ok_or_else(bad)?;
    if files.len() != physical.len() || facts.len() != physical.len() || records.len() != physical.len() { return Err(bad()); }
    let mut seen = std::collections::HashSet::new();
    for file in files {
        let name = file["file"].as_str().ok_or_else(bad)?;
        let hash = file["sha512"].as_str().ok_or_else(bad)?;
        if !seen.insert(name) || hash.len() != 128 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || physical.get(name).map(String::as_str) != Some(hash) { return Err(bad()); }
    }
    let mut by_name = HashMap::new();
    for fact in facts {
        let name = fact["file"].as_str().ok_or_else(bad)?;
        if !physical.contains_key(name) || by_name.insert(name, fact).is_some() { return Err(bad()); }
    }
    seen.clear();
    for row in &mut records {
        if !seen.insert(row.file.as_str()) || row.missing_ms.is_some() || !row.hashes.is_valid()
            || row.parser_version != crate::mod_scanner::PARSER_VERSION
            || physical.get(&row.file) != Some(&row.hashes.sha512)
            || row.enabled != row.file.ends_with(".jar") { return Err(bad()); }
        let fact = by_name.get(row.file.as_str()).ok_or_else(bad)?;
        let metadata: modmeta::ModMetadata = serde_json::from_value(fact["metadata"].clone()).map_err(|_| bad())?;
        // Round-trip equality rejects omitted/defaulted fields: the producer must
        // have persisted the actual full parser output, not an abbreviated view.
        if serde_json::to_value(&metadata).map_err(|_| bad())? != fact["metadata"]
            || fact["complete"] != metadata.server_facts_complete
            || fact["dependencies"] != json!(metadata.server_dependencies)
            || fact["provided"] != json!(metadata.server_provided)
            || fact["issues"] != json!(metadata.server_fact_issues)
            || fact["parse_error"] != json!(metadata.parse_error) { return Err(bad()); }
        if row.enabled && (!metadata.server_facts_complete || metadata.server_dependencies.is_none()
            || metadata.server_provided.is_none() || metadata.server_language_requirements.is_none() || metadata.parse_error.is_some() || !metadata.server_fact_issues.is_empty()) {
            return Err(format!("{} 的完整已安装事实不可用，请重新分析并处理解析问题", row.file));
        }
        row.provided = metadata.server_provided.clone().unwrap_or_default();
        row.metadata = metadata;
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
