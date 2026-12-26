use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::import_commit::commit_rows_in_tx;
use crate::services::import_parser::{build_template_csv, MAX_IMPORT_BYTES};
use crate::services::import_service::{
    guard_import_commit, guard_import_delete, validate_import_against_db, validate_import_type,
    ImportJobDto, ImportJobListItemDto, StoredImportReport, IMPORT_STATUS_COMMITTED,
    IMPORT_STATUS_PREVIEW_READY,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateImportPreviewRequest {
    pub csv_content: String,
    #[serde(default)]
    pub source_asset_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct ListImportsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub import_type: Option<String>,
    pub status: Option<String>,
}

fn decode_stored_report(raw: Option<serde_json::Value>) -> AppResult<StoredImportReport> {
    let val = raw.ok_or_else(|| {
        AppError::Internal("Laporan validasi impor tidak tersedia di database".to_owned())
    })?;
    serde_json::from_value::<StoredImportReport>(val)
        .map_err(|e| AppError::Internal(format!("Laporan validasi impor tidak dapat dibaca: {e}")))
}

pub async fn download_import_template(
    ctx: TenantContext,
    Path(import_type): Path<String>,
) -> AppResult<impl IntoResponse> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let kind = validate_import_type(&import_type)?;
    let (filename, csv) = build_template_csv(&kind)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    let disp = format!("attachment; filename=\"{filename}\"");
    if let Ok(val) = HeaderValue::from_str(&disp) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    Ok((StatusCode::OK, headers, csv))
}

type ImportListRow = (
    Uuid,
    String,
    String,
    Uuid,
    i32,
    i32,
    i32,
    Option<serde_json::Value>,
    DateTime<Utc>,
    DateTime<Utc>,
);

pub async fn list_import_jobs(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListImportsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ImportJobListItemDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let filter_type = match q.import_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => Some(validate_import_type(t)?),
        None => None,
    };
    let filter_status = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let up = s.to_ascii_uppercase();
            if !matches!(
                up.as_str(),
                "VALIDATING" | "PREVIEW_READY" | "COMMITTED" | "FAILED"
            ) {
                return Err(AppError::validation("status", "Status impor tidak valid"));
            }
            Some(up)
        }
        None => None,
    };

    let (rows, total): (Vec<ImportListRow>, i64) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM data_import_jobs \
                 WHERE tenant_id=$1 AND deleted_at IS NULL \
                   AND ($2::text IS NULL OR import_type::text=$2) \
                   AND ($3::text IS NULL OR status::text=$3)",
            )
            .bind(ctx.tenant_id)
            .bind(filter_type.as_deref())
            .bind(filter_status.as_deref())
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<ImportListRow> = sqlx::query_as(
                "SELECT id, import_type::text, status::text, source_asset_id, \
                        total_rows, valid_rows, error_rows, validation_report_json, \
                        created_at, updated_at \
                 FROM data_import_jobs \
                 WHERE tenant_id=$1 AND deleted_at IS NULL \
                   AND ($2::text IS NULL OR import_type::text=$2) \
                   AND ($3::text IS NULL OR status::text=$3) \
                 ORDER BY created_at DESC LIMIT $4 OFFSET $5",
            )
            .bind(ctx.tenant_id)
            .bind(filter_type.as_deref())
            .bind(filter_status.as_deref())
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok(((rows, total.0), tx))
        },
    )
    .await?;

    let items = rows
        .into_iter()
        .map(|r| {
            let summary = r
                .7
                .and_then(|v| serde_json::from_value::<StoredImportReport>(v).ok())
                .and_then(|s| s.report.summary);
            ImportJobListItemDto {
                id: r.0,
                import_type: r.1,
                status: r.2,
                source_asset_id: r.3,
                total_rows: r.4,
                valid_rows: r.5,
                error_rows: r.6,
                created_at: r.8.to_rfc3339(),
                updated_at: r.9.to_rfc3339(),
                summary,
            }
        })
        .collect();

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Riwayat impor data",
    )))
}

pub async fn create_import_preview(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(import_type): Path<String>,
    Json(req): Json<CreateImportPreviewRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ImportJobDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let kind = validate_import_type(&import_type)?;
    let raw_bytes = req.csv_content.as_bytes().to_vec();
    if raw_bytes.len() > MAX_IMPORT_BYTES {
        return Err(AppError::validation(
            "file",
            "Ukuran file CSV melebihi batas maksimal 2 MB",
        ));
    }
    let sha256_hex = hex::encode(Sha256::digest(&raw_bytes));
    let size_bytes = raw_bytes.len() as i64;
    let supplied_asset_id = req.source_asset_id;
    let private_bucket = state.config.s3_private_bucket.clone();
    let job_id = Uuid::now_v7();
    let kind_clone = kind.clone();

    let (asset_id, stored, created_at): (Uuid, StoredImportReport, DateTime<Utc>) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let stored =
                validate_import_against_db(&mut tx, ctx.tenant_id, &kind_clone, &raw_bytes).await?;
            let asset_id = if let Some(existing_asset_id) = supplied_asset_id {
                let updated = sqlx::query(
                    "UPDATE private_assets SET size_bytes=$1, sha256_hex=$2 \
                     WHERE id=$3 AND tenant_id=$4 AND asset_kind='IMPORT_FILE'::private_asset_kind \
                       AND deleted_at IS NULL",
                )
                .bind(size_bytes)
                .bind(&sha256_hex)
                .bind(existing_asset_id)
                .bind(ctx.tenant_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if updated.rows_affected() == 0 {
                    return Err(AppError::NotFound(
                        "Referensi file impor privat tidak ditemukan untuk tenant ini".to_owned(),
                    ));
                }
                existing_asset_id
            } else {
                let new_asset_id = Uuid::now_v7();
                let object_key =
                    format!("private/{}/import_file/{new_asset_id}.csv", ctx.tenant_id);
                sqlx::query(
                    "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes, sha256_hex) \
                     VALUES ($1, $2, $3, 'IMPORT_FILE'::private_asset_kind, $4, $5, 'text/csv', $6, $7)",
                )
                .bind(new_asset_id)
                .bind(ctx.tenant_id)
                .bind(ctx.user.user_id)
                .bind(&private_bucket)
                .bind(&object_key)
                .bind(size_bytes)
                .bind(&sha256_hex)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                new_asset_id
            };

            let report_json = serde_json::to_value(&stored)
                .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
            let (ts,): (DateTime<Utc>,) = sqlx::query_as(
                "INSERT INTO data_import_jobs (id, tenant_id, import_type, source_asset_id, status, total_rows, valid_rows, error_rows, validation_report_json) \
                 VALUES ($1, $2, $3::data_import_type, $4, $5::data_import_status, $6, $7, $8, $9) \
                 RETURNING created_at",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .bind(&kind_clone)
            .bind(asset_id)
            .bind(IMPORT_STATUS_PREVIEW_READY)
            .bind(stored.report.total_rows as i32)
            .bind(stored.report.valid_rows as i32)
            .bind(stored.report.error_rows as i32)
            .bind(report_json)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok(((asset_id, stored, ts), tx))
        },
    )
    .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(ApiEnvelope::ok(
            ImportJobDto {
                id: job_id,
                import_type: kind,
                status: IMPORT_STATUS_PREVIEW_READY.to_owned(),
                source_asset_id: asset_id,
                created_at: created_at.to_rfc3339(),
                total_rows: stored.report.total_rows as i32,
                valid_rows: stored.report.valid_rows as i32,
                error_rows: stored.report.error_rows as i32,
                report: stored.report,
            },
            "Pratinjau impor siap",
        )),
    ))
}

type ImportJobRow = (
    Uuid,
    String,
    String,
    Uuid,
    i32,
    i32,
    i32,
    Option<serde_json::Value>,
    DateTime<Utc>,
);

pub async fn get_import_job(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ImportJobDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let row: Option<ImportJobRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, import_type::text, status::text, source_asset_id, total_rows, valid_rows, error_rows, validation_report_json, created_at \
                 FROM data_import_jobs WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Import job tidak ditemukan".to_owned()))?;
    let stored = decode_stored_report(r.7)?;
    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: r.0,
            import_type: r.1,
            status: r.2,
            source_asset_id: r.3,
            created_at: r.8.to_rfc3339(),
            total_rows: r.4,
            valid_rows: r.5,
            error_rows: r.6,
            report: stored.report,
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
    let row: ImportJobRow = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(String, String, i32, Option<serde_json::Value>)> = sqlx::query_as(
                "SELECT import_type::text, status::text, error_rows, validation_report_json \
                 FROM data_import_jobs \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let (import_type, status, error_rows, report_raw) =
                cur.ok_or_else(|| AppError::NotFound("Import job tidak ditemukan".to_owned()))?;
            guard_import_commit(&status, error_rows.max(0) as usize)?;
            let mut stored = decode_stored_report(report_raw)?;
            let summary =
                commit_rows_in_tx(&mut tx, ctx.tenant_id, &import_type, &stored.staged_rows).await?;
            stored.report.summary = Some(summary);
            stored.staged_rows.clear();
            let updated_json = serde_json::to_value(&stored)
                .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;

            let r: ImportJobRow = sqlx::query_as(
                "UPDATE data_import_jobs SET status = $3::data_import_status, validation_report_json = $4, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 \
                 RETURNING id, import_type::text, status::text, source_asset_id, total_rows, valid_rows, error_rows, validation_report_json, created_at",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .bind(IMPORT_STATUS_COMMITTED)
            .bind(updated_json)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;

    let stored = decode_stored_report(row.7)?;
    Ok(Json(ApiEnvelope::ok(
        ImportJobDto {
            id: row.0,
            import_type: row.1,
            status: row.2,
            source_asset_id: row.3,
            created_at: row.8.to_rfc3339(),
            total_rows: row.4,
            valid_rows: row.5,
            error_rows: row.6,
            report: stored.report,
        },
        "Import job berhasil di-commit ke database",
    )))
}

pub async fn delete_import_job(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(String,)> = sqlx::query_as(
                "SELECT status::text FROM data_import_jobs \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let (status,) =
                cur.ok_or_else(|| AppError::NotFound("Import job tidak ditemukan".to_owned()))?;
            guard_import_delete(&status)?;
            sqlx::query(
                "UPDATE data_import_jobs SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2",
            )
            .bind(job_id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "id": job_id, "deleted": true }),
        "Draf import job berhasil dihapus",
    )))
}
