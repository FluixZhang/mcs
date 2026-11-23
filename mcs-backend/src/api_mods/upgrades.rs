//! Instance-scoped, journaled upgrade of explicitly selected physical files.
//! Browsing releases is read-only. Creation pins a single original JAR; planning
//! can extend that selection but only an authorized review may publish bytes.
//! `acquire(app,instance,target,artifact)` verifies a provider artifact and deep metadata;
//! `publish::{inventory,apply,reconcile}` own physical verification and publication.
mod acquisition;
mod analysis;
mod audit;
mod publish;
mod storage;
mod workflow;
#[cfg(test)]
mod workflow_tests;
use super::additions::AdditionsError as HttpError;
use super::{
    context_from_instance, sanitize_file, split_state, AppError, Application, ModsState,
    BRIDGE_COMPANION,
};
use crate::{application::StoredInstance, auth::Actor, modmeta::ModMetadata};
use axum::{
    extract::{Path, State},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs::File, sync::Arc};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Target {
    provider: String,
    project_id: String,
    version_id: String,
    #[serde(default)]
    manual_project: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Choice {
    file: String,
    #[serde(flatten)]
    target: Target,
}
#[derive(Deserialize)]
struct Create {
    sha512: String,
    #[serde(flatten)]
    choice: Choice,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct EditView {
    file: String,
    // Omit the legacy default to preserve its authenticated review digest for replanning.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    destination: String,
    target: Target,
    sha512: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct View {
    id: String,
    instance_id: String,
    unified_operation_id: String,
    file: String,
    sha512: String,
    target: Target,
    revision: u64,
    phase: String,
    analysis: Option<analysis::Analysis>,
    edits: Vec<EditView>,
    changed_files: Vec<String>,
    #[serde(default)]
    accepted: Vec<String>,
    message: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    view: View,
    actor: String,
    started: String,
    inventory: BTreeMap<String, String>,
    artifacts: Vec<String>,
    environment: serde_json::Value,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Decision {
    revision: u64,
    #[serde(default)]
    accepted: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanBody {
    revision: u64,
    edits: Vec<Choice>,
}
fn terminal(phase: &str) -> bool {
    matches!(phase, "completed" | "cancelled" | "failed")
}
fn conflict(s: impl Into<String>) -> AppError {
    AppError::Conflict(s.into())
}
fn validate(c: &Choice) -> Result<(), AppError> {
    sanitize_file(&c.file).map_err(|_| AppError::Invalid("模组文件名不合法".into()))?;
    if split_state(&c.file).is_some_and(|(base, _)| base.eq_ignore_ascii_case(BRIDGE_COMPANION)) {
        return Err(conflict("不可替换平台桥接模组"));
    }
    if !matches!(c.target.provider.as_str(), "mr" | "cf")
        || [&c.target.project_id, &c.target.version_id]
            .into_iter()
            .any(|id| {
                id.is_empty()
                    || id.len() > 96
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
    {
        return Err(AppError::Invalid("平台、项目或版本无效".into()));
    }
    Ok(())
}
fn runtime(ctx: &super::ModsContext) -> BTreeMap<String, Option<String>> {
    let mut versions = BTreeMap::from([
        ("minecraft".into(), Some(ctx.mc_version.clone())),
        ("java".into(), ctx.java_version.clone()),
    ]);
    if let Some(loader) = ctx.loader {
        let key = super::additions::validation::loader_str(loader);
        versions.insert(key.to_owned(), ctx.loader_version.clone());
        if key == "fabric" {
            versions.insert("fabricloader".into(), ctx.loader_version.clone());
        }
    }
    versions
}
fn authorize(r: &Record, actor: &str, op: &str, rev: Option<u64>) -> Result<(), AppError> {
    if r.actor != actor || r.view.id != op {
        return Err(AppError::NotFound);
    }
    if rev.is_some_and(|v| v != r.view.revision) {
        return Err(conflict("升级计划已变化，请刷新"));
    }
    Ok(())
}
async fn read_view(
    app: &Application,
    actor: &str,
    id: &str,
    op: Option<&str>,
) -> Result<Option<View>, HttpError> {
    let instance = app.get(id).await?;
    let fd = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
        .map_err(|_| AppError::Unavailable)?;
    let Some(mut r) = storage::load(&fd, id)? else {
        return Ok(None);
    };
    if r.actor != actor {
        if op.is_none() && !terminal(&r.view.phase) {
            return Err(HttpError::Conflict("其他用户正在升级模组".into()));
        }
        return Ok(None);
    }
    if op.is_some_and(|x| x != r.view.id) {
        return Ok(None);
    }
    // Only a lost worker projects recovery. GET never initiates filesystem work.
    if matches!(r.view.phase.as_str(), "preparing" | "executing") && app.try_mod_upgrade(id).is_ok()
    {
        r.view.phase = "recovery_required".into();
    }
    Ok(Some(r.view))
}
async fn latest(
    State(s): State<Arc<ModsState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<Json<Option<View>>, HttpError> {
    Ok(Json(read_view(&s.app, &a.sub, &id, None).await?))
}
async fn one(
    State(s): State<Arc<ModsState>>,
    Extension(a): Extension<Actor>,
    Path((id, op)): Path<(String, String)>,
) -> Result<Json<View>, HttpError> {
    Ok(Json(
        read_view(&s.app, &a.sub, &id, Some(&op))
            .await?
            .ok_or(AppError::NotFound)?,
    ))
}
async fn create(
    State(s): State<Arc<ModsState>>,
    Extension(a): Extension<Actor>,
    Path(id): Path<String>,
    Json(b): Json<Create>,
) -> Result<Json<View>, HttpError> {
    Ok(Json(
        tokio::spawn(async move { workflow::create(&s.app, &id, &a.sub, b).await })
            .await
            .map_err(|_| AppError::Unavailable)??,
    ))
}
#[derive(Clone)]
enum Action {
    Confirm(Vec<String>),
    Decide(Vec<String>),
    Cancel,
    Recover,
    Plan(Vec<Choice>),
}
async fn action(
    s: Arc<ModsState>,
    a: Actor,
    path: (String, String),
    revision: u64,
    act: Action,
) -> Result<Json<View>, HttpError> {
    Ok(Json(
        tokio::spawn(async move {
            workflow::action(&s.app, &path.0, &path.1, &a.sub, revision, act).await
        })
        .await
        .map_err(|_| AppError::Unavailable)??,
    ))
}
macro_rules! handler {
    ($name:ident,$act:expr) => {
        async fn $name(
            State(s): State<Arc<ModsState>>,
            Extension(a): Extension<Actor>,
            Path(p): Path<(String, String)>,
            Json(b): Json<Decision>,
        ) -> Result<Json<View>, HttpError> {
            let rev = b.revision;
            action(s, a, p, rev, $act(b)).await
        }
    };
}
handler!(confirm, |b: Decision| Action::Confirm(b.accepted));
handler!(decisions, |b: Decision| Action::Decide(b.accepted));
handler!(cancel, |_| Action::Cancel);
handler!(recover, |_| Action::Recover);
async fn plan(
    State(s): State<Arc<ModsState>>,
    Extension(a): Extension<Actor>,
    Path(p): Path<(String, String)>,
    Json(b): Json<PlanBody>,
) -> Result<Json<View>, HttpError> {
    action(s, a, p, b.revision, Action::Plan(b.edits)).await
}
pub(super) fn routes() -> Router<Arc<ModsState>> {
    Router::new()
        .route("/api/instances/:id/mods/upgrades", get(latest).post(create))
        .route("/api/instances/:id/mods/upgrades/:op", get(one))
        .route(
            "/api/instances/:id/mods/upgrades/:op/confirm",
            post(confirm),
        )
        .route("/api/instances/:id/mods/upgrades/:op/cancel", post(cancel))
        .route(
            "/api/instances/:id/mods/upgrades/:op/recover",
            post(recover),
        )
        .route("/api/instances/:id/mods/upgrades/:op/plan", post(plan))
        .route(
            "/api/instances/:id/mods/upgrades/:op/decisions",
            post(decisions),
        )
}
