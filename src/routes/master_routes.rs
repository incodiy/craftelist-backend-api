use axum::extract::{Path, Query, State};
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
use crate::AppState;

type WarehouseRow = (Uuid, Option<Uuid>, String, String, bool);
type StorageLocationRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    bool,
);
type CategoryRow = (Uuid, String, Option<Uuid>, String, i32);
type UnitRow = (Uuid, String, String, String, bool);

pub(crate) fn page_meta(page: u32, per_page: u32, total: i64) -> PaginationMeta {
    PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    }
}

pub(crate) fn non_empty(field: &'static str, val: &str) -> AppResult<String> {
    let t = val.trim();
    if t.is_empty() {
        Err(AppError::validation(field, "Wajib diisi"))
    } else {
        Ok(t.to_owned())
    }
}

// 1. Warehouses
#[derive(Debug, Serialize, ToSchema)]
pub struct WarehouseDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub code: String,
    pub name: String,
    pub is_central_kitchen: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertWarehouseRequest {
    pub outlet_id: Option<Uuid>,
    pub code: String,
    pub name: String,
    pub is_central_kitchen: Option<bool>,
}

pub async fn list_warehouses(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<WarehouseDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<WarehouseRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM warehouses WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, outlet_id, code, name, is_central_kitchen FROM warehouses WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| WarehouseDto {
                id: r.0,
                outlet_id: r.1,
                code: r.2,
                name: r.3,
                is_central_kitchen: r.4,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar gudang",
    )))
}

pub async fn create_warehouse(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertWarehouseRequest>,
) -> AppResult<Json<ApiEnvelope<WarehouseDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, is_ck, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.is_central_kitchen.unwrap_or(false),
        Uuid::now_v7(),
    );
    let r: WarehouseRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name, is_central_kitchen) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id, outlet_id, code, name, is_central_kitchen").bind(id).bind(ctx.tenant_id).bind(req.outlet_id).bind(&code).bind(&name).bind(is_ck).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        WarehouseDto {
            id: r.0,
            outlet_id: r.1,
            code: r.2,
            name: r.3,
            is_central_kitchen: r.4,
        },
        "Gudang dibuat",
    )))
}

pub async fn update_warehouse(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertWarehouseRequest>,
) -> AppResult<Json<ApiEnvelope<WarehouseDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, is_ck) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.is_central_kitchen.unwrap_or(false),
    );
    let r: Option<WarehouseRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE warehouses SET outlet_id=$3, code=$4, name=$5, is_central_kitchen=$6, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, outlet_id, code, name, is_central_kitchen").bind(id).bind(ctx.tenant_id).bind(req.outlet_id).bind(&code).bind(&name).bind(is_ck).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Gudang tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        WarehouseDto {
            id: r.0,
            outlet_id: r.1,
            code: r.2,
            name: r.3,
            is_central_kitchen: r.4,
        },
        "Gudang diperbarui",
    )))
}

pub async fn delete_warehouse(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE warehouses SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Gudang tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Gudang dihapus")))
}

// 2. Storage Locations
#[derive(Debug, Serialize, ToSchema)]
pub struct StorageLocationDto {
    pub id: Uuid, pub warehouse_id: Uuid, pub code: String, pub name: String,
    pub temperature_zone: Option<String>, pub warehouse_name: Option<String>,
    pub outlet_id: Option<Uuid>, pub is_central_kitchen: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertStorageLocationRequest {
    pub warehouse_id: Uuid, pub code: String, pub name: String, pub temperature_zone: Option<String>,
}
fn map_sl(r: StorageLocationRow) -> StorageLocationDto {
    StorageLocationDto { id: r.0, warehouse_id: r.1, code: r.2, name: r.3, temperature_zone: r.4, warehouse_name: r.5, outlet_id: r.6, is_central_kitchen: r.7 }
}
const SL_SEL: &str = "SELECT sl.id, sl.warehouse_id, sl.code, sl.name, sl.temperature_zone, w.name, w.outlet_id, w.is_central_kitchen FROM storage_locations sl JOIN warehouses w ON w.id = sl.warehouse_id";

pub async fn list_storage_locations(
    State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<StorageLocationDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<StorageLocationRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM storage_locations WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let sql = format!("{SL_SEL} WHERE sl.tenant_id = $1 AND sl.deleted_at IS NULL ORDER BY sl.created_at DESC LIMIT $2 OFFSET $3");
        let rows = sqlx::query_as(&sql).bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_sl).collect(), page_meta(p, pp, tot), "Daftar lokasi rak")))
}

pub async fn create_storage_location(
    State(st): State<AppState>, ctx: TenantContext, Json(req): Json<UpsertStorageLocationRequest>,
) -> AppResult<Json<ApiEnvelope<StorageLocationDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, id) = (non_empty("code", &req.code)?, non_empty("name", &req.name)?, Uuid::now_v7());
    let r: StorageLocationRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) VALUES ($1,$2,$3,$4,$5,$6)").bind(id).bind(ctx.tenant_id).bind(req.warehouse_id).bind(&code).bind(&name).bind(req.temperature_zone).execute(&mut *tx).await?;
        let row = sqlx::query_as(&format!("{SL_SEL} WHERE sl.id = $1 AND sl.tenant_id = $2")).bind(id).bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_sl(r), "Lokasi rak dibuat")))
}

pub async fn update_storage_location(
    State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpsertStorageLocationRequest>,
) -> AppResult<Json<ApiEnvelope<StorageLocationDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name) = (non_empty("code", &req.code)?, non_empty("name", &req.name)?);
    let r: Option<StorageLocationRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE storage_locations SET warehouse_id=$3, code=$4, name=$5, temperature_zone=$6, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).bind(req.warehouse_id).bind(&code).bind(&name).bind(req.temperature_zone).execute(&mut *tx).await?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{SL_SEL} WHERE sl.id = $1 AND sl.tenant_id = $2")).bind(id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await? };
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Lokasi rak tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_sl(r), "Lokasi rak diperbarui")))
}

pub async fn delete_storage_location(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE storage_locations SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Lokasi rak tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Lokasi rak dihapus")))
}

// 3. Categories
#[derive(Debug, Serialize, ToSchema)]
pub struct CategoryDto {
    pub id: Uuid,
    pub category_scope: String,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub sort_order: i32,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertCategoryRequest {
    pub category_scope: String,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub sort_order: Option<i32>,
}

pub async fn list_categories(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CategoryDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<CategoryRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM categories WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, category_scope::text, parent_id, name, sort_order FROM categories WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY sort_order ASC, created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| CategoryDto {
                id: r.0,
                category_scope: r.1,
                parent_id: r.2,
                name: r.3,
                sort_order: r.4,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar kategori",
    )))
}

pub async fn create_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertCategoryRequest>,
) -> AppResult<Json<ApiEnvelope<CategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, scope, sort_order, id) = (
        non_empty("name", &req.name)?,
        req.category_scope.trim().to_uppercase(),
        req.sort_order.unwrap_or(0),
        Uuid::now_v7(),
    );
    let r: CategoryRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO categories (id, tenant_id, category_scope, parent_id, name, sort_order) VALUES ($1,$2,$3::category_scope,$4,$5,$6) RETURNING id, category_scope::text, parent_id, name, sort_order").bind(id).bind(ctx.tenant_id).bind(&scope).bind(req.parent_id).bind(&name).bind(sort_order).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        CategoryDto {
            id: r.0,
            category_scope: r.1,
            parent_id: r.2,
            name: r.3,
            sort_order: r.4,
        },
        "Kategori dibuat",
    )))
}

pub async fn update_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertCategoryRequest>,
) -> AppResult<Json<ApiEnvelope<CategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, scope, sort_order) = (
        non_empty("name", &req.name)?,
        req.category_scope.trim().to_uppercase(),
        req.sort_order.unwrap_or(0),
    );
    let r: Option<CategoryRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE categories SET category_scope=$3::category_scope, parent_id=$4, name=$5, sort_order=$6, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, category_scope::text, parent_id, name, sort_order").bind(id).bind(ctx.tenant_id).bind(&scope).bind(req.parent_id).bind(&name).bind(sort_order).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Kategori tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        CategoryDto {
            id: r.0,
            category_scope: r.1,
            parent_id: r.2,
            name: r.3,
            sort_order: r.4,
        },
        "Kategori diperbarui",
    )))
}

pub async fn delete_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE categories SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Kategori tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Kategori dihapus")))
}

// 4. Units
#[derive(Debug, Serialize, ToSchema)]
pub struct UnitDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub dimension: String,
    pub is_base_unit: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertUnitRequest {
    pub code: String,
    pub name: String,
    pub dimension: String,
    pub is_base_unit: Option<bool>,
}

pub async fn list_units(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<UnitDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<UnitRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM units WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, code, name, dimension::text, is_base_unit FROM units WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| UnitDto {
                id: r.0,
                code: r.1,
                name: r.2,
                dimension: r.3,
                is_base_unit: r.4,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar satuan",
    )))
}

pub async fn create_unit(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertUnitRequest>,
) -> AppResult<Json<ApiEnvelope<UnitDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, dim, is_base, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.dimension.trim().to_uppercase(),
        req.is_base_unit.unwrap_or(false),
        Uuid::now_v7(),
    );
    let r: UnitRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,$3,$4,$5::unit_dimension,$6) RETURNING id, code, name, dimension::text, is_base_unit").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&dim).bind(is_base).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        UnitDto {
            id: r.0,
            code: r.1,
            name: r.2,
            dimension: r.3,
            is_base_unit: r.4,
        },
        "Satuan dibuat",
    )))
}

pub async fn update_unit(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertUnitRequest>,
) -> AppResult<Json<ApiEnvelope<UnitDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, dim, is_base) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.dimension.trim().to_uppercase(),
        req.is_base_unit.unwrap_or(false),
    );
    let r: Option<UnitRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE units SET code=$3, name=$4, dimension=$5::unit_dimension, is_base_unit=$6, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, dimension::text, is_base_unit").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&dim).bind(is_base).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Satuan tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        UnitDto {
            id: r.0,
            code: r.1,
            name: r.2,
            dimension: r.3,
            is_base_unit: r.4,
        },
        "Satuan diperbarui",
    )))
}

pub async fn delete_unit(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE units SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Satuan tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Satuan dihapus")))
}
