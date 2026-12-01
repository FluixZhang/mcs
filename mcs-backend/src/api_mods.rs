//! Explicit instance mod information, diagnostics and audited file operations.
//! GET never initiates parsing or remote synchronisation. Metadata is stored
//! separately from diagnostics, and writes share the application lifecycle gate.
pub(crate) mod operations;
pub(crate) mod additions;
mod squaremap;
pub(crate) mod status_stream;
pub(crate) mod upgrades;
use crate::application::{AppError, Application};
use crate::auth::{self, Authenticator};
use crate::instance::InstanceState;
use crate::mod_enrichment::{EnrichmentConfig, EnrichmentError, EnrichmentService, Provider as EnrichProvider};
use crate::mod_scanner::{
    hash_file, icon_route, CachedFile, Enrichment,
    ModHashes as Hashes, ModScanner, PlatformAssociation, ScanError, ScanEvent,
    ScanJournal, ScanMode, ScanRequest, ScanTrigger, ScannerConfig,
};
use crate::modmeta::{self, ModEnvironment, ModMetadata};
use crate::modpack::ModLoaderType;
use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// Suffix appended after `.jar` for a platform disable (installer convention).
use crate::installer::staging::CLIENT_ONLY_SIDECAR_SUFFIX as PLATFORM_SUFFIX;
/// Suffix appended after `.jar` for a user disable.
const USER_SUFFIX: &str = ".disabled";
/// The managed bridge companion jar; never modified, only reported.
pub(crate) const BRIDGE_COMPANION: &str = "mcs-bridge-companion.jar";
use crate::instance::paths::{MCS_META_DIR, MOD_STATE};
/// Upper bound for the state file we read back.
const MAX_STATE_BYTES: u64 = 1024 * 1024;
/// Bodies are tiny; keep them bounded.
const JSON_BODY_LIMIT: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Router & Scanner Journal
// ---------------------------------------------------------------------------

struct ModsState { app: Arc<Application> }

pub fn router(app: Arc<Application>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    routes(Arc::new(ModsState { app }), authenticator, origin)
}

fn routes(state: Arc<ModsState>, authenticator: Arc<dyn Authenticator>, origin: String) -> Router {
    let routes = Router::new()
        .merge(additions::routes())
        .route("/api/instances/:id/mods/status/stream", get(status_stream::stream))
        .merge(upgrades::routes())
        .merge(squaremap::routes(state.app.clone()))
        .route("/api/instances/:id/mods/impact/preview", post(operations::mutations::impact::preview))
        .route("/api/instances/:id/mods/impact/commit", post(operations::mutations::impact::commit))
        .route("/api/instances/:id/mods", get(operations::information))
        .route("/api/instances/:id/mod-assets/:key", get(operations::asset))
        .route("/api/instances/:id/mods/information", get(operations::information))
        .route("/api/instances/:id/mods/sync", get(operations::status).post(operations::sync))
        .route("/api/instances/:id/mods/disable-clients", post(operations::mutations::disable_clients))
        .route("/api/instances/:id/mods/disable-clients/preview", get(operations::mutations::preview))
        .route("/api/instances/:id/mods/diagnostics", get(operations::report).post(operations::diagnose))
        .route("/api/instances/:id/mods/operations/:operation/cancel", post(operations::cancel))
        .route("/api/instances/:id/mods/metadata", axum::routing::delete(operations::clear))
        .route(
            "/api/instances/:id/mods/scan",
            get(operations::retired).post(operations::retired),
        )
        .route(
            "/api/instances/:id/mods/:file",
            get(operations::one).delete(operations::mutations::delete),
        )
        .route("/api/instances/:id/mods/:file/disable", post(operations::mutations::disable))
        .route("/api/instances/:id/mods/:file/enable", post(operations::mutations::enable))
        .route("/api/instances/:id/mods/:file/refresh", post(operations::retired))
        .route(
            "/api/instances/:id/mods/:file/description",
            get(operations::description),
        )
        .route(
            "/api/instances/:id/mods/:file/download",
            get(operations::download),
        )
        .route("/api/mod-assets/:key", get(operations::retired))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

mod entries;
mod error;
mod files;
mod types;

use entries::{build_entries, cached_to_records};
use error::{ApiError, ModsError};
use files::{load_state, now_ms, resolve_mod_file, sanitize_file, write_state};
pub(crate) use files::split_state;
use types::{
    context_from_instance, load_context, BuiltEntries, Counts, DependencyEntry, DescriptionQuery,
    EnableBody, ModEntry, ModRecord, ModStateRecord, ModsContext, ModsStateFile,
};
pub(crate) use types::FileState;

#[cfg(test)]
mod tests;
