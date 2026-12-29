use std::collections::HashMap;

use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::import_parser::{
    parse_bool_field, parse_date_opt, parse_decimal_opt, slugify_ascii,
};
use crate::services::import_service::ImportCommitSummary;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::substitution_group_service::ensure_sub_group_for_csv;

fn col(row: &HashMap<String, String>, key: &str) -> String {
    row.get(key).map(|s| s.trim().to_owned()).unwrap_or_default()
}

async fn lookup_map(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
    tenant_id: Uuid,
) -> AppResult<HashMap<String, Uuid>> {
    let rows: Vec<(String, Uuid)> = sqlx::query_as(sql)
        .bind(tenant_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
    Ok(rows.into_iter().collect())
}

/// Executes atomic, real DB inserts/upserts for all 4 import types inside caller's RLS tx.
pub async fn commit_rows_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    import_type: &str,
    rows: &[HashMap<String, String>],
) -> AppResult<ImportCommitSummary> {
    match import_type {
        "INVENTORY_ITEMS" => commit_inventory_items(tx, tenant_id, rows).await,
        "PRODUCTS" => commit_products(tx, tenant_id, rows).await,
        "RECIPES" => commit_recipes(tx, tenant_id, rows).await,
        "OPENING_LOTS" => commit_opening_lots(tx, tenant_id, rows).await,
        _ => Err(AppError::validation(
            "import_type",
            "Jenis impor tidak didukung",
        )),
    }
}

async fn commit_inventory_items(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    rows: &[HashMap<String, String>],
) -> AppResult<ImportCommitSummary> {
    let cats = lookup_map(tx, "SELECT LOWER(name), id FROM categories WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let units = lookup_map(tx, "SELECT LOWER(code), id FROM units WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let locs = lookup_map(tx, "SELECT LOWER(code), id FROM storage_locations WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let suppliers = lookup_map(tx, "SELECT UPPER(code), id FROM suppliers WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let existing = lookup_map(tx, "SELECT UPPER(sku_code), id FROM inventory_items WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let mut summary = ImportCommitSummary::default();

    for row in rows {
        let sku = col(row, "sku_code").to_ascii_uppercase();
        let name = col(row, "name");
        let item_type = col(row, "item_type").to_ascii_uppercase();
        let cat_id = *cats.get(&col(row, "category_name").to_ascii_lowercase())
            .ok_or_else(|| AppError::validation("category_name", format!("Kategori '{}' tidak ditemukan", col(row, "category_name"))))?;
        let base_unit_id = *units.get(&col(row, "base_unit_code").to_ascii_lowercase())
            .ok_or_else(|| AppError::validation("base_unit_code", format!("Satuan '{}' tidak ditemukan", col(row, "base_unit_code"))))?;
        let pu_raw = col(row, "purchase_unit_code").to_ascii_lowercase();
        let purchase_unit_id = if pu_raw.is_empty() { None } else { units.get(&pu_raw).copied() };
        let sl_raw = col(row, "default_storage_location_code").to_ascii_lowercase();
        let loc_id = if sl_raw.is_empty() { None } else { locs.get(&sl_raw).copied() };
        let pack_raw = col(row, "pack_size_base_qty");
        let pack_qty = if pack_raw.is_empty() { Decimal::ONE } else { parse_decimal_opt(&pack_raw, "pack_size_base_qty", false)? };
        let cost_raw = col(row, "reference_unit_cost");
        let ref_cost = if cost_raw.is_empty() { Decimal::ZERO } else { parse_decimal_opt(&cost_raw, "reference_unit_cost", false)? };
        let min_raw = col(row, "min_stock_alert");
        let min_alert = if min_raw.is_empty() { Decimal::ZERO } else { parse_decimal_opt(&min_raw, "min_stock_alert", false)? };
        let shelf_raw = col(row, "default_shelf_life_days");
        let shelf_days: Option<i32> = if shelf_raw.is_empty() { None } else { Some(shelf_raw.parse().map_err(|_| AppError::validation("default_shelf_life_days", "Masa simpan harus bilangan bulat"))?) };
        let grams_raw = col(row, "grams_per_base_unit");
        let grams_unit: Option<Decimal> = if grams_raw.is_empty() { None } else { Some(parse_decimal_opt(&grams_raw, "grams_per_base_unit", false)?) };
        let sup_code = col(row, "preferred_supplier_code").to_ascii_uppercase();
        let pref_sup_id = if sup_code.is_empty() {
            None
        } else {
            Some(*suppliers.get(&sup_code).ok_or_else(|| AppError::validation("preferred_supplier_code", format!("Supplier '{sup_code}' tidak ditemukan")))?)
        };
        let sub_raw = col(row, "substitution_group");
        let (sg_id, sg_code) = if sub_raw.is_empty() {
            (None, None)
        } else {
            let (id, code) = ensure_sub_group_for_csv(tx, tenant_id, &sub_raw).await?;
            (Some(id), Some(code))
        };

        if let Some(id) = existing.get(&sku) {
            sqlx::query(
                "UPDATE inventory_items SET name=$1, item_type=$2::inventory_item_type, category_id=$3, \
                 base_unit_id=$4, purchase_unit_id=COALESCE($5, purchase_unit_id), pack_size_base_qty=$6, \
                 reference_unit_cost=$7, min_stock_alert=$8, default_shelf_life_days=COALESCE($9, default_shelf_life_days), \
                 default_storage_location_id=COALESCE($10, default_storage_location_id), \
                 substitution_group=COALESCE($11, substitution_group), \
                 substitution_group_id=COALESCE($12, substitution_group_id), \
                 grams_per_base_unit=COALESCE($13, grams_per_base_unit), \
                 preferred_supplier_id=COALESCE($14, preferred_supplier_id), updated_at=NOW() \
                 WHERE id=$15 AND tenant_id=$16",
            )
            .bind(&name).bind(&item_type).bind(cat_id).bind(base_unit_id)
            .bind(purchase_unit_id).bind(pack_qty).bind(ref_cost).bind(min_alert)
            .bind(shelf_days).bind(loc_id).bind(&sg_code).bind(sg_id)
            .bind(grams_unit).bind(pref_sup_id).bind(id).bind(tenant_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            summary.updated_count += 1;
        } else {
            sqlx::query(
                "INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, \
                 base_unit_id, purchase_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert, \
                 default_shelf_life_days, default_storage_location_id, substitution_group, \
                 substitution_group_id, grams_per_base_unit, preferred_supplier_id) \
                 VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(&sku).bind(&name).bind(&item_type)
            .bind(cat_id).bind(base_unit_id).bind(purchase_unit_id).bind(pack_qty)
            .bind(ref_cost).bind(min_alert).bind(shelf_days).bind(loc_id).bind(&sg_code)
            .bind(sg_id).bind(grams_unit).bind(pref_sup_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            summary.created_count += 1;
        }
    }
    Ok(summary)
}

async fn commit_products(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    rows: &[HashMap<String, String>],
) -> AppResult<ImportCommitSummary> {
    let cats = lookup_map(tx, "SELECT LOWER(name), id FROM categories WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let skus = lookup_map(tx, "SELECT UPPER(sku_code), id FROM inventory_items WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let mut slugs = lookup_map(tx, "SELECT slug, id FROM products WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let variants = lookup_map(tx, "SELECT UPPER(sku_code), id FROM product_variants WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let mut summary = ImportCommitSummary::default();

    for row in rows {
        let pname = col(row, "product_name");
        let slug = slugify_ascii(&pname);
        let cat_id = *cats.get(&col(row, "category_name").to_ascii_lowercase())
            .ok_or_else(|| AppError::validation("category_name", "Kategori tidak ditemukan"))?;
        let desc = { let s = col(row, "description"); if s.is_empty() { None } else { Some(s) } };
        let is_po = parse_bool_field(&col(row, "is_preorder_enabled"), true)?;
        let is_rs = parse_bool_field(&col(row, "is_ready_stock_enabled"), true)?;
        let is_pub = parse_bool_field(&col(row, "is_published_storefront"), false)?;

        let product_id = if let Some(pid) = slugs.get(&slug).copied() {
            pid
        } else {
            let pid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO products (id, tenant_id, category_id, name, slug, description, \
                 is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            )
            .bind(pid).bind(tenant_id).bind(cat_id).bind(&pname).bind(&slug).bind(&desc)
            .bind(is_po).bind(is_rs).bind(is_pub)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            slugs.insert(slug, pid);
            pid
        };

        let vsku = col(row, "variant_sku").to_ascii_uppercase();
        let vname = col(row, "variant_name");
        let linked_id = *skus.get(&col(row, "linked_inventory_sku").to_ascii_uppercase())
            .ok_or_else(|| AppError::validation("linked_inventory_sku", "SKU tertaut tidak ditemukan"))?;
        let price = parse_decimal_opt(&col(row, "selling_price"), "selling_price", false)?;
        let mode = { let m = col(row, "product_fulfillment_mode").to_ascii_uppercase(); if m.is_empty() { "HYBRID".to_owned() } else { m } };
        let quota_w: i32 = { let q = col(row, "po_quota_weight"); if q.is_empty() { 1 } else { q.parse().map_err(|_| AppError::validation("po_quota_weight", "po_quota_weight harus >= 1"))? } };
        let weight_g: Option<Decimal> = { let w = col(row, "weight_gram"); if w.is_empty() { None } else { Some(parse_decimal_opt(&w, "weight_gram", false)?) } };

        if let Some(vid) = variants.get(&vsku) {
            sqlx::query(
                "UPDATE product_variants SET product_id=$1, name=$2, linked_inventory_item_id=$3, \
                 product_fulfillment_mode=$4::product_fulfillment_mode, po_quota_weight=$5, \
                 selling_price=$6, weight_gram=COALESCE($7, weight_gram), updated_at=NOW() \
                 WHERE id=$8 AND tenant_id=$9",
            )
            .bind(product_id).bind(&vname).bind(linked_id).bind(&mode)
            .bind(quota_w.max(1)).bind(price).bind(weight_g).bind(vid).bind(tenant_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            summary.updated_count += 1;
        } else {
            sqlx::query(
                "INSERT INTO product_variants (id, tenant_id, product_id, sku_code, name, \
                 linked_inventory_item_id, product_fulfillment_mode, po_quota_weight, selling_price, weight_gram) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7::product_fulfillment_mode,$8,$9,$10)",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(product_id).bind(&vsku).bind(&vname)
            .bind(linked_id).bind(&mode).bind(quota_w.max(1)).bind(price).bind(weight_g)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            summary.created_count += 1;
        }
    }
    Ok(summary)
}

async fn commit_recipes(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    rows: &[HashMap<String, String>],
) -> AppResult<ImportCommitSummary> {
    let skus = lookup_map(tx, "SELECT UPPER(sku_code), id FROM inventory_items WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let mut recipe_ids: HashMap<String, Uuid> = HashMap::new();
    let mut summary = ImportCommitSummary::default();

    for row in rows {
        let rname = col(row, "recipe_name");
        let rkey = rname.to_ascii_lowercase();
        let out_id = *skus.get(&col(row, "output_inventory_sku").to_ascii_uppercase())
            .ok_or_else(|| AppError::validation("output_inventory_sku", "SKU output tidak ditemukan"))?;
        let ing_id = *skus.get(&col(row, "ingredient_sku").to_ascii_uppercase())
            .ok_or_else(|| AppError::validation("ingredient_sku", "SKU bahan tidak ditemukan"))?;
        let yield_qty = parse_decimal_opt(&col(row, "expected_yield_qty"), "expected_yield_qty", false)?;
        let mult_raw = col(row, "base_recipe_multiplier");
        let mult = if mult_raw.is_empty() { Decimal::ONE } else { parse_decimal_opt(&mult_raw, "base_recipe_multiplier", false)? };
        let qty = parse_decimal_opt(&col(row, "qty_per_base_recipe"), "qty_per_base_recipe", false)?;
        let scales = parse_bool_field(&col(row, "scales_with_yield"), true)?;
        let is_pkg = parse_bool_field(&col(row, "is_packaging"), false)?;
        let loss_raw = col(row, "bake_loss_pct");
        let bake_loss = if loss_raw.is_empty() { Decimal::ZERO } else { parse_decimal_opt(&loss_raw, "bake_loss_pct", false)? };
        let sub_raw = col(row, "substitution_group");
        let (sg_id, sg_code) = if sub_raw.is_empty() {
            (None, None)
        } else {
            let (id, code) = ensure_sub_group_for_csv(tx, tenant_id, &sub_raw).await?;
            (Some(id), Some(code))
        };

        let rid = if let Some(existing_id) = recipe_ids.get(&rkey).copied() {
            existing_id
        } else {
            let new_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, \
                 is_active, base_recipe_multiplier, expected_yield_qty, bake_loss_pct) \
                 VALUES ($1,$2,$3,$4,1,true,$5,$6,$7)",
            )
            .bind(new_id).bind(tenant_id).bind(out_id).bind(&rname).bind(mult.max(Decimal::ONE)).bind(yield_qty).bind(bake_loss)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            recipe_ids.insert(rkey, new_id);
            summary.created_count += 1;
            new_id
        };

        sqlx::query(
            "INSERT INTO recipe_ingredients (id, tenant_id, recipe_id, inventory_item_id, \
             qty_per_base_recipe, scales_with_yield, is_packaging, substitution_group, substitution_group_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (tenant_id, recipe_id, inventory_item_id) DO UPDATE SET \
             qty_per_base_recipe=EXCLUDED.qty_per_base_recipe, scales_with_yield=EXCLUDED.scales_with_yield, \
             is_packaging=EXCLUDED.is_packaging, substitution_group=EXCLUDED.substitution_group, \
             substitution_group_id=EXCLUDED.substitution_group_id, updated_at=NOW()",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(rid).bind(ing_id).bind(qty)
        .bind(scales).bind(is_pkg).bind(&sg_code).bind(sg_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    }
    Ok(summary)
}

async fn commit_opening_lots(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    rows: &[HashMap<String, String>],
) -> AppResult<ImportCommitSummary> {
    let outlets = lookup_map(tx, "SELECT LOWER(code), id FROM outlets WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let locs = lookup_map(tx, "SELECT LOWER(code), id FROM storage_locations WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let skus = lookup_map(tx, "SELECT UPPER(sku_code), id FROM inventory_items WHERE tenant_id=$1 AND deleted_at IS NULL", tenant_id).await?;
    let mut summary = ImportCommitSummary::default();

    for row in rows {
        let outlet_id = *outlets.get(&col(row, "outlet_code").to_ascii_lowercase())
            .ok_or_else(|| AppError::validation("outlet_code", "Outlet tidak ditemukan"))?;
        let loc_id = *locs.get(&col(row, "storage_location_code").to_ascii_lowercase())
            .ok_or_else(|| AppError::validation("storage_location_code", "Lokasi simpan tidak ditemukan"))?;
        let item_id = *skus.get(&col(row, "inventory_sku").to_ascii_uppercase())
            .ok_or_else(|| AppError::validation("inventory_sku", "SKU tidak ditemukan"))?;
        let lot_code = col(row, "lot_code").to_ascii_uppercase();
        let dup: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_lots WHERE tenant_id=$1 AND UPPER(lot_code)=$2 AND deleted_at IS NULL",
        )
        .bind(tenant_id).bind(&lot_code)
        .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if dup.is_some() {
            return Err(AppError::Conflict(format!("Kode lot '{lot_code}' sudah ada di database")));
        }
        let qty = round_scale4(parse_decimal_opt(&col(row, "qty_initial"), "qty_initial", false)?);
        let unit_cost = round_scale4(parse_decimal_opt(&col(row, "unit_cost"), "unit_cost", false)?);
        let total_val = round_scale4(qty * unit_cost);
        let expiry = parse_date_opt(&col(row, "expiry_date"))?;

        sqlx::query(
            "INSERT INTO inventory_lots (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, \
             lot_code, source_type, expiry_date, qty_initial, qty_remaining, initial_total_value, \
             remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'ADJUSTMENT'::inventory_lot_source_type,$7,$8,$8,$9,$9,$10)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(loc_id).bind(item_id)
        .bind(&lot_code).bind(expiry).bind(qty).bind(total_val).bind(unit_cost)
        .execute(&mut **tx).await.map_err(map_db_err)?;
        summary.created_count += 1;
    }
    Ok(summary)
}
