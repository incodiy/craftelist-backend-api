use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::entitlement_service::assert_module_access;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{
    guard_report_rbac, insert_export_audit, is_enterprise_report, render_report_format_in_tx,
    validate_date_range_for_tier, validate_export_format, validate_report_type,
    ReportExportFilter, ReportExportJobDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CreateReportExportRequest {
    pub report_type: String,
    #[serde(default = "default_csv")]
    pub export_format: String,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

fn default_csv() -> String {
    "CSV".to_owned()
}

#[derive(Debug, Deserialize)]
pub struct ListReportExportsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub report_type: Option<String>,
}

type ExportRow = (
    Uuid,
    String,
    String,
    String,
    i32,
    serde_json::Value,
    Option<String>,
    Option<Uuid>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

fn map_export_row(r: ExportRow) -> AppResult<ReportExportJobDto> {
    let filter_params: ReportExportFilter = serde_json::from_value(r.5)
        .map_err(|e| AppError::Internal(format!("filter_params_json rusak: {e}")))?;
    Ok(ReportExportJobDto {
        id: r.0,
        report_type: r.1,
        export_format: r.2,
        status: r.3,
        row_count: r.4,
        filter_params,
        error_summary: r.6,
        has_output_asset: r.7.is_some(),
        completed_at: r.8.map(|dt| dt.to_rfc3339()),
        created_at: r.9.to_rfc3339(),
    })
}

async fn resolve_reporting_is_full(state: &AppState, ctx: &TenantContext) -> AppResult<bool> {
    // SP-04: exports remain readable/exportable even during EXPIRED or ARCHIVE_READ_ONLY (is_mutation=false)
    let ent = assert_module_access(
        state,
        ctx.tenant_id,
        ctx.user.user_id,
        "reporting",
        ModuleTier::Lite,
        false,
    )
    .await?;
    Ok(ent.active_tier == "FULL" || ent.archived_tiers.iter().any(|t| t == "FULL"))
}

pub async fn create_report_export(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateReportExportRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ReportExportJobDto>>)> {
    let report_type = validate_report_type(&req.report_type)?;
    let export_format = validate_export_format(&req.export_format)?;
    guard_report_rbac(&ctx.role, report_type)?;

    let is_full = resolve_reporting_is_full(&state, &ctx).await?;
    if is_enterprise_report(report_type) && !is_full {
        return Err(AppError::forbidden_code(
            "FEATURE_NOT_ENTITLED",
            "Laporan enterprise memerlukan paket Laporan & Analitik FULL.",
        ));
    }
    if export_format == "PDF" && !is_full {
        return Err(AppError::forbidden_code(
            "FEATURE_NOT_ENTITLED",
            "Ekspor PDF async memerlukan paket Laporan & Analitik FULL. Gunakan CSV atau XLSX.",
        ));
    }
    if report_type == "HR_ATTENDANCE_PAYROLL" {
        assert_module_access(&state, ctx.tenant_id, ctx.user.user_id, "hr", ModuleTier::Full, false).await?;
    }
    if matches!(report_type, "GL_TRIAL_BALANCE" | "GATEWAY_INV_RECON") {
        assert_module_access(&state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Full, false).await?;
    }
    validate_date_range_for_tier(req.date_from, req.date_to, is_full)?;

    let filter = ReportExportFilter {
        date_from: req.date_from,
        date_to: req.date_to,
        outlet_id: req.outlet_id,
    };
    let filter_json = serde_json::to_value(&filter)
        .map_err(|e| AppError::Internal(format!("json encode failed: {e}")))?;
    let job_id = Uuid::now_v7();
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    // Async PDF queue for FULL tier vs synchronous CSV/XLSX for zero-regression STARTER/LITE
    if export_format == "PDF" {
        let row: ExportRow = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
            let r: ExportRow = sqlx::query_as(
                "INSERT INTO data_export_jobs \
                    (id, tenant_id, requested_by_user_id, report_type, export_format, filter_params_json, \
                     status, row_count, expires_at) \
                 VALUES ($1,$2,$3,$4::export_report_type,'PDF'::export_file_format,$5,'QUEUED'::export_job_status,0,NOW()+INTERVAL '7 days') \
                 RETURNING id, report_type::text, export_format::text, status::text, row_count, \
                           filter_params_json, error_summary, output_asset_id, completed_at, created_at",
            )
            .bind(job_id).bind(tenant_id).bind(user_id).bind(report_type).bind(filter_json)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            insert_export_audit(&mut tx, tenant_id, user_id, "REPORT_EXPORT_QUEUE_PDF", job_id, report_type, 0).await?;
            Ok((r, tx))
        }).await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(ApiEnvelope::ok(map_export_row(row)?, "Ekspor PDF masuk antrean worker")),
        ));
    }

    let row: ExportRow = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let rendered = render_report_format_in_tx(&mut tx, tenant_id, report_type, export_format, &filter).await?;
        let r: ExportRow = sqlx::query_as(
            "INSERT INTO data_export_jobs \
                (id, tenant_id, requested_by_user_id, report_type, export_format, filter_params_json, \
                 status, row_count, completed_at, expires_at) \
             VALUES ($1,$2,$3,$4::export_report_type,$5::export_file_format,$6,'COMPLETED'::export_job_status,$7,NOW(),NOW()+INTERVAL '7 days') \
             RETURNING id, report_type::text, export_format::text, status::text, row_count, \
                       filter_params_json, error_summary, output_asset_id, completed_at, created_at",
        )
        .bind(job_id).bind(tenant_id).bind(user_id).bind(report_type).bind(export_format)
        .bind(filter_json).bind(rendered.row_count as i32)
        .fetch_one(&mut *tx).await.map_err(map_db_err)?;
        insert_export_audit(&mut tx, tenant_id, user_id, "REPORT_EXPORT_CREATE", job_id, report_type, rendered.row_count).await?;
        Ok((r, tx))
    }).await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_export_row(row)?, "Ekspor laporan siap diunduh")),
    ))
}

pub async fn list_report_exports(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListReportExportsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ReportExportJobDto>>>> {
    if !matches!(ctx.role.as_str(), ROLE_OWNER | ROLE_ADMIN | ROLE_FINANCE_ADMIN | ROLE_HR_ADMIN) {
        return Err(AppError::Forbidden("Peran Anda tidak diizinkan melihat riwayat ekspor".to_owned()));
    }
    let _ = resolve_reporting_is_full(&state, &ctx).await?;
    let filter_type = match q.report_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let rt = validate_report_type(raw)?;
            guard_report_rbac(&ctx.role, rt)?;
            Some(rt)
        }
        None => None,
    };
    let can_cost = matches!(ctx.role.as_str(), ROLE_OWNER | ROLE_FINANCE_ADMIN);
    let can_hr = matches!(ctx.role.as_str(), ROLE_OWNER | ROLE_HR_ADMIN);
    let is_owner = ctx.role == ROLE_OWNER;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let (rows, total): (Vec<ExportRow>, i64) =
        with_tenant_readonly_tx(&state.pg, tenant_id, user_id, 5_000, move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM data_export_jobs \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                   AND ($2::text IS NULL OR report_type::text = $2) \
                   AND ($3::boolean OR report_type::text <> 'BATCH_HPP') \
                   AND ($4::boolean OR report_type::text NOT IN ('PROFIT_AND_LOSS','GL_TRIAL_BALANCE','GATEWAY_INV_RECON')) \
                   AND ($5::boolean OR report_type::text <> 'HR_ATTENDANCE_PAYROLL')",
            )
            .bind(tenant_id).bind(filter_type).bind(is_owner).bind(can_cost).bind(can_hr)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            let rows: Vec<ExportRow> = sqlx::query_as(
                "SELECT id, report_type::text, export_format::text, status::text, row_count, \
                        filter_params_json, error_summary, output_asset_id, completed_at, created_at \
                 FROM data_export_jobs \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                   AND ($2::text IS NULL OR report_type::text = $2) \
                   AND ($3::boolean OR report_type::text <> 'BATCH_HPP') \
                   AND ($4::boolean OR report_type::text NOT IN ('PROFIT_AND_LOSS','GL_TRIAL_BALANCE','GATEWAY_INV_RECON')) \
                   AND ($5::boolean OR report_type::text <> 'HR_ATTENDANCE_PAYROLL') \
                 ORDER BY created_at DESC LIMIT $6 OFFSET $7",
            )
            .bind(tenant_id).bind(filter_type).bind(is_owner).bind(can_cost).bind(can_hr)
            .bind(i64::from(per_page)).bind(i64::from(offset))
            .fetch_all(&mut *tx).await.map_err(map_db_err)?;
            Ok(((rows, total.0), tx))
        }).await?;

    let mut items = Vec::with_capacity(rows.len());
    for r in rows { items.push(map_export_row(r)?); }
    Ok(Json(ApiEnvelope::ok_paginated(items, page_meta(page, per_page, total), "Riwayat ekspor laporan")))
}

pub async fn get_report_export(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ReportExportJobDto>>> {
    let row = fetch_export_job(&state, &ctx, job_id).await?;
    guard_report_rbac(&ctx.role, &row.1)?;
    Ok(Json(ApiEnvelope::ok(map_export_row(row)?, "Detail ekspor laporan")))
}

pub async fn download_report_export(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let row = fetch_export_job(&state, &ctx, job_id).await?;
    guard_report_rbac(&ctx.role, &row.1)?;
    let _ = resolve_reporting_is_full(&state, &ctx).await?;
    let dto = map_export_row(row)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;
    let report_type = dto.report_type.clone();
    let export_format = dto.export_format.clone();
    let filter = dto.filter_params.clone();

    let rendered = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let res = render_report_format_in_tx(&mut tx, tenant_id, &report_type, &export_format, &filter).await?;
        insert_export_audit(&mut tx, tenant_id, user_id, "REPORT_EXPORT_DOWNLOAD", job_id, &report_type, res.row_count).await?;
        Ok((res, tx))
    }).await?;

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(rendered.content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let disp = format!("attachment; filename=\"{}\"", rendered.filename);
    if let Ok(val) = HeaderValue::from_str(&disp) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    if let Ok(cnt) = HeaderValue::from_str(&rendered.row_count.to_string()) {
        headers.insert("X-Export-Row-Count", cnt);
    }
    Ok((StatusCode::OK, headers, rendered.bytes))
}

pub async fn delete_report_export(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let row = fetch_export_job(&state, &ctx, job_id).await?;
    guard_report_rbac(&ctx.role, &row.1)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;
    with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        sqlx::query("UPDATE data_export_jobs SET deleted_at = NOW(), updated_at = NOW() WHERE id = $1 AND tenant_id = $2")
            .bind(job_id).bind(tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "id": job_id, "deleted": true }), "Riwayat ekspor berhasil dihapus")))
}

pub async fn fetch_export_job(state: &AppState, ctx: &TenantContext, job_id: Uuid) -> AppResult<ExportRow> {
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;
    let row: Option<ExportRow> =
        with_tenant_readonly_tx(&state.pg, tenant_id, user_id, 5_000, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, report_type::text, export_format::text, status::text, row_count, \
                        filter_params_json, error_summary, output_asset_id, completed_at, created_at \
                 FROM data_export_jobs WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(job_id).bind(tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            Ok((r, tx))
        }).await?;
    row.ok_or_else(|| AppError::NotFound("Job ekspor laporan tidak ditemukan".to_owned()))
}
