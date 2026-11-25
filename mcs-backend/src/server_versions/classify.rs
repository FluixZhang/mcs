//! Application-layer version classification and deterministic numeric version ordering.
//!
//! All classification fields (`channel`, `nonstandard`, `reason`) are computed on read
//! from factual metadata and are NEVER written back to `catalog.sqlite`.

use crate::server_metadata::{UID_FABRIC_LOADER, UID_FORGE, UID_MINECRAFT, UID_NEOFORGE};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Release,
    Preview,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    pub channel: Channel,
    pub nonstandard: bool,
    pub reason: String,
}

impl Classification {
    /// Strict eligibility rule for `release_only=true`:
    /// must be confirmed `release` AND standard numbering (`!nonstandard`).
    pub fn is_release_only_eligible(&self) -> bool {
        self.channel == Channel::Release && !self.nonstandard
    }
}

/// True iff `version` consists of 2 to 4 dot-separated pure non-negative integers
/// without prerelease or build suffixes (e.g., `26.1`, `1.20.1`, `47.3.0`, `14.23.5.2860`).
pub fn is_standard_numeric_version(version: &str) -> bool {
    let v = version.trim();
    if v.is_empty() {
        return false;
    }
    let parts: Vec<&str> = v.split('.').collect();
    if !(2..=4).contains(&parts.len()) {
        return false;
    }
    parts
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Detect explicit preview / prerelease / snapshot / build markers in a version string.
pub fn has_prerelease_marker(version: &str) -> bool {
    let lower = version.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Weekly Minecraft snapshot like `24w14a` or `25w02a`
    if is_weekly_snapshot(&lower) {
        return true;
    }
    for token in [
        "-alpha",
        "-beta",
        "-rc",
        "-pre",
        ".alpha",
        ".beta",
        ".rc",
        ".pre",
        "snapshot",
        "+snapshot",
        "-dev",
        "-test",
        "combat",
        "experimental",
    ] {
        if lower.contains(token) {
            return true;
        }
    }
    false
}

fn is_weekly_snapshot(lower: &str) -> bool {
    let b = lower.as_bytes();
    b.len() >= 6
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'w'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5].is_ascii_lowercase()
}

/// Classify a release factually into application-layer `channel`, `nonstandard`, and `reason`.
pub fn classify_release(
    component_uid: &str,
    version: &str,
    raw_type: Option<&str>,
    official_stable: Option<bool>,
) -> Classification {
    let standard_num = is_standard_numeric_version(version);
    let prerelease = has_prerelease_marker(version);
    let raw_lower = raw_type.map(|s| s.trim().to_ascii_lowercase());

    match component_uid {
        UID_MINECRAFT => {
            let (channel, base_reason) = match raw_lower.as_deref() {
                Some("release") => (Channel::Release, "Mojang 官方正式版"),
                Some("snapshot") => (Channel::Preview, "Mojang 快照版"),
                Some("old_alpha") => (Channel::Preview, "Mojang 早期 Alpha 版本"),
                Some("old_beta") => (Channel::Preview, "Mojang 早期 Beta 版本"),
                Some("preview") | Some("pre-release") | Some("rc") => {
                    (Channel::Preview, "Mojang 预览版本")
                }
                Some(_) => (Channel::Unknown, "Mojang 未识别的版本类型"),
                None => (Channel::Unknown, "缺少 Mojang 官方版本类型"),
            };
            let nonstandard = !standard_num;
            let reason = if nonstandard && channel == Channel::Release {
                format!("{base_reason}（非标准数字编号）")
            } else if nonstandard {
                format!("{base_reason}（非常规编号）")
            } else {
                base_reason.to_string()
            };
            Classification {
                channel,
                nonstandard,
                reason,
            }
        }
        UID_FABRIC_LOADER => {
            // Note: Fabric Meta's `stable` boolean only marks the SINGLE latest recommended
            // release (`true` for the newest release, `false` for all historical releases).
            // Therefore `official_stable == Some(false)` does NOT indicate a preview/beta build.
            // Classify by prerelease markers & standard numeric form, while surfacing
            // `official_stable == Some(true)` as the latest recommended release hint.
            if prerelease {
                return Classification {
                    channel: Channel::Preview,
                    nonstandard: !standard_num,
                    reason: if official_stable == Some(true) {
                        "编号包含预发布后缀，与官方稳定标记冲突".into()
                    } else {
                        "版本号含预发布/测试后缀".into()
                    },
                };
            }
            let nonstandard = !standard_num;
            if standard_num {
                let reason = if official_stable == Some(true) {
                    "Fabric 官方正式版（当前推荐最新）".to_string()
                } else {
                    "Fabric 正式版".to_string()
                };
                Classification {
                    channel: Channel::Release,
                    nonstandard: false,
                    reason,
                }
            } else {
                let (channel, reason) = match raw_lower.as_deref() {
                    Some("snapshot") | Some("beta") | Some("alpha") => {
                        (Channel::Preview, "官方发布类型为预览版（非标准编号）".to_string())
                    }
                    _ => (
                        Channel::Release,
                        "Fabric 历史构建（非标准编号，例如含构建后缀）".to_string(),
                    ),
                };
                Classification {
                    channel,
                    nonstandard,
                    reason,
                }
            }
        }
        UID_FORGE | UID_NEOFORGE => {
            if prerelease {
                return Classification {
                    channel: Channel::Preview,
                    nonstandard: !standard_num,
                    reason: "版本号含预发布/快照后缀".into(),
                };
            }
            match raw_lower.as_deref() {
                Some("release") => Classification {
                    channel: Channel::Release,
                    nonstandard: !standard_num,
                    reason: if standard_num {
                        "发布者声明为正式版".into()
                    } else {
                        "发布者声明为正式版（非标准编号）".into()
                    },
                },
                Some("beta") | Some("alpha") | Some("snapshot") | Some("preview") => {
                    Classification {
                        channel: Channel::Preview,
                        nonstandard: !standard_num,
                        reason: "发布者声明为测试/预览版".into(),
                    }
                }
                Some(_) => Classification {
                    channel: Channel::Unknown,
                    nonstandard: !standard_num,
                    reason: "发布者类型未识别".into(),
                },
                None => {
                    if standard_num {
                        Classification {
                            channel: Channel::Release,
                            nonstandard: false,
                            reason: "按常规纯数字分段编号判断为正式版".into(),
                        }
                    } else {
                        Classification {
                            channel: Channel::Unknown,
                            nonstandard: true,
                            reason: "缺少发布者类型且含未识别后缀".into(),
                        }
                    }
                }
            }
        }
        _ => Classification {
            channel: Channel::Unknown,
            nonstandard: !standard_num,
            reason: "未知组件".into(),
        },
    }
}

/// Compare two version strings by numeric segments descending (`1.10` > `1.9`,
/// `47.10.0` > `47.9.0`), with lexicographic descending tie-breaker for full determinism.
pub fn compare_version_desc(a: &str, b: &str) -> Ordering {
    let segs_a = numeric_segments(a);
    let segs_b = numeric_segments(b);
    let len = segs_a.len().max(segs_b.len());
    for i in 0..len {
        let va = segs_a.get(i).copied().unwrap_or(0);
        let vb = segs_b.get(i).copied().unwrap_or(0);
        match vb.cmp(&va) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    // Prefer standard numeric over suffixed version when leading numbers tie (e.g. `1.21` > `1.21-rc1`).
    match is_standard_numeric_version(b).cmp(&is_standard_numeric_version(a)) {
        Ordering::Equal => b.cmp(a),
        other => other,
    }
}

fn numeric_segments(version: &str) -> Vec<u64> {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    core.split('.')
        .filter_map(|p| p.parse::<u64>().ok())
        .collect()
}
