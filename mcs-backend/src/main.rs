mod admin_cli;
mod listen_config;
mod service_log;
mod web;

use listen_config::ListenConfig;
use mcs_backend::{application::{Application, ApplicationConfig, SqliteStore}, auth::{AuthConfig, SessionAuth}};
use std::sync::Arc;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if admin_cli::handle(std::env::args_os().skip(1).collect()).await? {
        return Ok(());
    }

    let config = ApplicationConfig::from_env()?;
    service_log::init(config.data_root())?;

    let addr = ListenConfig::from_env()?.addr();
    let auth_config = AuthConfig::from_env()?;
    let origin = auth_config.allowed_origin.clone();
    let repository = Arc::new(SqliteStore::open(&config.database_path).await?);
    let authenticator = Arc::new(SessionAuth::new(repository.clone()));
    let application = Application::initialize(config, repository.clone()).await?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    // Optional operator-requested start during deployment. Use the normal managed
    // lifecycle (including preflight, run ownership and audit), never a detached JVM.
    if let Ok(id) = std::env::var("MCS_START_INSTANCE") {
        if let Err(error) = application.start(&id, "system:deployment").await {
            tracing::error!(instance_id = %id, %error, "Deployment-requested start failed");
        }
    }
    let backup_scheduler = application.spawn_backup_scheduler();
    let restart_scheduler = application.spawn_restart_scheduler();
    let reconciler = application.spawn_reconciler();
    let mod_watcher = application.spawn_mod_watcher();
    let metadata_scheduler = application.spawn_server_metadata_scheduler();
    let metrics_sampler = mcs_backend::metrics_history::spawn_sampler(application.clone(), repository);
    info!("MCS Backend & Web listening on http://{}", listener.local_addr()?);
    let shutdown_app = application.clone();
    let result = axum::serve(listener, web::router(application.clone(), authenticator, origin))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            if let Err(error) = shutdown_app.shutdown().await {
                tracing::error!(%error, "Failed to fully stop application during shutdown");
            }
        }).await;
    backup_scheduler.abort();
    restart_scheduler.abort();
    reconciler.abort();
    mod_watcher.abort();
    metadata_scheduler.abort();
    metrics_sampler.abort();
    application.shutdown().await?;
    result?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("Shutting down MCS backend gracefully...");
}
