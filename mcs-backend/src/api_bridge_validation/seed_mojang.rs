//! Mojang publishes SHA-1 and size for the server bundler. Bind both the
//! version JSON and the game to their content addresses in official metadata.
use super::super::seed_prefill;
use super::{
    download::{self, bytes},
    Result, Target,
};
use crate::instance::manager::{open_directory_nofollow, open_relative};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::{fs::File, os::fd::AsRawFd, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
const META: &str = "https://piston-meta.mojang.com";
const DATA: &str = "https://piston-data.mojang.com";
const MAX: u64 = 256 << 20;
#[derive(Deserialize)]
struct Manifest {
    versions: Vec<Version>,
}
#[derive(Deserialize)]
struct Version {
    id: String,
    url: String,
    sha1: String,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Game {
    id: String,
    downloads: Downloads,
}
#[derive(Deserialize)]
struct Downloads {
    server: Artifact,
}
#[derive(Clone, Deserialize)]
struct Artifact {
    url: String,
    sha1: String,
    size: u64,
}

async fn resolve_artifact(mc: &str) -> Result<(Artifact, bool)> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Artifact)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((at, art)) = cache.lock().unwrap().get(mc).cloned() {
        if at.elapsed() < Duration::from_secs(1800) {
            return Ok((art, true));
        }
    }
    let c = download::client(&["piston-meta.mojang.com"])?;
    let index: Manifest = serde_json::from_slice(
        &bytes(
            &c,
            &format!("{META}/mc/game/version_manifest_v2.json"),
            4 << 20,
        )
        .await?,
    )?;
    let v = index
        .versions
        .into_iter()
        .find(|v| v.id == *mc && v.kind == "release")
        .ok_or("No exact official Minecraft release")?;
    if !digest(&v.sha1) || v.url != format!("{META}/v1/packages/{}/{mc}.json", v.sha1) {
        return Err("Invalid official Minecraft release metadata URL".into());
    }
    let doc = bytes(&c, &v.url, 2 << 20).await?;
    if format!("{:x}", Sha1::digest(&doc)) != v.sha1 {
        return Err("Minecraft version digest mismatch".into());
    }
    let game: Game = serde_json::from_slice(&doc)?;
    if game.id != *mc {
        return Err("Wrong Minecraft server release".into());
    }
    let a = game.downloads.server;
    a.check()?;
    cache
        .lock()
        .unwrap()
        .insert(mc.to_owned(), (Instant::now(), a.clone()));
    Ok((a, false))
}
fn digest(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl Artifact {
    fn check(&self) -> Result<()> {
        if !digest(&self.sha1)
            || !(1..=MAX).contains(&self.size)
            || self.url != format!("{DATA}/v1/objects/{}/server.jar", self.sha1)
        {
            return Err("Invalid official Minecraft server artifact".into());
        }
        Ok(())
    }
}
// Only examine exact release siblings under the locked lab's same-MC line.
// Pin every directory and the regular source; never give the JVM a shared inode.
async fn reuse(w: &Path, t: &Target, artifact: &Artifact, rel: &str, dest: &Path) -> Result<bool> {
    let Some(line) = w
        .parent()
        .filter(|p| p.file_name().and_then(|v| v.to_str()) == Some(&t.mc_version))
    else {
        return Ok(false);
    };
    let root = open_directory_nofollow(line)?;
    let mut trials = 0;
    for ent in std::fs::read_dir(format!("/proc/self/fd/{}", root.as_raw_fd()))?.take(4096) {
        let name = ent?.file_name();
        if !name.to_str().is_some_and(|v| {
            v.len() <= 32
                && v.split('.').count() == 3
                && v.split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        }) {
            continue;
        }
        let Ok(mut parent) = open_relative(&root, &name, libc::O_DIRECTORY) else {
            continue;
        };
        let (dir, file) = rel.rsplit_once('/').unwrap();
        let mut ok = true;
        for part in dir.split('/') {
            match open_relative(&parent, part.as_ref(), libc::O_DIRECTORY) {
                Ok(d) => parent = d,
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let Ok(pinned) = open_relative(&parent, file.as_ref(), libc::O_PATH) else {
            continue;
        };
        let m = pinned.metadata()?;
        if !m.is_file() || m.len() != artifact.size {
            continue;
        }
        let src = File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
        let mut src = tokio::fs::File::from_std(src).take(artifact.size + 1);
        let mut tmp = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .await?;
        let mut buf = vec![0; 65536];
        let mut n = 0;
        let mut hash = Sha1::new();
        loop {
            let read = src.read(&mut buf).await?;
            if read == 0 {
                break;
            }
            hash.update(&buf[..read]);
            tmp.write_all(&buf[..read]).await?;
            n += read as u64;
        }
        tmp.flush().await?;
        drop(tmp);
        if n == artifact.size && format!("{:x}", hash.finalize()) == artifact.sha1 {
            return Ok(true);
        }
        tokio::fs::remove_file(dest).await?;
        trials += 1;
        if trials >= 2 {
            break;
        }
    }
    Ok(false)
}
pub(super) async fn stage(
    work: &std::sync::Arc<tempfile::TempDir>,
    lock: &std::sync::Arc<File>,
    t: &Target,
    rel: &str,
    cache: &Path,
    progress: &super::Progress,
) -> Result<seed_prefill::Stats> {
    let w = work.path();
    progress.phase("preparing_vanilla");
    let mc = &t.mc_version;
    let (a, meta_cached) = resolve_artifact(mc).await?;
    progress.log(if meta_cached {
        format!(
            "Resolved exact vanilla bundle for MC {mc} from in-memory metadata cache ({})",
            crate::foundation_cache::format_bytes(a.size)
        )
    } else {
        format!(
            "Resolved exact vanilla bundle for MC {mc} from official Mojang metadata ({})",
            crate::foundation_cache::format_bytes(a.size)
        )
    });
    let dest = w.join(rel);
    tokio::fs::create_dir_all(dest.parent().unwrap()).await?;
    let (hit, stats) = tokio::task::spawn_blocking({
        let guards = (work.clone(), lock.clone());
        let (cache, dest, sha1, size) = (cache.to_owned(), dest.clone(), a.sha1.clone(), a.size);
        move || {
            let _guards = guards;
            let mut stats = seed_prefill::Stats::default();
            let index = seed_prefill::index(&cache);
            let hit =
                seed_prefill::by_sha1(index.as_ref(), &cache, &sha1, size, &dest, &mut stats)?;
            Ok::<_, std::io::Error>((hit, stats))
        }
    })
    .await??;
    progress.log(format!("Vanilla bundle {stats}"));
    if hit.is_some() {
        return Ok(stats);
    }
    if reuse(w, t, &a, rel, &dest).await? {
        progress.log(format!(
            "Reused 1 verified vanilla bundle from a sibling seed ({}); private copy, no game download",
            crate::foundation_cache::format_bytes(a.size)
        ));
        return Ok(stats);
    }
    progress.log(format!(
        "No matching vanilla bundle; downloading {} from Mojang",
        crate::foundation_cache::format_bytes(a.size)
    ));
    let c = download::client(&["piston-data.mojang.com"])?;
    for attempt in 1..=3u32 {
        let mut resp = match c.get(&a.url).send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => r,
            Err(e) => {
                if attempt < 3 && (e.is_timeout() || e.is_connect() || e.status().is_some_and(|s| s.is_server_error())) {
                    tokio::time::sleep(std::time::Duration::from_secs(attempt as u64)).await;
                    continue;
                }
                return Err(e.into());
            }
        };
        if resp.content_length().is_some_and(|n| n != a.size) {
            return Err("Unexpected Mojang server download length".into());
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&dest)
            .await?;
        let mut n = 0;
        let mut hash = Sha1::new();
        let mut interrupted = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    n += chunk.len() as u64;
                    if n > a.size {
                        drop(file);
                        let _ = tokio::fs::remove_file(&dest).await;
                        return Err("Minecraft server download too large".into());
                    }
                    hash.update(&chunk);
                    file.write_all(&chunk).await?;
                }
                Ok(None) => break,
                Err(e) => {
                    interrupted = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = interrupted {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            if attempt < 3 {
                tokio::time::sleep(std::time::Duration::from_secs(attempt as u64)).await;
                continue;
            }
            return Err(e.into());
        }
        file.flush().await?;
        if n != a.size || format!("{:x}", hash.finalize()) != a.sha1 {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            return Err("Minecraft server digest or size mismatch".into());
        }
        progress.log(format!(
            "Verified 1 vanilla bundle download ({})",
            crate::foundation_cache::format_bytes(n)
        ));
        return Ok(stats);
    }
    Err("Minecraft server download failed".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, MetadataExt},
    };
    #[tokio::test]
    async fn warm_game_requires_official_bytes_and_never_links_or_follows() {
        let tmp = tempfile::tempdir().unwrap();
        let line = tmp.path().join("26.1");
        let w = line.join(".seed-xyz");
        fs::create_dir_all(&w).unwrap();
        let t = Target {
            loader: "fabric".into(),
            mc_version: "26.1".into(),
            loader_version: "0.20.1".into(),
        };
        let rel = "libraries/mcs/minecraft/26.1/server.jar";
        let src = line.join("0.19.3").join(rel);
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        let dst = w.join("server.jar");
        let content = b"authentic";
        let a = Artifact {
            size: 9,
            sha1: format!("{:x}", Sha1::digest(content)),
            url: String::new(),
        };
        fs::write(&src, b"different").unwrap();
        assert!(!reuse(&w, &t, &a, rel, &dst).await.unwrap());
        assert!(!dst.exists());
        let outside = tmp.path().join("outside");
        fs::rename(&src, &outside).unwrap();
        fs::write(&outside, content).unwrap();
        symlink(&outside, &src).unwrap();
        assert!(!reuse(&w, &t, &a, rel, &dst).await.unwrap());
        fs::remove_file(&src).unwrap();
        fs::write(&src, content).unwrap();
        assert!(reuse(&w, &t, &a, rel, &dst).await.unwrap());
        assert_ne!(
            fs::metadata(&src).unwrap().ino(),
            fs::metadata(&dst).unwrap().ino()
        );
        assert_eq!(fs::read(dst).unwrap(), content);
    }
}
