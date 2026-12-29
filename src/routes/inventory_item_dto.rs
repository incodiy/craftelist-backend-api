//! DTOs and row mapping for tenant `inventory_items` (`PRD-F-04`, Enh-10).

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub const VALID_ITEM_TYPES: &[&str] = &["RAW_MATERIAL", "PACKAGING", "SUB_RECIPE", "FINISHED_GOOD"];

pub const SELECT_ITEM_SQL: &str =
    "SELECT ii.id, ii.sku_code, ii.name, ii.item_type::text AS item_type, ii.category_id, \
            ii.base_unit_id, ii.purchase_unit_id, ii.pack_size_base_qty, \
            ii.reference_unit_cost, ii.min_stock_alert, ii.default_shelf_life_days, \
            ii.default_storage_location_id, ii.substitution_group, ii.substitution_group_id, \
            sg.code AS substitution_group_code, ii.grams_per_base_unit, \
            ii.preferred_supplier_id, sup.name AS preferred_supplier_name, ii.image_asset_id, \
            COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
            u.code AS base_unit_code, u.name AS base_unit_name \
     FROM inventory_items ii \
     JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
     LEFT JOIN substitution_groups sg ON sg.id = ii.substitution_group_id AND sg.tenant_id = ii.tenant_id AND sg.deleted_at IS NULL \
     LEFT JOIN suppliers sup ON sup.id = ii.preferred_supplier_id AND sup.tenant_id = ii.tenant_id AND sup.deleted_at IS NULL \
     LEFT JOIN public_media_assets pma_item \
       ON pma_item.id = ii.image_asset_id AND pma_item.tenant_id = ii.tenant_id \
     LEFT JOIN LATERAL ( \
         SELECT p.image_asset_id FROM product_variants pv \
         JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id AND p.deleted_at IS NULL \
         WHERE pv.linked_inventory_item_id = ii.id AND pv.tenant_id = ii.tenant_id \
           AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
         ORDER BY pv.created_at ASC LIMIT 1 \
     ) lp ON TRUE \
     LEFT JOIN public_media_assets pma_prod \
       ON pma_prod.id = lp.image_asset_id AND pma_prod.tenant_id = ii.tenant_id ";

#[derive(sqlx::FromRow)]
pub struct InventoryItemRow {
    pub id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub item_type: String,
    pub category_id: Uuid,
    pub base_unit_id: Uuid,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Decimal,
    pub reference_unit_cost: Decimal,
    pub min_stock_alert: Decimal,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_code: Option<String>,
    pub grams_per_base_unit: Option<Decimal>,
    pub preferred_supplier_id: Option<Uuid>,
    pub preferred_supplier_name: Option<String>,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
    pub base_unit_code: String,
    pub base_unit_name: String,
}

#[derive(Debug, Deserialize)]
pub struct InventoryItemQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub item_type: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InventoryItemDto {
    pub id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub item_type: String,
    pub category_id: Uuid,
    pub base_unit_id: Uuid,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: String,
    pub reference_unit_cost: String,
    pub min_stock_alert: String,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_code: Option<String>,
    pub grams_per_base_unit: Option<String>,
    pub preferred_supplier_id: Option<Uuid>,
    pub preferred_supplier_name: Option<String>,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInventoryItemRequest {
    pub sku_code: String,
    pub name: String,
    pub item_type: String,
    pub category_id: Uuid,
    pub base_unit_id: Uuid,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Option<String>,
    pub reference_unit_cost: String,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub grams_per_base_unit: Option<String>,
    pub preferred_supplier_id: Option<Uuid>,
    pub image_asset_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateInventoryItemRequest {
    pub sku_code: Option<String>,
    pub name: Option<String>,
    pub item_type: Option<String>,
    pub category_id: Option<Uuid>,
    pub base_unit_id: Option<Uuid>,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Option<String>,
    pub reference_unit_cost: Option<String>,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    #[serde(default)]
    pub clear_substitution_group: Option<bool>,
    pub grams_per_base_unit: Option<String>,
    #[serde(default)]
    pub clear_grams_per_base_unit: Option<bool>,
    pub preferred_supplier_id: Option<Uuid>,
    #[serde(default)]
    pub clear_preferred_supplier: Option<bool>,
    pub image_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_image: Option<bool>,
}

pub fn map_item_row(r: InventoryItemRow) -> InventoryItemDto {
    InventoryItemDto {
        id: r.id,
        sku_code: r.sku_code,
        name: r.name,
        item_type: r.item_type,
        category_id: r.category_id,
        base_unit_id: r.base_unit_id,
        purchase_unit_id: r.purchase_unit_id,
        pack_size_base_qty: r.pack_size_base_qty.to_string(),
        reference_unit_cost: r.reference_unit_cost.to_string(),
        min_stock_alert: r.min_stock_alert.to_string(),
        default_shelf_life_days: r.default_shelf_life_days,
        default_storage_location_id: r.default_storage_location_id,
        substitution_group: r.substitution_group,
        substitution_group_id: r.substitution_group_id,
        substitution_group_code: r.substitution_group_code,
        grams_per_base_unit: r.grams_per_base_unit.map(|v| v.normalize().to_string()),
        preferred_supplier_id: r.preferred_supplier_id,
        preferred_supplier_name: r.preferred_supplier_name,
        image_asset_id: r.image_asset_id,
        image_url: r.image_url,
        base_unit_code: r.base_unit_code,
        base_unit_name: r.base_unit_name,
    }
}
