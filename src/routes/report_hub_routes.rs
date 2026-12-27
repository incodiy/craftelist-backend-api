use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{NaiveDate, Utc};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::report_export_routes::fetch_export_job;
use crate::services::entitlement_service::assert_module_access;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{guard_report_rbac, validate_date_range_for_tier};
use crate::services::report_hub_service::{
    get_hr_report_in_tx, get_inventory_report_in_tx, get_sales_report_in_tx,
    refresh_daily_metric_rollups_in_tx, HrReportDto, InventoryReportDto, SalesReportDto,
};
use crate::services::report_schedule_service::{
    create_report_schedule_in_tx, list_report_schedules_in_tx, update_report_schedule_in_tx,
    CreateReportScheduleRequest, ReportScheduleDto, UpdateReportScheduleRequest,
};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/reports/sales", get(get_sales_report))
        .route("/api/v1/reports/inventory", get(get_inventory_report))
        .route("/api/v1/reports/hr", get(get_hr_report))
        .route("/api/v1/reports/rollups/refresh", post(refresh_rollups))
        .route("/api/v1/reports/schedules", get(list_schedules).post(create_schedule))
        .route("/api/v1/reports/schedules/{id}", delete(delete_schedule).patch(update_schedule))
        .route("/api/v1/exports/{job_id}/signed-url", get(get_export_signed_url))
}

#[derive(Debug, Deserialize)]
pub struct ReportRangeQuery {
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub outlet_id: Option<Uuid>,
}

fn default_range(q: &ReportRangeQuery) -> (NaiveDate, NaiveDate) {
    let today = Utc::now().date_naive();
    let to = q.date_to.unwrap_or(today);
    let from = q.date_from.unwrap_or(to - chrono::Duration::days(29));
    (from, to)
}

async fn check_reporting(state: &AppState, ctx: &TenantContext, req: ModuleTier, is_mut: bool) -> AppResult<bool> {
    let ent = assert_module_access(state, ctx.tenant_id, ctx.user.user_id, "reporting", req, is_mut).await?;
    Ok(ent.active_tier == "FULL" || ent.archived_tiers.iter().any(|t| t == "FULL"))
}

pub async fn get_sales_report(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReportRangeQuery>,
) -> AppResult<Json<ApiEnvelope<SalesReportDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let is_full = check_reporting(&state, &ctx, ModuleTier::Lite, false).await?;
    let (from, to) = default_range(&q);
    validate_date_range_for_tier(from, to, is_full)?;
    let data = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_sales_report_in_tx(&mut tx, ctx.tenant_id, from, to, q.outlet_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Laporan penjualan & SKU dimuat")))
}

pub async fn get_inventory_report(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReportRangeQuery>,
) -> AppResult<Json<ApiEnvelope<InventoryReportDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Lite, false).await?;
    let data = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_inventory_report_in_tx(&mut tx, ctx.tenant_id, q.outlet_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Laporan stok & waste FEFO dimuat")))
}

pub async fn get_hr_report(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReportRangeQuery>,
) -> AppResult<Json<ApiEnvelope<HrReportDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_HR_ADMIN])?;
    let is_full = check_reporting(&state, &ctx, ModuleTier::Lite, false).await?;
    let hr_ent = assert_module_access(&state, ctx.tenant_id, ctx.user.user_id, "hr", ModuleTier::Lite, false).await?;
    let hr_full = hr_ent.active_tier == "FULL" || hr_ent.archived_tiers.iter().any(|t| t == "FULL");
    let include_payroll = hr_full && matches!(ctx.role.as_str(), ROLE_OWNER | ROLE_HR_ADMIN);
    let (from, to) = default_range(&q);
    validate_date_range_for_tier(from, to, is_full)?;
    let data = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_hr_report_in_tx(&mut tx, ctx.tenant_id, from, to, q.outlet_id, include_payroll).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Laporan SDM & absensi dimuat")))
}

pub async fn refresh_rollups(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReportRangeQuery>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let is_full = check_reporting(&state, &ctx, ModuleTier::Lite, false).await?;
    let (from, to) = default_range(&q);
    validate_date_range_for_tier(from, to, is_full)?;
    let days = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((refresh_daily_metric_rollups_in_tx(&mut tx, ctx.tenant_id, from, to).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "refreshed_days": days }), "Ringkasan harian diperbarui")))
}

pub async fn list_schedules(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<ReportScheduleDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Full, false).await?;
    let data = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((list_report_schedules_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Jadwal laporan aman dimuat")))
}

pub async fn create_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateReportScheduleRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_FINANCE_ADMIN])?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Full, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_report_schedule_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Jadwal laporan tautan aman disimpan"))))
}

pub async fn update_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateReportScheduleRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_FINANCE_ADMIN])?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Full, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_report_schedule_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Jadwal laporan diperbarui")))
}

pub async fn delete_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_FINANCE_ADMIN])?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Full, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        sqlx::query("UPDATE report_schedules SET deleted_at = NOW(), is_active = FALSE WHERE id = $1 AND tenant_id = $2")
            .bind(id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "id": id, "deleted": true }), "Jadwal laporan dihapus")))
}

pub async fn get_export_signed_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(job_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let row = fetch_export_job(&state, &ctx, job_id).await?;
    guard_report_rbac(&ctx.role, &row.1)?;
    let _ = check_reporting(&state, &ctx, ModuleTier::Lite, false).await?;
    let asset_id = row.7.ok_or_else(|| AppError::NotFound("File async PDF belum siap atau bukan job async".to_owned()))?;
    let asset: (String, String) = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        sqlx::query_as("SELECT storage_bucket, object_key FROM private_assets WHERE id = $1 AND tenant_id = $2")
            .bind(asset_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?
            .ok_or_else(|| AppError::NotFound("Aset laporan privat tidak ditemukan".to_owned()))
            .map(|v| (v, tx))
    }).await?;
    let ttl = state.s3.signed_url_ttl_seconds.min(300);
    let url = state.s3.presign_get(&asset.0, &asset.1, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "signed_url": url, "expires_in_seconds": ttl }), "Tautan unduh aman siap")))
}
