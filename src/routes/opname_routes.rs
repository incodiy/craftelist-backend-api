use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::NaiveDate;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::opname_service::{
    create_opname_in_tx, list_opnames_in_tx, post_opname_in_tx, CreateOpnameRequest, StockOpnameDto,
};
use crate::services::waste_analytics_service::{compute_waste_analytics_in_tx, WasteAnalyticsDto};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct OpnameListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct WasteAnalyticsQuery {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

pub async fn list_opnames(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OpnameListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<StockOpnameDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                list_opnames_in_tx(&mut tx, ctx.tenant_id, q.outlet_id, page, per_page).await?;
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
        "Daftar sesi stock opname berhasil dimuat",
    )))
}

pub async fn create_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOpnameRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<StockOpnameDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = create_opname_in_tx(&mut tx, ctx.tenant_id, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Draft stock opname berhasil dibuat")),
    ))
}

pub async fn post_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(opname_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockOpnameDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let dto = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let res = post_opname_in_tx(&mut tx, tenant_id, user_id, opname_id, &idem_key).await?;
        Ok((res, tx))
    })
    .await?;

    invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.outlet_id)).await;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Stock opname berhasil diposting dan saldo lot diperbarui",
    )))
}

pub async fn get_waste_analytics(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<WasteAnalyticsQuery>,
) -> AppResult<Json<ApiEnvelope<WasteAnalyticsDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = compute_waste_analytics_in_tx(
                &mut tx,
                ctx.tenant_id,
                q.date_from,
                q.date_to,
                q.outlet_id,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Analitik waste & spoilage berhasil dihitung",
    )))
}
