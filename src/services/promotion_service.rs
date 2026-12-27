use chrono::{DateTime, Utc};
use craftelist_core::{
    compute_order_totals_with_discount, compute_promo_discount, round_scale4, OrderPricingInput,
    OrderPricingResult, PromoKind, PromoRuleInput,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PromotionDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub min_order_amount: Decimal,
    pub quota_total: Option<i32>,
    pub quota_used: i32,
    pub valid_from: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PublicPromotionDto {
    pub outlet_id: Option<Uuid>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub min_order_amount: Decimal,
    pub remaining_quota: Option<i32>,
    pub valid_until: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePromotionRequest {
    pub outlet_id: Option<Uuid>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub min_order_amount: Option<Decimal>,
    pub quota_total: Option<i32>,
    pub valid_from: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdatePromotionRequest {
    pub outlet_id: Option<Uuid>,
    pub apply_all_outlets: Option<bool>,
    pub is_active: Option<bool>,
    pub quota_total: Option<i32>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub discount_value: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub min_order_amount: Option<Decimal>,
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
}

type PromoRow = (
    Uuid,
    Option<Uuid>,
    Option<String>,
    String,
    String,
    Decimal,
    Decimal,
    Option<i32>,
    i32,
    DateTime<Utc>,
    DateTime<Utc>,
    bool,
);

fn map_promo(r: PromoRow) -> PromotionDto {
    PromotionDto {
        id: r.0,
        outlet_id: r.1,
        outlet_name: r.2,
        code: r.3,
        promo_type: r.4,
        discount_value: round_scale4(r.5),
        min_order_amount: round_scale4(r.6),
        quota_total: r.7,
        quota_used: r.8,
        valid_from: r.9,
        valid_until: r.10,
        is_active: r.11,
    }
}

async fn ensure_outlet_in_tenant(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
) -> AppResult<Option<String>> {
    let found: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    match found {
        Some((name,)) => Ok(Some(name)),
        None => Err(AppError::validation(
            "outlet_id",
            "Outlet tidak ditemukan pada tenant aktif",
        )),
    }
}

pub fn parse_promo_kind(raw: &str) -> AppResult<(&'static str, PromoKind)> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "PERCENT" => Ok(("PERCENT", PromoKind::Percent)),
        "FIXED_AMOUNT" => Ok(("FIXED_AMOUNT", PromoKind::FixedAmount)),
        "BUNDLE" => Ok(("BUNDLE", PromoKind::Bundle)),
        _ => Err(AppError::validation(
            "promo_type",
            "Tipe promo wajib PERCENT, FIXED_AMOUNT, atau BUNDLE",
        )),
    }
}

pub async fn list_promotions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    is_active: Option<bool>,
    outlet_id: Option<Uuid>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<PromotionDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM promotions p \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
           AND ($2::boolean IS NULL OR p.is_active=$2) \
           AND ($3::uuid IS NULL OR p.outlet_id IS NULL OR p.outlet_id=$3)",
    )
    .bind(tenant_id)
    .bind(is_active)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rows: Vec<PromoRow> = sqlx::query_as(
        "SELECT p.id, p.outlet_id, o.name, p.code, p.promo_type::text, p.discount_value, \
                p.min_order_amount, p.quota_total, p.quota_used, p.valid_from, p.valid_until, p.is_active \
         FROM promotions p \
         LEFT JOIN outlets o ON o.id = p.outlet_id AND o.deleted_at IS NULL \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
           AND ($2::boolean IS NULL OR p.is_active=$2) \
           AND ($3::uuid IS NULL OR p.outlet_id IS NULL OR p.outlet_id=$3) \
         ORDER BY p.created_at DESC \
         LIMIT $4 OFFSET $5",
    )
    .bind(tenant_id)
    .bind(is_active)
    .bind(outlet_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((rows.into_iter().map(map_promo).collect(), total))
}

pub async fn list_public_promotions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<Vec<PublicPromotionDto>> {
    type PubPromoRow = (Option<Uuid>, String, String, Decimal, Decimal, Option<i32>, i32, DateTime<Utc>);
    let rows: Vec<PubPromoRow> = sqlx::query_as(
        "SELECT outlet_id, code, promo_type::text, discount_value, min_order_amount, \
                quota_total, quota_used, valid_until \
         FROM promotions \
         WHERE tenant_id=$1 AND deleted_at IS NULL AND is_active=TRUE \
           AND ($2::uuid IS NULL OR outlet_id IS NULL OR outlet_id=$2) \
           AND valid_from <= NOW() AND valid_until >= NOW() \
           AND (quota_total IS NULL OR quota_used < quota_total) \
         ORDER BY valid_until ASC \
         LIMIT 50",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| PublicPromotionDto {
            outlet_id: r.0,
            code: r.1,
            promo_type: r.2,
            discount_value: round_scale4(r.3),
            min_order_amount: round_scale4(r.4),
            remaining_quota: r.5.map(|qt| (qt - r.6).max(0)),
            valid_until: r.7,
        })
        .collect())
}

pub async fn create_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreatePromotionRequest,
) -> AppResult<PromotionDto> {
    let code = req.code.trim().to_ascii_uppercase();
    if code.len() < 3 || code.len() > 60 {
        return Err(AppError::validation(
            "code",
            "Kode promo wajib 3–60 karakter",
        ));
    }
    let (ptype, kind) = parse_promo_kind(&req.promo_type)?;
    if req.discount_value <= Decimal::ZERO {
        return Err(AppError::validation(
            "discount_value",
            "Nilai diskon wajib lebih besar dari 0",
        ));
    }
    if kind == PromoKind::Percent && req.discount_value > Decimal::from(100) {
        return Err(AppError::validation(
            "discount_value",
            "Diskon persen maksimal 100%",
        ));
    }
    let min_ord = round_scale4(req.min_order_amount.unwrap_or(Decimal::ZERO));
    if min_ord < Decimal::ZERO {
        return Err(AppError::validation(
            "min_order_amount",
            "Minimum belanja tidak boleh negatif",
        ));
    }
    if req.valid_until <= req.valid_from {
        return Err(AppError::validation(
            "valid_until",
            "Tanggal berakhir promo wajib setelah tanggal mulai",
        ));
    }
    if let Some(qt) = req.quota_total {
        if qt <= 0 {
            return Err(AppError::validation(
                "quota_total",
                "Kuota promo wajib lebih dari 0 bila diisi",
            ));
        }
    }

    let outlet_name = match req.outlet_id {
        Some(oid) => ensure_outlet_in_tenant(tx, tenant_id, oid).await?,
        None => None,
    };

    let id = Uuid::now_v7();
    let row: PromoRow = sqlx::query_as(
        "INSERT INTO promotions \
            (id, tenant_id, outlet_id, code, promo_type, discount_value, min_order_amount, \
             quota_total, quota_used, valid_from, valid_until, is_active) \
         VALUES ($1,$2,$3,$4,$5::promo_type,$6,$7,$8,0,$9,$10,$11) \
         RETURNING id, outlet_id, NULL::text, code, promo_type::text, discount_value, \
                   min_order_amount, quota_total, quota_used, valid_from, valid_until, is_active",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(&code)
    .bind(ptype)
    .bind(round_scale4(req.discount_value))
    .bind(min_ord)
    .bind(req.quota_total)
    .bind(req.valid_from)
    .bind(req.valid_until)
    .bind(req.is_active.unwrap_or(true))
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
            AppError::Conflict(format!("Kode promo '{code}' sudah terdaftar"))
        }
        _ => map_db_err(e),
    })?;

    let mut dto = map_promo(row);
    dto.outlet_name = outlet_name;
    Ok(dto)
}

pub async fn update_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promo_id: Uuid,
    req: &UpdatePromotionRequest,
) -> AppResult<PromotionDto> {
    if let Some(dv) = req.discount_value {
        if dv <= Decimal::ZERO {
            return Err(AppError::validation(
                "discount_value",
                "Nilai diskon wajib lebih besar dari 0",
            ));
        }
    }
    let apply_all = req.apply_all_outlets.unwrap_or(false);
    if !apply_all {
        if let Some(oid) = req.outlet_id {
            ensure_outlet_in_tenant(tx, tenant_id, oid).await?;
        }
    }
    let row: Option<PromoRow> = sqlx::query_as(
        "UPDATE promotions p SET \
            outlet_id = CASE WHEN $9::boolean THEN NULL ELSE COALESCE($10, p.outlet_id) END, \
            is_active = COALESCE($3, p.is_active), \
            quota_total = COALESCE($4, p.quota_total), \
            discount_value = COALESCE($5, p.discount_value), \
            min_order_amount = COALESCE($6, p.min_order_amount), \
            valid_from = COALESCE($7, p.valid_from), \
            valid_until = COALESCE($8, p.valid_until), \
            updated_at = NOW() \
         WHERE p.id=$1 AND p.tenant_id=$2 AND p.deleted_at IS NULL \
         RETURNING p.id, p.outlet_id, \
                   (SELECT o.name FROM outlets o WHERE o.id = p.outlet_id AND o.deleted_at IS NULL), \
                   p.code, p.promo_type::text, p.discount_value, p.min_order_amount, \
                   p.quota_total, p.quota_used, p.valid_from, p.valid_until, p.is_active",
    )
    .bind(promo_id)
    .bind(tenant_id)
    .bind(req.is_active)
    .bind(req.quota_total)
    .bind(req.discount_value.map(round_scale4))
    .bind(req.min_order_amount.map(round_scale4))
    .bind(req.valid_from)
    .bind(req.valid_until)
    .bind(apply_all)
    .bind(req.outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    row.map(map_promo)
        .ok_or_else(|| AppError::NotFound("Promo tidak ditemukan".to_owned()))
}

pub async fn delete_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promo_id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE promotions SET deleted_at=NOW(), is_active=FALSE, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(promo_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Promo tidak ditemukan".to_owned()));
    }
    Ok(())
}

/// Atomically locks a promotion row (`FOR UPDATE`), validates outlet/window/quota/min-order/bundle qty,
/// increments `quota_used`, and computes server-authoritative order totals via `craftelist-core`.
pub async fn redeem_promo_and_price_order_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_outlet_id: Uuid,
    promo_code: Option<&str>,
    total_item_qty: Decimal,
    pricing_input: OrderPricingInput,
) -> AppResult<OrderPricingResult> {
    let trimmed = promo_code.map(str::trim).filter(|s| !s.is_empty());
    let Some(code_raw) = trimmed else {
        return Ok(compute_order_totals_with_discount(
            pricing_input,
            Decimal::ZERO,
        ));
    };
    let code = code_raw.to_ascii_uppercase();

    let row: Option<PromoRow> = sqlx::query_as(
        "SELECT id, outlet_id, NULL::text, code, promo_type::text, discount_value, min_order_amount, \
                quota_total, quota_used, valid_from, valid_until, is_active \
         FROM promotions \
         WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL \
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(&code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let Some(p) = row else {
        return Err(AppError::Conflict(format!(
            "Kode promo '{code}' tidak ditemukan atau tidak aktif"
        )));
    };
    if let Some(promo_outlet) = p.1 {
        if promo_outlet != order_outlet_id {
            return Err(AppError::Conflict(format!(
                "Kode promo '{code}' tidak berlaku untuk outlet ini"
            )));
        }
    }
    let now = Utc::now();
    if !p.11 || now < p.9 || now > p.10 {
        return Err(AppError::Conflict(format!(
            "Kode promo '{code}' sudah tidak berlaku atau di luar periode aktif"
        )));
    }
    if let Some(qt) = p.7 {
        if p.8 >= qt {
            return Err(AppError::Conflict(format!(
                "Kuota kode promo '{code}' sudah habis"
            )));
        }
    }
    if pricing_input.subtotal < p.6 {
        return Err(AppError::Conflict(format!(
            "Minimum belanja untuk promo '{code}' adalah Rp {}",
            round_scale4(p.6)
        )));
    }
    let (_, kind) = parse_promo_kind(&p.4)?;
    if kind == PromoKind::Bundle && total_item_qty < Decimal::from(2) {
        return Err(AppError::Conflict(format!(
            "Promo bundling '{code}' membutuhkan minimal 2 unit produk"
        )));
    }

    let discount = compute_promo_discount(
        pricing_input.subtotal,
        PromoRuleInput {
            kind,
            discount_value: p.5,
            min_order_amount: p.6,
            total_item_qty,
        },
    );

    sqlx::query("UPDATE promotions SET quota_used = quota_used + 1, updated_at = NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(p.0)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

    Ok(compute_order_totals_with_discount(pricing_input, discount))
}
