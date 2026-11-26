//! Resolve the *server* profile, not Fabric Meta's executable server/installer
//! (that bootstrapper downloads the game and libraries in the run directory).
//! All inputs to KnotServer are in the snapshot. Mojang's bundler unpacks its
//! embedded game/libraries in the disposable directory, never in a shared seed.
//! Keep the official profile classpath. With MC 26.3 and Fabric 0.10.7 the
//! generated official Fabric server launcher also exits before handshake:
//! the old launcher cannot see LogManager inside the Mojang bundle. That is
//! an observed launch failure, not proof against every custom classpath.
use super::{
    download::{self, bytes},
    mojang, Result, Target,
};
use serde::Deserialize;
use std::{collections::HashSet, path::Path};
// Some historic libraries in the official Fabric profile predate SHA-256
// sidecars. Pin the SHA-256 of the official Maven bytes for these exact GAVs
// (cross-checked against the vendor's SHA-1); never trust an unchecked jar.
// To reproduce each pin, resolve its GAV using coordinate(), fetch exactly
// https://maven.fabricmc.net/<relative path>, and run sha256sum on the jar.
// As for a modern profile digest, verified() hashes the bytes before use.
fn historical_sha256(name: &str) -> Option<&'static str> {
    Some(match name {
        "net.fabricmc:tiny-mappings-parser:0.2.2.14" => "77781b5bce172ecbae3a479d8ee3489f5c14a294ebe4c6c9c701c3d7a2a9c957",
        "net.fabricmc:sponge-mixin:0.8.2+build.24" => "92f9792261382f91f3c3eeef6ccd88838c1f2300ebf7e18f9258d6893c97bc9c",
        "net.fabricmc:tiny-remapper:0.3.0.70" => "e805961db2aa1356fa76e1718eab2c790d85993effe2894608c878ff413f1f20",
        "net.fabricmc:fabric-loader-sat4j:2.3.5.4" => "b1504d6b190119698d4369c017a0638afb33fe71acf276686d8d587c41da87ac",
        "com.google.jimfs:jimfs:1.2-fabric" => "8563e1afc8a065a61d7d6b1346df801a13554a7d9e8e8ec4c67a311589766996",
        "org.ow2.asm:asm:9.0" => "0df97574914aee92fd349d0cb4e00f3345d45b2c239e0bb50f0a90ead47888e0",
        "org.ow2.asm:asm-analysis:9.0" => "2d46de6df856a4daac9aa534459ab7287eb80584e9109850405e5b302dc9c2a6",
        "org.ow2.asm:asm-commons:9.0" => "1b9090acb7e67bd4ed2f2cfb002063316d79cecace237bd07cc4f7f1b302092f",
        "org.ow2.asm:asm-tree:9.0" => "e2c25f332eb95861883a8568e45aac5e77d140d0fe961ae8eb9a474ec876e00d",
        "org.ow2.asm:asm-util:9.0" => "2af6e7d01e0862e75193f3c01a06a689b0a245947e29f38eb683633391519bb6",
        "com.google.guava:guava:21.0" => "972139718abc8a4893fa78cba8cf7b2c903f35c97aaf44fa3031b0669948b480",
        _ => return None,
    })
}
const HISTORIC_MAIN: &str = "net.fabricmc.loader.launch.knot.KnotServer";
const MAVEN: &str = "https://maven.fabricmc.net/";
const MAIN: &str = "net.fabricmc.loader.impl.launch.knot.KnotServer";
pub(super) fn validate(t: &Target) -> Result<()> {
    if t.loader != "fabric" {
        return Err("Expected a Fabric validation target".into());
    }
    if !crate::server_versions::policy::is_validation_mc_supported(&t.mc_version) {
        return Err("Fabric seed preparation requires Minecraft 1.20 or later (or 26.x+); legacy versions are unsupported".into());
    }
    crate::bridge::manual_validation::launch_argfile(&t.loader, &t.mc_version, &t.loader_version)?;
    Ok(())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    id: String,
    inherits_from: String,
    main_class: String,
    libraries: Vec<Library>,
    arguments: Arguments,
}
#[derive(Deserialize)]
struct Arguments {
    game: Vec<String>,
    jvm: Vec<String>,
}
#[derive(Deserialize)]
struct Library {
    name: String,
    url: String,
    sha256: Option<String>,
    size: Option<u64>,
}
fn component(s: &str) -> bool {
    s.len() <= 100
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}
fn coordinate(name: &str) -> Result<String> {
    let parts: Vec<_> = name.split(':').collect();
    let [group, artifact, ver] = parts.as_slice() else {
        return Err("Unexpected Fabric Maven coordinate".into());
    };
    if !group.split('.').all(component)
        || group.len() > 120
        || !component(artifact)
        || !component(ver)
    {
        return Err("Invalid Fabric Maven path".into());
    }
    Ok(format!(
        "{}/{artifact}/{ver}/{artifact}-{ver}.jar",
        group.replace('.', "/")
    ))
}
impl Profile {
    fn check(&self, t: &Target) -> Result<()> {
        let mc = &t.mc_version;
        let build = &t.loader_version;
        if !matches!(self.main_class.as_str(), MAIN | HISTORIC_MAIN) {
            return Err("Official Fabric server profile has no recognized KnotServer entry point".into());
        }
        if self.id != format!("fabric-loader-{build}-{mc}")
            || self.inherits_from != *mc
            || self.libraries.len() > 64
            || !self.arguments.game.is_empty()
            || self.arguments.jvm.len() > 8
            || !self.arguments.jvm.iter().all(|s| {
                matches!(
                    s.as_str(),
                    "-XX:+UnlockDiagnosticVMOptions" | "-XX:-UseBASE64Intrinsics"
                )
            })
        {
            return Err("Unsupported or mismatched Fabric server profile".into());
        }
        let mut names = HashSet::new();
        for l in &self.libraries {
            coordinate(&l.name)?;
            if l.url != MAVEN
                || !names.insert(l.name.rsplit_once(':').unwrap().0)
                || l.name
                    .strip_prefix("net.fabricmc:intermediary:")
                    .is_some_and(|v| v != mc)
                || l.name
                    .strip_prefix("net.fabricmc:fabric-loader:")
                    .is_some_and(|v| v != build)
            {
                return Err("Conflicting Fabric server libraries".into());
            }
        }
        if !names.contains("net.fabricmc:fabric-loader")
            || (mc.starts_with("1.") && !names.contains("net.fabricmc:intermediary"))
        {
            return Err("Incomplete Fabric server profile".into());
        }
        Ok(())
    }
}
use super::super::seed_prefill::{by_sha256, Stats};
use std::sync::Arc;

pub(super) async fn stage(
    work: &Arc<tempfile::TempDir>,
    lock: &Arc<std::fs::File>,
    t: &Target,
    cache: &Path,
    progress: &super::Progress,
) -> Result<Stats> {
    let w = work.path();
    validate(t)?;
    progress.phase("preparing_fabric");
    progress.log("Downloading exact Fabric server profile; no installer JVM required.");
    let (mc, build) = (&t.mc_version, &t.loader_version);
    let meta = download::client(&["meta.fabricmc.net"])?;
    let profile: Profile = serde_json::from_slice(
        &bytes(
            &meta,
            &format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{build}/server/json"),
            256 << 10,
        )
        .await?,
    )?;
    profile.check(t)?;
    tokio::fs::create_dir(w.join("libraries")).await?;
    let c = download::client(&["maven.fabricmc.net"])?;
    progress.log(format!("Fabric profile declares {} libraries; using verified private copies from the seed cache where available", profile.libraries.len()));
    let mut stats = Stats::default();
    let (mut fetched, mut fetched_bytes) = (0usize, 0u64);
    let mut budget = 192u64 << 20;
    let mut paths = Vec::with_capacity(profile.libraries.len());
    // Stage libraries concurrently (bounded to 4 in-flight) to cut network latency
    // while preserving the exact profile classpath order and total byte budget.
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let mut tasks = Vec::with_capacity(profile.libraries.len());
    for l in &profile.libraries {
        let rel = coordinate(&l.name)?;
        let url = format!("{MAVEN}{rel}");
        let path = format!("libraries/{rel}");
        let dest = w.join(&path);
        paths.push(path);
        let sem = sem.clone();
        let c = c.clone();
        let work = work.clone();
        let lock = lock.clone();
        let cache = cache.to_owned();
        let name = l.name.clone();
        let declared_sha = l.sha256.clone();
        let declared_size = l.size;
        tasks.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.map_err(|_| "Fabric download semaphore closed")?;
            let sha = match declared_sha
                .as_deref()
                .or_else(|| historical_sha256(&name))
            {
                Some(s) => s.to_owned(),
                None => std::str::from_utf8(
                    &bytes(&c, &format!("{url}.sha256"), 128)
                        .await
                        .map_err(|e| {
                            let status =
                                e.downcast_ref::<reqwest::Error>().and_then(|e| e.status());
                            format!(
                                "Cannot resolve official SHA-256 for {}{}",
                                name,
                                status
                                    .map(|s| format!(" (HTTP {s})"))
                                    .unwrap_or_else(|| format!(" ({e})"))
                            )
                        })?,
                )?
                .trim()
                .to_owned(),
            };
            tokio::fs::create_dir_all(dest.parent().unwrap()).await?;
            let max = 32u64 << 20;
            if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid Fabric library checksum".into());
            }
            if declared_size.is_some_and(|size| !(1..=max).contains(&size)) {
                return Err("Fabric library exceeds profile budget".into());
            }
            let (lib_stats, hit) = tokio::task::spawn_blocking({
                let guards = (work, lock);
                let sha = sha.to_ascii_lowercase();
                let dest = dest.clone();
                move || {
                    let _guards = guards;
                    let mut s = Stats::default();
                    let hit = by_sha256(&cache, &sha, declared_size, max, &dest, &mut s);
                    (s, hit)
                }
            })
            .await?;
            let (n, was_fetched) = if let Some(n) = hit? {
                (n, false)
            } else {
                let n = download::verified(&c, &url, &sha, &dest, max).await?;
                (n, true)
            };
            if declared_size.is_some_and(|size| size != n) {
                return Err("Fabric library size mismatch".into());
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((lib_stats, n, was_fetched))
        }));
    }
    for task in tasks {
        let (lib_stats, n, was_fetched) = task.await??;
        stats.merge(&lib_stats);
        if was_fetched {
            fetched += 1;
            fetched_bytes += n;
        }
        budget = budget
            .checked_sub(n)
            .ok_or("Fabric library exceeds profile budget")?;
    }
    let game = format!("libraries/mcs/minecraft/{mc}/server.jar");
    progress.log(format!(
        "Fabric libraries: downloaded {fetched} ({}); verified private prefill: {stats}",
        crate::foundation_cache::format_bytes(fetched_bytes)
    ));
    stats.merge(&mojang::stage(work, lock, t, &game, cache, progress).await?);
    paths.push(game);
    let folder = w.join(format!("libraries/mcs/fabric/{mc}/{build}"));
    tokio::fs::create_dir_all(&folder).await?;
    let mut args = profile.arguments.jvm;
    args.extend([
        "-DbundlerRepoDir=.fabric/bundler".into(),
        "-cp".into(),
        paths.join(":"),
        profile.main_class,
    ]);
    tokio::fs::write(folder.join("unix_args.txt"), args.join("\n") + "\n").await?;
    Ok(stats)
}

#[cfg(test)]
#[path = "seed_fabric_tests.rs"]
mod tests;
