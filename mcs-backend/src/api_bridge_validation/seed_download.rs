use super::{Release, Result};
use reqwest::{Client, Url};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

fn trusted(url: &Url, hosts: &[&str]) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && hosts.contains(&url.host_str().unwrap_or(""))
}
pub(super) fn client(hosts: &'static [&'static str]) -> Result<Client> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static POOL: OnceLock<Mutex<HashMap<Vec<&'static str>, Client>>> = OnceLock::new();
    let key: Vec<&'static str> = hosts.to_vec();
    let pool = POOL.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(existing) = pool.lock().unwrap().get(&key).cloned() {
        return Ok(existing);
    }
    let built = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(240))
        .user_agent(crate::fetcher::sources::UA.1)
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() < 4 && trusted(a.url(), hosts) {
                a.follow()
            } else {
                a.error("Untrusted release redirect")
            }
        }))
        .build()?;
    pool.lock().unwrap().insert(key, built.clone());
    Ok(built)
}

fn is_retryable_reqwest(err: &reqwest::Error) -> bool {
    err.is_timeout()
        || err.is_connect()
        || err.is_body()
        || err.is_request()
        || err.status().is_some_and(|s| s.is_server_error() || s.as_u16() == 429)
}

pub(super) async fn bytes(c: &Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut last_err: Option<reqwest::Error> = None;
    for attempt in 1..=3u32 {
        match c.get(url).send().await.and_then(|r| r.error_for_status()) {
            Ok(mut resp) => {
                let mut out = Vec::new();
                let body_err;
                loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            if chunk.len() > limit - out.len() {
                                return Err("Oversized release metadata".into());
                            }
                            out.extend_from_slice(&chunk);
                        }
                        Ok(None) => return Ok(out),
                        Err(e) => {
                            body_err = e;
                            break;
                        }
                    }
                }
                if attempt < 3 && is_retryable_reqwest(&body_err) {
                    tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                    last_err = Some(body_err);
                    continue;
                }
                return Err(body_err.into());
            }
            Err(e) => {
                if attempt < 3 && is_retryable_reqwest(&e) {
                    tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                    last_err = Some(e);
                    continue;
                }
                return Err(e.into());
            }
        }
    }
    Err(last_err.unwrap().into())
}
pub(super) async fn verified(
    client: &Client,
    url: &str,
    expected: &str,
    dest: &Path,
    max: u64,
) -> Result<u64> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Missing official release SHA-256".into());
    }
    for attempt in 1..=3u32 {
        let send = client.get(url).send().await;
        let resp = match send {
            Ok(r) => match r.error_for_status() {
                Ok(r) => r,
                Err(e) => {
                    if attempt < 3 && is_retryable_reqwest(&e) {
                        tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                        continue;
                    }
                    return Err(format!(
                        "Release download returned {}",
                        e.status()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "HTTP error".into())
                    )
                    .into());
                }
            },
            Err(e) => {
                if attempt < 3 && is_retryable_reqwest(&e) {
                    tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                    continue;
                }
                let kind = if e.is_timeout() {
                    "timed out"
                } else if e.is_connect() {
                    "connection failed"
                } else {
                    "unavailable"
                };
                return Err(format!("Release download {kind}").into());
            }
        };
        if resp.content_length().is_some_and(|n| n > max) {
            return Err("Release download exceeds size limit".into());
        }
        let mut resp = resp;
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dest)
            .await?;
        let mut hash = Sha256::new();
        let mut total = 0;
        let mut interrupted = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    total += chunk.len() as u64;
                    if total > max {
                        drop(file);
                        let _ = tokio::fs::remove_file(dest).await;
                        return Err("Release download exceeds size limit".into());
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
            let _ = tokio::fs::remove_file(dest).await;
            if attempt < 3 && is_retryable_reqwest(&e) {
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                continue;
            }
            return Err(format!(
                "Release download interrupted after {} ({})",
                crate::foundation_cache::format_bytes(total),
                if e.is_timeout() { "read timed out" } else { "stream error" }
            )
            .into());
        }
        file.flush().await?;
        if total == 0 || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err("Official release SHA-256 mismatch".into());
        }
        return Ok(total);
    }
    Err("Release download unavailable".into())
}
pub(super) async fn installer(w: &Path, r: &Release, mc: &str) -> Result<PathBuf> {
    maven_installer(w, &["maven.neoforged.net"], &r.url(), mc, &r.profile).await
}
pub(super) async fn maven_installer(
    w: &Path,
    hosts: &'static [&'static str],
    url: &str,
    mc: &str,
    profile: &str,
) -> Result<PathBuf> {
    if !trusted(&Url::parse(url)?, hosts) {
        return Err("Untrusted installer origin".into());
    }
    let client = client(hosts)?;
    let buf = bytes(&client, &format!("{url}.sha256"), 256)
        .await
        .map_err(|e| {
            if e.to_string().contains("Oversized") {
                "Invalid official installer SHA-256".into()
            } else {
                e
            }
        })?;
    let dest = w.join("installer.jar");
    verified(
        &client,
        url,
        std::str::from_utf8(&buf)?.trim(),
        &dest,
        96 << 20,
    )
    .await?;
    check_profile(&dest, profile, mc)?;
    Ok(dest)
}
fn check_profile(dest: &Path, expected_profile: &str, mc: &str) -> Result<()> {
    let profile = read_profile(dest)?;
    let actual_mc = profile["minecraft"].as_str();
    let actual_ver = profile["version"].as_str();
    // Early Forge 1.20.3/1.20.4 installers omitted the hyphen after `forge`
    // (e.g. `1.20.4-forge49.0.3` instead of `1.20.4-forge-49.0.3`).
    let legacy_forge_profile = expected_profile
        .strip_prefix(&format!("{mc}-forge-"))
        .map(|build| format!("{mc}-forge{build}"));
    let version_matches = actual_ver == Some(expected_profile)
        || legacy_forge_profile
            .as_deref()
            .is_some_and(|alt| actual_ver == Some(alt));
    if actual_mc != Some(mc) || !version_matches {
        return Err(format!(
            "Official installer does not declare the requested exact release (expected mc={mc} version={expected_profile}, got mc={} version={})",
            actual_mc.unwrap_or("<missing>"),
            actual_ver.unwrap_or("<missing>")
        )
        .into());
    }
    Ok(())
}

pub(super) fn read_profile(dest: &Path) -> Result<serde_json::Value> {
    let mut zip = zip::ZipArchive::new(File::open(dest)?)?;
    let profile = zip.by_name("install_profile.json")?;
    let mut bytes = Vec::new();
    profile.take((1 << 20) + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1 << 20 {
        return Err("Oversized installer profile".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn verify_both_exact_versions_even_for_authentic_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("installer.jar");
        let mut zip = zip::ZipWriter::new(File::create(&jar).unwrap());
        zip.start_file(
            "install_profile.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(br#"{"minecraft":"26.1.2","version":"neoforge-26.1.2.128"}"#)
            .unwrap();
        zip.finish().unwrap();
        let t = super::super::Target {
            loader: "neoforge".into(),
            mc_version: "26.1.2".into(),
            loader_version: "26.1.2.128".into(),
        };
        let mut r = Release::exact(&t).unwrap();
        check_profile(&jar, &r.profile, "26.1.2").unwrap();
        assert!(check_profile(&jar, &r.profile, "26.1").is_err());
        r.profile.push('1');
        assert!(check_profile(&jar, &r.profile, "26.1.2").is_err());
    }
    #[test]
    fn forge_origin_and_profile_do_not_alias_the_neoforge_fork() {
        let hosts = &["maven.minecraftforge.net"];
        for rejected in [
            "https://maven.neoforged.net/a",
            "http://maven.minecraftforge.net/a",
            "https://maven.minecraftforge.net.evil.example/a",
            "https://maven.minecraftforge.net:8443/a",
        ] {
            assert!(!trusted(&Url::parse(rejected).unwrap(), hosts));
        }
        let release =
            crate::bridge::forge_release::ForgeRelease::exact("1.20.4", "49.0.10").unwrap();
        assert!(trusted(&Url::parse(&release.url()).unwrap(), hosts));
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("official.jar");
        let mut zip = zip::ZipWriter::new(File::create(&jar).unwrap());
        zip.start_file(
            "install_profile.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(br#"{"minecraft":"1.20.4","version":"1.20.4-forge-49.0.10"}"#)
            .unwrap();
        zip.finish().unwrap();
        check_profile(&jar, &release.profile(), "1.20.4").unwrap();
        assert!(check_profile(&jar, "1.20.4-forge-49.0.11", "1.20.4").is_err());
        // Early Forge 1.20.3/1.20.4 installers omitted the hyphen after `forge`.
        let legacy_jar = tmp.path().join("legacy.jar");
        let mut zip = zip::ZipWriter::new(File::create(&legacy_jar).unwrap());
        zip.start_file(
            "install_profile.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(br#"{"minecraft":"1.20.4","version":"1.20.4-forge49.0.3"}"#)
            .unwrap();
        zip.finish().unwrap();
        check_profile(&legacy_jar, "1.20.4-forge-49.0.3", "1.20.4").unwrap();
        assert!(check_profile(&legacy_jar, "1.20.4-forge-49.0.4", "1.20.4").is_err());
    }
    #[tokio::test]
    async fn wrong_digest_and_over_budget_downloads_are_never_admitted() {
        use axum::{routing::get, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jar", listener.local_addr().unwrap());
        let app = Router::new().route("/jar", get(|| async { "wrong jar" }));
        let serve = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let tmp = tempfile::tempdir().unwrap();
        let client = Client::new();
        for (i, max, err) in [(0, 99, "SHA-256 mismatch"), (1, 3, "size limit")] {
            assert!(verified(
                &client,
                &url,
                &"0".repeat(64),
                &tmp.path().join(i.to_string()),
                max
            )
            .await
            .unwrap_err()
            .to_string()
            .contains(err));
        }
        serve.abort();
    }
}
