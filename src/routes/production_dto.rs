use std::collections::HashMap;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) type BatchRow = (
    Uuid,
    String,
    Uuid,
    Uuid,
    Decimal,
    Decimal,
    Option<Decimal>,
    Decimal,
    Decimal,
    Decimal,
    Option<Uuid>,
    String,
    Option<Uuid>,
);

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
    pub recipe_id: Uuid,
    pub multiplier: String,
    pub expected_yield_qty: String,
    pub actual_yield_qty: Option<String>,
    pub total_actual_material_cost: String,
    pub unit_direct_cogs: String,
    pub waste_spoilage_expense: String,
    pub waste_reason_id: Option<Uuid>,
    pub status: String,
    pub output_lot_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchStockItemDto {
    pub inventory_item_id: Uuid,
    pub item_name: String,
    pub required_qty: String,
    pub available_non_expired_qty: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchStockCheckDto {
    pub all_sufficient: bool,
    pub items: Vec<BatchStockItemDto>,
}

pub(crate) fn map_batch(r: BatchRow) -> ProductionBatchDto {
    ProductionBatchDto {
        id: r.0,
        batch_code: r.1,
        outlet_id: r.2,
        recipe_id: r.3,
        multiplier: r.4.to_string(),
        expected_yield_qty: r.5.to_string(),
        actual_yield_qty: r.6.map(|v| v.to_string()),
        total_actual_material_cost: r.7.to_string(),
        unit_direct_cogs: r.8.to_string(),
        waste_spoilage_expense: r.9.to_string(),
        waste_reason_id: r.10,
        status: r.11,
        output_lot_id: r.12,
    }
}

pub(crate) fn parse_sub_map(raw: Option<serde_json::Value>) -> HashMap<String, Uuid> {
    raw.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}
