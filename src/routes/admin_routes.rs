use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::rls_tx::with_superadmin_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::AuthUser;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::billing_service::{
    map_billing_db_err, require_superadmin, validate_plan_creation, validate_subscription_override,
    SubscriptionOverrideRequest, SubscriptionPlanDto,
};
use crate::services::entitlement_service::{
    invalidate_tenant_entitlement_cache, seed_default_entitlements_for_plan_in_tx,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::AppState;

type PlanRow = (Uuid, String, String, i32, i32, i32, Decimal, Decimal, bool);

#[derive(Debug, Deserialize)]
pub struct CreatePlanRequest {
    pub code: String,
    pub name: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub max_monthly_transactions: Option<i32>,
    pub monthly_price: Decimal,
    pub annual_price: Decimal,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePlanRequest {
    pub name: Option<String>,
    pub max_outlets: Option<i32>,
    pub max_users: Option<i32>,
    pub max_monthly_transactions: Option<i32>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub monthly_price: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub annual_price: Option<Decimal>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct AdminTenantSummaryDto {
    pub id: Uuid,
    pub slug: String,
    pub business_name: String,
    pub status: String,
}

fn ensure_superadmin(user: &AuthUser) -> AppResult<()> {
    let role = if user.is_superadmin {
        Some("SUPERADMIN")
    } else {
        None
    };
    require_superadmin(role)
}

fn map_plan(r: PlanRow) -> SubscriptionPlanDto {
    SubscriptionPlanDto {
        id: r.0,
        code: r.1,
        name: r.2,
        max_outlets: r.3,
        max_users: r.4,
        max_monthly_transactions: r.5,
        monthly_price: r.6.to_string(),
        annual_price: r.7.to_string(),
        is_active: r.8,
    }
}

pub async fn list_plans(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<Vec<SubscriptionPlanDto>>>> {
    ensure_superadmin(&user)?;
    let rows: Vec<PlanRow> =
        with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
            let r = sqlx::query_as(
            "SELECT id, code, name, max_outlets, max_users, max_monthly_transactions, monthly_price, annual_price, is_active \
             FROM subscription_plans WHERE deleted_at IS NULL ORDER BY monthly_price ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
            Ok((r, tx))
        })
        .await?;
    Ok(Json(ApiEnvelope::ok(
        rows.into_iter().map(map_plan).collect(),
        "Daftar paket langganan",
    )))
}

pub async fn create_plan(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreatePlanRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<SubscriptionPlanDto>>)> {
    ensure_superadmin(&user)?;
    let max_tx = req.max_monthly_transactions.unwrap_or(10_000);
    validate_plan_creation(
        &req.code,
        &req.name,
        req.max_outlets,
        req.max_users,
        max_tx,
        req.monthly_price,
        req.annual_price,
    )?;
    let id = Uuid::now_v7();
    let row: PlanRow = with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
        let r = sqlx::query_as(
            "INSERT INTO subscription_plans (id, code, name, max_outlets, max_users, max_monthly_transactions, monthly_price, annual_price, is_active) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, TRUE) \
             RETURNING id, code, name, max_outlets, max_users, max_monthly_transactions, monthly_price, annual_price, is_active",
        )
        .bind(id)
        .bind(req.code.trim().to_uppercase())
        .bind(req.name.trim())
        .bind(req.max_outlets)
        .bind(req.max_users)
        .bind(max_tx)
        .bind(req.monthly_price)
        .bind(req.annual_price)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_billing_db_err)?;
        seed_default_entitlements_for_plan_in_tx(&mut tx, id).await?;
        Ok((r, tx))
    })
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_plan(row), "Paket langganan dibuat")),
    ))
}

pub async fn update_plan(
    State(state): State<AppState>,
    user: AuthUser,
    Path(plan_id): Path<Uuid>,
    Json(req): Json<UpdatePlanRequest>,
) -> AppResult<Json<ApiEnvelope<SubscriptionPlanDto>>> {
    ensure_superadmin(&user)?;
    if req.max_outlets.is_some_and(|v| v < 0)
        || req.max_users.is_some_and(|v| v < 0)
        || req.max_monthly_transactions.is_some_and(|v| v < 0)
    {
        return Err(AppError::validation(
            "max_outlets",
            "Kuota paket tidak boleh bernilai negatif",
        ));
    }
    if req.monthly_price.is_some_and(|v| v < Decimal::ZERO)
        || req.annual_price.is_some_and(|v| v < Decimal::ZERO)
    {
        return Err(AppError::validation(
            "monthly_price",
            "Harga paket tidak boleh bernilai negatif",
        ));
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let row: PlanRow = with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
        let r: Option<PlanRow> = sqlx::query_as(
            "UPDATE subscription_plans SET \
                name = COALESCE($2, name), \
                max_outlets = COALESCE($3, max_outlets), \
                max_users = COALESCE($4, max_users), \
                max_monthly_transactions = COALESCE($5, max_monthly_transactions), \
                monthly_price = COALESCE($6, monthly_price), \
                annual_price = COALESCE($7, annual_price), \
                is_active = COALESCE($8, is_active), \
                updated_at = NOW() \
             WHERE id = $1 AND deleted_at IS NULL \
             RETURNING id, code, name, max_outlets, max_users, max_monthly_transactions, monthly_price, annual_price, is_active",
        )
        .bind(plan_id)
        .bind(&clean_name)
        .bind(req.max_outlets)
        .bind(req.max_users)
        .bind(req.max_monthly_transactions)
        .bind(req.monthly_price)
        .bind(req.annual_price)
        .bind(req.is_active)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_billing_db_err)?;
        let row = r.ok_or_else(|| AppError::NotFound("Paket langganan tidak ditemukan".to_owned()))?;
        Ok((row, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(map_plan(row), "Paket langganan diperbarui")))
}

pub async fn list_tenants(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<AdminTenantSummaryDto>>>> {
    ensure_superadmin(&user)?;
    let (page, per_page, offset) = normalize_pagination(&q);
    let (rows, total): (Vec<(Uuid, String, String, String)>, i64) =
        with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
            let total: (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM tenants WHERE deleted_at IS NULL")
                    .fetch_one(&mut *tx)
                    .await?;
            let r = sqlx::query_as(
                "SELECT id, slug, business_name, status::text FROM tenants \
                 WHERE deleted_at IS NULL ORDER BY created_at DESC LIMIT $1 OFFSET $2",
            )
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await?;
            Ok(((r, total.0), tx))
        })
        .await?;
    let data = rows
        .into_iter()
        .map(|(id, slug, business_name, status)| AdminTenantSummaryDto {
            id,
            slug,
            business_name,
            status,
        })
        .collect();
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(data, meta, "Daftar tenant")))
}

pub async fn override_subscription(
    State(state): State<AppState>,
    user: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Json(req): Json<SubscriptionOverrideRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ensure_superadmin(&user)?;
    validate_subscription_override(&req)?;
    let admin_id = user.user_id;
    let sub_status = match req.status.as_str() {
        "SUSPENDED" => "EXPIRED".to_owned(),
        other => other.to_owned(),
    };
    with_superadmin_tx(&state.pg, admin_id, move |mut tx| async move {
        let updated = sqlx::query(
            "UPDATE tenant_subscriptions SET \
               plan_id = $2, \
               billing_mode = $3::subscription_billing_mode, \
               status = $4::subscription_status, \
               override_reason = $5, \
               override_by_user_id = $6, \
               updated_at = NOW() \
             WHERE tenant_id = $1 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(req.plan_id)
        .bind(&req.billing_mode)
        .bind(sub_status)
        .bind(req.override_reason.trim())
        .bind(admin_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(AppError::NotFound(
                "Langganan tenant tidak ditemukan".to_owned(),
            ));
        }
        sqlx::query(
            "UPDATE tenants SET status = $2::tenant_status, updated_at = NOW() WHERE id = $1",
        )
        .bind(tenant_id)
        .bind(&req.status)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result) \
             VALUES ($1, $2, $3, 'SUBSCRIPTION_OVERRIDE', 'tenant_subscriptions', $2, 'ALLOW'::audit_result)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(admin_id)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await?;
    invalidate_tenant_entitlement_cache(&state.redis, tenant_id, Some(req.plan_id)).await;
    Ok(Json(ApiEnvelope::ok((), "Override langganan berhasil")))
}
