use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::hr_types::map_hr_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LeaveTypeDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub is_paid: bool,
    pub annual_quota_days: i32,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateLeaveTypeRequest {
    pub code: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub is_paid: bool,
    #[serde(default)]
    pub annual_quota_days: i32,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LeaveRequestDto {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub leave_type_id: Uuid,
    pub leave_type_name: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    #[schema(value_type = String)]
    pub total_days: Decimal,
    pub status: String,
    pub reason: Option<String>,
    pub attachment_asset_id: Option<Uuid>,
    pub approved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateLeaveRequest {
    pub employee_id: Uuid,
    pub leave_type_id: Uuid,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    #[schema(value_type = String)]
    pub total_days: Decimal,
    pub reason: Option<String>,
    pub attachment_asset_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RequestDecisionInput {
    pub status: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OvertimeRequestDto {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub work_date: NaiveDate,
    #[schema(value_type = String)]
    pub hours: Decimal,
    #[schema(value_type = String)]
    pub multiplier: Decimal,
    pub status: String,
    pub notes: Option<String>,
    pub approved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOvertimeRequest {
    pub employee_id: Uuid,
    pub work_date: NaiveDate,
    #[schema(value_type = String)]
    pub hours: Decimal,
    #[schema(value_type = Option<String>)]
    pub multiplier: Option<Decimal>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashAdvanceDto {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub outlet_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[schema(value_type = String)]
    pub remaining_balance: Decimal,
    #[schema(value_type = String)]
    pub installment_amount: Decimal,
    pub disbursed_at: Option<NaiveDate>,
    pub status: String,
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCashAdvanceRequest {
    pub employee_id: Uuid,
    pub outlet_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[schema(value_type = String)]
    pub installment_amount: Decimal,
    pub notes: Option<String>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollComponentDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub component_type: String,
    pub is_taxable: bool,
    pub is_jht_or_jp_deduction: bool,
    #[schema(value_type = Option<String>)]
    pub rate_percent: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub fixed_amount: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub wage_cap_amount: Option<Decimal>,
    pub effective_from: NaiveDate,
    pub effective_to: Option<NaiveDate>,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePayrollComponentRequest {
    pub code: String,
    pub name: String,
    pub component_type: String,
    #[serde(default = "default_true")]
    pub is_taxable: bool,
    #[serde(default)]
    pub is_jht_or_jp_deduction: bool,
    #[schema(value_type = Option<String>)]
    pub rate_percent: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub fixed_amount: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub wage_cap_amount: Option<Decimal>,
    pub effective_from: NaiveDate,
    pub effective_to: Option<NaiveDate>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdatePayrollComponentRequest {
    pub name: Option<String>,
    pub is_taxable: Option<bool>,
    pub is_jht_or_jp_deduction: Option<bool>,
    #[schema(value_type = Option<String>)]
    pub rate_percent: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub fixed_amount: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub wage_cap_amount: Option<Decimal>,
    pub effective_to: Option<NaiveDate>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaxTerBracketDto {
    pub id: Uuid,
    pub tenant_id: Option<Uuid>,
    pub ter_category: String,
    #[schema(value_type = String)]
    pub gross_min: Decimal,
    #[schema(value_type = Option<String>)]
    pub gross_max: Option<Decimal>,
    #[schema(value_type = String)]
    pub rate_percent: Decimal,
    pub effective_from: NaiveDate,
    pub effective_to: Option<NaiveDate>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateTaxTerBracketRequest {
    pub ter_category: String,
    #[schema(value_type = String)]
    pub gross_min: Decimal,
    #[schema(value_type = Option<String>)]
    pub gross_max: Option<Decimal>,
    #[schema(value_type = String)]
    pub rate_percent: Decimal,
    pub effective_from: NaiveDate,
    pub effective_to: Option<NaiveDate>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollRunDto {
    pub id: Uuid,
    pub period_year: i32,
    pub period_month: i32,
    pub run_kind: String,
    pub adjustment_of_run_id: Option<Uuid>,
    pub status: String,
    pub posting_mode_snapshot: String,
    #[schema(value_type = String)]
    pub total_gross: Decimal,
    #[schema(value_type = String)]
    pub total_deductions: Decimal,
    #[schema(value_type = String)]
    pub total_company_contributions: Decimal,
    #[schema(value_type = String)]
    pub total_net_pay: Decimal,
    pub notes: Option<String>,
    pub approved_at: Option<DateTime<Utc>>,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollItemDto {
    pub id: Uuid,
    pub payroll_run_id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub cost_center_outlet_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub base_salary_snapshot: Decimal,
    #[schema(value_type = String)]
    pub overtime_pay: Decimal,
    #[schema(value_type = String)]
    pub other_earnings: Decimal,
    #[schema(value_type = String)]
    pub gross_pay: Decimal,
    #[schema(value_type = String)]
    pub bpjs_company: Decimal,
    #[schema(value_type = String)]
    pub bpjs_employee: Decimal,
    #[schema(value_type = String)]
    pub pph21_ter: Decimal,
    #[schema(value_type = String)]
    pub cash_advance_deduction: Decimal,
    #[schema(value_type = String)]
    pub other_deductions: Decimal,
    #[schema(value_type = String)]
    pub net_pay: Decimal,
    pub is_true_up_period: bool,
    pub tax_method: String,
    #[schema(value_type = String)]
    pub applied_ter_rate: Decimal,
    pub breakdown_json: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollRunDetailDto {
    pub run: PayrollRunDto,
    pub items: Vec<PayrollItemDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePayrollRunRequest {
    pub period_year: i32,
    pub period_month: i32,
    pub notes: Option<String>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateAdjustmentRunRequest {
    pub notes: String,
    pub idempotency_key: String,
}

/// Idempotently records that the tenant has persisted HR FULL historical records (`ADR-022`).
pub async fn mark_hr_full_usage_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
         VALUES ($1, 'hr', 'FULL'::module_usage_tier, TRUE) \
         ON CONFLICT (tenant_id, module_code, tier_level) DO NOTHING",
    )
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}
