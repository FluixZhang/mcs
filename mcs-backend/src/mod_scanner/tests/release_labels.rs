use super::*;
use crate::{
    mod_enrichment::{
        EnrichmentConfig, EnrichmentService, HttpResponse, HttpTransport, Provider, ProviderMatch,
        ReleaseCache, TransportError,
    },
    mod_platform::{DependencyKind, ExactFileMetadata, PlatformDependency},
};
use serde_json::{json, Value};
use std::sync::atomic::AtomicUsize;

#[derive(Default)]
struct Transport {
    batches: Mutex<Vec<Vec<String>>>,
    active: AtomicUsize,
    peak: AtomicUsize,
}
#[async_trait]
impl HttpTransport for Transport {
    async fn post_json(
        &self,
        _: &str,
        _: &[(String, String)],
        _: &Value,
    ) -> Result<HttpResponse, TransportError> {
        panic!("unexpected POST")
    }
    async fn get(
        &self,
        url: &str,
        _: &[(String, String)],
        _: u64,
    ) -> Result<HttpResponse, TransportError> {
        let url = reqwest::Url::parse(url).unwrap();
        assert_eq!(url.path(), "/v2/versions");
        let ids: Vec<String> =
            serde_json::from_str(&url.query_pairs().find(|(k, _)| k == "ids").unwrap().1).unwrap();
        self.batches.lock().unwrap().push(ids.clone());
        self.peak.fetch_max(
            self.active.fetch_add(1, Ordering::SeqCst) + 1,
            Ordering::SeqCst,
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        let fail = ids.iter().any(|id| id == "v99");
        let rows:Vec<_>=ids.iter().filter(|id|id.as_str()!="v0").map(|id|json!({"id":id,"project_id":"target","version_number":format!("release {id}")})).collect();
        Ok(HttpResponse {
            status: if fail { 500 } else { 200 },
            headers: vec![],
            body: serde_json::to_vec(&rows).unwrap(),
        })
    }
}
struct Adapter {
    native: EnrichmentService,
    mods: PathBuf,
    files: AtomicUsize,
}
#[async_trait]
impl ModEnrichment for Adapter {
    async fn enrich_release_labels(&self, cache: ReleaseCache) -> ReleaseCache {
        self.native.refresh_release_labels(cache).await
    }
    async fn enrich_file(&self, input: EnrichmentInput) -> Result<EnrichmentOutput, String> {
        self.files.fetch_add(1, Ordering::SeqCst);
        let is_root = input.file == "root.jar";
        let deps = if is_root {
            (0..200)
                .map(|i| PlatformDependency {
                    project_id: Some("target".into()),
                    version_id: Some(format!("v{i}")),
                    kind: DependencyKind::Required,
                })
                .collect()
        } else {
            vec![]
        };
        let matched = ProviderMatch {
            provider: Provider::Modrinth,
            project_id: (if is_root { "root" } else { "target" }).into(),
            version_id: Some(if is_root { "source" } else { "local" }.into()),
            exact_file: Some(ExactFileMetadata {
                size: Some(self.mods.join(input.file).metadata().unwrap().len()),
                sha1: Some(input.sha1),
                dependencies: Some(deps),
                ..Default::default()
            }),
            ..Default::default()
        };
        Ok(EnrichmentOutput {
            enrichment: Enrichment {
                file_metadata: vec![matched],
                checked_ms: Some(now_ms()),
                ..Default::default()
            },
            icon: None,
        })
    }
}
#[tokio::test]
async fn release_labels_backfill_untouched_inventory_batch_all_ids_and_cache_misses_and_errors() {
    let mut h = Harness::new();
    let mut cfg = EnrichmentConfig::new(&h.root);
    cfg.max_batch = 32;
    cfg.concurrency = 2;
    cfg.max_retries = 0;
    let transport = Arc::new(Transport::default());
    let adapter = Arc::new(Adapter {
        native: EnrichmentService::new(cfg)
            .unwrap()
            .with_transport(transport.clone()),
        files: AtomicUsize::new(0),
        mods: h.mods.clone(),
    });
    h.scanner = h.scanner.with_enrichment(adapter.clone());
    for id in ["root", "local"] {
        write_jar(
            &h.mods,
            &format!("{id}.jar"),
            &[("fabric.mod.json", &fabric(id, "1"))],
        );
    }
    h.scan(ScanMode::Full).await;
    h.scan(ScanMode::Incremental).await;
    let file_calls = adapter.files.load(Ordering::SeqCst);
    assert!(h
        .files()
        .await
        .iter()
        .all(|r| r.enrichment.file_metadata[0].release_labels.is_empty()));
    assert!(transport.batches.lock().unwrap().is_empty());
    h.scan(ScanMode::Sync).await;
    let rows = h.files().await;
    let labels = |filename: &str| {
        rows.iter()
            .find(|r| r.file == filename)
            .unwrap()
            .enrichment
            .file_metadata[0]
            .release_labels
            .clone()
    };
    let cache = labels("root.jar");
    assert_eq!(cache.len(), 200);
    assert_eq!(cache["v3"].number("v3", Some("target")), Some("release v3"));
    for id in ["v0", "v99"] {
        assert!(cache[id].version_number.is_none());
        assert!(cache[id].retry_after_ms > cache[id].checked_ms);
    }
    assert_eq!(
        labels("local.jar")["local"].number("local", Some("target")),
        Some("release local")
    );
    h.scan(ScanMode::Sync).await;
    assert_eq!(adapter.files.load(Ordering::SeqCst), file_calls);
    h.scan(ScanMode::Incremental).await;
    let rows = h.files().await;
    assert_eq!(
        rows.iter()
            .find(|r| r.file == "root.jar")
            .unwrap()
            .enrichment
            .file_metadata[0]
            .release_labels,
        cache
    );
    let calls = transport.batches.lock().unwrap();
    assert_eq!(calls.len(), 7);
    assert!(calls.iter().all(|batch| batch.len() <= 32));
    assert_eq!(calls.iter().flatten().count(), 201);
    assert_eq!(transport.peak.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn release_labels_cancellation_drops_every_active_request() {
    struct Block(AtomicUsize);
    struct Active<'a>(&'a AtomicUsize);
    impl Drop for Active<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    #[async_trait]
    impl HttpTransport for Block {
        async fn post_json(
            &self,
            _: &str,
            _: &[(String, String)],
            _: &Value,
        ) -> Result<HttpResponse, TransportError> {
            unreachable!()
        }
        async fn get(
            &self,
            _: &str,
            _: &[(String, String)],
            _: u64,
        ) -> Result<HttpResponse, TransportError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let _active = Active(&self.0);
            std::future::pending().await
        }
    }
    let h = Harness::new();
    let mut cfg = EnrichmentConfig::new(&h.root);
    cfg.max_batch = 1;
    cfg.concurrency = 2;
    let block = Arc::new(Block(AtomicUsize::new(0)));
    let service = EnrichmentService::new(cfg)
        .unwrap()
        .with_transport(block.clone());
    let mut task = Box::pin(
        service.refresh_release_labels(
            (0..5)
                .map(|id| (id.to_string(), Default::default()))
                .collect(),
        ),
    );
    tokio::select! { _=&mut task=>panic!("unexpected completion"),_ = tokio::time::sleep(std::time::Duration::from_millis(50))=>{} }
    assert_eq!(block.0.load(Ordering::SeqCst), 2);
    drop(task);
    assert_eq!(block.0.load(Ordering::SeqCst), 0);
}
