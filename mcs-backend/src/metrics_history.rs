//! Time-series runtime metrics sampling, retention, windowing and downsampling.
//!
//! Periodically samples active (`running` / `starting`) instances into SQLite
//! (`instance_metrics_samples`) and aggregates raw samples into bounded buckets
//! for `GET /api/instances/:id/metrics/history`.

use crate::api_metrics::{read_proc_memory, state_label};
use crate::application::{AppError, Application, SqliteStore, StoredInstance};
use crate::bridge::TelemetrySnapshot;
use crate::instance::InstanceState;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Background sampler cadence.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);

/// Retain slightly more than 24h (25h) so the oldest bucket of a `24h` query
/// is never clipped at the boundary.
pub const RETENTION_MS: i64 = 25 * 60 * 60 * 1000;

/// Hard per-instance row ceiling so SQLite stays bounded even under clock jumps.
/// 25h at 15s is 6,000 rows; 8,000 leaves generous headroom while remaining small.
pub const MAX_ROWS_PER_INSTANCE: usize = 8_000;

/// Run retention pruning once every 20 ticks (~5 minutes at 15s cadence).
const PRUNE_EVERY_TICKS: u64 = 20;

/// One persisted runtime metrics observation for an instance.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSample {
    pub instance_id: String,
    pub sampled_at_ms: i64,
    pub state: String,
    pub bridge_connected: bool,
    pub tps: Option<f64>,
    pub mspt: Option<f64>,
    pub online_players: Option<i64>,
    pub heap_used_bytes: Option<i64>,
    pub heap_max_bytes: Option<i64>,
    pub rss_bytes: Option<i64>,
}

/// Supported query windows for `/api/instances/:id/metrics/history`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricsWindow {
    M15,
    H1,
    H6,
    H24,
}

impl MetricsWindow {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim) {
            None | Some("") | Some("1h") => Ok(Self::H1),
            Some("15m") => Ok(Self::M15),
            Some("6h") => Ok(Self::H6),
            Some("24h") => Ok(Self::H24),
            Some(other) => Err(format!(
                "Invalid metrics window '{other}'; expected one of: 15m, 1h, 6h, 24h"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::M15 => "15m",
            Self::H1 => "1h",
            Self::H6 => "6h",
            Self::H24 => "24h",
        }
    }

    pub const fn duration_ms(self) -> i64 {
        match self {
            Self::M15 => 15 * 60 * 1000,
            Self::H1 => 60 * 60 * 1000,
            Self::H6 => 6 * 60 * 60 * 1000,
            Self::H24 => 24 * 60 * 60 * 1000,
        }
    }

    /// Bucket resolution chosen so every window emits at most 60..=240 points:
    /// - `15m`: 15s (<= 60 points)
    /// - `1h`:  30s (<= 120 points)
    /// - `6h`:  2m  (<= 180 points)
    /// - `24h`: 6m  (<= 240 points)
    pub const fn resolution_ms(self) -> i64 {
        match self {
            Self::M15 => 15_000,
            Self::H1 => 30_000,
            Self::H6 => 120_000,
            Self::H24 => 360_000,
        }
    }
}

/// One aggregated time-series point returned to the frontend.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MetricsHistoryPoint {
    pub timestamp_ms: i64,
    pub state: String,
    pub bridge_connected: bool,
    pub tps: Option<f64>,
    pub mspt: Option<f64>,
    pub online_players: Option<i64>,
    pub heap_used_bytes: Option<i64>,
    pub heap_max_bytes: Option<i64>,
    pub rss_bytes: Option<i64>,
    pub sample_count: u32,
}

/// Response payload for `GET /api/instances/:id/metrics/history`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MetricsHistoryResponse {
    pub instance_id: String,
    pub window: &'static str,
    pub resolution_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    pub points: Vec<MetricsHistoryPoint>,
}

/// Current wall-clock time in epoch milliseconds.
pub fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Pure helper that projects an instance + optional bridge telemetry + optional
/// process RSS into a storable [`MetricsSample`]. Missing or non-finite values
/// remain `None` rather than fabricated zeros.
pub fn build_sample(
    instance: &StoredInstance,
    telemetry: Option<&TelemetrySnapshot>,
    rss_bytes: Option<u64>,
    sampled_at_ms: i64,
) -> MetricsSample {
    let bridge_connected = telemetry.is_some_and(|snapshot| !snapshot.stale);
    let data = telemetry.map(|snapshot| &snapshot.data);
    MetricsSample {
        instance_id: instance.metadata.id.clone(),
        sampled_at_ms,
        state: state_label(instance.metadata.state),
        bridge_connected,
        tps: data
            .and_then(|d| d.get("tps"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite()),
        mspt: data
            .and_then(|d| d.get("mspt"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite()),
        online_players: data
            .and_then(|d| d.get("online_players"))
            .and_then(Value::as_u64)
            .and_then(|v| i64::try_from(v).ok()),
        heap_used_bytes: data
            .and_then(|d| d.get("jvm_heap_used"))
            .and_then(Value::as_u64)
            .and_then(|v| i64::try_from(v).ok()),
        heap_max_bytes: data
            .and_then(|d| d.get("jvm_heap_max"))
            .and_then(Value::as_u64)
            .and_then(|v| i64::try_from(v).ok()),
        rss_bytes: rss_bytes.and_then(|v| i64::try_from(v).ok()),
    }
}

/// Filter and downsample raw samples into ascending time buckets bounded by
/// `window.resolution_ms()`. Empty buckets are omitted.
pub fn build_history_response(
    instance_id: String,
    window: MetricsWindow,
    from_ms: i64,
    to_ms: i64,
    samples: Vec<MetricsSample>,
) -> MetricsHistoryResponse {
    let resolution_ms = window.resolution_ms();
    let mut buckets: BTreeMap<i64, Vec<MetricsSample>> = BTreeMap::new();
    for sample in samples {
        if sample.sampled_at_ms < from_ms || sample.sampled_at_ms > to_ms {
            continue;
        }
        let bucket_key = sample.sampled_at_ms.div_euclid(resolution_ms);
        buckets.entry(bucket_key).or_default().push(sample);
    }

    let points = buckets
        .into_values()
        .map(|mut group| {
            group.sort_by_key(|s| s.sampled_at_ms);
            aggregate_bucket(&group)
        })
        .collect();

    MetricsHistoryResponse {
        instance_id,
        window: window.as_str(),
        resolution_ms,
        from_ms,
        to_ms,
        points,
    }
}

fn aggregate_bucket(group: &[MetricsSample]) -> MetricsHistoryPoint {
    let last = group.last().expect("bucket is non-empty");
    let bridge_connected = group.iter().any(|s| s.bridge_connected);
    let tps = mean_f64(group.iter().filter_map(|s| s.tps));
    let mspt = mean_f64(group.iter().filter_map(|s| s.mspt));
    let online_players = mean_i64(group.iter().filter_map(|s| s.online_players));
    let heap_used_bytes = mean_i64(group.iter().filter_map(|s| s.heap_used_bytes));
    let heap_max_bytes = group.iter().rev().find_map(|s| s.heap_max_bytes);
    let rss_bytes = mean_i64(group.iter().filter_map(|s| s.rss_bytes));

    MetricsHistoryPoint {
        timestamp_ms: last.sampled_at_ms,
        state: last.state.clone(),
        bridge_connected,
        tps,
        mspt,
        online_players,
        heap_used_bytes,
        heap_max_bytes,
        rss_bytes,
        sample_count: u32::try_from(group.len()).unwrap_or(u32::MAX),
    }
}

fn mean_f64(values: impl Iterator<Item = f64>) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for value in values {
        if value.is_finite() {
            sum += value;
            count += 1;
        }
    }
    (count > 0).then(|| sum / count as f64)
}

fn mean_i64(values: impl Iterator<Item = i64>) -> Option<i64> {
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for value in values {
        sum += value as f64;
        count += 1;
    }
    (count > 0).then(|| (sum / count as f64).round() as i64)
}

/// Collect samples for all currently `running` or `starting` instances.
pub async fn collect_active_samples(
    app: &Application,
    sampled_at_ms: i64,
) -> Result<Vec<MetricsSample>, AppError> {
    let instances = app.list().await?;
    let mut samples = Vec::new();
    for instance in instances {
        if !matches!(
            instance.metadata.state,
            InstanceState::Running | InstanceState::Starting
        ) {
            continue;
        }
        let id = &instance.metadata.id;
        let telemetry = match app.bridge_telemetry(id).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::debug!(instance_id = %id, %error, "Bridge telemetry unavailable during metrics sample");
                None
            }
        };
        let rss_bytes = read_proc_memory(instance.metadata.pid).map(|m| m.rss_bytes);
        samples.push(build_sample(
            &instance,
            telemetry.as_ref(),
            rss_bytes,
            sampled_at_ms,
        ));
    }
    Ok(samples)
}

/// Run a single sampling pass and optionally prune expired/overflow rows.
pub async fn sample_and_persist(
    app: &Application,
    store: &SqliteStore,
    sampled_at_ms: i64,
    prune: bool,
) -> Result<usize, AppError> {
    let samples = collect_active_samples(app, sampled_at_ms).await?;
    let count = samples.len();
    if count > 0 {
        store.insert_metrics_samples(samples).await?;
    }
    if prune {
        let cutoff_ms = sampled_at_ms.saturating_sub(RETENTION_MS);
        store
            .prune_metrics_samples(cutoff_ms, MAX_ROWS_PER_INSTANCE)
            .await?;
    }
    Ok(count)
}

/// Spawn the background metrics sampler task. Stops automatically when the
/// application shuts down or is dropped, and can also be aborted directly.
pub fn spawn_sampler(app: Arc<Application>, store: Arc<SqliteStore>) -> tokio::task::JoinHandle<()> {
    let weak = Arc::downgrade(&app);
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(SAMPLE_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticks: u64 = 0;
        loop {
            timer.tick().await;
            let Some(app) = weak.upgrade() else {
                break;
            };
            if app.is_closing() {
                break;
            }
            let prune = ticks.is_multiple_of(PRUNE_EVERY_TICKS);
            ticks = ticks.wrapping_add(1);
            if let Err(error) = sample_and_persist(&app, &store, epoch_ms(), prune).await {
                tracing::warn!(%error, "Periodic metrics sampling failed");
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::types::LaunchSpec;
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Instant;

    fn sample_instance(id: &str, state: InstanceState, pid: Option<u32>) -> StoredInstance {
        StoredInstance {
            metadata: crate::instance::InstanceMetadata {
                id: id.into(),
                name: id.into(),
                mc_version: "1.21.1".into(),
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

    fn snapshot(data: Value, stale: bool) -> TelemetrySnapshot {
        TelemetrySnapshot {
            data,
            received_at: Instant::now(),
            transport_received_at: Instant::now(),
            stale,
        }
    }

    #[test]
    fn window_parsing_and_resolutions_stay_bounded() {
        assert_eq!(MetricsWindow::parse(None).unwrap(), MetricsWindow::H1);
        assert_eq!(MetricsWindow::parse(Some("")).unwrap(), MetricsWindow::H1);
        assert_eq!(MetricsWindow::parse(Some("15m")).unwrap(), MetricsWindow::M15);
        assert_eq!(MetricsWindow::parse(Some("1h")).unwrap(), MetricsWindow::H1);
        assert_eq!(MetricsWindow::parse(Some("6h")).unwrap(), MetricsWindow::H6);
        assert_eq!(MetricsWindow::parse(Some("24h")).unwrap(), MetricsWindow::H24);
        assert!(MetricsWindow::parse(Some("7d")).is_err());
        assert!(MetricsWindow::parse(Some("bogus")).is_err());

        for w in [
            MetricsWindow::M15,
            MetricsWindow::H1,
            MetricsWindow::H6,
            MetricsWindow::H24,
        ] {
            let max_buckets = w.duration_ms() / w.resolution_ms();
            assert!(
                (60..=240).contains(&max_buckets),
                "{w:?} bucket count {max_buckets} out of expected 60..=240 range"
            );
        }
    }

    #[test]
    fn build_sample_extracts_telemetry_and_preserves_nulls() {
        let inst = sample_instance("world", InstanceState::Running, Some(123));
        let snap = snapshot(
            json!({
                "tps": 19.8,
                "mspt": 4.5,
                "online_players": 5,
                "jvm_heap_used": 500_000_000u64,
                "jvm_heap_max": 2_000_000_000u64,
            }),
            false,
        );
        let sample = build_sample(&inst, Some(&snap), Some(900_000_000), 1_700_000_000_000);
        assert_eq!(sample.instance_id, "world");
        assert_eq!(sample.state, "running");
        assert!(sample.bridge_connected);
        assert_eq!(sample.tps, Some(19.8));
        assert_eq!(sample.mspt, Some(4.5));
        assert_eq!(sample.online_players, Some(5));
        assert_eq!(sample.heap_used_bytes, Some(500_000_000));
        assert_eq!(sample.heap_max_bytes, Some(2_000_000_000));
        assert_eq!(sample.rss_bytes, Some(900_000_000));

        // Stale telemetry marks bridge_connected=false while still preserving values.
        let stale_snap = snapshot(json!({"tps": null, "mspt": 2.0}), true);
        let stale_sample = build_sample(&inst, Some(&stale_snap), None, 1_700_000_015_000);
        assert!(!stale_sample.bridge_connected);
        assert_eq!(stale_sample.tps, None);
        assert_eq!(stale_sample.mspt, Some(2.0));
        assert_eq!(stale_sample.rss_bytes, None);
    }

    #[test]
    fn history_downsampling_filters_window_and_aggregates_buckets() {
        let base = 1_700_000_040_000i64; // divisible by 30_000? 1_700_000_040_000 / 30_000 = 56_666_668 exact!
        let from_ms = base;
        let to_ms = base + MetricsWindow::H1.duration_ms();
        let samples = vec![
            // Out of window (before from_ms) -> ignored
            MetricsSample {
                instance_id: "a".into(),
                sampled_at_ms: base - 15_000,
                state: "running".into(),
                bridge_connected: true,
                tps: Some(10.0),
                mspt: Some(50.0),
                online_players: Some(99),
                heap_used_bytes: Some(100),
                heap_max_bytes: Some(1000),
                rss_bytes: Some(200),
            },
            // Bucket 0: two samples at +0s and +15s
            MetricsSample {
                instance_id: "a".into(),
                sampled_at_ms: base + 1_000,
                state: "starting".into(),
                bridge_connected: false,
                tps: None,
                mspt: Some(10.0),
                online_players: Some(2),
                heap_used_bytes: Some(100),
                heap_max_bytes: Some(1000),
                rss_bytes: Some(300),
            },
            MetricsSample {
                instance_id: "a".into(),
                sampled_at_ms: base + 16_000,
                state: "running".into(),
                bridge_connected: true,
                tps: Some(20.0),
                mspt: Some(20.0),
                online_players: Some(4),
                heap_used_bytes: Some(300),
                heap_max_bytes: Some(2000),
                rss_bytes: Some(500),
            },
            // Bucket 2 (gap at bucket 1 -> omitted): one sample at +60s
            MetricsSample {
                instance_id: "a".into(),
                sampled_at_ms: base + 65_000,
                state: "running".into(),
                bridge_connected: false,
                tps: None,
                mspt: None,
                online_players: None,
                heap_used_bytes: None,
                heap_max_bytes: None,
                rss_bytes: Some(600),
            },
            // Out of window (after to_ms) -> ignored
            MetricsSample {
                instance_id: "a".into(),
                sampled_at_ms: to_ms + 1_000,
                state: "running".into(),
                bridge_connected: true,
                tps: Some(15.0),
                mspt: None,
                online_players: None,
                heap_used_bytes: None,
                heap_max_bytes: None,
                rss_bytes: None,
            },
        ];

        let resp = build_history_response("a".into(), MetricsWindow::H1, from_ms, to_ms, samples);
        assert_eq!(resp.instance_id, "a");
        assert_eq!(resp.window, "1h");
        assert_eq!(resp.resolution_ms, 30_000);
        assert_eq!(resp.from_ms, from_ms);
        assert_eq!(resp.to_ms, to_ms);
        assert_eq!(resp.points.len(), 2);

        let p0 = &resp.points[0];
        assert_eq!(p0.timestamp_ms, base + 16_000);
        assert_eq!(p0.state, "running");
        assert!(p0.bridge_connected);
        assert_eq!(p0.tps, Some(20.0));
        assert_eq!(p0.mspt, Some(15.0));
        assert_eq!(p0.online_players, Some(3));
        assert_eq!(p0.heap_used_bytes, Some(200));
        assert_eq!(p0.heap_max_bytes, Some(2000));
        assert_eq!(p0.rss_bytes, Some(400));
        assert_eq!(p0.sample_count, 2);

        let p1 = &resp.points[1];
        assert_eq!(p1.timestamp_ms, base + 65_000);
        assert!(!p1.bridge_connected);
        assert_eq!(p1.tps, None);
        assert_eq!(p1.rss_bytes, Some(600));
        assert_eq!(p1.sample_count, 1);
    }

    #[tokio::test]
    async fn sqlite_insert_query_and_retention_pruning() {
        let store = SqliteStore::open(":memory:").await.unwrap();
        let samples: Vec<MetricsSample> = (0..10)
            .map(|i| MetricsSample {
                instance_id: "srv-1".into(),
                sampled_at_ms: 1_000_000 + i * 15_000,
                state: "running".into(),
                bridge_connected: i % 2 == 0,
                tps: Some(19.0 + (i as f64) * 0.1),
                mspt: Some(5.0),
                online_players: Some(i),
                heap_used_bytes: Some(100_000 + i * 1_000),
                heap_max_bytes: Some(500_000),
                rss_bytes: Some(200_000),
            })
            .collect();
        let other = MetricsSample {
            instance_id: "srv-2".into(),
            sampled_at_ms: 1_000_000 + 9 * 15_000,
            state: "starting".into(),
            bridge_connected: false,
            tps: None,
            mspt: None,
            online_players: None,
            heap_used_bytes: None,
            heap_max_bytes: None,
            rss_bytes: Some(150_000),
        };
        let mut all = samples.clone();
        all.push(other.clone());
        store.insert_metrics_samples(all).await.unwrap();

        // Query time slice for srv-1
        let slice = store
            .query_metrics_samples("srv-1", 1_000_000 + 2 * 15_000, 1_000_000 + 5 * 15_000)
            .await
            .unwrap();
        assert_eq!(slice.len(), 4);
        assert_eq!(slice[0].online_players, Some(2));
        assert_eq!(slice[3].online_players, Some(5));

        // Prune by cutoff_ms: drop first 3 samples of srv-1 (i=0,1,2)
        let deleted = store
            .prune_metrics_samples(1_000_000 + 3 * 15_000, 100)
            .await
            .unwrap();
        assert_eq!(deleted, 3);
        let remaining = store
            .query_metrics_samples("srv-1", 0, i64::MAX)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 7);
        assert_eq!(remaining[0].online_players, Some(3));

        // Prune by max_rows_per_instance: keep only newest 4 for srv-1; srv-2 untouched
        let deleted_cap = store.prune_metrics_samples(0, 4).await.unwrap();
        assert_eq!(deleted_cap, 3);
        let capped = store
            .query_metrics_samples("srv-1", 0, i64::MAX)
            .await
            .unwrap();
        assert_eq!(capped.len(), 4);
        assert_eq!(capped[0].online_players, Some(6));
        assert_eq!(capped[3].online_players, Some(9));
        assert_eq!(
            store
                .query_metrics_samples("srv-2", 0, i64::MAX)
                .await
                .unwrap(),
            vec![other]
        );
    }
}
