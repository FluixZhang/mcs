use super::*;
use crate::modmeta::{self, ModEnvironment, RangeMatch};

pub(super) fn resolve(results: &mut [ArtifactValidation], env: ValidationEnvironment<'_>, installed: &[CachedFile]) {
    for result in results.iter_mut() {
        if result.metadata.environment == Some(ModEnvironment::Client) {
            result.risk("client_only_environment", "模组声明仅客户端运行；服务端发布必须先明确确认风险");
        }
        if let Some(range) = result.metadata.mc_range.as_deref() {
            match modmeta::version_range_verdict(range, env.mc_version) {
                RangeMatch::Match => {},
                RangeMatch::NoMatch => result.blockers.push(format!("Minecraft {} 不满足 {range}", env.mc_version)),
                RangeMatch::Unknown => result.risk("environment_version_unknown", "无法验证 Minecraft 版本范围"),
            }
        }
    }
    let filenames: Vec<_> = results.iter().map(|r| r.file_name.clone()).collect();
    for (index, result) in results.iter_mut().enumerate() {
        for row in installed.iter().filter(|r| r.missing_ms.is_none()) {
            if base_jar_name(&row.file).is_some_and(|name| name.eq_ignore_ascii_case(&result.file_name)) {
                result.blockers.push(format!("同名文件或停用变体已存在: {}", row.file));
            }
        }
        for (other_index, other) in filenames.iter().enumerate() {
            if index == other_index { continue; }
            if result.file_name.eq_ignore_ascii_case(other) {
                result.blockers.push(format!("计划中重复文件名: {other}"));
            }
        }
        result.blockers.sort(); result.blockers.dedup();
    }
}
