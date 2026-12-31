use chrono::{DateTime, Utc};
use craftelist_core::{round_scale4, PromoKind};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::promotion_ops_service::{log_promo_audit_in_tx, PromoCodeCheckDto};
pub use crate::services::promotion_redeem_service::redeem_promo_and_price_order_in_tx;
pub use crate::services::promotion_types::*;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(sqlx::FromRow)]
struct PromoDbRow {
    id: Uuid,
    outlet_id: Option<Uuid>,
    outlet_name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    code: String,
    promo_type: String,
    discount_value: Decimal,
    min_order_amount: Decimal,
    max_discount_amount: Option<Decimal>,
    max_uses_per_customer: Option<i32>,
    channel_scope: String,
    bundle_min_qty: i32,
    quota_total: Option<i32>,
    quota_used: i32,
    valid_from: DateTime<Utc>,
    valid_until: DateTime<Utc>,
    is_active: bool,
}

async fn ensure_outlet_in_tenant(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
) -> AppResult<String> {
    let found: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    found
        .map(|(n,)| n)
        .ok_or_else(|| AppError::validation("outlet_id", "Outlet tidak ditemukan pada tenant aktif"))
}

pub async fn load_bundle_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promotion_id: Uuid,
) -> AppResult<Vec<BundleItemDto>> {
    let rows: Vec<(Uuid, String, String, String, Decimal)> = sqlx::query_as(
        "SELECT bi.product_variant_id, pv.sku_code, p.name, pv.name, bi.required_qty \
         FROM promotion_bundle_items bi \
         JOIN product_variants pv ON pv.id=bi.product_variant_id AND pv.tenant_id=bi.tenant_id \
         JOIN products p ON p.id=pv.product_id AND p.tenant_id=pv.tenant_id \
         WHERE bi.tenant_id=$1 AND bi.promotion_id=$2 \
         ORDER BY pv.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(promotion_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| BundleItemDto {
            product_variant_id: r.0,
            sku_code: r.1,
            product_name: r.2,
            variant_name: r.3,
            required_qty: round_scale4(r.4),
        })
        .collect())
}

async fn replace_bundle_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promotion_id: Uuid,
    items: &[BundleItemInput],
) -> AppResult<()> {
    sqlx::query("DELETE FROM promotion_bundle_items WHERE tenant_id=$1 AND promotion_id=$2")
        .bind(tenant_id)
        .bind(promotion_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    let mut seen = std::collections::HashSet::new();
    for it in items {
        if it.required_qty <= Decimal::ZERO {
            return Err(AppError::validation("bundle_items", "Jumlah item bundling wajib > 0"));
        }
        if !seen.insert(it.product_variant_id) {
            continue;
        }
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM product_variants WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(it.product_variant_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation("bundle_items", "Varian produk bundle tidak ditemukan"));
        }
        sqlx::query(
            "INSERT INTO promotion_bundle_items (id, tenant_id, promotion_id, product_variant_id, required_qty) \
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(promotion_id)
        .bind(it.product_variant_id)
        .bind(round_scale4(it.required_qty))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

async fn hydrate_promo_dto(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    r: PromoDbRow,
) -> AppResult<PromotionDto> {
    let bundle_items = load_bundle_items_in_tx(tx, tenant_id, r.id).await?;
    let eff = compute_effective_status(r.is_active, r.valid_from, r.valid_until, r.quota_total, r.quota_used);
    Ok(PromotionDto {
        id: r.id, outlet_id: r.outlet_id, outlet_name: r.outlet_name, title: r.title, description: r.description,
        code: r.code, promo_type: r.promo_type, discount_value: round_scale4(r.discount_value),
        min_order_amount: round_scale4(r.min_order_amount), max_discount_amount: r.max_discount_amount.map(round_scale4),
        max_uses_per_customer: r.max_uses_per_customer, channel_scope: r.channel_scope, bundle_min_qty: r.bundle_min_qty,
        bundle_items, quota_total: r.quota_total, quota_used: r.quota_used, valid_from: r.valid_from,
        valid_until: r.valid_until, is_active: r.is_active, effective_status: eff,
    })
}

pub async fn check_promo_code_available_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    raw_code: &str,
    exclude_id: Option<Uuid>,
) -> AppResult<PromoCodeCheckDto> {
    let code = raw_code.trim().to_ascii_uppercase();
    if let Err(AppError::Validation { errors, .. }) = validate_promo_code_format(&code) {
        let msg = errors.get("code").and_then(|v| v.first()).cloned();
        return Ok(PromoCodeCheckDto { code, valid_format: false, available: false, reason: msg });
    }
    let taken: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM promotions WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL \
         AND ($3::uuid IS NULL OR id<>$3) LIMIT 1",
    ).bind(tenant_id).bind(&code).bind(exclude_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    Ok(PromoCodeCheckDto {
        code, valid_format: true, available: taken.is_none(),
        reason: if taken.is_some() { Some("Kode promo sudah digunakan.".to_owned()) } else { None },
    })
}

pub async fn get_promotion_by_id_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promo_id: Uuid,
) -> AppResult<PromotionDto> {
    let row: Option<PromoDbRow> = sqlx::query_as(
        "SELECT p.id, p.outlet_id, o.name AS outlet_name, p.title, p.description, p.code, \
                p.promo_type::text AS promo_type, p.discount_value, p.min_order_amount, \
                p.max_discount_amount, p.max_uses_per_customer, p.channel_scope, \
                p.bundle_min_qty, p.quota_total, p.quota_used, p.valid_from, p.valid_until, p.is_active \
         FROM promotions p LEFT JOIN outlets o ON o.id=p.outlet_id AND o.deleted_at IS NULL \
         WHERE p.id=$1 AND p.tenant_id=$2 AND p.deleted_at IS NULL",
    ).bind(promo_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    match row {
        Some(r) => hydrate_promo_dto(tx, tenant_id, r).await,
        None => Err(AppError::NotFound("Promo tidak ditemukan".to_owned())),
    }
}

pub async fn list_promotions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: PromoFilter<'_>,
) -> AppResult<(Vec<PromotionDto>, i64)> {
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let search_pat = f.search.map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("%{}%", s.to_ascii_lowercase()));
    let status_up = f.status.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let chan_up = f.channel.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty() && s != "ALL");

    let where_clause = "WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
         AND ($2::boolean IS NULL OR p.is_active=$2) \
         AND ($3::uuid IS NULL OR p.outlet_id IS NULL OR p.outlet_id=$3) \
         AND ($4::text IS NULL OR LOWER(p.code) LIKE $4 OR LOWER(COALESCE(p.title,'')) LIKE $4) \
         AND ($5::text IS NULL OR p.channel_scope='ALL' OR p.channel_scope=$5) \
         AND (NOT $6::boolean OR (p.is_active=TRUE AND p.valid_from<=NOW() AND p.valid_until>=NOW() AND (p.quota_total IS NULL OR p.quota_used<p.quota_total))) \
         AND ($7::text IS NULL OR CASE \
             WHEN $7='INACTIVE' THEN p.is_active=FALSE \
             WHEN $7='EXPIRED' THEN p.is_active=TRUE AND p.valid_until<NOW() \
             WHEN $7='SCHEDULED' THEN p.is_active=TRUE AND p.valid_from>NOW() \
             WHEN $7='EXHAUSTED' THEN p.is_active=TRUE AND p.valid_from<=NOW() AND p.valid_until>=NOW() AND p.quota_total IS NOT NULL AND p.quota_used>=p.quota_total \
             WHEN $7='ACTIVE' THEN p.is_active=TRUE AND p.valid_from<=NOW() AND p.valid_until>=NOW() AND (p.quota_total IS NULL OR p.quota_used<p.quota_total) \
             ELSE TRUE END)";
    let count_sql = format!("SELECT COUNT(*) FROM promotions p {where_clause}");
    let (total,): (i64,) = sqlx::query_as(&count_sql)
        .bind(tenant_id).bind(f.is_active).bind(f.outlet_id).bind(&search_pat).bind(&chan_up).bind(f.eligible_now).bind(&status_up)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let list_sql = format!(
        "SELECT p.id, p.outlet_id, o.name AS outlet_name, p.title, p.description, p.code, \
                p.promo_type::text AS promo_type, p.discount_value, p.min_order_amount, \
                p.max_discount_amount, p.max_uses_per_customer, p.channel_scope, \
                p.bundle_min_qty, p.quota_total, p.quota_used, p.valid_from, p.valid_until, p.is_active \
         FROM promotions p LEFT JOIN outlets o ON o.id=p.outlet_id AND o.deleted_at IS NULL \
         {where_clause} ORDER BY p.created_at DESC LIMIT $8 OFFSET $9"
    );
    let rows: Vec<PromoDbRow> = sqlx::query_as(&list_sql)
        .bind(tenant_id).bind(f.is_active).bind(f.outlet_id).bind(&search_pat).bind(&chan_up).bind(f.eligible_now).bind(&status_up)
        .bind(limit).bind(offset).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows { out.push(hydrate_promo_dto(tx, tenant_id, r).await?); }
    Ok((out, total))
}

pub async fn list_public_promotions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    channel: &str,
) -> AppResult<Vec<PublicPromotionDto>> {
    let ch = channel.trim().to_ascii_uppercase();
    let rows: Vec<PromoDbRow> = sqlx::query_as(
        "SELECT id, outlet_id, NULL::text AS outlet_name, title, description, code, \
                promo_type::text AS promo_type, discount_value, min_order_amount, \
                max_discount_amount, max_uses_per_customer, channel_scope, \
                bundle_min_qty, quota_total, quota_used, valid_from, valid_until, is_active \
         FROM promotions WHERE tenant_id=$1 AND deleted_at IS NULL AND is_active=TRUE \
           AND ($2::uuid IS NULL OR outlet_id IS NULL OR outlet_id=$2) \
           AND (channel_scope='ALL' OR channel_scope=$3) \
           AND valid_from<=NOW() AND valid_until>=NOW() \
           AND (quota_total IS NULL OR quota_used<quota_total) \
         ORDER BY valid_until ASC LIMIT 50",
    ).bind(tenant_id).bind(outlet_id).bind(&ch).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let bundle_items = load_bundle_items_in_tx(tx, tenant_id, r.id).await?;
        out.push(PublicPromotionDto {
            outlet_id: r.outlet_id, title: r.title, description: r.description, code: r.code, promo_type: r.promo_type,
            discount_value: round_scale4(r.discount_value), min_order_amount: round_scale4(r.min_order_amount),
            max_discount_amount: r.max_discount_amount.map(round_scale4), channel_scope: r.channel_scope,
            bundle_min_qty: r.bundle_min_qty, bundle_items, remaining_quota: r.quota_total.map(|qt| (qt - r.quota_used).max(0)),
            valid_until: r.valid_until,
        });
    }
    Ok(out)
}

pub async fn create_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreatePromotionRequest,
) -> AppResult<PromotionDto> {
    let code = validate_promo_code_format(&req.code)?;
    let (ptype, kind) = parse_promo_kind(&req.promo_type)?;
    let ch = normalize_channel_scope(req.channel_scope.as_deref())?;
    let min_ord = round_scale4(req.min_order_amount.unwrap_or(Decimal::ZERO));
    let max_disc = req.max_discount_amount.map(round_scale4);
    let b_min = req.bundle_min_qty.unwrap_or(2);
    validate_promo_numbers(&PromoValidationInput {
        kind, discount_value: req.discount_value, min_order_amount: min_ord, max_discount_amount: max_disc,
        max_uses_per_customer: req.max_uses_per_customer, quota_total: req.quota_total, quota_used: 0,
        bundle_min_qty: b_min, valid_from: req.valid_from, valid_until: req.valid_until,
    })?;
    if let Some(oid) = req.outlet_id { let _ = ensure_outlet_in_tenant(tx, tenant_id, oid).await?; }
    let title = clean_opt_text(req.title.as_deref(), 120);
    let description = clean_opt_text(req.description.as_deref(), 600);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO promotions (id, tenant_id, outlet_id, title, description, code, promo_type, \
          discount_value, min_order_amount, max_discount_amount, max_uses_per_customer, channel_scope, \
          bundle_min_qty, quota_total, quota_used, valid_from, valid_until, is_active) \
         VALUES ($1,$2,$3,$4,$5,$6,$7::promo_type,$8,$9,$10,$11,$12,$13,$14,0,$15,$16,$17)",
    )
    .bind(id).bind(tenant_id).bind(req.outlet_id).bind(&title).bind(&description).bind(&code).bind(ptype)
    .bind(round_scale4(req.discount_value)).bind(min_ord).bind(max_disc).bind(req.max_uses_per_customer)
    .bind(&ch).bind(b_min).bind(req.quota_total).bind(req.valid_from).bind(req.valid_until).bind(req.is_active.unwrap_or(true))
    .execute(&mut **tx).await.map_err(|e| match &e {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => AppError::Conflict(format!("Kode promo '{code}' sudah terdaftar")),
        _ => map_db_err(e),
    })?;
    if kind == PromoKind::Bundle {
        if let Some(items) = req.bundle_items.as_deref() { replace_bundle_items_in_tx(tx, tenant_id, id, items).await?; }
    }
    log_promo_audit_in_tx(tx, tenant_id, Some(actor_user_id), "PROMO_CREATE", id, json!({ "code": code, "promo_type": ptype, "outlet_id": req.outlet_id })).await?;
    get_promotion_by_id_in_tx(tx, tenant_id, id).await
}

pub async fn update_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    promo_id: Uuid,
    req: &UpdatePromotionRequest,
) -> AppResult<PromotionDto> {
    let cur = get_promotion_by_id_in_tx(tx, tenant_id, promo_id).await?;
    let (_, kind) = parse_promo_kind(&cur.promo_type)?;
    let next_outlet = if req.apply_all_outlets.unwrap_or(false) { None } else { req.outlet_id.or(cur.outlet_id) };
    if let Some(oid) = next_outlet { let _ = ensure_outlet_in_tenant(tx, tenant_id, oid).await?; }
    let next_disc = round_scale4(req.discount_value.unwrap_or(cur.discount_value));
    let next_min = round_scale4(req.min_order_amount.unwrap_or(cur.min_order_amount));
    let next_max_disc = if req.clear_max_discount.unwrap_or(false) { None } else { req.max_discount_amount.map(round_scale4).or(cur.max_discount_amount) };
    let next_max_cust = if req.clear_max_uses_per_customer.unwrap_or(false) { None } else { req.max_uses_per_customer.or(cur.max_uses_per_customer) };
    let next_quota = if req.clear_quota_total.unwrap_or(false) { None } else { req.quota_total.or(cur.quota_total) };
    let next_b_min = req.bundle_min_qty.unwrap_or(cur.bundle_min_qty);
    let next_from = req.valid_from.unwrap_or(cur.valid_from);
    let next_until = req.valid_until.unwrap_or(cur.valid_until);
    let next_ch = match req.channel_scope.as_deref() { Some(c) => normalize_channel_scope(Some(c))?, None => cur.channel_scope.clone() };
    let next_title = match req.title.as_deref() { Some(t) => clean_opt_text(Some(t), 120), None => cur.title.clone() };
    let next_desc = match req.description.as_deref() { Some(d) => clean_opt_text(Some(d), 600), None => cur.description.clone() };
    let next_active = req.is_active.unwrap_or(cur.is_active);
    validate_promo_numbers(&PromoValidationInput {
        kind, discount_value: next_disc, min_order_amount: next_min, max_discount_amount: next_max_disc,
        max_uses_per_customer: next_max_cust, quota_total: next_quota, quota_used: cur.quota_used,
        bundle_min_qty: next_b_min, valid_from: next_from, valid_until: next_until,
    })?;
    sqlx::query(
        "UPDATE promotions SET outlet_id=$3, title=$4, description=$5, discount_value=$6, min_order_amount=$7, \
          max_discount_amount=$8, max_uses_per_customer=$9, channel_scope=$10, bundle_min_qty=$11, \
          quota_total=$12, valid_from=$13, valid_until=$14, is_active=$15, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    ).bind(promo_id).bind(tenant_id).bind(next_outlet).bind(&next_title).bind(&next_desc)
    .bind(next_disc).bind(next_min).bind(next_max_disc).bind(next_max_cust).bind(&next_ch).bind(next_b_min)
    .bind(next_quota).bind(next_from).bind(next_until).bind(next_active).execute(&mut **tx).await.map_err(map_db_err)?;
    if kind == PromoKind::Bundle {
        if let Some(items) = req.bundle_items.as_deref() { replace_bundle_items_in_tx(tx, tenant_id, promo_id, items).await?; }
    }
    log_promo_audit_in_tx(tx, tenant_id, Some(actor_user_id), "PROMO_UPDATE", promo_id, json!({ "code": cur.code, "is_active": next_active, "outlet_id": next_outlet })).await?;
    get_promotion_by_id_in_tx(tx, tenant_id, promo_id).await
}

pub async fn delete_promotion_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    promo_id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE promotions SET deleted_at=NOW(), is_active=FALSE, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    ).bind(promo_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    if res.rows_affected() == 0 { return Err(AppError::NotFound("Promo tidak ditemukan".to_owned())); }
    log_promo_audit_in_tx(tx, tenant_id, Some(actor_user_id), "PROMO_DELETE", promo_id, json!({})).await?;
    Ok(())
}
