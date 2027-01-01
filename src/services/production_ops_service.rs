//! Production batch summary, edit (`PLANNED`), soft-delete (`CANCELLED`),
//! and stock movement history (`Enh-25`).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::db::rls_tx::with_auth_tx;
use crate::routes::production_dto::{
    parse_sub_map, BatchActorIds, BatchMovementDto, LinkedOrderInput, ProductionBatchDto,
    ProductionBatchSummaryDto, UpdateProductionBatchRequest,
};
use crate::services::production_service::{fetch_one_batch_in_tx, sanitize_notes};
use crate::services::production_stock_helper::validate_substitution_map_in_tx;
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

/// Server-authoritative KPI summary for Production Batches tab (outlet- & RBAC-scoped).
pub async fn fetch_batch_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
    req_outlet_id: Option<Uuid>,
    cost_visible: bool,
) -> AppResult<ProductionBatchSummaryDto> {
    type SumRow = (i64, i64, i64, i64, i64, i64, Decimal, Decimal, Decimal);
    let r: SumRow = sqlx::query_as(
        "SELECT \
            COUNT(*), \
            COUNT(*) FILTER (WHERE status = 'PLANNED'), \
            COUNT(*) FILTER (WHERE status = 'IN_PROGRESS'), \
            COUNT(*) FILTER (WHERE status = 'COMPLETED'), \
            COUNT(*) FILTER (WHERE status = 'FAILED_WRITTEN_OFF'), \
            COUNT(*) FILTER (WHERE status = 'CANCELLED'), \
            COALESCE(SUM(total_actual_material_cost) FILTER (WHERE status = 'COMPLETED'), 0), \
            COALESCE(SUM(waste_spoilage_expense), 0), \
            COALESCE(SUM(modifier_material_cost), 0) \
         FROM production_batches \
         WHERE tenant_id = $1 AND deleted_at IS NULL \
           AND ($2::uuid IS NULL OR outlet_id = $2) \
           AND (CARDINALITY($3::uuid[]) = 0 OR outlet_id = ANY($3::uuid[]))",
    )
    .bind(tenant_id)
    .bind(req_outlet_id)
    .bind(allowed_outlets)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(ProductionBatchSummaryDto {
        total_batches: r.0,
        planned_count: r.1,
        in_progress_count: r.2,
        completed_count: r.3,
        failed_count: r.4,
        cancelled_count: r.5,
        total_completed_material_cost: cost_visible.then(|| round_scale4(r.6).to_string()),
        total_waste_expense: cost_visible.then(|| round_scale4(r.7).to_string()),
        total_modifier_material_cost: cost_visible.then(|| round_scale4(r.8).to_string()),
        cost_visible,
    })
}

/// Validates and inserts `production_batch_orders` rows (`PRE_ORDER`, active status, matching SKU,
/// and no over-allocation beyond remaining `order_items.qty`).
pub async fn insert_validated_linked_orders_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    recipe_output_item_id: Uuid,
    batch_id: Uuid,
    links: &[LinkedOrderInput],
) -> AppResult<()> {
    let mut seen_items: HashMap<Uuid, Decimal> = HashMap::new();
    for link in links {
        let qty = parse_pos_dec("allocated_qty", &link.allocated_qty)?;
        let Some(oi_id) = link.order_item_id else {
            return Err(AppError::validation(
                "linked_orders.order_item_id",
                "order_item_id wajib diisi untuk tautan batch PO",
            ));
        };
        let row: Option<(String, String, Uuid, Decimal)> = sqlx::query_as(
            "SELECT o.order_type::text, o.status::text, pv.linked_inventory_item_id, oi.qty \
             FROM order_items oi \
             JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
             JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
             WHERE oi.id = $1 AND o.id = $2 AND o.tenant_id = $3 AND o.outlet_id = $4 \
             FOR UPDATE OF oi",
        )
        .bind(oi_id)
        .bind(link.order_id)
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let Some((otype, ostatus, fg_id, ordered_qty)) = row else {
            return Err(AppError::validation(
                "linked_orders",
                "Pesanan atau item pesanan tidak ditemukan pada outlet ini",
            ));
        };
        if otype != "PRE_ORDER" {
            return Err(AppError::validation(
                "linked_orders",
                "Hanya pesanan Pre-Order yang dapat ditautkan ke batch produksi",
            ));
        }
        if !matches!(
            ostatus.as_str(),
            "CONFIRMED" | "IN_PRODUCTION" | "AWAITING_VERIFICATION"
        ) {
            return Err(AppError::validation(
                "linked_orders",
                format!("Status pesanan '{ostatus}' tidak dapat ditautkan ke batch produksi"),
            ));
        }
        if fg_id != recipe_output_item_id {
            return Err(AppError::validation(
                "linked_orders",
                "Produk item Pre-Order tidak sesuai dengan produk output resep batch ini",
            ));
        }

        let (already,): (Decimal,) = sqlx::query_as(
            "SELECT COALESCE(SUM(pbo.allocated_qty), 0) \
             FROM production_batch_orders pbo \
             JOIN production_batches pb ON pb.id = pbo.production_batch_id \
             WHERE pbo.tenant_id = $1 AND pbo.order_item_id = $2 \
               AND pb.deleted_at IS NULL AND pb.status <> 'CANCELLED'::production_batch_status \
               AND pb.id <> $3",
        )
        .bind(tenant_id)
        .bind(oi_id)
        .bind(batch_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let acc = seen_items.entry(oi_id).or_insert(Decimal::ZERO);
        *acc += qty;
        if already + *acc > ordered_qty {
            return Err(AppError::validation(
                "linked_orders",
                format!(
                    "Total alokasi melebihi kuantitas pesanan (dipesan {}, sudah dialokasikan {})",
                    round_scale4(ordered_qty),
                    round_scale4(already)
                ),
            ));
        }

        sqlx::query(
            "INSERT INTO production_batch_orders \
                (id, tenant_id, production_batch_id, order_id, order_item_id, allocated_qty) \
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(batch_id)
        .bind(link.order_id)
        .bind(oi_id)
        .bind(qty)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

/// Updates a `PLANNED` batch in place (`FOR UPDATE`, anti-silent-reset on optional fields).
pub async fn update_batch_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
    cost_visible: bool,
    req: &UpdateProductionBatchRequest,
) -> AppResult<ProductionBatchDto> {
    type CurRow = (
        Uuid,
        Uuid,
        Decimal,
        String,
        Option<serde_json::Value>,
        Option<String>,
    );
    let cur: Option<CurRow> = sqlx::query_as(
        "SELECT outlet_id, recipe_id, multiplier, status::text, substitution_map_json, notes \
         FROM production_batches WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((cur_outlet, cur_recipe, cur_mult, status_str, cur_sub, cur_notes)) = cur else {
        return Err(AppError::NotFound("Batch produksi tidak ditemukan".to_owned()));
    };
    if status_str != "PLANNED" {
        return Err(AppError::Conflict(
            "Hanya batch berstatus Terjadwal (PLANNED) yang dapat diubah".to_owned(),
        ));
    }

    let outlet_id = req.outlet_id.unwrap_or(cur_outlet);
    let recipe_id = req.recipe_id.unwrap_or(cur_recipe);
    let mult = match req.multiplier.as_deref() {
        Some(m) => parse_pos_dec("multiplier", m)?,
        None => cur_mult,
    };
    let notes = match req.notes.as_ref() {
        Some(n) => sanitize_notes(Some(n.clone()))?,
        None => cur_notes,
    };

    let rec: Option<(Uuid, Decimal, Decimal)> = sqlx::query_as(
        "SELECT output_inventory_item_id, base_recipe_multiplier, expected_yield_qty \
         FROM recipes WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((output_item_id, base_mult, base_yield)) = rec else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    if base_mult <= Decimal::ZERO || base_yield <= Decimal::ZERO {
        return Err(AppError::validation(
            "recipe_id",
            "Konfigurasi multiplier atau hasil resep tidak valid (harus > 0)",
        ));
    }
    let exp_yield = round_scale4(base_yield * (mult / base_mult));

    let sub_map = match req.substitution_map.as_ref() {
        Some(s) => s.clone(),
        None => parse_sub_map(cur_sub),
    };
    validate_substitution_map_in_tx(tx, tenant_id, recipe_id, &sub_map).await?;
    let sub_json = if sub_map.is_empty() {
        None
    } else {
        Some(serde_json::to_value(&sub_map).map_err(|e| AppError::Internal(e.to_string()))?)
    };

    sqlx::query(
        "UPDATE production_batches \
         SET outlet_id = $3, recipe_id = $4, multiplier = $5, expected_yield_qty = $6, \
             substitution_map_json = $7, notes = $8, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(recipe_id)
    .bind(mult)
    .bind(exp_yield)
    .bind(sub_json)
    .bind(notes)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    if let Some(ref new_links) = req.linked_orders {
        sqlx::query(
            "DELETE FROM production_batch_orders WHERE tenant_id = $1 AND production_batch_id = $2",
        )
        .bind(tenant_id)
        .bind(batch_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
        insert_validated_linked_orders_in_tx(
            tx,
            tenant_id,
            outlet_id,
            output_item_id,
            batch_id,
            new_links,
        )
        .await?;
    }

    fetch_one_batch_in_tx(tx, tenant_id, batch_id, cost_visible).await
}

/// Soft-deletes a `CANCELLED` batch only (`FOR UPDATE`).
pub async fn delete_batch_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
) -> AppResult<()> {
    let cur: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM production_batches \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((status_str,)) = cur else {
        return Err(AppError::NotFound("Batch produksi tidak ditemukan".to_owned()));
    };
    if status_str != "CANCELLED" {
        return Err(AppError::Conflict(
            "Hanya batch berstatus Dibatalkan (CANCELLED) yang dapat dihapus".to_owned(),
        ));
    }
    sqlx::query(
        "UPDATE production_batches SET deleted_at = NOW(), updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(())
}

/// Resolves audit actor `full_name`s outside `with_tenant_tx` via `with_auth_tx`
/// (matching `member_service.rs`, since `craftelist_role_tenant` has zero grants on `users`).
pub async fn enrich_batches_actor_names(
    pg: &sqlx::PgPool,
    pairs: Vec<(ProductionBatchDto, BatchActorIds)>,
) -> AppResult<Vec<ProductionBatchDto>> {
    let mut ids: Vec<Uuid> = pairs
        .iter()
        .flat_map(|(_, a)| a.iter().copied().flatten())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(pairs.into_iter().map(|(d, _)| d).collect());
    }
    let rows: Vec<(Uuid, String)> = with_auth_tx(pg, move |mut tx| async move {
        let list = sqlx::query_as("SELECT id, full_name FROM users WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
        Ok((list, tx))
    })
    .await?;
    let map: HashMap<Uuid, String> = rows.into_iter().collect();
    Ok(pairs
        .into_iter()
        .map(|(mut dto, a)| {
            dto.created_by_name = a[0].and_then(|id| map.get(&id).cloned());
            dto.started_by_name = a[1].and_then(|id| map.get(&id).cloned());
            dto.completed_by_name = a[2].and_then(|id| map.get(&id).cloned());
            dto.cancelled_by_name = a[3].and_then(|id| map.get(&id).cloned());
            dto
        })
        .collect())
}

pub async fn enrich_single_batch_actors(
    pg: &sqlx::PgPool,
    dto: ProductionBatchDto,
    actors: BatchActorIds,
) -> AppResult<ProductionBatchDto> {
    let mut out = enrich_batches_actor_names(pg, vec![(dto, actors)]).await?;
    out.pop().ok_or_else(|| AppError::Internal("enrich actor failed".to_owned()))
}

/// Fetches stock movements recorded against a batch (masked when `!cost_visible`).
pub async fn fetch_batch_movements_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
    cost_visible: bool,
) -> AppResult<Vec<BatchMovementDto>> {
    type MovRow = (Uuid, String, String, String, String, String, Decimal, Decimal, DateTime<Utc>);
    let rows: Vec<MovRow> = sqlx::query_as(
        "SELECT sm.id, sm.movement_type::text, il.lot_code, ii.sku_code, ii.name, u.code, \
                sm.qty_delta, sm.value_delta, sm.created_at \
         FROM stock_movements sm \
         JOIN inventory_lots il ON il.id = sm.inventory_lot_id AND il.tenant_id = sm.tenant_id \
         JOIN inventory_items ii ON ii.id = sm.inventory_item_id AND ii.tenant_id = sm.tenant_id \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         WHERE sm.tenant_id = $1 AND sm.ref_table = 'production_batches' AND sm.ref_id = $2 \
         ORDER BY sm.created_at ASC, sm.movement_type ASC",
    )
    .bind(tenant_id)
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| BatchMovementDto {
            id: r.0,
            movement_type: r.1,
            lot_code: r.2,
            item_sku: r.3,
            item_name: r.4,
            unit_code: r.5,
            qty_delta: round_scale4(r.6).to_string(),
            value_delta: cost_visible.then(|| round_scale4(r.7).to_string()),
            created_at: r.8,
        })
        .collect())
}
