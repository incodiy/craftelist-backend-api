use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{
    require_roles, ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_KITCHEN, ROLE_OWNER,
};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::tenant_rbac_service::{
    can_view_inventory_costs_in_tx, ensure_inventory_perm_in_tx, ensure_outlet_access_in_tx,
    resolve_allowed_outlet_ids_in_tx, PERM_INV_MANAGE_TRANSFER,
};
use crate::services::transfer_ops_service::{
    cancel_transfer_in_tx, receive_transfer_in_tx, ship_transfer_in_tx,
};
use crate::services::transfer_service::{
    create_transfer_in_tx, get_transfer_summary_in_tx, list_transfers_in_tx, load_transfer_in_tx,
    update_transfer_in_tx, CreateTransferRequest, ReceiveTransferRequest, StockTransferDto,
    StockTransferSummaryDto, TransferListFilter, UpdateTransferRequest,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct TransferListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub status: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TransferSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

pub async fn get_transfers_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<TransferSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<StockTransferSummaryDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let dto = get_transfer_summary_in_tx(&mut tx, ctx.tenant_id, &allowed, cost_visible).await?;
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan transfer antar-outlet")))
}

pub async fn list_transfers(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<TransferListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<StockTransferDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let status = q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_ascii_uppercase());
    let search_pat = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("%{s}%"));

    let (items, total) = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let res = list_transfers_in_tx(
                &mut tx,
                ctx.tenant_id,
                TransferListFilter {
                    allowed_outlets: &allowed,
                    status: status.as_deref(),
                    search_pat: search_pat.as_deref(),
                    page,
                    per_page,
                },
                cost_visible,
            ).await?;
            Ok((res, tx))
        },
    ).await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar mutasi transfer antar-outlet berhasil dimuat",
    )))
}

pub async fn get_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(transfer_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockTransferDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let dto = load_transfer_in_tx(&mut tx, ctx.tenant_id, transfer_id, cost_visible).await?;
            let from_ok = ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, dto.from_outlet_id,
            ).await;
            if from_ok.is_err() {
                ensure_outlet_access_in_tx(
                    &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, dto.to_outlet_id,
                ).await?;
            }
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail transfer antar-outlet")))
}

pub async fn create_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateTransferRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<StockTransferDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_inventory_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_INV_MANAGE_TRANSFER,
                "Peran akun tidak memiliki izin membuat transfer antar-outlet ('inventory.manage_transfer').",
            ).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, req.from_outlet_id,
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let res = create_transfer_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req, cost_visible).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Draft mutasi transfer lot berhasil dibuat"))))
}

pub async fn update_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(transfer_id): Path<Uuid>,
    Json(req): Json<UpdateTransferRequest>,
) -> AppResult<Json<ApiEnvelope<StockTransferDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_inventory_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_INV_MANAGE_TRANSFER,
                "Peran akun tidak memiliki izin mengubah transfer antar-outlet ('inventory.manage_transfer').",
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let existing = load_transfer_in_tx(&mut tx, ctx.tenant_id, transfer_id, cost_visible).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, existing.from_outlet_id,
            ).await?;
            let dto = update_transfer_in_tx(&mut tx, ctx.tenant_id, transfer_id, &req, cost_visible).await?;
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Draft mutasi transfer lot berhasil diperbarui")))
}

pub async fn cancel_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(transfer_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockTransferDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem_key = headers
        .get("idempotency-key")
        .or_else(|| headers.get("Idempotency-Key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| s.len() >= 8)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("trf-cancel-{transfer_id}"));
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let dto = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        ensure_inventory_perm_in_tx(
            &mut tx, tenant_id, &ctx.role, ctx.user.is_superadmin,
            PERM_INV_MANAGE_TRANSFER,
            "Peran akun tidak memiliki izin membatalkan transfer antar-outlet ('inventory.manage_transfer').",
        ).await?;
        let cost_visible = can_view_inventory_costs_in_tx(
            &mut tx, tenant_id, &ctx.role, ctx.user.is_superadmin,
        ).await?;
        let existing = load_transfer_in_tx(&mut tx, tenant_id, transfer_id, cost_visible).await?;
        ensure_outlet_access_in_tx(
            &mut tx, tenant_id, user_id, &ctx.role, ctx.user.is_superadmin, existing.from_outlet_id,
        ).await?;
        let dto = cancel_transfer_in_tx(&mut tx, tenant_id, user_id, transfer_id, &idem_key, cost_visible).await?;
        Ok((dto, tx))
    }).await?;

    invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.from_outlet_id)).await;
    Ok(Json(ApiEnvelope::ok(dto, "Transfer lot berhasil dibatalkan")))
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

    let (dto, replayed) = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let cost_visible = can_view_inventory_costs_in_tx(
            &mut tx, tenant_id, &ctx.role, ctx.user.is_superadmin,
        ).await?;
        let existing = load_transfer_in_tx(&mut tx, tenant_id, transfer_id, cost_visible).await?;
        ensure_outlet_access_in_tx(
            &mut tx, tenant_id, user_id, &ctx.role, ctx.user.is_superadmin, existing.from_outlet_id,
        ).await?;
        let res = ship_transfer_in_tx(&mut tx, tenant_id, user_id, transfer_id, &idem_key, cost_visible).await?;
        Ok((res, tx))
    }).await?;

    if !replayed {
        invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.from_outlet_id)).await;
    }
    let msg = if replayed {
        "Transfer lot sudah dikirim sebelumnya (idempotent)"
    } else {
        "Lot berhasil dikirim (IN_TRANSIT) dari outlet asal"
    };
    Ok(Json(ApiEnvelope::ok(dto, msg)))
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

    let (dto, replayed) = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let cost_visible = can_view_inventory_costs_in_tx(
            &mut tx, tenant_id, &ctx.role, ctx.user.is_superadmin,
        ).await?;
        let existing = load_transfer_in_tx(&mut tx, tenant_id, transfer_id, cost_visible).await?;
        ensure_outlet_access_in_tx(
            &mut tx, tenant_id, user_id, &ctx.role, ctx.user.is_superadmin, existing.to_outlet_id,
        ).await?;
        let res = receive_transfer_in_tx(&mut tx, tenant_id, user_id, transfer_id, &idem_key, &req, cost_visible).await?;
        Ok((res, tx))
    }).await?;

    if !replayed {
        invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.to_outlet_id)).await;
    }
    let msg = if replayed {
        "Transfer lot sudah diterima sebelumnya (idempotent)"
    } else {
        "Transfer lot berhasil diterima (RECEIVED) di outlet tujuan"
    };
    Ok(Json(ApiEnvelope::ok(dto, msg)))
}
