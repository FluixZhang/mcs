//! Build an exact seed in a private sibling and publish only after the official
//! installer has exited successfully. Directory jobs use the synced catalog;
//! explicit wildcard trials still require exact trusted metadata or an exact
//! operator-prepared seed. Never search instance folders.
use super::{library_index::LibraryIndex, seed_prefill::Stats, Target};
use crate::bridge::manual_validation::Progress;
use crate::{
    application::{Application, ApplicationConfig},
    installer::loader::{neoforge_release_prefix, validate_neoforge_release},
};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
#[path = "seed_download.rs"]
mod download;
#[path = "seed_fabric.rs"]
mod fabric;
#[path = "seed_forge.rs"]
mod forge;
#[path = "seed_java.rs"]
mod java;
#[path = "seed_mojang.rs"]
mod mojang;
#[path = "seed_process.rs"]
mod process;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Reused/operator-provisioned seeds may not have been created by our Java
/// resolver. Probe the exact executable supplied to a schema-2 run, too.
pub(super) async fn candidate_java(path: &Path, major: u32) -> Option<PathBuf> {
    let resolved = fs::canonicalize(path).ok()?;
    let work = tempfile::tempdir().ok()?;
    java::matches(&resolved, work.path(), major).await.then_some(resolved)
}

struct Release {
    module: String,
    coordinate: String,
    profile: String,
}
impl Release {
    fn exact(t: &Target) -> Result<Self> {
        let mc = &t.mc_version;
        let build = &t.loader_version;
        if t.loader != "neoforge"
            || super::validate_mc(mc).is_err()
            || neoforge_release_prefix(mc).is_none()
            || build.len() > 100
            || !super::valid_build(build)
            || !build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err("Expected an exact NeoForge release target".into());
        }
        validate_neoforge_release(mc, build)?;
        let (module, coordinate, profile) = if mc == "1.20.1" {
            (
                "forge",
                format!("{mc}-{build}"),
                format!("{mc}-forge-{build}"),
            )
        } else {
            ("neoforge", build.clone(), format!("neoforge-{build}"))
        };
        Ok(Self {
            module: module.to_string(),
            coordinate,
            profile,
        })
    }
    fn url(&self) -> String {
        format!(
            "https://maven.neoforged.net/releases/net/neoforged/{m}/{v}/{m}-{v}-installer.jar",
            m = self.module,
            v = self.coordinate
        )
    }
}

// Single-component descent: reject symlinks (including dangling links).
fn dir(parent: &Path, component: &str) -> Result<PathBuf> {
    let path = parent.join(component);
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err("Redirected validation directory".into());
    }
    Ok(path)
}
fn existing(seed: &Path, relative_args: &Path) -> Result<bool> {
    match fs::symlink_metadata(seed) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Ok(m) if m.is_dir() => (),
        _ => return Err("Invalid existing validation seed directory".into()),
    }
    let args = seed.join(relative_args);
    if !seed.join("java").is_file()
        || args.canonicalize().ok().as_ref() != Some(&args)
        || !args.is_file()
    {
        return Err("Existing seed is incomplete; repair or remove it before provisioning".into());
    }
    ensure_eula(seed)?;
    Ok(true)
}

// Only called inside the private lab, under the seed writer lock. Never
// modify an existing inode: other paths may be hard links to the old file.
fn ensure_eula(seed: &Path) -> Result<()> {
    let path = seed.join("eula.txt");
    let replace = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
        Ok(m) if m.is_file() => {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.len() > 4096 {
                return Err("Invalid validation seed eula.txt".into());
            }
            let mut text = String::new();
            file.take(4097).read_to_string(&mut text)?;
            if text.len() > 4096 {
                return Err("Oversized validation seed eula.txt".into());
            }
            if text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .eq(["eula=true"])
            {
                return Ok(());
            }
            true
        }
        Ok(_) => return Err("Invalid validation seed eula.txt".into()),
    };
    let mut file = tempfile::NamedTempFile::new_in(seed)?;
    file.write_all(b"eula=true\n")?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}
pub(super) async fn ensure_observed(
    app: &Application,
    target: &Target,
    progress: &Progress,
) -> std::result::Result<(), String> {
    match tokio::time::timeout(
        Duration::from_secs(1200),
        provision(app.config(), target, progress),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            // Request errors may contain signed redirect URLs. A malformed
            // remote profile may also contain arbitrary values in serde errors.
            let message = if let Some(request) = e.downcast_ref::<reqwest::Error>() {
                match request.status() {
                    Some(status) => {
                        format!("Seed preparation: official release request failed (HTTP {status})")
                    }
                    None if request.is_timeout() => {
                        "Seed preparation: official release request timed out".into()
                    }
                    None if request.is_connect() => {
                        "Seed preparation: official release connection failed".into()
                    }
                    None => "Seed preparation: official release request failed".into(),
                }
            } else if e.is::<serde_json::Error>() {
                "Seed preparation: invalid official release metadata".into()
            } else {
                format!("Seed preparation: {e}")
            };
            progress.log(format!("Seed preparation failed: {message}"));
            Err(message)
        }
        Err(_) => {
            progress.log("Seed preparation stopped at the 1200s provisioning deadline.");
            Err("Exact seed provisioning timed out".into())
        }
    }
}
pub(crate) use crate::foundation_cache::writer_lock;

use crate::foundation_cache::startup::reconcile_index;

async fn record_refs(
    lab: &Path,
    t: &Target,
    seed: &Path,
    lock: &std::sync::Arc<fs::File>,
    progress: &Progress,
) {
    let (lab, t, libraries, lock) = (
        lab.to_owned(),
        t.clone(),
        seed.join("libraries"),
        lock.clone(),
    );
    if !matches!(
        tokio::task::spawn_blocking(move || {
            let _lock = lock;
            LibraryIndex::open(&lab.with_file_name(crate::foundation_cache::ROOT))?.record_seed(
                &lab,
                &t.loader,
                &t.mc_version,
                &t.loader_version,
                &libraries,
            )
        })
        .await,
        Ok(Ok(()))
    ) {
        progress.log(
            "Optional library index reference update unavailable; published seed is unchanged.",
        );
    }
}

async fn provision(config: &ApplicationConfig, t: &Target, progress: &Progress) -> Result<()> {
    use crate::{bridge::manual_validation::launch_argfile, modpack::ModLoaderType};
    progress.phase("checking_seed");
    let args_path = launch_argfile(&t.loader, &t.mc_version, &t.loader_version)?;
    let loader = match t.loader.as_str() {
        "forge" => {
            forge::validate(t)?;
            ModLoaderType::Forge
        }
        "fabric" => {
            fabric::validate(t)?;
            ModLoaderType::Fabric
        }
        "neoforge" => ModLoaderType::NeoForge,
        _ => return Err("Unsupported validation loader".into()),
    };
    progress.log(format!(
        "Checking shared seed: {} {} / Minecraft {}",
        t.loader, t.loader_version, t.mc_version
    ));
    let root = config.data_root();
    if root.canonicalize()? != root {
        return Err("Untrusted data root".into());
    }
    let lab = dir(root, "bridge-validation")?;
    let lock = writer_lock(&lab)?;
    crate::foundation_cache::prepare_locked(&lab)?;
    let parent = dir(&dir(&dir(&lab, "seeds")?, &t.loader)?, &t.mc_version)?;
    let seed = parent.join(&t.loader_version);
    let lock = std::sync::Arc::new(lock);
    if !matches!(
        tokio::task::spawn_blocking({
            let (lab, guard) = (lab.clone(), lock.clone());
            move || {
                let _guard = guard;
                reconcile_index(&lab)
            }
        })
        .await,
        Ok(Ok(()))
    ) {
        progress.log(
            "Global library index backfill unavailable; using only independently verified inputs.",
        );
    }
    if existing(&seed, &args_path)? {
        record_refs(&lab, t, &seed, &lock, progress).await;
        progress.log("Exact shared seed reused; using its Java and launch arguments. No seed downloads, installer runs or library imports.");
        progress.log(format!(
            "Run prefill totals: {} (exact seed hit; no staging)",
            Stats::default()
        ));
        return Ok(());
    }
    progress.log("Exact seed absent; preparing a private installation workspace (1 GiB initial free-space check).");
    let work = std::sync::Arc::new(
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix(".seed-install-")
            .tempdir_in(&parent)?,
    );
    let w = work.path();
    dir(w, "tmp")?;
    process::reserve(w, 1 << 30)?;
    let java = java::resolve(config, &lab, w, &t.mc_version, loader, progress).await?;
    let cache = crate::foundation_cache::object_dir(root);
    let prefill = if t.loader == "fabric" {
        fabric::stage(&work, &lock, t, &cache, progress).await?
    } else {
        progress.phase("downloading_installer");
        progress.log("Downloading the exact official installer and SHA-256; checking its declared release profile.");
        let installer = if t.loader == "forge" {
            forge::installer(w, t).await?
        } else {
            download::installer(w, &Release::exact(t)?, &t.mc_version).await?
        };
        progress.log(format!(
            "Verified installer: 1 archive, {}",
            crate::foundation_cache::format_bytes(installer.metadata()?.len())
        ));
        install_server(&work, &lock, &parent, &cache, installer, &java, t, progress).await?
    };
    progress.log(format!("Run prefill totals: {prefill}"));
    if t.loader == "forge" && forge::ensure_shim_argfile(w, t, &args_path)? {
        progress.log(
            "Synthesized exact Forge shim argument file from verified installer shim (shim-only release).",
        );
    }
    let args = w.join(args_path);
    if args.canonicalize().ok().as_ref() != Some(&args)
        || !fs::metadata(args).is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= 1 << 20)
    {
        return Err("Installer did not produce the exact launch argument file".into());
    }
    let publish = std::sync::Arc::new(
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .prefix(".seed-publish-")
            .tempdir_in(&parent)?,
    );
    progress.phase("publishing_seed");
    progress.log("Importing private installer libraries into the immutable SHA-256 cache and creating the shared seed layout.");
    let (stats, shared) = tokio::task::spawn_blocking({
        let (work, lock, publish, cache) =
            (work.clone(), lock.clone(), publish.clone(), cache.clone());
        move || {
            let _lock = lock;
            // Worst case: all libraries need new CAS objects. Leave headroom
            // for the service database and neighboring instances on this mount.
            publish_libraries(work.path(), &cache, publish.path())
        }
    })
    .await??;
    symlink(java, publish.path().join("java"))?;
    ensure_eula(publish.path())?;
    rename_new(publish.path(), &seed)?;
    record_refs(&lab, t, &seed, &lock, progress).await;
    if !shared {
        progress.log("Global library cache unavailable for publication. Published verified seed-local immutable library objects instead; no shared object was overwritten.");
    }
    progress.log(format!(
        "Published exact shared seed: {} library files ({}); cache added {} objects ({}), reused {} verified hits ({})",
        stats.created + stats.hits,
        crate::foundation_cache::format_bytes(stats.bytes),
        stats.created,
        crate::foundation_cache::format_bytes(stats.created_bytes),
        stats.hits,
        crate::foundation_cache::format_bytes(stats.hit_bytes),
    ));
    Ok(())
}

/// A rejected cache object must never become a seed inode, but should not
/// prevent using verified installer output. Retry the *same* secure import
/// into a fresh, local object directory. The private directory is removed
/// after linking; only the immutable published layout survives.
fn publish_libraries(
    work: &Path,
    cache: &Path,
    publish: &Path,
) -> Result<(super::seed_cache::ImportStats, bool)> {
    let source = work.join("libraries");
    let destination = publish.join("libraries");
    let needed = process::library_size(&source)? + (256 << 20);
    process::reserve(work, needed)?;
    match super::seed_cache::materialize_libraries(&source, cache, &destination) {
        Ok(stats) => Ok((stats, true)),
        Err(_) => {
            process::reserve(work, needed)?;
            let private = tempfile::Builder::new()
                .prefix(".private-objects-")
                .tempdir_in(publish)?;
            let stats = super::seed_cache::materialize_libraries(
                &source,
                &private.path().join("objects"),
                &destination,
            )?;
            private.close()?;
            Ok((stats, false))
        }
    }
}

async fn install_server(
    work: &std::sync::Arc<tempfile::TempDir>,
    lock: &std::sync::Arc<fs::File>,
    parent: &Path,
    cache: &Path,
    installer: PathBuf,
    java: &Path,
    t: &Target,
    progress: &Progress,
) -> Result<Stats> {
    let w = work.path();
    // Blocking phases keep their private workspace and lock alive on task
    // cancellation. They cannot publish a seed; the owner alone does that.
    progress.phase("warming_installer");
    progress.log("Checking the global cache, then sibling seeds, for checksum-matched private installer inputs.");
    let mut warmed = tokio::task::spawn_blocking({
        let (work, lock, line, jar) = (
            work.clone(),
            lock.clone(),
            parent.to_path_buf(),
            installer.clone(),
        );
        let cache = cache.to_owned();
        move || {
            let _lock = lock;
            super::seed_warm::prewarm(&jar, &line, work.path(), &cache)
        }
    })
    .await??;
    progress.log(format!("Verified private installer prefill: {warmed}"));
    if let Some((bundle, game_stats)) =
        forge::stage_vanilla(work, lock, t, &installer, cache, progress).await?
    {
        warmed.cas.merge(&game_stats);
        let (work, lock, jar, mc) = (
            work.clone(),
            lock.clone(),
            installer.clone(),
            t.mc_version.clone(),
        );
        let extracted = tokio::task::spawn_blocking(move || {
            let _lock = lock;
            super::seed_warm::from_bundler(&jar, &mc, &bundle, &work.path().join("libraries"))
        })
        .await??;
        progress.log(format!(
            "Extracted {extracted} verified installer libraries from the vanilla bundle"
        ));
    }
    progress.phase("installing_server");
    let cpus = process::installer_active_processors();
    progress.log(format!(
        "Running official --installServer in private staging: heap max 1024 MiB, {cpus} active processors, ParallelGC, 900s total deadline. Remaining downloads are installer-managed."
    ));
    tracing::info!(libraries=warmed.cas.hits + warmed.siblings, build=%t.loader_version, loader=%t.loader, "Preparing exact server installer");
    let until = std::time::Instant::now() + Duration::from_secs(900);
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        let mut cmd = tokio::process::Command::new(&java);
        cmd.args([
            &format!("-XX:ActiveProcessorCount={cpus}"),
            "-Xmx1024M",
            "-XX:+UseParallelGC",
            "-Djava.net.preferIPv4Stack=true",
            "-Dsun.net.client.defaultConnectTimeout=20000",
            "-Dsun.net.client.defaultReadTimeout=60000",
        ])
        .arg(format!("-Djava.io.tmpdir={}", w.join("tmp").display()))
        .arg(format!("-Duser.home={}", w.display()))
        .arg("-jar")
        .arg(&installer)
        .args(["--installServer", "."]);
        match process::run_observed(
            cmd,
            w,
            until.saturating_duration_since(std::time::Instant::now()),
            "Server installer",
            Some(progress),
        )
        .await
        {
            Ok(output)
                if output
                    .lines()
                    .any(|line| line.trim() == "The server installed successfully") =>
            {
                break
            }
            Ok(_) => return Err("Installer did not confirm a successful server install".into()),
            Err(e)
                if attempts < 3
                    && e.downcast_ref::<process::ExitFailure>()
                        .is_some_and(|v| v.incomplete_download) =>
            {
                tracing::warn!(attempt = attempts, "Retrying incomplete official library downloads in the private installer workspace");
                progress.log(format!(
                    "Retrying incomplete installer-managed downloads (attempt {}/3) in the same private workspace.",
                    attempts + 1
                ));
            }
            Err(e) => return Err(e),
        }
    }
    progress.log(format!(
        "Official installer confirmed success after {attempts} attempt(s)"
    ));
    Ok(warmed.cas)
}
fn rename_new(src: &Path, dst: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let (src, dst) = (
        CString::new(src.as_os_str().as_bytes())?,
        CString::new(dst.as_os_str().as_bytes())?,
    );
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "seed_tests.rs"]
mod tests;
