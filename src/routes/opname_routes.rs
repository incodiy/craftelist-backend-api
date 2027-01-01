use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::NaiveDate;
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
use crate::services::opname_service::{
    cancel_opname_in_tx, create_opname_in_tx, get_opname_summary_in_tx, list_opnames_in_tx,
    load_opname_in_tx, post_opname_in_tx, update_opname_in_tx, CreateOpnameRequest,
    OpnameListFilter, PostOpnameRequest, StockOpnameDto, StockOpnameSummaryDto,
    UpdateOpnameRequest,
};
use crate::services::tenant_rbac_service::{
    can_view_inventory_costs_in_tx, ensure_inventory_perm_in_tx, ensure_outlet_access_in_tx,
    resolve_allowed_outlet_ids_in_tx, PERM_INV_MANAGE_OPNAME,
};
use crate::services::waste_analytics_service::{compute_waste_analytics_in_tx, WasteAnalyticsDto};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct OpnameListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub warehouse_id: Option<Uuid>,
    pub status: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OpnameSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct WasteAnalyticsQuery {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

pub async fn get_opnames_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OpnameSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<StockOpnameSummaryDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let res = get_opname_summary_in_tx(&mut tx, ctx.tenant_id, &allowed).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan sesi stock opname")))
}

pub async fn list_opnames(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OpnameListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<StockOpnameDto>>>> {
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
            let res = list_opnames_in_tx(
                &mut tx,
                ctx.tenant_id,
                OpnameListFilter {
                    allowed_outlets: &allowed,
                    warehouse_id: q.warehouse_id,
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
        "Daftar sesi stock opname berhasil dimuat",
    )))
}

pub async fn get_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(opname_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockOpnameDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let dto = load_opname_in_tx(&mut tx, ctx.tenant_id, opname_id, cost_visible).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, dto.outlet_id,
            ).await?;
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail sesi stock opname")))
}

pub async fn create_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOpnameRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<StockOpnameDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_inventory_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_INV_MANAGE_OPNAME,
                "Peran akun tidak memiliki izin mengelola draf opname ('inventory.manage_opname').",
            ).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, req.outlet_id,
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let res = create_opname_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req, cost_visible).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Draft stock opname berhasil dibuat"))))
}

pub async fn update_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(opname_id): Path<Uuid>,
    Json(req): Json<UpdateOpnameRequest>,
) -> AppResult<Json<ApiEnvelope<StockOpnameDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_inventory_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_INV_MANAGE_OPNAME,
                "Peran akun tidak memiliki izin mengubah draf opname ('inventory.manage_opname').",
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let existing = load_opname_in_tx(&mut tx, ctx.tenant_id, opname_id, cost_visible).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, existing.outlet_id,
            ).await?;
            let dto = update_opname_in_tx(&mut tx, ctx.tenant_id, opname_id, &req, cost_visible).await?;
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Draft stock opname berhasil diperbarui")))
}

pub async fn cancel_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(opname_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<StockOpnameDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_inventory_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_INV_MANAGE_OPNAME,
                "Peran akun tidak memiliki izin membatalkan draf opname ('inventory.manage_opname').",
            ).await?;
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let existing = load_opname_in_tx(&mut tx, ctx.tenant_id, opname_id, cost_visible).await?;
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, existing.outlet_id,
            ).await?;
            let dto = cancel_opname_in_tx(&mut tx, ctx.tenant_id, opname_id, cost_visible).await?;
            Ok((dto, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Draft stock opname berhasil dibatalkan")))
}

pub async fn post_opname(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(opname_id): Path<Uuid>,
    body: Option<Json<PostOpnameRequest>>,
) -> AppResult<Json<ApiEnvelope<StockOpnameDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let accept_drift = body.map(|b| b.accept_drift).unwrap_or(false);
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let (dto, replayed) = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let cost_visible = can_view_inventory_costs_in_tx(
            &mut tx, tenant_id, &ctx.role, ctx.user.is_superadmin,
        ).await?;
        let existing = load_opname_in_tx(&mut tx, tenant_id, opname_id, cost_visible).await?;
        ensure_outlet_access_in_tx(
            &mut tx, tenant_id, user_id, &ctx.role, ctx.user.is_superadmin, existing.outlet_id,
        ).await?;
        let res = post_opname_in_tx(&mut tx, tenant_id, user_id, opname_id, &idem_key, accept_drift, cost_visible).await?;
        Ok((res, tx))
    }).await?;

    if !replayed {
        invalidate_alerts_cache(&state.redis, tenant_id, Some(dto.outlet_id)).await;
    }
    let msg = if replayed {
        "Stock opname sudah diposting sebelumnya (idempotent)"
    } else {
        "Stock opname berhasil diposting dan saldo lot diperbarui"
    };
    Ok(Json(ApiEnvelope::ok(dto, msg)))
}

pub async fn get_waste_analytics(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<WasteAnalyticsQuery>,
) -> AppResult<Json<ApiEnvelope<WasteAnalyticsDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let scoped_oid = q.outlet_id.or_else(|| (allowed.len() == 1).then(|| allowed[0]));
            let res = compute_waste_analytics_in_tx(
                &mut tx, ctx.tenant_id, q.date_from, q.date_to, scoped_oid,
            ).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Analitik waste & spoilage berhasil dihitung")))
}
