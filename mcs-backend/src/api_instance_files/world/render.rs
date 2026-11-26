use super::*;
use crate::instance::InstanceState;
use axum::Json;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RenderChunk {
    dimension: String,
    cx: i32,
    cz: i32,
    #[serde(default)]
    radius: Option<u32>,
}

const DEFAULT_RENDER_RADIUS: u32 = 16;
const MIN_RENDER_RADIUS: u32 = 2;
const MAX_RENDER_RADIUS: u32 = 512;

fn center(chunk: i32) -> Result<i32> {
    // Block centers must be inside Minecraft's +/-30,000,000 block limit.
    if !(-1_875_000..1_875_000).contains(&chunk) {
        return Err(Error(400, "区块坐标超出世界边界"));
    }
    Ok(chunk * 16 + 8)
}

impl RenderChunk {
    fn command(self, root: &Root) -> Result<String> {
        let (x, z) = (center(self.cx)?, center(self.cz)?);
        let radius = self.radius.unwrap_or(DEFAULT_RENDER_RADIUS);
        if !(MIN_RENDER_RADIUS..=MAX_RENDER_RADIUS).contains(&radius) {
            return Err(Error(400, "渲染半径超出允许范围 (2-512)"));
        }
        let query = RegionQuery {
            dimension: self.dimension,
            rx: self.cx.div_euclid(32),
            rz: self.cz.div_euclid(32),
            storage: None,
        };
        // Validate the namespaced ID and resolve it by the same rules as the
        // region viewer. Never accept a map display name or a console fragment.
        query.directory(root)?;
        // RadiusRenderCommand (1.1.14 and current): world, block radius,
        // optional two-axis block center. Default 16 covers the full 16x16 chunk.
        Ok(format!(
            "squaremap radiusrender {} {radius} {x} {z}",
            query.dimension
        ))
    }
}

pub(super) async fn chunk(
    State(app): State<Arc<Application>>,
    Path(id): Path<String>,
    Json(request): Json<RenderChunk>,
) -> Result<Response> {
    let _permit = super::super::MUTATION
        .try_acquire()
        .map_err(|_| Error(429, "渲染请求繁忙"))?;
    let _lease = app.mutation_lease(&id)?;
    let (fd, instance, run) = app.world_read_context(&id, true).await?;
    if instance.metadata.state != InstanceState::Running
        || !instance.metadata.pid.is_some_and(|pid| pid > 0)
        || instance.recovery_required
        || run.is_none()
    {
        return Err(Error(409, "渲染需要正在运行的实例"));
    }
    let dimension = request.dimension.clone();
    let (cx, cz) = (request.cx, request.cz);
    let command = tokio::task::spawn_blocking(move || request.command(&Root::new(fd)?))
        .await
        .map_err(|_| Error(503, "维度检查失败"))??;
    let probe = app
        .complete_console_command(&id, "squarema", 8)
        .await
        .map_err(|_| Error(409, "无法通过 Bridge 确认 squaremap 可用"))?;
    if !status::squaremap_completion(&probe) || app.active_run_log_id(&id).await != run {
        return Err(Error(409, "当前实例未确认 squaremap 命令可用"));
    }
    let operation = crate::short_operation::ShortOperation::begin(&app, &id, "world_render_chunk")
        .await
        .ok();
    let result = app.run_bridge_command(&id, &command).await;
    if let Some(op) = operation {
        let outcome = match &result {
            Ok(_) => crate::short_operation::Outcome::succeeded(serde_json::json!({
                "dimension": dimension,
                "cx": cx,
                "cz": cz,
            })),
            Err(error) => crate::short_operation::Outcome::app_error(error),
        };
        op.finish(&app, outcome).await;
    }
    let result = result?;
    Ok(reply(Json(result).into_response()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn render_chunk_validates_target_and_builds_block_center() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(
            tmp.path()
                .join("world/dimensions/example/nested/caves/data"),
        )
        .unwrap();
        let root = Root::new(std::fs::File::open(tmp.path()).unwrap()).unwrap();
        let command = |dimension: &str, cx, cz| {
            RenderChunk {
                dimension: dimension.into(),
                cx,
                cz,
                radius: None,
            }
            .command(&root)
        };
        assert_eq!(
            command("example:nested/caves", -1, 2).unwrap(),
            "squaremap radiusrender example:nested/caves 16 -8 40"
        );
        assert_eq!(
            RenderChunk {
                dimension: "example:nested/caves".into(),
                cx: 0,
                cz: 0,
                radius: Some(64),
            }
            .command(&root)
            .unwrap(),
            "squaremap radiusrender example:nested/caves 64 8 8"
        );
        for bad_radius in [0, 1, 513] {
            assert_eq!(
                RenderChunk {
                    dimension: "example:nested/caves".into(),
                    cx: 0,
                    cz: 0,
                    radius: Some(bad_radius),
                }
                .command(&root)
                .unwrap_err()
                .0,
                400
            );
        }
        assert_eq!(command("minecraft:missing", 0, 0).unwrap_err().0, 404);
        for id in [
            "example_nested/caves",
            "example:nested/caves\nstop",
            "example:../world",
        ] {
            assert_eq!(command(id, 0, 0).unwrap_err().0, 400);
        }
        assert_eq!(center(-1_875_000).unwrap(), -29_999_992);
        assert_eq!(center(1_874_999).unwrap(), 29_999_992);
        for cx in [i32::MIN, -1_875_001, 1_875_000, i32::MAX] {
            assert_eq!(center(cx).unwrap_err().0, 400);
        }
    }
}
