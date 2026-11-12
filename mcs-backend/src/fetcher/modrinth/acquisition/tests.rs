use super::*;
use axum::{body::Body, http::{Response, StatusCode}, routing::get, Router};
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
fn policy() -> Policy { Policy { metadata_timeout: Duration::from_secs(1), idle: Duration::from_secs(1), retries: 2, backoff: Duration::from_millis(1), retry_after_cap: Duration::from_millis(20) } }
fn hash(bytes: &[u8]) -> String { use sha1::{Digest, Sha1}; format!("{:x}", Sha1::digest(bytes)) }
async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(); let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); }); (url, task)
}
async fn raw(responses: Vec<&'static str>) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(); let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new())); let copy = requests.clone();
    let task = tokio::spawn(async move {
        for response in responses {
            let (mut socket, _) = listener.accept().await.unwrap(); let mut request = Vec::new(); let mut buffer = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buffer).await.unwrap(); if n == 0 { break } request.extend_from_slice(&buffer[..n]); assert!(request.len() < 8192);
            }
            copy.lock().unwrap().push(String::from_utf8_lossy(&request).to_ascii_lowercase());
            socket.write_all(response.as_bytes()).await.unwrap(); socket.shutdown().await.unwrap();
        }
    }); (url, requests, task)
}
#[tokio::test]
async fn metadata_retries_429_and_503_with_numeric_and_http_date_retry_after() {
    let calls = Arc::new(AtomicUsize::new(0)); let copy = calls.clone();
    let (url, server) = serve(Router::new().route("/", get(move || { let calls = copy.clone(); async move {
        match calls.fetch_add(1, Ordering::SeqCst) {
            0 => Response::builder().status(429).header("retry-after", "1").body(Body::empty()).unwrap(),
            1 => Response::builder().status(503).header("retry-after", httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(30))).body(Body::empty()).unwrap(),
            _ => Response::builder().body(Body::from(r#"{"id":"version"}"#)).unwrap(),
        }
    } }))).await;
    let start = std::time::Instant::now();
    let value = metadata(&reqwest::Client::new(), &url, "test", 1024, policy(), &None).await.unwrap().unwrap();
    assert_eq!(value["id"], "version"); assert_eq!(calls.load(Ordering::SeqCst), 3); assert!(start.elapsed() >= Duration::from_millis(35)); server.abort();
}
#[tokio::test]
async fn metadata_missing_hash_is_terminal_and_oversized_metadata_is_rejected() {
    let calls = Arc::new(AtomicUsize::new(0)); let copy = calls.clone();
    let (url, server) = serve(Router::new().route("/missing", get(move || { copy.fetch_add(1, Ordering::SeqCst); async { StatusCode::NOT_FOUND } }))
        .route("/large", get(|| async { "x".repeat(100) }))).await;
    assert!(metadata(&reqwest::Client::new(), &format!("{url}/missing"), "test", 1024, policy(), &None).await.unwrap().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(metadata(&reqwest::Client::new(), &format!("{url}/large"), "test", 4, policy(), &None).await, Err(FetcherError::CacheError(_)))); server.abort();
}
#[tokio::test]
async fn malformed_temporary_metadata_is_retried_without_fabricating_a_file() {
    let calls = Arc::new(AtomicUsize::new(0)); let copy = calls.clone();
    let (url, server) = serve(Router::new().route("/", get(move || { let first = copy.fetch_add(1, Ordering::SeqCst) == 0; async move { if first { "not-json" } else { r#"{"files":[]}"# } } }))).await;
    assert_eq!(metadata(&reqwest::Client::new(), &url, "test", 1024, policy(), &None).await.unwrap().unwrap()["files"], serde_json::json!([]));
    assert_eq!(calls.load(Ordering::SeqCst), 2); server.abort();
}
#[tokio::test]
async fn disconnected_transfer_resumes_exact_range_and_verifies_full_hash() {
    let (url, requests, server) = raw(vec!["HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcd", "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 4-7/8\r\nConnection: close\r\n\r\nefgh"]).await;
    let bytes = download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, policy(), &None).await.unwrap();
    assert_eq!(bytes, b"abcdefgh"); assert!(requests.lock().unwrap()[1].contains("range: bytes=4-")); server.await.unwrap();
}
#[tokio::test]
async fn ignored_range_restarts_without_mixing_old_and_new_bytes() {
    let (url, requests, server) = raw(vec!["HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcd", "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcdefgh"]).await;
    assert_eq!(download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, policy(), &None).await.unwrap(), b"abcdefgh");
    assert!(requests.lock().unwrap()[1].contains("range: bytes=4-")); server.await.unwrap();
}
#[tokio::test]
async fn wrong_ranges_and_wrong_hashes_are_not_accepted() {
    let (url, _, server) = raw(vec!["HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcd", "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/8\r\nConnection: close\r\n\r\nefgh"]).await;
    let error = download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, policy(), &None).await.unwrap_err();
    assert!(error.to_string().contains("范围")); server.await.unwrap();
    let (url, _, server) = raw(vec!["HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nwrongxxx"]).await;
    assert!(matches!(download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, policy(), &None).await, Err(FetcherError::ChecksumMismatch { .. }))); server.await.unwrap();
}
#[tokio::test]
async fn continuous_data_can_outlast_the_idle_window_without_a_whole_transfer_deadline() {
    let (url, server) = serve(Router::new().route("/", get(|| async {
        let stream = futures_util::stream::iter([b"ab", b"cd", b"ef", b"gh"]).then(|chunk| async move { tokio::time::sleep(Duration::from_millis(100)).await; Ok::<_, std::io::Error>(axum::body::Bytes::from_static(chunk)) });
        Response::builder().header("content-length", "8").body(Body::from_stream(stream)).unwrap()
    }))).await;
    let start = std::time::Instant::now();
    assert_eq!(download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, Policy { idle: Duration::from_millis(300), ..policy() }, &None).await.unwrap(), b"abcdefgh");
    assert!(start.elapsed() >= Duration::from_millis(350)); server.abort();
}
#[tokio::test]
async fn idle_stream_retries_but_exhaustion_remains_a_failure() {
    let calls = Arc::new(AtomicUsize::new(0)); let copy = calls.clone();
    let (url, server) = serve(Router::new().route("/", get(move || { copy.fetch_add(1, Ordering::SeqCst); async {
        let stream = futures_util::stream::once(async { Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"abcd")) }).chain(futures_util::stream::pending());
        Response::builder().header("content-length", "8").body(Body::from_stream(stream)).unwrap()
    } }))).await;
    let error = download(&reqwest::Client::new(), &url, "test", &hash(b"abcdefgh"), 8, Policy { idle: Duration::from_millis(50), retries: 1, ..policy() }, &None).await.unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 2); assert!(error.to_string().contains("自动重试 1 次")); server.abort();
}
