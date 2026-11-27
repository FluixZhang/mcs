use super::*;

pub(super) type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
pub(super) struct ApiError(pub(super) StatusCode, pub(super) String);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}
pub(super) fn invalid(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message.into())
}
pub(super) fn unavailable(_: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "Import storage unavailable".into())
}

pub(super) fn epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}
pub(super) fn random_id() -> std::io::Result<String> {
    let mut bytes = [0u8; 20];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}
pub(super) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 200 && !name.chars().any(char::is_control)
}
/// Base-server version identifiers: 1..64 chars of `[0-9A-Za-z._+-]`.
pub(super) fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
}
/// Canonical lowercase loader family used in the API and loader identity.
pub(super) fn loader_slug(loader: ModLoaderType) -> &'static str {
    match loader {
        ModLoaderType::NeoForge => "neoforge",
        ModLoaderType::Forge => "forge",
        ModLoaderType::Fabric => "fabric",
        ModLoaderType::Quilt => "quilt",
    }
}
pub(super) fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}
pub(super) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) owner: String,
    pub(super) kind: String,
    pub(super) created: u64,
    #[serde(default = "one")]
    pub(super) next_seq: u64,
    pub(super) snapshot: Value,
    #[serde(default)]
    pub(super) origin: Option<ModpackOriginInfo>,
    #[serde(default)]
    pub(super) in_use: bool,
    /// True while an upload/analysis/installation task still owns the job's
    /// files. Reset to false on restart (no worker survives a restart).
    #[serde(default)]
    pub(super) worker_active: bool,
}
fn one() -> u64 {
    1
}
impl Record {
    pub(super) fn active(&self) -> bool {
        self.worker_active
            || self.in_use
            || matches!(self.snapshot.get("status").and_then(Value::as_str), Some("running" | "blocked"))
    }
}

/// Removal priority when reclaiming capacity: installations (no archive) first,
/// then failed/cancelled imports, then the oldest succeeded imports.
pub(super) fn kind_rank(record: &Record) -> u8 {
    let status = record.snapshot.get("status").and_then(Value::as_str).unwrap_or("");
    match record.kind.as_str() {
        "installation" => 0,
        _ if status == "succeeded" => 2,
        _ => 1,
    }
}

/// Remove idle cancelled tombstones and expired inactive jobs. Active jobs (a
/// live worker, an installation in use, or a running status) are never touched.
/// Returns the `(id, owner)` of every job actually removed so callers can
/// announce `removed` frames to connected streams.
pub(super) fn sweep(jobs: &mut HashMap<String, Record>, root: &FsPath) -> Vec<(String, String)> {
    let now = epoch();
    let removable: Vec<String> = jobs
        .iter()
        .filter(|(_, record)| {
            if record.active() {
                return false;
            }
            let cancelled = record.snapshot.get("status").and_then(Value::as_str) == Some("cancelled");
            cancelled || now.saturating_sub(record.created) > TTL
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut removed = Vec::new();
    for id in removable {
        if std::fs::remove_dir_all(root.join(&id)).is_ok() {
            if let Some(record) = jobs.remove(&id) {
                removed.push((id, record.owner));
            }
        }
    }
    removed
}

/// Reclaim capacity so a new job can be created, evicting the lowest-priority
/// inactive jobs. Stops once below [`MAX_JOBS`] or when only active jobs remain.
/// Returns the `(id, owner)` of every job actually evicted.
pub(super) fn evict_for_capacity(jobs: &mut HashMap<String, Record>, root: &FsPath) -> Vec<(String, String)> {
    let mut removed = Vec::new();
    while jobs.len() >= MAX_JOBS {
        let victim = jobs
            .iter()
            .filter(|(_, record)| !record.active())
            .min_by_key(|(_, record)| (kind_rank(record), record.created))
            .map(|(id, _)| id.clone());
        match victim {
            Some(id) => {
                let _ = std::fs::remove_dir_all(root.join(&id));
                if let Some(record) = jobs.remove(&id) {
                    removed.push((id, record.owner));
                }
            }
            None => break,
        }
    }
    removed
}

/// Append a bounded, sequenced log line. Extracted so it can be unit tested
/// without a full coordinator.
pub(super) fn push_log(record: &mut Record, stage: &str, level: &str, message: &str) {
    let seq = record.next_seq;
    record.next_seq = record.next_seq.saturating_add(1);
    let Some(logs) = record.snapshot.get_mut("logs").and_then(Value::as_array_mut) else {
        return;
    };
    if logs.len() >= MAX_LOGS {
        logs.remove(0);
    }
    logs.push(json!({
        "seq": seq,
        "stage": stage,
        "level": level,
        "message": truncate(message, 2000),
    }));
}

/// `POST /api/installations/base` body. `loader_version` is a precise loader
/// build for the non-vanilla families and must be null for vanilla. Java is
/// resolved server-side from `mc_version`/`kind`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BaseInstallInput {
    pub(super) kind: String,
    pub(super) mc_version: String,
    #[serde(default)]
    pub(super) loader_version: Option<String>,
    pub(super) name: String,
    pub(super) instance_id: String,
    #[serde(default)]
    pub(super) agree_eula: bool,
}

/// Validate a base-server request. Returns the mapped loader (None for vanilla)
/// and the normalized loader version (None for vanilla).
pub(super) fn validate_base(request: &BaseInstallInput) -> Result<(Option<ModLoaderType>, Option<String>), String> {
    let loader = match request.kind.as_str() {
        "vanilla" => None,
        "neoforge" => Some(ModLoaderType::NeoForge),
        "forge" => Some(ModLoaderType::Forge),
        "fabric" => Some(ModLoaderType::Fabric),
        _ => return Err("kind must be one of vanilla, neoforge, forge, fabric".into()),
    };
    if !valid_id(&request.instance_id) || !valid_name(&request.name) {
        return Err(
            "instance_id must be 1..64 ASCII letters/digits/-/_ and name 1..200 characters without control characters"
                .into(),
        );
    }
    if !valid_version(&request.mc_version) {
        return Err("mc_version must be 1..64 characters of [0-9A-Za-z._+-]".into());
    }
    let loader_version = match loader {
        None => None,
        Some(_) => {
            let version = request.loader_version.as_deref().unwrap_or("");
            if !valid_version(version) {
                return Err(
                    "loader_version is required for non-vanilla kinds and must be 1..64 characters of [0-9A-Za-z._+-]"
                        .into(),
                );
            }
            if loader == Some(ModLoaderType::NeoForge) {
                crate::installer::loader::validate_neoforge_release(&request.mc_version, version)?;
            }
            Some(version.to_string())
        }
    };
    Ok((loader, loader_version))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteRequest {
    pub(crate) provider: String,
    pub(crate) project_id: String,
    pub(crate) version_id: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstallInput {
    pub(super) import_id: String,
    pub(super) name: String,
    pub(super) instance_id: String,
    #[serde(default)]
    pub(super) agree_eula: bool,
    #[serde(default = "default_sync_mod_info")]
    pub(super) sync_mod_info: bool,
}

fn default_sync_mod_info() -> bool { true }
