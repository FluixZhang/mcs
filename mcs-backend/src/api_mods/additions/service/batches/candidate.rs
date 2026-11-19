//! Canonical metadata to immutable acquisition slots. No artifact I/O.
use super::types::*;
use crate::api_mods::additions::{resolver::{is_trusted_cdn_url, validate_safe_mod_filename}, types::{InternalArtifact, MAX_SINGLE_FILE_BYTES}};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub file: AcquisitionFile,
    pub url: Option<String>,
    pub restricted: bool,
}
fn hash(value: Option<&str>, length: usize) -> Result<Option<String>, String> {
    value.map(|v| {
        if v.len() == length && v.bytes().all(|b| b.is_ascii_hexdigit()) { Ok(v.to_ascii_lowercase()) }
        else { Err("平台校验哈希格式无效".into()) }
    }).transpose()
}
impl Candidate {
    pub fn parse(identity: PlatformIdentity, project: &Value, version: &Value, item: &str) -> Result<Self, String> {
        let canonical = match identity.provider {
            Platform::Modrinth => project["id"].as_str() == Some(&identity.project_id) && project["project_type"] == "mod"
                && version["id"].as_str() == Some(&identity.version_id) && version["project_id"].as_str() == Some(&identity.project_id),
            Platform::Curseforge => project["id"].as_u64().map(|id| id.to_string()).as_ref() == Some(&identity.project_id)
                && project["classId"] == 6 && project["gameId"] == 432
                && version["id"].as_u64().map(|id| id.to_string()).as_ref() == Some(&identity.version_id)
                && version["modId"].as_u64().map(|id| id.to_string()).as_ref() == Some(&identity.project_id),
        };
        if !canonical { return Err("项目/版本归属未经规范元数据证明".into()); }
        for id in [&identity.project_id, &identity.version_id] { crate::catalog::query::id(identity.provider.catalog(), id).map_err(|_| "平台标识无效")?; }
        for key in ["sha1", "sha512"] {
            if identity.provider == Platform::Modrinth && version["files"].as_array().is_some_and(|files| files.iter().any(|f|
                f.get("hashes").and_then(|h| h.get(key)).is_some_and(|v| !v.is_null() && !v.is_string()))) {
                return Err("平台校验哈希类型无效".into());
            }
        }
        let mr = identity.provider == Platform::Modrinth;
        let file = if mr {
            let files = version["files"].as_array().ok_or("平台没有提供文件列表")?;
            if files.iter().filter(|f| f["primary"] == true).count() > 1 { return Err("平台提供了多个主文件，无法确定候选".into()); }
            files.iter().find(|f| f["primary"] == true).or_else(|| files.first()).ok_or("平台文件列表为空")?
        } else { version };
        let filename = file[if mr { "filename" } else { "fileName" }].as_str().ok_or("平台缺少文件名")?;
        validate_safe_mod_filename(filename)?;
        let size = file[if mr { "size" } else { "fileLength" }].as_u64();
        if size.is_some_and(|n| n == 0 || n > MAX_SINGLE_FILE_BYTES) { return Err("候选文件超过单文件大小限制或大小为零".into()); }
        let sha1 = if mr { hash(file.pointer("/hashes/sha1").and_then(Value::as_str), 40)? }
        else {
            let hashes: Vec<_> = file["hashes"].as_array().into_iter().flatten()
                .filter(|h| h["algo"].as_u64() == Some(1)).collect();
            if hashes.len() > 1 { return Err("平台提供重复的 SHA-1 声明".into()); }
            hash(hashes.first().and_then(|h| h["value"].as_str()), 40)?
        };
        let sha512 = if mr { hash(file.pointer("/hashes/sha512").and_then(Value::as_str), 128)? } else { None };
        let restricted = !mr && project["allowModDistribution"].as_bool() == Some(false);
        let raw_url = file[if mr { "url" } else { "downloadUrl" }].as_str().filter(|u| !u.trim().is_empty() && u.len() <= 4096);
        let url = raw_url.filter(|u| is_trusted_cdn_url(identity.provider.catalog(), u)).map(str::to_owned);
        let identifiable = size.is_some() && (sha1.is_some() || sha512.is_some());
        let mut allowed = Vec::new();
        if identifiable {
            if !restricted && url.is_some() { allowed.push(AcquisitionMethod::OfficialDownload); }
            allowed.push(AcquisitionMethod::UploadExact);
            if sha1.is_some() { allowed.push(AcquisitionMethod::ModrinthExact); }
        }
        let (code, message) = if !identifiable {
            (Some("identity_unverifiable"), Some("平台未提供可信的文件大小及校验哈希，不能将上传文件认定为此候选"))
        } else if restricted {
            (Some("distribution_restricted"), Some("CurseForge 已限制自动分发；可从 Modrinth 同步相同文件，或从官方页面下载后上传"))
        } else if raw_url.is_some() && url.is_none() {
            (Some("unsafe_origin"), Some("平台下载地址不满足官方来源校验，请手动获取或显式尝试精确同步"))
        } else if url.is_none() {
            (Some("download_unavailable"), Some("平台暂未提供可用下载地址；这不表示作者已限制分发"))
        } else { (None, None) };
        let project_url = if mr { format!("https://modrinth.com/mod/{}", identity.project_id) }
            else { format!("https://www.curseforge.com/projects/{}", identity.project_id) };
        let file_url = if mr { Some(format!("https://modrinth.com/mod/{}/version/{}", identity.project_id, identity.version_id)) }
        else { project["slug"].as_str().filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            .map(|s| format!("https://www.curseforge.com/minecraft/mc-mods/{s}/files/{}", identity.version_id)) };
        Ok(Self { url, restricted, file: AcquisitionFile {
            file_id: crate::api_mods::additions::types::secure_random_token(), item_ids: vec![item.into()], identity,
            filename: filename.into(), expected_size: size, expected_hashes: Hashes { sha1, sha512 },
            state: FileState::Pending, reason_code: code.map(str::to_owned), message: message.map(str::to_owned),
            allowed_methods: allowed, official_project_url: Some(project_url), official_file_url: file_url,
            observed_hashes: None, acquired_via: None, acquired_identity: None,
        } })
    }
    pub fn artifact(&self, dependency: bool) -> Result<InternalArtifact, String> {
        let size_bytes = self.file.expected_size.ok_or("候选缺少可信大小")?;
        if self.file.expected_hashes.sha1.is_none() && self.file.expected_hashes.sha512.is_none() { return Err("候选缺少可信哈希".into()); }
        Ok(InternalArtifact { file_name: self.file.filename.clone(), download_url: self.url.clone(), size_bytes,
            sha1: self.file.expected_hashes.sha1.clone(), sha512: self.file.expected_hashes.sha512.clone(),
            is_dependency: dependency, relation: dependency.then(|| "required".into()), staged_path: None })
    }
    pub fn matches(&self, size: u64, sha1: &str, sha512: &str) -> bool {
        self.file.expected_size == Some(size)
            && (self.file.expected_hashes.sha1.is_some() || self.file.expected_hashes.sha512.is_some())
            && self.file.expected_hashes.sha1.as_ref().is_none_or(|h| h.eq_ignore_ascii_case(sha1))
            && self.file.expected_hashes.sha512.as_ref().is_none_or(|h| h.eq_ignore_ascii_case(sha512))
    }
}
