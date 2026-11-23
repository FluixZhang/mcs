//! Read-only runtime-metrics endpoint for the instance home page.
//!
//! `GET /api/instances/:id/metrics` is GET-only and mounted behind
//! [`crate::auth::protected_router`]. It composes three independently-sourced
//! facts and never fabricates any of them:
//!
//! * `state` comes from the persisted instance metadata ([`Application::get`]);
//! * `bridge`/`telemetry` come from the live mc-bridge IPC snapshot
//!   ([`Application::bridge_telemetry`]). A stopped, crashed or bridge-less
//!   instance yields `bridge.connected=false`, `telemetry=null` and still HTTP
//!   200 — a missing bridge is a normal state, not an error. `404` is reserved
//!   for an instance id that does not exist;
//! * `memory` is read from `/proc/<pid>/status` (`VmRSS`/`VmSize`) of the
//!   process the backend spawned. It is labelled `proc_rss` (process resident
//!   memory) and is *not* JVM heap: the bridge does not currently report heap.
//!   When the instance is stopped, has no pid, or `/proc` is unreadable,
//!   `memory=null` rather than an invented number.
//!
//! The bridge telemetry JSON is a bounded but *untyped* contract (see
//! `doc/bridge-artifacts-and-protocol.md`). Every field is read defensively and
//! a missing value becomes `null` (never `0`). In particular `tps` is allowed
//! to be `null` until the bridge has measured a positive tick window, and that
//! null is passed through unchanged.
use crate::application::{AppError, Application, StoredInstance};
use crate::auth::{self, Authenticator};
use crate::bridge::TelemetrySnapshot;
use crate::instance::InstanceState;
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

/// JSON responses here are tiny; keep the default body limit small.
const JSON_BODY_LIMIT: usize = 64 * 1024;

/// The instance facts the metrics view needs, behind a seam so tests can inject
/// telemetry without a live bridge or a spawned process. The production impl is
/// a thin delegation to [`Application`].
#[async_trait::async_trait]
trait MetricsSource: Send + Sync {
    async fn instance(&self, id: &str) -> Result<StoredInstance, AppError>;
    async fn telemetry(&self, id: &str) -> Result<Option<TelemetrySnapshot>, AppError>;
}

struct ApplicationMetrics {
    app: Arc<Application>,
}

#[async_trait::async_trait]
impl MetricsSource for ApplicationMetrics {
    async fn instance(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.app.get(id).await
    }

    async fn telemetry(&self, id: &str) -> Result<Option<TelemetrySnapshot>, AppError> {
        self.app.bridge_telemetry(id).await
    }
}

struct MetricsState {
    source: Arc<dyn MetricsSource>,
}

/// The full read-only metrics view. Every field is always present so the shape
/// is stable; unknown values are `null`, never a fabricated `0`/`false`.
#[derive(Debug, Serialize)]
struct MetricsView {
    instance_id: String,
    state: String,
    bridge: BridgeView,
    telemetry: Option<TelemetryView>,
    memory: Option<MemoryView>,
}

/// Bridge connection facts derived from the IPC snapshot. `connected` is true
/// only when a snapshot exists *and* is not stale; `stale` mirrors the snapshot.
#[derive(Debug, Serialize)]
struct BridgeView {
    connected: bool,
    stale: bool,
    /// Epoch-millisecond timestamp carried by the telemetry sample, i.e. the
    /// closest available receipt time in the JSON payload. `null` when absent.
    received_at_ms: Option<u64>,
}

/// A defensive projection of the bounded bridge telemetry JSON.
#[derive(Debug, Serialize)]
struct TelemetryView {
    tps: Option<f64>,
    mspt: Option<f64>,
    online_players: Option<u64>,
    players: Vec<PlayerView>,
    players_truncated: Option<bool>,
    dimensions: Vec<DimensionView>,
    dimensions_truncated: Option<bool>,
    timestamp: Option<u64>,
    jvm: JvmView,
}

/// JVM runtime figures reported by the in-process bridge (`MemoryMXBean`).
/// Absent fields stay `null`; the bridge omits `heap_max` when the JVM does not
/// define a maximum.
#[derive(Debug, Serialize)]
struct JvmView {
    heap_used_bytes: Option<u64>,
    heap_committed_bytes: Option<u64>,
    heap_max_bytes: Option<u64>,
    nonheap_used_bytes: Option<u64>,
    threads: Option<u64>,
    uptime_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PlayerView {
    name: Option<String>,
    uuid: Option<String>,
    latency_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct DimensionView {
    /// The raw id exactly as the bridge reported it, e.g. `minecraft:overworld`,
    /// `the_nether`, or a bare legacy numeric id such as `"0"`/`"-1"`/`"1"`.
    id: Option<String>,
    /// Canonical key (`overworld`/`the_nether`/`the_end`) when recognised.
    key: Option<&'static str>,
    /// Human display name (`主世界`/`下界`/`末地`) when recognised.
    label: Option<&'static str>,
    /// Icon key (`grass_block`/`netherrack`/`end_stone`) when recognised.
    icon: Option<&'static str>,
    /// Whether the dimension was recognised as one of the three vanilla ones.
    known: bool,
    loaded_chunks: Option<u64>,
    entities: Option<u64>,
    players: Option<u64>,
}

/// A recognised vanilla dimension and its display metadata. These are the only
/// three the backend ever claims to know; everything else stays unknown so the
/// UI can fall back to the raw id instead of inventing a label.
struct VanillaDimension {
    key: &'static str,
    label: &'static str,
    icon: &'static str,
}

/// Normalise a bridge-reported dimension id to one of the three vanilla
/// dimensions, or `None` when it is modded/unknown/absent.
///
/// The bridge reports version-dependent ids: modern loaders use
/// `minecraft:overworld` (sometimes unprefixed `overworld`), while legacy Forge
/// reports bare numeric ids (`"0"` overworld, `"-1"` nether, `"1"` end). The
/// match is case-insensitive, strips a `namespace:` prefix, and tolerates a
/// missing or blank id.
fn vanilla_dimension(raw: Option<&str>) -> Option<VanillaDimension> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    // Strip any `namespace:` prefix; a bare id has no colon.
    let name = raw.rsplit_once(':').map_or(raw, |(_, name)| name).trim();
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "overworld" | "0" => Some(VanillaDimension {
            key: "overworld",
            label: "主世界",
            icon: "grass_block",
        }),
        "the_nether" | "nether" | "-1" => Some(VanillaDimension {
            key: "the_nether",
            label: "下界",
            icon: "netherrack",
        }),
        "the_end" | "end" | "1" => Some(VanillaDimension {
            key: "the_end",
            label: "末地",
            icon: "end_stone",
        }),
        _ => None,
    }
}

impl DimensionView {
    /// Project one bridge-reported dimension, preserving the raw id verbatim and
    /// enriching it with canonical metadata only when it is genuinely known.
    fn from_value(dimension: &Value) -> Self {
        let id = dimension
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let canonical = vanilla_dimension(id.as_deref());
        Self {
            id,
            key: canonical.as_ref().map(|c| c.key),
            label: canonical.as_ref().map(|c| c.label),
            icon: canonical.as_ref().map(|c| c.icon),
            known: canonical.is_some(),
            loaded_chunks: dimension.get("loaded_chunks").and_then(Value::as_u64),
            entities: dimension.get("entities").and_then(Value::as_u64),
            players: dimension.get("players").and_then(Value::as_u64),
        }
    }
}

/// Process-level resident/virtual memory from `/proc/<pid>/status`, in bytes.
/// `source` is deliberately `proc_rss` (the OS process), not JVM heap.
#[derive(Debug, Serialize)]
struct MemoryView {
    source: &'static str,
    rss_bytes: u64,
    vm_size_bytes: u64,
}

impl TelemetryView {
    /// Read the telemetry object field by field. Missing or wrongly-typed fields
    /// become `None`; the projection never guesses.
    fn from_data(data: &Value) -> Self {
        Self {
            tps: data.get("tps").and_then(Value::as_f64),
            mspt: data.get("mspt").and_then(Value::as_f64),
            online_players: data.get("online_players").and_then(Value::as_u64),
            players: data
                .get("players")
                .and_then(Value::as_array)
                .map(|players| {
                    players
                        .iter()
                        .map(|player| PlayerView {
                            name: player.get("name").and_then(Value::as_str).map(str::to_string),
                            uuid: player.get("uuid").and_then(Value::as_str).map(str::to_string),
                            latency_ms: player.get("ping").and_then(Value::as_u64),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            players_truncated: data.get("players_truncated").and_then(Value::as_bool),
            dimensions: data
                .get("dimensions")
                .and_then(Value::as_array)
                .map(|dimensions| {
                    dimensions.iter().map(DimensionView::from_value).collect()
                })
                .unwrap_or_default(),
            dimensions_truncated: data.get("dimensions_truncated").and_then(Value::as_bool),
            timestamp: data.get("timestamp").and_then(Value::as_u64),
            jvm: JvmView {
                heap_used_bytes: data.get("jvm_heap_used").and_then(Value::as_u64),
                heap_committed_bytes: data.get("jvm_heap_committed").and_then(Value::as_u64),
                heap_max_bytes: data.get("jvm_heap_max").and_then(Value::as_u64),
                nonheap_used_bytes: data.get("jvm_nonheap_used").and_then(Value::as_u64),
                threads: data.get("jvm_threads").and_then(Value::as_u64),
                uptime_ms: data.get("jvm_uptime_ms").and_then(Value::as_u64),
            },
        }
    }
}

/// Serialize the enum with its canonical `snake_case` name.
fn state_label(state: InstanceState) -> String {
    match state {
        InstanceState::Stopped => "stopped",
        InstanceState::Starting => "starting",
        InstanceState::Running => "running",
        InstanceState::Stopping => "stopping",
        InstanceState::Crashed => "crashed",
    }
    .to_string()
}

/// Pure view builder: no I/O, so it is exhaustively testable with an injected
/// snapshot and an injected memory reading.
fn build_metrics(
    instance: &StoredInstance,
    telemetry: Option<TelemetrySnapshot>,
    memory: Option<MemoryView>,
) -> MetricsView {
    let (bridge, telemetry) = match telemetry {
        Some(snapshot) => {
            let received_at_ms = snapshot.data.get("timestamp").and_then(Value::as_u64);
            (
                BridgeView {
                    connected: !snapshot.stale,
                    stale: snapshot.stale,
                    received_at_ms,
                },
                Some(TelemetryView::from_data(&snapshot.data)),
            )
        }
        None => (
            BridgeView {
                connected: false,
                stale: false,
                received_at_ms: None,
            },
            None,
        ),
    };
    MetricsView {
        instance_id: instance.metadata.id.clone(),
        state: state_label(instance.metadata.state),
        bridge,
        telemetry,
        memory,
    }
}

/// Read `VmRSS`/`VmSize` (reported in kB) from `/proc/<pid>/status`. Returns
/// `None` when there is no pid or the status file is unreadable/incomplete, so
/// callers never receive an invented number.
fn read_proc_memory(pid: Option<u32>) -> Option<MemoryView> {
    let pid = pid?;
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut rss_kib = None;
    let mut vm_size_kib = None;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmRSS:") {
            rss_kib = parse_kib(value);
        } else if let Some(value) = line.strip_prefix("VmSize:") {
            vm_size_kib = parse_kib(value);
        }
    }
    Some(MemoryView {
        source: "proc_rss",
        rss_bytes: rss_kib?.checked_mul(1024)?,
        vm_size_bytes: vm_size_kib?.checked_mul(1024)?,
    })
}

/// Parse the leading integer of a `/proc` status value such as `12345 kB`.
fn parse_kib(value: &str) -> Option<u64> {
    value.split_whitespace().next()?.parse().ok()
}

/// `GET /api/instances/:id/metrics`: a 404 only when the instance id does not
/// exist; every other case (including no bridge) is a 200.
async fn get_metrics(
    State(state): State<Arc<MetricsState>>,
    Path(id): Path<String>,
) -> Result<Json<MetricsView>, ApiError> {
    // The persisted instance is authoritative for existence and pid.
    let instance = state.source.instance(&id).await?;
    let telemetry = state.source.telemetry(&id).await?;
    let memory = read_proc_memory(instance.metadata.pid);
    Ok(Json(build_metrics(&instance, telemetry, memory)))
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
        (status, Json(json!({"error": code, "message": self.0.to_string()}))).into_response()
    }
}

/// Protected, GET-only metrics route. The parent router mounts this.
pub fn router(
    app: Arc<Application>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let state = Arc::new(MetricsState {
        source: Arc::new(ApplicationMetrics { app }),
    });
    routes(state, authenticator, origin)
}

fn routes(
    state: Arc<MetricsState>,
    authenticator: Arc<dyn Authenticator>,
    origin: String,
) -> Router {
    let routes = Router::new()
        .route("/api/instances/:id/metrics", get(get_metrics))
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .with_state(state);
    auth::protected_router(routes, authenticator, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::LaunchSpec;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Instant;

    fn instance(id: &str, state: InstanceState, pid: Option<u32>) -> StoredInstance {
        StoredInstance {
            metadata: crate::instance::InstanceMetadata {
                id: id.into(),
                name: id.into(),
                mc_version: "1.20.4".into(),
                loader: None,
                loader_version: None,
                instance_dir: PathBuf::from("/instances").join(id),
                launch_spec: LaunchSpec {
                    working_dir: PathBuf::from("/instances").join(id),
                    java_path: PathBuf::from("/usr/bin/java"),
                    jvm_args: vec!["-jar".into(), "server.jar".into()],
                    env: HashMap::new(),
                },
                jvm_options: None,
                state,
                pid,
                modpack_info: None,
                created_at: "0".into(),
                updated_at: "0".into(),
            },
            last_error: None,
            recovery_required: false,
        }
    }

    /// A mock source: an instance (or `NotFound`) plus an injected snapshot.
    struct MockSource {
        instance: Option<StoredInstance>,
        telemetry: Option<TelemetrySnapshot>,
    }

    #[async_trait::async_trait]
    impl MetricsSource for MockSource {
        async fn instance(&self, id: &str) -> Result<StoredInstance, AppError> {
            match &self.instance {
                Some(instance) if instance.metadata.id == id => Ok(instance.clone()),
                _ => Err(AppError::NotFound),
            }
        }

        async fn telemetry(&self, _id: &str) -> Result<Option<TelemetrySnapshot>, AppError> {
            Ok(self.telemetry.clone())
        }
    }

    fn snapshot(data: Value, stale: bool) -> TelemetrySnapshot {
        TelemetrySnapshot {
            data,
            received_at: Instant::now(),
            transport_received_at: Instant::now(),
            stale,
        }
    }

    fn state_with(source: MockSource) -> Arc<MetricsState> {
        Arc::new(MetricsState {
            source: Arc::new(source),
        })
    }

    async fn render(state: Arc<MetricsState>, id: &str) -> String {
        let Json(view) = get_metrics(State(state), Path(id.into()))
            .await
            .expect("metrics handler must succeed");
        serde_json::to_string(&view).unwrap()
    }

    #[tokio::test]
    async fn missing_instance_is_not_found() {
        let state = state_with(MockSource {
            instance: None,
            telemetry: None,
        });
        let error = get_metrics(State(state), Path("ghost".into()))
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError(AppError::NotFound)));
        assert_eq!(error.into_response().status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn stopped_instance_reports_no_bridge_or_memory() {
        let state = state_with(MockSource {
            instance: Some(instance("base", InstanceState::Stopped, None)),
            telemetry: None,
        });
        let body = render(state, "base").await;
        assert_eq!(
            body,
            r#"{"instance_id":"base","state":"stopped","bridge":{"connected":false,"stale":false,"received_at_ms":null},"telemetry":null,"memory":null}"#
        );
    }

    #[tokio::test]
    async fn running_instance_with_injected_telemetry_has_exact_shape() {
        let data = json!({
            "type": "telemetry",
            "timestamp": 1793873902000u64,
            "tps": 19.98,
            "mspt": 3.4,
            "sample_ticks": 20,
            "sample_seconds": 1.0,
            "players": [
                {"name": "Alice", "uuid": "00000000-0000-0000-0000-000000000001", "ping": 12},
                {"name": "Bob", "uuid": "00000000-0000-0000-0000-000000000002", "ping": 30}
            ],
            "online_players": 2,
            "players_truncated": false,
            "dimensions": [
                {"id": "minecraft:overworld", "loaded_chunks": 100, "entities": 10, "players": 0}
            ],
            "dimensions_truncated": false,
            "entity_scan_truncated": false
        });
        let state = state_with(MockSource {
            instance: Some(instance("world", InstanceState::Running, None)),
            telemetry: Some(snapshot(data, false)),
        });
        let body = render(state, "world").await;
        assert_eq!(
            body,
            concat!(
                r#"{"instance_id":"world","state":"running","#,
                r#""bridge":{"connected":true,"stale":false,"received_at_ms":1793873902000},"#,
                r#""telemetry":{"tps":19.98,"mspt":3.4,"online_players":2,"#,
                r#""players":[{"name":"Alice","uuid":"00000000-0000-0000-0000-000000000001","latency_ms":12},"#,
                r#"{"name":"Bob","uuid":"00000000-0000-0000-0000-000000000002","latency_ms":30}],"#,
                r#""players_truncated":false,"#,
                r#""dimensions":[{"id":"minecraft:overworld","key":"overworld","label":"主世界","icon":"grass_block","known":true,"loaded_chunks":100,"entities":10,"players":0}],"#,
                r#""dimensions_truncated":false,"timestamp":1793873902000,"#,
                r#""jvm":{"heap_used_bytes":null,"heap_committed_bytes":null,"heap_max_bytes":null,"nonheap_used_bytes":null,"threads":null,"uptime_ms":null}},"#,
                r#""memory":null}"#
            )
        );
    }

    #[test]
    fn player_latency_keeps_zero_but_rejects_unavailable_samples() {
        let view = TelemetryView::from_data(&json!({"players": [
            {"ping": 0}, {}, {"ping": null}, {"ping": -1}, {"ping": "40"}
        ]}));
        let latencies: Vec<_> = view.players.iter().map(|p| p.latency_ms).collect();
        assert_eq!(latencies, [Some(0), None, None, None, None]);
    }

    #[test]
    fn vanilla_dimension_ids_are_normalised_across_versions() {
        // Modern prefixed/unprefixed ids, and bare legacy numeric ids, must all
        // collapse onto the same canonical dimension.
        let cases: &[(&str, &str, &str, &str)] = &[
            ("minecraft:overworld", "overworld", "主世界", "grass_block"),
            ("overworld", "overworld", "主世界", "grass_block"),
            ("0", "overworld", "主世界", "grass_block"),
            ("minecraft:the_nether", "the_nether", "下界", "netherrack"),
            ("the_nether", "the_nether", "下界", "netherrack"),
            ("nether", "the_nether", "下界", "netherrack"),
            ("-1", "the_nether", "下界", "netherrack"),
            ("minecraft:the_end", "the_end", "末地", "end_stone"),
            ("the_end", "the_end", "末地", "end_stone"),
            ("end", "the_end", "末地", "end_stone"),
            ("1", "the_end", "末地", "end_stone"),
        ];
        for (raw, key, label, icon) in cases {
            let dim = vanilla_dimension(Some(raw)).unwrap_or_else(|| panic!("{raw} must be known"));
            assert_eq!((dim.key, dim.label, dim.icon), (*key, *label, *icon), "raw id {raw}");
        }
    }

    #[test]
    fn dimension_normalisation_is_case_insensitive_and_trims() {
        let dim = vanilla_dimension(Some("  Minecraft:OverWorld  ")).unwrap();
        assert_eq!(dim.key, "overworld");
        assert_eq!(vanilla_dimension(Some("THE_NETHER")).unwrap().key, "the_nether");
        assert_eq!(vanilla_dimension(Some("End")).unwrap().key, "the_end");
    }

    #[test]
    fn modded_and_blank_dimensions_are_unknown() {
        for raw in [
            Some("twilightforest:twilight_forest"),
            Some("2"),
            Some("minecraft:overworld_the_sequel"),
            Some(""),
            Some("   "),
            None,
        ] {
            assert!(
                vanilla_dimension(raw).is_none(),
                "{raw:?} must be unknown"
            );
        }
    }

    #[test]
    fn dimension_view_preserves_raw_id_and_enriches_only_known_dimensions() {
        let data = json!({
            "dimensions": [
                {"id": "minecraft:overworld", "loaded_chunks": 12, "entities": 3, "players": 1},
                {"id": "twilightforest:twilight_forest", "loaded_chunks": 4},
                {"id": "0", "players": 2},
                {"id": ""},
                {}
            ]
        });
        let view = TelemetryView::from_data(&data);
        assert_eq!(view.dimensions.len(), 5);

        let overworld = &view.dimensions[0];
        assert_eq!(overworld.id.as_deref(), Some("minecraft:overworld"));
        assert_eq!(overworld.key, Some("overworld"));
        assert_eq!(overworld.label, Some("主世界"));
        assert_eq!(overworld.icon, Some("grass_block"));
        assert!(overworld.known);
        assert_eq!(overworld.loaded_chunks, Some(12));
        assert_eq!(overworld.entities, Some(3));
        assert_eq!(overworld.players, Some(1));

        // A modded id keeps its raw id but is not enriched, and unreported stats
        // stay null rather than becoming zero.
        let modded = &view.dimensions[1];
        assert_eq!(modded.id.as_deref(), Some("twilightforest:twilight_forest"));
        assert_eq!(modded.key, None);
        assert_eq!(modded.label, None);
        assert_eq!(modded.icon, None);
        assert!(!modded.known);
        assert_eq!(modded.loaded_chunks, Some(4));
        assert_eq!(modded.entities, None);
        assert_eq!(modded.players, None);

        // A legacy bare numeric id is recognised and its raw id preserved.
        let legacy = &view.dimensions[2];
        assert_eq!(legacy.id.as_deref(), Some("0"));
        assert_eq!(legacy.key, Some("overworld"));
        assert!(legacy.known);
        assert_eq!(legacy.loaded_chunks, None);
        assert_eq!(legacy.players, Some(2));

        // A blank id and a missing id are unknown with null metadata.
        for unknown in [&view.dimensions[3], &view.dimensions[4]] {
            assert_eq!(unknown.key, None);
            assert_eq!(unknown.label, None);
            assert_eq!(unknown.icon, None);
            assert!(!unknown.known);
        }
        assert_eq!(view.dimensions[3].id.as_deref(), Some(""));
        assert_eq!(view.dimensions[4].id, None);
    }

    #[tokio::test]
    async fn null_tps_is_preserved_and_absent_fields_stay_null() {
        // The bridge reports `tps: null` until it has a measured window; a payload
        // with the adapter fields absent (server not ready) must not invent zeros.
        let data = json!({
            "type": "telemetry",
            "timestamp": 42u64,
            "tps": null,
            "mspt": 3.4,
            "sample_ticks": 1,
            "sample_seconds": 0.0
        });
        let state = state_with(MockSource {
            instance: Some(instance("world", InstanceState::Running, None)),
            telemetry: Some(snapshot(data, false)),
        });
        let body = render(state, "world").await;
        assert_eq!(
            body,
            concat!(
                r#"{"instance_id":"world","state":"running","#,
                r#""bridge":{"connected":true,"stale":false,"received_at_ms":42},"#,
                r#""telemetry":{"tps":null,"mspt":3.4,"online_players":null,"players":[],"#,
                r#""players_truncated":null,"dimensions":[],"dimensions_truncated":null,"#,
                r#""timestamp":42,"#,
                r#""jvm":{"heap_used_bytes":null,"heap_committed_bytes":null,"heap_max_bytes":null,"nonheap_used_bytes":null,"threads":null,"uptime_ms":null}},"#,
                r#""memory":null}"#
            )
        );
    }

    #[tokio::test]
    async fn bridge_jvm_figures_are_projected_when_present() {
        // The in-process bridge reports JVM heap/non-heap/threads; they must surface
        // verbatim so the console can show real JVM memory instead of guessing.
        let data = json!({
            "type": "telemetry", "timestamp": 5u64, "tps": 20.0, "mspt": 1.0,
            "jvm_heap_used": 268435456u64, "jvm_heap_committed": 536870912u64,
            "jvm_heap_max": 2147483648u64, "jvm_nonheap_used": 104857600u64,
            "jvm_threads": 42u64, "jvm_uptime_ms": 987654u64
        });
        let state = state_with(MockSource {
            instance: Some(instance("world", InstanceState::Running, None)),
            telemetry: Some(snapshot(data, false)),
        });
        let body = render(state, "world").await;
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let jvm = &value["telemetry"]["jvm"];
        assert_eq!(jvm["heap_used_bytes"], 268435456u64);
        assert_eq!(jvm["heap_committed_bytes"], 536870912u64);
        assert_eq!(jvm["heap_max_bytes"], 2147483648u64);
        assert_eq!(jvm["nonheap_used_bytes"], 104857600u64);
        assert_eq!(jvm["threads"], 42u64);
        assert_eq!(jvm["uptime_ms"], 987654u64);
    }

    #[tokio::test]
    async fn stale_telemetry_is_disconnected_but_still_reported() {
        let data = json!({"type": "telemetry", "timestamp": 7u64, "tps": 20.0, "mspt": 5.0});
        let state = state_with(MockSource {
            instance: Some(instance("world", InstanceState::Running, None)),
            telemetry: Some(snapshot(data, true)),
        });
        let body = render(state, "world").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["bridge"]["connected"], json!(false));
        assert_eq!(value["bridge"]["stale"], json!(true));
        // The last snapshot is still surfaced; only `connected` is downgraded.
        assert_eq!(value["telemetry"]["tps"], json!(20.0));
    }

    #[tokio::test]
    async fn running_instance_reports_proc_rss_for_its_pid() {
        // Use this test process as a real, readable `/proc/<pid>/status` target.
        let state = state_with(MockSource {
            instance: Some(instance("world", InstanceState::Running, Some(std::process::id()))),
            telemetry: None,
        });
        let body = render(state, "world").await;
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["memory"]["source"], json!("proc_rss"));
        assert!(value["memory"]["rss_bytes"].as_u64().unwrap() > 0);
        assert!(
            value["memory"]["vm_size_bytes"].as_u64().unwrap()
                >= value["memory"]["rss_bytes"].as_u64().unwrap()
        );
    }

    #[test]
    fn proc_memory_is_absent_without_a_pid_or_readable_status() {
        assert!(read_proc_memory(None).is_none());
        // No process owns u32::MAX, so `/proc/<pid>/status` is unreadable.
        assert!(read_proc_memory(Some(u32::MAX)).is_none());
    }
}
