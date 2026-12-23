//! Legacy Fabric loaders have no unattended launcher on Fabric Meta.
use super::types::{InstallerError, LogLevel};
use crate::fetcher::{ArtifactDownloadOptions, ArtifactFetcher, FetcherError};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::Arc, time::Duration};

pub(super) fn requires_full_installer(error: &FetcherError) -> bool {
    let FetcherError::HttpStatusError {
        status: 400, body, ..
    } = error
    else {
        return false;
    };
    let reason = body.trim().to_ascii_lowercase();
    reason.starts_with("fabric loader ")
        && reason.contains("required for unattended server installs")
        && reason.contains("full installer")
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn install(
    staging: &Path,
    game: &str,
    loader: &str,
    version: &str,
    java: &Path,
    fetcher: &dyn ArtifactFetcher,
    maven: String,
    timeout: Duration,
    log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
) -> Result<(), InstallerError> {
    install_with_known_sha256(
        staging,
        game,
        loader,
        version,
        None,
        java,
        fetcher,
        maven,
        timeout,
        log,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn install_with_known_sha256(
    staging: &Path,
    game: &str,
    loader: &str,
    version: &str,
    known_sha256: Option<&str>,
    java: &Path,
    fetcher: &dyn ArtifactFetcher,
    maven: String,
    timeout: Duration,
    log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
    progress_tx: Option<super::types::ProgressSender>,
) -> Result<(), InstallerError> {
    // Private workspace prevents collisions with pack files; never commit the installer.
    let work = tempfile::tempdir_in(staging.canonicalize()?)?;
    let name = format!("fabric-installer-{version}.jar");
    let url = format!("{maven}/net/fabricmc/fabric-installer/{version}/{name}");
    let bounded = |max_bytes| ArtifactDownloadOptions {
        max_bytes,
        ..Default::default()
    };
    let hash = if let Some(h) = known_sha256
        .map(str::trim)
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        h.to_ascii_lowercase()
    } else {
        let checksum = work.path().join("checksum");
        fetcher
            .fetch_foundation_artifact(
                &format!("{url}.sha256"),
                None,
                "checksum",
                &checksum,
                bounded(1024),
            )
            .await?;
        let parsed = tokio::fs::read_to_string(&checksum)
            .await?
            .trim()
            .to_ascii_lowercase();
        if parsed.len() != 64 || !parsed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(InstallerError::ExecutionFailed(
                "Invalid Fabric installer SHA-256".into(),
            ));
        }
        parsed
    };
    let jar = work.path().join(&name);
    let installer_label = format!("fabric/installer/{name}");
    let root = fetcher.foundation_data_root().map(Path::to_path_buf);
    let hit = if let Some(root) = root.clone() {
        let (hash, jar, lbl) = (hash.clone(), jar.clone(), installer_label.clone());
        match tokio::task::spawn_blocking(move || {
            let hit = crate::foundation_cache::copy_sha256(&root, &hash, None, &jar)?;
            if hit.is_some() {
                let _ = crate::foundation_cache::set_label_by_sha256(&root, &hash, &lbl);
            }
            Ok::<Option<u64>, std::io::Error>(hit)
        })
        .await
        {
            Ok(Ok(result)) => result.is_some(),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => false,
            Ok(Err(e)) => {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Foundation cache lookup failed for Fabric installer: {e}"
                )));
            }
            Err(e) => {
                return Err(InstallerError::ExecutionFailed(format!(
                    "Foundation cache task panicked: {e}"
                )));
            }
        }
    } else {
        false
    };
    if hit {
        log(
            "resolve_loader",
            LogLevel::INFO,
            &format!("Using verified Fabric installer {version} from foundation cache."),
        );
    } else {
        let sf_key = format!("sha256:{hash}");
        let was_leader = crate::foundation_cache::coordinate_singleflight(&sf_key, || async {
            fetcher
                .fetch_foundation_artifact(
                    &url,
                    Some(("sha256", &hash)),
                    &name,
                    &jar,
                    bounded(8 << 20),
                )
                .await?;
            let actual = format!("{:x}", Sha256::digest(tokio::fs::read(&jar).await?));
            if actual != hash {
                return Err(InstallerError::ChecksumMismatch {
                    filename: name.clone(),
                    expected: hash.clone(),
                    actual,
                });
            }
            if let Some(root) = root.clone() {
                let jar_c = jar.clone();
                let hash_c = hash.clone();
                let lbl_c = installer_label.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::foundation_cache::store_verified_labeled(
                        &root,
                        &jar_c,
                        "sha256",
                        &hash_c,
                        Some(&lbl_c),
                    )
                })
                .await
                {
                    Ok(Ok(())) => (),
                    Ok(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        tracing::warn!(error = %e, "Foundation cache busy during Fabric installer write-back; continuing with verified local file");
                    }
                    Ok(Err(e)) => {
                        return Err(InstallerError::ExecutionFailed(format!(
                            "Failed to store verified Fabric installer in foundation cache: {e}"
                        )));
                    }
                    Err(e) => {
                        return Err(InstallerError::ExecutionFailed(format!(
                            "Foundation cache write task panicked: {e}"
                        )));
                    }
                }
            }
            Ok::<(), InstallerError>(())
        })
        .await?;
        if !was_leader {
            let copied = if let Some(root) = root.clone() {
                let (h, j) = (hash.clone(), jar.clone());
                tokio::task::spawn_blocking(move || {
                    crate::foundation_cache::copy_sha256(&root, &h, None, &j)
                })
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .is_some()
            } else {
                false
            };
            if !copied {
                fetcher
                    .fetch_foundation_artifact(
                        &url,
                        Some(("sha256", &hash)),
                        &name,
                        &jar,
                        bounded(8 << 20),
                    )
                    .await?;
                let actual = format!("{:x}", Sha256::digest(tokio::fs::read(&jar).await?));
                if actual != hash {
                    return Err(InstallerError::ChecksumMismatch {
                        filename: name,
                        expected: hash,
                        actual,
                    });
                }
            }
        }
    }

    let installer_size = tokio::fs::metadata(&jar).await.map(|m| m.len()).unwrap_or(0);
    if let Some(ref tx) = progress_tx {
        let _ = tx.send(super::types::InstallProgressEvent {
            stage: "resolve_loader".into(),
            resource_name: name.clone(),
            current: 1,
            total: 1,
            size_bytes: installer_size,
            is_cache_hit: hit,
            elapsed_secs: 0.0,
            is_done: true,
            message: None,
        });
    }

    let private = work.path().join("server");
    tokio::fs::create_dir(&private).await?;
    let mut cmd = tokio::process::Command::new(java);
    cmd.current_dir(&private).arg("-jar").arg(&jar).args([
        "server",
        "-dir",
        ".",
        "-mcversion",
        game,
        "-loader",
        loader,
    ]);
    let output = tokio::time::timeout(timeout, super::process_output::run_logged(&mut cmd, log))
        .await
        .map_err(|_| {
            InstallerError::ExecutionFailed(format!(
                "Fabric installer timed out after {}s",
                timeout.as_secs()
            ))
        })??;
    if !output.status.success() {
        return Err(InstallerError::ExecutionFailed(format!(
            "Fabric installer failed: {}",
            output.status
        )));
    }
    let launcher = private.join("fabric-server-launch.jar");
    if !tokio::fs::symlink_metadata(&launcher)
        .await
        .is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return Err(InstallerError::ExecutionFailed(
            "Fabric installer produced no launcher".into(),
        ));
    }
    let server = staging.join("server.jar");
    match tokio::fs::symlink_metadata(&server).await {
        Ok(m) if m.is_file() && m.len() > 0 => (),
        Ok(_) => {
            return Err(InstallerError::ExecutionFailed(
                "Invalid bundled server.jar".into(),
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let meta = fetcher.resolve_vanilla_server(game).await?;
            if meta.sha1.len() != 40 || !meta.sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(InstallerError::ExecutionFailed(
                    "Invalid Mojang server SHA-1".into(),
                ));
            }
            let base = private.join("server.jar");
            super::vanilla::place_base(fetcher, &meta, &base).await?;
            tokio::fs::hard_link(base, server).await?;
        }
        Err(e) => return Err(e.into()),
    }
    // Only publish expected outputs. No pack-provided classpath, cwd, or installer
    // participates in the installation. Refuse collisions instead of overwriting.
    let libraries = private.join("libraries");
    if libraries.exists() {
        publish_libraries(libraries, staging.join("libraries")).await?;
    }
    tokio::fs::hard_link(launcher, staging.join("fabric-server-launch.jar")).await?;
    Ok(())
}

/// Deterministic error signal explicitly pointing to installer-version incompatibility
/// (distinct from transient network/rate-limit/404/checksum/disk/Java errors).
pub(super) fn indicates_installer_version_incompatibility(err: &InstallerError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("unsupported installer version")
        || msg.contains("installer version is not compatible")
        || msg.contains("incompatible fabric installer")
}

/// Design 2 §三 Fabric installation with automatic newest-stable installer selection,
/// same-version full-installer fallback on HTTP 400 capability rejection, and strictly
/// bounded 2-version downgrade only on explicit installer-version incompatibility.
#[allow(clippy::too_many_arguments)]
pub(super) async fn install_with_catalog(
    staging: &Path,
    mc_version: &str,
    loader_version: &str,
    pinned_config: &str,
    catalog: Option<&crate::server_versions::ServerVersionCatalogService>,
    fabric_meta_base: &str,
    fabric_maven_base: &str,
    java_path: &Path,
    fetcher: &dyn ArtifactFetcher,
    timeout: Duration,
    log: Arc<dyn Fn(&str, LogLevel, &str) + Send + Sync>,
    progress_tx: Option<super::types::ProgressSender>,
) -> Result<String, InstallerError> {
    let pinned_ver = {
        let t = pinned_config.trim();
        (!t.is_empty() && !t.eq_ignore_ascii_case("auto")).then_some(t.to_string())
    };

    let candidates: Vec<(String, Option<String>)> = if let Some(pin) = &pinned_ver {
        let sha = catalog
            .and_then(|c| c.metadata().active_generation().ok().map(|g| (c, g.id)))
            .and_then(|(c, gid)| c.select_fabric_installers(gid, Some(pin)).ok())
            .and_then(|mut v| v.pop())
            .and_then(|c| c.sha256);
        vec![(pin.clone(), sha)]
    } else if let Some(cat) = catalog {
        let gen = cat
            .metadata()
            .active_generation()
            .map_err(|e| InstallerError::ExecutionFailed(format!("Metadata catalog unavailable: {e}")))?;
        let mut list = cat
            .select_fabric_installers(gen.id, None)
            .map_err(|e| InstallerError::ExecutionFailed(e.to_string()))?;
        if list.is_empty() {
            return Err(InstallerError::ExecutionFailed(
                "No stable Fabric installer candidates found in metadata catalog".into(),
            ));
        }
        // At most 2 installer versions per task.
        list.truncate(2);
        list.into_iter().map(|c| (c.version, c.sha256)).collect()
    } else {
        vec![("1.0.1".to_string(), None)]
    };

    let launcher_name = "fabric-server-launch.jar";
    let launcher_path = staging.join(launcher_name);
    let mut last_err: Option<InstallerError> = None;

    for (attempt_idx, (inst_ver, known_sha256)) in candidates.iter().enumerate() {
        log(
            "resolve_loader",
            LogLevel::INFO,
            &format!(
                "Attempting Fabric installation (MC {mc_version}, Loader {loader_version}, Installer {inst_ver}, attempt {}/{}).",
                attempt_idx + 1,
                candidates.len()
            ),
        );

        let fabric_launcher_url = format!(
            "{fabric_meta_base}/versions/loader/{mc_version}/{loader_version}/{inst_ver}/server/jar"
        );
        let work = tempfile::tempdir_in(staging)?;
        let download = work.path().join(launcher_name);
        let start_t = std::time::Instant::now();

        match fetcher
            .fetch_artifact(&fabric_launcher_url, None, launcher_name, &download)
            .await
        {
            Ok(_) => {
                // Verify downloaded file is non-empty, and when using the metadata catalog
                // enforce ZIP/JAR magic bytes (PK\x03\x04) before publishing.
                let bytes = tokio::fs::read(&download).await?;
                if bytes.is_empty() || (catalog.is_some() && (bytes.len() < 4 || &bytes[0..4] != b"PK\x03\x04")) {
                    return Err(InstallerError::ExecutionFailed(format!(
                        "Downloaded Fabric server launcher ({inst_ver}) is not a valid JAR archive"
                    )));
                }
                let local_sha256 = format!("{:x}", Sha256::digest(&bytes));
                tokio::fs::hard_link(&download, &launcher_path).await?;
                let elapsed = start_t.elapsed().as_secs_f64();
                let size_bytes = bytes.len() as u64;
                if let Some(ref tx) = progress_tx {
                    let _ = tx.send(super::types::InstallProgressEvent {
                        stage: "resolve_loader".into(),
                        resource_name: launcher_name.to_string(),
                        current: 1,
                        total: 1,
                        size_bytes,
                        is_cache_hit: false,
                        elapsed_secs: elapsed,
                        is_done: true,
                        message: None,
                    });
                }
                log(
                    "resolve_loader",
                    LogLevel::INFO,
                    &format!(
                        "Fabric server launcher ready via installer {inst_ver} ({:.2} MB, local sha256 {local_sha256}).",
                        size_bytes as f64 / 1024.0 / 1024.0
                    ),
                );
                return Ok(inst_ver.clone());
            }
            Err(e) if requires_full_installer(&e) => {
                log(
                    "resolve_loader",
                    LogLevel::INFO,
                    &format!(
                        "Fabric Meta requires full installer for this loader; running verified Fabric installer {inst_ver}."
                    ),
                );
                match install_with_known_sha256(
                    staging,
                    mc_version,
                    loader_version,
                    inst_ver,
                    known_sha256.as_deref(),
                    java_path,
                    fetcher,
                    fabric_maven_base.to_string(),
                    timeout,
                    log.clone(),
                    progress_tx.clone(),
                )
                .await
                {
                    Ok(()) => return Ok(inst_ver.clone()),
                    Err(err)
                        if pinned_ver.is_none()
                            && attempt_idx + 1 < candidates.len()
                            && indicates_installer_version_incompatibility(&err) =>
                    {
                        log(
                            "resolve_loader",
                            LogLevel::WARN,
                            &format!("Fabric installer {inst_ver} reported incompatibility ({err}); trying next stable installer."),
                        );
                        last_err = Some(err);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(e) => {
                let err: InstallerError = e.into();
                if pinned_ver.is_none()
                    && attempt_idx + 1 < candidates.len()
                    && indicates_installer_version_incompatibility(&err)
                {
                    log(
                        "resolve_loader",
                        LogLevel::WARN,
                        &format!("Fabric installer {inst_ver} incompatible ({err}); trying next stable installer."),
                    );
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        InstallerError::ExecutionFailed("All Fabric installer candidates failed".into())
    }))
}

async fn publish_libraries(
    source: std::path::PathBuf,
    dest: std::path::PathBuf,
) -> std::io::Result<()> {
    let mut dirs = vec![(source, dest)];
    while let Some((source, dest)) = dirs.pop() {
        if !tokio::fs::symlink_metadata(&source).await?.is_dir() {
            return Err(std::io::Error::other("Unexpected Fabric library directory"));
        }
        match tokio::fs::create_dir(&dest).await {
            // An already-present directory is the expected idempotent case.
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && tokio::fs::symlink_metadata(&dest).await?.is_dir() => {}
            result => result?,
        }
        let mut entries = tokio::fs::read_dir(source).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = dest.join(entry.file_name());
            let kind = entry.file_type().await?;
            if kind.is_dir() {
                dirs.push((entry.path(), path));
            } else if kind.is_file() {
                tokio::fs::hard_link(entry.path(), path).await?;
            } else {
                return Err(std::io::Error::other(
                    "Unexpected special Fabric library file",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
