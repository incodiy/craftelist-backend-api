use std::net::SocketAddr;
use std::process::ExitCode;

use craftelist_api::config::AppConfig;
use craftelist_api::db::create_pg_pool;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .json()
        .init();

    if let Err(err) = run().await {
        tracing::error!(error = %err, "craftelist-api failed to start");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = AppConfig::from_env()?;
    let pg = create_pg_pool(&config).await?;
    let redis_client = redis::Client::open(config.redis_url.as_str())?;
    let redis = redis_client.get_connection_manager().await?;
    let s3 = S3Signer::from_config(&config);

    let addr: SocketAddr = format!("{}:{}", config.app_host, config.app_port).parse()?;
    let router = build_router(AppState {
        config,
        pg,
        redis,
        s3,
    })?;

    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "craftelist-api listening");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
