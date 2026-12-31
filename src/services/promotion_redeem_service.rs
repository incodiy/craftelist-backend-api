use chrono::{DateTime, Utc};
use craftelist_core::{
    compute_order_totals_with_discount, compute_promo_discount, round_scale4, PromoKind,
    PromoRuleInput,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::promotion_service::load_bundle_items_in_tx;
use crate::services::promotion_types::{parse_promo_kind, PromoRedeemCtx, PromoRedeemOutput};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(sqlx::FromRow)]
struct RedeemPromoRow {
    id: Uuid,
    outlet_id: Option<Uuid>,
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

/// Atomically locks a promotion row (`FOR UPDATE`), validates outlet/channel/window/quota/
/// per-customer cap/min-order/explicit bundle SKUs, records `promotion_redemptions`, increments
/// `quota_used`, and returns server-authoritative order pricing + snapshot metadata.
pub async fn redeem_promo_and_price_order_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    ctx: PromoRedeemCtx<'_>,
) -> AppResult<PromoRedeemOutput> {
    let Some(code_raw) = ctx.promo_code.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(PromoRedeemOutput {
            pricing: compute_order_totals_with_discount(ctx.pricing_input, Decimal::ZERO),
            promotion_id: None,
            promo_code_snapshot: None,
        });
    };
    let code = code_raw.to_ascii_uppercase();
    let row: Option<RedeemPromoRow> = sqlx::query_as(
        "SELECT id, outlet_id, code, promo_type::text AS promo_type, discount_value, \
                min_order_amount, max_discount_amount, max_uses_per_customer, \
                channel_scope, bundle_min_qty, quota_total, quota_used, valid_from, valid_until, is_active \
         FROM promotions WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(ctx.tenant_id)
    .bind(&code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(p) = row else {
        return Err(AppError::Conflict(format!(
            "Kode promo '{code}' tidak ditemukan atau tidak aktif"
        )));
    };
    if let Some(po) = p.outlet_id {
        if po != ctx.order_outlet_id {
            return Err(AppError::Conflict(format!(
                "Kode promo '{code}' tidak berlaku untuk outlet ini"
            )));
        }
    }
    if p.channel_scope != "ALL" && !ctx.channel.eq_ignore_ascii_case(&p.channel_scope) {
        return Err(AppError::Conflict(format!(
            "Kode promo '{code}' hanya berlaku di kanal {}",
            p.channel_scope
        )));
    }
    let now = Utc::now();
    if !p.is_active || now < p.valid_from || now > p.valid_until {
        return Err(AppError::Conflict(format!(
            "Kode promo '{code}' sudah tidak berlaku atau di luar periode aktif"
        )));
    }
    if p.quota_total.is_some_and(|qt| p.quota_used >= qt) {
        return Err(AppError::Conflict(format!(
            "Kuota kode promo '{code}' sudah habis"
        )));
    }
    if let (Some(max_cust), Some(cid)) = (p.max_uses_per_customer, ctx.customer_id) {
        let (used_by_cust,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM promotion_redemptions \
             WHERE tenant_id=$1 AND promotion_id=$2 AND customer_id=$3 AND status='APPLIED'",
        )
        .bind(ctx.tenant_id)
        .bind(p.id)
        .bind(cid)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if used_by_cust >= i64::from(max_cust) {
            return Err(AppError::Conflict(format!(
                "Batas pemakaian kode promo '{code}' untuk pelanggan ini sudah tercapai ({max_cust}×)"
            )));
        }
    }
    if ctx.pricing_input.subtotal < p.min_order_amount {
        return Err(AppError::Conflict(format!(
            "Minimum belanja untuk promo '{code}' adalah Rp {}",
            round_scale4(p.min_order_amount)
        )));
    }
    let (_, kind) = parse_promo_kind(&p.promo_type)?;
    if kind == PromoKind::Bundle {
        let req_items = load_bundle_items_in_tx(tx, ctx.tenant_id, p.id).await?;
        if req_items.is_empty() {
            if ctx.total_item_qty < Decimal::from(p.bundle_min_qty) {
                return Err(AppError::Conflict(format!(
                    "Promo bundling '{code}' membutuhkan minimal {} unit produk",
                    p.bundle_min_qty
                )));
            }
        } else {
            for req in req_items {
                let qty_in_cart: Decimal = ctx
                    .item_qtys
                    .iter()
                    .filter(|(vid, _)| *vid == req.product_variant_id)
                    .map(|(_, q)| *q)
                    .sum();
                if qty_in_cart < req.required_qty {
                    return Err(AppError::Conflict(format!(
                        "Promo bundling '{code}' memerlukan minimal {}× {} ({})",
                        req.required_qty.normalize(),
                        req.product_name,
                        req.sku_code
                    )));
                }
            }
        }
    }
    let discount = compute_promo_discount(
        ctx.pricing_input.subtotal,
        PromoRuleInput {
            kind,
            discount_value: p.discount_value,
            min_order_amount: p.min_order_amount,
            total_item_qty: ctx.total_item_qty,
            max_discount_amount: p.max_discount_amount,
            bundle_min_qty: Some(Decimal::from(p.bundle_min_qty)),
        },
    );
    let pricing = compute_order_totals_with_discount(ctx.pricing_input, discount);
    sqlx::query(
        "UPDATE promotions SET quota_used = quota_used + 1, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(p.id)
    .bind(ctx.tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    sqlx::query(
        "INSERT INTO promotion_redemptions \
            (id, tenant_id, promotion_id, order_id, customer_id, outlet_id, channel, \
             discount_amount, subtotal_snapshot, cogs_snapshot, status) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'APPLIED')",
    )
    .bind(Uuid::now_v7())
    .bind(ctx.tenant_id)
    .bind(p.id)
    .bind(ctx.order_id)
    .bind(ctx.customer_id)
    .bind(ctx.order_outlet_id)
    .bind(ctx.channel.to_ascii_uppercase())
    .bind(pricing.discount_amount)
    .bind(pricing.subtotal_amount)
    .bind(round_scale4(ctx.cogs_snapshot))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(PromoRedeemOutput {
        pricing,
        promotion_id: Some(p.id),
        promo_code_snapshot: Some(p.code),
    })
}
