use std::process::ExitCode;
use std::time::Duration;

use craftelist_api::config::AppConfig;
use craftelist_api::db::create_pg_pool;
use craftelist_api::services::holiday_sync_service::sync_current_year_holidays_job;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::worker::jobs::{
    process_privacy_exports, sweep_expired_reservations, transition_billing_grace,
};
use craftelist_api::worker::notifications_job::{
    enqueue_inventory_alerts, report_unconfigured_queue_health,
};
use craftelist_api::worker::report_jobs::{
    enqueue_due_report_schedules, process_pending_report_exports,
};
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
    let pg = create_pg_pool(&config).await?;
    let s3 = S3Signer::from_config(&config);
    let redis_client = redis::Client::open(config.redis_url.as_str())?;
    let mut redis = redis_client.get_connection_manager().await?;

    tracing::info!(
        "craftelist-worker started (TTL sweeper 60s, billing grace 5m, privacy export 60s)"
    );
    let mut fast_interval = tokio::time::interval(Duration::from_secs(60));
    let mut billing_interval = tokio::time::interval(Duration::from_secs(300));
    let mut holiday_interval = tokio::time::interval(Duration::from_secs(86_400));

    loop {
        tokio::select! {
            _ = holiday_interval.tick() => {
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:holiday_sync", 180).await? {
                    match sync_current_year_holidays_job(&pg, config.holiday_feed_url.as_deref()).await {
                        Ok(n) if n > 0 => tracing::info!(inserted_holidays = n, "national holiday feed synced"),
                        Ok(_) => tracing::debug!("holiday sync tick ok (0 new or feed unconfigured)"),
                        Err(err) => tracing::warn!(error = %err, "automatic holiday sync skipped/failed"),
                    }
                    let _ = release_lock(&mut redis, &guard).await;
                }
            }
            _ = fast_interval.tick() => {
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:ttl_sweeper", 50).await? {
                    match sweep_expired_reservations(&pg).await {
                        Ok(n) if n > 0 => tracing::info!(expired_orders = n, "TTL sweeper expired reservations"),
                        Ok(_) => tracing::debug!("TTL sweeper tick ok (0 expired)"),
                        Err(err) => tracing::error!(error = %err, "TTL sweeper failed"),
                    }
                    let _ = release_lock(&mut redis, &guard).await;
                }
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:privacy_export", 50).await? {
                    match process_privacy_exports(&pg, &s3).await {
                        Ok(n) if n > 0 => tracing::info!(exports_done = n, "privacy export job completed"),
                        Ok(_) => tracing::debug!("privacy export tick ok (0 pending)"),
                        Err(err) => tracing::error!(error = %err, "privacy export job failed"),
                    }
                    let _ = release_lock(&mut redis, &guard).await;
                }
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:report_export", 50).await? {
                    match process_pending_report_exports(&pg, &s3).await {
                        Ok(n) if n > 0 => tracing::info!(report_exports_done = n, "async PDF report export completed"),
                        Ok(_) => tracing::debug!("report export tick ok (0 pending)"),
                        Err(err) => tracing::error!(error = %err, "async PDF report export failed"),
                    }
                    match enqueue_due_report_schedules(&pg).await {
                        Ok(n) if n > 0 => tracing::info!(schedules_queued = n, "scheduled report links enqueued"),
                        Ok(_) => tracing::debug!("report schedule tick ok (0 due)"),
                        Err(err) => tracing::error!(error = %err, "report schedule tick failed"),
                    }
                    let _ = release_lock(&mut redis, &guard).await;
                }
            }
            _ = billing_interval.tick() => {
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:billing_grace", 120).await? {
                    match transition_billing_grace(&pg).await {
                        Ok((g, e)) if g > 0 || e > 0 => {
                            tracing::info!(to_grace = g, to_expired = e, "billing grace job transitioned subscriptions");
                        }
                        Ok(_) => tracing::debug!("billing grace tick ok"),
                        Err(err) => tracing::error!(error = %err, "billing grace job failed"),
                    }
                    let _ = release_lock(&mut redis, &guard).await;
                }
                if let Some(guard) = acquire_lock(&mut redis, "craftelist:worker:inventory_alerts", 120).await? {
                    match enqueue_inventory_alerts(&pg).await {
                        Ok(n) if n > 0 => tracing::info!(alerts_enqueued = n, "enqueued multi-channel inventory alerts"),
                        Ok(_) => tracing::debug!("inventory alert scan ok (0 new)"),
                        Err(err) => tracing::error!(error = %err, "inventory alert scan failed"),
                    }
                    if let Ok((ready, waiting)) = report_unconfigured_queue_health(&pg).await {
                        tracing::debug!(ready_to_send = ready, waiting_env_config = waiting, "notification queue health");
                    }
                    let _ = release_lock(&mut redis, &guard).await;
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
