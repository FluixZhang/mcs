use super::*;
use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
        }
    }
}

/// A normalized HTTP response. Header names are lower-cased.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("timeout")]
    Timeout,
    #[error("response exceeded the size cap")]
    TooLarge,
    #[error("network error: {0}")]
    Network(String),
}

/// Replaceable HTTP transport. Implementations MUST NOT follow redirects
/// automatically: asset redirects are validated hop-by-hop by this module.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, TransportError>;

    /// Bounded POST response. Production overrides with streaming enforcement;
    /// custom/mock transports also get a defensive returned-body check.
    async fn post_json_bounded(&self, url: &str, headers: &[(String,String)], body: &Value, max_bytes: u64) -> Result<HttpResponse, TransportError> {
        let response=self.post_json(url,headers,body).await?;
        if response.body.len() as u64 > max_bytes { return Err(TransportError::TooLarge); }
        Ok(response)
    }
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, TransportError>;
}

/// Production transport backed by `reqwest` (rustls, no auto-redirect).
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new(timeout: Duration) -> Result<Self, EnrichmentError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| EnrichmentError::Transport(error.to_string()))?;
        Ok(Self { client })
    }

    fn collect_headers(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
        headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    value.to_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }
}

fn map_reqwest_error(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout
    } else {
        TransportError::Network(error.to_string())
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, TransportError> {
        let mut request = self.client.post(url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request.json(body).send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let headers = Self::collect_headers(response.headers());
        let body = response.bytes().await.map_err(map_reqwest_error)?.to_vec();
        Ok(HttpResponse { status, headers, body })
    }

    async fn post_json_bounded(&self, url: &str, headers: &[(String,String)], body: &Value, max_bytes: u64) -> Result<HttpResponse, TransportError> {
        let mut request=self.client.post(url);
        for (name,value) in headers { request=request.header(name.as_str(),value.as_str()); }
        let response=request.json(body).send().await.map_err(map_reqwest_error)?;
        let status=response.status().as_u16();
        let headers=Self::collect_headers(response.headers());
        if response.content_length().is_some_and(|length| length > max_bytes) { return Err(TransportError::TooLarge); }
        let mut stream=response.bytes_stream(); let mut buffer=Vec::new();
        while let Some(chunk)=stream.next().await {
            let chunk=chunk.map_err(map_reqwest_error)?;
            if buffer.len() as u64 + chunk.len() as u64 > max_bytes { return Err(TransportError::TooLarge); }
            buffer.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {status,headers,body:buffer})
    }
    async fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        max_bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = request.send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let headers = Self::collect_headers(response.headers());
        if let Some(length) = response.content_length() {
            if length > max_bytes {
                return Err(TransportError::TooLarge);
            }
        }
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(map_reqwest_error)?;
            if buffer.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err(TransportError::TooLarge);
            }
            buffer.extend_from_slice(&chunk);
        }
        Ok(HttpResponse { status, headers, body: buffer })
    }
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

/// Provides the CurseForge API key. Core may adapt
/// `crate::secret::EnvSecretStore`; the built-in implementation mirrors the
/// candidate env-var names used by the existing fetchers. A key is never logged
/// or serialized by this module.
pub trait ApiKeyProvider: Send + Sync {
    fn curseforge_api_key(&self) -> Option<String>;
}

/// Reads the CurseForge key from the environment (same candidates as
/// `crate::secret::EnvSecretStore`).
#[derive(Debug, Default, Clone, Copy)]
pub struct EnvApiKeyProvider;

impl ApiKeyProvider for EnvApiKeyProvider {
    fn curseforge_api_key(&self) -> Option<String> {
        for name in ["CURSE_FORGE_API_KEY", "CURSEFORGE_API_KEY"] {
            if let Ok(value) = std::env::var(name) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// DNS guard
// ---------------------------------------------------------------------------

/// Resolves a host to socket addresses so the SSRF guard can reject internal
/// targets and DNS-rebinding tricks. Tests inject a deterministic resolver.
#[async_trait]
pub trait DnsResolver: Send + Sync {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String>;
}

/// Production resolver using the system resolver via `tokio`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

#[async_trait]
impl DnsResolver for SystemDnsResolver {
    async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        let addrs = tokio::net::lookup_host((host, 443u16))
            .await
            .map_err(|error| error.to_string())?
            .map(|addr| addr.ip())
            .collect::<Vec<_>>();
        if addrs.is_empty() {
            return Err("no addresses".to_string());
        }
        Ok(addrs)
    }
}

/// True for addresses that an outbound asset fetch must never reach.
pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_documentation()
                // Carrier-grade NAT 100.64.0.0/10
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
                // Benchmarking 198.18.0.0/15
                || (v4.octets()[0] == 198 && (18..20).contains(&v4.octets()[1]))
                // 240.0.0.0/4 reserved
                || v4.octets()[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

// ---------------------------------------------------------------------------
// Asset URL policy
// ---------------------------------------------------------------------------

/// Host allowlist + transport limits for outbound asset requests.
#[derive(Debug, Clone)]
pub struct AssetPolicy {
    pub allowed_hosts: Vec<String>,
    pub max_redirects: usize,
    pub max_bytes: u64,
}

impl AssetPolicy {
    fn host_allowed(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        self.allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&host))
    }
}

/// A validated absolute URL plus its lower-cased host.
#[derive(Debug, Clone)]
pub struct ValidatedUrl {
    pub url: reqwest::Url,
    pub host: String,
}

impl ValidatedUrl {
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }
}

/// Validate an asset URL against the policy. Rejects: non-HTTPS, userinfo,
/// non-default ports, fragments and hosts outside the allowlist.
pub fn validate_asset_url(raw: &str, policy: &AssetPolicy) -> Result<ValidatedUrl, EnrichmentError> {
    // Parse with a base so relative-ish inputs fail cleanly rather than panic.
    let url = reqwest::Url::parse(raw).map_err(|_| EnrichmentError::Asset("unparseable URL".into()))?;
    if url.scheme() != "https" {
        return Err(EnrichmentError::Asset("asset URL must use HTTPS".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(EnrichmentError::Asset("asset URL must not carry credentials".into()));
    }
    if url.fragment().is_some() {
        return Err(EnrichmentError::Asset("asset URL must not carry a fragment".into()));
    }
    let port_ok = matches!(url.port(), None | Some(443));
    if !port_ok {
        return Err(EnrichmentError::Asset("asset URL must use the default HTTPS port".into()));
    }
    let host = url
        .host_str()
        .ok_or_else(|| EnrichmentError::Asset("asset URL has no host".into()))?
        .to_ascii_lowercase();
    if !policy.host_allowed(&host) {
        return Err(EnrichmentError::Asset(format!("host '{host}' is not on the asset CDN allowlist")));
    }
    Ok(ValidatedUrl { url, host })
}

// ---------------------------------------------------------------------------
// Image validation
// ---------------------------------------------------------------------------

/// Sniff an image MIME type from magic bytes. Returns `None` for anything that
/// is not PNG/JPEG/WebP/GIF (SVG, HTML, JSON, …).
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    None
}

pub(super) fn extension_for_mime(mime: &str) -> Option<&'static str> {
    ASSET_EXTS.iter().find(|(_, m)| *m == mime).map(|(ext, _)| *ext)
}
