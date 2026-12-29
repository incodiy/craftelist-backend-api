//! DTOs for Product Studio plans, scenarios, and ingredient lines (`OWNER`-only).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::services::product_plan_bep_service::BepScenarioConfigDto;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductPlanLineDto {
    pub id: Uuid,
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub reference_unit_cost: String,
    pub grams_per_base_unit: Option<String>,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_code: Option<String>,
    pub substitution_group_name: Option<String>,
    pub disable_substitution: bool,
    pub selected_supplier_price_id: Option<Uuid>,
    pub override_unit_cost: Option<String>,
    pub sort_order: i32,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductPlanScenarioDto {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub name: String,
    pub is_default: bool,
    pub recipe_multiplier: String,
    pub expected_yield_qty: String,
    pub bake_loss_pct: String,
    pub labor_low_pct: String,
    pub labor_high_pct: String,
    pub ops_low_pct: String,
    pub ops_high_pct: String,
    pub risk_pct: String,
    pub profit_low_pct: String,
    pub profit_high_pct: String,
    pub benchmark_margin_pct: Option<String>,
    pub selling_price_low: String,
    pub selling_price_high: String,
    pub po_quota_weight: i32,
    pub fulfillment_mode: String,
    pub avg_order_qty: i32,
    pub bep_config_json: Option<BepScenarioConfigDto>,
    pub notes: Option<String>,
    pub lines: Vec<ProductPlanLineDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductPlanSummaryDto {
    pub id: Uuid,
    pub code: Option<String>,
    pub name: String,
    pub category_id: Uuid,
    pub category_name: String,
    pub output_unit_id: Uuid,
    pub output_unit_code: String,
    pub status: String,
    pub estimated_prep_minutes: i32,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
    pub scenario_count: i64,
    pub launched_product_id: Option<Uuid>,
    pub launched_variant_id: Option<Uuid>,
    pub launched_recipe_id: Option<Uuid>,
    pub launched_scenario_id: Option<Uuid>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductPlanDetailDto {
    pub id: Uuid,
    pub code: Option<String>,
    pub name: String,
    pub category_id: Uuid,
    pub category_name: String,
    pub output_unit_id: Uuid,
    pub output_unit_code: String,
    pub status: String,
    pub estimated_prep_minutes: i32,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
    pub notes: Option<String>,
    pub launched_product_id: Option<Uuid>,
    pub launched_variant_id: Option<Uuid>,
    pub launched_recipe_id: Option<Uuid>,
    pub launched_scenario_id: Option<Uuid>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub scenarios: Vec<ProductPlanScenarioDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PlanLineInputDto {
    pub inventory_item_id: Uuid,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: Option<bool>,
    pub is_packaging: Option<bool>,
    pub substitution_group_id: Option<Uuid>,
    #[serde(default)]
    pub disable_substitution: Option<bool>,
    pub selected_supplier_price_id: Option<Uuid>,
    pub override_unit_cost: Option<String>,
    pub sort_order: Option<i32>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProductPlanRequest {
    pub code: Option<String>,
    pub name: String,
    pub category_id: Uuid,
    pub output_unit_id: Uuid,
    pub estimated_prep_minutes: Option<i32>,
    pub image_asset_id: Option<Uuid>,
    pub notes: Option<String>,
    pub initial_scenario_name: Option<String>,
    pub initial_scenario: Option<UpsertScenarioRequest>,
    pub lines: Option<Vec<PlanLineInputDto>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProductPlanRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub category_id: Option<Uuid>,
    pub output_unit_id: Option<Uuid>,
    pub status: Option<String>,
    pub estimated_prep_minutes: Option<i32>,
    pub image_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_image: Option<bool>,
    pub notes: Option<String>,
    #[serde(default)]
    pub clear_notes: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertScenarioRequest {
    pub name: Option<String>,
    pub is_default: Option<bool>,
    pub recipe_multiplier: Option<String>,
    pub expected_yield_qty: Option<String>,
    pub bake_loss_pct: Option<String>,
    pub labor_low_pct: Option<String>,
    pub labor_high_pct: Option<String>,
    pub ops_low_pct: Option<String>,
    pub ops_high_pct: Option<String>,
    pub risk_pct: Option<String>,
    pub profit_low_pct: Option<String>,
    pub profit_high_pct: Option<String>,
    pub benchmark_margin_pct: Option<String>,
    #[serde(default)]
    pub clear_benchmark_margin: Option<bool>,
    pub selling_price_low: Option<String>,
    pub selling_price_high: Option<String>,
    pub po_quota_weight: Option<i32>,
    pub fulfillment_mode: Option<String>,
    pub avg_order_qty: Option<i32>,
    pub bep_config_json: Option<BepScenarioConfigDto>,
    #[serde(default)]
    pub clear_bep_config: Option<bool>,
    pub notes: Option<String>,
    pub lines: Option<Vec<PlanLineInputDto>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CloneScenarioRequest {
    pub new_name: String,
}
