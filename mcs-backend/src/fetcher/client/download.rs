//! File transfers have an inactivity timeout, never a whole-body deadline.
use super::*;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

#[derive(Clone, Copy)]
struct TransferPolicy { idle: Duration, retries: usize }
impl TransferPolicy {
    async fn load(store: &dyn ConfigStore) -> Self {
        let config = store.get_all("fetcher").await.unwrap_or_default();
        let idle = config.get("download_idle_timeout_secs").and_then(|v| v.as_u64()).filter(|v| (5..=1800).contains(v)).unwrap_or(120);
        let retries = config.get("download_retry_count").and_then(|v| v.as_u64()).filter(|v| *v <= 8).unwrap_or(3);
        Self { idle: Duration::from_secs(idle), retries: retries as usize }
    }
}
fn cancelled(options: &ArtifactDownloadOptions) -> bool { options.cancelled.as_ref().is_some_and(|f| f()) }
fn emit(options: &ArtifactDownloadOptions, message: String) { if let Some(log) = &options.log { log(message) } }
fn error(url: &str, message: impl Into<String>) -> FetcherError { FetcherError::HttpError { url: url.into(), message: message.into() } }
fn oversized(limit: u64) -> FetcherError { FetcherError::CacheError(format!("文件超过本次下载或剩余缓存配额上限 {} MB；请调整整合包文件限制或清理缓存", limit / 1024 / 1024)) }
fn range_total(value: &str, offset: u64) -> Option<u64> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    let end: u64 = end.parse().ok()?;
    let total: u64 = total.parse().ok()?;
    (start == offset && end >= start && end < total).then_some(total)
}

const MAX_OFFICIAL_REDIRECTS: usize = 5;

fn validate_official_url(origin: OfficialArtifactOrigin, url: &reqwest::Url) -> Result<(), &'static str> {
    if url.scheme() != "https" || url.port_or_known_default() != Some(443)
        || !url.username().is_empty() || url.password().is_some()
        || !url.host_str().is_some_and(|host| origin.hosts().contains(&host))
    {
        return Err("artifact URL must use an exact official HTTPS/443 host without userinfo");
    }
    // The closed DNS-name allowlist also excludes every IP literal and suffix lookalike.
    Ok(())
}

fn validate_official_hop(origin: OfficialArtifactOrigin, next: &reqwest::Url, previous: &[reqwest::Url]) -> Result<(), &'static str> {
    validate_official_url(origin, next)?;
    for url in previous { validate_official_url(origin, url)?; }
    // previous includes the initial URL: the first redirect has length one.
    if previous.len() > MAX_OFFICIAL_REDIRECTS { return Err("official artifact redirect limit exceeded"); }
    let mut target = next.clone();
    target.set_fragment(None);
    if previous.iter().any(|url| { let mut url = url.clone(); url.set_fragment(None); url == target }) {
        return Err("official artifact redirect loop");
    }
    Ok(())
}

fn artifact_redirect_policy(options: &ArtifactDownloadOptions) -> reqwest::redirect::Policy {
    if options.reject_redirects { return reqwest::redirect::Policy::none() }
    let Some(origin) = options.official_origin else { return reqwest::redirect::Policy::limited(5) };
    let options = options.clone();
    reqwest::redirect::Policy::custom(move |attempt| {
        if cancelled(&options) { return attempt.error("artifact download cancelled") }
        match validate_official_hop(origin, attempt.url(), attempt.previous()) {
            Ok(()) => {
                emit(&options, format!("official artifact redirect {}/{}: {} -> {}", attempt.previous().len(), MAX_OFFICIAL_REDIRECTS,
                    attempt.previous().last().and_then(|url| url.host_str()).unwrap_or(""), attempt.url().host_str().unwrap_or("")));
                attempt.follow()
            }
            Err(message) => attempt.error(message),
        }
    })
}

// Conservative public-unicast filter. Deny special-use, local, documentation and
// transition ranges, not just RFC1918. IPv6 is restricted to ordinary global unicast.
fn public_artifact_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0 || a == 10 || a == 127 || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254) || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || (b == 0 && (c == 0 || c == 2)) || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        std::net::IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (a & 0xe000) == 0x2000
                && !(a == 0x2001 && (b <= 0x01ff || b == 0x0db8))
                && a != 0x2002 && !(a == 0x3fff && b <= 0x0fff)
        }
    }
}

fn checked_artifact_addresses(addresses: Vec<std::net::SocketAddr>) -> Result<reqwest::dns::Addrs, std::io::Error> {
    if addresses.is_empty() || addresses.iter().any(|address| !public_artifact_ip(address.ip())) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "official artifact DNS returned a non-public or empty address set"));
    }
    Ok(Box::new(addresses.into_iter()))
}

struct OfficialArtifactDns(OfficialArtifactOrigin);
impl reqwest::dns::Resolve for OfficialArtifactDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        let origin = self.0;
        Box::pin(async move {
            if !origin.hosts().contains(&host.as_str()) {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "non-official artifact DNS name").into());
            }
            // The connector receives these exact checked addresses, with no second
            // lookup (DNS-rebinding gap). Fail closed if ANY answer is non-public.
            let addresses = tokio::net::lookup_host((host.as_str(), 443)).await?.collect();
            Ok(checked_artifact_addresses(addresses)?)
        })
    }
}

fn artifact_client(options: &ArtifactDownloadOptions) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(30))
        .redirect(artifact_redirect_policy(options));
    if let Some(origin) = options.official_origin {
        // A proxy could resolve/connect to a private address outside our resolver.
        builder = builder.no_proxy().https_only(true).referer(false)
            .dns_resolver(Arc::new(OfficialArtifactDns(origin)));
    }
    builder.build()
}

impl UnifiedArtifactFetcher {
    pub(super) async fn download_artifact(
        &self, url: &str, expected_hash: Option<(&str, &str)>, name: &str, dest: &Path,
        progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>, options: ArtifactDownloadOptions,
        mod_cache: bool,
    ) -> Result<PathBuf, FetcherError> {
        if cancelled(&options) { return Err(error(url, "下载已取消")) }
        if let Some(origin) = options.official_origin {
            let parsed = reqwest::Url::parse(url).map_err(|_| error(url, "invalid official artifact URL"))?;
            validate_official_url(origin, &parsed).map_err(|message| error(url, message))?;
        }
        if let Some((algo, _)) = expected_hash {
            if !matches!(algo.to_ascii_lowercase().as_str(), "sha1" | "sha256") {
                return Err(FetcherError::CacheError(format!("Unsupported hash algorithm: {algo}")));
            }
        }
        let strategy = self.get_delivery_strategy().await;
        let cache_store = self.cache_store.as_ref().filter(|_| mod_cache);
        if let (Some((algo, hash)), Some(cache)) = (expected_hash, cache_store) {
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
            if let Some(path) = cache.get(&key).await? {
                let size = tokio::fs::metadata(&path).await?.len();
                if size > options.max_bytes { return Err(oversized(options.max_bytes)) }
                emit(&options, format!("缓存命中：{name}（{:.2} MB），准备交付", size as f64 / 1048576.0));
                DiskCasArtifactCache::deliver_file(&path, dest, strategy).await?;
                if let Some(cb) = &progress { cb(size, size) }
                return Ok(dest.to_path_buf());
            }
        }
        if let Some(parent) = dest.parent() { tokio::fs::create_dir_all(parent).await? }
        let temp = dest.with_extension("download.tmp");
        let policy = TransferPolicy::load(self.config_store.as_ref()).await;
        // Do not reuse the API client's 120s whole-request timeout for file bodies.
        let client = artifact_client(&options)?;
        let user_agent = self.get_config_str("user_agent", defaults::USER_AGENT).await;
        transfer(&client, url, &temp, expected_hash, progress.as_deref(), &options, policy, &user_agent).await?;
        if cancelled(&options) { return Err(error(url, "下载已取消")) }
        emit(&options, if expected_hash.is_some() { format!("完整文件校验通过：{name}，提交缓存并交付分析") }
            else { format!("文件完整接收：{name}（平台未提供校验哈希），继续格式检查") });
        if let (Some((algo, hash)), Some(cache)) = (expected_hash, cache_store) {
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
            let quota_gb = self.config_store.get("fetcher", "cache_max_size_gb").await.ok()
                .and_then(|v| v.as_u64()).filter(|v| (1..=2000).contains(v))
                .unwrap_or(defaults::CACHE_MAX_SIZE_GB as u64);
            if let Some(path) = cache.put_if_fits(&key, &temp, name, quota_gb << 30).await? {
                DiskCasArtifactCache::deliver_file(&path, dest, strategy).await?;
            } else {
                emit(&options, "未获得缓存配额，跳过缓存并直接交付".into());
                tokio::fs::rename(&temp, dest).await?;
            }
        } else { tokio::fs::rename(&temp, dest).await? }
        Ok(dest.to_path_buf())
    }
}

async fn transfer(
    client: &reqwest::Client, url: &str, temp: &Path, expected: Option<(&str, &str)>,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>, options: &ArtifactDownloadOptions,
    policy: TransferPolicy, user_agent: &str,
) -> Result<(), FetcherError> {
    // Wake stalled network/backoff waits without dropping in-flight filesystem work.
    // One timer per cancellable transfer, not one timer per body chunk.
    let interrupt = async {
        if let Some(check) = &options.cancelled {
            while !check() { tokio::time::sleep(Duration::from_millis(200)).await; }
        } else { std::future::pending::<()>().await; }
    };
    tokio::pin!(interrupt);
    let mut file = tokio::fs::File::create(temp).await?;
    let mut offset = 0u64;
    let mut sha1 = sha1::Sha1::new();
    let mut sha256 = Sha256::new();
    let mut validator: Option<String> = None;
    let mut complete = false;
    let mut last_error = String::new();
    for attempt in 0..=policy.retries {
        if cancelled(options) { return Err(error(url, "下载已取消")) }
        if attempt > 0 {
            emit(options, format!("下载中断：{last_error}；已保存 {:.2} MB，自动重试 {attempt}/{}", offset as f64 / 1048576.0, policy.retries));
            tokio::select! {
                _ = &mut interrupt => return Err(error(url, "下载已取消")),
                _ = tokio::time::sleep(Duration::from_millis(200 * attempt as u64)) => (),
            }
        }
        // No-hash responses may resume only with a server-provided validator.
        let resume = offset > 0 && (expected.is_some() || validator.is_some());
        let mut request = client.get(url).header("User-Agent", user_agent).header(ACCEPT_ENCODING, "identity");
        if resume {
            request = request.header(RANGE, format!("bytes={offset}-"));
            if let Some(etag) = &validator { request = request.header(IF_RANGE, etag) }
        }
        let response = match tokio::select! {
            _ = &mut interrupt => return Err(error(url, "下载已取消")),
            result = tokio::time::timeout(policy.idle, request.send()) => result,
        } {
            Ok(Ok(r)) => r,
            Ok(Err(e)) if e.is_redirect() => return Err(error(url, format!("artifact redirect rejected: {e}"))),
            Ok(Err(e)) => { last_error = format!("连接中断：{e}"); continue }
            Err(_) => { last_error = format!("连续 {} 秒未收到响应头", policy.idle.as_secs()); continue }
        };
        let status = response.status();
        if !status.is_success() {
            if status.as_u16() == 429 || status.as_u16() == 408 || status.is_server_error() {
                last_error = format!("服务器暂时返回 HTTP {status}"); continue
            }
            // Fabric Meta distinguishes an unsupported unattended install from a bad
            // coordinate using its HTTP 400 body. Bound both the bytes and the wait.
            let body = if status == reqwest::StatusCode::BAD_REQUEST {
                let read = async {
                    let mut response = response;
                    let mut bytes = Vec::new();
                    loop {
                        match response.chunk().await {
                            Ok(Some(chunk)) if chunk.len() <= 1024 - bytes.len() => bytes.extend_from_slice(&chunk),
                            Ok(None) => return String::from_utf8(bytes).unwrap_or_default()
                                .chars().filter(|c| !c.is_control()).collect(),
                            _ => return String::new(),
                        }
                    }
                };
                tokio::select! {
                    _ = &mut interrupt => return Err(error(url, "下载已取消")),
                    reason = tokio::time::timeout(Duration::from_secs(2), read) => reason.unwrap_or_default(),
                }
            } else { String::new() };
            return Err(FetcherError::HttpStatusError { url: url.into(), status: status.as_u16(), body });
        }
        let total = if status == reqwest::StatusCode::PARTIAL_CONTENT {
            response.headers().get(CONTENT_RANGE).and_then(|h| h.to_str().ok()).and_then(|v| range_total(v, if resume { offset } else { 0 }))
                .ok_or_else(|| error(url, "服务器断点续传响应范围不匹配，拒绝拼接文件"))?
        } else {
            if offset > 0 {
                emit(options, "服务器未接受断点续传，从头重新下载，旧字节不会与新响应混合".into());
                file.set_len(0).await?;
                use tokio::io::AsyncSeekExt;
                file.seek(std::io::SeekFrom::Start(0)).await?;
                offset = 0; sha1 = sha1::Sha1::new(); sha256 = Sha256::new();
            }
            response.content_length().unwrap_or(0)
        };
        if total > options.max_bytes { return Err(oversized(options.max_bytes)) }
        validator = response.headers().get(ETAG).and_then(|h| h.to_str().ok()).filter(|v| !v.starts_with("W/")).map(str::to_owned);
        emit(options, format!("开始{}：总量 {}，已接收 {:.2} MB；仅限制无数据等待，不限制下载总时长", if resume && status == reqwest::StatusCode::PARTIAL_CONTENT { "续传" } else { "下载" }, if total > 0 { format!("{:.2} MB", total as f64 / 1048576.0) } else { "未知".into() }, offset as f64 / 1048576.0));
        if let Some(cb) = progress { cb(offset, total) }
        let mut stream = response.bytes_stream();
        let mut failed = false;
        loop {
            if cancelled(options) { return Err(error(url, "下载已取消")) }
            let chunk = match tokio::select! {
                _ = &mut interrupt => return Err(error(url, "下载已取消")),
                result = tokio::time::timeout(policy.idle, stream.next()) => result,
            } {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(None) => break,
                Ok(Some(Err(e))) => { last_error = format!("下载连接中断：{e}"); failed = true; break },
                Err(_) => { last_error = format!("连续 {} 秒未收到下载数据", policy.idle.as_secs()); failed = true; break },
            };
            let next = offset.checked_add(chunk.len() as u64).ok_or_else(|| oversized(options.max_bytes))?;
            if next > options.max_bytes { return Err(oversized(options.max_bytes)) }
            file.write_all(&chunk).await?;
            sha1.update(&chunk); sha256.update(&chunk); offset = next;
            if let Some(cb) = progress { cb(offset, total) }
        }
        file.flush().await?;
        if failed { continue }
        if total > 0 && offset != total { last_error = format!("下载不完整：收到 {} / {}", crate::foundation_cache::format_bytes(offset), crate::foundation_cache::format_bytes(total)); continue }
        if offset == 0 { return Err(error(url, "服务器返回空文件")) }
        complete = true; break;
    }
    if !complete { return Err(error(url, format!("下载失败，已重试 {} 次；已接收 {:.2} MB。最后原因：{last_error}", policy.retries, offset as f64 / 1048576.0))) }
    file.sync_all().await?;
    drop(file);
    if expected.is_some() { emit(options, format!("下载完成（{:.2} MB），开始完整文件哈希校验", offset as f64 / 1048576.0)); }
    if let Some((algo, hash)) = expected {
        let actual = if algo.eq_ignore_ascii_case("sha1") { format!("{:x}", sha1.finalize()) } else { format!("{:x}", sha256.finalize()) };
        if !actual.eq_ignore_ascii_case(hash) {
            let _ = tokio::fs::remove_file(temp).await;
            return Err(FetcherError::ChecksumMismatch { expected: hash.into(), actual });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::{Body, Bytes}, http::HeaderMap, response::Response, routing::get, Router};
    use std::sync::{atomic::{AtomicUsize, AtomicBool, Ordering}, Mutex};

    async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, server)
    }
    fn hash(bytes: &[u8]) -> String { format!("{:x}", sha1::Sha1::digest(bytes)) }
    fn policy() -> TransferPolicy { TransferPolicy { idle: Duration::from_secs(2), retries: 1 } }

    #[tokio::test]
    async fn fabric_http_reason_is_bounded_and_preserved() {
        for (body, expected) in [("full installer".into(), "full installer"), ("x".repeat(1025), "")] {
            let (url, server) = serve(Router::new().route("/", get(move || async move {
                (axum::http::StatusCode::BAD_REQUEST, body)
            }))).await;
            let tmp = tempfile::tempdir().unwrap();
            let error = transfer(&reqwest::Client::new(), &url, &tmp.path().join("jar"), None, None,
                &Default::default(), policy(), "fixture").await.unwrap_err();
            assert!(matches!(error, FetcherError::HttpStatusError { status: 400, body, .. } if body == expected));
            server.abort();
        }
    }

    fn parsed(url: &str) -> reqwest::Url { reqwest::Url::parse(url).unwrap() }

    #[test]
    fn official_redirect_allows_only_provider_specific_https_hops() {
        let cf = OfficialArtifactOrigin::CurseForge;
        let mr = OfficialArtifactOrigin::Modrinth;
        let edge = parsed("https://edge.forgecdn.net/files/8211/462/fabulously-optimized-5.13.0.zip");
        let mediafilez = parsed("https://mediafilez.forgecdn.net/files/8211/462/fabulously-optimized-5.13.0.zip");
        assert!(validate_official_hop(cf, &mediafilez, std::slice::from_ref(&edge)).is_ok());
        for host in cf.hosts() {
            let next = parsed(&format!("https://{host}:443/next"));
            assert!(validate_official_hop(cf, &next, std::slice::from_ref(&edge)).is_ok());
            assert!(validate_official_url(mr, &next).is_err());
        }
        let cdn = parsed("https://cdn.modrinth.com/a");
        assert!(validate_official_hop(mr, &cdn.join("/b").unwrap(), std::slice::from_ref(&cdn)).is_ok());
        assert!(validate_official_hop(cf, &cdn, &[edge]).is_err());
        assert!(validate_official_hop(mr, &mediafilez, &[cdn]).is_err());
    }

    #[test]
    fn official_redirect_rejects_cross_host_downgrade_userinfo_ports_and_ip_literals() {
        let cf = OfficialArtifactOrigin::CurseForge;
        let previous = [parsed("https://edge.forgecdn.net/original")];
        for url in [
            "https://evil.example/file", "https://cdn.modrinth.com/file",
            "https://mediafilez.forgecdn.net.evil.example/file", "https://evil.mediafilez.forgecdn.net/file",
            "https://mediafilez.forgecdn.net./file", "https://forgecdn.net/file",
            "http://mediafilez.forgecdn.net/file", "ftp://mediafilez.forgecdn.net/file",
            "https://user@mediafilez.forgecdn.net/file", "https://user:pass@mediafilez.forgecdn.net/file",
            "https://:pass@mediafilez.forgecdn.net/file", "https://mediafilez.forgecdn.net@evil.example/file",
            "https://mediafilez.forgecdn.net:80/file", "https://mediafilez.forgecdn.net:444/file",
            "https://mediafilez.forgecdn.net:0/file", "https://127.0.0.1/file", "https://2130706433/file",
            "https://10.0.0.1/file", "https://169.254.169.254/file", "https://1.1.1.1/file",
            "https://[::1]/file", "https://[::ffff:127.0.0.1]/file", "https://[2606:4700::1111]/file",
        ] {
            let target = parsed(url);
            assert!(validate_official_url(cf, &target).is_err(), "initial URL accepted: {url}");
            assert!(validate_official_hop(cf, &target, &previous).is_err(), "redirect accepted: {url}");
        }
        let valid = parsed("https://mediafilez.forgecdn.net/file");
        assert!(validate_official_hop(cf, &valid, &[parsed("https://evil.example/start")]).is_err());
    }

    #[test]
    fn official_redirect_rejects_loops_and_has_a_hard_hop_limit() {
        let origin = OfficialArtifactOrigin::CurseForge;
        let previous = vec![parsed("https://edge.forgecdn.net/a"), parsed("https://mediafilez.forgecdn.net/a")];
        for target in [&previous[0], &previous[1], &parsed("https://edge.forgecdn.net/a#different-fragment")] {
            assert_eq!(validate_official_hop(origin, target, &previous), Err("official artifact redirect loop"));
        }
        let mut chain = Vec::new();
        for i in 0..MAX_OFFICIAL_REDIRECTS {
            chain.push(parsed(&format!("https://edge.forgecdn.net/{i}")));
        }
        let next = parsed("https://mediafilez.forgecdn.net/final");
        assert!(validate_official_hop(origin, &next, &chain).is_ok());
        chain.push(parsed("https://media.forgecdn.net/another"));
        assert_eq!(validate_official_hop(origin, &next, &chain), Err("official artifact redirect limit exceeded"));
    }

    #[test]
    fn official_dns_rejects_private_special_and_mixed_answers() {
        for ip in [
            "0.0.0.0", "10.1.2.3", "100.64.0.1", "100.127.255.255", "127.0.0.1", "169.254.169.254",
            "172.16.0.1", "172.31.255.255", "192.168.1.1", "192.0.0.1", "192.0.2.1", "192.88.99.1",
            "198.18.0.1", "198.19.0.1", "198.51.100.1", "203.0.113.1", "224.0.0.1", "240.0.0.1", "255.255.255.255",
            "::", "::1", "::ffff:8.8.8.8", "64:ff9b::a00:1", "100::1", "fc00::1", "fd00::1", "fe80::1", "ff02::1",
            "2001::1", "2001:20::1", "2001:db8::1", "2002:7f00:1::1", "3fff::1",
        ] {
            let ip = ip.parse().unwrap();
            assert!(!public_artifact_ip(ip), "accepted {ip}");
            assert!(checked_artifact_addresses(vec![std::net::SocketAddr::new(ip, 443)]).is_err());
            assert!(checked_artifact_addresses(vec!["1.1.1.1:443".parse().unwrap(), std::net::SocketAddr::new(ip, 443)]).is_err());
        }
        assert!(checked_artifact_addresses(Vec::new()).is_err());
        let public = vec!["1.1.1.1:443".parse().unwrap(), "[2606:4700::1111]:443".parse().unwrap()];
        assert_eq!(checked_artifact_addresses(public.clone()).unwrap().collect::<Vec<_>>(), public);
    }

    #[tokio::test]
    async fn official_dns_refuses_unknown_names_without_lookup() {
        use reqwest::dns::Resolve;
        let dns = OfficialArtifactDns(OfficialArtifactOrigin::Modrinth);
        assert!(dns.resolve("localhost".parse().unwrap()).await.is_err());
        assert!(dns.resolve("edge.forgecdn.net".parse().unwrap()).await.is_err());
    }

    #[tokio::test]
    async fn default_import_redirects_remain_compatible() {
        let app = Router::new().route("/redirect", get(|| async { axum::response::Redirect::temporary("/target") }))
            .route("/target", get(|| async { "artifact" }));
        let (base, server) = serve(app).await;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("mod.jar");
        let fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), None);
        fetcher.fetch_artifact_with_options(&format!("{base}/redirect"), Some(("sha1", &hash(b"artifact"))), "mod.jar", &dest, None,
            ArtifactDownloadOptions::default()).await.unwrap();
        assert_eq!(tokio::fs::read(dest).await.unwrap(), b"artifact");
        server.abort();
    }

    #[tokio::test]
    async fn explicit_reject_redirects_overrides_official_policy() {
        let calls = Arc::new(AtomicUsize::new(0));
        let reached = calls.clone();
        let app = Router::new().route("/redirect", get(|| async { axum::response::Redirect::temporary("/target") }))
            .route("/target", get(move || { let reached = reached.clone(); async move { reached.fetch_add(1, Ordering::SeqCst); "artifact" } }));
        let (base, server) = serve(app).await;
        // Exercise the exact production policy constructor; the local transport is
        // deliberately not the official HTTPS/DNS client (no local allowlist bypass).
        let options = ArtifactDownloadOptions { reject_redirects: true, official_origin: Some(OfficialArtifactOrigin::CurseForge), ..Default::default() };
        let client = reqwest::Client::builder().redirect(artifact_redirect_policy(&options)).build().unwrap();
        let response = client.get(format!("{base}/redirect")).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn official_initial_url_is_checked_before_creating_a_file() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("absent/mod.jar");
        let fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), None);
        let result = fetcher.fetch_artifact_with_options("http://127.0.0.1:1/never-connect", None, "mod.jar", &dest, None,
            ArtifactDownloadOptions { official_origin: Some(OfficialArtifactOrigin::CurseForge), ..Default::default() }).await;
        assert!(result.unwrap_err().to_string().contains("official HTTPS/443"));
        assert!(!dest.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn allowlisted_acquisition_does_not_follow_redirects() {
        let calls = Arc::new(AtomicUsize::new(0));
        let reached = calls.clone();
        let app = Router::new()
            .route("/redirect", get(|| async { axum::response::Redirect::temporary("/target") }))
            .route("/target", get(move || {
                let reached = reached.clone();
                async move { reached.fetch_add(1, Ordering::SeqCst); "artifact" }
            }));
        let (base, server) = serve(app).await;
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("mod.jar");
        let fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), None);
        let result = fetcher.fetch_artifact_with_options(
            &format!("{base}/redirect"), Some(("sha1", &hash(b"artifact"))), "mod.jar", &dest, None,
            ArtifactDownloadOptions { max_bytes: 32, reject_redirects: true, ..Default::default() },
        ).await;
        assert!(matches!(result, Err(FetcherError::HttpStatusError { status: 307, .. })));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "unvalidated redirect target must not be contacted");
        assert!(!dest.exists());
        server.abort();
    }

    #[tokio::test]
    async fn active_slow_download_does_not_inherit_api_whole_request_deadline() {
        let (base, server) = serve(Router::new().route("/slow", get(|| async {
            let stream = futures_util::stream::unfold(0u8, |i| async move {
                if i >= 5 { return None }
                tokio::time::sleep(Duration::from_millis(40)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from_static(b"data")), i + 1))
            });
            Body::from_stream(stream)
        }))).await;
        let temp = tempfile::tempdir().unwrap();
        let mut fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), None);
        fetcher.client = reqwest::Client::builder().timeout(Duration::from_millis(20)).build().unwrap();
        let expected = hash(b"datadatadatadatadata");
        let dest = temp.path().join("pack.zip");
        fetcher.fetch_artifact_with_options(&format!("{base}/slow"), Some(("sha1", &expected)), "pack.zip", &dest, None,
            ArtifactDownloadOptions { max_bytes: 20, ..Default::default() }).await.unwrap();
        assert_eq!(tokio::fs::read(&dest).await.unwrap(), b"datadatadatadatadata");
        assert!(!dest.with_extension("download.tmp").exists());
        server.abort();
    }

    #[tokio::test]
    async fn interrupted_response_resumes_exact_range_or_safely_restarts_when_ignored() {
        for accepts_range in [true, false] {
            let calls = Arc::new(AtomicUsize::new(0));
            let received = calls.clone();
            let (base, server) = serve(Router::new().route("/file", get(move |headers: HeaderMap| {
                let attempt = received.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        let stream = futures_util::stream::unfold(0, |i| async move {
                            match i {
                                0 => Some((Ok::<_, std::io::Error>(Bytes::from_static(b"abcd")), 1)),
                                1 => { tokio::time::sleep(Duration::from_millis(40)).await; Some((Err(std::io::Error::other("cut connection")), 2)) },
                                _ => None,
                            }
                        });
                        return Response::builder().header(ETAG, "\"fixture\"").body(Body::from_stream(stream)).unwrap();
                    }
                    assert_eq!(headers.get(RANGE).unwrap(), "bytes=4-");
                    if accepts_range {
                        Response::builder().status(206).header(CONTENT_RANGE, "bytes 4-7/8").body(Body::from("efgh")).unwrap()
                    } else { Response::builder().body(Body::from("abcdefgh")).unwrap() }
                }
            }))).await;
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("transfer.tmp");
            let expected = hash(b"abcdefgh");
            let logs = Arc::new(Mutex::new(Vec::new()));
            let saved = logs.clone();
            let options = ArtifactDownloadOptions { max_bytes: 8, log: Some(Arc::new(move |m| saved.lock().unwrap().push(m))), ..Default::default() };
            let samples = Mutex::new(Vec::new());
            let report = |offset, total| samples.lock().unwrap().push((offset, total));
            transfer(&reqwest::Client::new(), &format!("{base}/file"), &path, Some(("sha1", &expected)), Some(&report), &options, policy(), "test").await.unwrap();
            let samples = samples.into_inner().unwrap();
            assert_eq!(samples.first(), Some(&(0, 0)), "chunked total must be unknown");
            let prefix = samples.iter().position(|s| *s == (4, 0)).unwrap();
            assert_eq!(samples[prefix+1], (if accepts_range { 4 } else { 0 }, 8));
            assert_eq!(samples.last(), Some(&(8, 8)), "do not double count retransmitted bytes");
            assert_eq!(tokio::fs::read(path).await.unwrap(), b"abcdefgh");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(logs.lock().unwrap().iter().any(|m| m.contains("自动重试 1/1")));
            server.abort();
        }
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_stalled_body_before_idle_timeout() {
        let (base, server) = serve(Router::new().route("/idle", get(|| async {
            Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>())
        }))).await;
        let temp = tempfile::tempdir().unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let options = ArtifactDownloadOptions { cancelled: Some(Arc::new(move || flag.load(Ordering::SeqCst))), ..Default::default() };
        let headers = tokio::sync::Notify::new();
        let callback = |_: u64, _: u64| headers.notify_one();
        let url = format!("{base}/idle");
        let path = temp.path().join("stalled.tmp");
        let client = reqwest::Client::new();
        let download = transfer(&client, &url, &path, None, Some(&callback), &options,
            TransferPolicy { idle: Duration::from_secs(60), retries: 2 }, "test");
        let signal = async {
            headers.notified().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancelled.store(true, Ordering::SeqCst);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(download, signal) }).await.unwrap();
        let error = result.unwrap_err();
        assert!(error.to_string().contains("取消"));
        server.abort();
    }

    #[tokio::test]
    async fn idle_timeout_has_a_specific_reason_and_bounded_retries() {
        let (base, server) = serve(Router::new().route("/idle", get(|| async {
            Body::from_stream(futures_util::stream::once(async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok::<_, std::io::Error>(Bytes::from_static(b"late"))
            }))
        }))).await;
        let temp = tempfile::tempdir().unwrap();
        let err = transfer(&reqwest::Client::new(), &format!("{base}/idle"), &temp.path().join("file.tmp"), None, None,
            &ArtifactDownloadOptions::default(), TransferPolicy { idle: Duration::from_millis(50), retries: 0 }, "test").await.unwrap_err();
        assert!(err.to_string().contains("未收到下载数据"));
        assert!(err.to_string().contains("已重试 0 次"));
        server.abort();
    }

    #[tokio::test]
    async fn headers_chunked_bodies_and_cache_hits_all_obey_size_limit() {
        let (base, server) = serve(Router::new()
            .route("/length", get(|| async { "abcdefgh" }))
            .route("/chunked", get(|| async { Body::from_stream(futures_util::stream::iter([
                Ok::<_, std::io::Error>(Bytes::from_static(b"abcd")), Ok(Bytes::from_static(b"efgh")),
            ])) }))).await;
        let temp = tempfile::tempdir().unwrap();
        for endpoint in ["length", "chunked"] {
            let path = temp.path().join(endpoint);
            let err = transfer(&reqwest::Client::new(), &format!("{base}/{endpoint}"), &path, None, None,
                &ArtifactDownloadOptions { max_bytes: 6, ..Default::default() }, policy(), "test").await.unwrap_err();
            assert!(err.to_string().contains("上限"));
            assert!(tokio::fs::metadata(path).await.unwrap().len() <= 6);
        }
        let cache = Arc::new(DiskCasArtifactCache::new(temp.path().join("cas")));
        let source = temp.path().join("cached.tmp");
        tokio::fs::write(&source, b"abcdefgh").await.unwrap();
        let expected = hash(b"abcdefgh");
        cache.put(&format!("sha1:{expected}"), &source, "pack.zip").await.unwrap();
        let fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), Some(cache));
        let dest = temp.path().join("delivery.zip");
        let err = fetcher.fetch_artifact_with_options("http://127.0.0.1:1/unreachable", Some(("sha1", &expected)), "pack.zip", &dest, None,
            ArtifactDownloadOptions { max_bytes: 6, ..Default::default() }).await.unwrap_err();
        assert!(err.to_string().contains("上限"));
        assert!(!dest.exists());
        server.abort();
    }

    #[tokio::test]
    async fn size_config_cache_quota_bypasses_admission_and_tracks_live_changes() {
        use crate::config::{ConfigValue, InMemoryConfigStore};
        let temp = tempfile::tempdir().unwrap();
        let cas = temp.path().join("cas");
        let artifacts = cas.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        std::fs::File::create(artifacts.join("old.bin")).unwrap().set_len(1 << 30).unwrap();
        let cache = Arc::new(DiskCasArtifactCache::new(cas));
        let store = Arc::new(InMemoryConfigStore::new());
        crate::api_ops::register_default_schemas(store.as_ref()).await;
        let fetcher = UnifiedArtifactFetcher::new(store.clone(), Some(cache.clone()));
        let (base, server) = serve(Router::new().route("/file", get(|| async { "artifact" }))).await;
        let expected = hash(b"artifact");
        let key = format!("sha1:{expected}");
        let dest = temp.path().join("result.zip");
        for limit in [1, 2] {
            store.set("fetcher", "cache_max_size_gb", ConfigValue::Integer(limit)).await.unwrap();
            fetcher.fetch_artifact_with_options(&format!("{base}/file"), Some(("sha1", &expected)),
                "result.zip", &dest, None, ArtifactDownloadOptions::default()).await.unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), b"artifact");
            assert_eq!(cache.get(&key).await.unwrap().is_some(), limit == 2);
        }
        server.abort();
    }

    #[tokio::test]
    async fn checksum_failure_and_cancel_never_deliver_a_file() {
        let (base, server) = serve(Router::new().route("/file", get(|| async { "abcdefgh" }))).await;
        let temp = tempfile::tempdir().unwrap();
        let fetcher = UnifiedArtifactFetcher::new(Arc::new(crate::config::InMemoryConfigStore::new()), None);
        let dest = temp.path().join("result.zip");
        let err = fetcher.fetch_artifact_with_options(&format!("{base}/file"), Some(("sha1", &hash(b"incorrect"))), "result.zip", &dest, None, ArtifactDownloadOptions::default()).await.unwrap_err();
        assert!(matches!(err, FetcherError::ChecksumMismatch { .. }));
        assert!(!dest.exists());
        let cancelled = Arc::new(AtomicBool::new(false));
        let trigger = cancelled.clone();
        let options = ArtifactDownloadOptions { cancelled: Some(Arc::new(move || cancelled.load(Ordering::SeqCst))), ..Default::default() };
        let err = fetcher.fetch_artifact_with_options(&format!("{base}/file"), None, "result.zip", &dest,
            Some(Box::new(move |current, _| { if current > 0 { trigger.store(true, Ordering::SeqCst) } })), options).await.unwrap_err();
        assert!(err.to_string().contains("取消"));
        assert!(!dest.exists());
        server.abort();
    }

    #[test]
    fn resumed_ranges_cannot_change_offsets_or_claim_invalid_lengths() {
        assert_eq!(range_total("bytes 4-7/8", 4), Some(8));
        assert_eq!(range_total("bytes 0-7/8", 4), None);
        assert_eq!(range_total("bytes 4-9/8", 4), None);
        assert_eq!(range_total("bytes 4-7/*", 4), None);
    }
}
