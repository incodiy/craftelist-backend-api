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
    pub user_id: Option<Uuid>,
    pub order_id: Uuid,
    pub order_type: &'a str,
    pub idem_key: &'a str,
    pub today: NaiveDate,
}

pub struct OrderLinesSummary {
    pub subtotal: Decimal,
    pub total_direct_cogs: Decimal,
    pub total_quota_weight: i32,
    pub total_item_qty: Decimal,
}

pub async fn insert_order_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    ctx: LineInsertCtx<'_>,
    items: &[OrderItemInput],
) -> AppResult<OrderLinesSummary> {
    let mut subtotal = Decimal::ZERO;
    let mut total_direct_cogs = Decimal::ZERO;
    let mut total_quota_weight: i32 = 0;
    let mut total_item_qty = Decimal::ZERO;

    for (i, item) in items.iter().enumerate() {
        let qty = round_scale4(parse_pos_dec("items.qty", &item.qty)?);
        total_item_qty += qty;
        type VarRow = (Uuid, String, String, Uuid, i32, Decimal, String, bool, bool);
        let var: Option<VarRow> = sqlx::query_as(
            "SELECT pv.product_id, pv.sku_code, pv.name, pv.linked_inventory_item_id, \
                    pv.po_quota_weight, pv.selling_price, pv.product_fulfillment_mode::text, \
                    p.is_ready_stock_enabled, p.is_preorder_enabled \
             FROM product_variants pv \
             JOIN products p ON p.id=pv.product_id AND p.tenant_id=pv.tenant_id AND p.deleted_at IS NULL \
             WHERE pv.id=$1 AND pv.tenant_id=$2 AND pv.is_active=TRUE AND pv.deleted_at IS NULL",
        )
        .bind(item.product_variant_id)
        .bind(ctx.tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((
            product_id,
            sku,
            vname,
            fg_item_id,
            quota_w,
            unit_price,
            fulfillment_mode,
            ready_enabled,
            po_enabled,
        )) = var
        else {
            return Err(AppError::NotFound(
                "Varian produk tidak ditemukan".to_owned(),
            ));
        };

        // P0-11: Server-side fulfillment mode guard preventing PO_ONLY in WALK_IN or READY_ONLY in PRE_ORDER.
        let mode_ok = match ctx.order_type {
            "WALK_IN" => ready_enabled && matches!(fulfillment_mode.as_str(), "MADE_TO_STOCK" | "HYBRID"),
            "PRE_ORDER" => po_enabled && matches!(fulfillment_mode.as_str(), "MADE_TO_ORDER_PO" | "HYBRID"),
            _ => true,
        };
        if !mode_ok {
            return Err(AppError::Conflict(format!(
                "Varian \"{vname}\" ({sku}) tidak tersedia untuk mode pesanan {}",
                ctx.order_type
            )));
        }

        // P0-6: Verify every modifier belongs to a group linked to `product_id`,
        // and enforce group required / min_select / max_select constraints.
        let mut mod_price_sum = Decimal::ZERO;
        let mut mod_rows = Vec::new();
        let mut count_by_group: std::collections::HashMap<Uuid, i32> =
            std::collections::HashMap::new();
        let mut seen_mods: std::collections::HashSet<Uuid> = std::collections::HashSet::new();
        for mid in &item.modifier_ids {
            if !seen_mods.insert(*mid) {
                return Err(AppError::validation(
                    "modifier_ids",
                    "Modifier duplikat tidak diperbolehkan pada satu item",
                ));
            }
            type ModInfo = (
                Uuid,
                String,
                Decimal,
                Option<Uuid>,
                Option<Decimal>,
                Option<String>,
                Uuid,
            );
            let m: Option<ModInfo> = sqlx::query_as(
                "SELECT pm.id, pm.name, pm.price_delta, pm.linked_inventory_item_id, \
                        pm.linked_qty_base, pm.deduction_trigger::text, pm.modifier_group_id \
                 FROM product_modifiers pm \
                 JOIN product_modifier_group_links gl \
                   ON gl.tenant_id=pm.tenant_id AND gl.modifier_group_id=pm.modifier_group_id \
                  AND gl.product_id=$3 AND gl.deleted_at IS NULL \
                 JOIN modifier_groups mg \
                   ON mg.tenant_id=pm.tenant_id AND mg.id=pm.modifier_group_id \
                  AND mg.deleted_at IS NULL \
                 WHERE pm.id=$1 AND pm.tenant_id=$2 AND pm.deleted_at IS NULL",
            )
            .bind(*mid)
            .bind(ctx.tenant_id)
            .bind(product_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_db_err)?;
            let Some(minfo) = m else {
                return Err(AppError::validation(
                    "modifier_ids",
                    "Modifier tidak ditemukan atau tidak tertaut pada produk ini",
                ));
            };
            *count_by_group.entry(minfo.6).or_insert(0) += 1;
            mod_price_sum += minfo.2;
            mod_rows.push((minfo.0, minfo.1, minfo.2, minfo.3, minfo.4, minfo.5));
        }

        let linked_groups: Vec<(Uuid, String, bool, i32, i32)> = sqlx::query_as(
            "SELECT mg.id, mg.name, mg.is_required, mg.min_select, mg.max_select \
             FROM product_modifier_group_links gl \
             JOIN modifier_groups mg ON mg.tenant_id=gl.tenant_id AND mg.id=gl.modifier_group_id \
             WHERE gl.tenant_id=$1 AND gl.product_id=$2 \
               AND gl.deleted_at IS NULL AND mg.deleted_at IS NULL",
        )
        .bind(ctx.tenant_id)
        .bind(product_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        for (gid, gname, is_req, min_sel, max_sel) in linked_groups {
            let picked = count_by_group.get(&gid).copied().unwrap_or(0);
            let eff_min = if is_req { min_sel.max(1) } else { min_sel };
            if picked < eff_min {
                return Err(AppError::validation(
                    "modifier_ids",
                    format!("Grup modifier \"{gname}\" minimal pilih {eff_min} opsi"),
                ));
            }
            if max_sel > 0 && picked > max_sel {
                return Err(AppError::validation(
                    "modifier_ids",
                    format!("Grup modifier \"{gname}\" maksimal pilih {max_sel} opsi"),
                ));
            }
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
        total_item_qty,
    })
}

/// Deducts FEFO finished-good & `ON_SALE_FULFILLMENT` modifier stock when a `PRE_ORDER`
/// transitions to `COMPLETED`, updating `unit_direct_cogs_snapshot` and `total_direct_cogs_snapshot`.
pub async fn fulfill_preorder_fefo_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    order_id: Uuid,
    user_id: Uuid,
    reference_date: NaiveDate,
) -> AppResult<Decimal> {
    type ItemRow = (Uuid, Uuid, Decimal);
    let items: Vec<ItemRow> = sqlx::query_as(
        "SELECT oi.id, pv.linked_inventory_item_id, oi.qty \
         FROM order_items oi \
         JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
         WHERE oi.tenant_id=$1 AND oi.order_id=$2 ORDER BY oi.created_at ASC",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut total_direct_cogs = Decimal::ZERO;
    for (idx, (order_item_id, fg_item_id, qty)) in items.into_iter().enumerate() {
        let existing_sale: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM stock_movements \
             WHERE tenant_id=$1 AND ref_table='orders' AND ref_id=$2 \
               AND movement_type='SALE_CONSUME' AND idempotency_key LIKE $3",
        )
        .bind(tenant_id)
        .bind(order_id)
        .bind(format!("po-fulfill:{order_id}:item:{idx}:%"))
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if existing_sale.0 > 0 {
            continue;
        }

        let item_cost = deduct_fefo_in_tx(
            tx,
            FefoDeductParams {
                tenant_id,
                outlet_id,
                item_id: fg_item_id,
                required_qty: qty,
                reference_date,
                movement_type: "SALE_CONSUME",
                ref_table: "orders",
                ref_id: order_id,
                idem_prefix: &format!("po-fulfill:{order_id}:item:{idx}"),
                user_id: Some(user_id),
            },
        )
        .await?;
        let unit_cogs = if qty > Decimal::ZERO {
            round_scale4(item_cost / qty)
        } else {
            Decimal::ZERO
        };
        sqlx::query(
            "UPDATE order_items SET unit_direct_cogs_snapshot=$3 WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_item_id)
        .bind(tenant_id)
        .bind(unit_cogs)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
        total_direct_cogs += item_cost;

        type ModRow = (Uuid, Option<Uuid>, Option<Decimal>, Option<String>);
        let mods: Vec<ModRow> = sqlx::query_as(
            "SELECT id, linked_inventory_item_id, linked_qty_base, deduction_trigger_snapshot::text \
             FROM order_item_modifiers \
             WHERE tenant_id=$1 AND order_item_id=$2 AND stock_deducted_at IS NULL \
             ORDER BY created_at ASC",
        )
        .bind(tenant_id)
        .bind(order_item_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;

        for (mi, (oim_id, opt_item, opt_qty, trigger)) in mods.into_iter().enumerate() {
            if trigger.as_deref() != Some("ON_SALE_FULFILLMENT") {
                continue;
            }
            if let (Some(link_id), Some(link_qty)) = (opt_item, opt_qty) {
                let mod_cost = deduct_fefo_in_tx(
                    tx,
                    FefoDeductParams {
                        tenant_id,
                        outlet_id,
                        item_id: link_id,
                        required_qty: round_scale4(link_qty * qty),
                        reference_date,
                        movement_type: "MODIFIER_CONSUME",
                        ref_table: "orders",
                        ref_id: order_id,
                        idem_prefix: &format!("po-fulfill:{order_id}:item:{idx}:mod:{mi}"),
                        user_id: Some(user_id),
                    },
                )
                .await?;
                sqlx::query(
                    "UPDATE order_item_modifiers \
                     SET direct_cogs_snapshot=$3, stock_deducted_at=$4 \
                     WHERE id=$1 AND tenant_id=$2",
                )
                .bind(oim_id)
                .bind(tenant_id)
                .bind(mod_cost)
                .bind(Utc::now())
                .execute(&mut **tx)
                .await
                .map_err(map_db_err)?;
                total_direct_cogs += mod_cost;
            }
        }
    }

    Ok(round_scale4(total_direct_cogs))
}
