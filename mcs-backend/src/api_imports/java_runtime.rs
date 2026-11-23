//! Explicit, stopped-instance Java repair. No paths or majors come from callers.
use super::*;
use crate::application::AppError;

fn app_error(error: AppError) -> ApiError {
    let status = match error { AppError::NotFound => StatusCode::NOT_FOUND, AppError::Conflict(_) => StatusCode::CONFLICT,
        AppError::Unavailable => StatusCode::SERVICE_UNAVAILABLE, _ => StatusCode::BAD_REQUEST };
    ApiError(status, error.to_string())
}

pub(super) async fn info(State(coordinator): State<Arc<Coordinator>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let instance = coordinator.app.get(&id).await.map_err(app_error)?;
    let metadata = instance.metadata;
    let (major, source) = worker::resolve_java_major(&coordinator.http, &coordinator.manifest_url().await, &metadata.mc_version, metadata.loader)
        .await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e))?;
    // Old databases can contain a system Java path. Let the operator repair it,
    // but do not execute it to populate this diagnostic view.
    let java = &metadata.launch_spec.java_path;
    let actual = if coordinator.app.config().contains_java(java) {
        coordinator.jvm_probe.probe(java).await.ok()
    } else { None };
    let mut warnings = Vec::new();
    let actual_major = match actual {
        Some(runtime) => {
            if runtime.major_version != major { warnings.push(format!("当前 Java {} 不等于推荐 Java {major}；更高主版本不代表加载器和模组兼容", runtime.major_version)); }
            Some(runtime.major_version)
        }
        None => { warnings.push("无法探测当前托管 Java 主版本".into()); None }
    };
    if source != "mojang" { warnings.push("Mojang javaVersion 不可用，推荐值来自内置版本规则".into()); }
    Ok(Json(json!({"recommended_major":major,"source":source,"actual_major":actual_major,"warnings":warnings})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Apply { revision: String }

pub(super) async fn apply(State(coordinator): State<Arc<Coordinator>>, Path(id): Path<String>, payload: Result<Json<Apply>, JsonRejection>) -> ApiResult<Json<crate::instance::jvm_parameters::ParameterView>> {
    let Json(input) = payload.map_err(|e| invalid(e.body_text()))?;
    // Like instance mutations, continue the owned operation if HTTP disconnects.
    tokio::spawn(async move {
        let _permit = coordinator.install_gate.clone().try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::CONFLICT, "已有安装或 Java 准备操作，请稍后再试".into()))?;
        let view = coordinator.app.launch_parameters(&id).await.map_err(app_error)?;
        if !view.editable || view.revision != input.revision { return Err(ApiError(StatusCode::CONFLICT, "实例正在运行/恢复或配置已改变，请停止并刷新后重试".into())) }
        let instance = coordinator.app.get(&id).await.map_err(app_error)?;
        let operation = crate::short_operation::ShortOperation::begin(&coordinator.app, &id, "java_runtime").await.map_err(app_error)?;
        let mut recommended_major = None;
        let mut phase = "resolve_java";
        let result: ApiResult<_> = async {
        let (major, _) = worker::resolve_java_major(&coordinator.http, &coordinator.manifest_url().await, &instance.metadata.mc_version, instance.metadata.loader)
            .await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e))?;
        recommended_major = Some(major);
        phase = "prepare_java";
        let manager = JvmManager::new(coordinator.jvm_store.clone(), coordinator.jvm_probe.clone(), Arc::new(DefaultJvmRuleEngine::new()),
            coordinator.jvm_release.clone(), coordinator.jvm_downloader.clone(), coordinator.runtimes_root.clone());
        let runtime = manager.ensure_version(major, None).await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("无法准备 Java {major}：{e}；没有回退到其他主版本")))?;
        phase = "apply_java";
        let updated = coordinator.app.apply_recommended_java(&id, &input.revision, &runtime.java_path, major, &instance.metadata.mc_version).await.map_err(app_error)?;
            Ok(Json(updated))
        }.await;
        let outcome = match &result {
            Ok(_) => crate::short_operation::Outcome::succeeded(json!({
                "applied": true, "started_game": false, "java_major": recommended_major, "mc_version": instance.metadata.mc_version,
            })),
            Err(error) if phase != "apply_java" => crate::short_operation::Outcome::failed(
                if phase == "prepare_java" { "java_preparation_failed" } else { "java_recommendation_failed" },
                json!({"http_status": error.0.as_u16(), "applied": false, "stage": phase, "java_major": recommended_major}),
            ),
            Err(error) => crate::short_operation::Outcome::http_error(error.0.as_u16()).summary(json!({"stage": phase, "java_major": recommended_major})),
        };
        operation.finish(&coordinator.app, outcome).await;
        result
    }).await.map_err(|_| unavailable("Java preparation interrupted"))?
}

#[cfg(test)]
mod short_operation_tests {
    use super::*;

    async fn register_fixture(coordinator: &Coordinator) -> String {
        use crate::application::{LaunchEntrypoint, RegisterInstance};
        let id = "java-short";
        let config = coordinator.app.config();
        let dir = config.instances_root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.jar"), "fixture").unwrap();
        coordinator.app.register(RegisterInstance {
            id: id.into(), name: "Java fixture".into(), mc_version: "1.20.4".into(), loader: None,
            instance_dir: dir, java_path: config.java_roots[0].join("java"),
            entrypoint: LaunchEntrypoint::Jar { path: "server.jar".into() },
            min_memory_mb: 512, max_memory_mb: 1024,
        }).await.unwrap();
        id.into()
    }

    #[tokio::test]
    async fn recommended_java_tracks_preparation_through_applied_version() {
        let harness = super::super::tests::base_harness().await;
        let coordinator = &harness.coordinator;
        let id = register_fixture(coordinator).await;
        let view = coordinator.app.launch_parameters(&id).await.unwrap();
        let Json(_) = apply(State(coordinator.clone()), Path(id.clone()), Ok(Json(Apply { revision: view.revision }))).await.unwrap();
        let rows = coordinator.app.operations(crate::application::OperationQuery { instance_id: Some(id), ..Default::default() }).await.unwrap().items;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "java_runtime");
        assert_eq!(rows[0].status, crate::application::OperationStatus::Finished);
        let result = rows[0].result.as_ref().unwrap();
        assert_eq!(result.code, "succeeded");
        assert_eq!(result.payload["java_major"], 17);
        assert_eq!(result.payload["applied"], true);
        assert!(rows[0].logs.is_empty());
        assert!(!serde_json::to_string(&rows).unwrap().contains(&coordinator.app.config().java_roots[0].display().to_string()));
        coordinator.app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn recommended_java_preparation_failure_is_finished_without_claiming_apply() {
        let mut harness = super::super::tests::base_harness().await;
        Arc::get_mut(&mut harness.coordinator).unwrap().jvm_store = Arc::new(crate::jvm::InMemoryJvmStore::new());
        let coordinator = &harness.coordinator;
        let id = register_fixture(coordinator).await;
        let before = coordinator.app.launch_parameters(&id).await.unwrap();
        assert!(apply(State(coordinator.clone()), Path(id.clone()), Ok(Json(Apply { revision: before.revision.clone() }))).await.is_err());
        let after = coordinator.app.launch_parameters(&id).await.unwrap();
        assert_eq!(after.revision, before.revision);
        let rows = coordinator.app.operations(crate::application::OperationQuery { instance_id: Some(id), ..Default::default() }).await.unwrap().items;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, crate::application::OperationStatus::Finished);
        let result = rows[0].result.as_ref().unwrap();
        assert_eq!(result.code, "failed");
        assert_eq!(result.payload["applied"], false);
        assert_eq!(result.issues[0].code, "java_preparation_failed");
        coordinator.app.shutdown().await.unwrap();
    }
}
