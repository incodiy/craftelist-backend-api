//! Shortage Board projection service (`Enh-25`):
//! - Partial-batch aware (`GREATEST(oi.qty - completed_allocated_qty, 0)`)
//! - Exact `COUNT(DISTINCT o.id)` for `IN_PRODUCTION` orders (no multi-recipe double-count)
//! - Chronological expiry cutoff per `pickup_date`
//! - Includes `ON_PRODUCTION` modifier material demand
//! - Returns contributing PO drill-down and M:N substitution candidates with live stock.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::production_dto::BatchSubCandidateDto;
use crate::routes::production_shortage_routes::{
    MaterialShortageDto, MaterialShortageItemDto, ShortageContributingOrderDto,
};
use crate::services::inventory_fefo_service::expand_recipe_demand_in_tx;
use crate::services::production_stock_helper::{
    fetch_item_image_url_in_tx, fetch_item_stock_in_tx, fetch_sub_candidates_in_tx,
    resolve_production_source_warehouse, ProductionStockScope,
};
use crate::services::recipe_hpp_types::map_db_err;

type PoLineDemandRow = (
    Uuid,
    String,
    String,
    NaiveDate,
    Uuid,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
);
type ModDemandRow = (Uuid, String, String, NaiveDate, Uuid, String, Decimal, Decimal);

struct DemandAgg {
    name: String,
    confirmed: Decimal,
    potential: Decimal,
    confirmed_by_date: BTreeMap<NaiveDate, Decimal>,
    earliest_pickup: Option<NaiveDate>,
    orders: Vec<ShortageContributingOrderDto>,
}

pub async fn compute_material_shortages_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
    req_outlet_id: Option<Uuid>,
    date_from: NaiveDate,
    date_to: NaiveDate,
    cost_visible: bool,
) -> AppResult<MaterialShortageDto> {
    if date_to < date_from {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }

    let is_all_outlets = req_outlet_id.is_none();
    let (source_wh_id, source_wh_name, outlet_count): (Option<Uuid>, String, i64) =
        match req_outlet_id {
            Some(oid) => {
                let (wid, wname) =
                    resolve_production_source_warehouse(tx, tenant_id, oid).await?;
                (wid, wname, 1)
            }
            None => {
                let (cnt,): (i64,) = sqlx::query_as(
                    "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL \
                       AND (CARDINALITY($2::uuid[]) = 0 OR id = ANY($2::uuid[]))",
                )
                .bind(tenant_id)
                .bind(allowed_outlets)
                .fetch_one(&mut **tx)
                .await
                .map_err(map_db_err)?;
                let label = if allowed_outlets.is_empty() {
                    "Semua Gudang & Outlet".to_owned()
                } else {
                    format!("{cnt} Outlet Ditugaskan")
                };
                (None, label, cnt)
            }
        };

    // Per order-item row subtracting any already-COMPLETED batch allocation (partial-batch safe).
    let po_lines: Vec<PoLineDemandRow> = sqlx::query_as(
        "SELECT o.id, o.order_no, o.status::text, o.pickup_date, r.id, \
                oi.qty, \
                COALESCE((SELECT SUM(pbo.allocated_qty) FROM production_batch_orders pbo \
                          JOIN production_batches pb ON pb.id = pbo.production_batch_id \
                          WHERE pbo.tenant_id = o.tenant_id AND pbo.order_item_id = oi.id \
                            AND pb.status = 'COMPLETED'::production_batch_status \
                            AND pb.deleted_at IS NULL), 0) AS completed_alloc, \
                r.base_recipe_multiplier, r.expected_yield_qty \
         FROM orders o \
         JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
         JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
         JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
            AND r.tenant_id = o.tenant_id AND r.is_active = TRUE AND r.deleted_at IS NULL \
            AND r.expected_yield_qty > 0 \
         WHERE o.tenant_id = $1 \
           AND ($2::uuid IS NULL OR o.outlet_id = $2) \
           AND (CARDINALITY($3::uuid[]) = 0 OR o.outlet_id = ANY($3::uuid[])) \
           AND o.order_type = 'PRE_ORDER' \
           AND o.pickup_date BETWEEN $4 AND $5 \
           AND o.status IN ('CONFIRMED', 'PENDING_PAYMENT', 'AWAITING_VERIFICATION', 'IN_PRODUCTION') \
         ORDER BY o.pickup_date ASC, o.order_no ASC",
    )
    .bind(tenant_id)
    .bind(req_outlet_id)
    .bind(allowed_outlets)
    .bind(date_from)
    .bind(date_to)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let empty_subs = HashMap::new();
    let mut demand_map: BTreeMap<Uuid, DemandAgg> = BTreeMap::new();
    let mut in_prod_orders: HashSet<Uuid> = HashSet::new();

    for (oid, order_no, status, pickup_date, rid, ordered_qty, completed_alloc, bmult, eyield) in
        po_lines
    {
        let rem_qty = (ordered_qty - completed_alloc).max(Decimal::ZERO);
        if rem_qty <= Decimal::ZERO {
            continue;
        }
        let is_confirmed = status == "CONFIRMED" || status == "IN_PRODUCTION";
        if status == "IN_PRODUCTION" {
            in_prod_orders.insert(oid);
        }
        let mult = rem_qty * (bmult / eyield);
        let dem = expand_recipe_demand_in_tx(tx, tenant_id, rid, mult, &empty_subs).await?;
        for (iid, (name, qty)) in dem {
            record_demand(
                &mut demand_map,
                iid,
                name,
                qty,
                is_confirmed,
                oid,
                &order_no,
                &status,
                pickup_date,
                "RECIPE",
            );
        }
    }

    // Include un-deducted ON_PRODUCTION modifier material demand.
    let mod_rows: Vec<ModDemandRow> = sqlx::query_as(
        "SELECT o.id, o.order_no, o.status::text, o.pickup_date, \
                oim.linked_inventory_item_id, ii.name, oim.linked_qty_base, oi.qty \
         FROM orders o \
         JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
         JOIN order_item_modifiers oim ON oim.order_item_id = oi.id AND oim.tenant_id = o.tenant_id \
         JOIN inventory_items ii ON ii.id = oim.linked_inventory_item_id AND ii.deleted_at IS NULL \
         WHERE o.tenant_id = $1 \
           AND ($2::uuid IS NULL OR o.outlet_id = $2) \
           AND (CARDINALITY($3::uuid[]) = 0 OR o.outlet_id = ANY($3::uuid[])) \
           AND o.order_type = 'PRE_ORDER' \
           AND o.pickup_date BETWEEN $4 AND $5 \
           AND o.status IN ('CONFIRMED', 'PENDING_PAYMENT', 'AWAITING_VERIFICATION', 'IN_PRODUCTION') \
           AND oim.deduction_trigger_snapshot = 'ON_PRODUCTION' \
           AND oim.stock_deducted_at IS NULL \
           AND oim.linked_inventory_item_id IS NOT NULL \
           AND oim.linked_qty_base IS NOT NULL \
         ORDER BY o.pickup_date ASC, o.order_no ASC",
    )
    .bind(tenant_id)
    .bind(req_outlet_id)
    .bind(allowed_outlets)
    .bind(date_from)
    .bind(date_to)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (oid, order_no, status, pickup_date, iid, name, unit_qty, order_qty) in mod_rows {
        let qty = round_scale4(unit_qty * order_qty);
        if qty <= Decimal::ZERO {
            continue;
        }
        let is_confirmed = status == "CONFIRMED" || status == "IN_PRODUCTION";
        if status == "IN_PRODUCTION" {
            in_prod_orders.insert(oid);
        }
        record_demand(
            &mut demand_map,
            iid,
            name,
            qty,
            is_confirmed,
            oid,
            &order_no,
            &status,
            pickup_date,
            "MODIFIER",
        );
    }

    let mut items = Vec::with_capacity(demand_map.len());
    for (iid, agg) in demand_map {
        let (sku_code, unit_code, image_url) =
            fetch_item_image_url_in_tx(tx, tenant_id, iid).await?;
        let cutoff_for_item = agg.earliest_pickup.unwrap_or(date_to);
        let scope = ProductionStockScope {
            tenant_id,
            outlet_id: req_outlet_id,
            source_wh_id,
            allowed_outlets,
            cutoff_date: cutoff_for_item,
        };
        let (elig_stock, expired_stock) = fetch_item_stock_in_tx(tx, scope, iid).await?;

        // Chronological shortage calculation across each PO's pickup_date so near-expiry lots
        // properly cover earlier POs while flagging later POs whose pickup is after expiry.
        let shortage = compute_chronological_shortage(
            tx,
            tenant_id,
            req_outlet_id,
            source_wh_id,
            allowed_outlets,
            iid,
            &agg.confirmed_by_date,
        )
        .await?;

        let (_, sub_cands): (Vec<String>, Vec<BatchSubCandidateDto>) =
            fetch_sub_candidates_in_tx(tx, scope, iid, cost_visible).await?;

        items.push(MaterialShortageItemDto {
            inventory_item_id: iid,
            sku_code,
            item_name: agg.name,
            base_unit_code: unit_code,
            image_url,
            confirmed_demand_qty: round_scale4(agg.confirmed).to_string(),
            potential_demand_qty: round_scale4(agg.potential).to_string(),
            eligible_stock_qty: elig_stock.to_string(),
            expired_excluded_qty: expired_stock.to_string(),
            has_expired_stock_excluded: expired_stock > Decimal::ZERO,
            shortage_qty: shortage.to_string(),
            earliest_pickup_date: agg.earliest_pickup,
            status: if shortage > Decimal::ZERO {
                "BELI".to_owned()
            } else {
                "CUKUP".to_owned()
            },
            contributing_orders: agg.orders,
            substitution_candidates: sub_cands,
        });
    }

    Ok(MaterialShortageDto {
        source_warehouse_id: source_wh_id,
        source_warehouse_name: source_wh_name,
        is_all_outlets,
        outlet_count,
        expiry_cutoff_date: date_to,
        in_production_order_count: in_prod_orders.len() as i64,
        items,
    })
}

#[allow(clippy::too_many_arguments)]
fn record_demand(
    map: &mut BTreeMap<Uuid, DemandAgg>,
    iid: Uuid,
    name: String,
    qty: Decimal,
    is_confirmed: bool,
    order_id: Uuid,
    order_no: &str,
    status: &str,
    pickup_date: NaiveDate,
    source_kind: &str,
) {
    let entry = map.entry(iid).or_insert_with(|| DemandAgg {
        name,
        confirmed: Decimal::ZERO,
        potential: Decimal::ZERO,
        confirmed_by_date: BTreeMap::new(),
        earliest_pickup: None,
        orders: Vec::new(),
    });
    if is_confirmed {
        entry.confirmed += qty;
        *entry.confirmed_by_date.entry(pickup_date).or_insert(Decimal::ZERO) += qty;
        entry.earliest_pickup = Some(
            entry
                .earliest_pickup
                .map_or(pickup_date, |cur| cur.min(pickup_date)),
        );
    } else {
        entry.potential += qty;
        if entry.earliest_pickup.is_none() {
            entry.earliest_pickup = Some(pickup_date);
        }
    }
    entry.orders.push(ShortageContributingOrderDto {
        order_id,
        order_no: order_no.to_owned(),
        order_status: status.to_owned(),
        pickup_date,
        demand_qty: round_scale4(qty).to_string(),
        source_kind: source_kind.to_owned(),
        is_confirmed,
    });
}

async fn compute_chronological_shortage(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req_outlet_id: Option<Uuid>,
    source_wh_id: Option<Uuid>,
    allowed_outlets: &[Uuid],
    item_id: Uuid,
    confirmed_by_date: &BTreeMap<NaiveDate, Decimal>,
) -> AppResult<Decimal> {
    if confirmed_by_date.is_empty() {
        return Ok(Decimal::ZERO);
    }
    // Load active lots ordered by earliest expiry first (same FEFO order as allocation).
    let mut lots: Vec<(Option<NaiveDate>, Decimal)> = sqlx::query_as(
        "SELECT l.expiry_date, l.qty_remaining \
         FROM inventory_lots l \
         LEFT JOIN storage_locations sl ON sl.id = l.storage_location_id AND sl.tenant_id = l.tenant_id \
         WHERE l.tenant_id = $1 AND l.inventory_item_id = $2 \
           AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
           AND ( \
                ($4::uuid IS NOT NULL AND (l.outlet_id = $4 OR ($3::uuid IS NOT NULL AND sl.warehouse_id = $3))) \
                OR ($4::uuid IS NULL AND (CARDINALITY($5::uuid[]) = 0 OR l.outlet_id = ANY($5::uuid[]))) \
           ) \
         ORDER BY (l.expiry_date IS NULL) ASC, l.expiry_date ASC, l.created_at ASC",
    )
    .bind(tenant_id)
    .bind(item_id)
    .bind(source_wh_id)
    .bind(req_outlet_id)
    .bind(allowed_outlets)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut total_short = Decimal::ZERO;
    for (&pickup_date, &req_qty) in confirmed_by_date {
        let mut rem = req_qty;
        for (exp, qty) in lots.iter_mut() {
            if rem <= Decimal::ZERO {
                break;
            }
            if *qty <= Decimal::ZERO || exp.is_some_and(|d| d < pickup_date) {
                continue;
            }
            let take = rem.min(*qty);
            *qty -= take;
            rem -= take;
        }
        total_short += rem;
    }
    Ok(round_scale4(total_short))
}
