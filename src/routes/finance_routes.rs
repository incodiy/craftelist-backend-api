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
use crate::middleware::rbac::{require_roles, ROLE_ADMIN_OUTLET, ROLE_FINANCE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::routes::media::SignedGetResponse;
use crate::services::entitlement_service::assert_module_access;
use crate::services::finance_service::{
    compute_pnl_in_tx, create_cash_ledger_entry_in_tx, enrich_cash_actors,
    get_cash_ledger_detail_in_tx, get_cash_ledger_summary_in_tx, list_cash_ledger_in_tx,
    reverse_cash_ledger_entry_in_tx, validate_allocation, CashLedgerEntryDto, CashLedgerFilter,
    CashLedgerScope, CashLedgerSummaryDto, CreateCashLedgerRequest, ProfitAndLossDto,
    ReverseCashLedgerRequest,
};
use crate::services::tenant_rbac_defs::{
    PERM_FIN_MANAGE_LEDGER, PERM_FIN_REVERSE_LEDGER, PERM_FIN_VIEW_LEDGER,
};
use crate::services::tenant_rbac_service::{ensure_finance_perm_in_tx, load_assigned_outlet_ids_in_tx};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CashLedgerQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub allocation: Option<String>,
    pub direction: Option<String>,
    pub entry_kind: Option<String>,
    pub expense_category_id: Option<Uuid>,
    pub outlet_id: Option<Uuid>,
    pub search: Option<String>,
    pub include_reversed: Option<bool>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct PnlQuery {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

fn require_idem_key(headers: &HeaderMap) -> AppResult<String> {
    let val = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::validation("Idempotency-Key", "Header Idempotency-Key wajib diisi")
        })?;
    if val.len() > 120 {
        return Err(AppError::validation(
            "Idempotency-Key",
            "Idempotency-Key maksimal 120 karakter",
        ));
    }
    Ok(val.to_owned())
}

async fn guard_fin_lite(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<()> {
    assert_module_access(
        state,
        ctx.tenant_id,
        ctx.user.user_id,
        "finance",
        ModuleTier::Lite,
        is_mutation,
    )
    .await?;
    Ok(())
}

async fn build_ledger_scope_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &TenantContext,
    requested_outlet_id: Option<Uuid>,
) -> AppResult<CashLedgerScope> {
    let allow_pribadi = ctx.role == ROLE_OWNER;
    if ctx.role == ROLE_OWNER || ctx.role == ROLE_FINANCE_ADMIN {
        return Ok(CashLedgerScope {
            allow_pribadi,
            enforce_outlet_scope: false,
            allowed_outlet_ids: Vec::new(),
        });
    }
    // Fail-closed strict outlet scoping for ADMIN_OUTLET (or any role granted dynamic RBAC).
    let assigned = load_assigned_outlet_ids_in_tx(tx, ctx.tenant_id, ctx.user.user_id).await?;
    if let Some(req_oid) = requested_outlet_id {
        if !assigned.contains(&req_oid) {
            return Err(AppError::Forbidden(
                "Akun Anda tidak memiliki akses ke cabang yang dipilih".to_owned(),
            ));
        }
    }
    Ok(CashLedgerScope {
        allow_pribadi: false,
        enforce_outlet_scope: true,
        allowed_outlet_ids: assigned,
    })
}

fn build_filter(ctx: &TenantContext, q: CashLedgerQuery, scope: CashLedgerScope) -> AppResult<CashLedgerFilter> {
    let effective_alloc = match q.allocation.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let norm = validate_allocation(raw)?;
            if norm == "PRIBADI" && ctx.role != ROLE_OWNER {
                return Err(AppError::Forbidden(
                    "Hanya OWNER yang dapat mengakses arus kas PRIBADI".to_owned(),
                ));
            }
            Some(norm.to_owned())
        }
        _ => if ctx.role != ROLE_OWNER { Some("BISNIS".to_owned()) } else { None },
    };
    Ok(CashLedgerFilter {
        allocation: effective_alloc,
        direction: q.direction.filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_ascii_uppercase()),
        entry_kind: q.entry_kind.filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_ascii_uppercase()),
        expense_category_id: q.expense_category_id,
        outlet_id: q.outlet_id,
        search: q.search.filter(|s| !s.trim().is_empty()),
        include_reversed: q.include_reversed.unwrap_or(true),
        date_from: q.date_from,
        date_to: q.date_to,
        scope,
        page: q.page.unwrap_or(1).max(1),
        per_page: q.per_page.unwrap_or(20).clamp(1, 100),
    })
}

/// `GET /api/v1/finance/cash-ledger`
pub async fn list_cash_ledger(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CashLedgerQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CashLedgerEntryDto>>>> {
    guard_fin_lite(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let ctx_c = ctx.clone();

    let (mut items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_VIEW_LEDGER, "Peran akun tidak memiliki izin melihat buku kas ('finance.view_ledger')").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, q.outlet_id).await?;
        let filter = build_filter(&ctx_c, q, scope)?;
        let res = list_cash_ledger_in_tx(&mut tx, ctx_c.tenant_id, filter).await?;
        Ok((res, tx))
    }).await?;
    enrich_cash_actors(&state.pg, &mut items).await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar buku kas berhasil dimuat",
    )))
}

/// `GET /api/v1/finance/cash-ledger/summary`
pub async fn get_cash_ledger_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CashLedgerQuery>,
) -> AppResult<Json<ApiEnvelope<CashLedgerSummaryDto>>> {
    guard_fin_lite(&state, &ctx, false).await?;
    let ctx_c = ctx.clone();
    let summary = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_VIEW_LEDGER, "Peran akun tidak memiliki izin melihat ringkasan buku kas ('finance.view_ledger')").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, q.outlet_id).await?;
        let filter = build_filter(&ctx_c, q, scope)?;
        let res = get_cash_ledger_summary_in_tx(&mut tx, ctx_c.tenant_id, filter).await?;
        Ok((res, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(summary, "Ringkasan buku kas berhasil dimuat")))
}

/// `GET /api/v1/finance/cash-ledger/{id}`
pub async fn get_cash_ledger_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<CashLedgerEntryDto>>> {
    guard_fin_lite(&state, &ctx, false).await?;
    let ctx_c = ctx.clone();
    let mut entry = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_VIEW_LEDGER, "Peran akun tidak memiliki izin melihat detail buku kas").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, None).await?;
        let res = get_cash_ledger_detail_in_tx(&mut tx, ctx_c.tenant_id, id, &scope).await?;
        Ok((res, tx))
    }).await?;
    enrich_cash_actors(&state.pg, std::slice::from_mut(&mut entry)).await?;
    Ok(Json(ApiEnvelope::ok(entry, "Detail entri buku kas berhasil dimuat")))
}

/// `POST /api/v1/finance/cash-ledger`
pub async fn create_cash_ledger_entry(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateCashLedgerRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CashLedgerEntryDto>>)> {
    guard_fin_lite(&state, &ctx, true).await?;
    let idem_key = require_idem_key(&headers)?;
    let norm_alloc = validate_allocation(&req.allocation)?;
    if norm_alloc == "PRIBADI" && ctx.role != ROLE_OWNER {
        return Err(AppError::Forbidden("Hanya OWNER yang dapat mencatat arus kas PRIBADI".to_owned()));
    }
    let ctx_c = ctx.clone();
    let (mut entry, created) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_MANAGE_LEDGER, "Peran akun tidak memiliki izin mencatat kas ('finance.manage_ledger')").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, req.outlet_id).await?;
        if scope.enforce_outlet_scope && req.outlet_id.is_none() {
            return Err(AppError::validation("outlet_id", "ADMIN_OUTLET wajib memilih cabang penugasan"));
        }
        let res = create_cash_ledger_entry_in_tx(&mut tx, ctx_c.tenant_id, ctx_c.user.user_id, &idem_key, &req).await?;
        Ok((res, tx))
    }).await?;
    enrich_cash_actors(&state.pg, std::slice::from_mut(&mut entry)).await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created { "Entri buku kas berhasil dicatat" } else { "Entri buku kas sudah tercatat (idempotent)" };
    Ok((status, Json(ApiEnvelope::ok(entry, msg))))
}

/// `POST /api/v1/finance/cash-ledger/{id}/reverse`
pub async fn reverse_cash_ledger_entry(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<ReverseCashLedgerRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CashLedgerEntryDto>>)> {
    guard_fin_lite(&state, &ctx, true).await?;
    let idem_key = require_idem_key(&headers)?;
    let ctx_c = ctx.clone();
    let (mut entry, created) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_REVERSE_LEDGER, "Peran akun tidak memiliki izin membalik entri kas ('finance.reverse_ledger')").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, None).await?;
        let res = reverse_cash_ledger_entry_in_tx(&mut tx, ctx_c.tenant_id, ctx_c.user.user_id, id, &idem_key, &req, &scope).await?;
        Ok((res, tx))
    }).await?;
    enrich_cash_actors(&state.pg, std::slice::from_mut(&mut entry)).await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created { "Entri pembalik kas berhasil dicatat" } else { "Entri pembalik kas sudah tercatat (idempotent)" };
    Ok((status, Json(ApiEnvelope::ok(entry, msg))))
}

/// `GET /api/v1/finance/cash-ledger/{id}/proof-url`
pub async fn get_cash_ledger_proof_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    guard_fin_lite(&state, &ctx, false).await?;
    let ctx_c = ctx.clone();
    let (asset_id, bucket, object_key) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx_c.tenant_id, &ctx_c.role, ctx_c.user.is_superadmin, PERM_FIN_VIEW_LEDGER, "Peran akun tidak memiliki izin melihat bukti kas").await?;
        let scope = build_ledger_scope_in_tx(&mut tx, &ctx_c, None).await?;
        let entry = get_cash_ledger_detail_in_tx(&mut tx, ctx_c.tenant_id, id, &scope).await?;
        let Some(aid) = entry.proof_asset_id else {
            return Err(AppError::NotFound("Entri ini tidak memiliki lampiran bukti struk".to_owned()));
        };
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT storage_bucket, object_key FROM private_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(aid).bind(ctx_c.tenant_id).fetch_optional(&mut *tx).await?;
        let Some((b, k)) = row else {
            return Err(AppError::NotFound("Berkas bukti struk tidak ditemukan".to_owned()));
        };
        Ok(((aid, b, k), tx))
    }).await?;
    let ttl = state.s3.signed_url_ttl_seconds.min(300);
    let signed_url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse { asset_id, signed_url, expires_in_seconds: ttl },
        "Signed URL bukti struk kas berhasil dibuat",
    )))
}

/// `GET /api/v1/finance/pnl` — Strictly `OWNER` only (`ADR-016`, `PRD-F-13`).
pub async fn get_pnl(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PnlQuery>,
) -> AppResult<Json<ApiEnvelope<ProfitAndLossDto>>> {
    guard_fin_lite(&state, &ctx, false).await?;
    require_roles(&ctx.role, &[ROLE_OWNER])?;
    let report = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = compute_pnl_in_tx(&mut tx, ctx.tenant_id, q.date_from, q.date_to, q.outlet_id).await?;
        Ok((res, tx))
    }).await?;
    let _ = ROLE_ADMIN_OUTLET;
    Ok(Json(ApiEnvelope::ok(report, "Laporan Laba Rugi berhasil dihitung")))
}
