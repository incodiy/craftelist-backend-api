use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;
use craftelist_api::services::report_hub_service::refresh_daily_metric_rollups_in_tx;
use craftelist_api::services::report_schedule_service::{
    create_report_schedule_in_tx, CreateReportScheduleRequest,
};

use crate::f1_f2::SeedTenantContext;

/// Idempotent Wave E Reporting Hub seeder: refreshes 30-day rollups from real DB rows
/// and adds 1 safe-link schedule + 1 completed CSV export history entry for `oven-ibu`.
pub async fn run_reporting_seed(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let today = Utc::now().date_naive();
    let from = today - chrono::Duration::days(29);

    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        refresh_daily_metric_rollups_in_tx(&mut tx, tid, from, today).await?;

        let sched_exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM report_schedules WHERE tenant_id = $1 AND report_type = 'SALES_SUMMARY' AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).fetch_optional(&mut *tx).await?;
        if sched_exists.is_none() {
            create_report_schedule_in_tx(
                &mut tx,
                tid,
                owner,
                &CreateReportScheduleRequest {
                    report_type: "SALES_SUMMARY".to_owned(),
                    export_format: "CSV".to_owned(),
                    cadence: "WEEKLY".to_owned(),
                    channel: "EMAIL".to_owned(),
                    recipient_target: "owner@ovenibu.demo.local".to_owned(),
                    filter_params: Some(serde_json::json!({ "window_days": 7 })),
                },
            )
            .await?;
        }

        let job_exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM data_export_jobs WHERE tenant_id = $1 AND report_type = 'SALES_SUMMARY' AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).fetch_optional(&mut *tx).await?;
        if job_exists.is_none() {
            sqlx::query(
                "INSERT INTO data_export_jobs \
                    (id, tenant_id, requested_by_user_id, report_type, export_format, filter_params_json, \
                     status, row_count, completed_at, expires_at) \
                 VALUES ($1,$2,$3,'SALES_SUMMARY'::export_report_type,'CSV'::export_file_format,$4,'COMPLETED'::export_job_status,0,NOW(),NOW()+INTERVAL '7 days')",
            )
            .bind(Uuid::now_v7()).bind(tid).bind(owner)
            .bind(serde_json::json!({ "date_from": from, "date_to": today, "outlet_id": null }))
            .execute(&mut *tx).await?;
        }
        Ok(((), tx))
    })
    .await?;

    Ok(())
}
