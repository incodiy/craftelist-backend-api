use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::capex_service::{
    create_capex_in_tx, delete_capex_in_tx, list_capex_in_tx, update_capex_in_tx, CapexAssetDto,
    CreateCapexRequest, UpdateCapexRequest,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListCapexQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
}

/// `GET /api/v1/finance/capex` — List CapEx assets with server-authoritative ROI Payback (`PRD-F-18`).
pub async fn list_capex_assets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListCapexQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CapexAssetDto>>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let outlet_id = q.outlet_id;

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_capex_in_tx(&mut tx, ctx.tenant_id, outlet_id, page, per_page).await?;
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
        "Daftar aset CapEx & ROI Payback",
    )))
}

/// `POST /api/v1/finance/capex` — Register a CapEx asset + optional `CAPEX_OUT` cash entry.
pub async fn create_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateCapexRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CapexAssetDto>>)> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    let idem_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let created =
                create_capex_in_tx(&mut tx, ctx.tenant_id, idem_key.as_deref(), &req).await?;
            Ok((created, tx))
        },
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Aset CapEx berhasil dicatat")),
    ))
}

/// `PATCH /api/v1/finance/capex/{capex_id}` — Update CapEx metadata.
pub async fn update_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
    Json(req): Json<UpdateCapexRequest>,
) -> AppResult<Json<ApiEnvelope<CapexAssetDto>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let updated = update_capex_in_tx(&mut tx, ctx.tenant_id, capex_id, &req).await?;
            Ok((updated, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Aset CapEx berhasil diperbarui")))
}

/// `DELETE /api/v1/finance/capex/{capex_id}` — Soft-delete CapEx asset.
pub async fn delete_capex_asset(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(capex_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            delete_capex_in_tx(&mut tx, ctx.tenant_id, capex_id).await?;
            Ok(((), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Aset CapEx berhasil dihapus",
    )))
}
