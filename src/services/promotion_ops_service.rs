use chrono::{DateTime, Utc};
use craftelist_core::{compute_promo_discount, round_scale4, PromoKind, PromoRuleInput};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PromoUsageChartPointDto {
    pub id: Uuid,
    pub code: String,
    pub title: Option<String>,
    pub promo_type: String,
    pub quota_used: i32,
    pub quota_total: Option<i32>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_discount_given: Decimal,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PromotionSummaryDto {
    pub total_promos: i64,
    pub active_now_count: i64,
    pub scheduled_count: i64,
    pub expired_count: i64,
    pub exhausted_count: i64,
    pub inactive_count: i64,
    pub total_used: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_discount_given: Decimal,
    pub drift_count: i64,
    pub total_drift_slots: i64,
    pub top_usage: Vec<PromoUsageChartPointDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PromotionRedemptionDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub order_no: String,
    pub order_status: String,
    pub outlet_name: String,
    pub customer_name: Option<String>,
    pub channel: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub subtotal_snapshot: Decimal,
    pub status: String,
    pub released_reason: Option<String>,
    pub redeemed_at: DateTime<Utc>,
    pub released_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ReconcilePromotionsDto {
    pub reconciled_count: u32,
    pub total_delta: i64,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MarginPreviewRequest {
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub min_order_amount: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub max_discount_amount: Option<Decimal>,
    pub bundle_min_qty: Option<i32>,
    pub sample_qty: Option<i32>,
    pub product_variant_ids: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MarginPreviewSkuDto {
    pub product_variant_id: Uuid,
    pub sku_code: String,
    pub product_name: String,
    pub variant_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub selling_price: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub unit_cogs: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub subtotal_sample: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_sample: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_revenue_unit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub margin_before_unit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub margin_after_unit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub margin_after_pct: Decimal,
    pub meets_min_order: bool,
    pub is_margin_eroded: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PromoCodeCheckDto {
    pub code: String,
    pub valid_format: bool,
    pub available: bool,
    pub reason: Option<String>,
}

pub async fn log_promo_audit_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Option<Uuid>,
    action: &str,
    entity_id: Uuid,
    meta: JsonValue,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,$4,'promotions',$5,'ALLOW'::audit_result,$6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(entity_id)
    .bind(meta)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(())
}

/// Idempotently releases an active promotion redemption on order `EXPIRED` or `VOIDED` (`INPUT_ERROR_UNHANDLED`).
/// Never called on `REFUNDED` (`DAMAGED_FOOD_RETURN`) per business policy.
pub async fn release_promo_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
    reason: &str,
) -> AppResult<bool> {
    let locked: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, promotion_id FROM promotion_redemptions \
         WHERE tenant_id=$1 AND order_id=$2 AND status='APPLIED' \
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((redemption_id, promo_id)) = locked else {
        return Ok(false);
    };
    sqlx::query(
        "UPDATE promotion_redemptions \
         SET status='RELEASED', released_reason=$3, released_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(redemption_id)
    .bind(tenant_id)
    .bind(reason)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    sqlx::query(
        "UPDATE promotions SET quota_used = GREATEST(0, quota_used - 1), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(promo_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(true)
}

pub async fn reconcile_promotions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
) -> AppResult<ReconcilePromotionsDto> {
    let rows: Vec<(Uuid, i32, i64)> = sqlx::query_as(
        "SELECT p.id, p.quota_used, \
                COALESCE(COUNT(r.id) FILTER (WHERE r.status='APPLIED'), 0)::bigint AS real_used \
         FROM promotions p \
         LEFT JOIN promotion_redemptions r ON r.promotion_id=p.id AND r.tenant_id=p.tenant_id \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
         GROUP BY p.id, p.quota_used \
         HAVING p.quota_used <> COALESCE(COUNT(r.id) FILTER (WHERE r.status='APPLIED'), 0)",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut reconciled_count = 0u32;
    let mut total_delta = 0i64;
    for (pid, stored, actual) in rows {
        let actual_i32 = actual.max(0) as i32;
        sqlx::query(
            "UPDATE promotions SET quota_used=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(pid)
        .bind(tenant_id)
        .bind(actual_i32)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
        reconciled_count += 1;
        total_delta += (i64::from(stored) - actual).abs();
    }
    if reconciled_count > 0 {
        log_promo_audit_in_tx(
            tx,
            tenant_id,
            Some(actor_user_id),
            "PROMO_RECONCILE",
            tenant_id,
            json!({ "reconciled_count": reconciled_count, "total_delta": total_delta }),
        )
        .await?;
    }
    Ok(ReconcilePromotionsDto {
        reconciled_count,
        total_delta,
    })
}

pub async fn get_promotion_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<PromotionSummaryDto> {
    #[derive(sqlx::FromRow)]
    struct PromoSummaryRow {
        id: Uuid,
        code: String,
        title: Option<String>,
        promo_type: String,
        quota_total: Option<i32>,
        quota_used: i32,
        valid_from: DateTime<Utc>,
        valid_until: DateTime<Utc>,
        is_active: bool,
        real_used: i64,
        total_disc: Decimal,
    }
    let rows: Vec<PromoSummaryRow> = sqlx::query_as(
        "SELECT p.id, p.code, p.title, p.promo_type::text AS promo_type, p.quota_total, p.quota_used, \
                p.valid_from, p.valid_until, p.is_active, \
                COALESCE(COUNT(r.id) FILTER (WHERE r.status='APPLIED'), 0)::bigint AS real_used, \
                COALESCE(SUM(r.discount_amount) FILTER (WHERE r.status='APPLIED'), 0) AS total_disc \
         FROM promotions p \
         LEFT JOIN promotion_redemptions r ON r.promotion_id=p.id AND r.tenant_id=p.tenant_id \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR p.outlet_id IS NULL OR p.outlet_id=$2) \
         GROUP BY p.id \
         ORDER BY p.created_at DESC",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let now = Utc::now();
    let (mut active_now, mut scheduled, mut expired, mut exhausted, mut inactive) = (0, 0, 0, 0, 0);
    let (mut total_used, mut drift_count, mut total_drift) = (0i64, 0i64, 0i64);
    let mut total_discount = Decimal::ZERO;
    let mut chart = Vec::new();
    for r in &rows {
        total_used += i64::from(r.quota_used);
        total_discount += r.total_disc;
        if i64::from(r.quota_used) != r.real_used {
            drift_count += 1;
            total_drift += (i64::from(r.quota_used) - r.real_used).abs();
        }
        if !r.is_active {
            inactive += 1;
        } else if r.valid_until < now {
            expired += 1;
        } else if r.valid_from > now {
            scheduled += 1;
        } else if r.quota_total.is_some_and(|qt| r.quota_used >= qt) {
            exhausted += 1;
        } else {
            active_now += 1;
        }
        chart.push(PromoUsageChartPointDto {
            id: r.id,
            code: r.code.clone(),
            title: r.title.clone(),
            promo_type: r.promo_type.clone(),
            quota_used: r.quota_used,
            quota_total: r.quota_total,
            total_discount_given: round_scale4(r.total_disc),
        });
    }
    chart.sort_by(|a, b| b.total_discount_given.cmp(&a.total_discount_given).then_with(|| b.quota_used.cmp(&a.quota_used)));
    chart.truncate(10);

    Ok(PromotionSummaryDto {
        total_promos: rows.len() as i64,
        active_now_count: active_now,
        scheduled_count: scheduled,
        expired_count: expired,
        exhausted_count: exhausted,
        inactive_count: inactive,
        total_used,
        total_discount_given: round_scale4(total_discount),
        drift_count,
        total_drift_slots: total_drift,
        top_usage: chart,
    })
}

pub async fn list_promotion_redemptions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    promotion_id: Uuid,
) -> AppResult<Vec<PromotionRedemptionDto>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        order_id: Uuid,
        order_no: String,
        order_status: String,
        outlet_name: String,
        customer_name: Option<String>,
        channel: String,
        discount_amount: Decimal,
        subtotal_snapshot: Decimal,
        status: String,
        released_reason: Option<String>,
        redeemed_at: DateTime<Utc>,
        released_at: Option<DateTime<Utc>>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.id, r.order_id, o.order_no, o.status::text AS order_status, \
                outl.name AS outlet_name, tc.display_name AS customer_name, r.channel, \
                r.discount_amount, r.subtotal_snapshot, r.status, r.released_reason, \
                r.redeemed_at, r.released_at \
         FROM promotion_redemptions r \
         JOIN orders o ON o.id=r.order_id AND o.tenant_id=r.tenant_id \
         JOIN outlets outl ON outl.id=r.outlet_id AND outl.tenant_id=r.tenant_id \
         LEFT JOIN tenant_customers tc ON tc.id=r.customer_id AND tc.tenant_id=r.tenant_id \
         WHERE r.tenant_id=$1 AND r.promotion_id=$2 \
         ORDER BY r.redeemed_at DESC \
         LIMIT 100",
    )
    .bind(tenant_id)
    .bind(promotion_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| PromotionRedemptionDto {
            id: r.id,
            order_id: r.order_id,
            order_no: r.order_no,
            order_status: r.order_status,
            outlet_name: r.outlet_name,
            customer_name: r.customer_name,
            channel: r.channel,
            discount_amount: round_scale4(r.discount_amount),
            subtotal_snapshot: round_scale4(r.subtotal_snapshot),
            status: r.status,
            released_reason: r.released_reason,
            redeemed_at: r.redeemed_at,
            released_at: r.released_at,
        })
        .collect())
}

pub async fn preview_promotion_margin_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &MarginPreviewRequest,
    kind: PromoKind,
) -> AppResult<Vec<MarginPreviewSkuDto>> {
    let min_qty = Decimal::from(req.bundle_min_qty.unwrap_or(2).max(2));
    let sample_qty_i32 = req.sample_qty.unwrap_or(if kind == PromoKind::Bundle {
        req.bundle_min_qty.unwrap_or(2).max(2)
    } else {
        1
    }).max(1);
    let sample_qty = Decimal::from(sample_qty_i32);
    let min_order = round_scale4(req.min_order_amount.unwrap_or(Decimal::ZERO).max(Decimal::ZERO));
    if req.discount_value <= Decimal::ZERO {
        return Err(AppError::validation("discount_value", "Nilai diskon wajib > 0"));
    }

    let filter_ids = req.product_variant_ids.clone().filter(|v| !v.is_empty());
    let rows: Vec<(Uuid, String, String, String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT pv.id, pv.sku_code, p.name, pv.name, pv.selling_price, \
                COALESCE(ii.reference_unit_cost, 0) \
         FROM product_variants pv \
         JOIN products p ON p.id=pv.product_id AND p.tenant_id=pv.tenant_id \
         LEFT JOIN inventory_items ii ON ii.id=pv.linked_inventory_item_id AND ii.tenant_id=pv.tenant_id \
         WHERE pv.tenant_id=$1 AND pv.deleted_at IS NULL AND p.deleted_at IS NULL \
           AND ($2::uuid[] IS NULL OR pv.id = ANY($2)) \
         ORDER BY pv.sku_code ASC \
         LIMIT 50",
    )
    .bind(tenant_id)
    .bind(filter_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rule = PromoRuleInput {
        kind,
        discount_value: req.discount_value,
        min_order_amount: min_order,
        total_item_qty: sample_qty,
        max_discount_amount: req.max_discount_amount,
        bundle_min_qty: Some(min_qty),
    };
    let hundred = Decimal::from(100);
    Ok(rows
        .into_iter()
        .map(|(vid, sku, pname, vname, sell, cogs)| {
            let subtotal = round_scale4(sell * sample_qty);
            let meets_min = subtotal >= min_order;
            let disc = compute_promo_discount(subtotal, rule);
            let net_unit = round_scale4((subtotal - disc) / sample_qty);
            let mb = round_scale4(sell - cogs);
            let ma = round_scale4(net_unit - cogs);
            let mp = if net_unit > Decimal::ZERO {
                round_scale4((ma / net_unit) * hundred)
            } else {
                Decimal::ZERO
            };
            MarginPreviewSkuDto {
                product_variant_id: vid,
                sku_code: sku,
                product_name: pname,
                variant_name: vname,
                selling_price: round_scale4(sell),
                unit_cogs: round_scale4(cogs),
                subtotal_sample: subtotal,
                discount_sample: disc,
                net_revenue_unit: net_unit,
                margin_before_unit: mb,
                margin_after_unit: ma,
                margin_after_pct: mp,
                meets_min_order: meets_min,
                is_margin_eroded: ma <= Decimal::ZERO,
            }
        })
        .collect())
}
