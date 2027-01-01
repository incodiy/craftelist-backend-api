//! Production-ready recipe context loader (`Enh-25`): live stock per ingredient,
//! M:N substitution candidates, default shelf life, and linkable Pre-Orders with remaining qty.

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::production_dto::{
    ProductionLinkablePoDto, ProductionRecipeContextDto, ProductionRecipeIngContextDto,
};
use crate::services::production_stock_helper::{
    fetch_item_stock_in_tx, fetch_sub_candidates_in_tx, fetch_tenant_today_in_tx,
    resolve_production_source_warehouse, ProductionStockScope,
};
use crate::services::recipe_hpp_types::map_db_err;

pub async fn fetch_recipe_production_context_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    outlet_id: Uuid,
    exclude_batch_id: Option<Uuid>,
    cost_visible: bool,
) -> AppResult<ProductionRecipeContextDto> {
    let today = fetch_tenant_today_in_tx(tx, tenant_id).await?;
    let (source_wh_id, source_wh_name) =
        resolve_production_source_warehouse(tx, tenant_id, outlet_id).await?;

    type RecHdr = (String, Uuid, String, String, Decimal, Decimal, Option<i32>);
    let hdr: Option<RecHdr> = sqlx::query_as(
        "SELECT r.name, ii.id, ii.name, u.code, r.base_recipe_multiplier, r.expected_yield_qty, ii.default_shelf_life_days \
         FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         WHERE r.id = $1 AND r.tenant_id = $2 AND r.deleted_at IS NULL",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((rname, out_id, out_name, out_unit, base_mult, exp_yield, shelf_life)) = hdr else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };

    type IngRow = (Uuid, String, String, String, String, Decimal, bool, bool, Decimal);
    let ing_rows: Vec<IngRow> = sqlx::query_as(
        "SELECT ri.inventory_item_id, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                ri.qty_per_base_recipe, ri.scales_with_yield, ri.is_packaging, ii.reference_unit_cost \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let scope = ProductionStockScope {
        tenant_id,
        outlet_id: Some(outlet_id),
        source_wh_id,
        allowed_outlets: &[],
        cutoff_date: today,
    };
    let mut ingredients = Vec::with_capacity(ing_rows.len());
    for ir in ing_rows {
        let (avail, expired) = fetch_item_stock_in_tx(tx, scope, ir.0).await?;
        let (group_codes, substitution_candidates) =
            fetch_sub_candidates_in_tx(tx, scope, ir.0, cost_visible).await?;
        ingredients.push(ProductionRecipeIngContextDto {
            inventory_item_id: ir.0,
            sku_code: ir.1,
            item_name: ir.2,
            item_type: ir.3,
            unit_code: ir.4,
            qty_per_base_recipe: round_scale4(ir.5).to_string(),
            scales_with_yield: ir.6,
            is_packaging: ir.7,
            available_qty: avail.to_string(),
            expired_qty: expired.to_string(),
            reference_unit_cost: cost_visible.then(|| round_scale4(ir.8).to_string()),
            group_codes,
            substitution_candidates,
        });
    }

    type PoRow = (Uuid, Uuid, String, String, Option<NaiveDate>, String, Decimal, Decimal);
    let po_rows: Vec<PoRow> = sqlx::query_as(
        "SELECT o.id, oi.id, o.order_no, o.status::text, o.pickup_date, pv.name, oi.qty, \
                COALESCE((SELECT SUM(pbo.allocated_qty) FROM production_batch_orders pbo \
                          JOIN production_batches pb ON pb.id = pbo.production_batch_id \
                          WHERE pbo.tenant_id = o.tenant_id AND pbo.order_item_id = oi.id \
                            AND pb.deleted_at IS NULL AND pb.status <> 'CANCELLED'::production_batch_status \
                            AND ($4::uuid IS NULL OR pb.id <> $4)), 0) AS allocated \
         FROM orders o \
         JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
         JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
         WHERE o.tenant_id = $1 AND o.outlet_id = $2 AND o.order_type = 'PRE_ORDER' \
           AND o.status IN ('CONFIRMED', 'IN_PRODUCTION', 'AWAITING_VERIFICATION') \
           AND pv.linked_inventory_item_id = $3 \
         ORDER BY o.pickup_date ASC NULLS LAST, o.order_no ASC",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(out_id)
    .bind(exclude_batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let linkable_pos = po_rows
        .into_iter()
        .filter_map(|p| {
            let rem = round_scale4((p.6 - p.7).max(Decimal::ZERO));
            if rem <= Decimal::ZERO {
                return None;
            }
            Some(ProductionLinkablePoDto {
                order_id: p.0,
                order_item_id: p.1,
                order_no: p.2,
                order_status: p.3,
                pickup_date: p.4,
                variant_name: p.5,
                ordered_qty: round_scale4(p.6).to_string(),
                already_allocated_qty: round_scale4(p.7).to_string(),
                remaining_qty: rem.to_string(),
            })
        })
        .collect();

    Ok(ProductionRecipeContextDto {
        recipe_id,
        recipe_name: rname,
        output_inventory_item_id: out_id,
        output_item_name: out_name,
        output_unit_code: out_unit,
        base_recipe_multiplier: round_scale4(base_mult).to_string(),
        expected_yield_qty: round_scale4(exp_yield).to_string(),
        default_shelf_life_days: shelf_life,
        source_warehouse_name: source_wh_name,
        cost_visible,
        ingredients,
        linkable_pos,
    })
}
