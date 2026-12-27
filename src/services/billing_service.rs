use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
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
    pub max_monthly_transactions: i32,
    pub monthly_price: String,
    pub annual_price: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BillingPlanDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub max_monthly_transactions: i32,
    pub monthly_price: String,
    pub annual_price: String,
    pub white_label_enabled: bool,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubscriptionDetailDto {
    pub subscription_id: Uuid,
    pub plan_id: Uuid,
    pub plan_code: String,
    pub plan_name: String,
    pub billing_mode: String,
    pub billing_cycle: String,
    pub status: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub max_monthly_transactions: i32,
    pub monthly_price: String,
    pub annual_price: String,
    pub white_label_enabled: bool,
    pub active_outlets: i64,
    pub active_users: i64,
    pub current_period_start: DateTime<Utc>,
    pub current_period_end: Option<DateTime<Utc>>,
    pub grace_until: Option<DateTime<Utc>>,
    pub override_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubscriptionInvoiceDto {
    pub id: Uuid,
    pub invoice_no: String,
    pub plan_id: Option<Uuid>,
    pub plan_code: Option<String>,
    pub plan_name: Option<String>,
    pub billing_cycle: String,
    pub amount: String,
    pub currency: String,
    pub status: String,
    pub provider: Option<String>,
    pub provider_ref: Option<String>,
    pub idempotency_key: String,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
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
    pub invoice_no: String,
    pub plan_id: Uuid,
    pub plan_code: String,
    pub plan_name: String,
    pub billing_cycle: String,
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

/// Prevents zero-value checkout on free/trial/internal-comped plans.
pub fn validate_checkout_amount_positive(amount: Decimal) -> AppResult<()> {
    if amount <= Decimal::ZERO {
        return Err(AppError::validation(
            "plan_id",
            "Paket gratis/internal tidak dapat di-checkout. Pilih paket berbayar.",
        ));
    }
    Ok(())
}

/// Returns renewal duration in days for paid SaaS billing cycles.
pub fn compute_renewal_days(billing_cycle: &str) -> i64 {
    if billing_cycle.eq_ignore_ascii_case("ANNUAL") {
        365
    } else {
        30
    }
}

/// Verifies optional webhook amount against stored server-authoritative invoice amount.
pub fn verify_webhook_amount(expected: Decimal, supplied: Option<Decimal>) -> AppResult<()> {
    if let Some(amt) = supplied {
        if amt != expected {
            return Err(AppError::validation(
                "amount",
                "Nominal webhook tidak sesuai dengan nilai tagihan invoice",
            ));
        }
    }
    Ok(())
}

pub fn validate_plan_creation(
    code: &str,
    name: &str,
    max_outlets: i32,
    max_users: i32,
    max_monthly_transactions: i32,
    monthly_price: Decimal,
    annual_price: Decimal,
) -> AppResult<()> {
    if code.trim().is_empty() || name.trim().is_empty() {
        return Err(AppError::validation(
            "code",
            "Kode dan nama paket wajib diisi",
        ));
    }
    if max_outlets < 0 || max_users < 0 || max_monthly_transactions < 0 {
        return Err(AppError::validation(
            "max_outlets",
            "Kuota paket tidak boleh bernilai negatif",
        ));
    }
    if monthly_price < Decimal::ZERO || annual_price < Decimal::ZERO {
        return Err(AppError::validation(
            "monthly_price",
            "Harga paket tidak boleh bernilai negatif",
        ));
    }
    Ok(())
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

pub fn map_billing_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Data tagihan atau kode paket sudah ada".to_owned());
            }
            Some("23503") => {
                return AppError::validation("plan_id", "Referensi paket atau langganan tidak valid");
            }
            Some("22P02") => {
                return AppError::validation("billing_cycle", "Format input tagihan tidak valid");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub async fn insert_billing_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Option<Uuid>,
    action: &str,
    entity_table: &str,
    entity_id: Uuid,
    metadata: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
         (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, $5, $6, 'ALLOW'::audit_result, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(entity_table)
    .bind(entity_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_billing_db_err)?;
    Ok(())
}
