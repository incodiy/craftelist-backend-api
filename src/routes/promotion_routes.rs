use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_public_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::promotion_ops_service::{
    get_promotion_summary_in_tx, list_promotion_redemptions_in_tx, preview_promotion_margin_in_tx,
    reconcile_promotions_in_tx, MarginPreviewRequest, MarginPreviewSkuDto, PromoCodeCheckDto,
    PromotionRedemptionDto, PromotionSummaryDto, ReconcilePromotionsDto,
};
use crate::services::promotion_service::{
    check_promo_code_available_in_tx, create_promotion_in_tx, delete_promotion_in_tx,
    get_promotion_by_id_in_tx, list_promotions_in_tx, list_public_promotions_in_tx,
    parse_promo_kind, update_promotion_in_tx, CreatePromotionRequest, PromoFilter, PromotionDto,
    PublicPromotionDto, UpdatePromotionRequest,
};
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::services::tenant_rbac_service::{
    ensure_promo_scope_access_in_tx, has_tenant_permission_in_tx, PERM_PROMO_MANAGE_GLOBAL,
    PERM_PROMO_MANAGE_OUTLET, PERM_PROMO_VIEW,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListPromotionsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub is_active: Option<bool>,
    pub outlet_id: Option<Uuid>,
    pub search: Option<String>,
    pub status: Option<String>,
    pub channel: Option<String>,
    pub eligible_now: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PromoSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CheckPromoCodeQuery {
    pub code: String,
    pub exclude_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct ListPublicPromotionsQuery {
    pub outlet_id: Option<Uuid>,
}

pub async fn list_promotions(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListPromotionsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PromotionDto>>>> {
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let (items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_VIEW).await? {
            return Err(AppError::Forbidden("Peran akun tidak memiliki akses melihat promo".to_owned()));
        }
        let res = list_promotions_in_tx(&mut tx, ctx.tenant_id, PromoFilter {
            is_active: q.is_active,
            outlet_id: q.outlet_id,
            search: q.search.as_deref(),
            status: q.status.as_deref(),
            channel: q.channel.as_deref(),
            eligible_now: q.eligible_now.unwrap_or(false),
            page,
            per_page,
        }).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(items, PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 }, "Daftar promo & voucher")))
}

pub async fn get_promotion_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PromoSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<PromotionSummaryDto>>> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_VIEW).await? {
            return Err(AppError::Forbidden("Peran akun tidak memiliki akses ringkasan promo".to_owned()));
        }
        let res = get_promotion_summary_in_tx(&mut tx, ctx.tenant_id, q.outlet_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan KPI promo & voucher")))
}

pub async fn check_promo_code(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CheckPromoCodeQuery>,
) -> AppResult<Json<ApiEnvelope<PromoCodeCheckDto>>> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let can = has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_MANAGE_OUTLET).await?
            || has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_MANAGE_GLOBAL).await?;
        if !can {
            return Err(AppError::Forbidden("Peran akun tidak memiliki izin mengelola promo".to_owned()));
        }
        let res = check_promo_code_available_in_tx(&mut tx, ctx.tenant_id, &q.code, q.exclude_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status ketersediaan kode promo")))
}

pub async fn get_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PromotionDto>>> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_VIEW).await? {
            return Err(AppError::Forbidden("Peran akun tidak memiliki akses melihat promo".to_owned()));
        }
        let res = get_promotion_by_id_in_tx(&mut tx, ctx.tenant_id, promotion_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail promo & voucher")))
}

pub async fn list_promotion_redemptions(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<PromotionRedemptionDto>>>> {
    let items = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_VIEW).await? {
            return Err(AppError::Forbidden("Peran akun tidak memiliki akses riwayat promo".to_owned()));
        }
        let res = list_promotion_redemptions_in_tx(&mut tx, ctx.tenant_id, promotion_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(items, "Riwayat pemakaian kode promo")))
}

pub async fn create_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePromotionRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PromotionDto>>)> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_promo_scope_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, req.outlet_id).await?;
        let created = create_promotion_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?;
        Ok((created, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Promo berhasil dibuat"))))
}

pub async fn update_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
    Json(req): Json<UpdatePromotionRequest>,
) -> AppResult<Json<ApiEnvelope<PromotionDto>>> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let cur = get_promotion_by_id_in_tx(&mut tx, ctx.tenant_id, promotion_id).await?;
        ensure_promo_scope_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, cur.outlet_id).await?;
        let next_scope = if req.apply_all_outlets.unwrap_or(false) { None } else { req.outlet_id.or(cur.outlet_id) };
        ensure_promo_scope_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, next_scope).await?;
        let updated = update_promotion_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, promotion_id, &req).await?;
        Ok((updated, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Promo berhasil diperbarui")))
}

pub async fn delete_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let cur = get_promotion_by_id_in_tx(&mut tx, ctx.tenant_id, promotion_id).await?;
        ensure_promo_scope_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, cur.outlet_id).await?;
        delete_promotion_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, promotion_id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Promo berhasil dihapus")))
}

pub async fn reconcile_promotions(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<ReconcilePromotionsDto>>> {
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_MANAGE_GLOBAL).await? {
            return Err(AppError::Forbidden("Rekonsiliasi kuota promo memerlukan izin global".to_owned()));
        }
        let res = reconcile_promotions_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Rekonsiliasi kuota promo selesai")))
}

pub async fn preview_promotion_margin(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<MarginPreviewRequest>,
) -> AppResult<Json<ApiEnvelope<Vec<MarginPreviewSkuDto>>>> {
    let (_, kind) = parse_promo_kind(&req.promo_type)?;
    let items = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let can_manage = has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_MANAGE_OUTLET).await?
            || has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_PROMO_MANAGE_GLOBAL).await?;
        if !can_manage {
            return Err(AppError::Forbidden("Simulasi dampak HPP/margin hanya untuk pengelola promo".to_owned()));
        }
        let res = preview_promotion_margin_in_tx(&mut tx, ctx.tenant_id, &req, kind).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(items, "Simulasi dampak margin promo terhadap HPP")))
}

pub async fn list_public_promotions(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<ListPublicPromotionsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PublicPromotionDto>>>> {
    let tenant = resolve_public_tenant(&state, &slug).await?;
    let tid = tenant.id;
    let items = with_public_tx(&state.pg, Some(tid), move |mut tx| async move {
        let rows = list_public_promotions_in_tx(&mut tx, tid, q.outlet_id, "STOREFRONT").await?;
        Ok((rows, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(items, "Daftar promo aktif toko")))
}
