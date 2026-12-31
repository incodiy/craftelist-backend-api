use chrono::{DateTime, Utc};
use craftelist_core::{OrderPricingInput, OrderPricingResult, PromoKind};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BundleItemInput {
    pub product_variant_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub required_qty: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BundleItemDto {
    pub product_variant_id: Uuid,
    pub sku_code: String,
    pub product_name: String,
    pub variant_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub required_qty: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PromotionDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub min_order_amount: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub max_discount_amount: Option<Decimal>,
    pub max_uses_per_customer: Option<i32>,
    pub channel_scope: String,
    pub bundle_min_qty: i32,
    pub bundle_items: Vec<BundleItemDto>,
    pub quota_total: Option<i32>,
    pub quota_used: i32,
    pub valid_from: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
    pub is_active: bool,
    pub effective_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PublicPromotionDto {
    pub outlet_id: Option<Uuid>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub min_order_amount: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub max_discount_amount: Option<Decimal>,
    pub channel_scope: String,
    pub bundle_min_qty: i32,
    pub bundle_items: Vec<BundleItemDto>,
    pub remaining_quota: Option<i32>,
    pub valid_until: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePromotionRequest {
    pub outlet_id: Option<Uuid>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub code: String,
    pub promo_type: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_value: Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub min_order_amount: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub max_discount_amount: Option<Decimal>,
    pub max_uses_per_customer: Option<i32>,
    pub channel_scope: Option<String>,
    pub bundle_min_qty: Option<i32>,
    pub bundle_items: Option<Vec<BundleItemInput>>,
    pub quota_total: Option<i32>,
    pub valid_from: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdatePromotionRequest {
    pub outlet_id: Option<Uuid>,
    pub apply_all_outlets: Option<bool>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub quota_total: Option<i32>,
    pub clear_quota_total: Option<bool>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub discount_value: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub min_order_amount: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub max_discount_amount: Option<Decimal>,
    pub clear_max_discount: Option<bool>,
    pub max_uses_per_customer: Option<i32>,
    pub clear_max_uses_per_customer: Option<bool>,
    pub channel_scope: Option<String>,
    pub bundle_min_qty: Option<i32>,
    pub bundle_items: Option<Vec<BundleItemInput>>,
    pub valid_from: Option<DateTime<Utc>>,
    pub valid_until: Option<DateTime<Utc>>,
}

pub struct PromoFilter<'a> {
    pub is_active: Option<bool>,
    pub outlet_id: Option<Uuid>,
    pub search: Option<&'a str>,
    pub status: Option<&'a str>,
    pub channel: Option<&'a str>,
    pub eligible_now: bool,
    pub page: i64,
    pub per_page: i64,
}

pub struct PromoRedeemCtx<'a> {
    pub tenant_id: Uuid,
    pub order_id: Uuid,
    pub order_outlet_id: Uuid,
    pub customer_id: Option<Uuid>,
    pub channel: &'a str,
    pub promo_code: Option<&'a str>,
    pub total_item_qty: Decimal,
    pub item_qtys: &'a [(Uuid, Decimal)],
    pub cogs_snapshot: Decimal,
    pub pricing_input: OrderPricingInput,
}

pub struct PromoRedeemOutput {
    pub pricing: OrderPricingResult,
    pub promotion_id: Option<Uuid>,
    pub promo_code_snapshot: Option<String>,
}

pub struct PromoValidationInput {
    pub kind: PromoKind,
    pub discount_value: Decimal,
    pub min_order_amount: Decimal,
    pub max_discount_amount: Option<Decimal>,
    pub max_uses_per_customer: Option<i32>,
    pub quota_total: Option<i32>,
    pub quota_used: i32,
    pub bundle_min_qty: i32,
    pub valid_from: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
}

pub fn compute_effective_status(
    is_active: bool,
    valid_from: DateTime<Utc>,
    valid_until: DateTime<Utc>,
    quota_total: Option<i32>,
    quota_used: i32,
) -> String {
    let now = Utc::now();
    if !is_active {
        "INACTIVE".to_owned()
    } else if valid_until < now {
        "EXPIRED".to_owned()
    } else if valid_from > now {
        "SCHEDULED".to_owned()
    } else if quota_total.is_some_and(|qt| quota_used >= qt) {
        "EXHAUSTED".to_owned()
    } else {
        "ACTIVE".to_owned()
    }
}

pub fn parse_promo_kind(raw: &str) -> AppResult<(&'static str, PromoKind)> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "PERCENT" => Ok(("PERCENT", PromoKind::Percent)),
        "FIXED_AMOUNT" => Ok(("FIXED_AMOUNT", PromoKind::FixedAmount)),
        "BUNDLE" => Ok(("BUNDLE", PromoKind::Bundle)),
        _ => Err(AppError::validation(
            "promo_type",
            "Tipe promo wajib PERCENT, FIXED_AMOUNT, atau BUNDLE",
        )),
    }
}

pub fn normalize_channel_scope(raw: Option<&str>) -> AppResult<String> {
    let val = raw.unwrap_or("ALL").trim().to_ascii_uppercase();
    match val.as_str() {
        "ALL" | "POS" | "STOREFRONT" => Ok(val),
        _ => Err(AppError::validation(
            "channel_scope",
            "Kanal berlaku wajib ALL, POS, atau STOREFRONT",
        )),
    }
}

pub fn validate_promo_code_format(raw: &str) -> AppResult<String> {
    let code = raw.trim().to_ascii_uppercase();
    let ok = (3..=40).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !ok {
        return Err(AppError::validation(
            "code",
            "Kode promo wajib 3–40 karakter huruf/angka/'-'/'_' tanpa spasi",
        ));
    }
    Ok(code)
}

pub fn clean_opt_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let s = ammonia::clean(raw?.trim());
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.chars().take(max_chars).collect())
    }
}

pub fn validate_promo_numbers(v: &PromoValidationInput) -> AppResult<()> {
    if v.discount_value <= Decimal::ZERO {
        return Err(AppError::validation("discount_value", "Nilai diskon wajib lebih besar dari 0"));
    }
    if v.kind == PromoKind::Percent && v.discount_value > Decimal::from(100) {
        return Err(AppError::validation("discount_value", "Diskon persen maksimal 100%"));
    }
    if v.min_order_amount < Decimal::ZERO {
        return Err(AppError::validation("min_order_amount", "Minimum belanja tidak boleh negatif"));
    }
    if v.max_discount_amount.is_some_and(|m| m <= Decimal::ZERO) {
        return Err(AppError::validation("max_discount_amount", "Plafon maksimal diskon wajib > 0"));
    }
    if v.max_uses_per_customer.is_some_and(|m| m <= 0) {
        return Err(AppError::validation("max_uses_per_customer", "Batas pakai per pelanggan wajib > 0"));
    }
    if let Some(qt) = v.quota_total {
        if qt <= 0 {
            return Err(AppError::validation("quota_total", "Kuota promo wajib > 0 bila diisi"));
        }
        if qt < v.quota_used {
            return Err(AppError::validation(
                "quota_total",
                format!("Kuota total tidak boleh lebih kecil dari pemakaian saat ini ({})", v.quota_used),
            ));
        }
    }
    if v.bundle_min_qty < 2 {
        return Err(AppError::validation("bundle_min_qty", "Minimal item bundling wajib >= 2"));
    }
    if v.valid_until <= v.valid_from {
        return Err(AppError::validation("valid_until", "Tanggal berakhir wajib setelah tanggal mulai"));
    }
    Ok(())
}
