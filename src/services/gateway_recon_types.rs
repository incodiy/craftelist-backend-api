//! DTOs & query filters for hardened Gateway Reconciliation (`Enh-30`).

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct SettlementListFilter {
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub provider: Option<String>,
    pub search: Option<String>,
    pub has_variance: bool,
    pub include_reversed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UnsettledPaymentFilter {
    pub search: Option<String>,
    pub channel_type: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayReconSettlementDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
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
    pub total_fee_amount: Decimal,
    #[schema(value_type = String)]
    pub variance_amount: Decimal,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    pub journal_entry_id: Option<Uuid>,
    pub journal_entry_no: Option<String>,
    pub journal_status: String,
    pub proof_asset_id: Option<Uuid>,
    pub is_reversal: bool,
    pub reversal_of_id: Option<Uuid>,
    pub reversed_by_id: Option<Uuid>,
    pub reversal_reason: Option<String>,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub items_count: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayReconItemDetailDto {
    pub id: Uuid,
    pub order_payment_id: Option<Uuid>,
    pub order_no: Option<String>,
    pub provider_ref: Option<String>,
    pub gateway_channel_code: Option<String>,
    pub item_kind: String,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub fee_amount: Decimal,
    #[schema(value_type = String)]
    pub ppn_fee_amount: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayReconSettlementDetailDto {
    #[serde(flatten)]
    pub summary: GatewayReconSettlementDto,
    pub items: Vec<GatewayReconItemDetailDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnsettledGatewayPaymentDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub order_no: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub payment_method_name: String,
    pub channel_type: String,
    pub payment_kind: String,
    pub verification_status: String,
    pub provider_ref: Option<String>,
    pub gateway_channel_code: Option<String>,
    #[schema(value_type = String)]
    pub amount: Decimal,
    #[schema(value_type = String)]
    pub signed_clearing_amount: Decimal,
    #[schema(value_type = String)]
    pub gateway_fee_amount: Decimal,
    pub paid_at: DateTime<Utc>,
    pub days_in_clearing: i64,
    pub clearing_bucket: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconDailyPointDto {
    pub date: NaiveDate,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    #[schema(value_type = String)]
    pub total_fee: Decimal,
    #[schema(value_type = String)]
    pub variance_amount: Decimal,
    pub batch_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconProviderBreakdownDto {
    pub provider: String,
    pub batch_count: i64,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub total_fee: Decimal,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    #[schema(value_type = String)]
    pub variance_amount: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReconClearingAgingDto {
    pub bucket: String,
    pub count: i64,
    #[schema(value_type = String)]
    pub amount: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayReconSummaryDto {
    pub total_batches: i64,
    pub variance_batches: i64,
    pub reversed_batches: i64,
    #[schema(value_type = String)]
    pub total_gross: Decimal,
    #[schema(value_type = String)]
    pub total_fees: Decimal,
    #[schema(value_type = String)]
    pub total_net_received: Decimal,
    #[schema(value_type = String)]
    pub total_variance: Decimal,
    pub unsettled_count: i64,
    #[schema(value_type = String)]
    pub unsettled_amount: Decimal,
    pub gl_cutover_status: String,
    pub daily_series: Vec<ReconDailyPointDto>,
    pub by_provider: Vec<ReconProviderBreakdownDto>,
    pub clearing_aging: Vec<ReconClearingAgingDto>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateSettlementItemV2 {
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
pub struct CreateSettlementV2Request {
    pub provider: String,
    pub payout_date: NaiveDate,
    pub bank_reference: String,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    pub idempotency_key: String,
    pub outlet_id: Option<Uuid>,
    pub proof_asset_id: Option<Uuid>,
    pub items: Vec<CreateSettlementItemV2>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReverseSettlementRequest {
    pub reason: String,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ImportSettlementCsvRequest {
    pub csv_content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CsvPreviewRowDto {
    pub line_no: usize,
    pub item_kind: String,
    pub reference_code: String,
    pub matched_order_payment_id: Option<Uuid>,
    pub matched_order_no: Option<String>,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub fee_amount: Decimal,
    #[schema(value_type = String)]
    pub ppn_fee_amount: Decimal,
    pub memo: Option<String>,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CsvSettlementPreviewDto {
    pub total_rows: usize,
    pub matched_rows: usize,
    pub unmatched_rows: usize,
    pub error_rows: usize,
    pub rows: Vec<CsvPreviewRowDto>,
}
