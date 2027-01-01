//! DTOs and filter structures for CapEx & ROI (`PRD-F-18`, `PRD-F-28`, `Enh-28`).

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct CapexScope {
    pub enforce_outlet_scope: bool,
    pub allowed_outlet_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Default)]
pub struct CapexListFilter {
    pub enforce_outlet_scope: bool,
    pub allowed_outlet_ids: Vec<Uuid>,
    pub outlet_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub status: Option<String>,
    pub roi_status: Option<String>,
    pub search: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub include_disposed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexCategoryDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub default_useful_life_months: Option<i32>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub default_salvage_pct: Decimal,
    pub is_active: bool,
    pub active_asset_count: i64,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCapexCategoryRequest {
    pub code: String,
    pub name: String,
    pub default_useful_life_months: Option<i32>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub default_salvage_pct: Option<Decimal>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateCapexCategoryRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub default_useful_life_months: Option<i32>,
    pub clear_useful_life: Option<bool>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub default_salvage_pct: Option<Decimal>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexAssetDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub category_id: Option<Uuid>,
    pub category_code: Option<String>,
    pub category_name: Option<String>,
    pub asset_code: Option<String>,
    pub name: String,
    pub serial_number: Option<String>,
    pub vendor_name: Option<String>,
    pub warranty_until: Option<NaiveDate>,
    pub purchase_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub acquisition_cost: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub salvage_value: Decimal,
    pub useful_life_months: Option<i32>,
    pub depreciation_method: String,
    pub depreciation_start_date: Option<NaiveDate>,
    pub target_payback_months: Option<i32>,
    pub status: String,
    pub notes: Option<String>,
    pub proof_asset_id: Option<Uuid>,
    pub cash_ledger_entry_id: Option<Uuid>,
    pub is_pre_cutover: bool,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub disposed_at: Option<DateTime<Utc>>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub disposal_proceeds: Option<Decimal>,
    pub disposal_reason: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub accumulated_depreciation: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_book_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub monthly_depreciation_est: Decimal,
    pub months_depreciated: i64,
    pub depreciation_status: String,
    pub has_depreciation_runs: bool,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub cost_weight_pct: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub accumulated_net_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub remaining_to_payback: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub payback_progress_pct: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub estimated_months_to_payback: Option<Decimal>,
    pub is_paid_back: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCapexRequest {
    pub outlet_id: Option<Uuid>,
    pub category_id: Option<Uuid>,
    pub asset_code: Option<String>,
    pub name: String,
    pub serial_number: Option<String>,
    pub vendor_name: Option<String>,
    pub warranty_until: Option<NaiveDate>,
    pub purchase_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub acquisition_cost: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub salvage_value: Option<Decimal>,
    pub useful_life_months: Option<i32>,
    pub depreciation_start_date: Option<NaiveDate>,
    pub target_payback_months: Option<i32>,
    pub notes: Option<String>,
    pub proof_asset_id: Option<Uuid>,
    pub record_cash_out: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct UpdateCapexRequest {
    pub outlet_id: Option<Uuid>,
    pub clear_outlet: Option<bool>,
    pub category_id: Option<Uuid>,
    pub clear_category: Option<bool>,
    pub asset_code: Option<String>,
    pub clear_asset_code: Option<bool>,
    pub name: Option<String>,
    pub serial_number: Option<String>,
    pub clear_serial_number: Option<bool>,
    pub vendor_name: Option<String>,
    pub clear_vendor_name: Option<bool>,
    pub warranty_until: Option<NaiveDate>,
    pub clear_warranty_until: Option<bool>,
    pub purchase_date: Option<NaiveDate>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub acquisition_cost: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub salvage_value: Option<Decimal>,
    pub useful_life_months: Option<i32>,
    pub clear_useful_life_months: Option<bool>,
    pub depreciation_start_date: Option<NaiveDate>,
    pub clear_depreciation_start_date: Option<bool>,
    pub target_payback_months: Option<i32>,
    pub clear_target_payback_months: Option<bool>,
    pub notes: Option<String>,
    pub clear_notes: Option<bool>,
    pub proof_asset_id: Option<Uuid>,
    pub clear_proof_asset: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChangeCapexStatusRequest {
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DisposeCapexRequest {
    pub reason: String,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub disposal_proceeds: Option<Decimal>,
    pub disposed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexCategoryBreakdownDto {
    pub category_id: Option<Uuid>,
    pub category_name: String,
    pub asset_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_cost: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_book_value: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexStatusBreakdownDto {
    pub status: String,
    pub asset_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_cost: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexProjectionPointDto {
    pub period_label: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub monthly_depreciation: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub projected_nbv: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexSummaryDto {
    pub total_active_assets: i64,
    pub count_active: i64,
    pub count_maintenance: i64,
    pub count_disposed: i64,
    pub count_pre_cutover: i64,
    pub count_fully_depreciated: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_acquisition_cost: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub accumulated_depreciation_total: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_book_value_total: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub monthly_depreciation_run_rate: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub portfolio_net_profit: Decimal,
    pub portfolio_roi_from: Option<NaiveDate>,
    pub portfolio_roi_to: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub portfolio_remaining_to_payback: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub portfolio_payback_pct: Decimal,
    pub portfolio_is_paid_back: bool,
    pub has_finance_full_depreciation: bool,
    pub gl_cutover_active: bool,
    pub by_category: Vec<CapexCategoryBreakdownDto>,
    pub by_status: Vec<CapexStatusBreakdownDto>,
    pub projection_12m: Vec<CapexProjectionPointDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexCodeCheckDto {
    pub code: String,
    pub available: bool,
    pub suggested_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexScheduleItemDto {
    pub month_index: i32,
    pub period_year: i32,
    pub period_month: u32,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub accumulated: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_book_value: Decimal,
    pub is_final_adjustment: bool,
    pub is_posted: bool,
    pub journal_entry_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DepreciationPreviewItemDto {
    pub capex_asset_id: Uuid,
    pub asset_code: Option<String>,
    pub asset_name: String,
    pub status: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_book_value_after: Decimal,
    pub is_final_adjustment: bool,
    pub already_posted: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DepreciationPreviewDto {
    pub period_year: i32,
    pub period_month: i32,
    pub gl_cutover_active: bool,
    pub period_closed: bool,
    pub ready_count: i64,
    pub already_posted_count: i64,
    pub skipped_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    pub ready_items: Vec<DepreciationPreviewItemDto>,
    pub skipped_items: Vec<DepreciationPreviewItemDto>,
}
