//! DTOs for multi-supplier quotes and 3-layer price intelligence (`OWNER`-only).

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SupplierItemPriceDto {
    pub id: Uuid,
    pub supplier_id: Uuid,
    pub supplier_code: String,
    pub supplier_name: String,
    pub inventory_item_id: Uuid,
    pub item_sku_code: String,
    pub item_name: String,
    pub base_unit_code: String,
    pub purchase_unit_id: Option<Uuid>,
    pub purchase_unit_code: Option<String>,
    pub pack_size_base_qty: String,
    pub pack_price: String,
    pub unit_price_base: String,
    pub lead_time_days: Option<i32>,
    pub moq_pack_qty: Option<String>,
    pub is_active: bool,
    pub is_expired: bool,
    pub quoted_at: NaiveDate,
    pub expires_at: Option<NaiveDate>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSupplierItemPriceRequest {
    pub supplier_id: Uuid,
    pub inventory_item_id: Uuid,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Option<String>,
    pub pack_price: String,
    pub lead_time_days: Option<i32>,
    pub moq_pack_qty: Option<String>,
    pub is_active: Option<bool>,
    pub quoted_at: Option<NaiveDate>,
    pub expires_at: Option<NaiveDate>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSupplierItemPriceRequest {
    pub supplier_id: Option<Uuid>,
    pub purchase_unit_id: Option<Uuid>,
    #[serde(default)]
    pub clear_purchase_unit: Option<bool>,
    pub pack_size_base_qty: Option<String>,
    pub pack_price: Option<String>,
    pub lead_time_days: Option<i32>,
    #[serde(default)]
    pub clear_lead_time: Option<bool>,
    pub moq_pack_qty: Option<String>,
    #[serde(default)]
    pub clear_moq: Option<bool>,
    pub is_active: Option<bool>,
    pub quoted_at: Option<NaiveDate>,
    pub expires_at: Option<NaiveDate>,
    #[serde(default)]
    pub clear_expires_at: Option<bool>,
    pub notes: Option<String>,
    #[serde(default)]
    pub clear_notes: Option<bool>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PoPriceStatsDto {
    pub lookback_days: i32,
    pub po_sample_count: i64,
    pub latest_po_unit_cost: Option<String>,
    pub latest_po_date: Option<NaiveDate>,
    pub latest_supplier_name: Option<String>,
    pub min_po_unit_cost: Option<String>,
    pub max_po_unit_cost: Option<String>,
    pub avg_po_unit_cost: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubstitutionAlternativeDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub base_unit_id: Uuid,
    pub base_unit_code: String,
    pub conversion_factor_to_target: String,
    pub substitution_ratio: String,
    pub quality_tier: String,
    pub compatibility_note: Option<String>,
    pub normalized_reference_cost: String,
    pub best_supplier_quote_cost: Option<String>,
    pub best_supplier_name: Option<String>,
    pub best_quote_id: Option<Uuid>,
    pub best_moq_pack_qty: Option<String>,
    pub best_moq_exceeds_batch: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ItemPriceIntelligenceDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub base_unit_id: Uuid,
    pub base_unit_code: String,
    pub reference_unit_cost: String,
    pub preferred_supplier_id: Option<Uuid>,
    pub preferred_supplier_name: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_code: Option<String>,
    pub substitution_group_name: Option<String>,
    pub effective_substitution_group_id: Option<Uuid>,
    pub effective_substitution_group_code: Option<String>,
    pub effective_substitution_group_name: Option<String>,
    pub disable_substitution: bool,
    pub group_member_count: i64,
    pub po_history: PoPriceStatsDto,
    pub supplier_quotes: Vec<SupplierItemPriceDto>,
    pub substitution_alternatives: Vec<SubstitutionAlternativeDto>,
    pub skipped_candidate_warnings: Vec<String>,
}
