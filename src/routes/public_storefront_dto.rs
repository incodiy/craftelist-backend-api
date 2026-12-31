use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::routes::order_dto::OrderItemInput;

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOutletDto {
    pub outlet_id: Uuid,
    pub tenant_slug: String,
    pub business_name: String,
    pub outlet_name: String,
    pub city: String,
    pub district: Option<String>,
    pub address: Option<String>,
    pub latitude: Option<String>,
    pub longitude: Option<String>,
    pub is_open: bool,
    pub availability_status: String,
    pub operating_hours_json: Option<JsonValue>,
    pub whatsapp_number: Option<String>,
    pub daily_po_quota: i32,
    pub po_cutoff_time: Option<NaiveTime>,
    pub po_reservation_ttl_minutes: i32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicPaymentMethodDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub requires_manual_verification: bool,
    pub account_number: Option<String>,
    pub account_holder: Option<String>,
    pub static_qris_public_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicDeliveryZoneDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub name: String,
    pub max_distance_km: Option<String>,
    pub flat_fee: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicStorefrontDto {
    pub slug: String,
    pub business_name: String,
    pub timezone: String,
    pub white_label_enabled: bool,
    pub tax_enabled: bool,
    pub tax_rate_pct: String,
    pub service_charge_pct: String,
    pub logo_public_url: Option<String>,
    pub hero_banner_public_url: Option<String>,
    pub tagline: Option<String>,
    pub story_html: Option<String>,
    pub brand_primary_color: Option<String>,
    pub display_font_key: Option<String>,
    pub whatsapp_number: Option<String>,
    pub instagram_handle: Option<String>,
    pub outlets: Vec<PublicOutletDto>,
    pub payment_methods: Vec<PublicPaymentMethodDto>,
    pub delivery_zones: Vec<PublicDeliveryZoneDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicModifierDto {
    pub id: Uuid,
    pub name: String,
    pub price_delta: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicModifierGroupDto {
    pub id: Uuid,
    pub name: String,
    pub selection_mode: String,
    pub is_required: bool,
    pub min_select: i32,
    pub max_select: i32,
    pub modifiers: Vec<PublicModifierDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicVariantDto {
    pub id: Uuid,
    pub name: String,
    pub sku_code: String,
    pub selling_price: String,
    pub po_quota_weight: i32,
    pub prep_time_minutes: i32,
    pub po_lead_time_hours: i32,
    pub available: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicProductDto {
    pub id: Uuid,
    pub category_id: Option<Uuid>,
    pub category_name: Option<String>,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub image_public_url: Option<String>,
    pub gallery_images: Vec<String>,
    pub is_preorder_enabled: bool,
    pub is_ready_stock_enabled: bool,
    pub is_best_seller: bool,
    pub remaining_po_quota: Option<i32>,
    pub modifier_groups: Vec<PublicModifierGroupDto>,
    pub variants: Vec<PublicVariantDto>,
}

#[derive(Debug, Deserialize)]
pub struct PublicProductsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub outlet_id: Option<Uuid>,
    pub pickup_date: Option<NaiveDate>,
    pub category_id: Option<Uuid>,
    pub fulfillment: Option<String>,
    pub search: Option<String>,
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PoSlotsQuery {
    pub outlet_id: Uuid,
    pub days: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoSlotDayDto {
    pub date: NaiveDate,
    pub quota_limit: i32,
    pub quota_remaining: i32,
    pub is_unlimited: bool,
    pub holiday_name: Option<String>,
    pub status: String,
    pub cutoff_time: Option<NaiveTime>,
}

#[derive(Debug, Deserialize)]
pub struct TrackOrderQuery {
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct PublicQueueQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreatePublicOrderRequest {
    pub outlet_id: Uuid,
    pub order_type: String,
    pub fulfillment_type: String,
    pub pickup_date: Option<NaiveDate>,
    pub delivery_zone_id: Option<Uuid>,
    pub delivery_address: Option<String>,
    pub notes: Option<String>,
    pub customer_name: String,
    pub customer_phone: String,
    pub promo_code: Option<String>,
    #[serde(default)]
    pub privacy_consent_accepted: Option<bool>,
    pub items: Vec<OrderItemInput>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOrderCreatedDto {
    pub order_no: String,
    pub tracking_token: String,
    pub status: String,
    pub subtotal_amount: String,
    pub discount_amount: String,
    pub delivery_fee_amount: String,
    pub tax_amount: String,
    pub service_charge_amount: String,
    pub total_amount: String,
    pub pickup_date: Option<NaiveDate>,
    pub reservation_expires_at: Option<DateTime<Utc>>,
    pub queue_label: Option<String>,
    pub estimated_ready_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOrderItemDto {
    pub name_snapshot: String,
    pub qty: String,
    pub unit_price_snapshot: String,
    pub line_total: String,
    pub notes: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOrderPaymentDto {
    pub id: Uuid,
    pub payment_method_id: Uuid,
    pub payment_kind: String,
    pub verification_status: String,
    pub amount: String,
    pub paid_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOrderStatusDto {
    pub order_no: String,
    pub outlet_id: Uuid,
    pub order_type: String,
    pub fulfillment_type: String,
    pub status: String,
    pub total_amount: String,
    pub paid_amount: String,
    pub balance_due: String,
    pub delivery_fee_amount: String,
    pub pickup_date: Option<NaiveDate>,
    pub reservation_expires_at: Option<DateTime<Utc>>,
    pub queue_label: Option<String>,
    pub estimated_ready_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub items: Vec<PublicOrderItemDto>,
    pub payments: Vec<PublicOrderPaymentDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GuestPaymentProofUploadUrlRequest {
    pub tracking_token: String,
    pub mime_type: String,
    pub size_bytes: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GuestProofUploadUrlDto {
    pub asset_id: Uuid,
    pub object_key: String,
    pub upload_url: String,
    pub expires_in_seconds: u64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GuestPaymentProofRequest {
    pub tracking_token: String,
    pub payment_method_id: Uuid,
    pub amount: String,
    pub proof_asset_id: Uuid,
}
