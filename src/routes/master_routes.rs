use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::master_validation::{
    assert_category_owned, assert_outlet_owned, assert_warehouse_owned, map_master_db_err,
    normalize_search, validate_enum, validate_opt_enum, validate_opt_text_len, validate_text_len,
    MasterListQuery, CATEGORY_SCOPES, UNIT_DIMENSIONS,
};
use crate::AppState;

type WhRow = (Uuid, Option<Uuid>, Option<String>, String, String, bool);
type SlRow = (Uuid, Uuid, String, String, Option<String>, Option<String>, Option<Uuid>, bool);
type CatRow = (Uuid, String, Option<Uuid>, Option<String>, String, i32);
type UnitRow = (Uuid, String, String, String, bool);

pub(crate) fn page_meta(page: u32, per_page: u32, total: i64) -> PaginationMeta {
    PaginationMeta { current_page: u64::from(page), per_page: u64::from(per_page), total: total.max(0) as u64 }
}

pub(crate) fn non_empty(field: &'static str, val: &str) -> AppResult<String> {
    validate_text_len(field, val, 160)
}

fn pg(q: &MasterListQuery) -> (u32, u32, u32, Option<String>) {
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    (p, pp, off, normalize_search(q.search.as_deref()))
}

// 1. Warehouses
const WH_SEL: &str = "SELECT w.id, w.outlet_id, o.name, w.code, w.name, w.is_central_kitchen \
    FROM warehouses w LEFT JOIN outlets o ON o.id = w.outlet_id AND o.tenant_id = w.tenant_id AND o.deleted_at IS NULL";

#[derive(Debug, Serialize, ToSchema)]
pub struct WarehouseDto {
    pub id: Uuid, pub outlet_id: Option<Uuid>, pub outlet_name: Option<String>,
    pub code: String, pub name: String, pub is_central_kitchen: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWarehouseRequest {
    pub outlet_id: Option<Uuid>, pub code: String, pub name: String, pub is_central_kitchen: Option<bool>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateWarehouseRequest {
    pub outlet_id: Option<Uuid>, pub clear_outlet: Option<bool>,
    pub code: Option<String>, pub name: Option<String>, pub is_central_kitchen: Option<bool>,
}
fn map_wh(r: WhRow) -> WarehouseDto {
    WarehouseDto { id: r.0, outlet_id: r.1, outlet_name: r.2, code: r.3, name: r.4, is_central_kitchen: r.5 }
}

pub async fn list_warehouses(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<WarehouseDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let (tid, oid) = (ctx.tenant_id, q.outlet_id);
    let (rows, tot): (Vec<WhRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM warehouses w WHERE w.tenant_id=$1 AND w.deleted_at IS NULL AND ($2::text IS NULL OR w.code ILIKE $2 ESCAPE '\\' OR w.name ILIKE $2 ESCAPE '\\') AND ($3::uuid IS NULL OR w.outlet_id IS NULL OR w.outlet_id=$3)")
            .bind(tid).bind(&srch).bind(oid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!("{WH_SEL} WHERE w.tenant_id=$1 AND w.deleted_at IS NULL AND ($2::text IS NULL OR w.code ILIKE $2 ESCAPE '\\' OR w.name ILIKE $2 ESCAPE '\\') AND ($3::uuid IS NULL OR w.outlet_id IS NULL OR w.outlet_id=$3) ORDER BY w.created_at DESC LIMIT $4 OFFSET $5"))
            .bind(tid).bind(&srch).bind(oid).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_wh).collect(), page_meta(p, pp, tot), "Daftar gudang")))
}

pub async fn create_warehouse(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateWarehouseRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<WarehouseDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, is_ck, id, tid) = (validate_text_len("code", &req.code, 40)?, validate_text_len("name", &req.name, 120)?, req.is_central_kitchen.unwrap_or(false), Uuid::now_v7(), ctx.tenant_id);
    let r: WhRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_outlet_owned(&mut tx, tid, req.outlet_id).await?;
        sqlx::query("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name, is_central_kitchen) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(id).bind(tid).bind(req.outlet_id).bind(&code).bind(&name).bind(is_ck).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{WH_SEL} WHERE w.id=$1 AND w.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_wh(r), "Gudang dibuat"))))
}

pub async fn update_warehouse(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateWarehouseRequest>) -> AppResult<Json<ApiEnvelope<WarehouseDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let (clear_outlet, tid) = (req.clear_outlet.unwrap_or(false), ctx.tenant_id);
    let r: Option<WhRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_outlet_owned(&mut tx, tid, req.outlet_id).await?;
        let res = sqlx::query("UPDATE warehouses SET outlet_id=CASE WHEN $3 THEN NULL ELSE COALESCE($4, outlet_id) END, code=COALESCE($5, code), name=COALESCE($6, name), is_central_kitchen=COALESCE($7, is_central_kitchen), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(clear_outlet).bind(req.outlet_id).bind(&code).bind(&name).bind(req.is_central_kitchen).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{WH_SEL} WHERE w.id=$1 AND w.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)? };
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_wh(r.ok_or_else(|| AppError::NotFound("Gudang tidak ditemukan".to_owned()))?), "Gudang diperbarui")))
}

pub async fn delete_warehouse(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE warehouses SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Gudang tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Gudang dihapus")))
}

// 2. Storage Locations
const SL_SEL: &str = "SELECT sl.id, sl.warehouse_id, sl.code, sl.name, sl.temperature_zone, w.name, w.outlet_id, w.is_central_kitchen \
    FROM storage_locations sl JOIN warehouses w ON w.id = sl.warehouse_id AND w.tenant_id = sl.tenant_id";

#[derive(Debug, Serialize, ToSchema)]
pub struct StorageLocationDto {
    pub id: Uuid, pub warehouse_id: Uuid, pub code: String, pub name: String,
    pub temperature_zone: Option<String>, pub warehouse_name: Option<String>,
    pub outlet_id: Option<Uuid>, pub is_central_kitchen: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateStorageLocationRequest {
    pub warehouse_id: Uuid, pub code: String, pub name: String, pub temperature_zone: Option<String>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateStorageLocationRequest {
    pub warehouse_id: Option<Uuid>, pub code: Option<String>, pub name: Option<String>, pub temperature_zone: Option<String>,
}
fn map_sl(r: SlRow) -> StorageLocationDto {
    StorageLocationDto { id: r.0, warehouse_id: r.1, code: r.2, name: r.3, temperature_zone: r.4, warehouse_name: r.5, outlet_id: r.6, is_central_kitchen: r.7 }
}

pub async fn list_storage_locations(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<StorageLocationDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let (tid, oid) = (ctx.tenant_id, q.outlet_id);
    let (rows, tot): (Vec<SlRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM storage_locations sl JOIN warehouses w ON w.id = sl.warehouse_id AND w.tenant_id = sl.tenant_id WHERE sl.tenant_id=$1 AND sl.deleted_at IS NULL AND ($2::text IS NULL OR sl.code ILIKE $2 ESCAPE '\\' OR sl.name ILIKE $2 ESCAPE '\\') AND ($3::uuid IS NULL OR w.outlet_id IS NULL OR w.outlet_id=$3)")
            .bind(tid).bind(&srch).bind(oid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!("{SL_SEL} WHERE sl.tenant_id=$1 AND sl.deleted_at IS NULL AND ($2::text IS NULL OR sl.code ILIKE $2 ESCAPE '\\' OR sl.name ILIKE $2 ESCAPE '\\') AND ($3::uuid IS NULL OR w.outlet_id IS NULL OR w.outlet_id=$3) ORDER BY sl.created_at DESC LIMIT $4 OFFSET $5"))
            .bind(tid).bind(&srch).bind(oid).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_sl).collect(), page_meta(p, pp, tot), "Daftar lokasi rak")))
}

pub async fn create_storage_location(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateStorageLocationRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<StorageLocationDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, tz, id, tid) = (validate_text_len("code", &req.code, 40)?, validate_text_len("name", &req.name, 120)?, validate_opt_text_len("temperature_zone", req.temperature_zone, 60)?.filter(|s| !s.is_empty()), Uuid::now_v7(), ctx.tenant_id);
    let r: SlRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_warehouse_owned(&mut tx, tid, req.warehouse_id).await?;
        sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(id).bind(tid).bind(req.warehouse_id).bind(&code).bind(&name).bind(&tz).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{SL_SEL} WHERE sl.id=$1 AND sl.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_sl(r), "Lokasi rak dibuat"))))
}

pub async fn update_storage_location(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateStorageLocationRequest>) -> AppResult<Json<ApiEnvelope<StorageLocationDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let tz = validate_opt_text_len("temperature_zone", req.temperature_zone, 60)?;
    let tid = ctx.tenant_id;
    let r: Option<SlRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        if let Some(wh) = req.warehouse_id { assert_warehouse_owned(&mut tx, tid, wh).await?; }
        let res = sqlx::query("UPDATE storage_locations SET warehouse_id=COALESCE($3, warehouse_id), code=COALESCE($4, code), name=COALESCE($5, name), temperature_zone=CASE WHEN $6::text IS NOT NULL THEN NULLIF($6, '') ELSE temperature_zone END, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(req.warehouse_id).bind(&code).bind(&name).bind(&tz).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{SL_SEL} WHERE sl.id=$1 AND sl.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)? };
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_sl(r.ok_or_else(|| AppError::NotFound("Lokasi rak tidak ditemukan".to_owned()))?), "Lokasi rak diperbarui")))
}

pub async fn delete_storage_location(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE storage_locations SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Lokasi rak tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Lokasi rak dihapus")))
}

// 3. Categories
const CAT_SEL: &str = "SELECT c.id, c.category_scope::text, c.parent_id, p.name, c.name, c.sort_order \
    FROM categories c LEFT JOIN categories p ON p.id = c.parent_id AND p.tenant_id = c.tenant_id AND p.deleted_at IS NULL";

#[derive(Debug, Serialize, ToSchema)]
pub struct CategoryDto {
    pub id: Uuid, pub category_scope: String, pub parent_id: Option<Uuid>,
    pub parent_name: Option<String>, pub name: String, pub sort_order: i32,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateCategoryRequest {
    pub category_scope: String, pub parent_id: Option<Uuid>, pub name: String, pub sort_order: Option<i32>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateCategoryRequest {
    pub category_scope: Option<String>, pub parent_id: Option<Uuid>, pub clear_parent: Option<bool>,
    pub name: Option<String>, pub sort_order: Option<i32>,
}
fn map_cat(r: CatRow) -> CategoryDto {
    CategoryDto { id: r.0, category_scope: r.1, parent_id: r.2, parent_name: r.3, name: r.4, sort_order: r.5 }
}

pub async fn list_categories(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<CategoryDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<CatRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM categories c WHERE c.tenant_id=$1 AND c.deleted_at IS NULL AND ($2::text IS NULL OR c.name ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!("{CAT_SEL} WHERE c.tenant_id=$1 AND c.deleted_at IS NULL AND ($2::text IS NULL OR c.name ILIKE $2 ESCAPE '\\') ORDER BY c.sort_order ASC, c.created_at DESC LIMIT $3 OFFSET $4"))
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_cat).collect(), page_meta(p, pp, tot), "Daftar kategori")))
}

pub async fn create_category(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateCategoryRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<CategoryDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, scope, sort_order, id, tid) = (validate_text_len("name", &req.name, 120)?, validate_enum("category_scope", &req.category_scope, CATEGORY_SCOPES)?, req.sort_order.unwrap_or(0), Uuid::now_v7(), ctx.tenant_id);
    let r: CatRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_category_owned(&mut tx, tid, req.parent_id, None).await?;
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, parent_id, name, sort_order) VALUES ($1,$2,$3::category_scope,$4,$5,$6)")
            .bind(id).bind(tid).bind(&scope).bind(req.parent_id).bind(&name).bind(sort_order).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{CAT_SEL} WHERE c.id=$1 AND c.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_cat(r), "Kategori dibuat"))))
}

pub async fn update_category(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateCategoryRequest>) -> AppResult<Json<ApiEnvelope<CategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let scope = validate_opt_enum("category_scope", req.category_scope.as_deref(), CATEGORY_SCOPES)?;
    let (clear_parent, tid) = (req.clear_parent.unwrap_or(false), ctx.tenant_id);
    let r: Option<CatRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_category_owned(&mut tx, tid, req.parent_id, Some(id)).await?;
        let res = sqlx::query("UPDATE categories SET category_scope=COALESCE($3::category_scope, category_scope), parent_id=CASE WHEN $4 THEN NULL ELSE COALESCE($5, parent_id) END, name=COALESCE($6, name), sort_order=COALESCE($7, sort_order), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(&scope).bind(clear_parent).bind(req.parent_id).bind(&name).bind(req.sort_order).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{CAT_SEL} WHERE c.id=$1 AND c.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)? };
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_cat(r.ok_or_else(|| AppError::NotFound("Kategori tidak ditemukan".to_owned()))?), "Kategori diperbarui")))
}

pub async fn delete_category(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE categories SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Kategori tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Kategori dihapus")))
}

// 4. Units
#[derive(Debug, Serialize, ToSchema)]
pub struct UnitDto { pub id: Uuid, pub code: String, pub name: String, pub dimension: String, pub is_base_unit: bool }
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateUnitRequest { pub code: String, pub name: String, pub dimension: String, pub is_base_unit: Option<bool> }
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateUnitRequest { pub code: Option<String>, pub name: Option<String>, pub dimension: Option<String>, pub is_base_unit: Option<bool> }

pub async fn list_units(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<UnitDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<UnitRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM units WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as("SELECT id, code, name, dimension::text, is_base_unit FROM units WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\') ORDER BY created_at DESC LIMIT $3 OFFSET $4")
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(|r| UnitDto { id: r.0, code: r.1, name: r.2, dimension: r.3, is_base_unit: r.4 }).collect(), page_meta(p, pp, tot), "Daftar satuan")))
}

pub async fn create_unit(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateUnitRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<UnitDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, dim, is_base, id, tid) = (validate_text_len("code", &req.code, 24)?, validate_text_len("name", &req.name, 80)?, validate_enum("dimension", &req.dimension, UNIT_DIMENSIONS)?, req.is_base_unit.unwrap_or(false), Uuid::now_v7(), ctx.tenant_id);
    let r: UnitRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,$3,$4,$5::unit_dimension,$6) RETURNING id, code, name, dimension::text, is_base_unit")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&dim).bind(is_base).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(UnitDto { id: r.0, code: r.1, name: r.2, dimension: r.3, is_base_unit: r.4 }, "Satuan dibuat"))))
}

pub async fn update_unit(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateUnitRequest>) -> AppResult<Json<ApiEnvelope<UnitDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 24)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 80)?), None => None };
    let dim = validate_opt_enum("dimension", req.dimension.as_deref(), UNIT_DIMENSIONS)?;
    let tid = ctx.tenant_id;
    let r: Option<UnitRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE units SET code=COALESCE($3, code), name=COALESCE($4, name), dimension=COALESCE($5::unit_dimension, dimension), is_base_unit=COALESCE($6, is_base_unit), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, dimension::text, is_base_unit")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&dim).bind(req.is_base_unit).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Satuan tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(UnitDto { id: r.0, code: r.1, name: r.2, dimension: r.3, is_base_unit: r.4 }, "Satuan diperbarui")))
}

pub async fn delete_unit(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE units SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Satuan tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Satuan dihapus")))
}
