use chrono::NaiveDate;
use craftelist_core::{compute_actual_unit_cogs, round_scale4, ProductionBatchStatus};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::production_dto::{
    parse_sub_map, CompleteProductionBatchRequest, ProductionBatchDto,
};
use crate::services::inventory_fefo_service::{
    deduct_fefo_from_source_in_tx, expand_recipe_demand_in_tx, guard_batch_transition,
    FefoDeductParams,
};
use crate::services::production_service::{escape_like, fetch_one_batch_in_tx, sanitize_notes};
use crate::services::production_stock_helper::{
    fetch_tenant_today_in_tx, resolve_production_source_warehouse,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec};

async fn resolve_output_location(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    requested: Option<Uuid>,
    default_loc: Option<Uuid>,
) -> AppResult<Uuid> {
    if let Some(req_loc) = requested {
        let loc_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT sl.id FROM storage_locations sl
             JOIN warehouses w ON w.id = sl.warehouse_id
             WHERE sl.id = $1 AND sl.tenant_id = $2 AND sl.deleted_at IS NULL
               AND w.deleted_at IS NULL
               AND (w.outlet_id = $3 OR w.is_central_kitchen = true)",
        )
        .bind(req_loc)
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        return loc_ok.map(|r| r.0).ok_or_else(|| {
            AppError::validation(
                "output_storage_location_id",
                "Lokasi simpan tidak berada pada outlet ini atau dapur pusat",
            )
        });
    }
    if let Some(id) = default_loc {
        return Ok(id);
    }
    sqlx::query_as::<_, (Uuid,)>(
        "SELECT sl.id FROM storage_locations sl
         JOIN warehouses w ON w.id = sl.warehouse_id
         WHERE sl.tenant_id = $1 AND sl.deleted_at IS NULL AND w.deleted_at IS NULL
         ORDER BY (w.outlet_id = $2) DESC NULLS LAST, w.is_central_kitchen DESC, sl.created_at ASC
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?
    .map(|r| r.0)
    .ok_or_else(|| {
        AppError::validation(
            "output_storage_location_id",
            "Lokasi penyimpanan output belum tersedia",
        )
    })
}

#[allow(clippy::too_many_arguments)]
async fn deduct_on_production_modifiers_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    source_wh_id: Option<Uuid>,
    batch_id: Uuid,
    reference_date: NaiveDate,
    idem: &str,
    user_id: Uuid,
) -> AppResult<Decimal> {
    type ProdModRow = (Uuid, Option<Uuid>, Option<Decimal>, Decimal);
    let mods: Vec<ProdModRow> = sqlx::query_as(
        "SELECT oim.id, oim.linked_inventory_item_id, oim.linked_qty_base, pbo.allocated_qty
         FROM production_batch_orders pbo
         JOIN order_item_modifiers oim ON oim.order_item_id = pbo.order_item_id
         WHERE pbo.tenant_id = $1 AND pbo.production_batch_id = $2
           AND oim.deduction_trigger_snapshot = 'ON_PRODUCTION'
           AND oim.stock_deducted_at IS NULL
         ORDER BY oim.created_at ASC",
    )
    .bind(tenant_id)
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut total_mod_cost = Decimal::ZERO;
    for (oim_id, opt_item, opt_qty, alloc_qty) in mods {
        if let (Some(item_id), Some(unit_qty)) = (opt_item, opt_qty) {
            let req_qty = round_scale4(unit_qty * alloc_qty);
            if req_qty <= Decimal::ZERO {
                continue;
            }
            let prefix = format!("prod_complete:{idem}:mod:{oim_id}");
            let cost = deduct_fefo_from_source_in_tx(
                tx,
                FefoDeductParams {
                    tenant_id,
                    outlet_id,
                    item_id,
                    required_qty: req_qty,
                    reference_date,
                    movement_type: "MODIFIER_CONSUME",
                    ref_table: "production_batches",
                    ref_id: batch_id,
                    idem_prefix: &prefix,
                    user_id: Some(user_id),
                },
                source_wh_id,
            )
            .await?;
            sqlx::query(
                "UPDATE order_item_modifiers
                 SET direct_cogs_snapshot = $3, stock_deducted_at = NOW()
                 WHERE id = $1 AND tenant_id = $2",
            )
            .bind(oim_id)
            .bind(tenant_id)
            .bind(cost)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            total_mod_cost += cost;
        }
    }
    Ok(round_scale4(total_mod_cost))
}

pub async fn complete_batch_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    batch_id: Uuid,
    idem: &str,
    cost_visible: bool,
    req: &CompleteProductionBatchRequest,
) -> AppResult<(bool, Option<Uuid>, ProductionBatchDto)> {
    let actual_yield = parse_non_neg_dec("actual_yield_qty", &req.actual_yield_qty)?;
    let notes = sanitize_notes(req.notes.clone())?;
    let today = fetch_tenant_today_in_tx(tx, tenant_id).await?;

    if actual_yield.is_zero() && req.waste_reason_id.is_none() {
        return Err(AppError::validation(
            "waste_reason_id",
            "Alasan gagal produksi wajib diisi ketika hasil aktual = 0",
        ));
    }
    if actual_yield > Decimal::ZERO {
        if let Some(exp) = req.output_expiry_date {
            if exp < today {
                return Err(AppError::validation(
                    "output_expiry_date",
                    "Tanggal kedaluwarsa output tidak boleh lebih awal dari hari ini",
                ));
            }
        }
    }

    type LockedBatch = (
        Uuid,
        Uuid,
        Decimal,
        String,
        Option<serde_json::Value>,
        Option<String>,
    );
    let cur: Option<LockedBatch> = sqlx::query_as(
        "SELECT outlet_id, recipe_id, multiplier, status::text, substitution_map_json, notes
         FROM production_batches WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id, recipe_id, mult, status_str, sub_raw, existing_notes)) = cur else {
        return Err(AppError::NotFound(
            "Batch produksi tidak ditemukan".to_owned(),
        ));
    };

    let replay_prefix = format!("prod_complete:{}:%", escape_like(idem));
    let seen: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_movements
         WHERE tenant_id = $1 AND ref_table = 'production_batches' AND ref_id = $2
           AND idempotency_key LIKE $3 ESCAPE '\\'",
    )
    .bind(tenant_id)
    .bind(batch_id)
    .bind(&replay_prefix)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if seen.0 > 0 {
        let dto = fetch_one_batch_in_tx(tx, tenant_id, batch_id, cost_visible).await?;
        return Ok((true, None, dto));
    }

    let target_fsm = if actual_yield.is_zero() {
        ProductionBatchStatus::FailedWrittenOff
    } else {
        ProductionBatchStatus::Completed
    };
    guard_batch_transition(&status_str, target_fsm)?;

    let effective_waste_reason = if actual_yield.is_zero() {
        let wr_id = req.waste_reason_id.ok_or_else(|| {
            AppError::validation("waste_reason_id", "Alasan gagal produksi wajib diisi")
        })?;
        let wr_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM waste_reasons WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(wr_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if wr_ok.is_none() {
            return Err(AppError::validation(
                "waste_reason_id",
                "Alasan gagal produksi tidak ditemukan atau sudah dihapus",
            ));
        }
        Some(wr_id)
    } else {
        None
    };

    // Central kitchen warehouse support (Enh-25 P0-2): consistent with Shortage Board.
    let (source_wh_id, _) =
        resolve_production_source_warehouse(tx, tenant_id, outlet_id).await?;

    let sub_map = parse_sub_map(sub_raw);
    let demand = expand_recipe_demand_in_tx(tx, tenant_id, recipe_id, mult, &sub_map).await?;
    let mut recipe_cost = Decimal::ZERO;
    for (item_id, (_name, req_qty)) in demand {
        let prefix = format!("prod_complete:{idem}:{item_id}");
        recipe_cost += deduct_fefo_from_source_in_tx(
            tx,
            FefoDeductParams {
                tenant_id,
                outlet_id,
                item_id,
                required_qty: req_qty,
                reference_date: today,
                movement_type: "PRODUCTION_CONSUME",
                ref_table: "production_batches",
                ref_id: batch_id,
                idem_prefix: &prefix,
                user_id: Some(user_id),
            },
            source_wh_id,
        )
        .await?;
    }
    recipe_cost = round_scale4(recipe_cost);

    // Enh-25 P0-6: Track PO-specific ON_PRODUCTION modifier cost separately so generic
    // finished-good inventory_lots.actual_unit_cost is NOT polluted for walk-in/excess units.
    let modifier_cost = deduct_on_production_modifiers_in_tx(
        tx,
        tenant_id,
        outlet_id,
        source_wh_id,
        batch_id,
        today,
        idem,
        user_id,
    )
    .await?;
    let total_cost = round_scale4(recipe_cost + modifier_cost);

    let recipe_costing = compute_actual_unit_cogs(recipe_cost, actual_yield)
        .map_err(|e| AppError::validation("actual_yield_qty", e.to_string()))?;

    let (new_status, unit_cogs, waste_exp, out_lot_id) = if let Some(u_cogs) =
        recipe_costing.unit_cogs
    {
        let out_item: (Uuid, Option<Uuid>) = sqlx::query_as(
            "SELECT ii.id, ii.default_storage_location_id FROM recipes r
             JOIN inventory_items ii ON ii.id = r.output_inventory_item_id
             WHERE r.id = $1 AND r.tenant_id = $2",
        )
        .bind(recipe_id)
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let loc_id = resolve_output_location(
            tx,
            tenant_id,
            outlet_id,
            req.output_storage_location_id,
            out_item.1,
        )
        .await?;

        let lid = Uuid::now_v7();
        let lid_hex = lid.simple().to_string();
        let lot_code = format!(
            "PRD-{}-{}",
            today.format("%Y%m%d"),
            lid_hex[lid_hex.len() - 8..].to_ascii_uppercase()
        );
        sqlx::query(
            "INSERT INTO inventory_lots
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code,
                 source_type, source_ref_id, produced_at, expiry_date, qty_initial, qty_remaining,
                 initial_total_value, remaining_value, actual_unit_cost)
             VALUES ($1,$2,$3,$4,$5,$6,'PRODUCTION'::inventory_lot_source_type,$7,NOW(),$8,$9,$9,$10,$10,$11)",
        )
        .bind(lid).bind(tenant_id).bind(outlet_id).bind(loc_id).bind(out_item.0)
        .bind(&lot_code).bind(batch_id).bind(req.output_expiry_date).bind(actual_yield)
        .bind(recipe_cost).bind(u_cogs)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type,
                 qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id)
             VALUES ($1,$2,$3,$4,$5,'PRODUCTION_OUT'::stock_movement_type,$6,$7,'production_batches',$8,$9,$10)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(lid).bind(out_item.0)
        .bind(actual_yield).bind(recipe_cost).bind(batch_id)
        .bind(format!("prod_complete:{idem}:out")).bind(user_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        ("COMPLETED", u_cogs, Decimal::ZERO, Some(lid))
    } else {
        // ADR-017 / AC #5: Single-source waste ONLY on production_batches (ZERO lot_write_offs row!)
        ("FAILED_WRITTEN_OFF", Decimal::ZERO, total_cost, None)
    };

    let final_notes = notes.or(existing_notes);
    sqlx::query(
        "UPDATE production_batches
         SET status = $3::production_batch_status, actual_yield_qty = $4,
             total_actual_material_cost = $5, modifier_material_cost = $6,
             unit_direct_cogs = $7, waste_spoilage_expense = $8, waste_reason_id = $9,
             output_lot_id = $10, notes = $11, completed_by_user_id = $12,
             completed_at = NOW(), updated_at = NOW()
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .bind(new_status)
    .bind(actual_yield)
    .bind(total_cost)
    .bind(modifier_cost)
    .bind(unit_cogs)
    .bind(waste_exp)
    .bind(effective_waste_reason)
    .bind(out_lot_id)
    .bind(final_notes)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let dto = fetch_one_batch_in_tx(tx, tenant_id, batch_id, cost_visible).await?;
    Ok((false, Some(outlet_id), dto))
}
