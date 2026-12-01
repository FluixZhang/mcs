//! Validation Lab configuration backed by `ConfigStore` namespace `"bridge_validation"`.

use super::{failure, Error, Lab};
use crate::config::{ConfigStore, ConfigValue};
use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

pub(super) const NAMESPACE: &str = "bridge_validation";

pub(super) const KEY_OPTIMISTIC_MINOR_MATCH_DEFAULT: &str = "optimistic_minor_match_default";
pub(super) const KEY_ULTRA_OPTIMISTIC_MATCH_DEFAULT: &str = "ultra_optimistic_match_default";
pub(super) const KEY_STOP_ON_UNMATCHED_DEFAULT: &str = "stop_on_unmatched_default";
pub(super) const KEY_SEED_CLEANUP_POLICY: &str = "seed_cleanup_policy";
pub(super) const KEY_RETAIN_FAILED_WORK_DIR: &str = "retain_failed_work_dir";
pub(super) const KEY_MAX_RETAINED_WORK_DIRS: &str = "max_retained_work_dirs";
pub(super) const KEY_MAX_RETAINED_SEEDS: &str = "max_retained_seeds";
pub(super) const KEY_DEFAULT_MAX_CANDIDATES: &str = "default_max_candidates";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SeedCleanupPolicy {
    AfterTarget,
    AfterJob,
    Retain,
}

impl Default for SeedCleanupPolicy {
    fn default() -> Self {
        Self::AfterTarget
    }
}

impl SeedCleanupPolicy {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::AfterTarget => "after_target",
            Self::AfterJob => "after_job",
            Self::Retain => "retain",
        }
    }

    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "after_target" => Some(Self::AfterTarget),
            "after_job" => Some(Self::AfterJob),
            "retain" => Some(Self::Retain),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LabConfig {
    pub(super) optimistic_minor_match_default: bool,
    #[serde(default)]
    pub(super) ultra_optimistic_match_default: bool,
    pub(super) stop_on_unmatched_default: bool,
    pub(super) seed_cleanup_policy: SeedCleanupPolicy,
    pub(super) retain_failed_work_dir: bool,
    pub(super) max_retained_work_dirs: usize,
    pub(super) max_retained_seeds: usize,
    pub(super) default_max_candidates: usize,
}

impl Default for LabConfig {
    fn default() -> Self {
        Self {
            optimistic_minor_match_default: true,
            ultra_optimistic_match_default: false,
            stop_on_unmatched_default: true,
            seed_cleanup_policy: SeedCleanupPolicy::AfterTarget,
            retain_failed_work_dir: false,
            max_retained_work_dirs: 5,
            max_retained_seeds: 0,
            default_max_candidates: 2,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LabConfigUpdate {
    #[serde(default)]
    pub(super) optimistic_minor_match_default: Option<bool>,
    #[serde(default)]
    pub(super) ultra_optimistic_match_default: Option<bool>,
    #[serde(default)]
    pub(super) stop_on_unmatched_default: Option<bool>,
    #[serde(default)]
    pub(super) seed_cleanup_policy: Option<SeedCleanupPolicy>,
    #[serde(default)]
    pub(super) retain_failed_work_dir: Option<bool>,
    #[serde(default)]
    pub(super) max_retained_work_dirs: Option<usize>,
    #[serde(default)]
    pub(super) max_retained_seeds: Option<usize>,
    #[serde(default)]
    pub(super) default_max_candidates: Option<usize>,
}

fn bad_config(msg: impl Into<String>) -> Error {
    let message = msg.into();
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": "invalid_lab_config", "message": message})),
    )
}

pub(super) async fn load(store: &dyn ConfigStore) -> LabConfig {
    let mut cfg = LabConfig::default();

    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_OPTIMISTIC_MINOR_MATCH_DEFAULT).await {
        cfg.optimistic_minor_match_default = v;
    }
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_ULTRA_OPTIMISTIC_MATCH_DEFAULT).await {
        cfg.ultra_optimistic_match_default = v;
    }
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_STOP_ON_UNMATCHED_DEFAULT).await {
        cfg.stop_on_unmatched_default = v;
    }
    if let Ok(ConfigValue::String(s)) = store.get(NAMESPACE, KEY_SEED_CLEANUP_POLICY).await {
        if let Some(policy) = SeedCleanupPolicy::parse(&s) {
            cfg.seed_cleanup_policy = policy;
        }
    }
    if let Ok(ConfigValue::Boolean(v)) = store.get(NAMESPACE, KEY_RETAIN_FAILED_WORK_DIR).await {
        cfg.retain_failed_work_dir = v;
    }
    if let Ok(ConfigValue::Integer(v)) = store.get(NAMESPACE, KEY_MAX_RETAINED_WORK_DIRS).await {
        if (0..=50).contains(&v) {
            cfg.max_retained_work_dirs = v as usize;
        }
    }
    if let Ok(ConfigValue::Integer(v)) = store.get(NAMESPACE, KEY_MAX_RETAINED_SEEDS).await {
        if (0..=500).contains(&v) {
            cfg.max_retained_seeds = v as usize;
        }
    }
    if let Ok(ConfigValue::Integer(v)) = store.get(NAMESPACE, KEY_DEFAULT_MAX_CANDIDATES).await {
        if (1..=10).contains(&v) {
            cfg.default_max_candidates = v as usize;
        }
    }
    cfg
}

pub(super) async fn update(
    store: &dyn ConfigStore,
    patch: LabConfigUpdate,
) -> Result<LabConfig, Error> {
    if let Some(v) = patch.max_retained_work_dirs {
        if v > 50 {
            return Err(bad_config("max_retained_work_dirs must be in 0..=50"));
        }
    }
    if let Some(v) = patch.max_retained_seeds {
        if v > 500 {
            return Err(bad_config("max_retained_seeds must be in 0..=500"));
        }
    }
    if let Some(v) = patch.default_max_candidates {
        if !(1..=10).contains(&v) {
            return Err(bad_config("default_max_candidates must be in 1..=10"));
        }
    }

    let mut updates: Vec<(&'static str, ConfigValue)> = Vec::new();
    if let Some(v) = patch.optimistic_minor_match_default {
        updates.push((KEY_OPTIMISTIC_MINOR_MATCH_DEFAULT, ConfigValue::Boolean(v)));
    }
    if let Some(v) = patch.ultra_optimistic_match_default {
        updates.push((KEY_ULTRA_OPTIMISTIC_MATCH_DEFAULT, ConfigValue::Boolean(v)));
    }
    if let Some(v) = patch.stop_on_unmatched_default {
        updates.push((KEY_STOP_ON_UNMATCHED_DEFAULT, ConfigValue::Boolean(v)));
    }
    if let Some(v) = patch.seed_cleanup_policy {
        updates.push((KEY_SEED_CLEANUP_POLICY, ConfigValue::String(v.as_str().into())));
    }
    if let Some(v) = patch.retain_failed_work_dir {
        updates.push((KEY_RETAIN_FAILED_WORK_DIR, ConfigValue::Boolean(v)));
    }
    if let Some(v) = patch.max_retained_work_dirs {
        updates.push((KEY_MAX_RETAINED_WORK_DIRS, ConfigValue::Integer(v as i64)));
    }
    if let Some(v) = patch.max_retained_seeds {
        updates.push((KEY_MAX_RETAINED_SEEDS, ConfigValue::Integer(v as i64)));
    }
    if let Some(v) = patch.default_max_candidates {
        updates.push((KEY_DEFAULT_MAX_CANDIDATES, ConfigValue::Integer(v as i64)));
    }

    for (key, val) in updates {
        store.set(NAMESPACE, key, val).await.map_err(|err| {
            tracing::warn!(%err, key, "failed to persist bridge_validation config");
            failure(StatusCode::SERVICE_UNAVAILABLE, "lab_config_unavailable")
        })?;
    }

    Ok(load(store).await)
}

pub(super) async fn get_config(State(s): State<Arc<Lab>>) -> Result<Json<LabConfig>, Error> {
    Ok(Json(load(s.app.config_store().as_ref()).await))
}

pub(super) async fn put_config(
    State(s): State<Arc<Lab>>,
    Json(patch): Json<LabConfigUpdate>,
) -> Result<Json<LabConfig>, Error> {
    let updated = update(s.app.config_store().as_ref(), patch).await?;
    Ok(Json(updated))
}
