use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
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
                "INSERT INTO data_import_jobs (id, tenant_id, import_type, status, total_rows, valid_rows, error_rows, validation_report_json) \
                 VALUES ($1, $2, $3, $4::import_job_status, $5, $6, $7, $8)",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .bind(&kind)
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

pub async fn get_import_job(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ImportJobDto>>> {
    let row: Option<(Uuid, String, String, i32, i32, i32)> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, import_type, status::text, total_rows, valid_rows, error_rows \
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
    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: r.0,
            import_type: r.1,
            status: r.2,
            report: ImportPreviewReport {
                total_rows: r.3.max(0) as usize,
                valid_rows: r.4.max(0) as usize,
                error_rows: r.5.max(0) as usize,
                errors: Vec::new(),
            },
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
                "UPDATE data_import_jobs SET status = $3::import_job_status, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 \
                 RETURNING id, import_type, status::text, total_rows, valid_rows, error_rows",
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
