//! Bounded, non-executing JAR inspection and batch dependency validation.
//! This checks declared metadata and ZIP CRCs, not bytecode safety or malware.
mod inspection;
pub(crate) use inspection::preflight_directory;
mod resolution;
#[cfg(test)]
mod tests;

use super::types::{MAX_PLAN_ITEMS, MAX_PLAN_TOTAL_BYTES, MAX_SINGLE_FILE_BYTES};
#[cfg(test)]
use super::types::InstalledModRecord;
use crate::mod_scanner::CachedFile;
use crate::modmeta::{ModMetadata, ProvidedId};
use crate::modpack::ModLoaderType;
use std::path::Path;

pub fn loader_str(loader: ModLoaderType) -> &'static str {
    match loader {
        ModLoaderType::NeoForge => "neoforge",
        ModLoaderType::Forge => "forge",
        ModLoaderType::Fabric => "fabric",
        ModLoaderType::Quilt => "quilt",
    }
}

pub fn validate_mod_file_name(name: &str) -> Result<(), String> {
    // The resolver, upload inspection and publisher must agree on safe leaf names.
    // Spaces, brackets and Unicode are legitimate upstream names, not path traversal.
    super::resolver::validate_safe_mod_filename(name)
        .map_err(|reason| format!("模组文件名不合法: {reason}"))
}

pub fn base_jar_name(name: &str) -> Option<&str> {
    let base = name.strip_suffix(".disabled")
        .or_else(|| name.strip_suffix(".client-only-disabled")).unwrap_or(name);
    base.ends_with(".jar").then_some(base)
}

/// Paths must be independent, private staging files. Never pass public/mods paths
/// as writable staging. Inspection takes a bounded private snapshot before parsing.
#[derive(Clone, Copy)]
pub struct JarArtifact<'a> {
    pub path: &'a Path,
    pub file_name: &'a str,
}

#[derive(Clone, Copy)]
pub struct ValidationEnvironment<'a> {
    pub mc_version: &'a str,
    pub loader: Option<ModLoaderType>,
    pub loader_version: Option<&'a str>,
    /// Actual selected runtime version, not an MC-version-derived guess.
    pub java_version: Option<&'a str>,
    /// Independently established language runtime versions, never NeoForge's release version.
    pub language_versions: &'a [(String, String)],
    pub language_providers_ambiguous: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationRisk {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct ArtifactValidation {
    pub file_name: String,
    pub size_bytes: u64,
    pub metadata: ModMetadata,
    pub sha1: String,
    pub sha512: String,
    pub provided: Vec<ProvidedId>,
    pub risks: Vec<ValidationRisk>,
    pub blockers: Vec<String>,
    pub needed_risk_codes: Vec<String>,
    pub missing_server_dependencies: Vec<String>,
    // Includes nested declarations; ModMetadata currently only exposes root breaks.
    pub(crate) breaks: Vec<crate::modmeta::ModDependencyRef>,
    pub(crate) declared_dependencies: Vec<crate::modmeta::ModDependencyRef>,
    pub(crate) language_requirements: Vec<(String, String)>,
}

impl ArtifactValidation {
    pub(crate) fn risk(&mut self, code: impl Into<String>, message: impl Into<String>) {
        let code = code.into();
        if !self.needed_risk_codes.contains(&code) { self.needed_risk_codes.push(code.clone()); }
        let risk = ValidationRisk { code, message: message.into() };
        if !self.risks.contains(&risk) { self.risks.push(risk); }
    }

    /// Call before publishing ANY staged file, with codes acknowledged for this
    /// exact plan. Merely producing a preview does not authorize publication.
    pub fn ensure_publishable(&self, acknowledged: &[String]) -> Result<(), String> {
        if !self.blockers.is_empty() { return Err(self.blockers.join("; ")); }
        let missing: Vec<_> = self.needed_risk_codes.iter()
            .filter(|code| !acknowledged.contains(code)).cloned().collect();
        if !missing.is_empty() { return Err(format!("尚未确认风险: {}", missing.join(", "))); }
        Ok(())
    }
}

/// Validate all staged artifacts together; filename strings are NEVER providers.
/// `installed` MUST be a current, filesystem-verified cache snapshot supplied by
/// the caller. This function cannot establish cache freshness without mods paths.
/// Err means the batch budget/input contract failed. Per-artifact failures remain
/// in `blockers`. No file may be published until ALL results pass ensure_publishable.
/// Revalidate the staged SHA-512 and installed snapshot at commit under the lock.
pub fn validate_jar_batch(
    artifacts: &[JarArtifact<'_>],
    environment: ValidationEnvironment<'_>,
    installed: &[CachedFile],
) -> Result<Vec<ArtifactValidation>, String> {
    if artifacts.is_empty() || artifacts.len() > MAX_PLAN_ITEMS {
        return Err(format!("计划文件数量须为 1..={MAX_PLAN_ITEMS}"));
    }
    let mut total = 0u64;
    for artifact in artifacts {
        validate_mod_file_name(artifact.file_name)?;
        let size = std::fs::symlink_metadata(artifact.path).map_err(|e| e.to_string())?;
        if !size.is_file() || size.len() > MAX_SINGLE_FILE_BYTES {
            return Err(format!("{} 不是普通文件或超过 256 MiB", artifact.file_name));
        }
        total = total.checked_add(size.len()).ok_or("计划字节数溢出")?;
        if total > MAX_PLAN_TOTAL_BYTES { return Err("计划超过 512 MiB".into()); }
    }
    let mut budget = inspection::InspectionBudget::default();
    let mut results = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let mut result = ArtifactValidation { file_name: artifact.file_name.into(), ..Default::default() };
        if let Err(error) = inspection::inspect(*artifact, environment.loader, &mut budget, &mut result) {
            result.blockers.push(format!("{}: {error}", artifact.file_name));
        }
        results.push(result);
    }
    resolution::resolve(&mut results, environment, installed);
    Ok(results)
}

/// Legacy upload adapter. This input type lacks descriptor provenance and nested
/// provider versions: it may detect collisions, but cannot prove dependencies.
/// Migrate callers to validate_jar_batch for authoritative installed resolution.
#[cfg(test)]
pub struct ValidatedJar {
    pub file_name: String,
    pub mod_id: String,
    pub name: String,
    pub version: Option<String>,
    pub sha1: String,
    pub sha512: String,
    pub is_client_only: bool,
    pub missing_server_dependencies: Vec<String>,
    pub conflicts: Vec<String>,
    pub issues: Vec<String>,
    pub risks: Vec<ValidationRisk>,
    pub needed_risk_codes: Vec<String>,
}

#[cfg(test)]
pub fn validate_jar_file(
    jar_path: &Path,
    file_name: &str,
    mc_version: &str,
    loader: Option<ModLoaderType>,
    loader_version: Option<&str>,
    installed_inventory: &[InstalledModRecord],
    _plan_artifacts_mod_ids: &[String],
) -> Result<ValidatedJar, String> {
    let environment = ValidationEnvironment { mc_version, loader, loader_version, java_version: None, language_versions: &[], language_providers_ambiguous: false };
    let mut result = validate_jar_batch(&[JarArtifact { path: jar_path, file_name }], environment, &[])?
        .pop().ok_or("缺少校验结果")?;
    for installed in installed_inventory {
        if base_jar_name(&installed.file_name).is_some_and(|name| name.eq_ignore_ascii_case(file_name))
            || installed.sha512.as_deref().is_some_and(|hash| !hash.is_empty() && hash == result.sha512)
            || installed.enabled && installed.mod_id.as_ref().is_some_and(|id| result.provided.iter().any(|p| p.id.eq_ignore_ascii_case(id)))
        {
            result.blockers.push(format!("与已安装文件冲突: {}", installed.file_name));
        }
    }
    // Old upload consumers only forward client/missing-dependency risks. Fail
    // closed for other unknown facts rather than silently losing their risk codes.
    for risk in &result.risks {
        if risk.code != "client_only_environment" && !risk.code.starts_with("missing_dependency_") {
            result.blockers.push(format!("旧上传接口无法确认此风险: {}", risk.message));
        }
    }
    let id = result.metadata.mod_id.clone().unwrap_or_else(|| file_name.into());
    Ok(ValidatedJar {
        file_name: file_name.into(), mod_id: id.clone(),
        name: result.metadata.name.clone().unwrap_or(id), version: result.metadata.version.clone(),
        sha1: result.sha1, sha512: result.sha512,
        is_client_only: result.metadata.environment == Some(crate::modmeta::ModEnvironment::Client),
        missing_server_dependencies: result.missing_server_dependencies,
        conflicts: result.blockers, issues: result.risks.iter().map(|r| r.message.clone()).collect(),
        risks: result.risks, needed_risk_codes: result.needed_risk_codes,
    })
}
