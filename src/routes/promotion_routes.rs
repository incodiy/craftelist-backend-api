use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_public_tx, with_tenant_tx};
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::promotion_service::{
    create_promotion_in_tx, delete_promotion_in_tx, list_promotions_in_tx,
    list_public_promotions_in_tx, update_promotion_in_tx, CreatePromotionRequest, PromotionDto,
    PublicPromotionDto, UpdatePromotionRequest,
};
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListPromotionsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub is_active: Option<bool>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct ListPublicPromotionsQuery {
    pub outlet_id: Option<Uuid>,
}

/// `GET /api/v1/promotions` — List tenant promotions, vouchers & bundles (`PRD-F-22`).
pub async fn list_promotions(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListPromotionsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PromotionDto>>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "CASHIER"])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let is_active = q.is_active;
    let outlet_id = q.outlet_id;

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_promotions_in_tx(
                &mut tx,
                ctx.tenant_id,
                is_active,
                outlet_id,
                page,
                per_page,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Daftar promo & voucher",
    )))
}

/// `POST /api/v1/promotions` — Create a promotion/voucher/bundle.
pub async fn create_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePromotionRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PromotionDto>>)> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET"])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let created = create_promotion_in_tx(&mut tx, ctx.tenant_id, &req).await?;
            Ok((created, tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Promo berhasil dibuat")),
    ))
}

/// `PATCH /api/v1/promotions/{promotion_id}` — Update promotion status, quota, or validity.
pub async fn update_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
    Json(req): Json<UpdatePromotionRequest>,
) -> AppResult<Json<ApiEnvelope<PromotionDto>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET"])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let updated =
                update_promotion_in_tx(&mut tx, ctx.tenant_id, promotion_id, &req).await?;
            Ok((updated, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Promo berhasil diperbarui")))
}

/// `DELETE /api/v1/promotions/{promotion_id}` — Soft-delete promotion.
pub async fn delete_promotion(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(promotion_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET"])?;
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            delete_promotion_in_tx(&mut tx, ctx.tenant_id, promotion_id).await?;
            Ok(((), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Promo berhasil dihapus",
    )))
}

/// `GET /api/v1/public/tenants/{slug}/promotions` — Sterile active promotions for Space A storefront.
pub async fn list_public_promotions(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<ListPublicPromotionsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PublicPromotionDto>>>> {
    let tenant = resolve_public_tenant(&state, &slug).await?;
    let tid = tenant.id;
    let outlet_id = q.outlet_id;
    let items = with_public_tx(&state.pg, Some(tid), move |mut tx| async move {
        let rows = list_public_promotions_in_tx(&mut tx, tid, outlet_id).await?;
        Ok((rows, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(items, "Daftar promo aktif toko")))
}
