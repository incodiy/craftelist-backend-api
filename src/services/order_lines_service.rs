use chrono::{NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::OrderItemInput;
use crate::services::inventory_fefo_service::{deduct_fefo_in_tx, FefoDeductParams};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

pub struct LineInsertCtx<'a> {
    pub tenant_id: Uuid,
    pub outlet_id: Uuid,
    pub user_id: Uuid,
    pub order_id: Uuid,
    pub order_type: &'a str,
    pub idem_key: &'a str,
    pub today: NaiveDate,
}

pub struct OrderLinesSummary {
    pub subtotal: Decimal,
    pub total_direct_cogs: Decimal,
    pub total_quota_weight: i32,
}

pub async fn insert_order_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    ctx: LineInsertCtx<'_>,
    items: &[OrderItemInput],
) -> AppResult<OrderLinesSummary> {
    let mut subtotal = Decimal::ZERO;
    let mut total_direct_cogs = Decimal::ZERO;
    let mut total_quota_weight: i32 = 0;

    for (i, item) in items.iter().enumerate() {
        let qty = round_scale4(parse_pos_dec("items.qty", &item.qty)?);
        type VarRow = (String, String, Uuid, i32, Decimal);
        let var: Option<VarRow> = sqlx::query_as(
            "SELECT pv.sku_code, pv.name, pv.linked_inventory_item_id, pv.po_quota_weight, pv.selling_price \
             FROM product_variants pv \
             WHERE pv.id=$1 AND pv.tenant_id=$2 AND pv.is_active=TRUE AND pv.deleted_at IS NULL",
        )
        .bind(item.product_variant_id)
        .bind(ctx.tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((sku, vname, fg_item_id, quota_w, unit_price)) = var else {
            return Err(AppError::NotFound(
                "Varian produk tidak ditemukan".to_owned(),
            ));
        };

        let mut mod_price_sum = Decimal::ZERO;
        let mut mod_rows = Vec::new();
        for mid in &item.modifier_ids {
            type ModInfo = (
                Uuid,
                String,
                Decimal,
                Option<Uuid>,
                Option<Decimal>,
                Option<String>,
            );
            let m: Option<ModInfo> = sqlx::query_as(
                "SELECT id, name, price_delta, linked_inventory_item_id, linked_qty_base, \
                        deduction_trigger::text \
                 FROM product_modifiers WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(*mid)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_db_err)?;
            let Some(minfo) = m else {
                return Err(AppError::NotFound("Modifier tidak ditemukan".to_owned()));
            };
            mod_price_sum += minfo.2;
            mod_rows.push(minfo);
        }

        let line_total = round_scale4((unit_price + mod_price_sum) * qty);
        subtotal += line_total;
        let weight_dec = qty * Decimal::from(quota_w);
        let item_weight = weight_dec
            .ceil()
            .to_string()
            .parse::<i32>()
            .unwrap_or(1)
            .max(1);
        total_quota_weight += item_weight;

        let mut unit_cogs = Decimal::ZERO;
        if ctx.order_type == "WALK_IN" {
            let cost = deduct_fefo_in_tx(
                tx,
                FefoDeductParams {
                    tenant_id: ctx.tenant_id,
                    outlet_id: ctx.outlet_id,
                    item_id: fg_item_id,
                    required_qty: qty,
                    reference_date: ctx.today,
                    movement_type: "SALE_CONSUME",
                    ref_table: "orders",
                    ref_id: ctx.order_id,
                    idem_prefix: &format!("{}:item:{i}", ctx.idem_key),
                    user_id: ctx.user_id,
                },
            )
            .await?;
            unit_cogs = if qty > Decimal::ZERO {
                round_scale4(cost / qty)
            } else {
                Decimal::ZERO
            };
            total_direct_cogs += cost;
        }

        let item_id = Uuid::now_v7();
        let item_notes = item.notes.as_deref().map(|s| ammonia::clean(s.trim()));
        sqlx::query(
            "INSERT INTO order_items \
                (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
                 qty, po_quota_weight_snapshot, unit_price_snapshot, unit_direct_cogs_snapshot, \
                 line_total, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
        )
        .bind(item_id)
        .bind(ctx.tenant_id)
        .bind(ctx.order_id)
        .bind(item.product_variant_id)
        .bind(&sku)
        .bind(&vname)
        .bind(qty)
        .bind(quota_w)
        .bind(unit_price)
        .bind(unit_cogs)
        .bind(line_total)
        .bind(&item_notes)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        for (mi, minfo) in mod_rows.into_iter().enumerate() {
            let mut mod_cogs = Decimal::ZERO;
            let mut deducted_at = None;
            if ctx.order_type == "WALK_IN" && minfo.5.as_deref() == Some("ON_SALE_FULFILLMENT") {
                if let (Some(link_id), Some(link_qty)) = (minfo.3, minfo.4) {
                    mod_cogs = deduct_fefo_in_tx(
                        tx,
                        FefoDeductParams {
                            tenant_id: ctx.tenant_id,
                            outlet_id: ctx.outlet_id,
                            item_id: link_id,
                            required_qty: round_scale4(link_qty * qty),
                            reference_date: ctx.today,
                            movement_type: "MODIFIER_CONSUME",
                            ref_table: "orders",
                            ref_id: ctx.order_id,
                            idem_prefix: &format!("{}:item:{i}:mod:{mi}", ctx.idem_key),
                            user_id: ctx.user_id,
                        },
                    )
                    .await?;
                    total_direct_cogs += mod_cogs;
                    deducted_at = Some(Utc::now());
                }
            }
            sqlx::query(
                "INSERT INTO order_item_modifiers \
                    (id, tenant_id, order_item_id, product_modifier_id, modifier_name_snapshot, \
                     price_delta_snapshot, linked_inventory_item_id, linked_qty_base, \
                     deduction_trigger_snapshot, direct_cogs_snapshot, stock_deducted_at) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::modifier_deduction_trigger,$10,$11)",
            )
            .bind(Uuid::now_v7())
            .bind(ctx.tenant_id)
            .bind(item_id)
            .bind(minfo.0)
            .bind(&minfo.1)
            .bind(minfo.2)
            .bind(minfo.3)
            .bind(minfo.4)
            .bind(&minfo.5)
            .bind(mod_cogs)
            .bind(deducted_at)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }

    Ok(OrderLinesSummary {
        subtotal,
        total_direct_cogs,
        total_quota_weight,
    })
}
