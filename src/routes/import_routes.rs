use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::import_service::{
    guard_import_commit, validate_csv_payload, validate_import_type, ImportJobDto,
    ImportPreviewReport, IMPORT_STATUS_COMMITTED, IMPORT_STATUS_PREVIEW_READY,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateImportPreviewRequest {
    pub csv_content: String,
    pub required_headers: Option<Vec<String>>,
}

pub async fn create_import_preview(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(import_type): Path<String>,
    Json(req): Json<CreateImportPreviewRequest>,
) -> AppResult<Json<ApiEnvelope<ImportJobDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let kind = validate_import_type(&import_type)?;
    let req_headers_owned = req
        .required_headers
        .unwrap_or_else(|| vec!["code".to_owned(), "name".to_owned()]);
    let req_refs: Vec<&str> = req_headers_owned.iter().map(String::as_str).collect();
    let report = validate_csv_payload(req.csv_content.as_bytes(), &req_refs)?;
    let job_id = Uuid::now_v7();
    let asset_id = Uuid::now_v7();
    let object_key = format!("private/{}/import_file/{asset_id}.csv", ctx.tenant_id);
    let sha256_hex = hex::encode(Sha256::digest(req.csv_content.as_bytes()));
    let size_bytes = req.csv_content.len() as i64;
    let private_bucket = state.config.s3_private_bucket.clone();
    let report_json = serde_json::to_value(&report)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let kind_ret = kind.clone();
    let report_ret = report.clone();

    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes, sha256_hex) \
                 VALUES ($1, $2, $3, 'IMPORT_FILE'::private_asset_kind, $4, $5, 'text/csv', $6, $7)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(ctx.user.user_id)
            .bind(&private_bucket)
            .bind(&object_key)
            .bind(size_bytes)
            .bind(&sha256_hex)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO data_import_jobs (id, tenant_id, import_type, source_asset_id, status, total_rows, valid_rows, error_rows, validation_report_json) \
                 VALUES ($1, $2, $3::data_import_type, $4, $5::data_import_status, $6, $7, $8, $9)",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .bind(&kind)
            .bind(asset_id)
            .bind(IMPORT_STATUS_PREVIEW_READY)
            .bind(report.total_rows as i32)
            .bind(report.valid_rows as i32)
            .bind(report.error_rows as i32)
            .bind(report_json)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: job_id,
            import_type: kind_ret,
            status: IMPORT_STATUS_PREVIEW_READY.to_owned(),
            report: report_ret,
        },
        "Pratinjau impor siap",
    )))
}

type ImportJobRow = (
    Uuid,
    String,
    String,
    i32,
    i32,
    i32,
    Option<serde_json::Value>,
);

pub async fn get_import_job(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ImportJobDto>>> {
    let row: Option<ImportJobRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, import_type::text, status::text, total_rows, valid_rows, error_rows, validation_report_json \
                 FROM data_import_jobs WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Import job tidak ditemukan".to_owned()))?;
    let report =
        r.6.and_then(|val| serde_json::from_value::<ImportPreviewReport>(val).ok())
            .unwrap_or(ImportPreviewReport {
                total_rows: r.3.max(0) as usize,
                valid_rows: r.4.max(0) as usize,
                error_rows: r.5.max(0) as usize,
                errors: Vec::new(),
            });
    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: r.0,
            import_type: r.1,
            status: r.2,
            report,
        },
        "Detail import job",
    )))
}

pub async fn commit_import_job(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ImportJobDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let row: (Uuid, String, String, i32, i32, i32) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(String, i32)> = sqlx::query_as(
                "SELECT status::text, error_rows FROM data_import_jobs \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (status, error_rows) =
                cur.ok_or_else(|| AppError::NotFound("Import job tidak ditemukan".to_owned()))?;
            guard_import_commit(&status, error_rows.max(0) as usize)?;
            let r = sqlx::query_as(
                "UPDATE data_import_jobs SET status = $3::data_import_status, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 \
                 RETURNING id, import_type::text, status::text, total_rows, valid_rows, error_rows",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .bind(IMPORT_STATUS_COMMITTED)
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: row.0,
            import_type: row.1,
            status: row.2,
            report: ImportPreviewReport {
                total_rows: row.3.max(0) as usize,
                valid_rows: row.4.max(0) as usize,
                error_rows: row.5.max(0) as usize,
                errors: Vec::new(),
            },
        },
        "Import job berhasil di-commit",
    )))
}
