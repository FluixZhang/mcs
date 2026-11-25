//! Installation catalog projection. Never retire a CAS object or edit a receipt here.
use super::*;
use std::cmp::Ordering::{Equal, Greater, Less};

/// A conjunction implies a requested bound if at least one of its terms proves
/// that bound. An unprovable containment (including gaps between alternatives)
/// keeps the older package. Use the installer's actual version comparators.
fn covers(new: &[String], old: &[String], cmp: VersionComparison) -> bool {
    old.iter().all(|o| new.iter().any(|n| {
        n.split_whitespace().all(|wanted| {
            let (w, bound) = split_comparator(wanted);
            o.split_whitespace().any(|given| {
                let (g, value) = split_comparator(given);
                let Some(ord) = cmp(value, bound) else { return false };
                use Comparator::*;
                match g {
                    Eq => w.matches(ord),
                    Ge | Gt if matches!(w, Ge | Gt) => ord == Greater ||
                        (ord == Equal && (g == Gt || w == Ge)),
                    Le | Lt if matches!(w, Le | Lt) => ord == Less ||
                        (ord == Equal && (g == Lt || w == Le)),
                    _ => false,
                }
            })
        })
    }))
}

/// Input is the validated, loader/newest-first result of `BridgeArtifactManager::list`.
/// Keep equal-version alternatives: even overlapping releases can have distinct ABIs.
/// One strictly newer manifest must cover the complete old compatibility rectangle.
/// Never use the finite list of known upstream versions as a proof of containment.
pub fn installation_catalog(manifests: Vec<BridgeArtifactManifest>) -> Vec<BridgeArtifactManifest> {
    let mut kept: Vec<BridgeArtifactManifest> = Vec::new();
    // A portable install source has no target-bound evidence. Never export
    // validation-only bytes or let their hints hide an older eligible release.
    for old in manifests.into_iter().filter(|m| !m.validation_only()) {
        let covered = kept.iter().rev().take_while(|n| n.loader == old.loader).any(|n| {
            n.schema == old.schema && n.protocol == old.protocol && n.java_major <= old.java_major
                && (!n.optimistic() || n.java_major == old.java_major)
                && compare_releases(&n.bridge_version, &old.bridge_version) == Some(Greater)
                && if n.optimistic() {
                    // Exact MC strings and coordinate shapes are part of schema 3.
                    // If coverage isn't obvious, keep both install sources.
                    old.mc_versions.iter().all(|v| n.mc_versions.contains(v))
                        && old.loader_versions.iter().all(|v| n.loader_versions.contains(v))
                } else {
                    covers(&n.mc_versions, &old.mc_versions, compare_releases)
                        && covers(&n.loader_versions, &old.loader_versions, loader_comparison(&old.loader))
                }
        });
        if !covered { kept.push(old); }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    fn covered(a: &[&str], b: &[&str]) -> bool {
        let specs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        covers(&specs(a), &specs(b), compare_releases)
    }
    #[test]
    fn closed_open_and_disjoint_ranges() {
        assert!(covered(&[">=47.3 <=47.4.28"], &["47.3.0", "47.4.28"]));
        assert!(covered(&[">=1.20 <1.22", ">=26.1 <27"], &[">=26.1 <27"]));
        assert!(!covered(&[">47.3 <=47.4.28"], &[">=47.3 <=47.4.28"]));
        assert!(!covered(&[">=47.3 <47.4.28"], &["47.4.28"]));
        assert!(!covered(&["47.3", "47.4"], &[">=47.3 <=47.4"]));
    }

    #[test]
    fn preserve_jvm_loader_protocol_and_equal_version_alternatives() {
        let old = BridgeArtifactManifest {
            schema: 1, artifact_id: "old".into(), bridge_version: "0.1.9".into(),
            protocol: 1, loader: "forge".into(), mc_versions: vec!["1.20.1".into()],
            loader_versions: vec!["47.3.0".into()], java_major: 17,
            file: "old.jar".into(), sha256: "0".repeat(64), size: 1,
        };
        let new = BridgeArtifactManifest {
            artifact_id: "new".into(), bridge_version: "0.1.10".into(),
            loader_versions: vec![">=47.3.0 <=47.4.28".into()], ..old.clone()
        };
        let count = |m| installation_catalog(vec![m, old.clone()]).len();
        assert_eq!(count(new.clone()), 1);
        assert_eq!(count(BridgeArtifactManifest { java_major: 21, ..new.clone() }), 2);
        assert_eq!(count(BridgeArtifactManifest { loader: "neoforge".into(), ..new.clone() }), 2);
        assert_eq!(count(BridgeArtifactManifest { protocol: 2, ..new.clone() }), 2);
        assert_eq!(count(BridgeArtifactManifest { mc_versions: vec!["1.20.2".into()], ..new.clone() }), 2);
        assert_eq!(count(BridgeArtifactManifest { bridge_version: "0.1.9".into(), ..new }), 2);
    }
}
