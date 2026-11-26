//! Resolve only immutable Forge Maven installer coordinates. The caller admits the
//! target; the official installer profile must confirm both versions.
use super::{download, mojang, Result, Target};
use crate::bridge::forge_release::ForgeRelease;
use std::path::{Path, PathBuf};

fn release(t: &Target) -> Result<ForgeRelease<'_>> {
    if t.loader != "forge" {
        return Err("Expected a Forge target".into());
    }
    Ok(ForgeRelease::exact(&t.mc_version, &t.loader_version)?)
}

pub(super) fn validate(t: &Target) -> Result<()> {
    release(t).map(drop)
}

/// Early Forge 1.20.3 / 1.20.4 shim-only installers (e.g. 49.0.2–49.0.12) emit
/// `forge-<mc>-<build>-shim.jar` without `data/unix_args.txt`. Synthesize the
/// exact `-jar <shim>` argfile only from that canonical regular shim file.
pub(super) fn ensure_shim_argfile(work: &Path, t: &Target, relative_args: &Path) -> Result<bool> {
    let r = release(t)?;
    let args = work.join(relative_args);
    match std::fs::symlink_metadata(&args) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let shim_name = r.shim();
    let lib_shim = args.with_file_name(&shim_name);
    let check_regular_shim = |p: &Path| -> Result<bool> {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_file() && (1..=(16 << 20)).contains(&m.len()) => {
                Ok(p.canonicalize().ok().as_ref() == Some(&p.to_path_buf()))
            }
            Ok(_) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    if !check_regular_shim(&lib_shim)? {
        let root_shim = work.join(&shim_name);
        if !check_regular_shim(&root_shim)? {
            return Ok(false);
        }
        if let Some(parent) = lib_shim.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&root_shim, &lib_shim)?;
    }
    if let Some(parent) = args.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&args, format!("-jar {shim_name}\n"))?;
    Ok(true)
}

pub(super) async fn installer(w: &Path, t: &Target) -> Result<PathBuf> {
    let r = release(t)?;
    download::maven_installer(
        w,
        &["maven.minecraftforge.net"],
        &r.url(),
        &t.mc_version,
        &r.profile(),
    )
    .await
}

// Forge reads this profile field to locate its bundled vanilla input. Older
// installers contact an obsolete launcher manifest endpoint only if the file
// is absent; they do not accept a loose version JSON. Supply authenticated
// bytes before starting Java, without expanding arbitrary profile paths.
fn vanilla_path(mc: &str, template: Option<&str>) -> Result<String> {
    let suffix = match template {
        Some("{LIBRARY_DIR}/net/minecraft/server/{MINECRAFT_VERSION}/server-{MINECRAFT_VERSION}.jar") => "",
        Some("{LIBRARY_DIR}/net/minecraft/server/{MINECRAFT_VERSION}/server-{MINECRAFT_VERSION}-bundled.jar") => "-bundled",
        _ => return Err("Unsupported Forge vanilla server path".into()),
    };
    Ok(format!(
        "libraries/net/minecraft/server/{mc}/server-{mc}{suffix}.jar"
    ))
}

// NeoForge retains the Forge installer profile format, but versions can
// introduce new templates. Let the authenticated installer handle its own
// input in that case; never expand unknown profile paths ourselves.
fn bundle_path(t: &Target, template: Option<&str>) -> Result<Option<String>> {
    match t.loader.as_str() {
        "forge" => {
            validate(t)?;
            Ok(Some(vanilla_path(&t.mc_version, template)?))
        }
        "neoforge" => {
            super::Release::exact(t)?;
            Ok(vanilla_path(&t.mc_version, template).ok())
        }
        _ => Err("Unexpected installer loader".into()),
    }
}

pub(super) async fn stage_vanilla(
    work: &std::sync::Arc<tempfile::TempDir>,
    lock: &std::sync::Arc<std::fs::File>,
    t: &Target,
    installer: &Path,
    cache: &Path,
    progress: &super::Progress,
) -> Result<Option<(PathBuf, super::super::seed_prefill::Stats)>> {
    let w = work.path();
    let profile = download::read_profile(installer)?;
    let Some(path) = bundle_path(t, profile["serverJarPath"].as_str())? else {
        progress.log("No recognized vanilla bundle template; leaving game preparation to the official installer.");
        return Ok(None);
    };
    // Prewarm can populate library records; never let existence alone satisfy
    // Forge's vanilla check. This is the private pre-installer workspace.
    match tokio::fs::remove_file(w.join(&path)).await {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let stats = mojang::stage(work, lock, t, &path, cache, progress).await?;
    Ok(Some((w.join(path), stats)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_official_vanilla_templates_are_allowed() {
        let path =
            "{LIBRARY_DIR}/net/minecraft/server/{MINECRAFT_VERSION}/server-{MINECRAFT_VERSION}";
        for suffix in [".jar", "-bundled.jar"] {
            assert_eq!(
                vanilla_path("1.20.2", Some(&format!("{path}{suffix}"))).unwrap(),
                format!("libraries/net/minecraft/server/1.20.2/server-1.20.2{suffix}")
            );
        }
        for bad in [None, Some("{ROOT}/server.jar"), Some("../../vanilla.jar")] {
            assert!(vanilla_path("1.20.2", bad).is_err());
        }
    }
    #[test]
    fn neo_calendar_profile_uses_declared_template_or_defers_to_installer() {
        let target = Target {
            loader: "neoforge".into(),
            mc_version: "26.3".into(),
            loader_version: "26.3.0.114".into(),
        };
        assert_eq!(bundle_path(&target, Some("{LIBRARY_DIR}/net/minecraft/server/{MINECRAFT_VERSION}/server-{MINECRAFT_VERSION}.jar")).unwrap().as_deref(), Some("libraries/net/minecraft/server/26.3/server-26.3.jar"));
        assert!(bundle_path(&target, Some("../unexpected.jar"))
            .unwrap()
            .is_none());
        assert!(bundle_path(&target, None).unwrap().is_none());
    }
    #[test]
    fn immutable_official_coordinates_and_explicit_legacy_boundary() {
        for (mc, build) in [
            ("26.3", "1.0.0"),
            ("1.20.2", "48.1.0"),
            ("1.21.11", "61.2.4"),
            ("26.1.2", "64.1.6"),
        ] {
            let r = ForgeRelease::exact(mc, build).unwrap();
            assert_eq!(r.url(), format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{mc}-{build}/forge-{mc}-{build}-installer.jar"));
            assert_eq!(r.profile(), format!("{mc}-forge-{build}"));
            assert_eq!(
                r.argfile(),
                PathBuf::from(format!(
                    "libraries/net/minecraftforge/forge/{mc}-{build}/unix_args.txt"
                ))
            );
        }
        for (mc, build) in [
            ("1.12.2", "14.23.5"),
            ("1.19.4", "45.4.0"),
            ("1.20.1", "47.4.28"),
            ("1.20.2", "latest"),
            ("26.1.2", "64.1.6/../bad"),
            ("26.1-pre1", "62.0.9"),
            ("1.20.4.2", "49.2.13"),
        ] {
            assert!(ForgeRelease::exact(mc, build).is_err(), "{mc}/{build}");
        }
    }

    #[test]
    fn synthesizes_unix_args_for_shim_only_forge_installers() {
        let tmp = tempfile::tempdir().unwrap();
        let w = tmp.path().canonicalize().unwrap();
        let t = Target {
            loader: "forge".into(),
            mc_version: "1.20.4".into(),
            loader_version: "49.0.10".into(),
        };
        let rel = ForgeRelease::exact("1.20.4", "49.0.10").unwrap().argfile();
        assert!(!ensure_shim_argfile(&w, &t, &rel).unwrap());
        let shim = w.join("forge-1.20.4-49.0.10-shim.jar");
        std::fs::write(&shim, b"PK\x03\x04shim").unwrap();
        assert!(ensure_shim_argfile(&w, &t, &rel).unwrap());
        assert_eq!(
            std::fs::read_to_string(w.join(&rel)).unwrap(),
            "-jar forge-1.20.4-49.0.10-shim.jar\n"
        );
        assert!(w.join(&rel).with_file_name("forge-1.20.4-49.0.10-shim.jar").is_file());
        // Idempotent once unix_args.txt exists.
        assert!(!ensure_shim_argfile(&w, &t, &rel).unwrap());
    }
}
