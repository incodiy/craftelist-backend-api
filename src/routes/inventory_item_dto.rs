//! DTOs and row mapping for tenant `inventory_items` (`PRD-F-04`, Enh-10).

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::item_substitution_service::{
    ItemSubstitutionMembershipDto, ItemSubstitutionMembershipInput,
};
use crate::services::master_validation::normalize_search;

pub const VALID_ITEM_TYPES: &[&str] = &["RAW_MATERIAL", "PACKAGING", "SUB_RECIPE", "FINISHED_GOOD"];

pub const SELECT_ITEM_SQL: &str =
    "SELECT ii.id, ii.sku_code, ii.name, ii.item_type::text AS item_type, ii.category_id, \
            ii.base_unit_id, ii.purchase_unit_id, ii.pack_size_base_qty, \
            ii.reference_unit_cost, ii.min_stock_alert, ii.default_shelf_life_days, \
            ii.default_storage_location_id, ii.substitution_group, ii.substitution_group_id, \
            sg.code AS substitution_group_code, sg.name AS substitution_group_name, \
            ii.grams_per_base_unit, ii.preferred_supplier_id, sup.name AS preferred_supplier_name, \
            pq.pack_price AS preferred_supplier_pack_price, pq.pack_size_base_qty AS preferred_supplier_pack_size, \
            ii.image_asset_id, COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
            u.code AS base_unit_code, u.name AS base_unit_name \
     FROM inventory_items ii \
     JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
     LEFT JOIN substitution_groups sg ON sg.id = ii.substitution_group_id AND sg.tenant_id = ii.tenant_id AND sg.deleted_at IS NULL \
     LEFT JOIN suppliers sup ON sup.id = ii.preferred_supplier_id AND sup.tenant_id = ii.tenant_id AND sup.deleted_at IS NULL \
     LEFT JOIN LATERAL ( \
         SELECT sip.pack_price, sip.pack_size_base_qty FROM supplier_item_prices sip \
         WHERE sip.tenant_id = ii.tenant_id AND sip.inventory_item_id = ii.id \
           AND sip.supplier_id = ii.preferred_supplier_id AND sip.deleted_at IS NULL AND sip.is_active = TRUE \
         ORDER BY sip.quoted_at DESC, sip.created_at DESC LIMIT 1 \
     ) pq ON ii.preferred_supplier_id IS NOT NULL \
     LEFT JOIN public_media_assets pma_item \
       ON pma_item.id = ii.image_asset_id AND pma_item.tenant_id = ii.tenant_id AND pma_item.deleted_at IS NULL \
     LEFT JOIN LATERAL ( \
         SELECT p.image_asset_id FROM product_variants pv \
         JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id AND p.deleted_at IS NULL \
         WHERE pv.linked_inventory_item_id = ii.id AND pv.tenant_id = ii.tenant_id \
           AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
         ORDER BY pv.created_at ASC LIMIT 1 \
     ) lp ON TRUE \
     LEFT JOIN public_media_assets pma_prod \
       ON pma_prod.id = lp.image_asset_id AND pma_prod.tenant_id = ii.tenant_id AND pma_prod.deleted_at IS NULL ";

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
    pub substitution_group_name: Option<String>,
    pub grams_per_base_unit: Option<Decimal>,
    pub preferred_supplier_id: Option<Uuid>,
    pub preferred_supplier_name: Option<String>,
    pub preferred_supplier_pack_price: Option<Decimal>,
    pub preferred_supplier_pack_size: Option<Decimal>,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
    pub base_unit_code: String,
    pub base_unit_name: String,
}

pub const MAX_HYDRATE_IDS: usize = 100;

#[derive(Debug, Default, Deserialize)]
pub struct InventoryItemQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub item_type: Option<String>,
    pub exclude_type: Option<String>,
    pub category_id: Option<Uuid>,
    pub search: Option<String>,
    /// Comma-separated UUIDs (max 100) for batch label/unit/cost hydration.
    pub ids: Option<String>,
}

#[derive(Debug, Clone)]
pub struct InventoryItemFilter {
    pub type_filter: Option<String>,
    pub exclude_type: Option<String>,
    pub category_id: Option<Uuid>,
    pub search_like: Option<String>,
    pub ids: Option<Vec<Uuid>>,
}

pub fn validate_item_type_value(field: &'static str, raw: &str) -> AppResult<String> {
    let upper = raw.trim().to_ascii_uppercase();
    if VALID_ITEM_TYPES.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            field,
            "Tipe item harus RAW_MATERIAL, PACKAGING, SUB_RECIPE, atau FINISHED_GOOD",
        ))
    }
}

pub fn parse_inventory_item_filter(q: &InventoryItemQuery) -> AppResult<InventoryItemFilter> {
    let type_filter = match q.item_type.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(validate_item_type_value("item_type", raw)?)
        }
        _ => None,
    };
    let exclude_type = match q.exclude_type.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(validate_item_type_value("exclude_type", raw)?)
        }
        _ => None,
    };
    let ids = match q.ids.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let mut parsed = Vec::new();
            for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let id = Uuid::parse_str(token).map_err(|_| {
                    AppError::validation("ids", "Format daftar UUID pada parameter ids tidak valid")
                })?;
                if !parsed.contains(&id) {
                    parsed.push(id);
                }
            }
            if parsed.len() > MAX_HYDRATE_IDS {
                return Err(AppError::validation(
                    "ids",
                    "Maksimal 100 UUID dapat dihidrasi dalam satu permintaan",
                ));
            }
            Some(parsed)
        }
        _ => None,
    };
    Ok(InventoryItemFilter {
        type_filter,
        exclude_type,
        category_id: q.category_id,
        search_like: normalize_search(q.search.as_deref()),
        ids,
    })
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
    pub reference_unit_cost: Option<String>,
    pub cost_visible: bool,
    pub min_stock_alert: String,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_code: Option<String>,
    pub substitution_group_name: Option<String>,
    pub substitution_groups: Vec<ItemSubstitutionMembershipDto>,
    pub grams_per_base_unit: Option<String>,
    pub preferred_supplier_id: Option<Uuid>,
    pub preferred_supplier_name: Option<String>,
    pub preferred_supplier_pack_price: Option<String>,
    pub preferred_supplier_pack_size: Option<String>,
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
    pub pack_price: Option<String>,
    #[serde(default)]
    pub sync_supplier_quote: Option<bool>,
    pub reference_unit_cost: String,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_memberships: Option<Vec<ItemSubstitutionMembershipInput>>,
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
    pub pack_price: Option<String>,
    #[serde(default)]
    pub sync_supplier_quote: Option<bool>,
    pub reference_unit_cost: Option<String>,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    #[serde(default)]
    pub clear_shelf_life: Option<bool>,
    pub default_storage_location_id: Option<Uuid>,
    #[serde(default)]
    pub clear_storage_location: Option<bool>,
    #[serde(default)]
    pub clear_purchase_unit: Option<bool>,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_memberships: Option<Vec<ItemSubstitutionMembershipInput>>,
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

pub fn map_item_row(r: InventoryItemRow, include_cost: bool) -> InventoryItemDto {
    InventoryItemDto {
        id: r.id,
        sku_code: r.sku_code,
        name: r.name,
        item_type: r.item_type,
        category_id: r.category_id,
        base_unit_id: r.base_unit_id,
        purchase_unit_id: r.purchase_unit_id,
        pack_size_base_qty: r.pack_size_base_qty.normalize().to_string(),
        reference_unit_cost: include_cost.then(|| r.reference_unit_cost.normalize().to_string()),
        cost_visible: include_cost,
        min_stock_alert: r.min_stock_alert.normalize().to_string(),
        default_shelf_life_days: r.default_shelf_life_days,
        default_storage_location_id: r.default_storage_location_id,
        substitution_group: r.substitution_group,
        substitution_group_id: r.substitution_group_id,
        substitution_group_code: r.substitution_group_code,
        substitution_group_name: r.substitution_group_name,
        substitution_groups: Vec::new(),
        grams_per_base_unit: r.grams_per_base_unit.map(|v| v.normalize().to_string()),
        preferred_supplier_id: include_cost.then_some(r.preferred_supplier_id).flatten(),
        preferred_supplier_name: include_cost.then_some(r.preferred_supplier_name).flatten(),
        preferred_supplier_pack_price: include_cost
            .then_some(r.preferred_supplier_pack_price.map(|v| v.normalize().to_string()))
            .flatten(),
        preferred_supplier_pack_size: include_cost
            .then_some(r.preferred_supplier_pack_size.map(|v| v.normalize().to_string()))
            .flatten(),
        image_asset_id: r.image_asset_id,
        image_url: r.image_url,
        base_unit_code: r.base_unit_code,
        base_unit_name: r.base_unit_name,
    }
}
