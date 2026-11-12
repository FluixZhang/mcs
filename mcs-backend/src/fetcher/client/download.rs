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

impl UnifiedArtifactFetcher {
    pub(super) async fn download_artifact(
        &self, url: &str, expected_hash: Option<(&str, &str)>, name: &str, dest: &Path,
        progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>, options: ArtifactDownloadOptions,
    ) -> Result<PathBuf, FetcherError> {
        if cancelled(&options) { return Err(error(url, "下载已取消")) }
        if let Some((algo, _)) = expected_hash {
            if !matches!(algo.to_ascii_lowercase().as_str(), "sha1" | "sha256") {
                return Err(FetcherError::CacheError(format!("Unsupported hash algorithm: {algo}")));
            }
        }
        let strategy = self.get_delivery_strategy().await;
        if let (Some((algo, hash)), Some(cache)) = (expected_hash, &self.cache_store) {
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
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::limited(5)).build()?;
        let user_agent = self.get_config_str("user_agent", defaults::USER_AGENT).await;
        transfer(&client, url, &temp, expected_hash, progress.as_deref(), &options, policy, &user_agent).await?;
        if cancelled(&options) { return Err(error(url, "下载已取消")) }
        emit(&options, if expected_hash.is_some() { format!("完整文件校验通过：{name}，提交缓存并交付分析") }
            else { format!("文件完整接收：{name}（平台未提供校验哈希），继续格式检查") });
        if let (Some((algo, hash)), Some(cache)) = (expected_hash, &self.cache_store) {
            let key = format!("{}:{}", algo.to_lowercase(), hash.to_lowercase());
            let path = cache.put(&key, &temp, name).await?;
            DiskCasArtifactCache::deliver_file(&path, dest, strategy).await?;
        } else { tokio::fs::rename(&temp, dest).await? }
        Ok(dest.to_path_buf())
    }
}

async fn transfer(
    client: &reqwest::Client, url: &str, temp: &Path, expected: Option<(&str, &str)>,
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>, options: &ArtifactDownloadOptions,
    policy: TransferPolicy, user_agent: &str,
) -> Result<(), FetcherError> {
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
            tokio::time::sleep(Duration::from_millis(200 * attempt as u64)).await;
        }
        // No-hash responses may resume only with a server-provided validator.
        let resume = offset > 0 && (expected.is_some() || validator.is_some());
        let mut request = client.get(url).header("User-Agent", user_agent).header(ACCEPT_ENCODING, "identity");
        if resume {
            request = request.header(RANGE, format!("bytes={offset}-"));
            if let Some(etag) = &validator { request = request.header(IF_RANGE, etag) }
        }
        let response = match tokio::time::timeout(policy.idle, request.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => { last_error = format!("连接中断：{e}"); continue }
            Err(_) => { last_error = format!("连续 {} 秒未收到响应头", policy.idle.as_secs()); continue }
        };
        let status = response.status();
        if !status.is_success() {
            if status.as_u16() == 429 || status.as_u16() == 408 || status.is_server_error() {
                last_error = format!("服务器暂时返回 HTTP {status}"); continue
            }
            return Err(FetcherError::HttpStatusError { url: url.into(), status: status.as_u16(), body: String::new() });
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
            let chunk = match tokio::time::timeout(policy.idle, stream.next()).await {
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
        if total > 0 && offset != total { last_error = format!("下载不完整：收到 {offset} / {total} 字节"); continue }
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
            transfer(&reqwest::Client::new(), &format!("{base}/file"), &path, Some(("sha1", &expected)), None, &options, policy(), "test").await.unwrap();
            assert_eq!(tokio::fs::read(path).await.unwrap(), b"abcdefgh");
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(logs.lock().unwrap().iter().any(|m| m.contains("自动重试 1/1")));
            server.abort();
        }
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
