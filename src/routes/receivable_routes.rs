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
use crate::middleware::rbac::{ROLE_FINANCE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::routes::media::SignedGetResponse;
use crate::services::entitlement_service::assert_module_access;
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_service::ReversePaymentRequest;
use crate::services::receivable_ops_service::{
    check_receivable_invoice_no_in_tx, create_ar_invoice_in_tx, enrich_receivable_detail_actors,
    get_receivable_payment_proof_asset_in_tx, record_receivable_payment_in_tx,
    reverse_receivable_payment_in_tx, write_off_receivable_in_tx, CreateArInvoiceRequest,
    InvoiceNoCheckDto, RecordReceivablePaymentRequest, WriteOffReceivableRequest,
};
use crate::services::receivable_service::{
    get_payables_ar_overview_in_tx, get_receivable_detail_in_tx, get_receivables_summary_in_tx,
    list_receivables_paginated_in_tx, PayablesArOverviewDto, ReceivableDetailDto,
    ReceivableItemDto, ReceivableListFilter, ReceivablePaymentDto, ReceivablesSummaryDto,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_defs::{
    PERM_FIN_MANAGE_RECEIVABLES, PERM_FIN_REVERSE_LEDGER, PERM_FIN_VIEW_PAYABLES,
    PERM_FIN_VIEW_RECEIVABLES,
};
use crate::services::tenant_rbac_service::{
    ensure_finance_perm_in_tx, ensure_strict_outlet_access_in_tx, has_tenant_permission_in_tx,
    resolve_strict_outlet_scope_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ReceivablesListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub search: Option<String>,
    pub overdue_only: Option<bool>,
    pub include_settled: Option<bool>,
    pub aging_bucket: Option<String>,
    pub due_from: Option<NaiveDate>,
    pub due_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct OutletOnlyQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CheckInvoiceNoQuery {
    pub invoice_no: Option<String>,
}

async fn guard_fin_lite(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<serde_json::Value> {
    let ent = assert_module_access(
        state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Lite, is_mutation,
    ).await?;
    Ok(ent.config)
}

async fn guard_fin_b2b_ar(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<()> {
    let cfg = guard_fin_lite(state, ctx, is_mutation).await?;
    if !cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code(
            "B2B_AR_LOCKED",
            "Fitur Piutang B2B (allow_b2b_ar) belum diaktifkan pada paket tenant ini.",
        ));
    }
    Ok(())
}

pub async fn get_payables_ar_overview(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OutletOnlyQuery>,
) -> AppResult<Json<ApiEnvelope<PayablesArOverviewDto>>> {
    let cfg = guard_fin_lite(&state, &ctx, false).await?;
    let ar_flag = cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false);
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let can_ap = ctx.user.is_superadmin || ctx.role == ROLE_OWNER
            || has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_FIN_VIEW_PAYABLES).await?;
        let can_ar = ar_flag && (ctx.user.is_superadmin || ctx.role == ROLE_OWNER
            || has_tenant_permission_in_tx(&mut tx, ctx.tenant_id, &ctx.role, PERM_FIN_VIEW_RECEIVABLES).await?);
        if !can_ap && !can_ar {
            return Err(AppError::Forbidden(
                "Anda tidak memiliki izin melihat halaman Utang & Piutang".to_owned(),
            ));
        }
        let can_kasbon = ctx.user.is_superadmin || matches!(ctx.role.as_str(), ROLE_OWNER | ROLE_FINANCE_ADMIN);
        let (enforce, allowed) = resolve_strict_outlet_scope_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
        ).await?;
        let res = get_payables_ar_overview_in_tx(
            &mut tx, ctx.tenant_id, enforce, &allowed, can_ap, can_ar, can_kasbon,
        ).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan terpadu Utang & Piutang dimuat")))
}

pub async fn get_receivables_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OutletOnlyQuery>,
) -> AppResult<Json<ApiEnvelope<ReceivablesSummaryDto>>> {
    guard_fin_b2b_ar(&state, &ctx, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_RECEIVABLES,
            "Anda tidak memiliki izin melihat Piutang B2B ('finance.view_receivables')",
        ).await?;
        let (enforce, allowed) = resolve_strict_outlet_scope_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
        ).await?;
        let res = get_receivables_summary_in_tx(&mut tx, ctx.tenant_id, enforce, &allowed).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan piutang B2B dimuat")))
}

pub async fn check_invoice_no(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CheckInvoiceNoQuery>,
) -> AppResult<Json<ApiEnvelope<InvoiceNoCheckDto>>> {
    guard_fin_b2b_ar(&state, &ctx, false).await?;
    let raw = q.invoice_no.unwrap_or_default();
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_RECEIVABLES,
            "Anda tidak memiliki izin melihat Piutang B2B",
        ).await?;
        let (today, _) = tenant_local_now_in_tx(&mut tx, ctx.tenant_id).await?;
        let res = check_receivable_invoice_no_in_tx(&mut tx, ctx.tenant_id, &raw, today).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Validasi nomor invoice piutang selesai")))
}

pub async fn list_receivables(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReceivablesListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ReceivableItemDto>>>> {
    guard_fin_b2b_ar(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let (items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_RECEIVABLES,
            "Anda tidak memiliki izin melihat Piutang B2B ('finance.view_receivables')",
        ).await?;
        let (enforce, allowed) = resolve_strict_outlet_scope_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
        ).await?;
        let res = list_receivables_paginated_in_tx(
            &mut tx,
            ctx.tenant_id,
            ReceivableListFilter {
                enforce_outlet_scope: enforce,
                allowed_outlets: &allowed,
                search: q.search.as_deref(),
                overdue_only: q.overdue_only.unwrap_or(false),
                include_settled: q.include_settled.unwrap_or(false),
                aging_bucket: q.aging_bucket.as_deref(),
                due_from: q.due_from,
                due_to: q.due_to,
                page,
                per_page,
            },
        ).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar piutang B2B dimuat",
    )))
}

pub async fn get_receivable_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ReceivableDetailDto>>> {
    guard_fin_b2b_ar(&state, &ctx, false).await?;
    let mut detail = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_RECEIVABLES,
            "Anda tidak memiliki izin melihat detail Piutang B2B",
        ).await?;
        let d = get_receivable_detail_in_tx(&mut tx, ctx.tenant_id, id).await?;
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, d.receivable.outlet_id,
        ).await?;
        Ok((d, tx))
    }).await?;
    enrich_receivable_detail_actors(&state.pg, &mut detail).await?;
    Ok(Json(ApiEnvelope::ok(detail, "Detail piutang B2B dimuat")))
}

pub async fn create_receivable(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateArInvoiceRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_b2b_ar(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_RECEIVABLES,
            "Anda tidak memiliki izin membuat invoice Piutang B2B ('finance.manage_receivables')",
        ).await?;
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, req.outlet_id,
        ).await?;
        let id = create_ar_invoice_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?;
        Ok((id, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Invoice piutang B2B dibuat"))))
}

pub async fn record_receivable_payment(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(req): Json<RecordReceivablePaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ReceivablePaymentDto>>)> {
    guard_fin_b2b_ar(&state, &ctx, true).await?;
    let idem = require_idempotency_key(&headers)?;
    let (dto, created) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_RECEIVABLES,
            "Anda tidak memiliki izin menerima pembayaran Piutang B2B ('finance.manage_receivables')",
        ).await?;
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT outlet_id FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = row else {
            return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        let res = record_receivable_payment_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &idem, &req).await?;
        Ok((res, tx))
    }).await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created { "Pembayaran piutang B2B berhasil dicatat" } else { "Pembayaran sudah tercatat (idempotent)" };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}

pub async fn reverse_receivable_payment(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((id, payment_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ReversePaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ReceivablePaymentDto>>)> {
    guard_fin_b2b_ar(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_REVERSE_LEDGER,
            "Pembalikan pembayaran memerlukan izin 'finance.reverse_ledger'",
        ).await?;
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT outlet_id FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = row else {
            return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        let res = reverse_receivable_payment_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, payment_id, &req.reason).await?;
        Ok((res, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Pembayaran piutang B2B berhasil dibalik"))))
}

pub async fn write_off_receivable(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<WriteOffReceivableRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_b2b_ar(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_REVERSE_LEDGER,
            "Hapus buku piutang memerlukan izin 'finance.reverse_ledger'",
        ).await?;
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT outlet_id FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = row else {
            return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        write_off_receivable_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &req.reason).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Piutang B2B dihapusbukukan (WRITTEN_OFF)")))
}

pub async fn update_receivable(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<crate::services::gl_update_service::UpdateReceivableRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_b2b_ar(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_MANAGE_RECEIVABLES,
            "Anda tidak memiliki izin mengubah Piutang B2B ('finance.manage_receivables')",
        ).await?;
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT outlet_id FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = row else {
            return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        crate::services::gl_update_service::update_receivable_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Piutang B2B diperbarui")))
}

pub async fn get_receivable_payment_proof_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((id, payment_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    guard_fin_b2b_ar(&state, &ctx, false).await?;
    let (bucket, object_key, asset_id) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin, PERM_FIN_VIEW_RECEIVABLES,
            "Anda tidak memiliki izin mengakses bukti pembayaran piutang",
        ).await?;
        let row: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT outlet_id FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((outlet_id,)) = row else {
            return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
        };
        ensure_strict_outlet_access_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, outlet_id,
        ).await?;
        let asset = get_receivable_payment_proof_asset_in_tx(&mut tx, ctx.tenant_id, id, payment_id).await?;
        Ok((asset, tx))
    }).await?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let signed_url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse { asset_id, signed_url, expires_in_seconds: ttl },
        "Signed URL bukti pembayaran piutang berhasil dibuat",
    )))
}
