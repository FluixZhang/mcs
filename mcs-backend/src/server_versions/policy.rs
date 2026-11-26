//! Centralized application-layer Minecraft version support policy (`>= 1.20` and `26.x+`).
//!
//! Single source of truth shared by catalog endpoints, Bridge validation lab,
//! Forge/Fabric/NeoForge seed validation, and instance Bridge compatibility views.
//! Add future version rules or scheme boundaries here so every subsystem stays synced.

use super::classify::compare_version_desc;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub const MIN_SUPPORTED_MC_VERSION: &str = "1.20";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McSupportTier {
    Supported,
    HistoricalUnsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McPolicySummary {
    pub min_mc_version: &'static str,
    pub supported_schemes: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McVersionPolicyEvaluation {
    pub supported: bool,
    pub tier: McSupportTier,
    pub bridge_supported: bool,
    pub validation_supported: bool,
    pub min_supported_version: &'static str,
    pub reason_code: Option<&'static str>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum McVersionScheme {
    /// Classic Mojang 1.minor(.patch) releases (e.g. `1.20.2`, `1.21`, `1.21.11`).
    LegacyOneDot,
    /// Mojang calendar-year releases (`26.1`, `26.1.2`, `27.0`, ...).
    CalendarYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedMcVersion {
    pub scheme: McVersionScheme,
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub segments: u8,
}

impl Ord for ParsedMcVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.scheme
            .cmp(&other.scheme)
            .then_with(|| (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)))
            .then_with(|| self.segments.cmp(&other.segments))
    }
}

impl PartialOrd for ParsedMcVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Extensible application-layer MC version policy ruleset.
#[derive(Debug, Clone, Copy)]
pub struct McVersionPolicy {
    pub min_legacy: (u32, u32, u32),
    pub min_calendar_major: u32,
}

pub const CURRENT_POLICY: McVersionPolicy = McVersionPolicy {
    min_legacy: (1, 20, 0),
    min_calendar_major: 26,
};

impl McVersionPolicy {
    pub fn is_parsed_supported(&self, parsed: ParsedMcVersion) -> bool {
        match parsed.scheme {
            McVersionScheme::LegacyOneDot => {
                (parsed.major, parsed.minor, parsed.patch) >= self.min_legacy
            }
            McVersionScheme::CalendarYear => parsed.major >= self.min_calendar_major,
        }
    }

    pub fn summary(&self) -> McPolicySummary {
        McPolicySummary {
            min_mc_version: MIN_SUPPORTED_MC_VERSION,
            supported_schemes: vec!["1.20+", "26.x+"],
        }
    }

    pub fn evaluate(&self, raw: &str) -> McVersionPolicyEvaluation {
        let trimmed = raw.trim();
        let strict = parse_mc_version_strict(trimmed);
        let loose = parse_mc_version_loose(trimmed);

        let supported = match loose {
            Some((parsed, _)) => self.is_parsed_supported(parsed),
            None => false,
        };
        let validation_supported = strict.is_some_and(|parsed| self.is_parsed_supported(parsed));

        if supported {
            McVersionPolicyEvaluation {
                supported: true,
                tier: McSupportTier::Supported,
                bridge_supported: true,
                validation_supported,
                min_supported_version: MIN_SUPPORTED_MC_VERSION,
                reason_code: None,
                reason: None,
            }
        } else if strict.is_some() || loose.is_some() {
            McVersionPolicyEvaluation {
                supported: false,
                tier: McSupportTier::HistoricalUnsupported,
                bridge_supported: false,
                validation_supported: false,
                min_supported_version: MIN_SUPPORTED_MC_VERSION,
                reason_code: Some("mc_below_min_supported"),
                reason: Some(format!(
                    "MC {trimmed} 低于 {MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 兼容验证"
                )),
            }
        } else {
            let display = if trimmed.is_empty() { "未知版本" } else { trimmed };
            McVersionPolicyEvaluation {
                supported: false,
                tier: McSupportTier::HistoricalUnsupported,
                bridge_supported: false,
                validation_supported: false,
                min_supported_version: MIN_SUPPORTED_MC_VERSION,
                reason_code: Some("non_release_mc_version"),
                reason: Some(format!(
                    "MC {display} 非受支持正式版（需 {MIN_SUPPORTED_MC_VERSION}+ 或 26.x+）"
                )),
            }
        }
    }
}

/// Parse a canonical numeric Minecraft release (`1.20.2`, `1.21`, `26.1`, `26.1.2`).
/// Rejects leading zeros (`01.20`, `26.03`), prerelease/snapshot suffixes, and
/// non-release schemes (e.g. `0.x` or `2.x`..`25.x`).
pub fn parse_mc_version_strict(raw: &str) -> Option<ParsedMcVersion> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    let parts: Vec<&str> = s.split('.').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut nums = [0u32; 3];
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        nums[idx] = part.parse::<u32>().ok()?;
    }
    let scheme = match nums[0] {
        1 => McVersionScheme::LegacyOneDot,
        26.. => McVersionScheme::CalendarYear,
        _ => return None,
    };
    Some(ParsedMcVersion {
        scheme,
        major: nums[0],
        minor: nums[1],
        patch: if parts.len() == 3 { nums[2] } else { 0 },
        segments: parts.len() as u8,
    })
}

/// Parse a release or prerelease version string (e.g. `1.20.2-rc1`, `26.1-pre1`)
/// into `(ParsedMcVersion, is_prerelease)`.
pub fn parse_mc_version_loose(raw: &str) -> Option<(ParsedMcVersion, bool)> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 64 {
        return None;
    }
    let (core, suffix) = match s.find(['-', '+']) {
        Some(idx) => (&s[..idx], Some(&s[idx..])),
        None => (s, None),
    };
    let parsed = parse_mc_version_strict(core)?;
    Some((parsed, suffix.is_some()))
}

pub fn summary() -> McPolicySummary {
    CURRENT_POLICY.summary()
}

pub fn evaluate_mc_version(ver: &str) -> McVersionPolicyEvaluation {
    CURRENT_POLICY.evaluate(ver)
}

pub fn is_mc_version_supported(ver: &str) -> bool {
    CURRENT_POLICY.evaluate(ver).supported
}

/// Strict gate for Bridge Validation Lab (target tree, sync, verify, auto-match, seeds).
/// Cannot be bypassed: requires a canonical numeric release matching `>= 1.20` or `26.x+`.
pub fn is_validation_mc_supported(ver: &str) -> bool {
    parse_mc_version_strict(ver).is_some_and(|p| CURRENT_POLICY.is_parsed_supported(p))
}

/// Deterministic descending Minecraft version comparator (`26.3 > 26.1.2 > 26.1 > 1.21.4 > 1.20.2 > 1.7.10`).
/// Canonical numeric releases sort ahead of prereleases/non-release strings.
pub fn compare_mc_desc(a: &str, b: &str) -> Ordering {
    match (parse_mc_version_loose(a), parse_mc_version_loose(b)) {
        (Some((pa, pre_a)), Some((pb, pre_b))) => pb
            .cmp(&pa)
            .then_with(|| pre_a.cmp(&pre_b))
            .then_with(|| b.cmp(a)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => compare_version_desc(a, b),
    }
}
