use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::NaiveDate;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::finance_service::{
    compute_pnl_in_tx, create_cash_ledger_entry_in_tx, list_cash_ledger_in_tx, validate_allocation,
    CashLedgerEntryDto, CashLedgerFilter, CreateCashLedgerRequest, ProfitAndLossDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CashLedgerQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub allocation: Option<String>,
    pub direction: Option<String>,
    pub entry_kind: Option<String>,
    pub outlet_id: Option<Uuid>,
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

/// `GET /api/v1/finance/cash-ledger`
/// - `OWNER`: full access (`BISNIS` + `PRIBADI`).
/// - `ADMIN_OUTLET`: scoped to `BISNIS` only; explicit request for `PRIBADI` returns `403`.
pub async fn list_cash_ledger(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CashLedgerQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CashLedgerEntryDto>>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);

    let effective_alloc = match q.allocation.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let norm = validate_allocation(raw)?;
            if norm == "PRIBADI" && ctx.role != "OWNER" {
                return Err(AppError::Forbidden(
                    "Hanya OWNER yang dapat mengakses arus kas PRIBADI".to_owned(),
                ));
            }
            Some(norm.to_owned())
        }
        _ => {
            if ctx.role != "OWNER" {
                Some("BISNIS".to_owned())
            } else {
                None
            }
        }
    };

    let filter = CashLedgerFilter {
        allocation: effective_alloc,
        direction: q
            .direction
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase()),
        entry_kind: q
            .entry_kind
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase()),
        outlet_id: q.outlet_id,
        date_from: q.date_from,
        date_to: q.date_to,
        page,
        per_page,
    };

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_cash_ledger_in_tx(&mut tx, ctx.tenant_id, filter).await?;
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
        "Daftar buku kas berhasil dimuat",
    )))
}

/// `POST /api/v1/finance/cash-ledger`
/// Requires explicit `allocation` (`BISNIS` or `PRIBADI`, `SP-07`) and `Idempotency-Key`.
pub async fn create_cash_ledger_entry(
    State(state): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateCashLedgerRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CashLedgerEntryDto>>)> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "FINANCE_ADMIN"])?;
    let idem_key = require_idem_key(&headers)?;
    let norm_alloc = validate_allocation(&req.allocation)?;

    if norm_alloc == "PRIBADI" && ctx.role != "OWNER" {
        return Err(AppError::Forbidden(
            "Hanya OWNER yang dapat mencatat arus kas PRIBADI".to_owned(),
        ));
    }

    let (entry, created) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                create_cash_ledger_entry_in_tx(&mut tx, ctx.tenant_id, &idem_key, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let msg = if created {
        "Entri buku kas berhasil dicatat"
    } else {
        "Entri buku kas sudah tercatat (idempotent)"
    };
    Ok((status, Json(ApiEnvelope::ok(entry, msg))))
}

/// `GET /api/v1/finance/pnl` — Strictly `OWNER` only (`ADR-016`, `PRD-F-13`).
pub async fn get_pnl(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<PnlQuery>,
) -> AppResult<Json<ApiEnvelope<ProfitAndLossDto>>> {
    require_roles(&ctx.role, &["OWNER"])?;
    let report = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                compute_pnl_in_tx(&mut tx, ctx.tenant_id, q.date_from, q.date_to, q.outlet_id)
                    .await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        report,
        "Laporan Laba Rugi berhasil dihitung",
    )))
}
