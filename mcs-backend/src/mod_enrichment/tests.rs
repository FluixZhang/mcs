use super::*;
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex as StdMutex;

// -- mock transport ------------------------------------------------------

#[derive(Clone)]
struct MockRule {
    method: HttpMethod,
    url_contains: String,
    response: HttpResponse,
}

#[derive(Default)]
struct MockTransport {
    rules: StdMutex<Vec<MockRule>>,
    calls: StdMutex<Vec<MockCall>>,
    queue: StdMutex<VecDeque<HttpResponse>>,
}

struct MockCall {
    url: String,
    headers: Vec<(String, String)>,
}

impl MockTransport {
    fn new() -> Self {
        Self::default()
    }

    fn rule(&self, method: HttpMethod, url_contains: &str, response: HttpResponse) {
        self.rules.lock().unwrap().push(MockRule {
            method,
            url_contains: url_contains.to_string(),
            response,
        });
    }

    fn clear(&self) {
        self.rules.lock().unwrap().clear();
        self.calls.lock().unwrap().clear();
        self.queue.lock().unwrap().clear();
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn last_url(&self) -> Option<String> {
        self.calls.lock().unwrap().last().map(|call| call.url.clone())
    }

    fn last_headers(&self) -> Vec<(String, String)> {
        self.calls
            .lock()
            .unwrap()
            .last()
            .map(|call| call.headers.clone())
            .unwrap_or_default()
    }

    fn sent_header(&self, name: &str) -> bool {
        self.last_headers()
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(name))
    }
}

#[async_trait]
impl HttpTransport for MockTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        _body: &Value,
    ) -> Result<HttpResponse, TransportError> {
        self.calls.lock().unwrap().push(MockCall {
            url: url.to_string(),
            headers: headers.to_vec(),
        });
        if let Some(queued) = self.queue.lock().unwrap().pop_front() {
            return Ok(queued);
        }
        let rules = self.rules.lock().unwrap();
        for rule in rules.iter() {
            if rule.method == HttpMethod::Post && url.contains(&rule.url_contains) {
                return Ok(rule.response.clone());
            }
        }
        Ok(status_response(404))
    }

    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        _max_bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        self.calls.lock().unwrap().push(MockCall {
            url: url.to_string(),
            headers: headers.to_vec(),
        });
        if let Some(queued) = self.queue.lock().unwrap().pop_front() {
            return Ok(queued);
        }
        let rules = self.rules.lock().unwrap();
        for rule in rules.iter() {
            if rule.method == HttpMethod::Get && url.contains(&rule.url_contains) {
                return Ok(rule.response.clone());
            }
        }
        Ok(status_response(404))
    }
}

fn status_response(status: u16) -> HttpResponse {
    HttpResponse { status, headers: Vec::new(), body: Vec::new() }
}

fn json_response(status: u16, value: Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: serde_json::to_vec(&value).unwrap(),
    }
}

fn image_response(mime: &str, bytes: &[u8]) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: vec![
            ("content-type".to_string(), mime.to_string()),
            ("etag".to_string(), "\"abc\"".to_string()),
            ("last-modified".to_string(), "Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
        ],
        body: bytes.to_vec(),
    }
}

fn png() -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    bytes.extend_from_slice(b"fake-png-body");
    bytes
}

#[derive(Clone)]
struct StaticApiKey(Option<String>);
impl ApiKeyProvider for StaticApiKey {
    fn curseforge_api_key(&self) -> Option<String> {
        self.0.clone()
    }
}

struct StaticDns(Vec<IpAddr>);
#[async_trait]
impl DnsResolver for StaticDns {
    async fn resolve(&self, _host: &str) -> Result<Vec<IpAddr>, String> {
        Ok(self.0.clone())
    }
}

fn public_dns() -> Arc<dyn DnsResolver> {
    Arc::new(StaticDns(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]))
}

// -- fixtures ------------------------------------------------------------

fn input(bytes: &[u8]) -> EnrichInput {
    let hashes = FileHashes::from_bytes(bytes);
    EnrichInput { hashes, platform_hint: None }
}

fn modrinth_hash_response(hash: &str, project: &str, file_sha1: &str) -> HttpResponse {
    json_response(200, json!({
        hash: {
            "id": "ver-1",
            "project_id": project,
            "version_number": "1.2.3",
            "date_published": "2024-01-02T03:04:05Z",
            "files": [{
                "hashes": { "sha1": file_sha1, "sha512": hash },
                "url": "https://cdn.modrinth.com/data/x/ver-1/file.jar",
                "filename": "file.jar",
                "primary": true
            }]
        }
    }))
}

fn modrinth_project_response(project: &str, icon: &str) -> HttpResponse {
    json_response(200, json!({
        "id": project,
        "slug": "my-mod",
        "title": "My Mod",
        "description": "A test mod",
        "downloads": 1234,
        "categories": ["technology"],
        "updated": "2024-05-06T07:08:09Z",
        "icon_url": icon,
        "team": "team-1"
    }))
}

fn curseforge_fp_response(fp: u32, mod_id: u64, file_id: u64, file_sha1: &str) -> HttpResponse {
    json_response(200, json!({
        "data": {
            "exactMatches": [{
                "id": fp,
                "file": {
                    "id": file_id,
                    "modId": mod_id,
                    "displayName": "CF Mod 1.0",
                    "fileName": "cf.jar",
                    "downloadUrl": "https://media.forgecdn.net/files/1/cf.jar",
                    "fileLength": 100,
                    "hashes": [{ "value": file_sha1, "algo": 1 }]
                }
            }]
        }
    }))
}

fn curseforge_mod_response(mod_id: u64, icon: &str) -> HttpResponse {
    json_response(200, json!({
        "data": {
            "id": mod_id,
            "name": "CF Mod",
            "slug": "cf-mod",
            "summary": "curseforge test mod",
            "downloadCount": 42,
            "categories": [{ "id": 1, "name": "Technology" }],
            "logo": { "url": icon },
            "authors": [{ "name": "CF Author" }],
            "dateModified": "2024-06-07T08:09:10Z"
        }
    }))
}

fn config(tmp: &Path) -> EnrichmentConfig {
    let mut config = EnrichmentConfig::new(tmp);
    // Keep tests fast and deterministic.
    config.error_backoff_secs = 0;
    config.max_retries = 0;
    config
}

fn service(config: EnrichmentConfig, transport: Arc<MockTransport>) -> EnrichmentService {
    EnrichmentService::new(config)
        .unwrap()
        .with_transport(transport)
        .with_dns(public_dns())
        .with_api_keys(Arc::new(StaticApiKey(Some("test-key".to_string()))))
}

// -- tests ---------------------------------------------------------------
struct ForbiddenKeys;
impl ApiKeyProvider for ForbiddenKeys {
    fn curseforge_api_key(&self) -> Option<String> { panic!("disabled CF must not read credentials") }
}

#[tokio::test]
async fn provider_policy_skips_disabled_http_credentials_and_descriptions() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    let mut cfg = config(tmp.path());
    cfg.curseforge_enabled = false;
    let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
    let result = svc.enrich_one(input(b"custom jar"), EnrichOptions::default()).await.unwrap();
    assert_eq!(result.status, EnrichStatus::NotFound);
    assert!(result.fetch_error.is_none() && !result.has_data());
    assert_eq!(transport.call_count(), 1);
    assert!(transport.last_url().unwrap().contains("/version_files"));
    assert!(matches!(svc.fetch_description(Provider::CurseForge, "123").await,
        Err(EnrichmentError::ProviderDisabled { .. })));
    assert_eq!(transport.call_count(), 1);

    cfg.modrinth_enabled = false;
    let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
    let result = svc.enrich_one(input(b"custom jar"), EnrichOptions { force: true }).await.unwrap();
    assert_eq!(result.status, EnrichStatus::Skipped);
    assert!(result.fetch_error.is_none() && !result.has_data());
    assert!(matches!(svc.fetch_description(Provider::Modrinth, "project").await,
        Err(EnrichmentError::ProviderDisabled { .. })));
    assert_eq!(transport.call_count(), 1);

    cfg.curseforge_enabled = true;
    transport.clear();
    transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
    let svc = service(cfg.clone(), transport.clone());
    let result = svc.enrich_one(input(b"cf only"), EnrichOptions::default()).await.unwrap();
    assert_eq!(result.status, EnrichStatus::NotFound);
    assert_eq!(transport.call_count(), 1);
    assert!(transport.last_url().unwrap().contains("/fingerprints/432"));
    cfg.enabled = false;
    let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
    assert_eq!(svc.enrich_one(input(b"master off"), EnrichOptions::default()).await.unwrap().status, EnrichStatus::Skipped);
    assert_eq!(transport.call_count(), 1);
}

#[tokio::test]
async fn policy_change_rechecks_negative_partial_and_legacy_cache_without_force() {
    for matched in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let transport = Arc::new(MockTransport::new());
        let request = input(b"policy cache");
        let response = if matched {
            modrinth_hash_response(request.hashes.sha512.as_ref().unwrap(), "project", request.hashes.sha1.as_ref().unwrap())
        } else { json_response(200, json!({})) };
        transport.rule(HttpMethod::Post, "/version_files", response);
        transport.rule(HttpMethod::Get, "/project/", json_response(200, json!({"id":"project","title":"test"})));
        transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
        let mut cfg = config(tmp.path());
        cfg.curseforge_enabled = false;
        let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
        let first = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
        assert_eq!(first.modrinth.is_some(), matched);
        assert!(first.curseforge.is_none() && first.fetch_error.is_none());
        assert!(svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().from_cache);
        drop(svc);

        cfg.curseforge_enabled = true;
        let svc = service(cfg.clone(), transport.clone());
        let refreshed = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
        assert!(!refreshed.from_cache, "enabling CF must invalidate even a positive MR cache");
        assert!(refreshed.fetch_error.is_none());
        assert!(transport.calls.lock().unwrap().iter().any(|call| call.url.contains("/fingerprints/432")));
        let key = request.hashes.cache_key().unwrap();
        let mut legacy = svc.cache.get(&key).await.unwrap();
        legacy.policy_stamp = None;
        svc.cache.put_if_newer(key, legacy).await;
        assert!(!svc.enrich_one(request, EnrichOptions::default()).await.unwrap().from_cache);
    }
}

#[tokio::test]
async fn enabled_provider_errors_remain_failures_and_policy_removes_old_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    let request = input(b"strict failure");
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(request.hashes.sha512.as_ref().unwrap(), "project", request.hashes.sha1.as_ref().unwrap()));
    transport.rule(HttpMethod::Get, "/project/", json_response(200, json!({"id":"project"})));
    let cfg = config(tmp.path());
    let svc = service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(StaticApiKey(None)));
    let failed = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
    assert!(failed.modrinth.is_some());
    assert!(failed.fetch_error.as_deref().unwrap().contains("api key missing"));
    assert!(!svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().from_cache,
        "a partial positive must retry errors after backoff, not wait for positive TTL");
    drop(svc);
    let mut cfg = cfg;
    cfg.curseforge_enabled = false;
    let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
    let recovered = svc.enrich_one(request, EnrichOptions::default()).await.unwrap();
    assert!(!recovered.from_cache && recovered.fetch_error.is_none());
    assert!(recovered.modrinth.is_some() && recovered.curseforge.is_none());
    transport.clear();
    transport.rule(HttpMethod::Post, "/version_files", status_response(503));
    let failed = svc.enrich_one(input(b"mr failure"), EnrichOptions::default()).await.unwrap();
    assert_eq!(failed.status, EnrichStatus::Error);
    assert!(failed.fetch_error.is_some());
}

#[tokio::test]
async fn disabled_cached_provider_is_hidden_without_refreshing_its_icon() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    let request = input(b"historical CF association");
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(request.hashes.murmur2.unwrap(), 123, 456, request.hashes.sha1.as_ref().unwrap()));
    transport.rule(HttpMethod::Get, "/mods/123", curseforge_mod_response(123, "https://media.forgecdn.net/cf.png"));
    transport.rule(HttpMethod::Get, "/cf.png", image_response("image/png", &png()));
    let mut cfg = config(tmp.path());
    let svc = service(cfg.clone(), transport.clone());
    assert!(svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap().curseforge.is_some());
    drop(svc);
    transport.clear();
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    cfg.curseforge_enabled = false;
    let svc = service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys));
    let result = svc.enrich_one(request.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(result.status, EnrichStatus::NotFound);
    assert!(result.curseforge.is_none() && result.preferred.is_none() && result.fetch_error.is_none());
    assert_eq!(transport.call_count(), 1, "neither CF metadata nor cached CF icon may refresh");
    assert!(svc.cache.get(&request.hashes.cache_key().unwrap()).await.unwrap().curseforge.is_some(),
        "historical association is retained internally, not represented as current verification");
    assert!(svc.enrich_one(request, EnrichOptions::default()).await.unwrap().from_cache);
    assert_eq!(transport.call_count(), 1, "hidden history must not invalidate the MR negative TTL");
}

#[tokio::test]
async fn local_jar_scan_with_all_providers_disabled_rehashes_and_rechecks_policy() {
    use crate::mod_scanner::{ModScanner, ScanMode, ScanRequest, ScanTrigger, ScannerConfig};
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let instance = tmp.path().join("instance");
    let mods = instance.join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    let jar = std::fs::File::create(mods.join("custom.jar")).unwrap();
    let mut zip = zip::ZipWriter::new(jar);
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(br#"{"schemaVersion":1,"id":"custom","version":"1.0","name":"Local Custom"}"#).unwrap();
    zip.finish().unwrap();
    let transport = Arc::new(MockTransport::new());
    let mut cfg = config(tmp.path());
    cfg.modrinth_enabled = false;
    cfg.curseforge_enabled = false;
    let svc = Arc::new(service(cfg.clone(), transport.clone()).with_api_keys(Arc::new(ForbiddenKeys)));
    let scanner = ModScanner::open(ScannerConfig {
        db_path: tmp.path().join("scanner.sqlite3"), asset_root: tmp.path().join("assets"),
        parse_concurrency: 2, global_concurrency: 1, enrich_enabled: true, asset_max_bytes: 512 * 1024,
    }).with_enrichment(svc);
    let request = || ScanRequest { loader: None, instance_id: "local".into(), mods_dir: mods.clone(),
        instance_dir: instance.clone(), mode: ScanMode::Sync, trigger: ScanTrigger::Manual };
    assert_eq!(scanner.scan_now(request()).await.unwrap().counts.hashed, 1);
    let rows = scanner.list_files("local").await.unwrap();
    assert_eq!(rows[0].metadata.mod_id.as_deref(), Some("custom"));
    let bytes = std::fs::read(mods.join("custom.jar")).unwrap();
    assert_eq!(rows[0].hashes.sha512, FileHashes::from_bytes(&bytes).sha512.unwrap());
    assert!(rows[0].enrichment.checked_ms.is_some());
    assert!(rows[0].enrichment.fetch_error.is_none());
    assert!(rows[0].enrichment.platforms.is_empty());
    assert_eq!(rows[0].enrichment.provider_policy, Some(0));
    assert_eq!(transport.call_count(), 0);
    let reused = scanner.scan_now(request()).await.unwrap();
    assert_eq!(reused.counts.hashed, 1);
    assert_eq!(reused.counts.enriched, 0);
    cfg.modrinth_enabled = true;
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    let scanner = scanner.with_enrichment(Arc::new(service(cfg, transport.clone()).with_api_keys(Arc::new(ForbiddenKeys))));
    let refreshed = scanner.scan_now(request()).await.unwrap();
    assert_eq!(refreshed.counts.hashed, 1);
    assert_eq!(refreshed.counts.enriched, 1, "unchanged local-only snapshot must be reconsidered");
    assert_eq!(transport.call_count(), 1);
    assert_eq!(scanner.list_files("local").await.unwrap()[0].enrichment.provider_policy, Some(1));
}
#[tokio::test]
async fn metadata_sync_keeps_direct_dependencies_without_fetching_remote_trees() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    let input = input(b"local mod");
    let sha512 = input.hashes.sha512.as_ref().unwrap();
    let sha1 = input.hashes.sha1.as_ref().unwrap();
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({sha512: {
        "id":"root-version", "project_id":"root-project", "environment":"client_and_server",
        "dependencies":[{"version_id":"never-fetch-this-dependency", "dependency_type":"required"}],
        "files":[{"hashes":{"sha1":sha1,"sha512":sha512},"size":9}]
    }})));
    transport.rule(HttpMethod::Get, "/project/root-project", json_response(200, json!({"id":"root-project","title":"Root"})));
    transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({"data":{"exactMatches":[]}})));
    let svc = service(config(tmp.path()), transport.clone());
    let result = svc.enrich_batch(&[input], EnrichOptions::default()).await.unwrap();
    let matched = result[0].modrinth.as_ref().unwrap();
    assert_eq!(matched.exact_file.as_ref().unwrap().dependencies.as_ref().unwrap()[0].version_id.as_deref(), Some("never-fetch-this-dependency"));
    assert!(matched.dependency_graph.is_none());
    assert!(!transport.calls.lock().unwrap().iter().any(|call| call.url.contains("never-fetch-this-dependency")));
}

#[tokio::test]
async fn metadata_providers_start_concurrently() {
    struct ConcurrentTransport(tokio::sync::Barrier);
    #[async_trait]
    impl HttpTransport for ConcurrentTransport {
        async fn post_json(&self, url: &str, _headers: &[(String, String)], _body: &Value) -> Result<HttpResponse, TransportError> {
            if url.ends_with("/version_files") || url.ends_with("/fingerprints/432") {
                self.0.wait().await;
            }
            Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
        }
        async fn get(&self, _url: &str, _headers: &[(String, String)], _max_bytes: u64) -> Result<HttpResponse, TransportError> {
            Ok(status_response(404))
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let svc = EnrichmentService::new(config(tmp.path())).unwrap()
        .with_transport(Arc::new(ConcurrentTransport(tokio::sync::Barrier::new(2))))
        .with_dns(public_dns())
        .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into()))));
    let result = tokio::time::timeout(Duration::from_secs(2), svc.enrich_batch(&[input(b"mod")], EnrichOptions::default())).await;
    assert!(result.is_ok(), "both providers must start before either completes");
    assert_eq!(result.unwrap().unwrap()[0].status, EnrichStatus::NotFound);
}
#[tokio::test]
async fn independent_files_overlap_and_transport_fanout_is_globally_bounded() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct GatedTransport {
        active: AtomicUsize,
        peak: AtomicUsize,
        calls: AtomicUsize,
        gate: tokio::sync::Semaphore,
        started: tokio::sync::Notify,
    }
    struct Active<'a>(&'a AtomicUsize);
    impl Drop for Active<'_> {
        fn drop(&mut self) { self.0.fetch_sub(1, Ordering::SeqCst); }
    }
    impl GatedTransport {
        async fn request(&self, url: &str) -> Result<HttpResponse, TransportError> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            let _active = Active(&self.active);
            self.peak.fetch_max(active, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            self.gate.acquire().await.unwrap().forget();
            Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
        }
    }
    #[async_trait]
    impl HttpTransport for GatedTransport {
        async fn post_json(&self, url: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
            self.request(url).await
        }
        async fn get(&self, url: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> {
            self.request(url).await
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(GatedTransport { active: AtomicUsize::new(0), peak: AtomicUsize::new(0), calls: AtomicUsize::new(0), gate: tokio::sync::Semaphore::new(0), started: tokio::sync::Notify::new() });
    let svc = Arc::new(EnrichmentService::new(config(tmp.path())).unwrap()
        .with_transport(transport.clone()).with_dns(public_dns())
        .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into())))));
    let started = std::time::Instant::now();
    let requests: Vec<_> = (0..4).map(|i| input(format!("mod-{i}").as_bytes())).collect();
    let task = {
        let svc = svc.clone(); let requests = requests.clone();
        tokio::spawn(async move {
            futures_util::future::join_all(requests.into_iter().map(|input| {
                let svc = svc.clone(); async move { svc.enrich_one(input, EnrichOptions::default()).await }
            })).await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while transport.calls.load(Ordering::SeqCst) < 8 { transport.started.notified().await; }
    }).await.expect("all four files and both providers must overlap before any response");
    assert_eq!(transport.active.load(Ordering::SeqCst), 8);
    println!("four files / two providers: 8 blocked requests overlap after {:?}", started.elapsed());
    transport.gate.add_permits(8);
    assert!(task.await.unwrap().iter().all(|r| r.as_ref().unwrap().status == EnrichStatus::NotFound));
    for input in requests { assert!(svc.enrich_one(input, EnrichOptions::default()).await.unwrap().from_cache); }
    assert_eq!(transport.calls.load(Ordering::SeqCst), 8, "cache hits never repeat queries");

    // Mix metadata and icon transports across many callers. The service-
    // wide bound applies even when multiple batches are in flight.
    let mut tasks = Vec::new();
    for i in 0..24 {
        let svc = svc.clone();
        tasks.push(tokio::spawn(async move {
            if i % 2 == 0 {
                svc.api_get("https://api.modrinth.com/v2/project/test", &[], 1024).await
            } else {
                let policy = AssetPolicy { allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(), max_redirects: 0, max_bytes: 1024 };
                svc.fetch_bounded("https://cdn.modrinth.com/icon.png", &[], &policy).await
            }
        }));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while transport.active.load(Ordering::SeqCst) < 8 { transport.started.notified().await; }
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(transport.calls.load(Ordering::SeqCst), 16, "only eight more transports may start");
    assert_eq!(transport.peak.load(Ordering::SeqCst), 8);
    for task in &tasks { task.abort(); }
    for task in tasks { assert!(task.await.unwrap_err().is_cancelled()); }
    assert_eq!(transport.active.load(Ordering::SeqCst), 0, "cancellation drops every active IO future");
    assert_eq!(svc.request_slots.available_permits(), 8);
}

#[tokio::test]
async fn overlapping_same_content_reuses_the_first_completed_lookup() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct SlowTransport(AtomicUsize);
    #[async_trait]
    impl HttpTransport for SlowTransport {
        async fn post_json(&self, url: &str, _: &[(String, String)], _: &Value) -> Result<HttpResponse, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(json_response(200, if url.ends_with("/version_files") { json!({}) } else { json!({"data":{"exactMatches":[]}}) }))
        }
        async fn get(&self, _: &str, _: &[(String, String)], _: u64) -> Result<HttpResponse, TransportError> { Ok(status_response(404)) }
    }
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(SlowTransport(AtomicUsize::new(0)));
    let svc = EnrichmentService::new(config(tmp.path())).unwrap().with_transport(transport.clone())
        .with_api_keys(Arc::new(StaticApiKey(Some("test-key".into()))));
    let (a, b) = tokio::join!(svc.enrich_one(input(b"same"), EnrichOptions::default()), svc.enrich_one(input(b"same"), EnrichOptions::default()));
    assert_ne!(a.unwrap().from_cache, b.unwrap().from_cache);
    assert_eq!(transport.0.load(Ordering::SeqCst), 2, "one request per provider despite concurrent callers");
    assert!(svc.enrichment_locks.lock().await.values().all(|lock| lock.strong_count() == 0));
}

#[test]
fn enrichment_configuration_cannot_escape_file_or_transport_caps() {
    use crate::mod_scanner::ModEnrichment;
    let tmp = tempfile::tempdir().unwrap();
    for (value, expected) in [(0, 2), (4, 4), (usize::MAX, 8)] {
        let mut cfg = config(tmp.path()); cfg.concurrency = value;
        let svc = EnrichmentService::new(cfg).unwrap();
        assert_eq!(svc.file_concurrency(), expected);
        assert_eq!(svc.request_slots.available_permits(), 2 * expected);
    }
    for (value, expected) in [(0, 1), (5, 5), (usize::MAX, 16)] {
        let mut cfg = config(tmp.path());
        cfg.http_concurrency = Some(value);
        let svc = EnrichmentService::new(cfg).unwrap();
        assert_eq!(svc.request_slots.available_permits(), expected);
    }
}

#[tokio::test]
async fn rate_limit_cooldown_is_shared_and_cancellable_without_blocking_other_provider() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", HttpResponse { status: 429, headers: vec![("retry-after".into(), "1".into())], body: Vec::new() });
    let svc = service(config(tmp.path()), transport.clone());
    assert_eq!(svc.api_post("https://api.modrinth.com/v2/version_files", &[], &json!({})).await.unwrap().status, 429);
    let waiting = svc.api_get("https://api.modrinth.com/v2/project/test", &[], 1024);
    assert!(tokio::time::timeout(Duration::from_millis(30), waiting).await.is_err());
    assert_eq!(transport.call_count(), 1, "peer obeys Retry-After before sending");
    svc.api_get("https://api.curseforge.com/v1/mods/42", &[], 1024).await.unwrap();
    assert_eq!(transport.call_count(), 2, "the other provider is independent");
    assert_eq!(svc.request_slots.available_permits(), 8, "cancelled backoff holds no transport permit");
}

#[test]
fn modrinth_exact_version_side_is_retained_even_when_jar_says_both() {
    let version = json!({"id":"Y2YtN7G7", "environment":"client_only", "files":[]});
    let project = json!({"id":"KPsw5jDu", "client_side":"required", "server_side":"unsupported"});
    let matched = build_modrinth_match("KPsw5jDu", &version, Some(&project), None);
    assert_eq!(matched.environment.as_deref(), Some("client_only"));
    assert_eq!(matched.server_side.as_deref(), Some("unsupported"));
    let saved = serde_json::to_vec(&matched).unwrap();
    let restored: ProviderMatch = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored, matched);
}


#[test]
fn image_magic_validation_accepts_only_supported_formats() {
    assert_eq!(sniff_image_mime(&png()), Some("image/png"));
    assert_eq!(sniff_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
    let mut webp = b"RIFF".to_vec();
    webp.extend_from_slice(&[0, 0, 0, 0]);
    webp.extend_from_slice(b"WEBP");
    assert_eq!(sniff_image_mime(&webp), Some("image/webp"));
    assert_eq!(sniff_image_mime(b"GIF89a..."), Some("image/gif"));

    assert_eq!(sniff_image_mime(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"), None);
    assert_eq!(sniff_image_mime(b"<!doctype html><html></html>"), None);
    assert_eq!(sniff_image_mime(b"{\"json\":true}"), None);
    assert_eq!(sniff_image_mime(b""), None);
}

#[test]
fn asset_key_must_be_exact_sha256() {
    assert!(is_valid_asset_key(&"a".repeat(64)));
    assert!(!is_valid_asset_key(""));
    assert!(!is_valid_asset_key(&"A".repeat(64)));
    assert!(!is_valid_asset_key(&"a".repeat(63)));
    assert!(!is_valid_asset_key(&"a".repeat(65)));
    assert!(!is_valid_asset_key("../etc/passwd"));
    assert!(!is_valid_asset_key("deadbeef/../../etc/passwd"));
}

#[tokio::test]
async fn path_traversal_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
    for key in ["../etc/passwd", "..%2f..", "a/b", "", &"a".repeat(64).to_uppercase()] {
        assert!(svc.read_asset(key).await.is_err(), "key {key:?} must be rejected");
        assert!(svc.asset_path(key).is_none(), "key {key:?} must not resolve");
    }
}

#[tokio::test]
async fn embedded_icon_is_validated_and_content_addressed() {
    let tmp = tempfile::tempdir().unwrap();
    let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
    let icon = svc.store_embedded_icon(&png()).await.unwrap();
    let key = icon.asset_key.clone().unwrap();
    assert_eq!(key, lower_hex(&sha2::Sha256::digest(png())));
    // Idempotent: storing the same bytes twice is fine.
    let again = svc.store_embedded_icon(&png()).await.unwrap();
    assert_eq!(again.asset_key, Some(key.clone()));

    let read = svc.read_asset(&key).await.unwrap().unwrap();
    assert_eq!(read.mime, "image/png");
    assert_eq!(read.bytes, png());

    // SVG is rejected outright.
    assert!(svc.store_embedded_icon(b"<svg/>").await.is_err());
}

#[test]
fn asset_url_policy_blocks_ssrf_shapes() {
    let policy = AssetPolicy {
        allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(),
        max_redirects: 3,
        max_bytes: 1024,
    };
    assert!(validate_asset_url("https://cdn.modrinth.com/data/x/icon.png", &policy).is_ok());
    assert!(validate_asset_url("http://cdn.modrinth.com/x.png", &policy).is_err());
    assert!(validate_asset_url("https://evil.example.com/x.png", &policy).is_err());
    assert!(validate_asset_url("https://user:pass@cdn.modrinth.com/x.png", &policy).is_err());
    assert!(validate_asset_url("https://cdn.modrinth.com:8443/x.png", &policy).is_err());
    assert!(validate_asset_url("https://cdn.modrinth.com/x.png#frag", &policy).is_err());
    assert!(validate_asset_url("https://127.0.0.1/x.png", &policy).is_err());
}

#[test]
fn disallowed_ip_ranges() {
    for ip in ["127.0.0.1", "10.0.0.1", "172.16.5.5", "192.168.1.1", "169.254.1.1", "0.0.0.0", "100.64.0.1", "::1", "fc00::1", "fe80::1"] {
        assert!(is_disallowed_ip(ip.parse().unwrap()), "{ip} must be blocked");
    }
    for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111"] {
        assert!(!is_disallowed_ip(ip.parse().unwrap()), "{ip} must be allowed");
    }
}

#[tokio::test]
async fn redirect_to_private_host_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    transport.rule(
        HttpMethod::Get,
        "cdn.modrinth.com",
        HttpResponse {
            status: 302,
            headers: vec![("location".to_string(), "https://media.forgecdn.net/grab.png".to_string())],
            body: Vec::new(),
        },
    );
    let dns = Arc::new(StaticDns(vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))]));
    let svc = EnrichmentService::new(config(tmp.path()))
        .unwrap()
        .with_transport(transport)
        .with_dns(dns);
    let policy = AssetPolicy { allowed_hosts: DEFAULT_ASSET_HOSTS.iter().map(|h| h.to_string()).collect(), max_redirects: 3, max_bytes: 1024 };
    let error = svc
        .fetch_bounded("https://cdn.modrinth.com/x.png", &[], &policy)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("disallowed"));
}

#[tokio::test]
async fn exact_hash_enrichment_resolves_and_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"a-jar";
    let input = input(bytes);
    let sha512 = input.hashes.sha512.clone().unwrap();
    let sha1 = input.hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(
        HttpMethod::Post,
        "/version_files",
        modrinth_hash_response(&sha512, "proj-1", &sha1),
    );
    transport.rule(
        HttpMethod::Get,
        "/project/proj-1",
        modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"),
    );
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(
        HttpMethod::Post,
        "/fingerprints/432",
        curseforge_fp_response(input.hashes.murmur2.unwrap(), 42, 99, &sha1),
    );
    transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
    transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(first.status, EnrichStatus::Resolved);
    assert!(!first.from_cache);
    assert_eq!(first.modrinth.as_ref().unwrap().title.as_deref(), Some("My Mod"));
    assert!(first.curseforge.as_ref().unwrap().title.is_some(), "both providers must retain their project details");
    assert!(transport.calls.lock().unwrap().iter().any(|call| call.url.ends_with("/mods/42")));
    assert_eq!(first.preferred, Some(Provider::Modrinth));
    assert!(first.modrinth.as_ref().unwrap().icon.as_ref().unwrap().asset_key.is_some());

    let calls_after_first = transport.call_count();

    // Same file, no force: served entirely from cache, no new requests.
    let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert!(second.from_cache);
    assert_eq!(second.status, EnrichStatus::Resolved);
    assert_eq!(transport.call_count(), calls_after_first, "cached enrich must not fetch");
}

#[tokio::test]
async fn force_bypasses_ttl_and_conditional_icon_request() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"force-jar";
    let input = input(bytes);
    let sha512 = input.hashes.sha512.clone().unwrap();
    let sha1 = input.hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200)); // empty match
    transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let _ = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    let calls_after_first = transport.call_count();

    let forced = svc.enrich_one(input.clone(), EnrichOptions { force: true }).await.unwrap();
    assert!(!forced.from_cache);
    assert!(transport.call_count() > calls_after_first, "force must re-query upstream");
}

#[tokio::test]
async fn negative_notfound_uses_short_ttl_without_refetch() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"unknown-jar";
    let input = input(bytes);

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    transport.rule(HttpMethod::Post, "/fingerprints/432", json_response(200, json!({ "data": { "exactMatches": [] } })));

    let svc = service(config(tmp.path()), transport.clone());
    let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(first.status, EnrichStatus::NotFound);
    let calls = transport.call_count();

    let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(second.status, EnrichStatus::NotFound);
    assert!(second.from_cache);
    assert_eq!(transport.call_count(), calls, "negative cache must not refetch within TTL");
}

#[tokio::test]
async fn failed_refetch_preserves_previous_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"preserve-jar";
    let input = input(bytes);
    let sha512 = input.hashes.sha512.clone().unwrap();
    let sha1 = input.hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
    transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert!(first.modrinth.is_some());

    // Now every upstream call fails.
    transport.clear();
    transport.rule(HttpMethod::Post, "/version_files", status_response(500));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(500));
    transport.rule(HttpMethod::Get, "/icon.png", status_response(500));

    let forced = svc.enrich_one(input.clone(), EnrichOptions { force: true }).await.unwrap();
    assert_eq!(forced.status, EnrichStatus::Error);
    assert!(forced.stale);
    assert_eq!(forced.modrinth.as_ref().unwrap().title.as_deref(), Some("My Mod"), "old metadata preserved");
    assert!(forced.fetch_error.is_some());
}

#[tokio::test]
async fn curseforge_murmur_collision_is_discarded() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"collision-jar";
    let input = input(bytes);
    let local_sha1 = input.hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    // CF returns a fingerprint match whose sha1 does NOT match the local file.
    transport.rule(
        HttpMethod::Post,
        "/fingerprints/432",
        curseforge_fp_response(input.hashes.murmur2.unwrap(), 42, 99, &"f".repeat(40)),
    );

    let svc = service(config(tmp.path()), transport.clone());
    let result = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert!(result.curseforge.is_none(), "collision must not surface as a match");
    assert_eq!(result.status, EnrichStatus::NotFound);
    assert_ne!(local_sha1, "f".repeat(40));
}

#[tokio::test]
async fn platform_hint_selects_preferred_provider_and_icon() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"hinted-jar";
    let mut input = input(bytes);
    let sha512 = input.hashes.sha512.clone().unwrap();
    let sha1 = input.hashes.sha1.clone().unwrap();
    let fp = input.hashes.murmur2.unwrap();
    input.platform_hint = Some(PlatformHint {
        provider: Provider::CurseForge,
        project_id: Some("42".to_string()),
        version_id: None,
        file_id: Some("99".to_string()),
        url: None,
    });

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(fp, 42, 99, &sha1));
    transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
    transport.rule(HttpMethod::Get, "media.forgecdn.net", image_response("image/png", &png()));
    transport.rule(HttpMethod::Get, "cdn.modrinth.com", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let result = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(result.preferred, Some(Provider::Modrinth));
    // Both matches are preserved.
    assert!(result.modrinth.is_some());
    assert!(result.curseforge.is_some());

    let resolution = resolve_icon(&result, None);
    assert_eq!(resolution.source, IconSource::Provider(Provider::Modrinth));
}

#[tokio::test]
async fn embedded_icon_used_when_no_provider_icon() {
    let tmp = tempfile::tempdir().unwrap();
    let enrichment = Enrichment {
        modrinth: Some(ProviderMatch { provider: Provider::Modrinth, project_id: "p".into(), ..Default::default() }),
        preferred: Some(Provider::Modrinth),
        ..Default::default()
    };
    let placeholder = resolve_icon(&enrichment, None);
    assert_eq!(placeholder.source, IconSource::Placeholder);

    let svc = service(config(tmp.path()), Arc::new(MockTransport::new()));
    let embedded = svc.store_embedded_icon(&png()).await.unwrap();
    let resolution = resolve_icon(&enrichment, Some(&embedded));
    assert_eq!(resolution.source, IconSource::Embedded);
    assert!(resolution.asset_key.is_some());
}

#[tokio::test]
async fn expired_icon_is_revalidated_with_304() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"revalidate-jar";
    let input = input(bytes);
    let sha512 = input.hashes.sha512.clone().unwrap();
    let sha1 = input.hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
    transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

    let mut cfg = config(tmp.path());
    // Both metadata and icon TTLs are zero, so the second pass refetches the
    // metadata and issues a *conditional* icon request (not a blind 304 for
    // a request that was never made).
    cfg.ttl_days = 0;
    cfg.asset_ttl_days = 0;
    let svc = service(cfg, transport.clone());
    let first = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert_eq!(first.modrinth.as_ref().unwrap().icon.as_ref().unwrap().status, IconStatus::Downloaded);

    transport.clear();
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
    transport.rule(HttpMethod::Get, "/icon.png", status_response(304));

    let second = svc.enrich_one(input.clone(), EnrichOptions::default()).await.unwrap();
    assert!(transport.sent_header("if-none-match"), "expired icon revalidation must be conditional");
    assert!(transport.last_url().unwrap().contains("/icon.png"));
    let icon = second.modrinth.as_ref().unwrap().icon.as_ref().unwrap();
    assert_eq!(icon.status, IconStatus::Revalidated);
    assert_eq!(second.status, EnrichStatus::Resolved);
    assert!(icon.asset_key.is_some());
    assert!(svc.read_asset(icon.asset_key.as_deref().unwrap()).await.unwrap().is_some());
}

#[tokio::test]
async fn disabled_service_skips_without_io() {
    let tmp = tempfile::tempdir().unwrap();
    let transport = Arc::new(MockTransport::new());
    let mut cfg = config(tmp.path());
    cfg.enabled = false;
    let svc = service(cfg, transport.clone());
    let result = svc.enrich_one(input(b"x"), EnrichOptions::default()).await.unwrap();
    assert_eq!(result.status, EnrichStatus::Skipped);
    assert_eq!(transport.call_count(), 0);
}

// -- scanner-core adapter ------------------------------------------------

#[tokio::test]
async fn scanner_adapter_maps_provider_and_returns_validated_icon_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"adapter-jar";
    let hashes = FileHashes::from_bytes(bytes);
    let sha512 = hashes.sha512.clone().unwrap();
    let sha1 = hashes.sha1.clone().unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", status_response(200));
    transport.rule(HttpMethod::Get, "/icon.png", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let input = crate::mod_scanner::EnrichmentInput {
        file: "adapter.jar".into(),
        sha1,
        sha512,
        murmur2: hashes.murmur2.unwrap(),
        preferred_name: Some("Adapter Mod".into()),
        catalog_evidence: Default::default(),
        mod_id_hint: Some("adapter".into()),
        version_hint: Some("1.0".into()),
        force: false,
        platform_hint: None,
    };
    let output =
        crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
    assert_eq!(output.enrichment.provider.as_deref(), Some("modrinth"));
    assert_eq!(output.enrichment.provider_mod_id.as_deref(), Some("proj-1"));
    assert_eq!(output.enrichment.title.as_deref(), Some("My Mod"));
    assert_eq!(output.enrichment.downloads, Some(1234));
    assert!(output.enrichment.icon_asset_key.is_none(), "core owns the asset key");
    let physical = output.enrichment.file_metadata.iter().find(|m| m.provider == Provider::Modrinth).unwrap();
    assert!(physical.exact_file.is_some(), "scanner must retain exact-file facts, not just the preferred title");
    assert!(physical.exact_file.as_ref().unwrap().dependencies.is_none(), "missing is not an empty dependency list");
    let persisted: crate::mod_scanner::Enrichment = serde_json::from_slice(&serde_json::to_vec(&output.enrichment).unwrap()).unwrap();
    assert_eq!(persisted.file_metadata, output.enrichment.file_metadata);

    let icon = output.icon.expect("validated icon bytes are returned to the core");
    assert_eq!(icon.mime, "image/png");
    assert_eq!(icon.bytes, png());
    assert_eq!(sniff_image_mime(&icon.bytes), Some("image/png"));
    assert!(icon.source_url.is_some());
}

#[tokio::test]
async fn scanner_adapter_reports_notfound_without_an_icon() {
    let tmp = tempfile::tempdir().unwrap();
    let hashes = FileHashes::from_bytes(b"unknown-adapter-jar");
    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", json_response(200, json!({})));
    transport.rule(
        HttpMethod::Post,
        "/fingerprints/432",
        json_response(200, json!({ "data": { "exactMatches": [] } })),
    );
    let svc = service(config(tmp.path()), transport.clone());
    let input = crate::mod_scanner::EnrichmentInput {
        file: "unknown.jar".into(),
        sha1: hashes.sha1.clone().unwrap(),
        sha512: hashes.sha512.clone().unwrap(),
        murmur2: hashes.murmur2.unwrap(),
        preferred_name: None,
        catalog_evidence: Default::default(),
        mod_id_hint: None,
        version_hint: None,
        force: false,
        platform_hint: None,
    };
    let output =
        crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
    assert!(output.enrichment.provider.is_none());
    assert!(output.icon.is_none());
    assert!(output.enrichment.fetch_error.is_none(), "honest miss is not an error");
}

#[tokio::test]
async fn scanner_adapter_prefers_modrinth_without_losing_download_provenance() {
    let tmp = tempfile::tempdir().unwrap();
    let bytes = b"hinted-adapter-jar";
    let hashes = FileHashes::from_bytes(bytes);
    let sha512 = hashes.sha512.clone().unwrap();
    let sha1 = hashes.sha1.clone().unwrap();
    let fp = hashes.murmur2.unwrap();

    let transport = Arc::new(MockTransport::new());
    transport.rule(HttpMethod::Post, "/version_files", modrinth_hash_response(&sha512, "proj-1", &sha1));
    transport.rule(HttpMethod::Get, "/project/proj-1", modrinth_project_response("proj-1", "https://cdn.modrinth.com/data/proj-1/icon.png"));
    transport.rule(HttpMethod::Get, "/team/team-1/members", status_response(404));
    transport.rule(HttpMethod::Post, "/fingerprints/432", curseforge_fp_response(fp, 42, 99, &sha1));
    transport.rule(HttpMethod::Get, "/mods/42", curseforge_mod_response(42, "https://media.forgecdn.net/avatars/42.png"));
    transport.rule(HttpMethod::Get, "media.forgecdn.net", image_response("image/png", &png()));
    transport.rule(HttpMethod::Get, "cdn.modrinth.com", image_response("image/png", &png()));

    let svc = service(config(tmp.path()), transport.clone());
    let input = crate::mod_scanner::EnrichmentInput {
        file: "hinted.jar".into(),
        sha1,
        sha512,
        murmur2: fp,
        preferred_name: None,
        catalog_evidence: Default::default(),
        mod_id_hint: None,
        version_hint: None,
        force: false,
        platform_hint: Some(PlatformHint {
            provider: Provider::CurseForge,
            project_id: Some("42".into()),
            version_id: None,
            file_id: Some("99".into()),
            url: None,
        }),
    };
    let output =
        crate::mod_scanner::ModEnrichment::enrich_file(&svc, input).await.unwrap();
    assert_eq!(output.enrichment.provider.as_deref(), Some("modrinth"));
    assert_eq!(output.enrichment.provider_mod_id.as_deref(), Some("proj-1"));
    let icon = output.icon.expect("Modrinth icon returned");
    assert_eq!(icon.mime, "image/png");
    assert!(icon.source_url.as_deref().unwrap_or_default().contains("modrinth"));
}

#[test]
fn platform_hint_from_record_maps_only_known_providers() {
    let hint = PlatformHint::from_record("CurseForge", Some("42"), None, Some("99"), None).unwrap();
    assert_eq!(hint.provider, Provider::CurseForge);
    assert_eq!(hint.project_id.as_deref(), Some("42"));
    assert_eq!(hint.file_id.as_deref(), Some("99"));
    assert_eq!(hint.version_id, None);
    assert!(PlatformHint::from_record("github", Some("1"), None, None, None).is_none());
    assert!(PlatformHint::from_record("", None, None, None, None).is_none());
    // Empty ids are dropped rather than stored as empty strings.
    let hint = PlatformHint::from_record("modrinth", Some("  "), None, None, None).unwrap();
    assert_eq!(hint.project_id, None);
}

#[test]
fn cache_key_prefers_sha512_then_sha1_then_murmur() {
    let h = FileHashes { sha1: Some("aa".into()), sha512: Some("BB".into()), murmur2: Some(7) };
    assert_eq!(h.cache_key().unwrap(), "sha512:bb");
    let h = FileHashes { sha1: Some("AA".into()), sha512: None, murmur2: Some(7) };
    assert_eq!(h.cache_key().unwrap(), "sha1:aa");
    let h = FileHashes { sha1: None, sha512: None, murmur2: Some(7) };
    assert_eq!(h.cache_key().unwrap(), "murmur2:7");
}

#[test]
fn hashes_from_bytes_matches_known_values() {
    // sha1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
    let h = FileHashes::from_bytes(b"abc");
    assert_eq!(h.sha1.as_deref(), Some("a9993e364706816aba3e25717850c26c9cd0d89d"));
}
