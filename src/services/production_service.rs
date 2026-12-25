use chrono::{NaiveDate, Utc};
use craftelist_core::{round_scale4, ProductionBatchStatus};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::production_dto::{
    map_batch, parse_sub_map, BatchLinkedOrderDto, BatchSubstitutionDto,
    CreateProductionBatchRequest, ProductionBatchDetailDto, ProductionBatchDto, ProductionBatchRow,
};
use crate::services::inventory_fefo_service::guard_batch_transition;
use crate::services::recipe_hpp_types::{map_db_err, norm_opt_str, parse_pos_dec};

const BATCH_SELECT_SQL: &str = "
    SELECT b.id, b.batch_code, b.outlet_id, o.name AS outlet_name,
           b.recipe_id, r.name AS recipe_name,
           ii.name AS output_item_name, ii.sku_code AS output_sku,
           u.code AS base_unit_code,
           COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url,
           b.multiplier, b.expected_yield_qty, b.actual_yield_qty,
           b.total_actual_material_cost, b.unit_direct_cogs,
           b.waste_spoilage_expense, b.waste_reason_id,
           wr.name AS waste_reason_name,
           b.status::text AS status,
           b.output_lot_id, ol.lot_code AS output_lot_code,
           b.notes,
           COALESCE((SELECT COUNT(*) FROM production_batch_orders pbo
                     WHERE pbo.tenant_id = b.tenant_id AND pbo.production_batch_id = b.id), 0) AS linked_order_count,
           b.created_at, b.completed_at
    FROM production_batches b
    JOIN outlets o ON o.id = b.outlet_id
    JOIN recipes r ON r.id = b.recipe_id
    JOIN inventory_items ii ON ii.id = r.output_inventory_item_id
    JOIN units u ON u.id = ii.base_unit_id
    LEFT JOIN waste_reasons wr ON wr.id = b.waste_reason_id
    LEFT JOIN inventory_lots ol ON ol.id = b.output_lot_id
    LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id
    LEFT JOIN LATERAL (
        SELECT p.image_asset_id FROM product_variants pv
        JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL
        WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL
          AND p.image_asset_id IS NOT NULL
        ORDER BY pv.created_at ASC LIMIT 1
    ) lp ON TRUE
    LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id
";

const VALID_BATCH_STATUSES: &[&str] = &[
    "PLANNED",
    "IN_PROGRESS",
    "COMPLETED",
    "FAILED_WRITTEN_OFF",
    "CANCELLED",
];

pub(crate) fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(crate) fn sanitize_notes(raw: Option<String>) -> AppResult<Option<String>> {
    let cleaned = norm_opt_str(raw);
    if let Some(ref s) = cleaned {
        if s.chars().count() > 1000 {
            return Err(AppError::validation(
                "notes",
                "Catatan produksi maksimal 1.000 karakter",
            ));
        }
    }
    Ok(cleaned)
}

pub async fn fetch_batches_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    status: Option<&str>,
    search: Option<&str>,
    per_page: u32,
    offset: u32,
) -> AppResult<(Vec<ProductionBatchDto>, i64)> {
    let norm_status = status
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase);
    if let Some(ref st) = norm_status {
        if !VALID_BATCH_STATUSES.contains(&st.as_str()) {
            return Err(AppError::validation(
                "status",
                "Filter status batch tidak valid",
            ));
        }
    }
    let search_pattern = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", escape_like(s)));

    let tot: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM production_batches b
         JOIN recipes r ON r.id = b.recipe_id
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id
         WHERE b.tenant_id = $1 AND b.deleted_at IS NULL
           AND ($2::uuid IS NULL OR b.outlet_id = $2)
           AND ($3::text IS NULL OR b.status::text = $3)
           AND ($4::text IS NULL OR b.batch_code ILIKE $4 ESCAPE '\\'
                OR r.name ILIKE $4 ESCAPE '\\' OR ii.name ILIKE $4 ESCAPE '\\'
                OR ii.sku_code ILIKE $4 ESCAPE '\\')",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(norm_status.as_deref())
    .bind(search_pattern.as_deref())
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let list_sql = format!(
        "{BATCH_SELECT_SQL}
         WHERE b.tenant_id = $1 AND b.deleted_at IS NULL
           AND ($2::uuid IS NULL OR b.outlet_id = $2)
           AND ($3::text IS NULL OR b.status::text = $3)
           AND ($4::text IS NULL OR b.batch_code ILIKE $4 ESCAPE '\\'
                OR r.name ILIKE $4 ESCAPE '\\' OR ii.name ILIKE $4 ESCAPE '\\'
                OR ii.sku_code ILIKE $4 ESCAPE '\\')
         ORDER BY b.created_at DESC LIMIT $5 OFFSET $6"
    );
    let rows: Vec<ProductionBatchRow> = sqlx::query_as(&list_sql)
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(norm_status.as_deref())
        .bind(search_pattern.as_deref())
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;

    Ok((rows.into_iter().map(map_batch).collect(), tot.0))
}

pub async fn fetch_one_batch_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
) -> AppResult<ProductionBatchDto> {
    let sql = format!(
        "{BATCH_SELECT_SQL} WHERE b.id = $1 AND b.tenant_id = $2 AND b.deleted_at IS NULL"
    );
    let row: Option<ProductionBatchRow> = sqlx::query_as(&sql)
        .bind(batch_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
    row.map(map_batch)
        .ok_or_else(|| AppError::NotFound("Batch produksi tidak ditemukan".to_owned()))
}

pub async fn fetch_batch_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
) -> AppResult<ProductionBatchDetailDto> {
    let batch = fetch_one_batch_in_tx(tx, tenant_id, batch_id).await?;
    type LinkedRow = (
        Uuid,
        Uuid,
        String,
        String,
        Option<NaiveDate>,
        Uuid,
        String,
        Decimal,
    );
    let linked_rows: Vec<LinkedRow> = sqlx::query_as(
        "SELECT pbo.id, o.id, o.order_no, o.status::text, o.pickup_date,
                pbo.order_item_id, pv.name, pbo.allocated_qty
         FROM production_batch_orders pbo
         JOIN orders o ON o.id = pbo.order_id
         JOIN order_items oi ON oi.id = pbo.order_item_id
         JOIN product_variants pv ON pv.id = oi.product_variant_id
         WHERE pbo.tenant_id = $1 AND pbo.production_batch_id = $2
         ORDER BY o.pickup_date ASC NULLS LAST, o.order_no ASC",
    )
    .bind(tenant_id)
    .bind(batch_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let linked_orders = linked_rows
        .into_iter()
        .map(|r| BatchLinkedOrderDto {
            id: r.0,
            order_id: r.1,
            order_no: r.2,
            order_status: r.3,
            pickup_date: r.4,
            order_item_id: r.5,
            variant_name: r.6,
            allocated_qty: round_scale4(r.7).to_string(),
        })
        .collect();

    let sub_raw: Option<(Option<serde_json::Value>,)> = sqlx::query_as(
        "SELECT substitution_map_json FROM production_batches WHERE id = $1 AND tenant_id = $2",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let sub_map = parse_sub_map(sub_raw.and_then(|r| r.0));
    let mut substitutions = Vec::with_capacity(sub_map.len());
    for (group_or_sku, repl_id) in sub_map {
        let info: Option<(String, String)> = sqlx::query_as(
            "SELECT name, sku_code FROM inventory_items WHERE id = $1 AND tenant_id = $2",
        )
        .bind(repl_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if let Some((name, sku)) = info {
            substitutions.push(BatchSubstitutionDto {
                group_or_sku,
                replacement_item_id: repl_id,
                replacement_item_name: name,
                replacement_sku: sku,
            });
        }
    }

    Ok(ProductionBatchDetailDto {
        batch,
        linked_orders,
        substitutions,
    })
}

pub async fn create_batch_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateProductionBatchRequest,
) -> AppResult<ProductionBatchDto> {
    let mult = parse_pos_dec("multiplier", &req.multiplier)?;
    let notes = sanitize_notes(req.notes.clone())?;

    let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(req.outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if outlet_ok.is_none() {
        return Err(AppError::NotFound(
            "Outlet tujuan tidak ditemukan".to_owned(),
        ));
    }

    let rec: Option<(Decimal, Decimal)> = sqlx::query_as(
        "SELECT base_recipe_multiplier, expected_yield_qty FROM recipes
         WHERE id = $1 AND tenant_id = $2 AND is_active = true AND deleted_at IS NULL",
    )
    .bind(req.recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((base_mult, base_yield)) = rec else {
        return Err(AppError::NotFound("Resep aktif tidak ditemukan".to_owned()));
    };
    if base_mult <= Decimal::ZERO || base_yield <= Decimal::ZERO {
        return Err(AppError::validation(
            "recipe_id",
            "Konfigurasi multiplier atau hasil resep tidak valid (harus > 0)",
        ));
    }

    for repl_id in req.substitution_map.values() {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(repl_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation(
                "substitution_map",
                "Bahan pengganti tidak ditemukan pada tenant ini",
            ));
        }
    }

    let batch_id = Uuid::now_v7();
    let batch_hex = batch_id.simple().to_string();
    let short_tag = batch_hex[batch_hex.len() - 8..].to_ascii_uppercase();
    let batch_code = format!("BATCH-{}-{short_tag}", Utc::now().format("%Y%m%d"));
    let exp_yield = round_scale4(base_yield * (mult / base_mult));
    let sub_json = if req.substitution_map.is_empty() {
        None
    } else {
        Some(
            serde_json::to_value(&req.substitution_map)
                .map_err(|e| AppError::Internal(e.to_string()))?,
        )
    };

    sqlx::query(
        "INSERT INTO production_batches
            (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier,
             expected_yield_qty, status, substitution_map_json, notes)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'PLANNED'::production_batch_status,$8,$9)",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(req.recipe_id)
    .bind(&batch_code)
    .bind(mult)
    .bind(exp_yield)
    .bind(sub_json)
    .bind(notes)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for link in &req.linked_orders {
        let qty = parse_pos_dec("allocated_qty", &link.allocated_qty)?;
        let Some(oi_id) = link.order_item_id else {
            return Err(AppError::validation(
                "linked_orders.order_item_id",
                "order_item_id wajib diisi untuk tautan batch PO",
            ));
        };
        let valid_oi: Option<(Uuid,)> = sqlx::query_as(
            "SELECT oi.id FROM order_items oi
             JOIN orders o ON o.id = oi.order_id
             WHERE oi.id = $1 AND o.id = $2 AND o.tenant_id = $3 AND o.outlet_id = $4",
        )
        .bind(oi_id)
        .bind(link.order_id)
        .bind(tenant_id)
        .bind(req.outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if valid_oi.is_none() {
            return Err(AppError::validation(
                "linked_orders",
                "Pesanan atau item pesanan tidak ditemukan pada outlet ini",
            ));
        }
        sqlx::query(
            "INSERT INTO production_batch_orders
                (id, tenant_id, production_batch_id, order_id, order_item_id, allocated_qty)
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

    fetch_one_batch_in_tx(tx, tenant_id, batch_id).await
}

pub async fn transition_batch_simple_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    batch_id: Uuid,
    target: ProductionBatchStatus,
    target_sql: &'static str,
) -> AppResult<ProductionBatchDto> {
    let cur: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM production_batches
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((status_str,)) = cur else {
        return Err(AppError::NotFound(
            "Batch produksi tidak ditemukan".to_owned(),
        ));
    };
    guard_batch_transition(&status_str, target)?;
    sqlx::query(
        "UPDATE production_batches SET status = $3::production_batch_status, updated_at = NOW()
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(batch_id)
    .bind(tenant_id)
    .bind(target_sql)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    fetch_one_batch_in_tx(tx, tenant_id, batch_id).await
}
