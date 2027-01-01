//! Shared warehouse resolution, FEFO stock lookup, tenant-timezone date, and M:N substitution
//! helpers for Production Batch & Shortage Board (`Enh-25`).

use std::collections::HashMap;

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::production_dto::BatchSubCandidateDto;
use crate::services::recipe_hpp_types::map_db_err;

/// Returns today's date in the tenant's configured timezone (`Asia/Jakarta` default).
pub async fn fetch_tenant_today_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<NaiveDate> {
    let (d,): (NaiveDate,) = sqlx::query_as(
        "SELECT (NOW() AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta'))::date \
         FROM tenants WHERE id = $1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(d)
}

/// Resolves the production source warehouse for an outlet (`outlets.production_source_warehouse_id`
/// or the outlet's own / central-kitchen warehouse). Shared by Shortage Board, Check Stock, & FEFO.
pub async fn resolve_production_source_warehouse(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
) -> AppResult<(Option<Uuid>, String)> {
    let outlet_wh: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT production_source_warehouse_id FROM outlets \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let Some((opt_wh,)) = outlet_wh else {
        return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
    };

    let found: Option<(Uuid, String)> = match opt_wh {
        Some(id) => sqlx::query_as(
            "SELECT id, name FROM warehouses \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?,
        None => sqlx::query_as(
            "SELECT id, name FROM warehouses \
             WHERE tenant_id = $1 AND deleted_at IS NULL \
             ORDER BY (outlet_id = $2) DESC NULLS LAST, is_central_kitchen DESC, created_at ASC \
             LIMIT 1",
        )
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?,
    };

    Ok(match found {
        Some((id, name)) => (Some(id), name),
        None => (None, "Outlet Langsung".to_owned()),
    })
}

/// Shared outlet/warehouse/date scope for FEFO stock & M:N substitution lookups.
#[derive(Clone, Copy)]
pub struct ProductionStockScope<'a> {
    pub tenant_id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub source_wh_id: Option<Uuid>,
    pub allowed_outlets: &'a [Uuid],
    pub cutoff_date: NaiveDate,
}

/// Returns `(eligible_non_expired_qty, expired_qty)` for an item at `cutoff_date`.
pub async fn fetch_item_stock_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    scope: ProductionStockScope<'_>,
    item_id: Uuid,
) -> AppResult<(Decimal, Decimal)> {
    let row: (Decimal, Decimal) = sqlx::query_as(
        "SELECT \
            COALESCE(SUM(l.qty_remaining) FILTER (WHERE l.expiry_date IS NULL OR l.expiry_date >= $5), 0), \
            COALESCE(SUM(l.qty_remaining) FILTER (WHERE l.expiry_date IS NOT NULL AND l.expiry_date < $5), 0) \
         FROM inventory_lots l \
         LEFT JOIN storage_locations sl ON sl.id = l.storage_location_id AND sl.tenant_id = l.tenant_id \
         WHERE l.tenant_id = $1 AND l.inventory_item_id = $2 \
           AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
           AND ( \
                ($4::uuid IS NOT NULL AND (l.outlet_id = $4 OR ($3::uuid IS NOT NULL AND sl.warehouse_id = $3))) \
                OR ($4::uuid IS NULL AND (CARDINALITY($6::uuid[]) = 0 OR l.outlet_id = ANY($6::uuid[]))) \
           )",
    )
    .bind(scope.tenant_id)
    .bind(item_id)
    .bind(scope.source_wh_id)
    .bind(scope.outlet_id)
    .bind(scope.cutoff_date)
    .bind(scope.allowed_outlets)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok((round_scale4(row.0), round_scale4(row.1)))
}

/// Loads M:N substitution group codes & candidate items (with live non-expired stock).
pub async fn fetch_sub_candidates_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    scope: ProductionStockScope<'_>,
    item_id: Uuid,
    cost_visible: bool,
) -> AppResult<(Vec<String>, Vec<BatchSubCandidateDto>)> {
    let codes: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT sg.code FROM inventory_item_substitution_groups m \
         JOIN substitution_groups sg ON sg.id = m.substitution_group_id AND sg.tenant_id = m.tenant_id \
         WHERE m.tenant_id = $1 AND m.inventory_item_id = $2 \
           AND m.deleted_at IS NULL AND sg.deleted_at IS NULL \
         ORDER BY sg.code ASC",
    )
    .bind(scope.tenant_id)
    .bind(item_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    type CandRow = (Uuid, String, String, String, String, String, Decimal);
    let rows: Vec<CandRow> = sqlx::query_as(
        "SELECT DISTINCT ON (alt.id, sg.code) \
                alt.id, alt.sku_code, alt.name, u.code, sg.code, sg.name, alt.reference_unit_cost \
         FROM inventory_item_substitution_groups m1 \
         JOIN inventory_item_substitution_groups m2 \
           ON m2.tenant_id = m1.tenant_id AND m2.substitution_group_id = m1.substitution_group_id \
          AND m2.inventory_item_id <> m1.inventory_item_id AND m2.deleted_at IS NULL \
         JOIN substitution_groups sg \
           ON sg.id = m1.substitution_group_id AND sg.tenant_id = m1.tenant_id AND sg.deleted_at IS NULL \
         JOIN inventory_items alt \
           ON alt.id = m2.inventory_item_id AND alt.tenant_id = m1.tenant_id AND alt.deleted_at IS NULL \
         JOIN units u ON u.id = alt.base_unit_id AND u.tenant_id = alt.tenant_id \
         WHERE m1.tenant_id = $1 AND m1.inventory_item_id = $2 AND m1.deleted_at IS NULL \
         ORDER BY alt.id, sg.code",
    )
    .bind(scope.tenant_id)
    .bind(item_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out = Vec::with_capacity(rows.len());
    for (alt_id, sku, name, unit_code, gcode, gname, ref_cost) in rows {
        let (avail, _) = fetch_item_stock_in_tx(tx, scope, alt_id).await?;
        out.push(BatchSubCandidateDto {
            item_id: alt_id,
            sku_code: sku,
            item_name: name,
            unit_code,
            group_code: gcode,
            group_name: gname,
            available_qty: avail.to_string(),
            reference_unit_cost: cost_visible.then(|| round_scale4(ref_cost).to_string()),
        });
    }
    Ok((codes.into_iter().map(|r| r.0).collect(), out))
}

/// Validates every entry in `substitution_map` at batch create/edit time (exists + tenant + M:N/SKU).
pub async fn validate_substitution_map_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    sub_map: &HashMap<String, Uuid>,
) -> AppResult<()> {
    if sub_map.is_empty() {
        return Ok(());
    }
    for (key, repl_id) in sub_map {
        let repl_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(repl_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if repl_ok.is_none() {
            return Err(AppError::validation(
                "substitution_map",
                "Bahan pengganti tidak ditemukan pada tenant ini",
            ));
        }

        // Check whether key matches a recipe ingredient SKU or one of its M:N / legacy groups.
        let matching_item: Option<(Uuid,)> = sqlx::query_as(
            "SELECT ri.inventory_item_id FROM recipe_ingredients ri \
             JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.deleted_at IS NULL \
             WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
               AND ( \
                    ii.sku_code = $3 \
                    OR UPPER(COALESCE(ri.substitution_group, '')) = UPPER($3) \
                    OR UPPER(COALESCE(ii.substitution_group, '')) = UPPER($3) \
                    OR EXISTS ( \
                        SELECT 1 FROM inventory_item_substitution_groups m \
                        JOIN substitution_groups sg ON sg.id = m.substitution_group_id AND sg.tenant_id = m.tenant_id \
                        WHERE m.tenant_id = $1 AND m.inventory_item_id = ri.inventory_item_id \
                          AND m.deleted_at IS NULL AND sg.deleted_at IS NULL \
                          AND UPPER(sg.code) = UPPER($3) \
                    ) \
               ) \
             LIMIT 1",
        )
        .bind(tenant_id)
        .bind(recipe_id)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let Some((orig_id,)) = matching_item else {
            return Err(AppError::validation(
                "substitution_map",
                format!("Grup atau SKU asal '{key}' tidak ditemukan pada resep ini"),
            ));
        };

        if orig_id != *repl_id {
            let is_sku_key: (bool,) = sqlx::query_as(
                "SELECT sku_code = $3 FROM inventory_items WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(orig_id)
            .bind(key)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;
            if !is_sku_key.0 {
                let in_same_group: (bool,) = sqlx::query_as(
                    "SELECT EXISTS ( \
                        SELECT 1 FROM inventory_item_substitution_groups g1 \
                        JOIN inventory_item_substitution_groups g2 \
                          ON g2.tenant_id = g1.tenant_id AND g2.substitution_group_id = g1.substitution_group_id \
                        WHERE g1.tenant_id = $1 AND g1.inventory_item_id = $2 \
                          AND g2.inventory_item_id = $3 AND g1.deleted_at IS NULL AND g2.deleted_at IS NULL \
                     ) OR EXISTS ( \
                        SELECT 1 FROM inventory_items o \
                        JOIN inventory_items a ON a.tenant_id = o.tenant_id \
                        WHERE o.tenant_id = $1 AND o.id = $2 AND a.id = $3 \
                          AND o.substitution_group IS NOT NULL AND o.substitution_group <> '' \
                          AND UPPER(o.substitution_group) = UPPER(COALESCE(a.substitution_group, '')) \
                     )",
                )
                .bind(tenant_id)
                .bind(orig_id)
                .bind(repl_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(map_db_err)?;
                if !in_same_group.0 {
                    return Err(AppError::validation(
                        "substitution_map",
                        format!("Bahan pengganti tidak termasuk dalam grup substitusi '{key}'"),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Fetches image URL for an inventory item (falling back to linked product image).
pub async fn fetch_item_image_url_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
) -> AppResult<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT ii.sku_code, u.code, COALESCE(pma_item.public_url, pma_prod.public_url) \
         FROM inventory_items ii \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
         LEFT JOIN LATERAL ( \
             SELECT p.image_asset_id FROM product_variants pv \
             JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
             WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL \
               AND p.image_asset_id IS NOT NULL \
             ORDER BY pv.created_at ASC LIMIT 1 \
         ) lp ON TRUE \
         LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
         WHERE ii.id = $1 AND ii.tenant_id = $2",
    )
    .bind(item_id)
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)
}
