//! Fabric/NeoForge squaremap default publication and targeted rendering. Never honor a path supplied
//! by server YAML or proxy the mod's embedded web server.
use super::{reply, value};
use crate::{
    application::Application,
    instance_files::{self as fs, Error, Result, Root},
};
use axum::{
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc};
use tokio::sync::Semaphore;
mod installation;
mod render;
mod status;
const TILES: &str = "squaremap/web/tiles";
const INDEX: &str = "squaremap/web/tiles/settings.json";
const INDEX_LIMIT: u64 = 256 * 1024;
static ASSETS: Semaphore = Semaphore::const_new(12);
static STATUS: Semaphore = Semaphore::const_new(2);

pub(super) fn routes() -> Router<Arc<Application>> {
    Router::new()
        .route("/api/instances/:id/world/status", get(status_route))
        .route(
            "/api/instances/:id/world/render-chunk",
            axum::routing::post(render::chunk).layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .route("/api/instances/:id/world/regions", get(regions))
        .route("/api/instances/:id/world/occupancy", get(occupancy))
        .route(
            "/api/instances/:id/world/occupancy/batch",
            get(occupancy_batch),
        )
        .route("/api/instances/:id/world/region", get(region))
        .route("/api/instances/:id/world/map/:kind", get(global))
        .route("/api/instances/:id/world/map/:map/:kind", get(per_world))
        .route(
            "/api/instances/:id/world/map/:map/tiles/:zoom/:x/:z",
            get(tile),
        )
}
async fn status_route(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
) -> Result<Response> {
    let permit = STATUS
        .try_acquire()
        .map_err(|_| Error(429, "世界读取繁忙"))?;
    let (fd, instance, run) = app.world_read_context(&id, true).await?;
    let state = instance.metadata.state;
    let pid = instance.metadata.pid;
    let recovery = instance.recovery_required;
    let created = instance.metadata.created_at.clone();
    let disk_run = run.clone();
    // The permit travels with the blocking task on disconnect, and returns
    // with its result so it also bounds simultaneous bridge round trips.
    let (_permit, mut view) = tokio::task::spawn_blocking(move || {
        let view = status::snapshot(&Root::new(fd)?, &instance, disk_run.as_deref());
        Ok::<_, Error>((permit, view))
    })
    .await
    .map_err(|_| Error(503, "世界读取失败"))??;
    if status::probe_eligible(
        state,
        pid,
        recovery,
        run.as_deref(),
        view["enabled"].as_bool(),
    ) && app.active_run_log_id(&id).await == run
    {
        // Only cancel the async completion (BridgeRuntime's PendingGuard cleans
        // up its request ID), never a blocking disk scan. No command is sent.
        let completion = tokio::time::timeout(
            std::time::Duration::from_millis(750),
            app.complete_console_command(&id, "squarema", 8),
        )
        .await;
        if completion.is_ok_and(|r| r.is_ok_and(|r| status::squaremap_completion(&r))) {
            // A response to a different run/instance must not upgrade evidence.
            let (_, current, current_run) = app.world_read_context(&id, true).await?;
            if current_run == run
                && current.metadata.created_at == created
                && current.metadata.pid == pid
                && current.metadata.state == state
                && !current.recovery_required
            {
                view["runtime_evidence"] = Value::from("bridge_command");
                view["squaremap_running"] = Value::from(true);
            }
        }
    }
    Ok(value(view))
}
async fn asset(
    app: Arc<Application>,
    id: String,
    f: impl FnOnce(Root) -> Result<Response> + Send + 'static,
) -> Result<Response> {
    let permit = ASSETS
        .try_acquire()
        .map_err(|_| Error(429, "地图读取繁忙"))?;
    let (fd, instance, _) = app.world_read_context(&id, false).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(Root::new(fd)?.scoped(&id, &instance.metadata.created_at))
    })
    .await
    .map_err(|_| Error(503, "地图读取失败"))?
}
fn json_file(r: &Root, path: &str, limit: u64) -> Result<Value> {
    let (b, _) = fs::read_stable_limit(&mut r.open(path)?, limit, "地图元数据过大")?;
    serde_json::from_slice(&b).map_err(|_| Error(422, "地图元数据格式错误"))
}
fn component(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}
fn valid_map(s: &str) -> bool {
    s.len() <= 255 && s.split('/').count() <= 8 && s.split('/').all(component)
}
fn published(r: &Root) -> Result<(Value, BTreeSet<String>)> {
    let v = json_file(r, INDEX, INDEX_LIMIT)?;
    let worlds = v["worlds"]
        .as_array()
        .ok_or(Error(422, "地图缺少世界列表"))?;
    if worlds.len() > 128 {
        return Err(Error(413, "发布的地图世界过多"));
    }
    let mut names = BTreeSet::new();
    for w in worlds {
        let n = w["name"]
            .as_str()
            .filter(|n| valid_map(n))
            .ok_or(Error(422, "世界名称无效"))?;
        if !names.insert(n.to_owned()) {
            return Err(Error(422, "地图名称重复"));
        }
    }
    Ok((v, names))
}
fn require_map(r: &Root, map: &str) -> Result<()> {
    if !valid_map(map) {
        return Err(Error(400, "地图名称无效"));
    }
    if !published(r)?.1.contains(map) {
        return Err(Error(404, "世界未发布"));
    }
    Ok(())
}
async fn global(
    State(app): State<Arc<Application>>,
    Path((id, kind)): Path<(String, String)>,
) -> Result<Response> {
    asset(app, id, move |r| {
        Ok(value(match kind.as_str() {
            "settings" => published(&r)?.0,
            "players" => match json_file(&r, &format!("{TILES}/players.json"), 1024 * 1024) {
                Ok(v) => v,
                Err(Error(404, _)) => serde_json::json!({"players": []}),
                Err(e) => return Err(e),
            },
            _ => return Err(Error(404, "地图资源不存在")),
        }))
    })
    .await
}
async fn per_world(
    State(app): State<Arc<Application>>,
    Path((id, map, kind)): Path<(String, String, String)>,
) -> Result<Response> {
    asset(app, id, move |r| {
        let limit = match kind.as_str() {
            "settings" => 64 * 1024,
            "markers" => 2 * 1024 * 1024,
            _ => return Err(Error(404, "地图资源不存在")),
        };
        require_map(&r, &map)?;
        let data = match json_file(&r, &format!("{TILES}/{map}/{kind}.json"), limit) {
            Ok(v) => v,
            Err(Error(404, _)) if kind == "markers" => serde_json::json!([]),
            Err(e) => return Err(e),
        };
        Ok(value(data))
    })
    .await
}
async fn tile(
    State(app): State<Arc<Application>>,
    Path((id, map, zoom, x, z)): Path<(String, String, u8, i32, i32)>,
) -> Result<Response> {
    asset(app, id, move |r| {
        if zoom > 30 {
            return Err(Error(400, "地图缩放级别无效"));
        }
        require_map(&r, &map)?;
        let (bytes, mime) = match r.image(&format!("{TILES}/{map}/{zoom}/{x}_{z}.png")) {
            Ok(img) => img,
            Err(Error(404, _)) => {
                return Ok(reply(axum::http::StatusCode::NO_CONTENT.into_response()));
            }
            Err(e) => return Err(e),
        };
        if mime != "image/png" {
            return Err(Error(415, "地图瓦片不是 PNG"));
        }
        Ok(reply(
            (
                [
                    (header::CONTENT_TYPE, "image/png"),
                    (
                        header::CONTENT_SECURITY_POLICY,
                        "default-src 'none'; sandbox",
                    ),
                ],
                bytes,
            )
                .into_response(),
        ))
    })
    .await
}
#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Storage {
    #[default]
    Region,
    Poi,
    Entities,
}
impl Storage {
    fn name(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Poi => "poi",
            Self::Entities => "entities",
        }
    }
}

const WORLD_REGION_LIMIT: u32 = 58_594;

fn dimension_directory(root: &Root, dimension: &str, storage: Storage) -> Result<String> {
    let (ns, key) = dimension
        .split_once(':')
        .ok_or(Error(400, "需要维度标识"))?;
    if !component(ns)
        || !valid_map(key)
        || key.split('/').count() > 7
        || key
            .split('/')
            .skip(1)
            .any(|s| matches!(s, "region" | "data" | "entities" | "poi"))
    {
        return Err(Error(400, "维度标识无效"));
    }
    let storage = storage.name();
    let modern = format!("world/dimensions/{ns}/{key}");
    // Resolve the dimension before falling back: a modern data-only dimension
    // must not accidentally expose a stale legacy sibling at the same coordinates.
    let legacy = match dimension {
        "minecraft:overworld" => Some("world"),
        "minecraft:the_nether" => Some("world/DIM-1"),
        "minecraft:the_end" => Some("world/DIM1"),
        _ => None,
    };
    for (base, is_modern) in std::iter::once((modern.as_str(), true))
        .chain(legacy.map(|base| (base, false)))
    {
        let markers = ["region", "entities", "poi", "data"].into_iter()
            .filter(|&m| m != storage && (m != "data" || is_modern));
        for marker in std::iter::once(storage).chain(markers) {
            match root.open(&format!("{base}/{marker}")) {
                Ok(f) if f.metadata()?.is_dir() => return Ok(format!("{base}/{storage}")),
                Ok(_) if marker == storage => return Err(Error(415, "区域路径不是目录")),
                Ok(_) | Err(Error(404, _)) => (),
                Err(e) => return Err(e),
            }
        }
    }
    Err(Error(404, "维度不存在"))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DimensionQuery {
    dimension: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OccupancyBatchQuery {
    dimension: String,
    coords: String,
}

fn parse_batch_coords(raw: &str) -> Result<Vec<(i32, i32)>> {
    if raw.is_empty() {
        return Err(Error(400, "缺少区域坐标"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut count = 0usize;
    for part in raw.split(';') {
        count += 1;
        if count > crate::world_occupancy::MAX_BATCH_REGIONS {
            return Err(Error(400, "单次查询区域数量超限"));
        }
        let (xs, zs) = part
            .split_once(',')
            .ok_or(Error(400, "区域坐标格式无效"))?;
        let rx: i32 = xs.parse().map_err(|_| Error(400, "区域坐标格式无效"))?;
        let rz: i32 = zs.parse().map_err(|_| Error(400, "区域坐标格式无效"))?;
        if rx.unsigned_abs() > WORLD_REGION_LIMIT || rz.unsigned_abs() > WORLD_REGION_LIMIT {
            return Err(Error(400, "区域坐标超出世界边界"));
        }
        if seen.insert((rx, rz)) {
            out.push((rx, rz));
        }
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionQuery {
    dimension: String,
    storage: Option<Storage>,
    rx: i32,
    rz: i32,
}
impl RegionQuery {
    fn directory(&self, root: &Root) -> Result<String> {
        if self.rx.unsigned_abs() > WORLD_REGION_LIMIT
            || self.rz.unsigned_abs() > WORLD_REGION_LIMIT
        {
            return Err(Error(400, "区域坐标超出世界边界"));
        }
        dimension_directory(root, &self.dimension, self.storage.unwrap_or_default())
    }
}
async fn regions(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<DimensionQuery>,
) -> Result<Response> {
    asset(app, id, move |r| {
        let dir = dimension_directory(&r, &q.dimension, Storage::Region)?;
        Ok(value(crate::world_occupancy::list_regions(&r, &dir)?))
    })
    .await
}
async fn occupancy(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RegionQuery>,
) -> Result<Response> {
    asset(app, id, move |r| {
        if q.storage.is_some() {
            return Err(Error(400, "覆盖查询只支持地形区域"));
        }
        Ok(value(crate::world_occupancy::region(
            &r,
            &q.directory(&r)?,
            q.rx,
            q.rz,
        )?))
    })
    .await
}
async fn occupancy_batch(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<OccupancyBatchQuery>,
) -> Result<Response> {
    let coords = parse_batch_coords(&q.coords)?;
    asset(app, id, move |r| {
        let dir = dimension_directory(&r, &q.dimension, Storage::Region)?;
        Ok(value(crate::world_occupancy::batch(&r, &dir, &coords)?))
    })
    .await
}
async fn region(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<RegionQuery>,
) -> Result<Response> {
    asset(app, id, move |r| {
        let path = format!("{}/r.{}.{}.mca", q.directory(&r)?, q.rx, q.rz);
        let mut f = r.open(&path)?;
        if !f.metadata()?.is_file() {
            return Err(Error(415, "不是区域文件"));
        }
        Ok(value(
            serde_json::json!({"revision":r.revision(&path,&mut f,false)?,"path":path}),
        ))
    })
    .await
}
