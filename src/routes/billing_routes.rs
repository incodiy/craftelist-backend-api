use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::billing_service::{
    insert_billing_audit, map_billing_db_err, resolve_checkout_amount,
    validate_checkout_amount_positive, validate_idempotency_key, BillingCheckoutDto,
    BillingCheckoutRequest, BillingPlanDto, SubscriptionDetailDto, SubscriptionInvoiceDto,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::AppState;

#[derive(sqlx::FromRow)]
struct SubDetailRow {
    subscription_id: Uuid,
    plan_id: Uuid,
    plan_code: String,
    plan_name: String,
    billing_mode: String,
    billing_cycle: String,
    status: String,
    max_outlets: i32,
    max_users: i32,
    max_monthly_transactions: i32,
    monthly_price: Decimal,
    annual_price: Decimal,
    white_label_enabled: bool,
    current_period_start: DateTime<Utc>,
    current_period_end: Option<DateTime<Utc>>,
    grace_until: Option<DateTime<Utc>>,
    override_reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct InvoiceRow {
    id: Uuid,
    invoice_no: String,
    plan_id: Option<Uuid>,
    plan_code: Option<String>,
    plan_name: Option<String>,
    billing_cycle: String,
    amount: Decimal,
    currency: String,
    status: String,
    provider: Option<String>,
    provider_ref: Option<String>,
    idempotency_key: String,
    paid_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct PlanRow {
    id: Uuid,
    code: String,
    name: String,
    max_outlets: i32,
    max_users: i32,
    max_monthly_transactions: i32,
    monthly_price: Decimal,
    annual_price: Decimal,
    white_label_enabled: bool,
    is_active: bool,
}

pub async fn get_subscription(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<SubscriptionDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tenant_id = ctx.tenant_id;
    let (row, active_outlets, active_users): (Option<SubDetailRow>, i64, i64) = with_tenant_tx(
        &state.pg,
        tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r: Option<SubDetailRow> = sqlx::query_as(
                "SELECT ts.id AS subscription_id, sp.id AS plan_id, sp.code AS plan_code, \
                   sp.name AS plan_name, ts.billing_mode::text AS billing_mode, \
                   ts.billing_cycle::text AS billing_cycle, ts.status::text AS status, \
                   sp.max_outlets, sp.max_users, sp.max_monthly_transactions, \
                   sp.monthly_price, sp.annual_price, sp.white_label_enabled, \
                   ts.current_period_start, ts.current_period_end, ts.grace_until, \
                   ts.override_reason \
                 FROM tenant_subscriptions ts \
                 JOIN subscription_plans sp ON sp.id = ts.plan_id \
                 WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
                 ORDER BY ts.created_at DESC LIMIT 1",
            )
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
            let outlets: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
            let users: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships \
                 WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
            Ok(((r, outlets.0, users.0), tx))
        },
    )
    .await?;

    let r = row.ok_or_else(|| AppError::NotFound("Langganan tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        SubscriptionDetailDto {
            subscription_id: r.subscription_id,
            plan_id: r.plan_id,
            plan_code: r.plan_code,
            plan_name: r.plan_name,
            billing_mode: r.billing_mode,
            billing_cycle: r.billing_cycle,
            status: r.status,
            max_outlets: r.max_outlets,
            max_users: r.max_users,
            max_monthly_transactions: r.max_monthly_transactions,
            monthly_price: r.monthly_price.to_string(),
            annual_price: r.annual_price.to_string(),
            white_label_enabled: r.white_label_enabled,
            active_outlets,
            active_users,
            current_period_start: r.current_period_start,
            current_period_end: r.current_period_end,
            grace_until: r.grace_until,
            override_reason: r.override_reason,
        },
        "Detail langganan tenant",
    )))
}

pub async fn list_plans(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<BillingPlanDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let rows: Vec<PlanRow> =
        with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let r: Vec<PlanRow> = sqlx::query_as(
                "SELECT id, code, name, max_outlets, max_users, max_monthly_transactions, \
                   monthly_price, annual_price, white_label_enabled, is_active \
                 FROM subscription_plans \
                 WHERE is_active = TRUE AND deleted_at IS NULL AND monthly_price > 0 \
                 ORDER BY monthly_price ASC",
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
            Ok((r, tx))
        })
        .await?;
    let data = rows
        .into_iter()
        .map(|p| BillingPlanDto {
            id: p.id,
            code: p.code,
            name: p.name,
            max_outlets: p.max_outlets,
            max_users: p.max_users,
            max_monthly_transactions: p.max_monthly_transactions,
            monthly_price: p.monthly_price.to_string(),
            annual_price: p.annual_price.to_string(),
            white_label_enabled: p.white_label_enabled,
            is_active: p.is_active,
        })
        .collect();
    Ok(Json(ApiEnvelope::ok(data, "Daftar paket langganan komersial")))
}

pub async fn list_invoices(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<SubscriptionInvoiceDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (page, per_page, offset) = normalize_pagination(&q);
    let tenant_id = ctx.tenant_id;
    let (rows, total): (Vec<InvoiceRow>, i64) =
        with_tenant_tx(&state.pg, tenant_id, ctx.user.user_id, move |mut tx| async move {
            let total: (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM subscription_invoices WHERE tenant_id = $1")
                    .bind(tenant_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(map_billing_db_err)?;
            let r: Vec<InvoiceRow> = sqlx::query_as(
                "SELECT si.id, si.invoice_no, si.plan_id, sp.code AS plan_code, \
                   sp.name AS plan_name, si.billing_cycle::text AS billing_cycle, \
                   si.amount, si.currency::text AS currency, si.status::text AS status, \
                   si.provider, si.provider_ref, si.idempotency_key, si.paid_at, si.created_at \
                 FROM subscription_invoices si \
                 LEFT JOIN subscription_plans sp ON sp.id = si.plan_id \
                 WHERE si.tenant_id = $1 \
                 ORDER BY si.created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(tenant_id)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
            Ok(((r, total.0), tx))
        })
        .await?;
    let data = rows
        .into_iter()
        .map(|i| SubscriptionInvoiceDto {
            id: i.id,
            invoice_no: i.invoice_no,
            plan_id: i.plan_id,
            plan_code: i.plan_code,
            plan_name: i.plan_name,
            billing_cycle: i.billing_cycle,
            amount: i.amount.to_string(),
            currency: i.currency.trim().to_owned(),
            status: i.status,
            provider: i.provider,
            provider_ref: i.provider_ref,
            idempotency_key: i.idempotency_key,
            paid_at: i.paid_at,
            created_at: i.created_at,
        })
        .collect();
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(
        data,
        meta,
        "Riwayat invoice langganan",
    )))
}

pub async fn checkout_subscription(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<BillingCheckoutRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<BillingCheckoutDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    validate_idempotency_key(&req.idempotency_key)?;
    let cycle = req.billing_cycle.trim().to_ascii_uppercase();
    let idem = req.idempotency_key.trim().to_owned();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;
    let target_plan_id = req.plan_id;

    let (created, dto) = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        // Idempotent replay: return existing invoice cleanly (HTTP 200) instead of crashing 500
        type ExistingInvRow = (Uuid, String, Option<Uuid>, Option<String>, Option<String>, String, Decimal, String, String);
        let existing: Option<ExistingInvRow> =
            sqlx::query_as(
                "SELECT si.id, si.invoice_no, si.plan_id, sp.code, sp.name, \
                   si.billing_cycle::text, si.amount, si.currency::text, si.status::text \
                 FROM subscription_invoices si \
                 LEFT JOIN subscription_plans sp ON sp.id = si.plan_id \
                 WHERE si.tenant_id = $1 AND si.idempotency_key = $2",
            )
            .bind(tenant_id)
            .bind(&idem)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_billing_db_err)?;
        if let Some((inv_id, inv_no, pid, pcode, pname, bcycle, amt, curr, st)) = existing {
            return Ok((
                (
                    false,
                    BillingCheckoutDto {
                        invoice_id: inv_id,
                        invoice_no: inv_no,
                        plan_id: pid.unwrap_or(target_plan_id),
                        plan_code: pcode.unwrap_or_default(),
                        plan_name: pname.unwrap_or_default(),
                        billing_cycle: bcycle,
                        amount: amt.to_string(),
                        currency: curr.trim().to_owned(),
                        status: st,
                        idempotency_key: idem,
                    },
                ),
                tx,
            ));
        }

        let plan: Option<(String, String, Decimal, Decimal)> = sqlx::query_as(
            "SELECT code, name, monthly_price, annual_price FROM subscription_plans \
             WHERE id = $1 AND is_active = TRUE AND deleted_at IS NULL",
        )
        .bind(target_plan_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_billing_db_err)?;
        let (plan_code, plan_name, monthly, annual) =
            plan.ok_or_else(|| AppError::NotFound("Paket langganan tidak ditemukan".to_owned()))?;
        let amount = resolve_checkout_amount(&cycle, monthly, annual)?;
        validate_checkout_amount_positive(amount)?;

        let sub: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM tenant_subscriptions WHERE tenant_id = $1 AND deleted_at IS NULL \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_billing_db_err)?;
        let (sub_id,) =
            sub.ok_or_else(|| AppError::NotFound("Langganan tenant tidak ditemukan".to_owned()))?;

        let invoice_id = Uuid::now_v7();
        let invoice_no = format!("INV-{}", invoice_id.simple());
        sqlx::query(
            "INSERT INTO subscription_invoices \
             (id, tenant_id, subscription_id, plan_id, billing_cycle, invoice_no, amount, currency, status, idempotency_key) \
             VALUES ($1, $2, $3, $4, $5::subscription_billing_cycle, $6, $7, 'IDR', 'PENDING', $8)",
        )
        .bind(invoice_id)
        .bind(tenant_id)
        .bind(sub_id)
        .bind(target_plan_id)
        .bind(&cycle)
        .bind(&invoice_no)
        .bind(amount)
        .bind(&idem)
        .execute(&mut *tx)
        .await
        .map_err(map_billing_db_err)?;

        insert_billing_audit(
            &mut tx,
            tenant_id,
            Some(actor_id),
            "BILLING_CHECKOUT_CREATE",
            "subscription_invoices",
            invoice_id,
            serde_json::json!({
                "invoice_no": invoice_no,
                "plan_id": target_plan_id,
                "plan_code": plan_code,
                "billing_cycle": cycle,
                "amount": amount.to_string(),
            }),
        )
        .await?;

        Ok((
            (
                true,
                BillingCheckoutDto {
                    invoice_id,
                    invoice_no,
                    plan_id: target_plan_id,
                    plan_code,
                    plan_name,
                    billing_cycle: cycle,
                    amount: amount.to_string(),
                    currency: "IDR".to_owned(),
                    status: "PENDING".to_owned(),
                    idempotency_key: idem,
                },
            ),
            tx,
        ))
    })
    .await?;

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let msg = if created {
        "Invoice langganan dibuat"
    } else {
        "Invoice idempoten dikembalikan"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}
