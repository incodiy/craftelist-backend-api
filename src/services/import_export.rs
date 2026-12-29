use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::import_parser::{format_csv_document, headers_for};
use crate::services::recipe_hpp_types::map_db_err;

pub const MAX_EXPORT_ROWS: usize = 10_000;

pub struct ExportCsvResult {
    pub filename: String,
    pub csv: String,
    pub row_count: usize,
}

fn ensure_within_limit(len: usize) -> AppResult<()> {
    if len > MAX_EXPORT_ROWS {
        return Err(AppError::validation(
            "export",
            format!(
                "Jumlah baris melebihi batas ekspor sinkron {MAX_EXPORT_ROWS}. Persempit filter outlet."
            ),
        ));
    }
    Ok(())
}

fn export_slug(import_type: &str) -> (&'static str, &'static str) {
    match import_type {
        "INVENTORY_ITEMS" => ("bahan_kemasan", "inventory_items"),
        "PRODUCTS" => ("produk_katalog", "product_variants"),
        "RECIPES" => ("resep_bom", "recipe_ingredients"),
        "OPENING_LOTS" => ("saldo_awal_lot", "inventory_lots"),
        _ => ("data", "unknown"),
    }
}

/// Builds a server-authoritative, CWE-1236-sanitized, UTF-8 BOM CSV strictly symmetric
/// with the import template schema and records an entry in `security_audit_logs`.
pub async fn export_roundtrip_csv_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    import_type: &str,
    outlet_id: Option<Uuid>,
    include_zero_stock: bool,
) -> AppResult<ExportCsvResult> {
    let headers = headers_for(import_type)?;
    let rows = match import_type {
        "INVENTORY_ITEMS" => fetch_inventory_items_rows(tx, tenant_id).await?,
        "PRODUCTS" => fetch_products_rows(tx, tenant_id).await?,
        "RECIPES" => fetch_recipes_rows(tx, tenant_id).await?,
        "OPENING_LOTS" => {
            fetch_opening_lots_rows(tx, tenant_id, outlet_id, include_zero_stock).await?
        }
        _ => {
            return Err(AppError::validation(
                "import_type",
                "Jenis ekspor tidak didukung",
            ))
        }
    };
    ensure_within_limit(rows.len())?;

    let (slug, entity_table) = export_slug(import_type);
    let date_stamp = Utc::now().format("%Y%m%d").to_string();
    let filename = format!("export_{slug}_{date_stamp}.csv");
    let row_count = rows.len();
    let csv = format_csv_document(headers, &rows);

    let meta = json!({
        "import_type": import_type,
        "row_count": row_count,
        "outlet_id": outlet_id,
        "include_zero_stock": include_zero_stock,
    });
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, result, metadata_json) \
         VALUES ($1, $2, $3, 'CSV_ROUNDTRIP_EXPORT', $4, 'ALLOW'::audit_result, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(entity_table)
    .bind(meta)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(ExportCsvResult {
        filename,
        csv,
        row_count,
    })
}

type InvItemRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Decimal,
    Decimal,
    Decimal,
    Option<i32>,
    Option<String>,
    Option<String>,
    Option<Decimal>,
    Option<String>,
);

async fn fetch_inventory_items_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<Vec<String>>> {
    let limit = (MAX_EXPORT_ROWS + 1) as i64;
    let rows: Vec<InvItemRow> = sqlx::query_as(
        "SELECT ii.sku_code, ii.name, ii.item_type::text, c.name, bu.code, pu.code, \
                ii.pack_size_base_qty, ii.reference_unit_cost, ii.min_stock_alert, \
                ii.default_shelf_life_days, sl.code, COALESCE(sg.code, ii.substitution_group), \
                ii.grams_per_base_unit, sup.code \
         FROM inventory_items ii \
         JOIN categories c ON c.id = ii.category_id AND c.tenant_id = ii.tenant_id \
         JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
         LEFT JOIN units pu ON pu.id = ii.purchase_unit_id AND pu.tenant_id = ii.tenant_id \
         LEFT JOIN storage_locations sl ON sl.id = ii.default_storage_location_id AND sl.tenant_id = ii.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = ii.substitution_group_id AND sg.tenant_id = ii.tenant_id AND sg.deleted_at IS NULL \
         LEFT JOIN suppliers sup ON sup.id = ii.preferred_supplier_id AND sup.tenant_id = ii.tenant_id AND sup.deleted_at IS NULL \
         WHERE ii.tenant_id = $1 AND ii.deleted_at IS NULL \
         ORDER BY ii.sku_code ASC \
         LIMIT $2",
    )
    .bind(tenant_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            vec![
                r.0,
                r.1,
                r.2,
                r.3,
                r.4,
                r.5.unwrap_or_default(),
                r.6.normalize().to_string(),
                r.7.normalize().to_string(),
                r.8.normalize().to_string(),
                r.9.map(|d| d.to_string()).unwrap_or_default(),
                r.10.unwrap_or_default(),
                r.11.unwrap_or_default(),
                r.12.map(|d| d.normalize().to_string()).unwrap_or_default(),
                r.13.unwrap_or_default(),
            ]
        })
        .collect())
}

type ProductRow = (
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    Decimal,
    String,
    i32,
    Option<Decimal>,
    bool,
    bool,
    bool,
);

async fn fetch_products_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<Vec<String>>> {
    let limit = (MAX_EXPORT_ROWS + 1) as i64;
    let rows: Vec<ProductRow> = sqlx::query_as(
        "SELECT p.name, c.name, p.description, pv.sku_code, pv.name, ii.sku_code, \
                pv.selling_price, pv.product_fulfillment_mode::text, pv.po_quota_weight, \
                pv.weight_gram, p.is_preorder_enabled, p.is_ready_stock_enabled, \
                p.is_published_storefront \
         FROM product_variants pv \
         JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id \
         JOIN categories c ON c.id = p.category_id AND c.tenant_id = p.tenant_id \
         JOIN inventory_items ii ON ii.id = pv.linked_inventory_item_id AND ii.tenant_id = pv.tenant_id \
         WHERE pv.tenant_id = $1 AND pv.deleted_at IS NULL AND p.deleted_at IS NULL \
         ORDER BY p.name ASC, pv.sku_code ASC \
         LIMIT $2",
    )
    .bind(tenant_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            vec![
                r.0,
                r.1,
                r.2.unwrap_or_default(),
                r.3,
                r.4,
                r.5,
                r.6.normalize().to_string(),
                r.7,
                r.8.to_string(),
                r.9.map(|d| d.normalize().to_string()).unwrap_or_default(),
                r.10.to_string(),
                r.11.to_string(),
                r.12.to_string(),
            ]
        })
        .collect())
}

type RecipeRow = (
    String,
    String,
    Decimal,
    Decimal,
    String,
    Decimal,
    bool,
    bool,
    Option<String>,
    Decimal,
);

async fn fetch_recipes_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<Vec<String>>> {
    let limit = (MAX_EXPORT_ROWS + 1) as i64;
    let rows: Vec<RecipeRow> = sqlx::query_as(
        "SELECT r.name, oi.sku_code, r.expected_yield_qty, r.base_recipe_multiplier, \
                ii.sku_code, ri.qty_per_base_recipe, ri.scales_with_yield, ri.is_packaging, \
                COALESCE(sg.code, ri.substitution_group), r.bake_loss_pct \
         FROM recipe_ingredients ri \
         JOIN recipes r ON r.id = ri.recipe_id AND r.tenant_id = ri.tenant_id \
         JOIN inventory_items oi ON oi.id = r.output_inventory_item_id AND oi.tenant_id = r.tenant_id \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = ri.substitution_group_id AND sg.tenant_id = ri.tenant_id AND sg.deleted_at IS NULL \
         WHERE ri.tenant_id = $1 AND ri.deleted_at IS NULL AND r.deleted_at IS NULL \
         ORDER BY r.name ASC, ii.sku_code ASC \
         LIMIT $2",
    )
    .bind(tenant_id)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            vec![
                r.0,
                r.1,
                r.2.normalize().to_string(),
                r.3.normalize().to_string(),
                r.4,
                r.5.normalize().to_string(),
                r.6.to_string(),
                r.7.to_string(),
                r.8.unwrap_or_default(),
                r.9.normalize().to_string(),
            ]
        })
        .collect())
}

type LotRow = (
    String,
    String,
    String,
    String,
    Decimal,
    Decimal,
    Option<NaiveDate>,
);

async fn fetch_opening_lots_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    include_zero_stock: bool,
) -> AppResult<Vec<Vec<String>>> {
    let limit = (MAX_EXPORT_ROWS + 1) as i64;
    let rows: Vec<LotRow> = sqlx::query_as(
        "SELECT o.code, sl.code, ii.sku_code, l.lot_code, l.qty_remaining, \
                l.actual_unit_cost, l.expiry_date \
         FROM inventory_lots l \
         JOIN outlets o ON o.id = l.outlet_id AND o.tenant_id = l.tenant_id \
         JOIN storage_locations sl ON sl.id = l.storage_location_id AND sl.tenant_id = l.tenant_id \
         JOIN inventory_items ii ON ii.id = l.inventory_item_id AND ii.tenant_id = l.tenant_id \
         WHERE l.tenant_id = $1 AND l.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR l.outlet_id = $2) \
           AND ($3::boolean OR l.qty_remaining > 0) \
         ORDER BY o.code ASC, l.expiry_date ASC NULLS LAST, l.lot_code ASC \
         LIMIT $4",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(include_zero_stock)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            vec![
                r.0,
                r.1,
                r.2,
                r.3,
                r.4.normalize().to_string(),
                r.5.normalize().to_string(),
                r.6.map(|d| d.to_string()).unwrap_or_default(),
            ]
        })
        .collect())
}
