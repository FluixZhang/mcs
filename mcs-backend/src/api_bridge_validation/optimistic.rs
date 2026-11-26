//! Optimistic loader minor-version grouping and boundary rules.
//!
//! Pure numeric dotted builds with at least 3 segments are grouped by their
//! minor-series prefix (`segments[..len-1]`):
//! - Forge: `66.1.0..66.1.9` -> `66.1`, `66.0.0..66.0.5` -> `66.0`
//! - NeoForge (1.20.2-1.21.x): `20.4.0..20.4.237` -> `20.4`
//! - NeoForge (26.x+): `26.1.2.100..26.1.2.128` -> `26.1.2`
//! - Fabric / Quilt: `0.16.0..0.16.10` -> `0.16`
//!
//! Builds with fewer than 3 segments or any prerelease/qualifier suffix are never
//! optimistically grouped and remain singleton direct-verification targets.

use std::cmp::Ordering;
use std::collections::HashMap;

/// Extract the minor-series key (`segments[..len-1]`) for a pure numeric dotted
/// build with at least 3 canonical segments (no leading zeros except `"0"`).
pub(super) fn series_key(build: &str) -> Option<String> {
    let trimmed = build.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() < 3 {
        return None;
    }
    for part in &parts {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
    }
    Some(parts[..parts.len() - 1].join("."))
}

/// Known broken builds that must NEVER receive optimistic compatibility even when
/// surrounding boundary versions pass (mirrors `bridge::artifact` safety rule).
pub(super) fn is_known_bad_optimistic_target(
    mc_version: &str,
    loader: &str,
    loader_version: &str,
) -> bool {
    loader == "forge" && mc_version == "1.21.9" && loader_version == "59.0.5"
}

/// Compare two dotted numeric loader builds descending (highest version first),
/// matching `auto_match::order_builds`.
pub(super) fn compare_builds_desc(a: &str, b: &str) -> Ordering {
    fn key(s: &str) -> impl Iterator<Item = (usize, &str)> {
        s.split('.').map(|p| {
            let p = p.trim_start_matches('0');
            (p.len(), p)
        })
    }
    key(b).cmp(key(a)).then_with(|| a.cmp(b))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BuildSeries {
    /// `Some("66.1")` for grouped pure-numeric `>=3`-segment series, `None` for singletons.
    pub(super) key: Option<String>,
    /// Ordered descending: `builds[0]` is upper boundary (`high`), `builds.last()` is lower (`low`).
    pub(super) builds: Vec<String>,
}

impl BuildSeries {
    pub(super) fn can_use_optimistic_boundaries(&self) -> bool {
        self.key.is_some() && self.builds.len() >= 3
    }

    pub(super) fn high(&self) -> &str {
        &self.builds[0]
    }

    pub(super) fn low(&self) -> &str {
        self.builds.last().expect("series is non-empty")
    }

    pub(super) fn intermediates(&self) -> &[String] {
        if self.builds.len() <= 2 {
            &[]
        } else {
            &self.builds[1..self.builds.len() - 1]
        }
    }
}

/// Group descending-ordered builds of a single `(mc_version, loader)` line into
/// minor-version series while preserving newest-first series ordering.
pub(super) fn group_into_series(builds_desc: &[String]) -> Vec<BuildSeries> {
    let mut series: Vec<BuildSeries> = Vec::new();
    let mut key_to_idx: HashMap<String, usize> = HashMap::new();

    for build in builds_desc {
        match series_key(build) {
            Some(key) => {
                if let Some(&idx) = key_to_idx.get(&key) {
                    series[idx].builds.push(build.clone());
                } else {
                    let idx = series.len();
                    key_to_idx.insert(key.clone(), idx);
                    series.push(BuildSeries {
                        key: Some(key),
                        builds: vec![build.clone()],
                    });
                }
            }
            None => {
                series.push(BuildSeries {
                    key: None,
                    builds: vec![build.clone()],
                });
            }
        }
    }

    for s in &mut series {
        if s.builds.len() > 1 {
            s.builds.sort_by(|a, b| compare_builds_desc(a, b));
            s.builds.dedup();
        }
    }
    series
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_key_handles_forge_neoforge_fabric_and_rejects_short_or_qualified() {
        assert_eq!(series_key("66.1.9").as_deref(), Some("66.1"));
        assert_eq!(series_key("66.1.0").as_deref(), Some("66.1"));
        assert_eq!(series_key("66.0.5").as_deref(), Some("66.0"));
        assert_eq!(series_key("20.4.237").as_deref(), Some("20.4"));
        assert_eq!(series_key("26.1.2.128").as_deref(), Some("26.1.2"));
        assert_eq!(series_key("0.16.10").as_deref(), Some("0.16"));

        for non_series in ["49.1", "26.1", "26.1.0.19-beta", "0.16.0+build.1", "66.01.2", ""] {
            assert_eq!(series_key(non_series), None, "{non_series}");
        }
    }

    #[test]
    fn groups_multiple_series_newest_first_and_identifies_boundaries() {
        let builds: Vec<String> = [
            "66.2.0", "66.1.9", "66.1.5", "66.1.1", "66.1.0", "66.0.4", "66.0.0", "49.1",
            "26.1.0.19-beta",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let grouped = group_into_series(&builds);
        assert_eq!(grouped.len(), 5);

        // Single-version series -> direct only
        assert_eq!(grouped[0].key.as_deref(), Some("66.2"));
        assert!(!grouped[0].can_use_optimistic_boundaries());

        // 4-version series -> optimistic boundaries
        assert_eq!(grouped[1].key.as_deref(), Some("66.1"));
        assert!(grouped[1].can_use_optimistic_boundaries());
        assert_eq!(grouped[1].high(), "66.1.9");
        assert_eq!(grouped[1].low(), "66.1.0");
        assert_eq!(grouped[1].intermediates(), &["66.1.5", "66.1.1"]);

        // 2-version series -> no intermediates, direct only
        assert_eq!(grouped[2].key.as_deref(), Some("66.0"));
        assert!(!grouped[2].can_use_optimistic_boundaries());
        assert!(grouped[2].intermediates().is_empty());

        // Short & qualified stay singletons
        assert_eq!(grouped[3].key, None);
        assert_eq!(grouped[3].builds, vec!["49.1"]);
        assert_eq!(grouped[4].key, None);
        assert_eq!(grouped[4].builds, vec!["26.1.0.19-beta"]);
    }

    #[test]
    fn known_bad_forge_build_is_excluded_from_optimistic_propagation() {
        assert!(is_known_bad_optimistic_target("1.21.9", "forge", "59.0.5"));
        assert!(!is_known_bad_optimistic_target("1.21.9", "forge", "59.0.6"));
        assert!(!is_known_bad_optimistic_target("1.21.9", "neoforge", "59.0.5"));
    }
}
