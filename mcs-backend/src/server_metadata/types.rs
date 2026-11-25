//! Core factual domain types for the server metadata subsystem.
//!
//! No business classification (`nonstandard`, recommended/installable opinions,
//! 120-hour Fabric rules) lives in this module.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const UID_MINECRAFT: &str = "net.minecraft";
pub const UID_FORGE: &str = "net.minecraftforge";
pub const UID_NEOFORGE: &str = "net.neoforged";
pub const UID_FABRIC_LOADER: &str = "net.fabricmc.fabric-loader";
pub const UID_FABRIC_INTERMEDIARY: &str = "net.fabricmc.intermediary";
pub const UID_FABRIC_INSTALLER: &str = "net.fabricmc.fabric-installer";

/// Prism components extracted from `PrismLauncher/meta-launcher`.
pub const PRISM_COMPONENT_UIDS: &[&str] = &[
    UID_MINECRAFT,
    UID_FORGE,
    UID_NEOFORGE,
    UID_FABRIC_LOADER,
    UID_FABRIC_INTERMEDIARY,
];

pub const PARSER_VERSION: &str = "2";

pub const SOURCE_PRISM: &str = "prism";
pub const SOURCE_MOJANG: &str = "mojang";
pub const SOURCE_FABRIC_LOADER: &str = "fabric_loader";
pub const SOURCE_FABRIC_INSTALLER: &str = "fabric_installer";

pub const PROVIDER_FABRIC: &str = "fabric";
pub const QUERY_FABRIC_MC_LOADERS: &str = "mc_loaders";
pub const QUERY_FABRIC_SERVER_JSON: &str = "server_json";

/// Freshness TTL for on-demand `provider_answer` entries (30 minutes).
pub const PROVIDER_ANSWER_TTL_SECS: i64 = 30 * 60;

#[derive(Debug, Clone, thiserror::Error)]
pub enum MetadataError {
    #[error("metadata catalog is not initialized yet")]
    NotInitialized,
    #[error("metadata generation {0} is no longer available")]
    GenerationExpired(i64),
    #[error("sync cancelled")]
    Cancelled,
    #[error("sync run {0} not found")]
    RunNotFound(String),
    #[error("sync run {0} already finished or committed")]
    RunAlreadyCommitted(String),
    #[error("upstream rate limited; retry after {retry_after_secs}s: {source_name}")]
    RateLimited {
        source_name: String,
        retry_after_secs: u64,
    },
    #[error("upstream error ({source_name}): {message}")]
    Upstream {
        source_name: String,
        message: String,
    },
    #[error("archive integrity error: {0}")]
    Integrity(String),
    #[error("storage error: {0}")]
    Storage(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationInfo {
    pub id: i64,
    pub prism_sha: Option<String>,
    pub mojang_fingerprint: Option<String>,
    pub fabric_loader_fingerprint: Option<String>,
    pub fabric_installer_fingerprint: Option<String>,
    pub parser_version: String,
    pub status: String,
    pub published_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceStateRecord {
    pub source_name: String,
    pub etag: Option<String>,
    pub commit_sha: Option<String>,
    pub fingerprint: Option<String>,
    pub last_checked_at: Option<i64>,
    pub last_succeeded_at: Option<i64>,
    pub retry_after_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseRecord {
    pub id: i64,
    pub generation_id: i64,
    pub component_uid: String,
    pub version: String,
    pub raw_type: Option<String>,
    pub official_stable: Option<bool>,
    pub recommended: Option<bool>,
    pub release_time_raw: Option<String>,
    pub release_time_utc: Option<i64>,
    pub sources_json: String,
    pub conflicts_json: Option<String>,
    pub entry_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequirementRecord {
    pub ordinal: i64,
    pub target_uid: String,
    pub constraint_kind: String,
    pub target_version: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McDetailRecord {
    pub generation_id: i64,
    pub mc_version: String,
    pub mojang_detail_url: Option<String>,
    pub mojang_detail_sha1: Option<String>,
    pub detail_status: String,
    pub java_major: Option<u32>,
    pub prism_java_majors_json: Option<String>,
    pub server_asset_id: Option<i64>,
    pub missing_reason: Option<String>,
    pub checked_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetRecord {
    pub id: i64,
    pub purpose: String,
    pub group_id: Option<String>,
    pub artifact_id: Option<String>,
    pub version: Option<String>,
    pub classifier: Option<String>,
    pub maven_path: Option<String>,
    pub url: Option<String>,
    pub hash_algo: Option<String>,
    pub hash_value: Option<String>,
    pub size_bytes: Option<u64>,
    pub source_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAnswerRecord {
    pub provider: String,
    pub query_kind: String,
    pub query_key: String,
    pub answer_rev: i64,
    pub status: String,
    pub payload_json: Option<String>,
    pub input_fingerprint: Option<String>,
    pub checked_at: i64,
    pub expires_at: i64,
    pub retry_after_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncRunRecord {
    pub run_id: String,
    pub status: String,
    pub stage: String,
    pub trigger: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub bytes_read: u64,
    pub entries_read: u64,
    pub supplemental_fetched: u64,
    pub prism_not_modified: bool,
    pub published_generation_id: Option<i64>,
    pub error: Option<String>,
    pub summary_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncProgressEvent {
    pub run_id: String,
    pub status: String,
    pub stage: String,
    pub progress: f64,
    pub bytes_read: u64,
    pub entries_read: u64,
    pub supplemental_fetched: u64,
    pub message: String,
    pub published_generation_id: Option<i64>,
    pub prism_not_modified: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentCounts {
    pub component_uid: String,
    pub total: u64,
    pub with_release_time: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAnswerStats {
    pub total: u64,
    pub listed: u64,
    pub empty_or_unsupported: u64,
    pub fetch_failed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogStatusSnapshot {
    pub active_generation: Option<GenerationInfo>,
    pub sources: Vec<SourceStateRecord>,
    pub latest_run: Option<SyncRunRecord>,
    pub active_run: Option<SyncRunRecord>,
    pub component_counts: Vec<ComponentCounts>,
    pub mc_detail_stats: McDetailStats,
    pub provider_answer_stats: ProviderAnswerStats,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McDetailStats {
    pub total: u64,
    pub ok: u64,
    pub no_server: u64,
    pub pending: u64,
    pub fetch_failed: u64,
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Parse an RFC 3339 / ISO-8601 timestamp string (e.g. `2023-06-12T13:25:51+00:00`,
/// `2024-06-13T12:00:00Z`, `2023-06-07T09:10:00.123+02:00`) into UTC Unix seconds.
/// Returns `None` for malformed or ambiguous dates (never guesses timezone).
pub fn parse_rfc3339_utc_secs(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let minute: u32 = s[14..16].parse().ok()?;
    let second: u32 = s[17..19].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut rest = &s[19..];
    // Optional fractional seconds `.123456`
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }

    let offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' {
        let sign = if rest.as_bytes()[0] == b'+' { 1i64 } else { -1i64 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else if rest.len() == 5 && matches!(rest.as_bytes()[0], b'+' | b'-') {
        let sign = if rest.as_bytes()[0] == b'+' { 1i64 } else { -1i64 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[3..5].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month as i64, day as i64);
    let secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second.min(59) as i64))?
        .checked_sub(offset_secs)?;
    Some(secs)
}

/// Format UTC Unix seconds as ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_utc_rfc3339(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's exact civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's exact days-to-civil inverse algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}
