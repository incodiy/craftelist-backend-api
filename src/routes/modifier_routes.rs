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
use crate::routes::master_routes::{non_empty, page_meta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::{map_db_err, parse_dec, parse_pos_dec};
use crate::AppState;

type GroupRow = (Uuid, String, String, i32, i32, bool);
type ModRow = (
    Uuid,
    Uuid,
    String,
    Decimal,
    Option<Uuid>,
    Option<Decimal>,
    Option<String>,
);

#[derive(Debug, Serialize, ToSchema)]
pub struct ModifierGroupDto {
    pub id: Uuid,
    pub name: String,
    pub selection_mode: String,
    pub min_select: i32,
    pub max_select: i32,
    pub is_required: bool,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertModifierGroupRequest {
    pub name: String,
    pub selection_mode: String,
    pub min_select: Option<i32>,
    pub max_select: Option<i32>,
    pub is_required: Option<bool>,
}
#[derive(Debug, Deserialize)]
pub struct ModifierListQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub modifier_group_id: Option<Uuid>,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct ModifierDto {
    pub id: Uuid,
    pub modifier_group_id: Uuid,
    pub name: String,
    pub price_delta: String,
    pub linked_inventory_item_id: Option<Uuid>,
    pub linked_qty_base: Option<String>,
    pub deduction_trigger: Option<String>,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertModifierRequest {
    pub modifier_group_id: Uuid,
    pub name: String,
    pub price_delta: String,
    pub linked_inventory_item_id: Option<Uuid>,
    pub linked_qty_base: Option<String>,
    pub deduction_trigger: Option<String>,
}

fn map_group(r: GroupRow) -> ModifierGroupDto {
    ModifierGroupDto {
        id: r.0,
        name: r.1,
        selection_mode: r.2,
        min_select: r.3,
        max_select: r.4,
        is_required: r.5,
    }
}
fn map_mod(r: ModRow) -> ModifierDto {
    ModifierDto {
        id: r.0,
        modifier_group_id: r.1,
        name: r.2,
        price_delta: r.3.to_string(),
        linked_inventory_item_id: r.4,
        linked_qty_base: r.5.map(|v| v.to_string()),
        deduction_trigger: r.6,
    }
}
fn validate_mode(raw: &str) -> AppResult<String> {
    let m = raw.trim().to_ascii_uppercase();
    if m == "SINGLE" || m == "MULTI" {
        Ok(m)
    } else {
        Err(AppError::validation(
            "selection_mode",
            "Mode seleksi harus SINGLE atau MULTI",
        ))
    }
}
fn validate_inv_link(
    item_id: Option<Uuid>,
    qty_raw: Option<&str>,
    trg_raw: Option<&str>,
) -> AppResult<(Option<Uuid>, Option<Decimal>, Option<String>)> {
    let q = qty_raw.map(str::trim).filter(|s| !s.is_empty());
    let t = trg_raw
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    match (item_id, q, t) {
        (None, None, None) => Ok((None, None, None)),
        (Some(id), Some(qv), Some(tv)) => {
            if tv != "ON_PRODUCTION" && tv != "ON_SALE_FULFILLMENT" {
                return Err(AppError::validation("deduction_trigger", "Trigger pengurangan harus ON_PRODUCTION atau ON_SALE_FULFILLMENT"));
            }
            Ok((Some(id), Some(parse_pos_dec("linked_qty_base", qv)?), Some(tv)))
        }
        _ => Err(AppError::validation("linked_inventory_item_id", "Tautan stok wajib mengisi item, kuantitas (>0), dan deduction_trigger sekaligus atau kosong semua")),
    }
}

pub async fn list_modifier_groups(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ModifierGroupDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<GroupRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM modifier_groups WHERE tenant_id=$1 AND deleted_at IS NULL").bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;
        let rows = sqlx::query_as("SELECT id,name,selection_mode::text,min_select,max_select,is_required FROM modifier_groups WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT $2 OFFSET $3").bind(ctx.tenant_id).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_group).collect(),
        page_meta(p, pp, tot),
        "Daftar grup modifier",
    )))
}

pub async fn create_modifier_group(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertModifierGroupRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ModifierGroupDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, mode) = (
        non_empty("name", &req.name)?,
        validate_mode(&req.selection_mode)?,
    );
    let (min_s, max_s, is_req, id) = (
        req.min_select.unwrap_or(0),
        req.max_select.unwrap_or(1),
        req.is_required.unwrap_or(false),
        Uuid::now_v7(),
    );
    if min_s < 0 || max_s < min_s {
        return Err(AppError::validation(
            "max_select",
            "max_select harus >= min_select (>= 0)",
        ));
    }
    let r: GroupRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO modifier_groups (id,tenant_id,name,selection_mode,min_select,max_select,is_required) VALUES ($1,$2,$3,$4::modifier_selection_mode,$5,$6,$7) RETURNING id,name,selection_mode::text,min_select,max_select,is_required")
            .bind(id).bind(ctx.tenant_id).bind(&name).bind(&mode).bind(min_s).bind(max_s).bind(is_req).fetch_one(&mut *tx).await.map_err(map_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_group(r), "Grup modifier dibuat")),
    ))
}

pub async fn update_modifier_group(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(group_id): Path<Uuid>,
    Json(req): Json<UpsertModifierGroupRequest>,
) -> AppResult<Json<ApiEnvelope<ModifierGroupDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (name, mode) = (
        non_empty("name", &req.name)?,
        validate_mode(&req.selection_mode)?,
    );
    let (min_s, max_s, is_req) = (
        req.min_select.unwrap_or(0),
        req.max_select.unwrap_or(1),
        req.is_required.unwrap_or(false),
    );
    if min_s < 0 || max_s < min_s {
        return Err(AppError::validation(
            "max_select",
            "max_select harus >= min_select (>= 0)",
        ));
    }
    let r: Option<GroupRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE modifier_groups SET name=$3,selection_mode=$4::modifier_selection_mode,min_select=$5,max_select=$6,is_required=$7,updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id,name,selection_mode::text,min_select,max_select,is_required")
            .bind(group_id).bind(ctx.tenant_id).bind(&name).bind(&mode).bind(min_s).bind(max_s).bind(is_req).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        Ok((row, tx))
    }).await?;
    let Some(row) = r else {
        return Err(AppError::NotFound(
            "Grup modifier tidak ditemukan".to_owned(),
        ));
    };
    Ok(Json(ApiEnvelope::ok(
        map_group(row),
        "Grup modifier diperbarui",
    )))
}

pub async fn delete_modifier_group(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(group_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE modifier_groups SET deleted_at=NOW(),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(group_id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound(
            "Grup modifier tidak ditemukan".to_owned(),
        ));
    }
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Grup modifier dihapus",
    )))
}

pub async fn list_modifiers(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ModifierListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ModifierDto>>>> {
    let (p, pp) = (
        q.page.unwrap_or(1).max(1),
        q.per_page.unwrap_or(20).clamp(1, 100),
    );
    let off = (p - 1) * pp;
    let gid = q.modifier_group_id;
    let (rows, tot): (Vec<ModRow>, i64) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM product_modifiers WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR modifier_group_id=$2)").bind(ctx.tenant_id).bind(gid).fetch_one(&mut *tx).await.map_err(map_db_err)?;
        let rows = sqlx::query_as("SELECT id,modifier_group_id,name,price_delta,linked_inventory_item_id,linked_qty_base,deduction_trigger::text FROM product_modifiers WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR modifier_group_id=$2) ORDER BY created_at DESC LIMIT $3 OFFSET $4").bind(ctx.tenant_id).bind(gid).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_mod).collect(),
        page_meta(p, pp, tot),
        "Daftar modifier",
    )))
}

pub async fn create_modifier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertModifierRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ModifierDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let name = non_empty("name", &req.name)?;
    let delta = parse_dec("price_delta", &req.price_delta)?;
    let (item_id, qty, trg) = validate_inv_link(
        req.linked_inventory_item_id,
        req.linked_qty_base.as_deref(),
        req.deduction_trigger.as_deref(),
    )?;
    let id = Uuid::now_v7();
    let r: ModRow = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("INSERT INTO product_modifiers (id,tenant_id,modifier_group_id,name,price_delta,linked_inventory_item_id,linked_qty_base,deduction_trigger) VALUES ($1,$2,$3,$4,$5,$6,$7,$8::modifier_deduction_trigger) RETURNING id,modifier_group_id,name,price_delta,linked_inventory_item_id,linked_qty_base,deduction_trigger::text")
            .bind(id).bind(ctx.tenant_id).bind(req.modifier_group_id).bind(&name).bind(delta).bind(item_id).bind(qty).bind(trg).fetch_one(&mut *tx).await.map_err(map_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_mod(r), "Modifier dibuat")),
    ))
}

pub async fn update_modifier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(modifier_id): Path<Uuid>,
    Json(req): Json<UpsertModifierRequest>,
) -> AppResult<Json<ApiEnvelope<ModifierDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let name = non_empty("name", &req.name)?;
    let delta = parse_dec("price_delta", &req.price_delta)?;
    let (item_id, qty, trg) = validate_inv_link(
        req.linked_inventory_item_id,
        req.linked_qty_base.as_deref(),
        req.deduction_trigger.as_deref(),
    )?;
    let r: Option<ModRow> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as("UPDATE product_modifiers SET modifier_group_id=$3,name=$4,price_delta=$5,linked_inventory_item_id=$6,linked_qty_base=$7,deduction_trigger=$8::modifier_deduction_trigger,updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING id,modifier_group_id,name,price_delta,linked_inventory_item_id,linked_qty_base,deduction_trigger::text")
            .bind(modifier_id).bind(ctx.tenant_id).bind(req.modifier_group_id).bind(&name).bind(delta).bind(item_id).bind(qty).bind(trg).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        Ok((row, tx))
    }).await?;
    let Some(row) = r else {
        return Err(AppError::NotFound("Modifier tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(map_mod(row), "Modifier diperbarui")))
}

pub async fn delete_modifier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(modifier_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let n = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE product_modifiers SET deleted_at=NOW(),updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL").bind(modifier_id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Modifier tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Modifier dihapus",
    )))
}
