use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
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
use crate::routes::master_routes::page_meta;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::master_validation::{
    assert_outlet_owned, assert_unit_owned, map_master_db_err, normalize_search,
    validate_non_neg_dec, validate_pos_dec, validate_text_len, MasterListQuery,
};
use crate::AppState;

type UcRow = (Uuid, Uuid, String, String, Uuid, String, String, Decimal);
type DzRow = (Uuid, Uuid, Option<String>, String, Option<Decimal>, Decimal, bool);

const UC_SEL: &str = "SELECT uc.id, uc.from_unit_id, uf.code, uf.name, uc.to_unit_id, ut.code, ut.name, uc.factor \
    FROM unit_conversions uc \
    JOIN units uf ON uf.id = uc.from_unit_id AND uf.tenant_id = uc.tenant_id \
    JOIN units ut ON ut.id = uc.to_unit_id AND ut.tenant_id = uc.tenant_id";

const DZ_SEL: &str = "SELECT dz.id, dz.outlet_id, o.name, dz.name, dz.max_distance_km, dz.flat_fee, dz.is_active \
    FROM delivery_zones dz \
    LEFT JOIN outlets o ON o.id = dz.outlet_id AND o.tenant_id = dz.tenant_id AND o.deleted_at IS NULL";

fn pg(q: &MasterListQuery) -> (u32, u32, u32, Option<String>) {
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    (p, pp, off, normalize_search(q.search.as_deref()))
}

// 5. Unit Conversions
#[derive(Debug, Serialize, ToSchema)]
pub struct UnitConversionDto {
    pub id: Uuid, pub from_unit_id: Uuid, pub from_unit_code: String, pub from_unit_name: String,
    pub to_unit_id: Uuid, pub to_unit_code: String, pub to_unit_name: String, pub factor: String,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateUnitConversionRequest {
    pub from_unit_id: Uuid, pub to_unit_id: Uuid, #[schema(value_type = String)] pub factor: Decimal,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUnitConversionRequest {
    pub from_unit_id: Option<Uuid>, pub to_unit_id: Option<Uuid>, #[schema(value_type = Option<String>)] pub factor: Option<Decimal>,
}
fn map_uc(r: UcRow) -> UnitConversionDto {
    UnitConversionDto { id: r.0, from_unit_id: r.1, from_unit_code: r.2, from_unit_name: r.3, to_unit_id: r.4, to_unit_code: r.5, to_unit_name: r.6, factor: r.7.to_string() }
}

pub async fn list_unit_conversions(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<UnitConversionDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<UcRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM unit_conversions uc JOIN units uf ON uf.id=uc.from_unit_id AND uf.tenant_id=uc.tenant_id JOIN units ut ON ut.id=uc.to_unit_id AND ut.tenant_id=uc.tenant_id WHERE uc.tenant_id=$1 AND uc.deleted_at IS NULL AND ($2::text IS NULL OR uf.name ILIKE $2 ESCAPE '\\' OR uf.code ILIKE $2 ESCAPE '\\' OR ut.name ILIKE $2 ESCAPE '\\' OR ut.code ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!("{UC_SEL} WHERE uc.tenant_id=$1 AND uc.deleted_at IS NULL AND ($2::text IS NULL OR uf.name ILIKE $2 ESCAPE '\\' OR uf.code ILIKE $2 ESCAPE '\\' OR ut.name ILIKE $2 ESCAPE '\\' OR ut.code ILIKE $2 ESCAPE '\\') ORDER BY uc.created_at DESC LIMIT $3 OFFSET $4"))
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_uc).collect(), page_meta(p, pp, tot), "Daftar konversi satuan")))
}

pub async fn create_unit_conversion(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateUnitConversionRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<UnitConversionDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.from_unit_id == req.to_unit_id {
        return Err(AppError::validation("to_unit_id", "Satuan asal dan satuan tujuan tidak boleh sama"));
    }
    let factor = validate_pos_dec("factor", req.factor)?;
    let (id, tid) = (Uuid::now_v7(), ctx.tenant_id);
    let r: UcRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_unit_owned(&mut tx, tid, req.from_unit_id, "from_unit_id").await?;
        assert_unit_owned(&mut tx, tid, req.to_unit_id, "to_unit_id").await?;
        sqlx::query("INSERT INTO unit_conversions (id, tenant_id, from_unit_id, to_unit_id, factor) VALUES ($1,$2,$3,$4,$5)")
            .bind(id).bind(tid).bind(req.from_unit_id).bind(req.to_unit_id).bind(factor).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{UC_SEL} WHERE uc.id=$1 AND uc.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_uc(r), "Konversi satuan dibuat"))))
}

pub async fn update_unit_conversion(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateUnitConversionRequest>) -> AppResult<Json<ApiEnvelope<UnitConversionDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let factor = match req.factor { Some(f) => Some(validate_pos_dec("factor", f)?), None => None };
    let tid = ctx.tenant_id;
    let r: Option<UcRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let cur: Option<(Uuid, Uuid)> = sqlx::query_as("SELECT from_unit_id, to_unit_id FROM unit_conversions WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE")
            .bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        let Some((cur_from, cur_to)) = cur else { return Ok((None, tx)); };
        let next_from = req.from_unit_id.unwrap_or(cur_from);
        let next_to = req.to_unit_id.unwrap_or(cur_to);
        if next_from == next_to {
            return Err(AppError::validation("to_unit_id", "Satuan asal dan satuan tujuan tidak boleh sama"));
        }
        if let Some(f) = req.from_unit_id { assert_unit_owned(&mut tx, tid, f, "from_unit_id").await?; }
        if let Some(t) = req.to_unit_id { assert_unit_owned(&mut tx, tid, t, "to_unit_id").await?; }
        sqlx::query("UPDATE unit_conversions SET from_unit_id=$3, to_unit_id=$4, factor=COALESCE($5, factor), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(next_from).bind(next_to).bind(factor).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{UC_SEL} WHERE uc.id=$1 AND uc.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_uc(r.ok_or_else(|| AppError::NotFound("Konversi satuan tidak ditemukan".to_owned()))?), "Konversi satuan diperbarui")))
}

pub async fn delete_unit_conversion(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE unit_conversions SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Konversi satuan tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Konversi satuan dihapus")))
}

// 10. Delivery Zones
#[derive(Debug, Serialize, ToSchema)]
pub struct DeliveryZoneDto {
    pub id: Uuid, pub outlet_id: Uuid, pub outlet_name: Option<String>,
    pub name: String, pub max_distance_km: Option<String>, pub flat_fee: String, pub is_active: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateDeliveryZoneRequest {
    pub outlet_id: Uuid, pub name: String,
    #[schema(value_type = Option<String>)] pub max_distance_km: Option<Decimal>,
    #[schema(value_type = String)] pub flat_fee: Decimal,
    pub is_active: Option<bool>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateDeliveryZoneRequest {
    pub outlet_id: Option<Uuid>, pub name: Option<String>,
    #[schema(value_type = Option<String>)] pub max_distance_km: Option<Decimal>,
    pub clear_max_distance: Option<bool>,
    #[schema(value_type = Option<String>)] pub flat_fee: Option<Decimal>,
    pub is_active: Option<bool>,
}
fn map_dz(r: DzRow) -> DeliveryZoneDto {
    DeliveryZoneDto { id: r.0, outlet_id: r.1, outlet_name: r.2, name: r.3, max_distance_km: r.4.map(|v| v.to_string()), flat_fee: r.5.to_string(), is_active: r.6 }
}

pub async fn list_delivery_zones(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<DeliveryZoneDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let (tid, oid, active_only) = (ctx.tenant_id, q.outlet_id, q.active_only.unwrap_or(false));
    let (rows, tot): (Vec<DzRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM delivery_zones dz \
             WHERE dz.tenant_id=$1 AND dz.deleted_at IS NULL \
               AND ($2::text IS NULL OR dz.name ILIKE $2 ESCAPE '\\') \
               AND ($3::uuid IS NULL OR dz.outlet_id=$3) \
               AND ($4::boolean = FALSE OR dz.is_active=TRUE)",
        )
        .bind(tid).bind(&srch).bind(oid).bind(active_only).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!(
            "{DZ_SEL} WHERE dz.tenant_id=$1 AND dz.deleted_at IS NULL \
               AND ($2::text IS NULL OR dz.name ILIKE $2 ESCAPE '\\') \
               AND ($3::uuid IS NULL OR dz.outlet_id=$3) \
               AND ($4::boolean = FALSE OR dz.is_active=TRUE) \
             ORDER BY dz.created_at DESC LIMIT $5 OFFSET $6"
        ))
        .bind(tid).bind(&srch).bind(oid).bind(active_only).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_dz).collect(), page_meta(p, pp, tot), "Daftar zona kirim")))
}

pub async fn create_delivery_zone(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateDeliveryZoneRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<DeliveryZoneDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let name = validate_text_len("name", &req.name, 120)?;
    let flat_fee = validate_non_neg_dec("flat_fee", req.flat_fee)?;
    let max_km = match req.max_distance_km { Some(d) => Some(validate_non_neg_dec("max_distance_km", d)?), None => None };
    let (act, id, tid) = (req.is_active.unwrap_or(true), Uuid::now_v7(), ctx.tenant_id);
    let r: DzRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_outlet_owned(&mut tx, tid, Some(req.outlet_id)).await?;
        sqlx::query("INSERT INTO delivery_zones (id, tenant_id, outlet_id, name, max_distance_km, flat_fee, is_active) VALUES ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(tid).bind(req.outlet_id).bind(&name).bind(max_km).bind(flat_fee).bind(act).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{DZ_SEL} WHERE dz.id=$1 AND dz.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_dz(r), "Zona kirim dibuat"))))
}

pub async fn update_delivery_zone(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateDeliveryZoneRequest>) -> AppResult<Json<ApiEnvelope<DeliveryZoneDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let flat_fee = match req.flat_fee { Some(f) => Some(validate_non_neg_dec("flat_fee", f)?), None => None };
    let max_km = match req.max_distance_km { Some(d) => Some(validate_non_neg_dec("max_distance_km", d)?), None => None };
    let (clear_km, tid) = (req.clear_max_distance.unwrap_or(false), ctx.tenant_id);
    let r: Option<DzRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        if let Some(oid) = req.outlet_id { assert_outlet_owned(&mut tx, tid, Some(oid)).await?; }
        let res = sqlx::query("UPDATE delivery_zones SET outlet_id=COALESCE($3, outlet_id), name=COALESCE($4, name), max_distance_km=CASE WHEN $5 THEN NULL ELSE COALESCE($6, max_distance_km) END, flat_fee=COALESCE($7, flat_fee), is_active=COALESCE($8, is_active), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(req.outlet_id).bind(&name).bind(clear_km).bind(max_km).bind(flat_fee).bind(req.is_active).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{DZ_SEL} WHERE dz.id=$1 AND dz.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)? };
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_dz(r.ok_or_else(|| AppError::NotFound("Zona kirim tidak ditemukan".to_owned()))?), "Zona kirim diperbarui")))
}

pub async fn delete_delivery_zone(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE delivery_zones SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Zona kirim tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Zona kirim dihapus")))
}
