use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::routes::catalog_routes::ProductDto;
use crate::routes::master_payment_routes::PaymentMethodDto;
use crate::services::promotion_service::PublicPromotionDto;

pub const MAX_SYNC_BATCH_EVENTS: usize = 50;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PosSyncEventInput {
    pub client_event_id: Uuid,
    pub event_type: String,
    pub local_receipt_seq: i64,
    pub paired_sale_client_id: Option<Uuid>,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PosSyncBatchRequest {
    pub device_id: String,
    pub outlet_id: Uuid,
    pub events: Vec<PosSyncEventInput>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PosSyncEventResultDto {
    pub client_event_id: Uuid,
    pub server_entity_id: Option<Uuid>,
    pub sync_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PosSyncBatchData {
    pub results: Vec<PosSyncEventResultDto>,
}

#[derive(Debug, Deserialize)]
pub struct PosSyncPullQuery {
    pub outlet_id: Uuid,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Sterile lot snapshot for offline POS sync — intentionally omits purchase cost & valuation (`ADR-016`).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PosSyncLotDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub storage_location_id: Uuid,
    pub inventory_item_id: Uuid,
    pub item_sku: String,
    pub item_name: String,
    pub lot_code: String,
    pub source_type: String,
    pub expiry_date: Option<NaiveDate>,
    pub qty_remaining: String,
    pub has_negative_conflict: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PosSyncPullData {
    pub next_cursor: String,
    pub products: Vec<ProductDto>,
    pub payment_methods: Vec<PaymentMethodDto>,
    pub lots: Vec<PosSyncLotDto>,
    /// Additive tax sync fields post Phase 6b (`PRD-F-19` & `PRD-F-22`).
    pub tax_enabled: bool,
    pub tax_rate_pct: String,
    pub service_charge_pct: String,
    pub promotions: Vec<PublicPromotionDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncOrderItemPayload {
    pub product_variant_id: Uuid,
    pub qty: String,
    #[serde(default)]
    pub modifier_ids: Vec<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncOrderPaymentPayload {
    pub payment_method_id: Uuid,
    pub amount: String,
    pub paid_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncOrderSalePayload {
    pub cashier_shift_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub channel: Option<String>,
    pub order_type: Option<String>,
    pub fulfillment_type: Option<String>,
    pub pickup_date: Option<NaiveDate>,
    pub notes: Option<String>,
    pub promo_code: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub items: Vec<SyncOrderItemPayload>,
    #[serde(default)]
    pub payments: Vec<SyncOrderPaymentPayload>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncOrderLocalVoidPayload {
    pub paired_sale_client_id: Option<Uuid>,
    pub reason_notes: Option<String>,
    pub voided_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncShiftOpenPayload {
    pub client_shift_id: Option<Uuid>,
    pub opening_cash: String,
    pub opened_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncShiftClosePayload {
    pub shift_id: Uuid,
    pub actual_counted_cash: String,
    pub variance_reason: Option<String>,
    pub closed_at: Option<DateTime<Utc>>,
}
