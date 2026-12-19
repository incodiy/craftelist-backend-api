use std::process::ExitCode;
use std::time::Duration;

use craftelist_api::config::AppConfig;
use craftelist_api::db::create_pg_pool;
use craftelist_api::worker::{acquire_lock, release_lock};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .json()
        .init();

    if let Err(err) = run().await {
        tracing::error!(error = %err, "craftelist-worker failed to start");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = AppConfig::from_env()?;
    let _pg = create_pg_pool(&config).await?;
    let redis_client = redis::Client::open(config.redis_url.as_str())?;
    let mut redis = redis_client.get_connection_manager().await?;

    tracing::info!("craftelist-worker skeleton started");
    let mut interval = tokio::time::interval(Duration::from_secs(30));

    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:heartbeat", 25).await? {
                    tracing::debug!(lock_key = %guard.key, "worker tick lock acquired");
                    let _ = release_lock(&mut redis, &guard).await?;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("craftelist-worker shutdown signal received");
                break;
            }
        }
    }
    Ok(())
}
