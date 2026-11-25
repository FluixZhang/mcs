//! Read-only remote mod catalog, independent of instance/import/fetcher actions.
use crate::{config::ConfigStore, secret::{DynSecretStore, EnvSecretStore}};
use axum::{http::StatusCode, response::{IntoResponse, Response}, Json};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) mod budget;
mod acquisition;
mod assets;
mod http;
mod mapping;
mod operations;
pub mod query;
mod settings;
mod validation;
mod squaremap;
pub(crate) use squaremap::SQUAREMAP_PROJECT;
#[cfg(test)]
mod tests;

pub use query::Provider;
pub use settings::schema;

const METADATA_MAX_BYTES: usize = 8 * 1024 * 1024;
const JSON_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const JSON_CACHE_MAX_ENTRIES: usize = 128;
const ASSET_REGISTRY_MAX_ENTRIES: usize = 4096;
const IMAGE_MAX_BYTES: usize = 1024 * 1024;
const IMAGE_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
const IMAGE_CACHE_MAX_ENTRIES: usize = 64;
const IMAGE_CACHE_TTL_SECS: u64 = 300;
const WAIT_QUEUE_CAPACITY: usize = 32;
const WAIT_QUEUE_TIMEOUT_SECS: u64 = 5;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    pub status: StatusCode,
    pub message: &'static str,
    pub retry: Option<u64>,
}

impl Error {
    pub fn bad(message: &'static str) -> Self {
        Self { status: StatusCode::BAD_REQUEST, message, retry: None }
    }

    fn upstream() -> Self {
        Self { status: StatusCode::BAD_GATEWAY, message: "catalog_upstream_unavailable", retry: None }
    }

    fn unavailable() -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: "curseforge_key_not_configured", retry: None }
    }

    fn missing() -> Self {
        Self { status: StatusCode::NOT_FOUND, message: "catalog_not_found", retry: None }
    }

    fn busy() -> Self {
        Self { status: StatusCode::SERVICE_UNAVAILABLE, message: "catalog_busy", retry: Some(1) }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({"error": self.message, "retry_after": self.retry})),
        ).into_response();
        if let Some(seconds) = self.retry {
            response.headers_mut().insert("retry-after", seconds.to_string().parse().unwrap());
        }
        response
    }
}

struct CacheEntry {
    expires: Instant,
    bytes: Arc<[u8]>,
}

#[derive(Default)]
struct Memory {
    cache: HashMap<String, CacheEntry>,
    assets: HashMap<String, String>,
    images: HashMap<String, (Instant, String, Vec<u8>)>,
    cooldown: HashMap<Provider, Instant>,
}

#[derive(Clone)]
pub struct Catalog {
    store: Arc<dyn ConfigStore>,
    secrets: DynSecretStore,
    waiting: Arc<tokio::sync::Semaphore>,
    client: reqwest::Client,
    memory: Arc<Mutex<Memory>>,
    active: Arc<AtomicUsize>,
    acquisition_budget: Option<budget::AcquisitionBudget>,
    #[cfg(test)]
    test_origin: Option<String>,
}

struct Permit(Arc<AtomicUsize>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Catalog {
    pub fn new(store: Arc<dyn ConfigStore>) -> Self {
        Self::with_secret_store(store, Arc::new(EnvSecretStore::new()))
    }

    /// Tests inject an isolated secret source; production retains existing
    /// ConfigStore -> SecretStore/environment credential precedence.
    pub fn with_secret_store(store: Arc<dyn ConfigStore>, secrets: DynSecretStore) -> Self {
        Self {
            store,
            secrets,
            waiting: Arc::new(tokio::sync::Semaphore::new(WAIT_QUEUE_CAPACITY)),
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(10))
                .build()
                .expect("catalog HTTP client"),
            memory: Default::default(),
            active: Default::default(),
            acquisition_budget: None,
            #[cfg(test)]
            test_origin: None,
        }
    }

    async fn key(&self) -> Option<String> {
        let configured = self.store.get("fetcher", "curseforge_api_key").await.ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.trim().is_empty());
        configured.or_else(|| self.secrets.get_secret("curseforge_api_key").ok()
            .map(|secret| secret.expose_secret().to_owned())
            .filter(|value| !value.trim().is_empty()))
    }

    async fn ua(&self) -> String {
        self.store.get("fetcher", "user_agent").await.ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.is_empty() && reqwest::header::HeaderValue::from_str(value).is_ok())
            .unwrap_or_else(|| concat!("mcs-platform/", env!("CARGO_PKG_VERSION")).into())
    }

    #[allow(deprecated)] // fetch_update supports the declared Rust 1.89 MSRV.
    async fn permit(&self) -> Result<Permit> {
        // Only 32 tasks may wait; cancellation drops this queue reservation.
        let _waiting = self.waiting.try_acquire().map_err(|_| Error::busy())?;
        let maximum = self.setting("catalog_http_concurrency").await as usize;
        tokio::time::timeout(Duration::from_secs(WAIT_QUEUE_TIMEOUT_SECS), async {
            loop {
                let acquired = self.active.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |active| {
                    (active < maximum).then_some(active + 1)
                }).is_ok();
                if acquired {
                    // No await between increment and guard creation.
                    return Permit(self.active.clone());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.map_err(|_| Error::busy())
    }

    pub async fn available(&self, provider: Provider) -> bool {
        provider == Provider::Mr || self.key().await.is_some()
    }
}

#[cfg(test)]
pub(crate) struct TestSecrets(pub Option<&'static str>);

#[cfg(test)]
impl crate::secret::SecretStore for TestSecrets {
    fn get_secret(&self, key: &str) -> std::result::Result<crate::secret::SecretValue, crate::secret::SecretError> {
        self.0.map(crate::secret::SecretValue::new)
            .ok_or_else(|| crate::secret::SecretError::MissingSecret(key.into()))
    }
}

#[cfg(test)]
use assets::{image_magic, safe_icon};
#[cfg(test)]
use http::retry_after;
