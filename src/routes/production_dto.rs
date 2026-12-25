use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ProductionBatchRow {
    pub id: Uuid,
    pub batch_code: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub recipe_id: Uuid,
    pub recipe_name: String,
    pub output_item_name: String,
    pub output_sku: String,
    pub base_unit_code: String,
    pub image_url: Option<String>,
    pub multiplier: Decimal,
    pub expected_yield_qty: Decimal,
    pub actual_yield_qty: Option<Decimal>,
    pub total_actual_material_cost: Decimal,
    pub unit_direct_cogs: Decimal,
    pub waste_spoilage_expense: Decimal,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
    pub status: String,
    pub output_lot_id: Option<Uuid>,
    pub output_lot_code: Option<String>,
    pub notes: Option<String>,
    pub linked_order_count: i64,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct ListBatchesQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub outlet_id: Option<Uuid>,
    pub status: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LinkedOrderInput {
    pub order_id: Uuid,
    pub order_item_id: Option<Uuid>,
    pub allocated_qty: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProductionBatchRequest {
    pub outlet_id: Uuid,
    pub recipe_id: Uuid,
    pub multiplier: String,
    #[serde(default)]
    pub linked_orders: Vec<LinkedOrderInput>,
    #[serde(default)]
    pub substitution_map: HashMap<String, Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CompleteProductionBatchRequest {
    pub actual_yield_qty: String,
    pub output_expiry_date: Option<NaiveDate>,
    pub output_storage_location_id: Option<Uuid>,
    pub waste_reason_id: Option<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionBatchDto {
    pub id: Uuid,
    pub batch_code: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub recipe_id: Uuid,
    pub recipe_name: String,
    pub output_item_name: String,
    pub output_sku: String,
    pub base_unit_code: String,
    pub image_url: Option<String>,
    pub multiplier: String,
    pub expected_yield_qty: String,
    pub actual_yield_qty: Option<String>,
    pub total_actual_material_cost: String,
    pub unit_direct_cogs: String,
    pub waste_spoilage_expense: String,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
    pub status: String,
    pub output_lot_id: Option<Uuid>,
    pub output_lot_code: Option<String>,
    pub notes: Option<String>,
    pub linked_order_count: i64,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchLinkedOrderDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub order_no: String,
    pub order_status: String,
    pub pickup_date: Option<NaiveDate>,
    pub order_item_id: Uuid,
    pub variant_name: String,
    pub allocated_qty: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchSubstitutionDto {
    pub group_or_sku: String,
    pub replacement_item_id: Uuid,
    pub replacement_item_name: String,
    pub replacement_sku: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionBatchDetailDto {
    #[serde(flatten)]
    pub batch: ProductionBatchDto,
    pub linked_orders: Vec<BatchLinkedOrderDto>,
    pub substitutions: Vec<BatchSubstitutionDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchStockItemDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub base_unit_code: String,
    pub required_qty: String,
    pub available_non_expired_qty: String,
    pub expired_qty: String,
    pub has_expired_lot: bool,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchStockCheckDto {
    pub all_sufficient: bool,
    pub has_expired_lots: bool,
    pub items: Vec<BatchStockItemDto>,
}

pub(crate) fn map_batch(r: ProductionBatchRow) -> ProductionBatchDto {
    ProductionBatchDto {
        id: r.id,
        batch_code: r.batch_code,
        outlet_id: r.outlet_id,
        outlet_name: r.outlet_name,
        recipe_id: r.recipe_id,
        recipe_name: r.recipe_name,
        output_item_name: r.output_item_name,
        output_sku: r.output_sku,
        base_unit_code: r.base_unit_code,
        image_url: r.image_url,
        multiplier: r.multiplier.to_string(),
        expected_yield_qty: r.expected_yield_qty.to_string(),
        actual_yield_qty: r.actual_yield_qty.map(|v| v.to_string()),
        total_actual_material_cost: r.total_actual_material_cost.to_string(),
        unit_direct_cogs: r.unit_direct_cogs.to_string(),
        waste_spoilage_expense: r.waste_spoilage_expense.to_string(),
        waste_reason_id: r.waste_reason_id,
        waste_reason_name: r.waste_reason_name,
        status: r.status,
        output_lot_id: r.output_lot_id,
        output_lot_code: r.output_lot_code,
        notes: r.notes,
        linked_order_count: r.linked_order_count,
        created_at: r.created_at,
        completed_at: r.completed_at,
    }
}

pub(crate) fn parse_sub_map(raw: Option<serde_json::Value>) -> HashMap<String, Uuid> {
    raw.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}
