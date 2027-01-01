//! Thin REST handlers for CapEx & ROI (`PRD-F-18`, `PRD-F-28`, `Enh-28`).
//! Enforces `finance` entitlement (`LITE` base, `allow_capex_depreciation` for GL runs),
//! dynamic tenant RBAC (`finance.*_capex`), and strict fail-closed outlet scoping.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{NaiveDate, Utc};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::routes::media::SignedGetResponse;
use crate::services::capex_category_service::{
    create_capex_category_in_tx, delete_capex_category_in_tx, list_capex_categories_in_tx,
    update_capex_category_in_tx,
};
use crate::services::capex_service::{
    change_capex_status_in_tx, check_capex_code_in_tx, create_capex_in_tx, delete_capex_in_tx,
    dispose_capex_in_tx, enrich_capex_actors, get_capex_detail_in_tx, get_capex_proof_asset_in_tx,
    get_capex_schedule_in_tx, get_capex_summary_in_tx, list_capex_in_tx,
    preview_monthly_depreciation_in_tx, update_capex_in_tx, CapexAssetDto, CapexCategoryDto,
    CapexCodeCheckDto, CapexListFilter, CapexScheduleItemDto, CapexScope, CapexSummaryDto,
    ChangeCapexStatusRequest, CreateCapexCategoryRequest, CreateCapexRequest,
    DepreciationPreviewDto, DisposeCapexRequest, UpdateCapexCategoryRequest, UpdateCapexRequest,
};
use crate::services::entitlement_service::assert_module_access;
use crate::services::tenant_rbac_defs::{
    PERM_FIN_DISPOSE_CAPEX, PERM_FIN_MANAGE_CAPEX, PERM_FIN_VIEW_CAPEX,
};
use crate::services::tenant_rbac_service::{
    ensure_finance_perm_in_tx, resolve_strict_outlet_scope_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListCapexQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub status: Option<String>,
    pub roi_status: Option<String>,
    pub search: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub include_disposed: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CapexOutletQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CapexCodeQuery {
    pub code: Option<String>,
    pub prefix: Option<String>,
    pub exclude_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct DepPreviewQuery {
    pub period_year: i32,
    pub period_month: i32,
}

#[derive(Debug, Deserialize)]
pub struct CatListQuery {
    pub include_inactive: Option<bool>,
}

async fn guard_capex_module(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<bool> {
    let ent = assert_module_access(
        state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Lite, is_mutation,
    ).await?;
    let allow_dep = ent.active_tier.eq_ignore_ascii_case("FULL")
        && ent.config.get("allow_capex_depreciation").and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(allow_dep)
}

async fn build_scope(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &TenantContext,
    requested_outlet: Option<Uuid>,
) -> AppResult<CapexScope> {
    let (enforce_outlet_scope, allowed_outlet_ids) = resolve_strict_outlet_scope_in_tx(
        tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, requested_outlet,
    ).await?;
    Ok(CapexScope { enforce_outlet_scope, allowed_outlet_ids })
}

pub async fn get_capex_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CapexOutletQuery>,
) -> AppResult<Json<ApiEnvelope<CapexSummaryDto>>> {
    let allow_dep = guard_capex_module(&state, &ctx, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Anda tidak memiliki izin melihat CapEx & ROI ('finance.view_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, q.outlet_id).await?;
        let res = get_capex_summary_in_tx(&mut tx, ctx.tenant_id, &scope, q.outlet_id, allow_dep).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan portofolio CapEx & ROI")))
}

pub async fn check_capex_code(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CapexCodeQuery>,
) -> AppResult<Json<ApiEnvelope<CapexCodeCheckDto>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let res = check_capex_code_in_tx(&mut tx, ctx.tenant_id, q.code.as_deref(), q.prefix.as_deref(), q.exclude_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Cek ketersediaan kode aset")))
}

pub async fn preview_depreciation(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<DepPreviewQuery>,
) -> AppResult<Json<ApiEnvelope<DepreciationPreviewDto>>> {
    let allow_dep = guard_capex_module(&state, &ctx, false).await?;
    if !allow_dep {
        return Err(AppError::forbidden_code(
            "FINANCE_FULL_REQUIRED",
            "Simulasi & posting penyusutan otomatis memerlukan paket Finance FULL dengan fitur allow_capex_depreciation aktif",
        ));
    }
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let res = preview_monthly_depreciation_in_tx(&mut tx, ctx.tenant_id, q.period_year, q.period_month).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Pratinjau penyusutan aset periode ini")))
}

pub async fn list_capex_assets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListCapexQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CapexAssetDto>>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let (mut items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Anda tidak memiliki izin melihat CapEx & ROI ('finance.view_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, q.outlet_id).await?;
        let filter = CapexListFilter {
            enforce_outlet_scope: scope.enforce_outlet_scope,
            allowed_outlet_ids: scope.allowed_outlet_ids,
            outlet_id: q.outlet_id, category_id: q.category_id, status: q.status,
            roi_status: q.roi_status, search: q.search, date_from: q.date_from,
            date_to: q.date_to, include_disposed: q.include_disposed.unwrap_or(false),
        };
        let res = list_capex_in_tx(&mut tx, ctx.tenant_id, &filter, page, per_page).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, &mut items).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar aset CapEx & ROI proporsional",
    )))
}

pub async fn get_capex_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<CapexAssetDto>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let res = get_capex_detail_in_tx(&mut tx, ctx.tenant_id, &scope, capex_id).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail aset CapEx")))
}

pub async fn get_capex_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<CapexScheduleItemDto>>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let rows = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let res = get_capex_schedule_in_tx(&mut tx, ctx.tenant_id, &scope, capex_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(rows, "Jadwal penyusutan garis lurus aset")))
}

pub async fn create_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateCapexRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CapexAssetDto>>)> {
    guard_capex_module(&state, &ctx, true).await?;
    let idem_key = headers.get("idempotency-key").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let (mut dto, replayed) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_CAPEX, "Anda tidak memiliki izin mencatat aset CapEx ('finance.manage_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, req.outlet_id).await?;
        let res = create_capex_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &scope, idem_key.as_deref(), &req).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    let status = if replayed { StatusCode::OK } else { StatusCode::CREATED };
    let msg = if replayed { "Aset CapEx sudah tercatat sebelumnya (idempotent replay)" } else { "Aset CapEx berhasil dicatat" };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}

pub async fn update_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
    Json(req): Json<UpdateCapexRequest>,
) -> AppResult<Json<ApiEnvelope<CapexAssetDto>>> {
    guard_capex_module(&state, &ctx, true).await?;
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_CAPEX, "Anda tidak memiliki izin mengubah aset CapEx ('finance.manage_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, req.outlet_id).await?;
        let res = update_capex_in_tx(&mut tx, ctx.tenant_id, &scope, capex_id, &req).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Aset CapEx berhasil diperbarui")))
}

pub async fn change_capex_status(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
    Json(req): Json<ChangeCapexStatusRequest>,
) -> AppResult<Json<ApiEnvelope<CapexAssetDto>>> {
    guard_capex_module(&state, &ctx, true).await?;
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_CAPEX, "Anda tidak memiliki izin mengubah status aset CapEx").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let res = change_capex_status_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &scope, capex_id, &req).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status aset CapEx diperbarui")))
}

pub async fn dispose_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
    Json(req): Json<DisposeCapexRequest>,
) -> AppResult<Json<ApiEnvelope<CapexAssetDto>>> {
    guard_capex_module(&state, &ctx, true).await?;
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_DISPOSE_CAPEX, "Anda tidak memiliki izin melepas aset CapEx ('finance.dispose_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let res = dispose_capex_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &scope, capex_id, &req).await?;
        Ok((res, tx))
    }).await?;
    enrich_capex_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Aset CapEx berhasil dilepas (DISPOSED)")))
}

pub async fn delete_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_capex_module(&state, &ctx, true).await?;
    let reversed = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_DISPOSE_CAPEX, "Anda tidak memiliki izin menghapus aset CapEx ('finance.dispose_capex')").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let rev = delete_capex_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &scope, capex_id).await?;
        Ok((rev, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true, "cash_entry_reversed": reversed }), "Aset CapEx berhasil dihapus")))
}

pub async fn get_capex_proof_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let (asset_id, bucket, object_key) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let scope = build_scope(&mut tx, &ctx, None).await?;
        let res = get_capex_proof_asset_in_tx(&mut tx, ctx.tenant_id, &scope, capex_id).await?;
        Ok((res, tx))
    }).await?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let signed_url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse { asset_id, signed_url, expires_in_seconds: ttl },
        "URL bukti pembelian CapEx dibuat",
    )))
}

pub async fn list_capex_categories(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CatListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CapexCategoryDto>>>> {
    guard_capex_module(&state, &ctx, false).await?;
    let rows = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_CAPEX, "Akses ditolak").await?;
        let res = list_capex_categories_in_tx(&mut tx, ctx.tenant_id, q.include_inactive.unwrap_or(false)).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(rows, "Daftar kategori aset CapEx")))
}

pub async fn create_capex_category(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateCapexCategoryRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CapexCategoryDto>>)> {
    guard_capex_module(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_DISPOSE_CAPEX, "Hanya peran dengan izin kelola pelepasan/kategori CapEx yang dapat menambah kategori").await?;
        let res = create_capex_category_in_tx(&mut tx, ctx.tenant_id, &req).await?;
        Ok((res, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Kategori CapEx berhasil dibuat"))))
}

pub async fn update_capex_category(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(cat_id): Path<Uuid>,
    Json(req): Json<UpdateCapexCategoryRequest>,
) -> AppResult<Json<ApiEnvelope<CapexCategoryDto>>> {
    guard_capex_module(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_DISPOSE_CAPEX, "Akses ditolak").await?;
        let res = update_capex_category_in_tx(&mut tx, ctx.tenant_id, cat_id, &req).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Kategori CapEx berhasil diperbarui")))
}

pub async fn delete_capex_category(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(cat_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_capex_module(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_DISPOSE_CAPEX, "Akses ditolak").await?;
        delete_capex_category_in_tx(&mut tx, ctx.tenant_id, cat_id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Kategori CapEx berhasil dihapus")))
}
