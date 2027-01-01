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
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::master_validation::{
    map_master_db_err, normalize_search, validate_enum, validate_opt_enum, validate_opt_text_len,
    validate_text_len, MasterListQuery, EXPENSE_ALLOCATIONS,
};
use crate::AppState;

type SupRow = (Uuid, String, String, Option<String>, Option<String>, Option<String>, i32);
type WrRow = (Uuid, String, String, bool, bool);
type EcRow = (Uuid, String, String, String, bool);

fn pg(q: &MasterListQuery) -> (u32, u32, u32, Option<String>) {
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    (p, pp, off, normalize_search(q.search.as_deref()))
}

// 6. Suppliers
#[derive(Debug, Serialize, ToSchema)]
pub struct SupplierDto {
    pub id: Uuid, pub code: String, pub name: String,
    pub contact_name: Option<String>, pub phone: Option<String>, pub address: Option<String>,
    pub default_payment_terms_days: i32,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSupplierRequest {
    pub code: String, pub name: String, pub contact_name: Option<String>,
    pub phone: Option<String>, pub address: Option<String>, pub default_payment_terms_days: Option<i32>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSupplierRequest {
    pub code: Option<String>, pub name: Option<String>, pub contact_name: Option<String>,
    pub phone: Option<String>, pub address: Option<String>, pub default_payment_terms_days: Option<i32>,
}
fn map_sup(r: SupRow) -> SupplierDto {
    SupplierDto { id: r.0, code: r.1, name: r.2, contact_name: r.3, phone: r.4, address: r.5, default_payment_terms_days: r.6 }
}

pub async fn list_suppliers(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<SupplierDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<SupRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM suppliers WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\' OR COALESCE(contact_name,'') ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as("SELECT id, code, name, contact_name, phone, address, default_payment_terms_days FROM suppliers WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\' OR COALESCE(contact_name,'') ILIKE $2 ESCAPE '\\') ORDER BY created_at DESC LIMIT $3 OFFSET $4")
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(map_sup).collect(), page_meta(p, pp, tot), "Daftar pemasok")))
}

pub async fn get_supplier(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<SupplierDto>>> {
    let tid = ctx.tenant_id;
    let r: Option<SupRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("SELECT id, code, name, contact_name, phone, address, default_payment_terms_days FROM suppliers WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_sup(r.ok_or_else(|| AppError::NotFound("Pemasok tidak ditemukan".to_owned()))?), "Detail pemasok")))
}

pub async fn create_supplier(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateSupplierRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<SupplierDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let terms = req.default_payment_terms_days.unwrap_or(0);
    if terms < 0 { return Err(AppError::validation("default_payment_terms_days", "Termin bayar tidak boleh negatif")); }
    let (code, name, contact, phone, addr, id, tid) = (
        validate_text_len("code", &req.code, 40)?, validate_text_len("name", &req.name, 160)?,
        validate_opt_text_len("contact_name", req.contact_name, 120)?.filter(|s| !s.is_empty()),
        validate_opt_text_len("phone", req.phone, 30)?.filter(|s| !s.is_empty()),
        validate_opt_text_len("address", req.address, 500)?.filter(|s| !s.is_empty()),
        Uuid::now_v7(), ctx.tenant_id,
    );
    let r: SupRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO suppliers (id, tenant_id, code, name, contact_name, phone, address, default_payment_terms_days) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id, code, name, contact_name, phone, address, default_payment_terms_days")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&contact).bind(&phone).bind(&addr).bind(terms).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_sup(r), "Pemasok dibuat"))))
}

pub async fn update_supplier(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateSupplierRequest>) -> AppResult<Json<ApiEnvelope<SupplierDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if let Some(t) = req.default_payment_terms_days { if t < 0 { return Err(AppError::validation("default_payment_terms_days", "Termin bayar tidak boleh negatif")); } }
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 160)?), None => None };
    let contact = validate_opt_text_len("contact_name", req.contact_name, 120)?;
    let phone = validate_opt_text_len("phone", req.phone, 30)?;
    let addr = validate_opt_text_len("address", req.address, 500)?;
    let tid = ctx.tenant_id;
    let r: Option<SupRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE suppliers SET code=COALESCE($3, code), name=COALESCE($4, name), contact_name=CASE WHEN $5::text IS NOT NULL THEN NULLIF($5,'') ELSE contact_name END, phone=CASE WHEN $6::text IS NOT NULL THEN NULLIF($6,'') ELSE phone END, address=CASE WHEN $7::text IS NOT NULL THEN NULLIF($7,'') ELSE address END, default_payment_terms_days=COALESCE($8, default_payment_terms_days), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, contact_name, phone, address, default_payment_terms_days")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&contact).bind(&phone).bind(&addr).bind(req.default_payment_terms_days).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_sup(r.ok_or_else(|| AppError::NotFound("Pemasok tidak ditemukan".to_owned()))?), "Pemasok diperbarui")))
}

pub async fn delete_supplier(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE suppliers SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Pemasok tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Pemasok dihapus")))
}

// 7. Waste Reasons
#[derive(Debug, Serialize, ToSchema)]
pub struct WasteReasonDto { pub id: Uuid, pub code: String, pub name: String, pub affects_pnl_expense: bool, pub is_active: bool }
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateWasteReasonRequest { pub code: String, pub name: String, pub affects_pnl_expense: Option<bool>, pub is_active: Option<bool> }
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateWasteReasonRequest { pub code: Option<String>, pub name: Option<String>, pub affects_pnl_expense: Option<bool>, pub is_active: Option<bool> }

pub async fn list_waste_reasons(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<WasteReasonDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<WrRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM waste_reasons WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as("SELECT id, code, name, affects_pnl_expense, is_active FROM waste_reasons WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\') ORDER BY created_at DESC LIMIT $3 OFFSET $4")
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(|r| WasteReasonDto { id: r.0, code: r.1, name: r.2, affects_pnl_expense: r.3, is_active: r.4 }).collect(), page_meta(p, pp, tot), "Daftar alasan waste")))
}

pub async fn create_waste_reason(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateWasteReasonRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<WasteReasonDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, aff, act, id, tid) = (validate_text_len("code", &req.code, 40)?, validate_text_len("name", &req.name, 120)?, req.affects_pnl_expense.unwrap_or(true), req.is_active.unwrap_or(true), Uuid::now_v7(), ctx.tenant_id);
    let r: WrRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO waste_reasons (id, tenant_id, code, name, affects_pnl_expense, is_active) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id, code, name, affects_pnl_expense, is_active")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(aff).bind(act).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(WasteReasonDto { id: r.0, code: r.1, name: r.2, affects_pnl_expense: r.3, is_active: r.4 }, "Alasan waste dibuat"))))
}

pub async fn update_waste_reason(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateWasteReasonRequest>) -> AppResult<Json<ApiEnvelope<WasteReasonDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let tid = ctx.tenant_id;
    let r: Option<WrRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE waste_reasons SET code=COALESCE($3, code), name=COALESCE($4, name), affects_pnl_expense=COALESCE($5, affects_pnl_expense), is_active=COALESCE($6, is_active), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, affects_pnl_expense, is_active")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(req.affects_pnl_expense).bind(req.is_active).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Alasan waste tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(WasteReasonDto { id: r.0, code: r.1, name: r.2, affects_pnl_expense: r.3, is_active: r.4 }, "Alasan waste diperbarui")))
}

pub async fn delete_waste_reason(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE waste_reasons SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Alasan waste tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Alasan waste dihapus")))
}

// 9. Expense Categories
#[derive(Debug, Serialize, ToSchema)]
pub struct ExpenseCategoryDto { pub id: Uuid, pub code: String, pub name: String, pub default_allocation: String, pub is_cogs_excluded_operational: bool }
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateExpenseCategoryRequest { pub code: String, pub name: String, pub default_allocation: String, pub is_cogs_excluded_operational: Option<bool> }
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateExpenseCategoryRequest { pub code: Option<String>, pub name: Option<String>, pub default_allocation: Option<String>, pub is_cogs_excluded_operational: Option<bool> }

pub async fn list_expense_categories(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<MasterListQuery>) -> AppResult<Json<ApiEnvelope<Vec<ExpenseCategoryDto>>>> {
    let (p, pp, off, srch) = pg(&q);
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<EcRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM expense_categories WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as("SELECT id, code, name, default_allocation::text, is_cogs_excluded_operational FROM expense_categories WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::text IS NULL OR code ILIKE $2 ESCAPE '\\' OR name ILIKE $2 ESCAPE '\\') ORDER BY created_at DESC LIMIT $3 OFFSET $4")
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows.into_iter().map(|r| ExpenseCategoryDto { id: r.0, code: r.1, name: r.2, default_allocation: r.3, is_cogs_excluded_operational: r.4 }).collect(), page_meta(p, pp, tot), "Daftar kategori biaya")))
}

pub async fn create_expense_category(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateExpenseCategoryRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ExpenseCategoryDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, alloc, excl, id, tid) = (validate_text_len("code", &req.code, 40)?, validate_text_len("name", &req.name, 120)?, validate_enum("default_allocation", &req.default_allocation, EXPENSE_ALLOCATIONS)?, req.is_cogs_excluded_operational.unwrap_or(true), Uuid::now_v7(), ctx.tenant_id);
    let r: EcRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational) VALUES ($1,$2,$3,$4,$5::expense_allocation,$6) RETURNING id, code, name, default_allocation::text, is_cogs_excluded_operational")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&alloc).bind(excl).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(ExpenseCategoryDto { id: r.0, code: r.1, name: r.2, default_allocation: r.3, is_cogs_excluded_operational: r.4 }, "Kategori biaya dibuat"))))
}

pub async fn update_expense_category(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateExpenseCategoryRequest>) -> AppResult<Json<ApiEnvelope<ExpenseCategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let alloc = validate_opt_enum("default_allocation", req.default_allocation.as_deref(), EXPENSE_ALLOCATIONS)?;
    let tid = ctx.tenant_id;
    let r: Option<EcRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE expense_categories SET code=COALESCE($3, code), name=COALESCE($4, name), default_allocation=COALESCE($5::expense_allocation, default_allocation), is_cogs_excluded_operational=COALESCE($6, is_cogs_excluded_operational), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, default_allocation::text, is_cogs_excluded_operational")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&alloc).bind(req.is_cogs_excluded_operational).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Kategori biaya tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(ExpenseCategoryDto { id: r.0, code: r.1, name: r.2, default_allocation: r.3, is_cogs_excluded_operational: r.4 }, "Kategori biaya diperbarui")))
}

pub async fn delete_expense_category(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let in_use_rec: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM recurring_expenses WHERE tenant_id=$1 AND expense_category_id=$2 AND deleted_at IS NULL",
        )
        .bind(tid).bind(id).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        if in_use_rec.0 > 0 {
            return Err(AppError::Conflict(format!(
                "Kategori biaya masih dipakai oleh {} beban rutin aktif dan tidak dapat dihapus",
                in_use_rec.0
            )));
        }
        let res = sqlx::query("UPDATE expense_categories SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 { return Err(AppError::NotFound("Kategori biaya tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Kategori biaya dihapus")))
}
