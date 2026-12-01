//! Operations API: a classified, editable configuration view and modpack update
//! checks.
//!
//! Both routes are mounted behind [`crate::auth::protected_router`].
//! `GET /api/config` returns a rich view built from the process-wide
//! [`ConfigStore`] shared with the fetcher and installer, plus the
//! administrator-owned application/auth settings. `PUT /api/config` validates a
//! batch of updates against the same schemas and persists them through the
//! durable store, so an accepted edit is observed at runtime by the fetcher
//! (base URLs, timeouts, cache settings) and the installer (limits, loader
//! timeout) without a restart.
//!
//! Classification is centralised in [`config_policy`]: secret fields are always
//! sensitive and never returned, and keys that would break access or move data
//! are read-only with a concrete human reason. Environment overrides are
//! reported via the real variable names the process reads.

use crate::application::{AppError, Application, ApplicationConfig};
use crate::auth::{self, Authenticator};
use crate::bridge::artifact::BridgeArtifactConfig;
use crate::config::{
    validate_field_value, ConfigFieldDef, ConfigFieldType, ConfigStore, ConfigValue,
    ConfigurableComponent,
};
use crate::fetcher::{
    ArtifactCacheStore, ArtifactFetcher, ArtifactFetcherConfigDef, DiskCasArtifactCache,
    ReqwestModpackFetcher,
};
use crate::instance::ModpackUpdateNotice;
use crate::installer::InstallerConfigDef;
use crate::secret::{EnvSecretStore, SecretStore};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

mod config_size;
mod modpack_installations;
/// JSON bodies for this router are tiny; keep the default small.
const JSON_BODY_LIMIT: usize = 64 * 1024;
/// CurseForge credential key as understood by [`EnvSecretStore`].
const CURSEFORGE_SECRET_KEY: &str = "curseforge_api_key";

/// Typed numeric/string bounds. Serialized as a bare object (untagged) so the
/// keys keep a stable `min`/`max` order rather than a sorted map.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ConfigBounds {
    Integer { min: Option<i64>, max: Option<i64> },
    Float { min: Option<f64>, max: Option<f64> },
    String { min_len: Option<usize>, max_len: Option<usize> },
}

/// One classified configuration entry. `value` is `null` for a sensitive field:
/// the real value never leaves the store, only its presence via `source`.
#[derive(Debug, Serialize)]
struct ConfigEntry {
    key: String,
    label: String,
    description: String,
    group: String,
    #[serde(rename = "type")]
    field_type: &'static str,
    value: Option<Value>,
    default: Option<Value>,
    source: &'static str,
    mutable: bool,
    readonly_reason: Option<String>,
    env_var: Option<String>,
    requires_restart: bool,
    sensitive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<config_size::SizeView>,
    bounds: Option<ConfigBounds>,
    options: Option<Vec<String>>,
}

/// A labelled group of configuration entries.
#[derive(Debug, Serialize)]
struct ConfigGroup {
    id: String,
    label: String,
    entries: Vec<ConfigEntry>,
}

/// The full configuration view.
#[derive(Debug, Serialize)]
struct ConfigView {
    groups: Vec<ConfigGroup>,
}

/// Validated origin used by local session authentication.
#[derive(Debug, Clone)]
struct AuthView {
    allowed_origin: String,
}

/// Shared state for the routes. Constructed once at router build time so the
/// environment is read a single time and tests can inject values.
struct OpsState {
    app: Arc<Application>,
    fetcher: Arc<dyn ArtifactFetcher>,
    auth: AuthView,
    /// The process-wide component configuration store shared with the fetcher
    /// and installer. The view is built from whatever namespaces are registered.
    config_store: Arc<dyn ConfigStore>,
    /// Environment-backed secret presence, keyed by secret name. Used only to
    /// report whether a secret is configured; the value itself is never read.
    env_secrets: HashMap<String, bool>,
}

impl OpsState {
    fn from_env(app: Arc<Application>, origin: String, config_store: Arc<dyn ConfigStore>) -> Self {
        let auth = AuthView { allowed_origin:origin };
        // Presence only: the secret value is never read into the view.
        let mut env_secrets = HashMap::new();
        env_secrets.insert(
            CURSEFORGE_SECRET_KEY.to_string(),
            EnvSecretStore::new().get_secret(CURSEFORGE_SECRET_KEY).is_ok(),
        );
        env_secrets.insert(
            "github_api_token".to_string(),
            EnvSecretStore::new()
                .get_secret("mcs_github_token")
                .or_else(|_| EnvSecretStore::new().get_secret("github_token"))
                .is_ok(),
        );
        let fetcher = build_fetcher(&app, config_store.clone());
        Self {
            app,
            fetcher,
            auth,
            config_store,
            env_secrets,
        }
    }
}

/// Register the built-in component schemas (fetcher, installer, bridge
/// artifacts) into a [`ConfigStore`]. [`Application`] already does this at
/// startup; the helper remains for callers that wire their own store.
pub async fn register_default_schemas(store: &dyn ConfigStore) {
    use crate::api_mods::operations::watch;
    let _ = store.register_schema(watch::NAMESPACE, watch::schema()).await;
    let _ = store.register_schema(crate::relation_settings::NAMESPACE, crate::relation_settings::schema()).await;
    let _ = store
        .register_schema(
            ArtifactFetcherConfigDef.namespace(),
            ArtifactFetcherConfigDef.config_schema(),
        )
        .await;
    let _ = store
        .register_schema(
            InstallerConfigDef.namespace(),
            InstallerConfigDef.config_schema(),
        )
        .await;
    let _ = store
        .register_schema(
            BridgeArtifactConfig::NAMESPACE,
            BridgeArtifactConfig::schema(),
        )
        .await;
    let _ = store
        .register_schema(
            crate::bridge::artifact::BRIDGE_VALIDATION_NAMESPACE,
            crate::bridge::artifact::bridge_validation_config_schema(),
        )
        .await;
    let _ = store
        .register_schema(
            crate::server_metadata::CONFIG_NAMESPACE,
            crate::server_metadata::config::schema(),
        )
        .await;
}

/// A real CAS-backed fetcher, matching the construction used by the imports API.
/// It reads the very same shared store as the config view.
fn build_fetcher(app: &Application, config_store: Arc<dyn ConfigStore>) -> Arc<dyn ArtifactFetcher> {
    let data_root = app.config().data_root();
    let cache = Arc::new(DiskCasArtifactCache::new(data_root.join("cache/cas")));
    Arc::new(ReqwestModpackFetcher::new(
        config_store,
        Some(cache as Arc<dyn ArtifactCacheStore>),
    ))
}

/// The explicit, single-place classification policy for every configuration key.
///
/// * A `Secret` field is always sensitive and never editable: the value is not
///   returned at all.
/// * Administrator-owned keys that would break access or move data are
///   read-only with a concrete reason, even though they are not store-backed.
/// * Any `Path`-typed key belongs to the running layout and is read-only.
/// * Everything else is editable.
///
/// `field_type` is `None` for the synthetic application/auth keys, which are
/// still classified by the explicit namespace/key table below.
struct ConfigPolicy {
    mutable: bool,
    readonly_reason: Option<&'static str>,
    env_var: Option<&'static str>,
    sensitive: bool,
}

fn config_policy(namespace: &str, key: &str, field_type: Option<&ConfigFieldType>) -> ConfigPolicy {
    // 1. Secrets are always sensitive, never returned and never editable.
    if matches!(field_type, Some(ConfigFieldType::Secret)) {
        return ConfigPolicy {
            mutable: false,
            readonly_reason: Some("敏感凭据仅可通过环境变量设置，界面不返回其值"),
            env_var: secret_env_var(namespace, key),
            sensitive: true,
        };
    }
    // 2. Administrator-owned keys that would break access or move data.
    let explicit = match (namespace, key) {
        ("application", "database_path") => Some((
            false,
            "修改后应用将无法访问现有数据库",
            Some("MCS_DATA_PATH"),
        )),
        ("application", "instances_root") => Some((
            false,
            "修改后需迁移数据并重启",
            Some("MCS_DATA_PATH"),
        )),
        ("application", "java_roots") => Some((
            false,
            "修改后需迁移数据并重启",
            Some("MCS_DATA_PATH"),
        )),
        ("auth", "allowed_origin") => Some((
            false,
            "仅可通过环境变量设置",
            Some("MCS_ALLOWED_ORIGIN"),
        )),
        ("bridge_artifacts", "store_dir") => Some((
            false,
            "路径属于运行布局，修改后需迁移数据并重启",
            Some("MCS_DATA_PATH"),
        )),
        _ => None,
    };
    if let Some((_, reason, env_var)) = explicit {
        return ConfigPolicy {
            mutable: false,
            readonly_reason: Some(reason),
            env_var,
            sensitive: false,
        };
    }
    // 3. Any path-typed key is part of the running layout and is read-only.
    if matches!(field_type, Some(ConfigFieldType::Path)) {
        return ConfigPolicy {
            mutable: false,
            readonly_reason: Some("路径属于运行布局，修改后需迁移数据并重启"),
            env_var: None,
            sensitive: false,
        };
    }
    ConfigPolicy {
        mutable: true,
        readonly_reason: None,
        env_var: None,
        sensitive: false,
    }
}

/// The real environment variable that can supply a secret. Verified against the
/// code that reads the environment ([`EnvSecretStore`]).
fn secret_env_var(namespace: &str, key: &str) -> Option<&'static str> {
    match (namespace, key) {
        ("fetcher", "curseforge_api_key") => Some("CURSEFORGE_API_KEY"),
        ("server_metadata", "github_api_token") => Some("MCS_GITHUB_TOKEN"),
        _ => None,
    }
}

/// Human-readable, user-facing label for a namespace.
fn group_label(namespace: &str) -> String {
    match namespace {
        "application" => "应用".into(),
        "auth" => "认证".into(),
        "fetcher" => "外部资产与元数据拉取器".into(),
        "installer" => "服务端安装引擎".into(),
        "bridge" => "Bridge IPC".into(),
        "bridge_artifacts" => "Bridge 制品库".into(),
        "bridge_validation" => "Bridge 验证实验室".into(),
        "server_metadata" => "服务端版本元数据".into(),
        crate::api_mods::operations::watch::NAMESPACE => "模组目录监测".into(),
        crate::relation_settings::NAMESPACE => crate::relation_settings::LABEL.into(),
        other => other.to_string(),
    }
}

/// Stable string name for a field type.
fn type_name(field_type: &ConfigFieldType) -> &'static str {
    match field_type {
        ConfigFieldType::Boolean => "boolean",
        ConfigFieldType::Integer { .. } => "integer",
        ConfigFieldType::Float { .. } => "float",
        ConfigFieldType::String { .. } => "string",
        ConfigFieldType::Enum { .. } => "enum",
        ConfigFieldType::Secret => "secret",
        ConfigFieldType::Path => "path",
    }
}

/// Bounds object for the numeric/string types, or `None` when unbounded.
fn bounds_of(field_type: &ConfigFieldType) -> Option<ConfigBounds> {
    match field_type {
        ConfigFieldType::Integer { min, max } => Some(ConfigBounds::Integer {
            min: *min,
            max: *max,
        }),
        ConfigFieldType::Float { min, max } => Some(ConfigBounds::Float {
            min: *min,
            max: *max,
        }),
        ConfigFieldType::String { min_len, max_len } => Some(ConfigBounds::String {
            min_len: *min_len,
            max_len: *max_len,
        }),
        _ => None,
    }
}

/// Enum options, or `null` for every other type.
fn options_of(field_type: &ConfigFieldType) -> Option<Vec<String>> {
    match field_type {
        ConfigFieldType::Enum { options } => Some(options.clone()),
        _ => None,
    }
}

/// Convert a typed value to its JSON representation.
fn value_to_json(value: &ConfigValue) -> Value {
    match value {
        ConfigValue::Boolean(flag) => json!(flag),
        ConfigValue::Integer(number) => json!(number),
        ConfigValue::Float(number) => json!(number),
        ConfigValue::String(text) => json!(text),
    }
}

/// Build one entry for a store-backed schema field. `effective` is the masked
/// value from the store's export, so a secret is never read in the clear.
fn build_entry(
    namespace: &str,
    field: &ConfigFieldDef,
    effective: &ConfigValue,
    env_secrets: &HashMap<String, bool>,
) -> ConfigEntry {
    let policy = config_policy(namespace, &field.key, Some(&field.field_type));
    if policy.sensitive {
        let masked_default = field.default_value.masked();
        let store_present = effective != &masked_default;
        let env_present = *env_secrets.get(&field.key).unwrap_or(&false);
        let source = if store_present {
            "override"
        } else if env_present {
            "env"
        } else {
            "default"
        };
        return ConfigEntry {
            key: field.key.clone(),
            label: field.label.clone(),
            description: field.description.clone(),
            group: field.group.clone(),
            field_type: type_name(&field.field_type),
            value: None,
            default: None,
            source,
            mutable: false,
            readonly_reason: policy.readonly_reason.map(str::to_string),
            env_var: policy.env_var.map(str::to_string),
            requires_restart: field.requires_restart,
            sensitive: true,
            size: None,
            bounds: bounds_of(&field.field_type),
            options: options_of(&field.field_type),
        };
    }
    let source = if effective == &field.default_value {
        "default"
    } else {
        "override"
    };
    ConfigEntry {
        key: field.key.clone(),
        label: field.label.clone(),
        description: field.description.clone(),
        group: field.group.clone(),
        field_type: type_name(&field.field_type),
        value: Some(value_to_json(effective)),
        default: Some(value_to_json(&field.default_value)),
        source,
        mutable: policy.mutable,
        readonly_reason: policy.readonly_reason.map(str::to_string),
        env_var: policy.env_var.map(str::to_string),
        requires_restart: field.requires_restart,
        sensitive: false,
        size: config_size::view(namespace, field, effective),
        bounds: bounds_of(&field.field_type),
        options: options_of(&field.field_type),
    }
}

/// Build one read-only entry for an administrator-owned key that is not part of
/// a registered schema.
fn readonly_synthetic(
    namespace: &str,
    key: &str,
    label: &str,
    description: &str,
    field_type: &'static str,
    value: Option<Value>,
) -> ConfigEntry {
    let policy = config_policy(namespace, key, None);
    ConfigEntry {
        key: key.into(),
        label: label.into(),
        description: description.into(),
        group: group_label(namespace),
        field_type,
        value,
        default: None,
        source: "env",
        mutable: false,
        readonly_reason: policy.readonly_reason.map(str::to_string),
        env_var: policy.env_var.map(str::to_string),
        requires_restart: true,
        sensitive: false,
        size: None,
        bounds: None,
        options: None,
    }
}

/// Build the full configuration view from the shared store plus the
/// process-owned application and auth settings. Namespaces are enumerated
/// through the store's *masked* export, so raw secret material never enters this
/// module; each namespace is then resolved through its schema.
async fn build_config_view(
    store: &dyn ConfigStore,
    config: &ApplicationConfig,
    auth: &AuthView,
    env_secrets: &HashMap<String, bool>,
) -> ConfigView {
    let path_value = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let application = ConfigGroup {
        id: "application".into(),
        label: group_label("application"),
        entries: vec![
            readonly_synthetic(
                "application",
                "database_path",
                "数据库文件",
                "应用状态数据库 (SQLite) 的绝对路径",
                "path",
                Some(json!(path_value(&config.database_path))),
            ),
            readonly_synthetic(
                "application",
                "instances_root",
                "实例根目录",
                "所有托管服务端实例的根目录",
                "path",
                Some(json!(path_value(&config.instances_root))),
            ),
            readonly_synthetic(
                "application",
                "java_roots",
                "Java 运行时根目录",
                "用于发现托管 Java 的绝对目录列表",
                "path",
                Some(json!(config
                    .java_roots
                    .iter()
                    .map(|root| path_value(root))
                    .collect::<Vec<_>>()
                    .join(":"))),
            ),
        ],
    };
    let auth_group = ConfigGroup {
        id: "auth".into(),
        label: group_label("auth"),
        entries: vec![
            readonly_synthetic(
                "auth",
                "allowed_origin",
                "允许的来源 (Origin)",
                "写操作与 WebSocket 校验的来源（* 表示不限制域名与协议，也可设为精确 http(s)://host[:port]）",
                "string",
                Some(json!(auth.allowed_origin)),
            ),
        ],
    };
    let mut groups = vec![application, auth_group];

    if let Ok(exported) = store.export_all(true).await {
        let mut namespaces: Vec<&String> = exported.keys().collect();
        namespaces.sort();
        for namespace in namespaces {
            if namespace == "application" || namespace == "auth" {
                continue;
            }
            let mut fields = match store.get_schema(namespace).await {
                Ok(fields) => fields,
                // Unreachable namespace: omit it instead of inventing values.
                Err(_) => continue,
            };
            fields.sort_by(|left, right| left.key.cmp(&right.key));
            let values = exported.get(namespace);
            let mut entries = Vec::with_capacity(fields.len());
            for field in &fields {
                // Legacy store_dir overrides are inert, including in the effective-settings view.
                if namespace == "bridge_artifacts" && field.key == "store_dir" {
                    entries.push(readonly_synthetic(namespace, &field.key, &field.label, &field.description,
                        "path", Some(json!(path_value(&config.data_root().join("bridge-artifacts"))))));
                    continue;
                }
                let effective = values
                    .and_then(|map| map.get(&field.key))
                    .cloned()
                    .unwrap_or_else(|| field.default_value.clone());
                entries.push(build_entry(namespace, field, &effective, env_secrets));
            }
            groups.push(ConfigGroup {
                id: namespace.clone(),
                label: group_label(namespace),
                entries,
            });
        }
    }

    ConfigView { groups }
}

/// `GET /api/config`: the classified, editable running configuration.
async fn get_config(State(state): State<Arc<OpsState>>) -> Json<ConfigView> {
    Json(
        build_config_view(
            state.config_store.as_ref(),
            state.app.config(),
            &state.auth,
            &state.env_secrets,
        )
        .await,
    )
}

/// One update in a `PUT /api/config` request.
#[derive(Debug, Deserialize)]
struct ConfigUpdate {
    namespace: String,
    key: String,
    value: Value,
}

/// Batch update body.
#[derive(Debug, Deserialize)]
struct ConfigUpdateRequest {
    #[serde(default)]
    updates: Vec<ConfigUpdate>,
}

fn readonly_error(namespace: &str, key: &str, reason: Option<&str>) -> ApiError {
    let reason = reason.unwrap_or("此配置项为只读");
    ApiError(AppError::Conflict(format!(
        "配置项 '{namespace}.{key}' 只读：{reason}"
    )))
}

/// Validate one update against the schema and policy *without* writing it.
/// Returns the strongly-typed value to persist, or the correct 400/409 error.
async fn prepare_update(
    store: &dyn ConfigStore,
    update: &ConfigUpdate,
) -> Result<ConfigValue, ApiError> {
    // Administrator-owned namespaces are not store-backed but are still
    // read-only; an unknown key there is simply unknown.
    if matches!(update.namespace.as_str(), "application" | "auth") {
        let policy = config_policy(&update.namespace, &update.key, None);
        if !policy.mutable {
            return Err(readonly_error(
                &update.namespace,
                &update.key,
                policy.readonly_reason,
            ));
        }
        return Err(ApiError(AppError::Invalid(format!(
            "未知配置项 '{}.{}'",
            update.namespace, update.key
        ))));
    }
    let fields = store.get_schema(&update.namespace).await.map_err(|_| {
        ApiError(AppError::Invalid(format!(
            "未知配置命名空间 '{}'",
            update.namespace
        )))
    })?;
    let field = fields
        .iter()
        .find(|field| field.key == update.key)
        .ok_or_else(|| {
            ApiError(AppError::Invalid(format!(
                "未知配置项 '{}.{}'",
                update.namespace, update.key
            )))
        })?;
    let policy = config_policy(&update.namespace, &update.key, Some(&field.field_type));
    if policy.sensitive || !policy.mutable {
        return Err(readonly_error(
            &update.namespace,
            &update.key,
            policy.readonly_reason,
        ));
    }
    let value: ConfigValue = serde_json::from_value(update.value.clone()).map_err(|_| {
        ApiError(AppError::Invalid(format!(
            "配置项 '{}.{}' 的值类型不匹配",
            update.namespace, update.key
        )))
    })?;
    let value = match (config_size::base_unit(&update.namespace, &update.key), &value) {
        (Some(unit), ConfigValue::String(text)) => ConfigValue::Integer(
            config_size::parse(text, unit).map_err(|reason| ApiError(AppError::Invalid(
                format!("配置项 '{}.{}'：{reason}", update.namespace, update.key)
            )))?,
        ),
        _ => value,
    };
    validate_field_value(field, &value)
        .map_err(|error| ApiError(AppError::Invalid(error.to_string())))?;
    Ok(value)
}

/// `PUT /api/config`: validate a batch, persist it through the durable store,
/// then return the refreshed view in the same shape as `GET /api/config`.
async fn put_config(
    State(state): State<Arc<OpsState>>,
    payload: Result<Json<ConfigUpdateRequest>, JsonRejection>,
) -> Result<Json<ConfigView>, ApiError> {
    let Json(request) = payload.map_err(|error| ApiError(AppError::Invalid(error.body_text())))?;
    // Validate the whole batch before writing anything: a rejected entry must
    // never leave a partial update behind.
    let mut prepared = Vec::with_capacity(request.updates.len());
    for update in &request.updates {
        let value = prepare_update(state.config_store.as_ref(), update).await?;
        prepared.push((update.namespace.clone(), update.key.clone(), value));
    }
    for (namespace, key, value) in prepared {
        state
            .config_store
            .set(&namespace, &key, value)
            .await
            .map_err(|error| {
                tracing::error!(%error, namespace, key, "Config persistence failed");
                ApiError(AppError::Unavailable)
            })?;
    }
    let view = build_config_view(
        state.config_store.as_ref(),
        state.app.config(),
        &state.auth,
        &state.env_secrets,
    )
    .await;
    Ok(Json(view))
}

/// `GET /api/instances/:id/update`: the modpack update notice, `null` when the
/// instance has no recorded modpack provenance, or 404 when it does not exist.
async fn get_instance_update(
    State(state): State<Arc<OpsState>>,
    Path(id): Path<String>,
) -> Result<Json<Option<ModpackUpdateNotice>>, ApiError> {
    let notice = state.app.check_for_update(&id, state.fetcher.as_ref()).await?;
    Ok(Json(notice))
}

struct ApiError(AppError);
impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ApiError").field(&self.0).finish()
    }
}
impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            AppError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            AppError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AppError::Conflict(_) => (StatusCode::CONFLICT, "state_conflict"),
            AppError::Preflight(_) => (StatusCode::UNPROCESSABLE_ENTITY, "preflight_failed"),
            AppError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "application_unavailable"),
        };
        (
            status,
            Json(json!({"error": code, "message": self.0.to_string()})),
        )
            .into_response()
    }
}

/// Protected configuration and update routes. The parent router mounts this.
///
/// The configuration store is the one owned by [`Application`], so the view and
/// the fetcher/installer all read and write the same durable state.
pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let config_store = app.config_store();
    let state = Arc::new(OpsState::from_env(app, origin.clone(), config_store));
    routes(state, authenticator, origin)
}

/// Mount the routes against a caller-owned shared [`ConfigStore`]. The store
/// keeps whatever schemas it was registered with; this module never mutates it
/// except through an explicit `PUT /api/config`.
pub fn router_with_store(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
    config_store: Arc<dyn ConfigStore>,
) -> Router {
    let state = Arc::new(OpsState::from_env(app, origin.clone(), config_store));
    routes(state, authenticator, origin)
}

fn routes(state: Arc<OpsState>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let routes = Router::new()
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/instances/:id/update", get(get_instance_update))
        .route("/api/instances/:id/modpack/installations", get(modpack_installations::handler))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{ApplicationStore, ProcessInspector, SqliteStore, StoredInstance};
    use crate::auth::{Actor, AuthError};
    use crate::config::{ConfigFieldDef, FileConfigStore, InMemoryConfigStore};
    use crate::fetcher::MockModpackFetcher;
    use crate::instance::{InstanceMetadata, InstanceState, ModpackOriginInfo};
    use crate::installer::types::LaunchSpec;
    use crate::modpack::{
        ModLoaderType, ModpackDetail, ModpackFile, ModpackProvider, ModpackSummary,
        ModpackVersionSummary, ReleaseChannel, ServerPackKind,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;

    struct NoopInspector;
    impl ProcessInspector for NoopInspector {
        fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
            Ok(())
        }
        fn identity(&self, _: u32) -> Option<String> {
            None
        }
    }

    fn metadata(
        id: &str,
        dir: &std::path::Path,
        java: &std::path::Path,
        origin: Option<ModpackOriginInfo>,
    ) -> InstanceMetadata {
        InstanceMetadata {
            id: id.into(),
            name: id.into(),
            mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::NeoForge),
            loader_version: None,
            instance_dir: dir.to_path_buf(),
            launch_spec: LaunchSpec {
                working_dir: dir.to_path_buf(),
                java_path: java.to_path_buf(),
                jvm_args: vec!["-jar".into(), "server.jar".into()],
                env: HashMap::new(),
            },
            jvm_options: None,
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: origin,
            created_at: "1".into(),
            updated_at: "1".into(),
        }
    }

    /// An application with one modpack instance (`pack`) and one base instance
    /// (`base`), seeded directly through the store so no Java probe or network is
    /// needed. The application owns a durable config store under the temp root.
    async fn application_with_instances() -> (Arc<Application>, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let instances_root = root.join("instances");
        let java_root = root.join("java");
        std::fs::create_dir_all(&instances_root).unwrap();
        std::fs::create_dir_all(&java_root).unwrap();
        let java = java_root.join("java");
        std::fs::write(&java, b"#!/bin/sh\nexit 0\n").unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: instances_root.clone(),
            java_roots: vec![java_root],
        };
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());

        let pack_dir = instances_root.join("pack");
        let base_dir = instances_root.join("base");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::create_dir_all(&base_dir).unwrap();
        let origin = ModpackOriginInfo {
            provider: ModpackProvider::CurseForge,
            project_id: "715572".into(),
            project_name: "All the Mods 9".into(),
            project_slug: Some("all-the-mods-9".into()),
            version_id: "7000000".into(),
            version_name: "1.0.2".into(),
            icon_url: None,
            summary: None,
            website_url: None,
            file_hashes: HashMap::new(),
            disabled: false,
        };
        store
            .insert_instance(StoredInstance {
                metadata: metadata("pack", &pack_dir, &java, Some(origin)),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        store
            .insert_instance(StoredInstance {
                metadata: metadata("base", &base_dir, &java, None),
                last_error: None,
                recovery_required: false,
            })
            .await
            .unwrap();
        let app = Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
            .await
            .unwrap();
        (app, temp)
    }

    async fn mock_fetcher() -> Arc<MockModpackFetcher> {
        let fetcher = Arc::new(MockModpackFetcher::new());
        fetcher
            .register_detail(
                "715572",
                ModpackDetail {
                    summary: ModpackSummary {
                        id: "curseforge:715572".into(),
                        provider: ModpackProvider::CurseForge,
                        raw_id: "715572".into(),
                        slug: "all-the-mods-9".into(),
                        name: "All the Mods 9".into(),
                        summary: "".into(),
                        icon_url: None,
                        banner_url: None,
                        authors: vec![],
                        download_count: 0,
                        follows_count: None,
                        categories: vec![],
                        game_versions: vec!["1.20.1".into()],
                        loaders: vec![ModLoaderType::NeoForge],
                        updated_at: "".into(),
                    },
                    description_markdown: "".into(),
                    website_url: None,
                    wiki_url: None,
                    issues_url: None,
                    source_url: None,
                    client_side: "required".into(),
                    server_side: "required".into(),
                    versions: vec![ModpackVersionSummary {
                        version_id: "7097953".into(),
                        version_name: "1.1.1".into(),
                        version_number: "1.1.1".into(),
                        channel: ReleaseChannel::Release,
                        game_versions: vec!["1.20.1".into()],
                        loaders: vec![],
                        published_at: "".into(),
                        download_count: 0,
                        primary_file: ModpackFile {
                            file_id: "7097953".into(),
                            filename: "All the Mods 9-1.1.1.zip".into(),
                            size_bytes: 1,
                            download_url: None,
                            is_download_restricted: false,
                            hashes: HashMap::new(),
                            server_pack_kind: ServerPackKind::ClientManifestOnly {
                                mod_count: 0,
                                has_loader_installer: false,
                            },
                        },
                        resources: Vec::new(),
                    }],
                },
            )
            .await;
        fetcher
    }

    fn ops_state(app: Arc<Application>, fetcher: Arc<dyn ArtifactFetcher>) -> Arc<OpsState> {
        Arc::new(OpsState {
            config_store: app.config_store(),
            app,
            fetcher,
            auth: AuthView {
                allowed_origin: "https://mcs.example".into(),
            },
            env_secrets: HashMap::from([(CURSEFORGE_SECRET_KEY.to_string(), true)]),
        })
    }

    fn fixed_config() -> ApplicationConfig {
        ApplicationConfig {
            database_path: PathBuf::from("/data/state/mcs.sqlite3"),
            instances_root: PathBuf::from("/data/instances"),
            java_roots: vec![PathBuf::from("/data/runtimes/java")],
        }
    }

    fn fixed_auth() -> AuthView {
        AuthView {
            allowed_origin: "https://mcs.example".into(),
        }
    }

    fn entry<'a>(view: &'a ConfigView, group: &str, key: &str) -> &'a ConfigEntry {
        view.groups
            .iter()
            .find(|candidate| candidate.id == group)
            .and_then(|candidate| candidate.entries.iter().find(|entry| entry.key == key))
            .unwrap_or_else(|| panic!("missing entry {group}/{key}"))
    }

    #[tokio::test]
    async fn mutable_entry_has_exact_shape() {
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                "demo",
                vec![ConfigFieldDef {
                    key: "timeout_secs".into(),
                    label: "Timeout".into(),
                    description: "Request timeout".into(),
                    field_type: ConfigFieldType::Integer {
                        min: Some(1),
                        max: Some(60),
                    },
                    default_value: ConfigValue::Integer(30),
                    requires_restart: false,
                    group: "Network".into(),
                }],
            )
            .await
            .unwrap();

        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let entry = entry(&view, "demo", "timeout_secs");
        assert_eq!(
            serde_json::to_value(entry).unwrap(),
            json!({
                "key": "timeout_secs",
                "label": "Timeout",
                "description": "Request timeout",
                "group": "Network",
                "type": "integer",
                "value": 30,
                "default": 30,
                "source": "default",
                "mutable": true,
                "readonly_reason": null,
                "env_var": null,
                "requires_restart": false,
                "sensitive": false,
                "bounds": {"min": 1, "max": 60},
                "options": null
            })
        );
    }

    #[tokio::test]
    async fn installer_entry_matches_the_required_example() {
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                InstallerConfigDef.namespace(),
                InstallerConfigDef.config_schema(),
            )
            .await
            .unwrap();
        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let entry = entry(&view, "installer", "loader_install_timeout_secs");
        assert_eq!(
            serde_json::to_value(entry).unwrap(),
            json!({
                "key": "loader_install_timeout_secs",
                "label": "Loader 无头安装超时 (秒)",
                "description": "无头执行 Forge/NeoForge 安装器的最长等待秒数；超时中止安装，禁止回退原版入口。",
                "group": "安装超时",
                "type": "integer",
                "value": 900,
                "default": 900,
                "source": "default",
                "mutable": true,
                "readonly_reason": null,
                "env_var": null,
                "requires_restart": false,
                "sensitive": false,
                "bounds": {"min": 1, "max": 3600},
                "options": null
            })
        );
    }

    #[tokio::test]
    async fn config_view_enumerates_every_registered_namespace() {
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                ArtifactFetcherConfigDef.namespace(),
                ArtifactFetcherConfigDef.config_schema(),
            )
            .await
            .unwrap();
        store
            .register_schema(
                InstallerConfigDef.namespace(),
                InstallerConfigDef.config_schema(),
            )
            .await
            .unwrap();
        store.register_schema("custom", vec![]).await.unwrap();

        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let ids: Vec<&str> = view.groups.iter().map(|group| group.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["application", "auth", "custom", "fetcher", "installer"]
        );

        let fetcher = view.groups.iter().find(|group| group.id == "fetcher").unwrap();
        let keys: Vec<&str> = fetcher.entries.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "adoptium_base_url",
                "cache_enabled",
                "cache_max_size_gb",
                "catalog_dictionary_cache_ttl_secs",
                "catalog_http_concurrency",
                "catalog_request_timeout_secs",
                "catalog_retry_count",
                "catalog_search_cache_ttl_secs",
                "curseforge_api_key",
                "curseforge_base_url",
                "delivery_strategy",
                "download_concurrency",
                "download_idle_timeout_secs",
                "download_retry_count",
                "fabric_installer_version",
                "fabric_maven_base_url",
                "fabric_meta_base_url",
                "forge_maven_base_url",
                "modrinth_base_url",
                "mods_curseforge_enabled",
                "mods_http_concurrency",
                "mods_modrinth_enabled",
                "mods_request_retry_count",
                "mods_request_timeout_secs",
                "mods_sync_file_concurrency",
                "mojang_manifest_url",
                "neoforge_maven_base_url",
                "papermc_api_base_url",
                "request_timeout_secs",
                "user_agent",
            ]
        );
    }

    #[tokio::test]
    async fn secret_entry_is_sensitive_and_never_exposes_its_value() {
        let sentinel = "cf-super-secret-key-material-0123456789";
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                ArtifactFetcherConfigDef.namespace(),
                ArtifactFetcherConfigDef.config_schema(),
            )
            .await
            .unwrap();
        store
            .set(
                "fetcher",
                "curseforge_api_key",
                ConfigValue::String(sentinel.into()),
            )
            .await
            .unwrap();

        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let body = serde_json::to_string(&view).unwrap();
        assert!(!body.contains(sentinel), "secret material must never be serialized");
        assert!(!body.contains("cf-super"), "not even a prefix of a secret may leak");

        let secret = entry(&view, "fetcher", "curseforge_api_key");
        assert!(secret.sensitive);
        assert!(!secret.mutable);
        assert_eq!(secret.value, None);
        assert_eq!(secret.default, None);
        assert_eq!(secret.source, "override");
        assert_eq!(secret.env_var.as_deref(), Some("CURSEFORGE_API_KEY"));
        assert!(secret.readonly_reason.is_some());
    }

    #[tokio::test]
    async fn application_and_auth_keys_are_read_only_with_env_vars() {
        let store = InMemoryConfigStore::new();
        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;

        let database = entry(&view, "application", "database_path");
        assert!(!database.mutable);
        assert_eq!(
            database.readonly_reason.as_deref(),
            Some("修改后应用将无法访问现有数据库")
        );
        assert_eq!(database.env_var.as_deref(), Some("MCS_DATA_PATH"));
        assert_eq!(database.value, Some(json!("/data/state/mcs.sqlite3")));

        let origin = entry(&view, "auth", "allowed_origin");
        assert!(!origin.mutable);
        assert_eq!(origin.readonly_reason.as_deref(), Some("仅可通过环境变量设置"));
        assert_eq!(origin.env_var.as_deref(), Some("MCS_ALLOWED_ORIGIN"));
    }

    #[tokio::test]
    async fn path_typed_store_key_is_read_only_with_its_env_var() {
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                BridgeArtifactConfig::NAMESPACE,
                BridgeArtifactConfig::schema(),
            )
            .await
            .unwrap();
        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let store_dir = entry(&view, "bridge_artifacts", "store_dir");
        assert!(!store_dir.mutable);
        assert_eq!(store_dir.field_type, "path");
        assert_eq!(
            store_dir.env_var.as_deref(),
            Some("MCS_DATA_PATH")
        );
        // max_jar_bytes is an ordinary bounded integer and stays editable.
        let max_jar = entry(&view, "bridge_artifacts", "max_jar_bytes");
        assert!(max_jar.mutable);
    }

    #[tokio::test]
    async fn override_is_reported_as_source_override() {
        let store = InMemoryConfigStore::new();
        store
            .register_schema(
                InstallerConfigDef.namespace(),
                InstallerConfigDef.config_schema(),
            )
            .await
            .unwrap();
        store
            .set(
                "installer",
                "loader_install_timeout_secs",
                ConfigValue::Integer(45),
            )
            .await
            .unwrap();
        let view = build_config_view(&store, &fixed_config(), &fixed_auth(), &HashMap::new()).await;
        let overridden = entry(&view, "installer", "loader_install_timeout_secs");
        assert_eq!(overridden.value, Some(json!(45)));
        assert_eq!(overridden.source, "override");
        assert_eq!(overridden.default, Some(json!(900)));
    }

    async fn put(
        state: Arc<OpsState>,
        updates: Vec<(&str, &str, Value)>,
    ) -> Result<ConfigView, ApiError> {
        let request = ConfigUpdateRequest {
            updates: updates
                .into_iter()
                .map(|(namespace, key, value)| ConfigUpdate {
                    namespace: namespace.into(),
                    key: key.into(),
                    value,
                })
                .collect(),
        };
        put_config(State(state), Ok(Json(request)))
            .await
            .map(|Json(view)| view)
    }

    #[tokio::test]
    async fn put_config_updates_persists_and_reflects_override_source() {
        let (app, temp) = application_with_instances().await;
        let state = ops_state(app.clone(), mock_fetcher().await);
        let view = put(
            state,
            vec![("installer", "loader_install_timeout_secs", json!(1200))],
        )
        .await
        .unwrap();
        let updated = entry(&view, "installer", "loader_install_timeout_secs");
        assert_eq!(updated.value, Some(json!(1200)));
        assert_eq!(updated.source, "override");

        // The shared store the installer reads now returns the new value...
        assert_eq!(
            app.config_store()
                .get("installer", "loader_install_timeout_secs")
                .await
                .unwrap(),
            ConfigValue::Integer(1200)
        );
        // ...and it survives a full reopen of the durable file.
        let data_root = temp.path().canonicalize().unwrap();
        let reopened = FileConfigStore::open(&data_root).unwrap();
        reopened
            .register_schema(
                InstallerConfigDef.namespace(),
                InstallerConfigDef.config_schema(),
            )
            .await
            .unwrap();
        assert_eq!(
            reopened
                .get("installer", "loader_install_timeout_secs")
                .await
                .unwrap(),
            ConfigValue::Integer(1200)
        );
        assert!(reopened.overrides_path().is_file());
    }

    #[tokio::test]
    async fn put_config_rejects_read_only_key_with_conflict() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);
        let error = put(
            state,
            vec![("bridge_artifacts", "store_dir", json!("/tmp/elsewhere"))],
        )
        .await
        .unwrap_err();
        assert!(matches!(error.0, AppError::Conflict(_)));
    }

    #[tokio::test]
    async fn put_config_rejects_application_key_with_conflict() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);
        let error = put(
            state,
            vec![("application", "database_path", json!("/tmp/other.sqlite"))],
        )
        .await
        .unwrap_err();
        assert!(matches!(error.0, AppError::Conflict(_)));
    }

    #[tokio::test]
    async fn put_config_rejects_secret_with_conflict_and_never_echoes_it() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);
        let sentinel = "cf-super-secret-key-material-0123456789";
        let error = put(
            state,
            vec![("fetcher", "curseforge_api_key", json!(sentinel))],
        )
        .await
        .unwrap_err();
        assert!(matches!(error.0, AppError::Conflict(_)));
        let rendered = format!("{:?}", error.0);
        assert!(!rendered.contains(sentinel), "rejection must not echo the secret");
    }

    #[tokio::test]
    async fn put_config_rejects_out_of_range_integer_with_bad_request() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);
        let error = put(
            state,
            vec![("installer", "loader_install_timeout_secs", json!(999_999))],
        )
        .await
        .unwrap_err();
        assert!(matches!(error.0, AppError::Invalid(_)));
    }

    #[tokio::test]
    async fn put_config_rejects_unknown_key_and_namespace_with_bad_request() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app.clone(), mock_fetcher().await);
        let unknown_key = put(state.clone(), vec![("installer", "nope", json!(1))])
            .await
            .unwrap_err();
        assert!(matches!(unknown_key.0, AppError::Invalid(_)));
        let unknown_namespace = put(state, vec![("ghost", "nope", json!(1))])
            .await
            .unwrap_err();
        assert!(matches!(unknown_namespace.0, AppError::Invalid(_)));
    }

    #[tokio::test]
    async fn update_endpoint_returns_notice_for_modpack_and_null_for_base() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);

        let Json(notice) = get_instance_update(State(state.clone()), Path("pack".into()))
            .await
            .unwrap();
        let notice = notice.expect("modpack instance must produce a notice");
        assert_eq!(notice.current_version_id, "7000000");
        assert_eq!(notice.current_version_name, "1.0.2");
        assert_eq!(notice.latest_version_id, "7097953");
        assert_eq!(notice.latest_version_name, "1.1.1");
        assert!(notice.has_update);
        assert_eq!(notice.release_channel, "release");
        assert_eq!(
            serde_json::to_string(&notice).unwrap(),
            r#"{"current_version_id":"7000000","current_version_name":"1.0.2","latest_version_id":"7097953","latest_version_name":"1.1.1","has_update":true,"release_channel":"release"}"#
        );

        let Json(none) = get_instance_update(State(state.clone()), Path("base".into()))
            .await
            .unwrap();
        assert!(none.is_none(), "a base instance has no modpack provenance");

        let missing = get_instance_update(State(state), Path("ghost".into()))
            .await
            .unwrap_err();
        assert!(matches!(missing, ApiError(AppError::NotFound)));
    }

    struct StubAuth;
    #[async_trait::async_trait]
    impl Authenticator for StubAuth {
        async fn authenticate(&self, _session: &str) -> Result<Actor, AuthError> {
            Ok(Actor {
                sub: "user:test".into(),
                username: "test".into(),
            })
        }
    }

    #[tokio::test]
    async fn router_mounts_routes_behind_auth_and_csrf() {
        let (app, _temp) = application_with_instances().await;
        let state = ops_state(app, mock_fetcher().await);
        let router = routes(state, Arc::new(StubAuth), "http://localhost:3000".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // No session cookie: the shared auth middleware rejects the request.
        let unauth = client.get(format!("{base}/api/config")).send().await.unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let config = client
            .get(format!("{base}/api/config"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(config.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = config.json().await.unwrap();
        let ids: Vec<&str> = body["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|group| group["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["application", "auth", "bridge_artifacts", "bridge_validation", "fetcher", "installer", "mod_relations", "mod_watcher", "server_metadata"]
        );

        // A write without the CSRF pair is forbidden.
        let forbidden = client
            .put(format!("{base}/api/config"))
            .header("Cookie", "mcs_session=test")
            .json(&json!({"updates": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

        // With the exact Origin and X-MCS-Request header the write succeeds and
        // returns the refreshed view.
        let updated = client
            .put(format!("{base}/api/config"))
            .header("Cookie", "mcs_session=test")
            .header("Origin", "http://localhost:3000")
            .header("X-MCS-Request", "1")
            .json(&json!({
                "updates": [
                    {"namespace": "fetcher", "key": "request_timeout_secs", "value": 42}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(updated.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = updated.json().await.unwrap();
        let fetcher = body["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["id"] == "fetcher")
            .unwrap();
        let entry = fetcher["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["key"] == "request_timeout_secs")
            .unwrap();
        assert_eq!(entry["value"], json!(42));
        assert_eq!(entry["source"], json!("override"));

        let base_update = client
            .get(format!("{base}/api/instances/base/update"))
            .header("Cookie", "mcs_session=test")
            .send()
            .await
            .unwrap();
        assert_eq!(base_update.status(), reqwest::StatusCode::OK);
        assert_eq!(
            base_update.json::<serde_json::Value>().await.unwrap(),
            serde_json::Value::Null
        );
    }
}
