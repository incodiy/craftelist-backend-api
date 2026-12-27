use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::payable_service::{
    list_payables_in_tx, list_supplier_payments_in_tx, record_supplier_payment_in_tx,
    RecordSupplierPaymentRequest, SupplierPayableDto, SupplierPaymentDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct PayablesListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub include_settled: Option<bool>,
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

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_payables_in_tx(
                &mut tx,
                ctx.tenant_id,
                q.outlet_id,
                include_settled,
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
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_supplier_payments_in_tx(&mut tx, ctx.tenant_id, purchase_id).await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        items,
        "Riwayat pembayaran supplier berhasil dimuat",
    )))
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
        let res =
            record_supplier_payment_in_tx(&mut tx, tenant_id, purchase_id, &idem_key, &req).await?;
        Ok((res, tx))
    })
    .await?;

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let msg = if created {
        "Pembayaran hutang supplier berhasil dicatat"
    } else {
        "Pembayaran hutang supplier sudah tercatat (idempotent)"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}
