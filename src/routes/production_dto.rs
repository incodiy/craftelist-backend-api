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
    pub default_shelf_life_days: Option<i32>,
    pub image_url: Option<String>,
    pub multiplier: Decimal,
    pub expected_yield_qty: Decimal,
    pub actual_yield_qty: Option<Decimal>,
    pub total_actual_material_cost: Decimal,
    pub modifier_material_cost: Decimal,
    pub unit_direct_cogs: Decimal,
    pub waste_spoilage_expense: Decimal,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
    pub status: String,
    pub output_lot_id: Option<Uuid>,
    pub output_lot_code: Option<String>,
    pub notes: Option<String>,
    pub linked_order_count: i64,
    pub created_by_user_id: Option<Uuid>,
    pub started_at: Option<DateTime<Utc>>,
    pub started_by_user_id: Option<Uuid>,
    pub completed_by_user_id: Option<Uuid>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub cancelled_by_user_id: Option<Uuid>,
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

#[derive(Debug, Deserialize)]
pub struct BatchSummaryQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct RecipeProductionContextQuery {
    pub outlet_id: Uuid,
    pub exclude_batch_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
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
pub struct UpdateProductionBatchRequest {
    pub outlet_id: Option<Uuid>,
    pub recipe_id: Option<Uuid>,
    pub multiplier: Option<String>,
    pub linked_orders: Option<Vec<LinkedOrderInput>>,
    pub substitution_map: Option<HashMap<String, Uuid>>,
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
    pub default_shelf_life_days: Option<i32>,
    pub image_url: Option<String>,
    pub multiplier: String,
    pub expected_yield_qty: String,
    pub actual_yield_qty: Option<String>,
    pub total_actual_material_cost: Option<String>,
    pub modifier_material_cost: Option<String>,
    pub unit_direct_cogs: Option<String>,
    pub waste_spoilage_expense: Option<String>,
    pub cost_visible: bool,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
    pub status: String,
    pub output_lot_id: Option<Uuid>,
    pub output_lot_code: Option<String>,
    pub notes: Option<String>,
    pub linked_order_count: i64,
    pub created_by_name: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub started_by_name: Option<String>,
    pub completed_by_name: Option<String>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub cancelled_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionBatchSummaryDto {
    pub total_batches: i64,
    pub planned_count: i64,
    pub in_progress_count: i64,
    pub completed_count: i64,
    pub failed_count: i64,
    pub cancelled_count: i64,
    pub total_completed_material_cost: Option<String>,
    pub total_waste_expense: Option<String>,
    pub total_modifier_material_cost: Option<String>,
    pub cost_visible: bool,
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
pub struct BatchMovementDto {
    pub id: Uuid,
    pub movement_type: String,
    pub lot_code: String,
    pub item_sku: String,
    pub item_name: String,
    pub unit_code: String,
    pub qty_delta: String,
    pub value_delta: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionBatchDetailDto {
    #[serde(flatten)]
    pub batch: ProductionBatchDto,
    pub linked_orders: Vec<BatchLinkedOrderDto>,
    pub substitutions: Vec<BatchSubstitutionDto>,
    pub movements: Vec<BatchMovementDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchSubCandidateDto {
    pub item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub unit_code: String,
    pub group_code: String,
    pub group_name: String,
    pub available_qty: String,
    pub reference_unit_cost: Option<String>,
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
    pub substitution_candidates: Vec<BatchSubCandidateDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BatchStockCheckDto {
    pub all_sufficient: bool,
    pub has_expired_lots: bool,
    pub source_warehouse_name: String,
    pub default_shelf_life_days: Option<i32>,
    pub estimated_material_cost: Option<String>,
    pub cost_visible: bool,
    pub items: Vec<BatchStockItemDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionRecipeIngContextDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub unit_code: String,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub available_qty: String,
    pub expired_qty: String,
    pub reference_unit_cost: Option<String>,
    pub group_codes: Vec<String>,
    pub substitution_candidates: Vec<BatchSubCandidateDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionLinkablePoDto {
    pub order_id: Uuid,
    pub order_item_id: Uuid,
    pub order_no: String,
    pub order_status: String,
    pub pickup_date: Option<NaiveDate>,
    pub variant_name: String,
    pub ordered_qty: String,
    pub already_allocated_qty: String,
    pub remaining_qty: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductionRecipeContextDto {
    pub recipe_id: Uuid,
    pub recipe_name: String,
    pub output_inventory_item_id: Uuid,
    pub output_item_name: String,
    pub output_unit_code: String,
    pub base_recipe_multiplier: String,
    pub expected_yield_qty: String,
    pub default_shelf_life_days: Option<i32>,
    pub source_warehouse_name: String,
    pub cost_visible: bool,
    pub ingredients: Vec<ProductionRecipeIngContextDto>,
    pub linkable_pos: Vec<ProductionLinkablePoDto>,
}

pub type BatchActorIds = [Option<Uuid>; 4];

pub(crate) fn map_batch_with_actors(
    r: ProductionBatchRow,
    cost_visible: bool,
) -> (ProductionBatchDto, BatchActorIds) {
    let actors = [
        r.created_by_user_id,
        r.started_by_user_id,
        r.completed_by_user_id,
        r.cancelled_by_user_id,
    ];
    let dto = ProductionBatchDto {
        id: r.id,
        batch_code: r.batch_code,
        outlet_id: r.outlet_id,
        outlet_name: r.outlet_name,
        recipe_id: r.recipe_id,
        recipe_name: r.recipe_name,
        output_item_name: r.output_item_name,
        output_sku: r.output_sku,
        base_unit_code: r.base_unit_code,
        default_shelf_life_days: r.default_shelf_life_days,
        image_url: r.image_url,
        multiplier: r.multiplier.to_string(),
        expected_yield_qty: r.expected_yield_qty.to_string(),
        actual_yield_qty: r.actual_yield_qty.map(|v| v.to_string()),
        total_actual_material_cost: cost_visible.then(|| r.total_actual_material_cost.to_string()),
        modifier_material_cost: cost_visible.then(|| r.modifier_material_cost.to_string()),
        unit_direct_cogs: cost_visible.then(|| r.unit_direct_cogs.to_string()),
        waste_spoilage_expense: cost_visible.then(|| r.waste_spoilage_expense.to_string()),
        cost_visible,
        waste_reason_id: r.waste_reason_id,
        waste_reason_name: r.waste_reason_name,
        status: r.status,
        output_lot_id: r.output_lot_id,
        output_lot_code: r.output_lot_code,
        notes: r.notes,
        linked_order_count: r.linked_order_count,
        created_by_name: None,
        started_at: r.started_at,
        started_by_name: None,
        completed_by_name: None,
        cancelled_at: r.cancelled_at,
        cancelled_by_name: None,
        created_at: r.created_at,
        completed_at: r.completed_at,
    };
    (dto, actors)
}

pub(crate) fn parse_sub_map(raw: Option<serde_json::Value>) -> HashMap<String, Uuid> {
    raw.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}
