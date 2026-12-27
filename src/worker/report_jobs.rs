use chrono::Utc;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_worker_tx};
use crate::error::AppResult;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{render_report_format_in_tx, ReportExportFilter};
use crate::storage::s3::S3Signer;

/// Processes queued async PDF `data_export_jobs` into private S3/MinIO bucket (`EXPORT_FILE`).
pub async fn process_pending_report_exports(pool: &PgPool, s3: &S3Signer) -> AppResult<u64> {
    let jobs: Vec<(Uuid, Uuid, Uuid, String, serde_json::Value)> = with_worker_tx(pool, None, |mut tx| async move {
        let rows = sqlx::query_as(
            "SELECT id, tenant_id, requested_by_user_id, report_type::text, filter_params_json \
             FROM data_export_jobs \
             WHERE deleted_at IS NULL AND status = 'QUEUED'::export_job_status \
             ORDER BY created_at ASC LIMIT 5 FOR UPDATE SKIP LOCKED",
        )
        .fetch_all(&mut *tx).await.map_err(map_db_err)?;
        for (jid, _, _, _, _) in &rows {
            sqlx::query("UPDATE data_export_jobs SET status = 'PROCESSING'::export_job_status, updated_at = NOW() WHERE id = $1")
                .bind(jid).execute(&mut *tx).await.map_err(map_db_err)?;
        }
        Ok((rows, tx))
    }).await?;

    let mut done = 0u64;
    for (job_id, tenant_id, owner_id, report_type, filter_val) in jobs {
        let parsed: Result<ReportExportFilter, _> = serde_json::from_value(filter_val);
        let filter = match parsed {
            Ok(f) => f,
            Err(e) => {
                mark_export_failed(pool, job_id, tenant_id, &format!("filter_params_json invalid: {e}")).await;
                continue;
            }
        };
        let rendered = with_tenant_readonly_tx(pool, tenant_id, owner_id, 10_000, |mut tx| {
            let rt = report_type.clone();
            let flt = filter.clone();
            async move {
                let r = render_report_format_in_tx(&mut tx, tenant_id, &rt, "PDF", &flt).await?;
                Ok((r, tx))
            }
        }).await;

        match rendered {
            Ok(out) => {
                let asset_id = Uuid::now_v7();
                let key = match S3Signer::build_private_asset_key(tenant_id, "EXPORT_FILE", asset_id, "pdf") {
                    Ok(k) => k,
                    Err(e) => { mark_export_failed(pool, job_id, tenant_id, &e.to_string()).await; continue; }
                };
                if let Err(e) = s3.put_object_bytes(&s3.private_bucket, &key, out.content_type, &out.bytes).await {
                    mark_export_failed(pool, job_id, tenant_id, &e.to_string()).await;
                    continue;
                }
                let sha = hex::encode(Sha256::digest(&out.bytes));
                let size = out.bytes.len() as i64;
                let bucket = s3.private_bucket.clone();
                let persist_res = with_worker_tx(pool, Some(tenant_id), move |mut tx| async move {
                    sqlx::query(
                        "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes, sha256_hex) \
                         VALUES ($1,$2,$3,'EXPORT_FILE'::private_asset_kind,$4,$5,'application/pdf',$6,$7)",
                    )
                    .bind(asset_id).bind(tenant_id).bind(owner_id).bind(&bucket).bind(&key).bind(size).bind(&sha)
                    .execute(&mut *tx).await.map_err(map_db_err)?;
                    sqlx::query(
                        "UPDATE data_export_jobs SET status = 'COMPLETED'::export_job_status, output_asset_id = $2, \
                         row_count = $3, completed_at = NOW(), expires_at = NOW() + INTERVAL '7 days', updated_at = NOW() \
                         WHERE id = $1 AND tenant_id = $4",
                    )
                    .bind(job_id).bind(asset_id).bind(out.row_count as i32).bind(tenant_id)
                    .execute(&mut *tx).await.map_err(map_db_err)?;
                    Ok(((), tx))
                }).await;
                if let Err(e) = persist_res {
                    tracing::error!(job_id = %job_id, error = ?e, "failed to persist report export asset");
                    mark_export_failed(pool, job_id, tenant_id, &e.to_string()).await;
                    continue;
                }
                done += 1;
            }
            Err(e) => {
                tracing::error!(job_id = %job_id, error = ?e, "async report export render failed");
                mark_export_failed(pool, job_id, tenant_id, &e.to_string()).await;
            }
        }
    }
    Ok(done)
}

async fn mark_export_failed(pool: &PgPool, job_id: Uuid, tenant_id: Uuid, summary: &str) {
    let msg: String = summary.chars().take(480).collect();
    let _ = with_worker_tx(pool, Some(tenant_id), move |mut tx| async move {
        sqlx::query(
            "UPDATE data_export_jobs SET status = 'FAILED'::export_job_status, error_summary = $2, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $3",
        )
        .bind(job_id).bind(&msg).bind(tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        Ok(((), tx))
    }).await;
}

/// Enqueues safe-link-only scheduled reports (zero sensitive attachments in email/WA!).
pub async fn enqueue_due_report_schedules(pool: &PgPool) -> AppResult<u64> {
    with_worker_tx(pool, None, |mut tx| async move {
        type DueScheduleRow = (Uuid, Uuid, Uuid, String, String, String, String, String);
        let rows: Vec<DueScheduleRow> = sqlx::query_as(
            "SELECT id, tenant_id, created_by_user_id, report_type, export_format::text, cadence::text, channel::text, recipient_target \
             FROM report_schedules \
             WHERE deleted_at IS NULL AND is_active = TRUE AND next_run_at IS NOT NULL AND next_run_at <= NOW() \
             ORDER BY next_run_at ASC LIMIT 20 FOR UPDATE SKIP LOCKED",
        )
        .fetch_all(&mut *tx).await.map_err(map_db_err)?;

        let mut queued = 0u64;
        let today = Utc::now().date_naive();
        for (sid, tid, uid, rt, fmt, cadence, channel, target) in rows {
            let job_id = Uuid::now_v7();
            let from = match cadence.as_str() {
                "DAILY" => today - chrono::Duration::days(1),
                "MONTHLY" => today - chrono::Duration::days(29),
                _ => today - chrono::Duration::days(6),
            };
            let filter = serde_json::json!({ "date_from": from, "date_to": today, "outlet_id": null });
            let init_status = if fmt == "PDF" { "QUEUED" } else { "COMPLETED" };
            sqlx::query(
                "INSERT INTO data_export_jobs (id, tenant_id, requested_by_user_id, report_type, export_format, filter_params_json, status, row_count, expires_at) \
                 VALUES ($1,$2,$3,$4::export_report_type,$5::export_file_format,$6,$7::export_job_status,0,NOW()+INTERVAL '7 days')",
            )
            .bind(job_id).bind(tid).bind(uid).bind(&rt).bind(&fmt).bind(filter).bind(init_status)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            let dedup = format!("REPORT_SCHEDULE:{sid}:{}", today);
            let masked = if target.len() > 6 { format!("{}***", &target[..3]) } else { "***".to_owned() };
            sqlx::query(
                "INSERT INTO notification_logs (id, tenant_id, channel, event_type, dedup_key, recipient_masked, status) \
                 SELECT $1,$2,$3::notification_channel,'REPORT_SCHEDULE_LINK',$4,$5,'QUEUED'::notification_status \
                 WHERE NOT EXISTS (SELECT 1 FROM notification_logs WHERE tenant_id = $2 AND dedup_key = $4)",
            )
            .bind(Uuid::now_v7()).bind(tid).bind(&channel).bind(&dedup).bind(&masked)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            let next_run = match cadence.as_str() {
                "DAILY" => Utc::now() + chrono::Duration::days(1),
                "MONTHLY" => Utc::now() + chrono::Duration::days(30),
                _ => Utc::now() + chrono::Duration::days(7),
            };
            sqlx::query("UPDATE report_schedules SET last_run_at = NOW(), next_run_at = $2, updated_at = NOW() WHERE id = $1")
                .bind(sid).bind(next_run).execute(&mut *tx).await.map_err(map_db_err)?;
            queued += 1;
        }
        Ok((queued, tx))
    }).await
}
