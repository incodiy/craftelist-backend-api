use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::outlet_service;
use crate::services::outlet_types::{
    CreateOutletRequest, ListOutletsQuery, OutletDetailDto, OutletDto, SuggestOutletCodeQuery,
    SuggestedOutletCodeDto, UpdateOutletRequest, UpdateOutletStatusRequest,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_service::{
    validate_tax_rate, TenantProfileDto, UpdateTenantProfileRequest,
};
use crate::AppState;

type TenantRow = (Uuid, String, String, String, bool, Decimal, Decimal, String);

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
            .await
            .map_err(map_db_err)?;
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
            .await
            .map_err(map_db_err)?;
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
    Query(q): Query<ListOutletsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<OutletDto>>>> {
    let (data, page, per_page, total) = outlet_service::list_outlets(&state, &ctx, &q).await?;
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(data, meta, "Daftar outlet")))
}

pub async fn suggest_outlet_code(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<SuggestOutletCodeQuery>,
) -> AppResult<Json<ApiEnvelope<SuggestedOutletCodeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::suggest_outlet_code(&state, &ctx, &q.name, q.exclude_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Saran kode outlet unik")))
}

pub async fn get_outlet_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<OutletDetailDto>>> {
    let dto = outlet_service::get_outlet_detail(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail outlet")))
}

pub async fn create_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOutletRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OutletDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::create_outlet(&state, &ctx, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Outlet dibuat")),
    ))
}

pub async fn update_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<UpdateOutletRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::update_outlet(&state, &ctx, outlet_id, req).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Outlet diperbarui")))
}

pub async fn update_outlet_status(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<UpdateOutletStatusRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::update_outlet_status(&state, &ctx, outlet_id, req).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status outlet diperbarui")))
}

pub async fn rotate_outlet_qr(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::rotate_outlet_qr(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Token QR outlet diperbarui")))
}

pub async fn delete_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    outlet_service::delete_outlet(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok((), "Outlet dihapus")))
}
