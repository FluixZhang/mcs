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
    Ok(Client::builder()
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
        .build()?)
}
pub(super) async fn bytes(c: &Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut resp = c.get(url).send().await?.error_for_status()?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if chunk.len() > limit - out.len() {
            return Err("Oversized release metadata".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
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
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|_| "Release download unavailable")?
        .error_for_status()
        .map_err(|e| format!("Release download returned {}", e.status().unwrap()))?;
    if resp.content_length().is_some_and(|n| n > max) {
        return Err("Release download exceeds size limit".into());
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dest)
        .await?;
    let mut hash = Sha256::new();
    let mut total = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "Release download interrupted")?
    {
        total += chunk.len() as u64;
        if total > max {
            return Err("Release download exceeds size limit".into());
        }
        hash.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    if total == 0 || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected) {
        return Err("Official release SHA-256 mismatch".into());
    }
    Ok(total)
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
    let mut resp = client
        .get(format!("{url}.sha256"))
        .send()
        .await?
        .error_for_status()?;
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > 256 {
            return Err("Invalid official installer SHA-256".into());
        }
        buf.extend_from_slice(&chunk);
    }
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
    if profile["minecraft"].as_str() != Some(mc)
        || profile["version"].as_str() != Some(expected_profile)
    {
        return Err("Official installer does not declare the requested exact release".into());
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
            crate::bridge::forge_release::ForgeRelease::exact("1.20.1", "47.3.0").unwrap();
        assert!(trusted(&Url::parse(&release.url()).unwrap(), hosts));
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("official.jar");
        let mut zip = zip::ZipWriter::new(File::create(&jar).unwrap());
        zip.start_file(
            "install_profile.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(br#"{"minecraft":"1.20.1","version":"1.20.1-forge-47.3.0"}"#)
            .unwrap();
        zip.finish().unwrap();
        check_profile(&jar, &release.profile(), "1.20.1").unwrap();
        assert!(check_profile(&jar, "1.20.1-forge-47.3.1", "1.20.1").is_err());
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
