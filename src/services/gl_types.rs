use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub fn map_gl_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => return AppError::Conflict("Data keuangan/GL sudah terdaftar".to_owned()),
            Some("23514") => return AppError::validation("journal", db.message().to_owned()),
            Some("23503") => return AppError::validation("reference", "Referensi akun/outlet/customer/aset tidak valid".to_owned()),
            Some("55000") => return AppError::Conflict(db.message().to_owned()),
            _ => {}
        }
    }
    AppError::Database(err)
}

/// Idempotently marks that the tenant has persisted Finance FULL historical data (`ADR-022`).
pub async fn mark_finance_full_usage_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
         VALUES ($1, 'finance', 'FULL'::module_usage_tier, TRUE) \
         ON CONFLICT (tenant_id, module_code, tier_level) DO NOTHING",
    )
    .bind(tenant_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChartOfAccountDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub account_type: String,
    pub parent_id: Option<Uuid>,
    pub normal_balance: String,
    pub is_system_account: bool,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateAccountRequest {
    pub code: String,
    pub name: String,
    pub account_type: String,
    pub parent_id: Option<Uuid>,
    pub normal_balance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountMappingRuleDto {
    pub id: Uuid,
    pub event_type: String,
    pub outlet_id: Option<Uuid>,
    pub debit_account_id: Uuid,
    pub debit_account_code: String,
    pub debit_account_name: String,
    pub credit_account_id: Uuid,
    pub credit_account_code: String,
    pub credit_account_name: String,
    #[serde(default)]
    pub wiring_status: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertMappingRuleRequest {
    pub event_type: String,
    pub outlet_id: Option<Uuid>,
    pub debit_account_id: Uuid,
    pub credit_account_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FiscalPeriodDto {
    pub id: Uuid,
    pub period_year: i32,
    pub period_month: i32,
    pub status: String,
    pub gl_cutover_status: String,
    pub gl_cutover_date: Option<NaiveDate>,
    pub closed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CutoverSummaryDto {
    pub gl_cutover_status: String,
    #[schema(value_type = String)]
    pub inventory_lots_value: Decimal,
    #[schema(value_type = String)]
    pub capex_assets_cost: Decimal,
    #[serde(default)]
    #[schema(value_type = String)]
    pub capex_accumulated_depreciation: Decimal,
    #[serde(default)]
    #[schema(value_type = String)]
    pub capex_net_book_value: Decimal,
    #[schema(value_type = String)]
    pub unpaid_tempo_po_amount: Decimal,
    #[serde(default)]
    #[schema(value_type = String)]
    pub unpaid_b2b_receivables_amount: Decimal,
    #[schema(value_type = String)]
    pub active_cash_advances: Decimal,
    #[schema(value_type = String)]
    pub unsettled_gateway_amount: Decimal,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ActivateCutoverRequest {
    pub period_year: i32,
    pub period_month: i32,
    pub cutover_date: NaiveDate,
    #[schema(value_type = String)]
    pub opening_cash_balance: Decimal,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JournalLineInputDto {
    pub account_id: Uuid,
    pub outlet_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub debit: Decimal,
    #[schema(value_type = String)]
    pub credit: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateJournalRequest {
    pub entry_date: NaiveDate,
    pub entry_source: String,
    pub description: String,
    #[serde(default)]
    pub post_immediately: bool,
    pub idempotency_key: String,
    pub lines: Vec<JournalLineInputDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReverseJournalRequest {
    pub reason: String,
    #[serde(default)]
    pub reversal_date: Option<NaiveDate>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct JournalListFilter {
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub status: Option<String>,
    pub entry_source: Option<String>,
    pub search: Option<String>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JournalLineDto {
    pub id: Uuid,
    pub account_id: Uuid,
    pub account_code: String,
    pub account_name: String,
    pub outlet_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub debit: Decimal,
    #[schema(value_type = String)]
    pub credit: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JournalEntryDto {
    pub id: Uuid,
    pub entry_no: String,
    pub entry_date: NaiveDate,
    pub entry_source: String,
    pub status: String,
    pub reversal_of_entry_id: Option<Uuid>,
    #[serde(default)]
    pub reversal_reason: Option<String>,
    pub description: String,
    #[serde(default)]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[serde(default)]
    pub created_by_user_id: Option<Uuid>,
    #[serde(default)]
    pub created_by_name: Option<String>,
    pub posted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub lines: Vec<JournalLineDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TrialBalanceRowDto {
    pub account_id: Uuid,
    pub code: String,
    pub name: String,
    pub account_type: String,
    #[schema(value_type = String)]
    pub total_debit: Decimal,
    #[schema(value_type = String)]
    pub total_credit: Decimal,
    #[schema(value_type = String)]
    pub ending_balance: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TrialBalanceSummaryDto {
    #[schema(value_type = String)]
    pub total_debit: Decimal,
    #[schema(value_type = String)]
    pub total_credit: Decimal,
    pub is_balanced: bool,
    pub accounts_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryGlReconciliationDto {
    #[schema(value_type = String)]
    pub inventory_lots_value: Decimal,
    #[schema(value_type = String)]
    pub gl_inventory_balance: Decimal,
    #[schema(value_type = String)]
    pub variance: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct YearEndClosingPreviewDto {
    pub fiscal_year: i32,
    pub already_closed: bool,
    #[schema(value_type = String)]
    pub total_revenue: Decimal,
    #[schema(value_type = String)]
    pub total_expense: Decimal,
    #[schema(value_type = String)]
    pub net_income: Decimal,
    pub open_periods_count: i64,
    pub accounts_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct YearEndClosingRunDto {
    pub id: Uuid,
    pub fiscal_year: i32,
    pub journal_entry_id: Uuid,
    #[schema(value_type = String)]
    pub net_income: Decimal,
    pub closed_by_user_id: Uuid,
    #[serde(default)]
    pub closed_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RunYearEndClosingRequest {
    pub fiscal_year: i32,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CustomerReceivableDto {
    pub id: Uuid,
    pub customer_id: Uuid,
    pub customer_name: String,
    pub invoice_no: String,
    pub due_date: NaiveDate,
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[schema(value_type = String)]
    pub paid_amount: Decimal,
    pub status: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateReceivableRequest {
    pub customer_id: Uuid,
    pub order_id: Option<Uuid>,
    pub invoice_no: String,
    pub due_date: NaiveDate,
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PayReceivableRequest {
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[serde(default)]
    pub payment_method_id: Option<Uuid>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AssetDepreciationRunDto {
    pub id: Uuid,
    pub capex_asset_id: Uuid,
    pub asset_name: String,
    pub period_year: i32,
    pub period_month: i32,
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub journal_entry_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RunDepreciationRequest {
    pub period_year: i32,
    pub period_month: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RecurringExpenseDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub expense_category_id: Uuid,
    pub category_name: String,
    pub name: String,
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub cadence: String,
    pub next_run_date: NaiveDate,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateRecurringExpenseRequest {
    pub outlet_id: Option<Uuid>,
    pub expense_category_id: Uuid,
    pub name: String,
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub cadence: String,
    pub next_run_date: NaiveDate,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SettlementItemInputDto {
    pub order_payment_id: Option<Uuid>,
    pub item_kind: String,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub fee_amount: Decimal,
    #[schema(value_type = String)]
    pub ppn_fee_amount: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateGatewaySettlementRequest {
    pub provider: String,
    pub payout_date: NaiveDate,
    pub bank_reference: String,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    pub idempotency_key: String,
    pub items: Vec<SettlementItemInputDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewaySettlementDto {
    pub id: Uuid,
    pub provider: String,
    pub payout_date: NaiveDate,
    pub bank_reference: String,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub total_mdr_fee: Decimal,
    #[schema(value_type = String)]
    pub total_ppn_fee: Decimal,
    #[schema(value_type = String)]
    pub variance_amount: Decimal,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    pub journal_entry_id: Option<Uuid>,
    pub items_count: i64,
    pub created_at: DateTime<Utc>,
}
