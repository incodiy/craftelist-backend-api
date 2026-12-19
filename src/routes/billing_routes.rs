use axum::extract::State;
use axum::Json;
use rust_decimal::Decimal;
use serde::Serialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::billing_service::{
    resolve_checkout_amount, validate_idempotency_key, BillingCheckoutDto, BillingCheckoutRequest,
};
use crate::AppState;

#[derive(Debug, Serialize)]
pub struct SubscriptionDetailDto {
    pub subscription_id: Uuid,
    pub plan_code: String,
    pub plan_name: String,
    pub billing_mode: String,
    pub status: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub active_outlets: i64,
    pub active_users: i64,
}

type SubDetailRow = (Uuid, String, String, String, String, i32, i32);

pub async fn get_subscription(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<SubscriptionDetailDto>>> {
    let (row, active_outlets, active_users): (Option<SubDetailRow>, i64, i64) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT ts.id, sp.code, sp.name, ts.billing_mode::text, ts.status::text, sp.max_outlets, sp.max_users \
                 FROM tenant_subscriptions ts \
                 JOIN subscription_plans sp ON sp.id = ts.plan_id \
                 WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
                 ORDER BY ts.created_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let outlets: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let users: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            Ok(((r, outlets.0, users.0), tx))
        },
    )
    .await?;

    let r = row.ok_or_else(|| AppError::NotFound("Langganan tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        SubscriptionDetailDto {
            subscription_id: r.0,
            plan_code: r.1,
            plan_name: r.2,
            billing_mode: r.3,
            status: r.4,
            max_outlets: r.5,
            max_users: r.6,
            active_outlets,
            active_users,
        },
        "Detail langganan tenant",
    )))
}

pub async fn checkout_subscription(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<BillingCheckoutRequest>,
) -> AppResult<Json<ApiEnvelope<BillingCheckoutDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    validate_idempotency_key(&req.idempotency_key)?;
    let invoice_id = Uuid::now_v7();
    let invoice_no = format!("INV-{}", Uuid::now_v7().simple());
    let idem = req.idempotency_key.trim().to_owned();
    let idem_ret = idem.clone();

    let amount: Decimal = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let plan: Option<(Decimal, Decimal)> = sqlx::query_as(
                "SELECT monthly_price, annual_price FROM subscription_plans \
                 WHERE id = $1 AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(req.plan_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (monthly, annual) =
                plan.ok_or_else(|| AppError::NotFound("Paket langganan tidak ditemukan".to_owned()))?;
            let amount = resolve_checkout_amount(&req.billing_cycle, monthly, annual)?;
            let sub: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM tenant_subscriptions WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let sub_id =
                sub.ok_or_else(|| AppError::NotFound("Langganan tenant tidak ditemukan".to_owned()))?;
            sqlx::query(
                "INSERT INTO subscription_invoices (id, tenant_id, subscription_id, invoice_no, amount, currency, status, idempotency_key) \
                 VALUES ($1, $2, $3, $4, $5, 'IDR', 'PENDING', $6)",
            )
            .bind(invoice_id)
            .bind(ctx.tenant_id)
            .bind(sub_id.0)
            .bind(&invoice_no)
            .bind(amount)
            .bind(&idem)
            .execute(&mut *tx)
            .await?;
            Ok((amount, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        BillingCheckoutDto {
            invoice_id,
            amount: amount.to_string(),
            currency: "IDR".to_owned(),
            status: "PENDING".to_owned(),
            idempotency_key: idem_ret,
        },
        "Invoice langganan dibuat",
    )))
}
