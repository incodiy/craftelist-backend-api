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
    assert_outlet_owned, map_master_db_err, normalize_search, validate_enum, validate_non_neg_dec,
    validate_opt_enum, validate_opt_text_len, validate_text_len, COURIER_KINDS, MasterListQuery,
};
use crate::AppState;

type CourierRow = (
    Uuid,
    Option<Uuid>,
    Option<String>,
    String,
    String,
    String,
    Decimal,
    i32,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
);

const COURIER_SEL: &str = "SELECT c.id, c.outlet_id, o.name, c.code, c.name, \
    c.courier_kind::text, c.default_fee, c.estimated_minutes, \
    c.contact_name, c.contact_phone, c.vehicle_info, c.is_active \
    FROM couriers c \
    LEFT JOIN outlets o ON o.id = c.outlet_id AND o.tenant_id = c.tenant_id AND o.deleted_at IS NULL";

#[derive(Debug, Serialize, ToSchema)]
pub struct CourierDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub code: String,
    pub name: String,
    pub courier_kind: String,
    pub default_fee: String,
    pub estimated_minutes: i32,
    pub contact_name: Option<String>,
    pub contact_phone: Option<String>,
    pub vehicle_info: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateCourierRequest {
    pub outlet_id: Option<Uuid>,
    pub code: String,
    pub name: String,
    pub courier_kind: String,
    #[schema(value_type = Option<String>)]
    pub default_fee: Option<Decimal>,
    pub estimated_minutes: Option<i32>,
    pub contact_name: Option<String>,
    pub contact_phone: Option<String>,
    pub vehicle_info: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateCourierRequest {
    pub outlet_id: Option<Uuid>,
    pub clear_outlet: Option<bool>,
    pub code: Option<String>,
    pub name: Option<String>,
    pub courier_kind: Option<String>,
    #[schema(value_type = Option<String>)]
    pub default_fee: Option<Decimal>,
    pub estimated_minutes: Option<i32>,
    pub contact_name: Option<String>,
    pub contact_phone: Option<String>,
    pub vehicle_info: Option<String>,
    pub is_active: Option<bool>,
}

fn map_courier(r: CourierRow) -> CourierDto {
    CourierDto {
        id: r.0,
        outlet_id: r.1,
        outlet_name: r.2,
        code: r.3,
        name: r.4,
        courier_kind: r.5,
        default_fee: r.6.to_string(),
        estimated_minutes: r.7,
        contact_name: r.8,
        contact_phone: r.9,
        vehicle_info: r.10,
        is_active: r.11,
    }
}

fn validate_est_minutes(val: i32) -> AppResult<i32> {
    if !(0..=10080).contains(&val) {
        return Err(AppError::validation(
            "estimated_minutes",
            "Estimasi waktu antar harus antara 0 hingga 10080 menit",
        ));
    }
    Ok(val)
}

pub async fn list_couriers(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CourierDto>>>> {
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let srch = normalize_search(q.search.as_deref());
    let (tid, oid, active_only) = (ctx.tenant_id, q.outlet_id, q.active_only.unwrap_or(false));
    let (rows, tot): (Vec<CourierRow>, i64) = with_tenant_tx(
        &st.pg,
        tid,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM couriers c \
                 WHERE c.tenant_id=$1 AND c.deleted_at IS NULL \
                   AND ($2::text IS NULL OR c.name ILIKE $2 ESCAPE '\\' OR c.code ILIKE $2 ESCAPE '\\') \
                   AND ($3::uuid IS NULL OR c.outlet_id IS NULL OR c.outlet_id=$3) \
                   AND ($4::boolean = FALSE OR c.is_active=TRUE)",
            )
            .bind(tid)
            .bind(&srch)
            .bind(oid)
            .bind(active_only)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_master_db_err)?;
            let rows: Vec<CourierRow> = sqlx::query_as(&format!(
                "{COURIER_SEL} WHERE c.tenant_id=$1 AND c.deleted_at IS NULL \
                   AND ($2::text IS NULL OR c.name ILIKE $2 ESCAPE '\\' OR c.code ILIKE $2 ESCAPE '\\') \
                   AND ($3::uuid IS NULL OR c.outlet_id IS NULL OR c.outlet_id=$3) \
                   AND ($4::boolean = FALSE OR c.is_active=TRUE) \
                 ORDER BY c.is_active DESC, c.created_at DESC LIMIT $5 OFFSET $6"
            ))
            .bind(tid)
            .bind(&srch)
            .bind(oid)
            .bind(active_only)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_master_db_err)?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_courier).collect(),
        page_meta(p, pp, tot),
        "Daftar kurir & pengiriman",
    )))
}

pub async fn create_courier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateCourierRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CourierDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = validate_text_len("code", &req.code, 32)?.to_ascii_uppercase();
    let name = validate_text_len("name", &req.name, 120)?;
    let kind = validate_enum("courier_kind", &req.courier_kind, COURIER_KINDS)?;
    let fee = validate_non_neg_dec("default_fee", req.default_fee.unwrap_or(Decimal::ZERO))?;
    let est = validate_est_minutes(req.estimated_minutes.unwrap_or(0))?;
    let cname = validate_opt_text_len("contact_name", req.contact_name, 120)?;
    let cphone = validate_opt_text_len("contact_phone", req.contact_phone, 40)?;
    let vehicle = validate_opt_text_len("vehicle_info", req.vehicle_info, 80)?;
    let (act, id, tid) = (req.is_active.unwrap_or(true), Uuid::now_v7(), ctx.tenant_id);

    let r: CourierRow = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        assert_outlet_owned(&mut tx, tid, req.outlet_id).await?;
        sqlx::query(
            "INSERT INTO couriers \
                (id, tenant_id, outlet_id, code, name, courier_kind, default_fee, \
                 estimated_minutes, contact_name, contact_phone, vehicle_info, is_active) \
             VALUES ($1,$2,$3,$4,$5,$6::courier_kind_enum,$7,$8,$9,$10,$11,$12)",
        )
        .bind(id)
        .bind(tid)
        .bind(req.outlet_id)
        .bind(&code)
        .bind(&name)
        .bind(&kind)
        .bind(fee)
        .bind(est)
        .bind(&cname)
        .bind(&cphone)
        .bind(&vehicle)
        .bind(act)
        .execute(&mut *tx)
        .await
        .map_err(map_master_db_err)?;
        let row = sqlx::query_as(&format!("{COURIER_SEL} WHERE c.id=$1 AND c.tenant_id=$2"))
            .bind(id)
            .bind(tid)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_master_db_err)?;
        Ok((row, tx))
    })
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_courier(r), "Kurir ditambahkan")),
    ))
}

pub async fn update_courier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateCourierRequest>,
) -> AppResult<Json<ApiEnvelope<CourierDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let code = match req.code {
        Some(ref c) => Some(validate_text_len("code", c, 32)?.to_ascii_uppercase()),
        None => None,
    };
    let name = match req.name {
        Some(ref n) => Some(validate_text_len("name", n, 120)?),
        None => None,
    };
    let kind = validate_opt_enum("courier_kind", req.courier_kind.as_deref(), COURIER_KINDS)?;
    let fee = match req.default_fee {
        Some(f) => Some(validate_non_neg_dec("default_fee", f)?),
        None => None,
    };
    let est = match req.estimated_minutes {
        Some(m) => Some(validate_est_minutes(m)?),
        None => None,
    };
    let cname = validate_opt_text_len("contact_name", req.contact_name, 120)?;
    let cphone = validate_opt_text_len("contact_phone", req.contact_phone, 40)?;
    let vehicle = validate_opt_text_len("vehicle_info", req.vehicle_info, 80)?;
    let (clear_outlet, tid) = (req.clear_outlet.unwrap_or(false), ctx.tenant_id);

    let r: Option<CourierRow> =
        with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
            if let Some(oid) = req.outlet_id {
                assert_outlet_owned(&mut tx, tid, Some(oid)).await?;
            }
            let res = sqlx::query(
                "UPDATE couriers SET \
                   outlet_id = CASE WHEN $3 THEN NULL ELSE COALESCE($4, outlet_id) END, \
                   code = COALESCE($5, code), \
                   name = COALESCE($6, name), \
                   courier_kind = COALESCE($7::courier_kind_enum, courier_kind), \
                   default_fee = COALESCE($8, default_fee), \
                   estimated_minutes = COALESCE($9, estimated_minutes), \
                   contact_name = COALESCE($10, contact_name), \
                   contact_phone = COALESCE($11, contact_phone), \
                   vehicle_info = COALESCE($12, vehicle_info), \
                   is_active = COALESCE($13, is_active), \
                   updated_at = NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(id)
            .bind(tid)
            .bind(clear_outlet)
            .bind(req.outlet_id)
            .bind(&code)
            .bind(&name)
            .bind(&kind)
            .bind(fee)
            .bind(est)
            .bind(&cname)
            .bind(&cphone)
            .bind(&vehicle)
            .bind(req.is_active)
            .execute(&mut *tx)
            .await
            .map_err(map_master_db_err)?;
            let row = if res.rows_affected() == 0 {
                None
            } else {
                sqlx::query_as(&format!("{COURIER_SEL} WHERE c.id=$1 AND c.tenant_id=$2"))
                    .bind(id)
                    .bind(tid)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_master_db_err)?
            };
            Ok((row, tx))
        })
        .await?;
    let dto = map_courier(
        r.ok_or_else(|| AppError::NotFound("Kurir tidak ditemukan".to_owned()))?,
    );
    Ok(Json(ApiEnvelope::ok(dto, "Kurir diperbarui")))
}

pub async fn delete_courier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tid = ctx.tenant_id;
    let n = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let active_refs: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM orders \
             WHERE tenant_id=$1 AND courier_id=$2 \
               AND status NOT IN ('COMPLETED','VOIDED','REFUNDED','EXPIRED')",
        )
        .bind(tid)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_master_db_err)?;
        if active_refs.0 > 0 {
            return Err(AppError::Conflict(
                "Kurir masih terhubung ke pesanan aktif; nonaktifkan saja jika tidak dipakai lagi"
                    .to_owned(),
            ));
        }
        let res = sqlx::query(
            "UPDATE couriers SET deleted_at=NOW(), is_active=FALSE, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(tid)
        .execute(&mut *tx)
        .await
        .map_err(map_master_db_err)?;
        Ok((res.rows_affected(), tx))
    })
    .await?;
    if n == 0 {
        return Err(AppError::NotFound("Kurir tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Kurir dihapus")))
}
