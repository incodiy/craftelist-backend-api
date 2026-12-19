use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const VALID_BILLING_MODES: &[&str] = &["PAID", "TRIAL", "INTERNAL_COMPED"];
pub const VALID_BILLING_CYCLES: &[&str] = &["MONTHLY", "ANNUAL"];
pub const VALID_TENANT_STATUSES: &[&str] = &["TRIAL", "ACTIVE", "GRACE_PERIOD", "SUSPENDED"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubscriptionPlanDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub monthly_price: String,
    pub annual_price: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SubscriptionOverrideRequest {
    pub plan_id: Uuid,
    pub billing_mode: String,
    pub status: String,
    pub override_reason: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BillingCheckoutRequest {
    pub plan_id: Uuid,
    pub billing_cycle: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BillingCheckoutDto {
    pub invoice_id: Uuid,
    pub amount: String,
    pub currency: String,
    pub status: String,
    pub idempotency_key: String,
}

pub fn require_superadmin(platform_role: Option<&str>) -> AppResult<()> {
    match platform_role {
        Some("SUPERADMIN") => Ok(()),
        _ => Err(AppError::Forbidden(
            "Hanya SUPERADMIN platform yang dapat mengakses operasi ini".to_owned(),
        )),
    }
}

pub fn validate_subscription_override(req: &SubscriptionOverrideRequest) -> AppResult<()> {
    if !VALID_BILLING_MODES.contains(&req.billing_mode.as_str()) {
        return Err(AppError::validation(
            "billing_mode",
            "Mode tagihan harus PAID, TRIAL, atau INTERNAL_COMPED",
        ));
    }
    if !VALID_TENANT_STATUSES.contains(&req.status.as_str()) {
        return Err(AppError::validation(
            "status",
            "Status langganan tidak valid",
        ));
    }
    if req.override_reason.trim().len() < 5 {
        return Err(AppError::validation(
            "override_reason",
            "Alasan override wajib minimal 5 karakter",
        ));
    }
    Ok(())
}

/// Computes server-authoritative checkout amount strictly from plan pricing.
pub fn resolve_checkout_amount(
    billing_cycle: &str,
    monthly_price: Decimal,
    annual_price: Decimal,
) -> AppResult<Decimal> {
    match billing_cycle {
        "MONTHLY" => Ok(monthly_price),
        "ANNUAL" => Ok(annual_price),
        _ => Err(AppError::validation(
            "billing_cycle",
            "Siklus tagihan harus MONTHLY atau ANNUAL",
        )),
    }
}

pub fn validate_idempotency_key(key: &str) -> AppResult<()> {
    if key.trim().len() < 8 {
        return Err(AppError::validation(
            "idempotency_key",
            "Idempotency key wajib minimal 8 karakter",
        ));
    }
    Ok(())
}
