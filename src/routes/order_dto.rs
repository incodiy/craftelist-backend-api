use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct ListOrdersQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub q: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub status: Option<String>,
    pub order_type: Option<String>,
    pub fulfillment_type: Option<String>,
    pub pickup_date: Option<NaiveDate>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub has_balance_due: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderProductionBatchDto {
    pub batch_id: Uuid,
    pub batch_code: String,
    pub status: String,
    pub allocated_qty: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderSummaryDto {
    pub total: i64,
    pub po_count: i64,
    pub walk_in_count: i64,
    pub awaiting_count: i64,
    pub pending_payment_count: i64,
    pub awaiting_verification_count: i64,
    pub confirmed_count: i64,
    pub in_prod_count: i64,
    pub ready_count: i64,
    pub completed_count: i64,
    pub terminal_count: i64,
    pub voided_count: i64,
    pub refunded_count: i64,
    pub expired_count: i64,
    pub outstanding_count: i64,
    pub gross_total: String,
    pub paid_total: String,
    pub outstanding_total: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_direct_cogs: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OrderItemInput {
    pub product_variant_id: Uuid,
    pub qty: String,
    #[serde(default)]
    pub modifier_ids: Vec<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateOrderRequest {
    pub client_order_id: Option<Uuid>,
    pub outlet_id: Uuid,
    pub cashier_shift_id: Option<Uuid>,
    pub customer_id: Option<Uuid>,
    pub delivery_zone_id: Option<Uuid>,
    pub courier_id: Option<Uuid>,
    pub delivery_driver_name: Option<String>,
    pub delivery_driver_phone: Option<String>,
    pub delivery_tracking_ref: Option<String>,
    pub channel: String,
    pub order_type: String,
    pub fulfillment_type: String,
    pub pickup_date: Option<NaiveDate>,
    pub production_start_date: Option<NaiveDate>,
    pub serving_at: Option<DateTime<Utc>>,
    pub delivery_address: Option<String>,
    pub notes: Option<String>,
    pub promo_code: Option<String>,
    pub items: Vec<OrderItemInput>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderItemModifierDto {
    pub id: Uuid,
    pub product_modifier_id: Uuid,
    pub modifier_name: String,
    pub price_delta: String,
    pub stock_deducted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderItemDto {
    pub id: Uuid,
    pub product_variant_id: Uuid,
    pub sku_snapshot: String,
    pub name_snapshot: String,
    pub qty: String,
    pub po_quota_weight_snapshot: i32,
    pub unit_price_snapshot: String,
    pub line_total: String,
    pub notes: Option<String>,
    pub modifiers: Vec<OrderItemModifierDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderPaymentDto {
    pub id: Uuid,
    pub payment_method_id: Uuid,
    pub cashier_shift_id: Option<Uuid>,
    pub confirmed_by_user_id: Option<Uuid>,
    pub payment_kind: String,
    pub verification_status: String,
    pub amount: String,
    pub proof_asset_id: Option<Uuid>,
    pub paid_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OrderDto {
    pub id: Uuid,
    pub order_no: String,
    pub outlet_id: Uuid,
    pub outlet_name: Option<String>,
    pub cashier_shift_id: Option<Uuid>,
    pub channel: String,
    pub order_type: String,
    pub fulfillment_type: String,
    pub status: String,
    pub pickup_date: Option<NaiveDate>,
    pub production_start_date: Option<NaiveDate>,
    pub serving_at: Option<DateTime<Utc>>,
    pub reservation_expires_at: Option<DateTime<Utc>>,
    pub subtotal_amount: String,
    pub discount_amount: String,
    pub tax_amount: String,
    pub service_charge_amount: String,
    pub delivery_fee_amount: String,
    pub total_amount: String,
    pub paid_amount: String,
    pub balance_due: String,
    pub deposit_liability_amount: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_direct_cogs_snapshot: Option<String>,
    pub queue_prefix: Option<String>,
    pub queue_no: Option<i32>,
    pub queue_label: Option<String>,
    pub estimated_ready_at: Option<DateTime<Utc>>,
    pub customer_name: Option<String>,
    pub customer_phone: Option<String>,
    pub customer_email: Option<String>,
    pub delivery_address: Option<String>,
    pub courier_id: Option<Uuid>,
    pub courier_name: Option<String>,
    pub courier_kind: Option<String>,
    pub delivery_driver_name: Option<String>,
    pub delivery_driver_phone: Option<String>,
    pub delivery_tracking_ref: Option<String>,
    pub delivery_status: String,
    pub void_reason_kind: Option<String>,
    pub voided_at: Option<DateTime<Utc>>,
    pub refunded_at: Option<DateTime<Utc>>,
    pub offline_stock_conflict: bool,
    pub notes: Option<String>,
    pub completed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<OrderItemDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub payments: Vec<OrderPaymentDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub production_batches: Vec<OrderProductionBatchDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddOrderPaymentRequest {
    pub payment_method_id: Uuid,
    pub payment_kind: String,
    pub amount: String,
    pub proof_asset_id: Option<Uuid>,
    #[serde(default)]
    pub cashier_shift_id: Option<Uuid>,
    #[serde(default)]
    pub counter_confirmed: Option<bool>,
    #[serde(default)]
    pub complete_if_paid: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct VerifyPaymentRequest {
    pub decision: String,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TransitionOrderStatusRequest {
    pub target_status: String,
    #[serde(default)]
    pub mark_delivered: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct VoidOrRefundOrderRequest {
    pub action: String,
    pub void_reason_kind: String,
    pub refund_amount: Option<String>,
    #[serde(default)]
    pub refund_payment_method_id: Option<Uuid>,
    pub reason: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateOrderDeliveryRequest {
    pub courier_id: Option<Uuid>,
    pub clear_courier: Option<bool>,
    pub delivery_driver_name: Option<String>,
    pub delivery_driver_phone: Option<String>,
    pub delivery_tracking_ref: Option<String>,
    pub delivery_status: Option<String>,
    pub production_start_date: Option<NaiveDate>,
    pub clear_production_start_date: Option<bool>,
    pub serving_at: Option<DateTime<Utc>>,
}
