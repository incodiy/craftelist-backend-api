use axum::extract::{Path, Query, State};
use axum::Json;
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

type SupplierRow = (Uuid, String, String, Option<String>, Option<String>, Option<String>, i32);
type WasteReasonRow = (Uuid, String, String, bool, bool);
type PaymentMethodRow = (Uuid, String, String, String, bool, bool, bool);
type ExpenseCategoryRow = (Uuid, String, String, String);

// 6. Suppliers
#[derive(Debug, Serialize, ToSchema)]
pub struct SupplierDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub contact_name: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub default_payment_terms_days: i32,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertSupplierRequest {
    pub code: String,
    pub name: String,
    pub contact_name: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub default_payment_terms_days: Option<i32>,
}

fn map_supplier(r: SupplierRow) -> SupplierDto {
    SupplierDto {
        id: r.0,
        code: r.1,
        name: r.2,
        contact_name: r.3,
        phone: r.4,
        address: r.5,
        default_payment_terms_days: r.6,
    }
}

pub async fn list_suppliers(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<SupplierDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<SupplierRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM suppliers WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, code, name, contact_name, phone, address, default_payment_terms_days FROM suppliers WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_supplier).collect(),
        page_meta(p, pp, tot),
        "Daftar pemasok",
    )))
}

pub async fn create_supplier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertSupplierRequest>,
) -> AppResult<Json<ApiEnvelope<SupplierDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, terms, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.default_payment_terms_days.unwrap_or(0),
        Uuid::now_v7(),
    );
    let r: SupplierRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO suppliers (id, tenant_id, code, name, contact_name, phone, address, default_payment_terms_days) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id, code, name, contact_name, phone, address, default_payment_terms_days").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(req.contact_name).bind(req.phone).bind(req.address).bind(terms).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(map_supplier(r), "Pemasok dibuat")))
}

pub async fn update_supplier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertSupplierRequest>,
) -> AppResult<Json<ApiEnvelope<SupplierDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name) = (non_empty("code", &req.code)?, non_empty("name", &req.name)?);
    let r: Option<SupplierRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE suppliers SET code=$3, name=$4, contact_name=COALESCE($5, contact_name), phone=COALESCE($6, phone), address=COALESCE($7, address), default_payment_terms_days=COALESCE($8, default_payment_terms_days), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, contact_name, phone, address, default_payment_terms_days").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(req.contact_name).bind(req.phone).bind(req.address).bind(req.default_payment_terms_days).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Pemasok tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_supplier(r), "Pemasok diperbarui")))
}

pub async fn delete_supplier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE suppliers SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Pemasok tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Pemasok dihapus")))
}

// 7. Waste Reasons
#[derive(Debug, Serialize, ToSchema)]
pub struct WasteReasonDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub affects_pnl_expense: bool,
    pub is_active: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertWasteReasonRequest {
    pub code: String,
    pub name: String,
    pub affects_pnl_expense: Option<bool>,
    pub is_active: Option<bool>,
}

pub async fn list_waste_reasons(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<WasteReasonDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<WasteReasonRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM waste_reasons WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, code, name, affects_pnl_expense, is_active FROM waste_reasons WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| WasteReasonDto {
                id: r.0,
                code: r.1,
                name: r.2,
                affects_pnl_expense: r.3,
                is_active: r.4,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar alasan waste",
    )))
}

pub async fn create_waste_reason(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertWasteReasonRequest>,
) -> AppResult<Json<ApiEnvelope<WasteReasonDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, aff, act, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.affects_pnl_expense.unwrap_or(true),
        req.is_active.unwrap_or(true),
        Uuid::now_v7(),
    );
    let r: WasteReasonRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO waste_reasons (id, tenant_id, code, name, affects_pnl_expense, is_active) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id, code, name, affects_pnl_expense, is_active").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(aff).bind(act).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        WasteReasonDto {
            id: r.0,
            code: r.1,
            name: r.2,
            affects_pnl_expense: r.3,
            is_active: r.4,
        },
        "Alasan waste dibuat",
    )))
}

pub async fn update_waste_reason(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertWasteReasonRequest>,
) -> AppResult<Json<ApiEnvelope<WasteReasonDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, aff, act) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.affects_pnl_expense.unwrap_or(true),
        req.is_active.unwrap_or(true),
    );
    let r: Option<WasteReasonRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE waste_reasons SET code=$3, name=$4, affects_pnl_expense=$5, is_active=$6, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, affects_pnl_expense, is_active").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(aff).bind(act).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Alasan waste tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        WasteReasonDto {
            id: r.0,
            code: r.1,
            name: r.2,
            affects_pnl_expense: r.3,
            is_active: r.4,
        },
        "Alasan waste diperbarui",
    )))
}

pub async fn delete_waste_reason(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE waste_reasons SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound(
            "Alasan waste tidak ditemukan".to_owned(),
        ));
    }
    Ok(Json(ApiEnvelope::ok((), "Alasan waste dihapus")))
}

// 8. Payment Methods
#[derive(Debug, Serialize, ToSchema)]
pub struct PaymentMethodDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub is_offline_allowed: bool,
    pub requires_manual_verification: bool,
    pub is_active: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertPaymentMethodRequest {
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub is_offline_allowed: Option<bool>,
    pub requires_manual_verification: Option<bool>,
    pub is_active: Option<bool>,
}

fn map_payment_method(r: PaymentMethodRow) -> PaymentMethodDto {
    PaymentMethodDto {
        id: r.0,
        code: r.1,
        name: r.2,
        channel_type: r.3,
        is_offline_allowed: r.4,
        requires_manual_verification: r.5,
        is_active: r.6,
    }
}

pub async fn list_payment_methods(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PaymentMethodDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<PaymentMethodRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM payment_methods WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, code, name, channel_type::text, is_offline_allowed, requires_manual_verification, is_active FROM payment_methods WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_payment_method).collect(),
        page_meta(p, pp, tot),
        "Daftar metode bayar",
    )))
}

pub async fn create_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertPaymentMethodRequest>,
) -> AppResult<Json<ApiEnvelope<PaymentMethodDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, ch, off, man, act, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.channel_type.trim().to_uppercase(),
        req.is_offline_allowed.unwrap_or(false),
        req.requires_manual_verification.unwrap_or(false),
        req.is_active.unwrap_or(true),
        Uuid::now_v7(),
    );
    let r: PaymentMethodRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) VALUES ($1,$2,$3,$4,$5::payment_channel_type,$6,$7,$8) RETURNING id, code, name, channel_type::text, is_offline_allowed, requires_manual_verification, is_active").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&ch).bind(off).bind(man).bind(act).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        map_payment_method(r),
        "Metode bayar dibuat",
    )))
}

pub async fn update_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertPaymentMethodRequest>,
) -> AppResult<Json<ApiEnvelope<PaymentMethodDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, ch, off, man, act) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.channel_type.trim().to_uppercase(),
        req.is_offline_allowed.unwrap_or(false),
        req.requires_manual_verification.unwrap_or(false),
        req.is_active.unwrap_or(true),
    );
    let r: Option<PaymentMethodRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE payment_methods SET code=$3, name=$4, channel_type=$5::payment_channel_type, is_offline_allowed=$6, requires_manual_verification=$7, is_active=$8, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, channel_type::text, is_offline_allowed, requires_manual_verification, is_active").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&ch).bind(off).bind(man).bind(act).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Metode bayar tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        map_payment_method(r),
        "Metode bayar diperbarui",
    )))
}

pub async fn delete_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE payment_methods SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound(
            "Metode bayar tidak ditemukan".to_owned(),
        ));
    }
    Ok(Json(ApiEnvelope::ok((), "Metode bayar dihapus")))
}

// 9. Expense Categories
#[derive(Debug, Serialize, ToSchema)]
pub struct ExpenseCategoryDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub default_allocation: String,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertExpenseCategoryRequest {
    pub code: String,
    pub name: String,
    pub default_allocation: String,
}

pub async fn list_expense_categories(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ExpenseCategoryDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<ExpenseCategoryRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM expense_categories WHERE tenant_id = $1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query_as("SELECT id, code, name, default_allocation::text FROM expense_categories WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| ExpenseCategoryDto {
                id: r.0,
                code: r.1,
                name: r.2,
                default_allocation: r.3,
            })
            .collect(),
        page_meta(p, pp, tot),
        "Daftar kategori biaya",
    )))
}

pub async fn create_expense_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertExpenseCategoryRequest>,
) -> AppResult<Json<ApiEnvelope<ExpenseCategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, alloc, id) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.default_allocation.trim().to_uppercase(),
        Uuid::now_v7(),
    );
    let r: ExpenseCategoryRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation) VALUES ($1,$2,$3,$4,$5::expense_allocation) RETURNING id, code, name, default_allocation::text").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&alloc).fetch_one(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        ExpenseCategoryDto {
            id: r.0,
            code: r.1,
            name: r.2,
            default_allocation: r.3,
        },
        "Kategori biaya dibuat",
    )))
}

pub async fn update_expense_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpsertExpenseCategoryRequest>,
) -> AppResult<Json<ApiEnvelope<ExpenseCategoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, alloc) = (
        non_empty("code", &req.code)?,
        non_empty("name", &req.name)?,
        req.default_allocation.trim().to_uppercase(),
    );
    let r: Option<ExpenseCategoryRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE expense_categories SET code=$3, name=$4, default_allocation=$5::expense_allocation, updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id, code, name, default_allocation::text").bind(id).bind(ctx.tenant_id).bind(&code).bind(&name).bind(&alloc).fetch_optional(&mut *tx).await?;
        Ok((row, tx))
    }).await?;
    let r = r.ok_or_else(|| AppError::NotFound("Kategori biaya tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        ExpenseCategoryDto {
            id: r.0,
            code: r.1,
            name: r.2,
            default_allocation: r.3,
        },
        "Kategori biaya diperbarui",
    )))
}

pub async fn delete_expense_category(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE expense_categories SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(id).bind(ctx.tenant_id).execute(&mut *tx).await?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound(
            "Kategori biaya tidak ditemukan".to_owned(),
        ));
    }
    Ok(Json(ApiEnvelope::ok((), "Kategori biaya dihapus")))
}
