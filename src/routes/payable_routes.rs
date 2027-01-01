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
use crate::services::entitlement_service::assert_module_access;
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::payable_ops_service::{
    enrich_supplier_payment_actors, get_supplier_payment_proof_asset_in_tx,
    record_supplier_payment_in_tx, reverse_supplier_payment_in_tx,
};
use crate::services::payable_service::{
    get_payables_summary_in_tx, list_payables_in_tx, list_supplier_payments_in_tx,
    PayableListFilter, RecordSupplierPaymentRequest, ReversePaymentRequest, SupplierPayableDto,
    SupplierPayablesSummaryDto, SupplierPaymentDto,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_defs::{
    PERM_FIN_MANAGE_PAYABLES, PERM_FIN_REVERSE_LEDGER, PERM_FIN_VIEW_PAYABLES,
};
use crate::services::tenant_rbac_service::{
    ensure_finance_perm_in_tx, ensure_strict_outlet_access_in_tx,
    resolve_strict_outlet_scope_in_tx,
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
    pub aging_bucket: Option<String>,
    pub due_from: Option<NaiveDate>,
    pub due_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct PayablesSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

async fn guard_ap_module(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<()> {
    assert_module_access(
        state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Lite, is_mutation,
    ).await?;
    Ok(())
}

pub async fn get_payables_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PayablesSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<SupplierPayablesSummaryDto>>> {
    guard_ap_module(&state, &ctx, false).await?;
    let dto = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_finance_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_FIN_VIEW_PAYABLES,
                "Anda tidak memiliki izin melihat Utang Supplier ('finance.view_payables')",
            ).await?;
            let (enforce, allowed) = resolve_strict_outlet_scope_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let res = get_payables_summary_in_tx(&mut tx, ctx.tenant_id, enforce, &allowed).await?;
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
    guard_ap_module(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let include_settled = q.include_settled.unwrap_or(false);
    let overdue_only = q.overdue_only.unwrap_or(false);

    let (items, total) = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_finance_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_FIN_VIEW_PAYABLES,
                "Anda tidak memiliki izin melihat Utang Supplier ('finance.view_payables')",
            ).await?;
            let (enforce, allowed) = resolve_strict_outlet_scope_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let res = list_payables_in_tx(
                &mut tx,
                ctx.tenant_id,
                PayableListFilter {
                    enforce_outlet_scope: enforce,
                    allowed_outlets: &allowed,
                    supplier_id: q.supplier_id,
                    search_pat: q.search.as_deref(),
                    overdue_only,
                    include_settled,
                    aging_bucket: q.aging_bucket.as_deref(),
                    due_from: q.due_from,
                    due_to: q.due_to,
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
    guard_ap_module(&state, &ctx, false).await?;
    let mut items = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_finance_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_FIN_VIEW_PAYABLES,
                "Anda tidak memiliki izin melihat riwayat pembayaran supplier",
            ).await?;
            let po: Option<(Uuid,)> = sqlx::query_as(
                "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(purchase_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some((outlet_id,)) = po else {
                return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
            };
            ensure_strict_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, Some(outlet_id),
            ).await?;
            let res = list_supplier_payments_in_tx(&mut tx, ctx.tenant_id, purchase_id).await?;
            Ok((res, tx))
        },
    ).await?;
    enrich_supplier_payment_actors(&state.pg, &mut items).await?;
    Ok(Json(ApiEnvelope::ok(items, "Riwayat pembayaran supplier berhasil dimuat")))
}

pub async fn record_purchase_payment(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(purchase_id): Path<Uuid>,
    Json(req): Json<RecordSupplierPaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<SupplierPaymentDto>>)> {
    guard_ap_module(&state, &ctx, true).await?;
    let idem_key = require_idempotency_key(&headers)?;
    let (mut dto, created) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            PERM_FIN_MANAGE_PAYABLES,
            "Anda tidak memiliki izin membayar hutang supplier ('finance.manage_payables')",
        ).await?;
        let po: Option<(Uuid,)> = sqlx::query_as(
            "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(purchase_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = po else {
            return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, Some(outlet_id),
        ).await?;
        let res = record_supplier_payment_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, purchase_id, &idem_key, &req).await?;
        Ok((res, tx))
    }).await?;
    let mut slice = [dto.clone()];
    enrich_supplier_payment_actors(&state.pg, &mut slice).await?;
    dto.created_by_name = slice[0].created_by_name.clone();
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created {
        "Pembayaran hutang supplier berhasil dicatat"
    } else {
        "Pembayaran hutang supplier sudah tercatat (idempotent)"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}

pub async fn reverse_purchase_payment(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((purchase_id, payment_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ReversePaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<SupplierPaymentDto>>)> {
    guard_ap_module(&state, &ctx, true).await?;
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            PERM_FIN_REVERSE_LEDGER,
            "Pembalikan pembayaran memerlukan izin 'finance.reverse_ledger'",
        ).await?;
        let po: Option<(Uuid,)> = sqlx::query_as(
            "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(purchase_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = po else {
            return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, Some(outlet_id),
        ).await?;
        let res = reverse_supplier_payment_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, purchase_id, payment_id, &req.reason,
        ).await?;
        Ok((res, tx))
    }).await?;
    let mut slice = [dto.clone()];
    enrich_supplier_payment_actors(&state.pg, &mut slice).await?;
    dto.created_by_name = slice[0].created_by_name.clone();
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Pembayaran hutang supplier berhasil dibalik (append-only)"))))
}

pub async fn get_purchase_payment_proof_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((purchase_id, payment_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    guard_ap_module(&state, &ctx, false).await?;
    let (bucket, object_key, asset_id) = with_tenant_tx(
        &state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            ensure_finance_perm_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
                PERM_FIN_VIEW_PAYABLES,
                "Anda tidak memiliki izin mengakses bukti pembayaran supplier",
            ).await?;
            let po: Option<(Uuid,)> = sqlx::query_as(
                "SELECT outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(purchase_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some((outlet_id,)) = po else {
                return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
            };
            ensure_strict_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, Some(outlet_id),
            ).await?;
            let asset = get_supplier_payment_proof_asset_in_tx(&mut tx, ctx.tenant_id, purchase_id, payment_id).await?;
            Ok((asset, tx))
        },
    ).await?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let signed_url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse { asset_id, signed_url, expires_in_seconds: ttl },
        "Signed URL bukti pembayaran berhasil dibuat",
    )))
}
