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
    let (major, source) = worker::resolve_java_major(&coordinator.http, &coordinator.mojang_manifest_url, &metadata.mc_version, metadata.loader)
        .await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e))?;
    let actual = coordinator.jvm_probe.probe(&metadata.launch_spec.java_path).await;
    let mut warnings = Vec::new();
    let actual_major = match actual {
        Ok(runtime) => {
            if runtime.major_version != major { warnings.push(format!("当前 Java {} 不等于推荐 Java {major}；更高主版本不代表加载器和模组兼容", runtime.major_version)); }
            Some(runtime.major_version)
        }
        Err(_) => { warnings.push("无法探测当前 Java 主版本".into()); None }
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
        let (major, _) = worker::resolve_java_major(&coordinator.http, &coordinator.mojang_manifest_url, &instance.metadata.mc_version, instance.metadata.loader)
            .await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e))?;
        let manager = JvmManager::new(coordinator.jvm_store.clone(), coordinator.jvm_probe.clone(), Arc::new(DefaultJvmRuleEngine::new()),
            coordinator.jvm_release.clone(), coordinator.jvm_downloader.clone(), coordinator.runtimes_root.clone());
        let runtime = manager.ensure_version(major, None).await.map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("无法准备 Java {major}：{e}；没有回退到其他主版本")))?;
        let updated = coordinator.app.apply_recommended_java(&id, &input.revision, &runtime.java_path, major, &instance.metadata.mc_version).await.map_err(app_error)?;
        Ok(Json(updated))
    }).await.map_err(|_| unavailable("Java preparation interrupted"))?
}
