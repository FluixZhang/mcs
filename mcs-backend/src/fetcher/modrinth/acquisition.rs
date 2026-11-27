//! Exact-file acquisition: bounded metadata, inactivity-only transfers, retry/Range.
#[cfg(test)]
mod tests;
use super::*;
use futures_util::StreamExt;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) struct Policy {
    pub metadata_timeout: Duration,
    pub idle: Duration,
    pub retries: usize,
    pub backoff: Duration,
    pub retry_after_cap: Duration,
}
impl Default for Policy {
    fn default() -> Self { Self { metadata_timeout: Duration::from_secs(30), idle: Duration::from_secs(120), retries: 3, backoff: Duration::from_millis(300), retry_after_cap: Duration::from_secs(60) } }
}
fn emit(log: &Option<AcquisitionProgress>, message: String) { if let Some(log) = log { log(message) } }
fn failure(stage: &str, message: impl Into<String>) -> FetcherError { FetcherError::HttpError { url: format!("modrinth.{stage}"), message: message.into() } }
fn reason(error: reqwest::Error) -> String {
    if error.is_timeout() { "网络等待超时".into() } else if error.is_connect() { "连接失败".into() } else { error.without_url().to_string() }
}
fn transient(status: reqwest::StatusCode) -> bool { matches!(status.as_u16(), 408 | 429) || status.is_server_error() }
fn retry_after(response: &reqwest::Response, policy: Policy) -> Option<Duration> {
    let value = response.headers().get("retry-after").or_else(|| response.headers().get("x-ratelimit-reset"))?.to_str().ok()?;
    let delay = value.parse::<u64>().ok().map(Duration::from_secs).or_else(|| httpdate::parse_http_date(value).ok().map(|time| time.duration_since(std::time::SystemTime::now()).unwrap_or_default()))?;
    Some(delay.min(policy.retry_after_cap))
}
async fn wait(stage: &str, attempt: usize, last: &str, delay: Option<Duration>, policy: Policy, log: &Option<AcquisitionProgress>) {
    if attempt == 0 { return }
    let delay = delay.unwrap_or(policy.backoff.saturating_mul(attempt as u32));
    emit(log, format!("{stage}暂时中断：{last}；{}ms 后重试 {attempt}/{}", delay.as_millis(), policy.retries));
    tokio::time::sleep(delay).await;
}
async fn bounded_body(response: reqwest::Response, limit: u64) -> Result<Vec<u8>, FetcherError> {
    if response.content_length().is_some_and(|len| len > limit) { return Err(FetcherError::CacheError("Modrinth 元数据响应超过上限".into())) }
    let mut bytes = Vec::new(); let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| failure("metadata", reason(e)))?;
        if bytes.len() as u64 + chunk.len() as u64 > limit { return Err(FetcherError::CacheError("Modrinth 元数据实际字节超过上限".into())) }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) async fn metadata(client: &reqwest::Client, url: &str, user_agent: &str, limit: u64, policy: Policy, log: &Option<AcquisitionProgress>) -> Result<Option<serde_json::Value>, FetcherError> {
    let mut last = String::new(); let mut delay = None;
    for attempt in 0..=policy.retries.min(8) {
        wait("Modrinth 查询", attempt, &last, delay.take(), policy, log).await;
        let response = match tokio::time::timeout(policy.metadata_timeout, client.get(url).header("User-Agent", user_agent).send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => { last = reason(error); continue },
            Err(_) => { last = "查询响应超时".into(); continue },
        };
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND { return Ok(None) }
        if transient(status) { delay = retry_after(&response, policy); last = format!("HTTP {}", status.as_u16()); continue }
        if !status.is_success() { return Err(FetcherError::HttpStatusError { url: "modrinth.metadata".into(), status: status.as_u16(), body: String::new() }) }
        let body = match tokio::time::timeout(policy.metadata_timeout, bounded_body(response, limit)).await {
            Ok(Ok(body)) => body,
            Ok(Err(error @ FetcherError::CacheError(_))) => return Err(error),
            Ok(Err(error)) => { last = error.to_string(); continue },
            Err(_) => { last = "元数据读取超时".into(); continue },
        };
        match serde_json::from_slice(&body) {
            Ok(value) => return Ok(Some(value)),
            Err(error) => last = format!("元数据响应格式异常：{error}"),
        }
    }
    Err(failure("metadata", format!("查询失败，已自动重试 {} 次：{last}", policy.retries.min(8))))
}
fn range_matches(value: &str, offset: u64, expected: u64) -> bool {
    let Some((range, total)) = value.strip_prefix("bytes ").and_then(|v| v.split_once('/')) else { return false };
    let Some((start, end)) = range.split_once('-') else { return false };
    match (start.parse::<u64>(), end.parse::<u64>(), total.parse::<u64>()) {
        (Ok(start), Ok(end), Ok(total)) => start == offset && end >= start && end < total && total == expected, _ => false,
    }
}
pub(super) async fn download(client: &reqwest::Client, url: &str, user_agent: &str, sha1: &str, expected: u64, policy: Policy, log: &Option<AcquisitionProgress>) -> Result<Vec<u8>, FetcherError> {
    let mut bytes = Vec::new(); let mut validator = None; let mut last = String::new(); let mut delay = None;
    let mut last_progress = std::time::Instant::now();
    for attempt in 0..=policy.retries.min(8) {
        wait("Modrinth 下载", attempt, &last, delay.take(), policy, log).await;
        let offset = bytes.len() as u64;
        let mut request = client.get(url).header("User-Agent", user_agent).header(ACCEPT_ENCODING, "identity");
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
            if let Some(value) = &validator { request = request.header(IF_RANGE, value); }
        }
        let response = match tokio::time::timeout(policy.idle, request.send()).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => { last = reason(error); continue },
            Err(_) => { last = "等待下载响应超时".into(); continue },
        };
        let status = response.status();
        if transient(status) { delay = retry_after(&response, policy); last = format!("HTTP {}", status.as_u16()); continue }
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 { bytes.clear(); validator = None; last = "服务器拒绝续传，改为重新下载".into(); continue }
        if !status.is_success() { return Err(FetcherError::HttpStatusError { url: "modrinth.download".into(), status: status.as_u16(), body: String::new() }) }
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            if !response.headers().get(CONTENT_RANGE).and_then(|h| h.to_str().ok()).is_some_and(|value| range_matches(value, offset, expected)) {
                return Err(failure("download", "续传范围与原文件不匹配，拒绝拼接"));
            }
        } else if offset > 0 {
            bytes.clear(); emit(log, "服务器未接受续传，重新下载；不会混合旧字节".into());
        }
        if response.content_length().is_some_and(|len| len > expected.saturating_sub(bytes.len() as u64)) { return Err(FetcherError::CacheError("Modrinth 下载声明的字节超过原文件大小".into())) }
        validator = response.headers().get(ETAG).and_then(|h| h.to_str().ok()).filter(|v| !v.starts_with("W/")).map(str::to_owned);
        let mut stream = response.bytes_stream(); let mut interrupted = false;
        let mut last_data = tokio::time::Instant::now();
        loop {
            let chunk = match tokio::time::timeout_at(last_data + policy.idle, stream.next()).await {
                Ok(Some(Ok(chunk))) => chunk,
                Ok(None) => break,
                Ok(Some(Err(error))) => { last = reason(error); interrupted = true; break },
                Err(_) => { last = format!("连续 {} 秒未收到下载数据", policy.idle.as_secs()); interrupted = true; break },
            };
            if chunk.is_empty() { continue }
            last_data = tokio::time::Instant::now();
            if bytes.len() as u64 + chunk.len() as u64 > expected { return Err(FetcherError::CacheError("Modrinth 下载实际字节超过原文件大小".into())) }
            bytes.extend_from_slice(&chunk);
            if last_progress.elapsed() >= Duration::from_secs(5) {
                emit(log, format!("下载进度：{} / {}", crate::foundation_cache::format_bytes(bytes.len() as u64), crate::foundation_cache::format_bytes(expected))); last_progress = std::time::Instant::now();
            }
        }
        if interrupted { if bytes.len() as u64 == expected { bytes.clear(); } continue }
        if bytes.len() as u64 != expected { last = format!("连接提前结束，收到 {} / {}", crate::foundation_cache::format_bytes(bytes.len() as u64), crate::foundation_cache::format_bytes(expected)); continue }
        verify_exact_bytes(&bytes, sha1, expected)?;
        emit(log, format!("下载完成，SHA-1 与大小校验通过（{}）", crate::foundation_cache::format_bytes(expected)));
        return Ok(bytes);
    }
    Err(failure("download", format!("下载失败，已自动重试 {} 次；收到 {} / {}：{last}", policy.retries.min(8), crate::foundation_cache::format_bytes(bytes.len() as u64), crate::foundation_cache::format_bytes(expected))))
}
