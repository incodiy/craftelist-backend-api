use std::collections::{BTreeMap, HashMap};

use axum::http::HeaderMap;
use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{
    allocate_fefo, validate_production_transition, CoreError, InventoryLotInput,
    ProductionBatchStatus,
};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::inventory_common::ALERTS_CACHE_PREFIX;
use crate::services::recipe_hpp_types::map_db_err;

type LockedLotRow = (Uuid, Decimal, Decimal, Option<NaiveDate>, DateTime<Utc>);
type RecipeIngDemandRow = (
    Uuid,
    String,
    String,
    String,
    Decimal,
    bool,
    Option<String>,
    Option<String>,
);

/// Extracts and validates the required `Idempotency-Key` request header.
pub fn require_idempotency_key(headers: &HeaderMap) -> AppResult<String> {
    let raw = headers
        .get("idempotency-key")
        .or_else(|| headers.get("Idempotency-Key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if raw.len() < 8 || raw.len() > 120 {
        return Err(AppError::validation(
            "Idempotency-Key",
            "Header Idempotency-Key wajib diisi (8-120 karakter)",
        ));
    }
    Ok(raw.to_owned())
}

pub fn parse_batch_status(raw: &str) -> AppResult<ProductionBatchStatus> {
    match raw {
        "PLANNED" => Ok(ProductionBatchStatus::Planned),
        "IN_PROGRESS" => Ok(ProductionBatchStatus::InProgress),
        "COMPLETED" => Ok(ProductionBatchStatus::Completed),
        "FAILED_WRITTEN_OFF" => Ok(ProductionBatchStatus::FailedWrittenOff),
        "CANCELLED" => Ok(ProductionBatchStatus::Cancelled),
        other => Err(AppError::Conflict(format!(
            "Status batch produksi tidak dikenal: '{other}'"
        ))),
    }
}

pub fn guard_batch_transition(raw_from: &str, to: ProductionBatchStatus) -> AppResult<()> {
    let from = parse_batch_status(raw_from)?;
    validate_production_transition(from, to).map_err(|e| AppError::Conflict(e.to_string()))
}

/// Resolves an ingredient row against an optional substitution map inside the tenant
/// (supports M:N pivot `substitution_groups.code`, legacy string code, and item SKU).
async fn resolve_substituted_item(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &RecipeIngDemandRow,
    sub_map: &HashMap<String, Uuid>,
) -> AppResult<(Uuid, String)> {
    let mut target = sub_map
        .get(&row.1)
        .copied()
        .or_else(|| row.6.as_deref().and_then(|g| sub_map.get(g)).copied())
        .or_else(|| row.7.as_deref().and_then(|g| sub_map.get(g)).copied());

    if target.is_none() && !sub_map.is_empty() {
        let pivot_codes: Vec<(String,)> = sqlx::query_as(
            "SELECT sg.code FROM inventory_item_substitution_groups m \
             JOIN substitution_groups sg ON sg.id = m.substitution_group_id AND sg.tenant_id = m.tenant_id \
             WHERE m.tenant_id = $1 AND m.inventory_item_id = $2 \
               AND m.deleted_at IS NULL AND sg.deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(row.0)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        target = pivot_codes
            .into_iter()
            .find_map(|(c,)| sub_map.get(&c).copied());
    }

    let Some(repl_id) = target else {
        return Ok((row.0, row.2.clone()));
    };
    let repl: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, name FROM inventory_items WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(repl_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((id, name)) = repl else {
        return Err(AppError::validation(
            "substitution_map",
            "Bahan pengganti tidak ditemukan pada tenant ini",
        ));
    };
    if id != row.0 {
        // Validate replacement belongs to the same M:N pivot group (Enh-12) or legacy code.
        let group_match: (bool,) = sqlx::query_as(
            "SELECT EXISTS ( \
               SELECT 1 FROM inventory_item_substitution_groups g1 \
               JOIN inventory_item_substitution_groups g2 \
                 ON g2.tenant_id = g1.tenant_id AND g2.substitution_group_id = g1.substitution_group_id \
               WHERE g1.tenant_id=$1 AND g1.inventory_item_id=$2 AND g2.inventory_item_id=$3 \
             ) OR EXISTS ( \
               SELECT 1 FROM inventory_items orig \
               JOIN inventory_items alt ON alt.tenant_id = orig.tenant_id \
               WHERE orig.tenant_id=$1 AND orig.id=$2 AND alt.id=$3 \
                 AND orig.substitution_group IS NOT NULL AND orig.substitution_group <> '' \
                 AND UPPER(orig.substitution_group) = UPPER(COALESCE(alt.substitution_group, '')) \
             )",
        )
        .bind(tenant_id)
        .bind(row.0)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if !group_match.0 && sub_map.get(&row.1).copied() != Some(id) {
            return Err(AppError::validation(
                "substitution_map",
                "Bahan pengganti tidak berada dalam grup substitusi yang sama",
            ));
        }
    }
    Ok((id, name))
}

fn add_demand(map: &mut BTreeMap<Uuid, (String, Decimal)>, id: Uuid, name: String, qty: Decimal) {
    if qty <= Decimal::ZERO {
        return;
    }
    map.entry(id)
        .and_modify(|entry| entry.1 += qty)
        .or_insert((name, qty));
}

/// Expands a recipe's ingredient requirements (including 1-level SUB_RECIPE) scaled by `multiplier`.
pub async fn expand_recipe_demand_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    multiplier: Decimal,
    sub_map: &HashMap<String, Uuid>,
) -> AppResult<BTreeMap<Uuid, (String, Decimal)>> {
    let mut out: BTreeMap<Uuid, (String, Decimal)> = BTreeMap::new();
    let rows: Vec<RecipeIngDemandRow> = sqlx::query_as(
        "SELECT ri.inventory_item_id, ii.sku_code, ii.name, ii.item_type::text, \
                ri.qty_per_base_recipe, ri.scales_with_yield, ri.substitution_group, \
                ii.substitution_group \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.deleted_at IS NULL \
         WHERE ri.tenant_id=$1 AND ri.recipe_id=$2 AND ri.deleted_at IS NULL \
         ORDER BY ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for r in rows {
        let req_qty = if r.5 { r.4 * multiplier } else { r.4 };
        if req_qty <= Decimal::ZERO {
            continue;
        }
        if r.3 == "SUB_RECIPE" {
            let child: Option<(Uuid, Decimal, Decimal)> = sqlx::query_as(
                "SELECT id, base_recipe_multiplier, expected_yield_qty FROM recipes \
                 WHERE tenant_id=$1 AND output_inventory_item_id=$2 \
                   AND is_active=true AND deleted_at IS NULL \
                 ORDER BY version DESC LIMIT 1",
            )
            .bind(tenant_id)
            .bind(r.0)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_db_err)?;
            let Some((cid, cmult, cyield)) = child else {
                return Err(AppError::validation(
                    "recipe_id",
                    format!("Sub-recipe '{}' belum memiliki resep aktif", r.1),
                ));
            };
            if cyield <= Decimal::ZERO {
                return Err(AppError::validation(
                    "recipe_id",
                    "Yield sub-recipe harus > 0",
                ));
            }
            let crows: Vec<RecipeIngDemandRow> = sqlx::query_as(
                "SELECT ri.inventory_item_id, ii.sku_code, ii.name, ii.item_type::text, \
                        ri.qty_per_base_recipe, ri.scales_with_yield, ri.substitution_group, \
                        ii.substitution_group \
                 FROM recipe_ingredients ri \
                 JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.deleted_at IS NULL \
                 WHERE ri.tenant_id=$1 AND ri.recipe_id=$2 AND ri.deleted_at IS NULL",
            )
            .bind(tenant_id)
            .bind(cid)
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?;
            let factor = req_qty / cyield;
            for c in crows {
                if c.3 == "SUB_RECIPE" {
                    return Err(AppError::validation(
                        "recipe_id",
                        "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
                    ));
                }
                let cqty = if c.5 { c.4 * cmult } else { c.4 } * factor;
                let (eff_id, eff_name) =
                    resolve_substituted_item(tx, tenant_id, &c, sub_map).await?;
                add_demand(&mut out, eff_id, eff_name, cqty);
            }
            continue;
        }
        let (eff_id, eff_name) = resolve_substituted_item(tx, tenant_id, &r, sub_map).await?;
        add_demand(&mut out, eff_id, eff_name, req_qty);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub struct FefoDeductParams<'a> {
    pub tenant_id: Uuid,
    pub outlet_id: Uuid,
    pub item_id: Uuid,
    pub required_qty: Decimal,
    pub reference_date: NaiveDate,
    pub movement_type: &'a str,
    pub ref_table: &'a str,
    pub ref_id: Uuid,
    pub idem_prefix: &'a str,
    pub user_id: Option<Uuid>,
}

/// Locks lots deterministically (`ORDER BY id ASC`) and delegates FEFO allocation to `craftelist-core`.
pub async fn deduct_fefo_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: FefoDeductParams<'_>,
) -> AppResult<Decimal> {
    deduct_fefo_from_source_in_tx(tx, p, None).await
}

/// Same as `deduct_fefo_in_tx`, additionally allowing lots stored inside the outlet's configured
/// central-kitchen / production source warehouse (`outlets.production_source_warehouse_id`).
pub async fn deduct_fefo_from_source_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: FefoDeductParams<'_>,
    source_warehouse_id: Option<Uuid>,
) -> AppResult<Decimal> {
    let locked: Vec<LockedLotRow> = if let Some(wh_id) = source_warehouse_id {
        sqlx::query_as(
            "SELECT l.id, l.qty_remaining, l.remaining_value, l.expiry_date, l.created_at \
             FROM inventory_lots l \
             LEFT JOIN storage_locations sl ON sl.id = l.storage_location_id AND sl.tenant_id = l.tenant_id \
             WHERE l.tenant_id=$1 AND l.inventory_item_id=$3 \
               AND l.qty_remaining > 0 AND l.deleted_at IS NULL \
               AND (l.outlet_id=$2 OR sl.warehouse_id=$4) \
             ORDER BY l.id ASC \
             FOR UPDATE OF l",
        )
        .bind(p.tenant_id)
        .bind(p.outlet_id)
        .bind(p.item_id)
        .bind(wh_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?
    } else {
        sqlx::query_as(
            "SELECT id, qty_remaining, remaining_value, expiry_date, created_at \
             FROM inventory_lots \
             WHERE tenant_id=$1 AND outlet_id=$2 AND inventory_item_id=$3 \
               AND qty_remaining > 0 AND deleted_at IS NULL \
             ORDER BY id ASC \
             FOR UPDATE",
        )
        .bind(p.tenant_id)
        .bind(p.outlet_id)
        .bind(p.item_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?
    };

    let item_key = p.item_id.to_string();
    let inputs: Vec<InventoryLotInput> = locked
        .into_iter()
        .map(|r| InventoryLotInput {
            lot_id: r.0,
            item_id: item_key.clone(),
            qty_remaining: r.1,
            remaining_value: r.2,
            expiry_date: r.3,
            received_at: r.4,
        })
        .collect();

    let alloc = allocate_fefo(&item_key, p.required_qty, p.reference_date, &inputs).map_err(
        |err| match err {
            CoreError::InsufficientStock { .. } => AppError::Conflict(err.to_string()),
            other => AppError::validation("fefo", other.to_string()),
        },
    )?;

    for (idx, line) in alloc.allocations.iter().enumerate() {
        sqlx::query(
            "UPDATE inventory_lots \
             SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(line.lot_id)
        .bind(p.tenant_id)
        .bind(line.qty_remaining_after)
        .bind(line.remaining_value_after)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let idem = format!("{}:{idx}", p.idem_prefix);
        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, \
                 idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,$6::stock_movement_type,$7,$8,$9,$10,$11,$12)",
        )
        .bind(Uuid::now_v7())
        .bind(p.tenant_id)
        .bind(p.outlet_id)
        .bind(line.lot_id)
        .bind(p.item_id)
        .bind(p.movement_type)
        .bind(-line.allocated_qty)
        .bind(-line.allocated_cost)
        .bind(p.ref_table)
        .bind(p.ref_id)
        .bind(&idem)
        .bind(p.user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    Ok(alloc.total_allocated_cost)
}

pub async fn invalidate_alerts_cache(
    redis: &ConnectionManager,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) {
    let mut conn = redis.clone();
    let all_key = format!("{ALERTS_CACHE_PREFIX}:{tenant_id}:all");
    let _: Result<i64, _> = conn.del(&all_key).await;
    if let Some(oid) = outlet_id {
        let oid_key = format!("{ALERTS_CACHE_PREFIX}:{tenant_id}:{oid}");
        let _: Result<i64, _> = conn.del(&oid_key).await;
    }
}
