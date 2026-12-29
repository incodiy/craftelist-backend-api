use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::import_parser::{
    parse_bool_field, parse_csv_table, parse_date_opt, parse_decimal_opt, required_headers_for,
    slugify_ascii,
};
use crate::services::recipe_hpp_types::map_db_err;

pub const IMPORT_STATUS_PREVIEW_READY: &str = "PREVIEW_READY";
pub const IMPORT_STATUS_COMMITTED: &str = "COMMITTED";
pub const IMPORT_STATUS_FAILED: &str = "FAILED";
pub const PREVIEW_ROW_LIMIT: usize = 50;

pub const SUPPORTED_IMPORT_TYPES: &[&str] =
    &["INVENTORY_ITEMS", "PRODUCTS", "RECIPES", "OPENING_LOTS"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportRowError {
    pub row_number: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct ImportCommitSummary {
    pub created_count: usize,
    pub updated_count: usize,
    pub skipped_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportPreviewReport {
    pub total_rows: usize,
    pub valid_rows: usize,
    pub error_rows: usize,
    #[serde(default)]
    pub delimiter: Option<String>,
    #[serde(default)]
    pub headers: Vec<String>,
    #[serde(default)]
    pub preview_rows: Vec<HashMap<String, String>>,
    pub errors: Vec<ImportRowError>,
    #[serde(default)]
    pub summary: Option<ImportCommitSummary>,
}

/// Stored inside `validation_report_json` so atomic commit reads exact validated rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredImportReport {
    #[serde(flatten)]
    pub report: ImportPreviewReport,
    #[serde(default)]
    pub staged_rows: Vec<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportJobDto {
    pub id: Uuid,
    pub import_type: String,
    pub status: String,
    pub source_asset_id: Uuid,
    pub created_at: String,
    pub total_rows: i32,
    pub valid_rows: i32,
    pub error_rows: i32,
    pub report: ImportPreviewReport,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportJobListItemDto {
    pub id: Uuid,
    pub import_type: String,
    pub status: String,
    pub source_asset_id: Uuid,
    pub total_rows: i32,
    pub valid_rows: i32,
    pub error_rows: i32,
    pub created_at: String,
    pub updated_at: String,
    pub summary: Option<ImportCommitSummary>,
}

pub fn validate_import_type(import_type: &str) -> AppResult<String> {
    let norm = import_type.trim().to_uppercase().replace('-', "_");
    let mapped = match norm.as_str() {
        "INVENTORY_ITEMS" | "MATERIALS" => "INVENTORY_ITEMS",
        "PRODUCTS" => "PRODUCTS",
        "RECIPES" => "RECIPES",
        "OPENING_LOTS" => "OPENING_LOTS",
        _ => {
            return Err(AppError::validation(
                "import_type",
                "Jenis impor tidak didukung",
            ))
        }
    };
    Ok(mapped.to_owned())
}

/// Lightweight parser validation kept reusable for unit tests.
pub fn validate_csv_payload(
    bytes: &[u8],
    required_headers: &[&str],
) -> AppResult<ImportPreviewReport> {
    let table = parse_csv_table(bytes)?;
    for req in required_headers {
        if !table.headers.contains(&req.to_ascii_lowercase()) {
            return Err(AppError::validation(
                "file",
                format!("Kolom wajib '{req}' tidak ditemukan pada header CSV"),
            ));
        }
    }
    let mut errors = Vec::new();
    let mut preview_rows = Vec::new();
    for (row_no, row) in &table.rows {
        let missing = required_headers
            .iter()
            .find(|h| row.get(&h.to_ascii_lowercase()).map(|v| v.trim().is_empty()).unwrap_or(true));
        if let Some(col) = missing {
            errors.push(ImportRowError {
                row_number: *row_no,
                message: format!("Kolom wajib '{col}' kosong"),
            });
        } else if preview_rows.len() < PREVIEW_ROW_LIMIT {
            preview_rows.push(row.clone());
        }
    }
    let total_rows = table.rows.len();
    let error_rows = errors.len();
    Ok(ImportPreviewReport {
        total_rows,
        valid_rows: total_rows.saturating_sub(error_rows),
        error_rows,
        delimiter: Some(table.delimiter.to_string()),
        headers: table.headers,
        preview_rows,
        errors,
        summary: None,
    })
}

/// Explicit state-machine guard for import commit (`PREVIEW_READY -> COMMITTED` only).
pub fn guard_import_commit(current_status: &str, error_rows: usize) -> AppResult<()> {
    if current_status != IMPORT_STATUS_PREVIEW_READY {
        return Err(AppError::Conflict(format!(
            "Import job berstatus '{current_status}' tidak dapat di-commit ulang"
        )));
    }
    if error_rows > 0 {
        return Err(AppError::Conflict(
            "Import job masih memiliki baris error; perbaiki file sebelum commit".to_owned(),
        ));
    }
    Ok(())
}

pub fn guard_import_delete(current_status: &str) -> AppResult<()> {
    if current_status == IMPORT_STATUS_COMMITTED {
        return Err(AppError::Conflict(
            "Import job yang sudah berhasil di-commit tidak dapat dihapus demi jejak audit"
                .to_owned(),
        ));
    }
    Ok(())
}

pub async fn load_lookup_sets(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<ImportLookups> {
    let cats: Vec<(String,)> = sqlx::query_as(
        "SELECT LOWER(name) FROM categories WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let units: Vec<(String,)> = sqlx::query_as(
        "SELECT LOWER(code) FROM units WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let locs: Vec<(String,)> = sqlx::query_as(
        "SELECT LOWER(code) FROM storage_locations WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let outlets: Vec<(String,)> = sqlx::query_as(
        "SELECT LOWER(code) FROM outlets WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let skus: Vec<(String,)> = sqlx::query_as(
        "SELECT UPPER(sku_code) FROM inventory_items WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let lot_codes: Vec<(String,)> = sqlx::query_as(
        "SELECT UPPER(lot_code) FROM inventory_lots WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let suppliers: Vec<(String,)> = sqlx::query_as(
        "SELECT UPPER(code) FROM suppliers WHERE tenant_id=$1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(ImportLookups {
        categories: cats.into_iter().map(|r| r.0).collect(),
        units: units.into_iter().map(|r| r.0).collect(),
        storage_locations: locs.into_iter().map(|r| r.0).collect(),
        outlets: outlets.into_iter().map(|r| r.0).collect(),
        skus: skus.into_iter().map(|r| r.0).collect(),
        lot_codes: lot_codes.into_iter().map(|r| r.0).collect(),
        suppliers: suppliers.into_iter().map(|r| r.0).collect(),
    })
}

pub struct ImportLookups {
    pub categories: HashSet<String>,
    pub units: HashSet<String>,
    pub storage_locations: HashSet<String>,
    pub outlets: HashSet<String>,
    pub skus: HashSet<String>,
    pub lot_codes: HashSet<String>,
    pub suppliers: HashSet<String>,
}

fn col(row: &HashMap<String, String>, key: &str) -> String {
    row.get(key).map(|s| s.trim().to_owned()).unwrap_or_default()
}

fn validate_row(
    import_type: &str,
    row: &HashMap<String, String>,
    lk: &ImportLookups,
    seen_keys: &mut HashSet<String>,
    staged_skus: &HashSet<String>,
) -> Result<(), String> {
    let today = Utc::now().date_naive();
    match import_type {
        "INVENTORY_ITEMS" => {
            let sku = col(row, "sku_code").to_ascii_uppercase();
            let it = col(row, "item_type").to_ascii_uppercase();
            if !matches!(it.as_str(), "RAW_MATERIAL" | "PACKAGING" | "SUB_RECIPE" | "FINISHED_GOOD") {
                return Err(format!("item_type '{it}' tidak valid (RAW_MATERIAL/PACKAGING/SUB_RECIPE/FINISHED_GOOD)"));
            }
            if !seen_keys.insert(sku.clone()) {
                return Err(format!("SKU '{sku}' duplikat di dalam file CSV"));
            }
            let cat = col(row, "category_name").to_ascii_lowercase();
            if !lk.categories.contains(&cat) {
                return Err(format!("Kategori '{}' belum ada di /masters?tab=categories", col(row, "category_name")));
            }
            let bu = col(row, "base_unit_code").to_ascii_lowercase();
            if !lk.units.contains(&bu) {
                return Err(format!("Satuan dasar '{}' belum ada di /masters?tab=units", col(row, "base_unit_code")));
            }
            let pu = col(row, "purchase_unit_code").to_ascii_lowercase();
            if !pu.is_empty() && !lk.units.contains(&pu) {
                return Err(format!("Satuan beli '{}' belum ada di /masters?tab=units", col(row, "purchase_unit_code")));
            }
            let sl = col(row, "default_storage_location_code").to_ascii_lowercase();
            if !sl.is_empty() && !lk.storage_locations.contains(&sl) {
                return Err(format!("Lokasi simpan '{}' belum ada di /masters?tab=storage-locations", col(row, "default_storage_location_code")));
            }
            let pack = col(row, "pack_size_base_qty");
            if !pack.is_empty() && parse_decimal_opt(&pack, "pack_size_base_qty", false).map_err(|e| e.to_string())? <= Decimal::ZERO {
                return Err("pack_size_base_qty wajib lebih dari 0".to_owned());
            }
            for f in ["reference_unit_cost", "min_stock_alert"] {
                let v = col(row, f);
                if !v.is_empty() {
                    let _ = parse_decimal_opt(&v, f, false).map_err(|e| e.to_string())?;
                }
            }
            let grams = col(row, "grams_per_base_unit");
            if !grams.is_empty() && parse_decimal_opt(&grams, "grams_per_base_unit", false).map_err(|e| e.to_string())? <= Decimal::ZERO {
                return Err("grams_per_base_unit wajib lebih dari 0".to_owned());
            }
            let sup_code = col(row, "preferred_supplier_code").to_ascii_uppercase();
            if !sup_code.is_empty() && !lk.suppliers.contains(&sup_code) {
                return Err(format!("Kode supplier '{sup_code}' tidak ditemukan di Master Supplier (tidak dibuat otomatis)"));
            }
        }
        "PRODUCTS" => {
            let vsku = col(row, "variant_sku").to_ascii_uppercase();
            if !seen_keys.insert(vsku.clone()) {
                return Err(format!("variant_sku '{vsku}' duplikat di dalam file CSV"));
            }
            let pname = col(row, "product_name");
            if slugify_ascii(&pname).is_empty() {
                return Err("product_name tidak menghasilkan slug valid".to_owned());
            }
            let cat = col(row, "category_name").to_ascii_lowercase();
            if !lk.categories.contains(&cat) {
                return Err(format!("Kategori '{}' belum ada di /masters?tab=categories", col(row, "category_name")));
            }
            let lsku = col(row, "linked_inventory_sku").to_ascii_uppercase();
            if !lk.skus.contains(&lsku) && !staged_skus.contains(&lsku) {
                return Err(format!("SKU bahan/produk '{lsku}' tidak ditemukan di /catalog"));
            }
            let _ = parse_decimal_opt(&col(row, "selling_price"), "selling_price", false).map_err(|e| e.to_string())?;
            let mode = col(row, "product_fulfillment_mode").to_ascii_uppercase();
            if !mode.is_empty() && !matches!(mode.as_str(), "MADE_TO_STOCK" | "MADE_TO_ORDER_PO" | "HYBRID") {
                return Err(format!("product_fulfillment_mode '{mode}' tidak valid"));
            }
            for b in ["is_preorder_enabled", "is_ready_stock_enabled", "is_published_storefront"] {
                let _ = parse_bool_field(&col(row, b), true).map_err(|e| e.to_string())?;
            }
        }
        "RECIPES" => {
            let out_sku = col(row, "output_inventory_sku").to_ascii_uppercase();
            let ing_sku = col(row, "ingredient_sku").to_ascii_uppercase();
            let pair = format!("{}::{ing_sku}", col(row, "recipe_name").to_ascii_lowercase());
            if !seen_keys.insert(pair) {
                return Err(format!("Bahan '{ing_sku}' duplikat dalam resep '{}'", col(row, "recipe_name")));
            }
            if !lk.skus.contains(&out_sku) {
                return Err(format!("SKU output '{out_sku}' tidak ditemukan di /catalog"));
            }
            if !lk.skus.contains(&ing_sku) {
                return Err(format!("SKU bahan '{ing_sku}' tidak ditemukan di /catalog"));
            }
            if parse_decimal_opt(&col(row, "expected_yield_qty"), "expected_yield_qty", false).map_err(|e| e.to_string())? <= Decimal::ZERO {
                return Err("expected_yield_qty wajib lebih dari 0".to_owned());
            }
            if parse_decimal_opt(&col(row, "qty_per_base_recipe"), "qty_per_base_recipe", false).map_err(|e| e.to_string())? <= Decimal::ZERO {
                return Err("qty_per_base_recipe wajib lebih dari 0".to_owned());
            }
            let loss = col(row, "bake_loss_pct");
            if !loss.is_empty() {
                let d = parse_decimal_opt(&loss, "bake_loss_pct", false).map_err(|e| e.to_string())?;
                if d >= Decimal::from(100) {
                    return Err("bake_loss_pct wajib >= 0 dan < 100".to_owned());
                }
            }
        }
        "OPENING_LOTS" => {
            let outlet = col(row, "outlet_code").to_ascii_lowercase();
            let loc = col(row, "storage_location_code").to_ascii_lowercase();
            let sku = col(row, "inventory_sku").to_ascii_uppercase();
            let lot = col(row, "lot_code").to_ascii_uppercase();
            if !seen_keys.insert(lot.clone()) {
                return Err(format!("Kode lot '{lot}' duplikat di dalam file CSV"));
            }
            if lk.lot_codes.contains(&lot) {
                return Err(format!("Kode lot '{lot}' sudah terdaftar di database"));
            }
            if !lk.outlets.contains(&outlet) {
                return Err(format!("Outlet '{}' belum ada di /outlets", col(row, "outlet_code")));
            }
            if !lk.storage_locations.contains(&loc) {
                return Err(format!("Lokasi simpan '{}' belum ada di /masters?tab=storage-locations", col(row, "storage_location_code")));
            }
            if !lk.skus.contains(&sku) {
                return Err(format!("SKU '{sku}' tidak ditemukan di /catalog"));
            }
            if parse_decimal_opt(&col(row, "qty_initial"), "qty_initial", false).map_err(|e| e.to_string())? <= Decimal::ZERO {
                return Err("qty_initial wajib lebih dari 0".to_owned());
            }
            let _ = parse_decimal_opt(&col(row, "unit_cost"), "unit_cost", false).map_err(|e| e.to_string())?;
            if let Some(exp) = parse_date_opt(&col(row, "expiry_date")).map_err(|e| e.to_string())? {
                if exp < today {
                    return Err(format!("Tanggal kedaluwarsa {exp} sudah lewat (SP-02: lot kedaluwarsa ditolak)"));
                }
            }
        }
        _ => return Err("Jenis impor tidak didukung".to_owned()),
    }
    Ok(())
}

/// Parses CSV and validates every row against server-authoritative schemas and live PG16 lookups.
pub async fn validate_import_against_db(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    import_type: &str,
    bytes: &[u8],
) -> AppResult<StoredImportReport> {
    let table = parse_csv_table(bytes)?;
    let required = required_headers_for(import_type);
    for req in required {
        if !table.headers.contains(&req.to_ascii_lowercase()) {
            return Err(AppError::validation(
                "file",
                format!("Kolom wajib '{req}' tidak ditemukan pada header CSV untuk {import_type}"),
            ));
        }
    }
    if table.rows.is_empty() {
        return Err(AppError::validation("file", "File CSV tidak memiliki baris data"));
    }
    let lookups = load_lookup_sets(tx, tenant_id).await?;
    let mut seen_keys = HashSet::new();
    let staged_skus = HashSet::new();
    let mut errors = Vec::new();
    let mut staged_rows = Vec::new();
    let mut preview_rows = Vec::new();

    for (row_no, row) in &table.rows {
        let missing = required
            .iter()
            .find(|h| row.get(&h.to_ascii_lowercase()).map(|v| v.trim().is_empty()).unwrap_or(true));
        if let Some(m) = missing {
            errors.push(ImportRowError {
                row_number: *row_no,
                message: format!("Kolom wajib '{m}' kosong"),
            });
            continue;
        }
        match validate_row(import_type, row, &lookups, &mut seen_keys, &staged_skus) {
            Ok(()) => {
                if preview_rows.len() < PREVIEW_ROW_LIMIT {
                    preview_rows.push(row.clone());
                }
                staged_rows.push(row.clone());
            }
            Err(msg) => errors.push(ImportRowError {
                row_number: *row_no,
                message: msg,
            }),
        }
    }

    let total_rows = table.rows.len();
    let error_rows = errors.len();
    Ok(StoredImportReport {
        report: ImportPreviewReport {
            total_rows,
            valid_rows: total_rows.saturating_sub(error_rows),
            error_rows,
            delimiter: Some(table.delimiter.to_string()),
            headers: table.headers,
            preview_rows,
            errors,
            summary: None,
        },
        staged_rows,
    })
}
