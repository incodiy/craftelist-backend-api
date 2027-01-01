use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::payable_service::{
    get_payables_summary_in_tx, list_payables_in_tx, list_supplier_payments_in_tx,
    record_supplier_payment_in_tx, PayableListFilter, RecordSupplierPaymentRequest,
    SupplierPayableDto, SupplierPayablesSummaryDto, SupplierPaymentDto,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::{
    ensure_outlet_access_in_tx, resolve_allowed_outlet_ids_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct PayablesListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub supplier_id: Option<Uuid>,
    pub search: Option<String>,
    pub overdue_only: Option<bool>,
    pub include_settled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct PayablesSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

pub async fn get_payables_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PayablesSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<SupplierPayablesSummaryDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let res = get_payables_summary_in_tx(&mut tx, ctx.tenant_id, &allowed).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan hutang supplier")))
}

pub async fn list_payables(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PayablesListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<SupplierPayableDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let include_settled = q.include_settled.unwrap_or(false);
    let overdue_only = q.overdue_only.unwrap_or(false);
    let search_pat = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("%{s}%"));

    let (items, total) = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let res = list_payables_in_tx(
                &mut tx,
                ctx.tenant_id,
                PayableListFilter {
                    allowed_outlets: &allowed,
                    supplier_id: q.supplier_id,
                    search_pat: search_pat.as_deref(),
                    overdue_only,
                    include_settled,
                    page,
                    per_page,
                },
            ).await?;
            Ok((res, tx))
        },
    ).await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar hutang supplier berhasil dimuat",
    )))
}

pub async fn list_purchase_payments(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(purchase_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<SupplierPaymentDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let items = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let po: Option<(Uuid,)> = sqlx::query_as(
                "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(purchase_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some((outlet_id,)) = po else {
                return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
            };
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
            ).await?;
            let res = list_supplier_payments_in_tx(&mut tx, ctx.tenant_id, purchase_id).await?;
            Ok((res, tx))
        },
    ).await?;

    Ok(Json(ApiEnvelope::ok(items, "Riwayat pembayaran supplier berhasil dimuat")))
}

pub async fn record_purchase_payment(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(purchase_id): Path<Uuid>,
    Json(req): Json<RecordSupplierPaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<SupplierPaymentDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_ADMIN, ROLE_FINANCE_ADMIN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let (dto, created) = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let po: Option<(Uuid,)> = sqlx::query_as(
            "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(purchase_id).bind(tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = po else {
            return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
        };
        ensure_outlet_access_in_tx(
            &mut tx, tenant_id, user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        let res = record_supplier_payment_in_tx(&mut tx, tenant_id, user_id, purchase_id, &idem_key, &req).await?;
        Ok((res, tx))
    }).await?;

    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created {
        "Pembayaran hutang supplier berhasil dicatat"
    } else {
        "Pembayaran hutang supplier sudah tercatat (idempotent)"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}
