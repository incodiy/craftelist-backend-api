use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::transfer_ops_service::{receive_transfer_in_tx, ship_transfer_in_tx};
use crate::services::transfer_service::{
    create_transfer_in_tx, list_transfers_in_tx, CreateTransferRequest, ReceiveTransferRequest,
    StockTransferDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct TransferListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
}

pub async fn list_transfers(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<TransferListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<StockTransferDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                list_transfers_in_tx(&mut tx, ctx.tenant_id, q.outlet_id, page, per_page).await?;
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
        "Daftar mutasi transfer antar-outlet berhasil dimuat",
    )))
}

pub async fn create_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateTransferRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<StockTransferDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = create_transfer_in_tx(&mut tx, ctx.tenant_id, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(
            dto,
            "Draft mutasi transfer lot berhasil dibuat",
        )),
    ))
}

pub async fn ship_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(transfer_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockTransferDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let dto = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let res = ship_transfer_in_tx(&mut tx, tenant_id, user_id, transfer_id, &idem_key).await?;
        Ok((res, tx))
    })
    .await?;

    invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.from_outlet_id)).await;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Lot berhasil dikirim (IN_TRANSIT) dari outlet asal",
    )))
}

pub async fn receive_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(transfer_id): Path<Uuid>,
    Json(req): Json<ReceiveTransferRequest>,
) -> AppResult<Json<ApiEnvelope<StockTransferDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let dto = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let res = receive_transfer_in_tx(&mut tx, tenant_id, user_id, transfer_id, &idem_key, &req)
            .await?;
        Ok((res, tx))
    })
    .await?;

    invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.to_outlet_id)).await;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Transfer lot berhasil diterima (RECEIVED) di outlet tujuan",
    )))
}
