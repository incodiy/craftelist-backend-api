use axum::extract::{Path, Query, State};
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::{non_empty, page_meta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::AppState;

type UnitConversionRow = (Uuid, Uuid, Uuid, Decimal);
type DeliveryZoneRow = (Uuid, Uuid, String, Decimal, bool);

// 5. Unit Conversions
#[derive(Debug, Serialize, ToSchema)]
pub struct UnitConversionDto {
    pub id: Uuid,
    pub from_unit_id: Uuid,
    pub to_unit_id: Uuid,
    pub factor: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertUnitConversionRequest {
    pub from_unit_id: Uuid,
    pub to_unit_id: Uuid,
    #[schema(value_type = String)]
    pub factor: Decimal,
}

pub async fn list_unit_conversions(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<UnitConversionDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<UnitConversionRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM unit_conversions WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let rows = sqlx::query_as(
                "SELECT id, from_unit_id, to_unit_id, factor FROM unit_conversions \
                 WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(ctx.tenant_id)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| UnitConversionDto {
                id: r.0,
                from_unit_id: r.1,
                to_unit_id: r.2,
                factor: r.3.to_string(),
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar konversi satuan",
    )))
}

pub async fn create_unit_conversion(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertUnitConversionRequest>,
) -> AppResult<Json<ApiEnvelope<UnitConversionDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.factor <= Decimal::ZERO {
        return Err(AppError::validation("factor", "Faktor konversi harus > 0"));
    }
    let id = Uuid::now_v7();
    let r: UnitConversionRow = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "INSERT INTO unit_conversions (id, tenant_id, from_unit_id, to_unit_id, factor) \
                 VALUES ($1,$2,$3,$4,$5) RETURNING id, from_unit_id, to_unit_id, factor",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .bind(req.from_unit_id)
            .bind(req.to_unit_id)
            .bind(req.factor)
            .fetch_one(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        UnitConversionDto {
            id: r.0,
            from_unit_id: r.1,
            to_unit_id: r.2,
            factor: r.3.to_string(),
        },
        "Konversi satuan dibuat",
    )))
}

pub async fn update_unit_conversion(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertUnitConversionRequest>,
) -> AppResult<Json<ApiEnvelope<UnitConversionDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.factor <= Decimal::ZERO {
        return Err(AppError::validation("factor", "Faktor konversi harus > 0"));
    }
    let r: Option<UnitConversionRow> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "UPDATE unit_conversions SET from_unit_id=$3, to_unit_id=$4, factor=$5, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL \
                 RETURNING id, from_unit_id, to_unit_id, factor",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .bind(req.from_unit_id)
            .bind(req.to_unit_id)
            .bind(req.factor)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;
    let r = r.ok_or_else(|| AppError::NotFound("Konversi satuan tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        UnitConversionDto {
            id: r.0,
            from_unit_id: r.1,
            to_unit_id: r.2,
            factor: r.3.to_string(),
        },
        "Konversi satuan diperbarui",
    )))
}

pub async fn delete_unit_conversion(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = sqlx::query(
                "UPDATE unit_conversions SET deleted_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await?;
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if n == 0 {
        return Err(AppError::NotFound(
            "Konversi satuan tidak ditemukan".to_owned(),
        ));
    }
    Ok(Json(ApiEnvelope::ok((), "Konversi satuan dihapus")))
}

// 10. Delivery Zones
#[derive(Debug, Serialize, ToSchema)]
pub struct DeliveryZoneDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub name: String,
    pub flat_fee: String,
    pub is_active: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertDeliveryZoneRequest {
    pub outlet_id: Uuid,
    pub name: String,
    #[schema(value_type = String)]
    pub flat_fee: Decimal,
    pub is_active: Option<bool>,
}

pub async fn list_delivery_zones(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<DeliveryZoneDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<DeliveryZoneRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM delivery_zones WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let rows = sqlx::query_as(
                "SELECT id, outlet_id, name, flat_fee, is_active FROM delivery_zones \
                 WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(ctx.tenant_id)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| DeliveryZoneDto {
                id: r.0,
                outlet_id: r.1,
                name: r.2,
                flat_fee: r.3.to_string(),
                is_active: r.4,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar zona kirim",
    )))
}

pub async fn create_delivery_zone(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertDeliveryZoneRequest>,
) -> AppResult<Json<ApiEnvelope<DeliveryZoneDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, act, id) = (
        non_empty("name", &req.name)?,
        req.is_active.unwrap_or(true),
        Uuid::now_v7(),
    );
    let r: DeliveryZoneRow = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "INSERT INTO delivery_zones (id, tenant_id, outlet_id, name, flat_fee, is_active) \
                 VALUES ($1,$2,$3,$4,$5,$6) RETURNING id, outlet_id, name, flat_fee, is_active",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .bind(req.outlet_id)
            .bind(&name)
            .bind(req.flat_fee)
            .bind(act)
            .fetch_one(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        DeliveryZoneDto {
            id: r.0,
            outlet_id: r.1,
            name: r.2,
            flat_fee: r.3.to_string(),
            is_active: r.4,
        },
        "Zona kirim dibuat",
    )))
}

pub async fn update_delivery_zone(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertDeliveryZoneRequest>,
) -> AppResult<Json<ApiEnvelope<DeliveryZoneDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, act) = (non_empty("name", &req.name)?, req.is_active.unwrap_or(true));
    let r: Option<DeliveryZoneRow> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "UPDATE delivery_zones SET outlet_id=$3, name=$4, flat_fee=$5, is_active=$6, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL \
                 RETURNING id, outlet_id, name, flat_fee, is_active",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .bind(req.outlet_id)
            .bind(&name)
            .bind(req.flat_fee)
            .bind(act)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;
    let r = r.ok_or_else(|| AppError::NotFound("Zona kirim tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        DeliveryZoneDto {
            id: r.0,
            outlet_id: r.1,
            name: r.2,
            flat_fee: r.3.to_string(),
            is_active: r.4,
        },
        "Zona kirim diperbarui",
    )))
}

pub async fn delete_delivery_zone(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = sqlx::query(
                "UPDATE delivery_zones SET deleted_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await?;
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if n == 0 {
        return Err(AppError::NotFound("Zona kirim tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Zona kirim dihapus")))
}
