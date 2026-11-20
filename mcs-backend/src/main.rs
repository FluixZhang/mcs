mod listen_config;
mod web;

use listen_config::ListenConfig;
use mcs_backend::{application::{Application, ApplicationConfig, SqliteStore}, auth::{AuthConfig, SessionAuth}};
use std::sync::Arc;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,mcs_backend=debug".into()),
        )
        .init();

    let addr = ListenConfig::from_env()?.addr();
    let auth_config = AuthConfig::from_env()?;
    let origin = auth_config.allowed_origin.clone();
    let authenticator = Arc::new(SessionAuth::new(auth_config)?);
    let config = ApplicationConfig::from_env()?;
    let repository = Arc::new(SqliteStore::open(&config.database_path).await?);
    let application = Application::initialize(config, repository).await?;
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
