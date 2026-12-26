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
    assert_qris_asset_owned, map_master_db_err, normalize_search, validate_enum,
    validate_opt_enum, validate_opt_text_len, validate_text_len, MasterListQuery,
    PAYMENT_CHANNELS,
};
use crate::AppState;

type PmRow = (
    Uuid,
    String,
    String,
    String,
    bool,
    bool,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    bool,
);

const PM_SEL: &str = "SELECT pm.id, pm.code, pm.name, pm.channel_type::text, \
    pm.is_offline_allowed, pm.requires_manual_verification, pm.account_number, \
    pm.account_holder, pm.static_qris_asset_id, m.public_url, pm.is_active \
    FROM payment_methods pm \
    LEFT JOIN public_media_assets m ON m.id = pm.static_qris_asset_id AND m.tenant_id = pm.tenant_id";

#[derive(Debug, Serialize, ToSchema)]
pub struct PaymentMethodDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub is_offline_allowed: bool,
    pub requires_manual_verification: bool,
    pub account_number: Option<String>,
    pub account_holder: Option<String>,
    pub static_qris_asset_id: Option<Uuid>,
    pub static_qris_public_url: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreatePaymentMethodRequest {
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub is_offline_allowed: Option<bool>,
    pub requires_manual_verification: Option<bool>,
    pub account_number: Option<String>,
    pub account_holder: Option<String>,
    pub static_qris_asset_id: Option<Uuid>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdatePaymentMethodRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub channel_type: Option<String>,
    pub is_offline_allowed: Option<bool>,
    pub requires_manual_verification: Option<bool>,
    pub account_number: Option<String>,
    pub account_holder: Option<String>,
    pub static_qris_asset_id: Option<Uuid>,
    pub clear_static_qris: Option<bool>,
    pub is_active: Option<bool>,
}

fn map_pm(r: PmRow) -> PaymentMethodDto {
    PaymentMethodDto {
        id: r.0,
        code: r.1,
        name: r.2,
        channel_type: r.3,
        is_offline_allowed: r.4,
        requires_manual_verification: r.5,
        account_number: r.6,
        account_holder: r.7,
        static_qris_asset_id: r.8,
        static_qris_public_url: r.9,
        is_active: r.10,
    }
}

pub async fn list_payment_methods(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PaymentMethodDto>>>> {
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let srch = normalize_search(q.search.as_deref());
    let tid = ctx.tenant_id;
    let (rows, tot): (Vec<PmRow>, i64) = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let tot: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM payment_methods pm WHERE pm.tenant_id=$1 AND pm.deleted_at IS NULL AND ($2::text IS NULL OR pm.code ILIKE $2 ESCAPE '\\' OR pm.name ILIKE $2 ESCAPE '\\')")
            .bind(tid).bind(&srch).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        let rows = sqlx::query_as(&format!("{PM_SEL} WHERE pm.tenant_id=$1 AND pm.deleted_at IS NULL AND ($2::text IS NULL OR pm.code ILIKE $2 ESCAPE '\\' OR pm.name ILIKE $2 ESCAPE '\\') ORDER BY pm.created_at DESC LIMIT $3 OFFSET $4"))
            .bind(tid).bind(&srch).bind(i64::from(pp)).bind(i64::from(off)).fetch_all(&mut *tx).await.map_err(map_master_db_err)?;
        Ok(((rows, tot.0), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_pm).collect(),
        page_meta(p, pp, tot),
        "Daftar metode bayar",
    )))
}

pub async fn get_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PaymentMethodDto>>> {
    let tid = ctx.tenant_id;
    let r: Option<PmRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let row = sqlx::query_as(&format!("{PM_SEL} WHERE pm.id=$1 AND pm.tenant_id=$2 AND pm.deleted_at IS NULL"))
            .bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        map_pm(r.ok_or_else(|| AppError::NotFound("Metode bayar tidak ditemukan".to_owned()))?),
        "Detail metode bayar",
    )))
}

pub async fn create_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePaymentMethodRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PaymentMethodDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let (code, name, ch) = (
        validate_text_len("code", &req.code, 40)?,
        validate_text_len("name", &req.name, 120)?,
        validate_enum("channel_type", &req.channel_type, PAYMENT_CHANNELS)?,
    );
    let acc_no = validate_opt_text_len("account_number", req.account_number, 80)?.filter(|s| !s.is_empty());
    let acc_holder = validate_opt_text_len("account_holder", req.account_holder, 120)?.filter(|s| !s.is_empty());
    let (off, man, act, id, tid) = (
        req.is_offline_allowed.unwrap_or(false),
        req.requires_manual_verification.unwrap_or(false),
        req.is_active.unwrap_or(true),
        Uuid::now_v7(),
        ctx.tenant_id,
    );
    let r: PmRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_qris_asset_owned(&mut tx, tid, req.static_qris_asset_id).await?;
        sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, account_number, account_holder, static_qris_asset_id, is_active) VALUES ($1,$2,$3,$4,$5::payment_channel_type,$6,$7,$8,$9,$10,$11)")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&ch).bind(off).bind(man)
            .bind(&acc_no).bind(&acc_holder).bind(req.static_qris_asset_id).bind(act)
            .execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{PM_SEL} WHERE pm.id=$1 AND pm.tenant_id=$2")).bind(id).bind(tid).fetch_one(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((row, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_pm(r), "Metode bayar dibuat"))))
}

pub async fn update_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdatePaymentMethodRequest>,
) -> AppResult<Json<ApiEnvelope<PaymentMethodDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code { Some(ref c) => Some(validate_text_len("code", c, 40)?), None => None };
    let name = match req.name { Some(ref n) => Some(validate_text_len("name", n, 120)?), None => None };
    let ch = validate_opt_enum("channel_type", req.channel_type.as_deref(), PAYMENT_CHANNELS)?;
    let acc_no = validate_opt_text_len("account_number", req.account_number, 80)?;
    let acc_holder = validate_opt_text_len("account_holder", req.account_holder, 120)?;
    let (clear_qris, tid) = (req.clear_static_qris.unwrap_or(false), ctx.tenant_id);
    let r: Option<PmRow> = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_qris_asset_owned(&mut tx, tid, req.static_qris_asset_id).await?;
        let res = sqlx::query("UPDATE payment_methods SET code=COALESCE($3, code), name=COALESCE($4, name), channel_type=COALESCE($5::payment_channel_type, channel_type), is_offline_allowed=COALESCE($6, is_offline_allowed), requires_manual_verification=COALESCE($7, requires_manual_verification), account_number=CASE WHEN $8::text IS NOT NULL THEN NULLIF($8,'') ELSE account_number END, account_holder=CASE WHEN $9::text IS NOT NULL THEN NULLIF($9,'') ELSE account_holder END, static_qris_asset_id=CASE WHEN $10 THEN NULL ELSE COALESCE($11, static_qris_asset_id) END, is_active=COALESCE($12, is_active), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).bind(&code).bind(&name).bind(&ch)
            .bind(req.is_offline_allowed).bind(req.requires_manual_verification)
            .bind(&acc_no).bind(&acc_holder).bind(clear_qris).bind(req.static_qris_asset_id)
            .bind(req.is_active).execute(&mut *tx).await.map_err(map_master_db_err)?;
        let row = if res.rows_affected() == 0 { None } else { sqlx::query_as(&format!("{PM_SEL} WHERE pm.id=$1 AND pm.tenant_id=$2")).bind(id).bind(tid).fetch_optional(&mut *tx).await.map_err(map_master_db_err)? };
        Ok((row, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        map_pm(r.ok_or_else(|| AppError::NotFound("Metode bayar tidak ditemukan".to_owned()))?),
        "Metode bayar diperbarui",
    )))
}

pub async fn delete_payment_method(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query("UPDATE payment_methods SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL")
            .bind(id).bind(tid).execute(&mut *tx).await.map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    }).await?;
    if n == 0 {
        return Err(AppError::NotFound("Metode bayar tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Metode bayar dihapus")))
}
