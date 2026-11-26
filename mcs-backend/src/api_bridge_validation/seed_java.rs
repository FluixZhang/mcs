//! Prefer an already-installed, exact-major managed JVM. Never use PATH,
//! instance Java overrides, or an arbitrary provider endpoint. A missing major
//! is installed in the lab (not the instance runtime store) under the seed lock.
use super::{dir, download, process, rename_new, Result};
use crate::{
    application::ApplicationConfig,
    jvm::{self, AdoptiumReleaseProvider, DefaultJvmRuleEngine, JvmReleaseProvider, JvmRuleEngine},
    modpack::ModLoaderType,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
pub(super) async fn matches(java: &Path, work: &Path, major: u32) -> bool {
    let mut cmd = Command::new(java);
    cmd.arg("-version");
    process::run(cmd, work, Duration::from_secs(6), "Java version probe")
        .await
        .ok()
        .and_then(|out| {
            // JVMs echo JAVA_TOOL_OPTIONS first; quoted private paths in that
            // prelude are not a Java version. Parse only the JVM identity line.
            let version = out
                .lines()
                .find(|s| s.starts_with("openjdk version ") || s.starts_with("java version "))?;
            jvm::parse_version_output(version, java).ok()
        })
        .is_some_and(|runtime| runtime.major_version == major)
}
pub(super) async fn resolve(
    config: &ApplicationConfig,
    lab: &Path,
    work: &Path,
    mc: &str,
    loader: ModLoaderType,
    progress: &super::Progress,
) -> Result<PathBuf> {
    let major = DefaultJvmRuleEngine::new()
        .resolve_requirement(mc, Some(loader))?
        .recommended_major;
    progress.phase("resolving_java");
    progress.log(format!(
        "Resolving Java {major} (exact major); checking managed and lab runtimes"
    ));
    let mut probes = 0;
    for root in &config.java_roots {
        for java in jvm::managed_java_candidates(root).into_iter().take(32) {
            if !config.contains_java(&java) {
                continue;
            }
            probes += 1;
            if matches(&java, work, major).await {
                progress.log(format!(
                    "Reused managed Java {major} after {probes} probe(s); no runtime download"
                ));
                return Ok(java);
            }
        }
    }
    let runtimes = dir(lab, "runtimes")?;
    let arch = std::env::consts::ARCH;
    let dest = runtimes.join(format!("temurin-{major}-{arch}"));
    if dest.symlink_metadata().is_ok() {
        for java in jvm::managed_java_candidates(&dest) {
            probes += 1;
            if matches(&java, work, major).await {
                progress.log(format!(
                    "Reused lab Java {major} after {probes} probe(s); no runtime download"
                ));
                return Ok(java);
            }
        }
        return Err(format!("Existing lab Java {major} runtime is invalid").into());
    }
    progress.phase("installing_java");
    progress.log(format!("No matching managed or lab runtime after {probes} probe(s); resolving official Temurin Java {major} for linux/{arch}"));
    let asset = AdoptiumReleaseProvider::default()
        .query_release(major, "linux", arch)
        .await
        .map_err(|_| format!("Cannot resolve official Java {major} runtime"))?;
    let url = reqwest::Url::parse(&asset.download_url)?;
    let prefix = format!("/adoptium/temurin{major}-binaries/releases/download/");
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || !url.path().starts_with(&prefix)
        || !url.path().ends_with(".tar.gz")
        || !(1..=384 << 20).contains(&asset.file_size)
    {
        return Err("Unexpected Temurin runtime release asset".into());
    }
    let client = download::client(&[
        "github.com",
        "release-assets.githubusercontent.com",
        "objects.githubusercontent.com",
    ])?;
    let archive = work.join("java.tar.gz");
    if download::verified(
        &client,
        url.as_str(),
        &asset.checksum_sha256,
        &archive,
        asset.file_size,
    )
    .await?
        != asset.file_size
    {
        return Err("Unexpected Temurin runtime size".into());
    }
    progress.log(format!(
        "Verified Java runtime download: 1 archive, {}; extracting and checking major",
        crate::foundation_cache::format_bytes(asset.file_size)
    ));
    let unpacked = dir(work, "jdk")?;
    let mut cmd = Command::new("/usr/bin/tar");
    cmd.args([
        "--extract",
        "--gzip",
        "--no-same-owner",
        "--no-same-permissions",
        "--file",
    ])
    .arg(&archive)
    .arg("--directory")
    .arg(&unpacked);
    process::run(
        cmd,
        work,
        Duration::from_secs(120),
        "Verified Java runtime extraction",
    )
    .await?;
    let java = jvm::managed_java_candidates(&unpacked)
        .into_iter()
        .next()
        .ok_or("Verified archive contains no Java executable")?;
    if !matches(&java, work, major).await {
        return Err(format!("Verified runtime does not report Java {major}").into());
    }
    let java = dest.join(java.strip_prefix(&unpacked)?);
    rename_new(&unpacked, &dest)?;
    std::fs::remove_file(archive)?;
    progress.log(format!("Installed Java {major} in the lab runtime cache"));
    Ok(java)
}
