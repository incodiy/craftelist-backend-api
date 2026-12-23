use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{DateTime, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec};
use crate::AppState;

type ShiftRow = (
    Uuid,
    Uuid,
    Uuid,
    Option<String>,
    DateTime<Utc>,
    Decimal,
    Option<DateTime<Utc>>,
    Option<Decimal>,
    Option<Decimal>,
    Option<Decimal>,
    Option<String>,
    String,
);

#[derive(Debug, Deserialize)]
pub struct ListShiftsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub outlet_id: Option<Uuid>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OpenShiftRequest {
    pub client_id: Option<Uuid>,
    pub outlet_id: Uuid,
    pub device_id: Option<String>,
    pub opening_cash: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CloseShiftRequest {
    pub actual_counted_cash: String,
    pub variance_reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CashierShiftDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub cashier_user_id: Uuid,
    pub device_id: Option<String>,
    pub opened_at: DateTime<Utc>,
    pub opening_cash: String,
    pub closed_at: Option<DateTime<Utc>>,
    pub expected_cash: Option<String>,
    pub actual_counted_cash: Option<String>,
    pub cash_variance: Option<String>,
    pub variance_reason: Option<String>,
    pub status: String,
}

fn map_shift(r: ShiftRow) -> CashierShiftDto {
    CashierShiftDto {
        id: r.0,
        outlet_id: r.1,
        cashier_user_id: r.2,
        device_id: r.3,
        opened_at: r.4,
        opening_cash: round_scale4(r.5).to_string(),
        closed_at: r.6,
        expected_cash: r.7.map(|v| round_scale4(v).to_string()),
        actual_counted_cash: r.8.map(|v| round_scale4(v).to_string()),
        cash_variance: r.9.map(|v| round_scale4(v).to_string()),
        variance_reason: r.10,
        status: r.11,
    }
}

pub async fn list_shifts(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<ListShiftsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CashierShiftDto>>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let outlet_id = q.outlet_id;
    let status = q.status.map(|s| s.trim().to_ascii_uppercase());

    let (rows, total) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM cashier_shifts \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::text IS NULL OR status::text=$3)",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(&status)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let list: Vec<ShiftRow> = sqlx::query_as(
                "SELECT id, outlet_id, cashier_user_id, device_id, opened_at, opening_cash, \
                    closed_at, expected_cash, actual_counted_cash, cash_variance, \
                    variance_reason, status::text \
             FROM cashier_shifts \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::text IS NULL OR status::text=$3) \
             ORDER BY opened_at DESC \
             LIMIT $4 OFFSET $5",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(&status)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok(((list, total.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_shift).collect(),
        page_meta(page, per_page, total),
        "Daftar shift kasir",
    )))
}

pub async fn open_shift(
    State(st): State<AppState>,
    t: TenantContext,
    headers: HeaderMap,
    Json(req): Json<OpenShiftRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CashierShiftDto>>)> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let _idem = require_idempotency_key(&headers)?;
    let opening_cash = round_scale4(parse_non_neg_dec("opening_cash", &req.opening_cash)?);
    let shift_id = req.client_id.unwrap_or_else(Uuid::now_v7);
    let device_id = req
        .device_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let row = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(req.outlet_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if outlet_ok.is_none() {
                return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
            }

            let open_exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM cashier_shifts \
             WHERE tenant_id=$1 AND outlet_id=$2 AND cashier_user_id=$3 AND status='OPEN'",
            )
            .bind(t.tenant_id)
            .bind(req.outlet_id)
            .bind(t.user.user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if open_exists.is_some() {
                return Err(AppError::Conflict(
                    "Shift kasir masih berstatus OPEN untuk kasir dan outlet ini".to_owned(),
                ));
            }

            let inserted: ShiftRow = sqlx::query_as(
                "INSERT INTO cashier_shifts \
                (id, tenant_id, outlet_id, cashier_user_id, device_id, opened_at, \
                 opening_cash, status) \
             VALUES ($1,$2,$3,$4,$5,NOW(),$6,'OPEN'::cashier_shift_status) \
             RETURNING id, outlet_id, cashier_user_id, device_id, opened_at, opening_cash, \
                       closed_at, expected_cash, actual_counted_cash, cash_variance, \
                       variance_reason, status::text",
            )
            .bind(shift_id)
            .bind(t.tenant_id)
            .bind(req.outlet_id)
            .bind(t.user.user_id)
            .bind(&device_id)
            .bind(opening_cash)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok((inserted, tx))
        },
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_shift(row), "Shift kasir dibuka")),
    ))
}

/// Closes an OPEN shift, computing server-authoritative `expected_cash` and enforcing `SP-08`.
pub async fn close_shift(
    State(st): State<AppState>,
    t: TenantContext,
    Path(shift_id): Path<Uuid>,
    Json(req): Json<CloseShiftRequest>,
) -> AppResult<Json<ApiEnvelope<CashierShiftDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let actual_cash = round_scale4(parse_non_neg_dec(
        "actual_counted_cash",
        &req.actual_counted_cash,
    )?);
    let reason = req
        .variance_reason
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let row = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let locked: Option<(Decimal, String, Uuid)> = sqlx::query_as(
            "SELECT opening_cash, status::text, cashier_user_id \
             FROM cashier_shifts \
             WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(shift_id)
        .bind(t.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((opening_cash, status, cashier_uid)) = locked else {
            return Err(AppError::NotFound("Shift kasir tidak ditemukan".to_owned()));
        };
        if status != "OPEN" {
            return Err(AppError::Conflict(
                "Shift kasir sudah berstatus CLOSED".to_owned(),
            ));
        }
        if t.role == ROLE_CASHIER && cashier_uid != t.user.user_id {
            return Err(AppError::Forbidden(
                "Kasir hanya dapat menutup shift miliknya sendiri".to_owned(),
            ));
        }

        let (cash_in,): (Decimal,) = sqlx::query_as(
            "SELECT COALESCE(SUM(op.amount), 0) \
             FROM order_payments op \
             JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
             JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
             WHERE op.tenant_id=$1 AND o.cashier_shift_id=$2 \
               AND o.status <> 'VOIDED'::order_status \
               AND pm.channel_type='CASH'::payment_channel_type \
               AND op.payment_kind IN ('FULL','DEPOSIT_DP','BALANCE_SETTLEMENT') \
               AND op.verification_status IN ('AUTO_VERIFIED','VERIFIED')",
        )
        .bind(t.tenant_id)
        .bind(shift_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let (cash_refund_out,): (Decimal,) = sqlx::query_as(
            "SELECT COALESCE(SUM(op.amount), 0) \
             FROM order_payments op \
             JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
             JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
             WHERE op.tenant_id=$1 AND o.cashier_shift_id=$2 \
               AND pm.channel_type='CASH'::payment_channel_type \
               AND op.payment_kind = 'REFUND'",
        )
        .bind(t.tenant_id)
        .bind(shift_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let expected_cash = round_scale4(opening_cash + cash_in - cash_refund_out);
        let variance = round_scale4(actual_cash - expected_cash);

        // SP-08: Non-zero variance requires an explicit reason before locking the shift.
        if variance != Decimal::ZERO && reason.is_none() {
            return Err(AppError::validation(
                "variance_reason",
                "Selisih uang fisik (variance != 0) wajib disertai alasan (SP-08)",
            ));
        }

        let updated: ShiftRow = sqlx::query_as(
            "UPDATE cashier_shifts \
             SET closed_at=NOW(), expected_cash=$3, actual_counted_cash=$4, \
                 cash_variance=$5, variance_reason=$6, status='CLOSED'::cashier_shift_status, \
                 updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2 \
             RETURNING id, outlet_id, cashier_user_id, device_id, opened_at, opening_cash, \
                       closed_at, expected_cash, actual_counted_cash, cash_variance, \
                       variance_reason, status::text",
        )
        .bind(shift_id)
        .bind(t.tenant_id)
        .bind(expected_cash)
        .bind(actual_cash)
        .bind(variance)
        .bind(&reason)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        Ok((updated, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(map_shift(row), "Shift kasir ditutup")))
}
