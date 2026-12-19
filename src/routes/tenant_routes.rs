use axum::extract::{Path, Query, State};
use axum::Json;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::quota_guard::{assert_outlet_quota, PlanQuotaSnapshot};
use crate::services::tenant_service::{
    validate_coordinates, validate_tax_rate, CreateOutletRequest, OutletDto, TenantProfileDto,
    UpdateOutletStatusRequest, UpdateTenantProfileRequest,
};
use crate::AppState;

type TenantRow = (Uuid, String, String, String, bool, Decimal, Decimal, String);
type OutletRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    String,
    Option<Decimal>,
    Option<Decimal>,
    bool,
    bool,
    String,
);

fn map_tenant(r: TenantRow) -> TenantProfileDto {
    TenantProfileDto {
        id: r.0,
        slug: r.1,
        business_name: r.2,
        timezone: r.3,
        tax_enabled: r.4,
        tax_rate_pct: r.5.to_string(),
        service_charge_pct: r.6.to_string(),
        status: r.7,
    }
}

fn map_outlet(r: OutletRow) -> OutletDto {
    OutletDto {
        id: r.0,
        tenant_id: r.1,
        code: r.2,
        name: r.3,
        address: r.4,
        city: r.5,
        latitude: r.6.map(|v| v.to_string()),
        longitude: r.7.map(|v| v.to_string()),
        is_open: r.8,
        directory_opt_in: r.9,
        qr_token: r.10,
    }
}

pub async fn get_profile(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<TenantProfileDto>>> {
    let row: Option<TenantRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, slug, business_name, timezone, tax_enabled, tax_rate_pct, service_charge_pct, status::text \
                 FROM tenants WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Profil tenant tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_tenant(r), "Profil tenant")))
}

pub async fn update_profile(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpdateTenantProfileRequest>,
) -> AppResult<Json<ApiEnvelope<TenantProfileDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if let Some(t) = req.tax_rate_pct {
        validate_tax_rate(t, "tax_rate_pct")?;
    }
    if let Some(s) = req.service_charge_pct {
        validate_tax_rate(s, "service_charge_pct")?;
    }
    let row: Option<TenantRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "UPDATE tenants SET \
                   business_name = COALESCE($2, business_name), \
                   timezone = COALESCE($3, timezone), \
                   tax_enabled = COALESCE($4, tax_enabled), \
                   tax_rate_pct = COALESCE($5, tax_rate_pct), \
                   service_charge_pct = COALESCE($6, service_charge_pct), \
                   updated_at = NOW() \
                 WHERE id = $1 AND deleted_at IS NULL \
                 RETURNING id, slug, business_name, timezone, tax_enabled, tax_rate_pct, service_charge_pct, status::text",
            )
            .bind(ctx.tenant_id)
            .bind(req.business_name)
            .bind(req.timezone)
            .bind(req.tax_enabled)
            .bind(req.tax_rate_pct)
            .bind(req.service_charge_pct)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Profil tenant tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_tenant(r), "Profil diperbarui")))
}

pub async fn list_outlets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<OutletDto>>>> {
    let (page, per_page, offset) = normalize_pagination(&q);
    let (rows, total): (Vec<OutletRow>, i64) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let rows = sqlx::query_as(
                "SELECT id, tenant_id, code, name, COALESCE(address, ''), COALESCE(city, ''), latitude, longitude, is_open, directory_opt_in, qr_token \
                 FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(ctx.tenant_id)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await?;
            Ok(((rows, total.0), tx))
        },
    )
    .await?;
    let data = rows.into_iter().map(map_outlet).collect();
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(data, meta, "Daftar outlet")))
}

pub async fn create_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOutletRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    validate_coordinates(req.latitude, req.longitude)?;
    let outlet_id = Uuid::now_v7();
    let qr_token = Uuid::now_v7().simple().to_string();
    let row: OutletRow = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let qrow: Option<(String, String, i32, i32)> = sqlx::query_as(
                "SELECT ts.status::text, ts.billing_mode::text, sp.max_outlets, sp.max_users \
                 FROM tenant_subscriptions ts \
                 JOIN subscription_plans sp ON sp.id = ts.plan_id \
                 WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
                 ORDER BY ts.created_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let cnt: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            if let Some((status, billing_mode, max_outlets, max_users)) = qrow {
                assert_outlet_quota(&PlanQuotaSnapshot {
                    status,
                    billing_mode,
                    max_outlets,
                    max_users,
                    active_outlets: cnt.0,
                    active_users: 0,
                })?;
            }
            let r = sqlx::query_as(
                "INSERT INTO outlets (id, tenant_id, code, name, address, city, latitude, longitude, directory_opt_in, qr_token) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
                 RETURNING id, tenant_id, code, name, address, city, latitude, longitude, is_open, directory_opt_in, qr_token",
            )
            .bind(outlet_id)
            .bind(ctx.tenant_id)
            .bind(req.code.trim())
            .bind(req.name.trim())
            .bind(req.address.trim())
            .bind(req.city.trim())
            .bind(req.latitude)
            .bind(req.longitude)
            .bind(req.directory_opt_in.unwrap_or(false))
            .bind(&qr_token)
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(map_outlet(row), "Outlet dibuat")))
}

pub async fn update_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<CreateOutletRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    validate_coordinates(req.latitude, req.longitude)?;
    let row: Option<OutletRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "UPDATE outlets SET code = $3, name = $4, address = $5, city = $6, \
                   latitude = $7, longitude = $8, directory_opt_in = COALESCE($9, directory_opt_in), \
                   updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
                 RETURNING id, tenant_id, code, name, address, city, latitude, longitude, is_open, directory_opt_in, qr_token",
            )
            .bind(outlet_id)
            .bind(ctx.tenant_id)
            .bind(req.code.trim())
            .bind(req.name.trim())
            .bind(req.address.trim())
            .bind(req.city.trim())
            .bind(req.latitude)
            .bind(req.longitude)
            .bind(req.directory_opt_in)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Outlet tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_outlet(r), "Outlet diperbarui")))
}

pub async fn delete_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let affected = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = sqlx::query(
                "UPDATE outlets SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(outlet_id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await?;
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if affected == 0 {
        return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Outlet dihapus")))
}

pub async fn update_outlet_status(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<UpdateOutletStatusRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let row: Option<OutletRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "UPDATE outlets SET is_open = $3, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
                 RETURNING id, tenant_id, code, name, address, city, latitude, longitude, is_open, directory_opt_in, qr_token",
            )
            .bind(outlet_id)
            .bind(ctx.tenant_id)
            .bind(req.is_open)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Outlet tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        map_outlet(r),
        "Status outlet diperbarui",
    )))
}
