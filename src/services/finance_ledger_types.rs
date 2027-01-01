//! Shared DTOs, filters, validation helpers, and payload fingerprinting for Cash Ledger (`Enh-26`).

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerEntryDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub expense_category_id: Option<Uuid>,
    pub expense_category_code: Option<String>,
    pub expense_category_name: Option<String>,
    pub allocation: String,
    pub direction: String,
    pub entry_kind: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub occurred_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub ref_table: Option<String>,
    pub ref_id: Option<Uuid>,
    pub notes: Option<String>,
    pub idempotency_key: String,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub reversal_of_id: Option<Uuid>,
    pub reversed_by_id: Option<Uuid>,
    pub reversal_reason: Option<String>,
    pub is_reversed: bool,
    pub proof_asset_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCashLedgerRequest {
    pub outlet_id: Option<Uuid>,
    pub expense_category_id: Option<Uuid>,
    pub allocation: String,
    pub direction: String,
    pub entry_kind: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub occurred_at: DateTime<Utc>,
    pub notes: Option<String>,
    pub proof_asset_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReverseCashLedgerRequest {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerDailyPointDto {
    pub date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub cash_in_biz: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub cash_out_biz: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerKindBreakdownDto {
    pub entry_kind: String,
    pub allocation: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_amount: Decimal,
    pub tx_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerCategoryBreakdownDto {
    pub expense_category_id: Option<Uuid>,
    pub category_code: Option<String>,
    pub category_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_amount: Decimal,
    pub tx_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerSummaryDto {
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_in_biz: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_out_biz: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_cash_biz: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub opex_pnl_net: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub payroll_pnl_net: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub supplier_payment_net: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub capex_out_net: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_deposit_in_net: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub personal_out_net: Option<Decimal>,
    pub personal_visible: bool,
    pub total_entries: i64,
    pub reversed_count: i64,
    pub daily_series: Vec<CashLedgerDailyPointDto>,
    pub by_kind: Vec<CashLedgerKindBreakdownDto>,
    pub by_category: Vec<CashLedgerCategoryBreakdownDto>,
}

#[derive(Debug, Clone, Default)]
pub struct CashLedgerScope {
    pub allow_pribadi: bool,
    /// When `true`, strictly restrict to `outlet_id = ANY(allowed_outlet_ids)` (never `NULL`).
    pub enforce_outlet_scope: bool,
    pub allowed_outlet_ids: Vec<Uuid>,
}

#[derive(Debug, Clone)]
pub struct CashLedgerFilter {
    pub allocation: Option<String>,
    pub direction: Option<String>,
    pub entry_kind: Option<String>,
    pub expense_category_id: Option<Uuid>,
    pub outlet_id: Option<Uuid>,
    pub search: Option<String>,
    pub include_reversed: bool,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub scope: CashLedgerScope,
    pub page: i64,
    pub per_page: i64,
}

pub fn validate_allocation(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "BISNIS" => Ok("BISNIS"),
        "PRIBADI" => Ok("PRIBADI"),
        _ => Err(AppError::validation(
            "allocation",
            "Alokasi kas wajib dipilih: BISNIS atau PRIBADI (SP-07)",
        )),
    }
}

pub fn validate_direction(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "IN" => Ok("IN"),
        "OUT" => Ok("OUT"),
        _ => Err(AppError::validation(
            "direction",
            "Arah arus kas harus IN atau OUT",
        )),
    }
}

pub fn validate_entry_kind(raw: &str) -> AppResult<&'static str> {
    craftelist_core::lookup_cash_entry_rule(raw)
        .map(|r| r.entry_kind)
        .ok_or_else(|| AppError::validation("entry_kind", "Jenis entri kas tidak valid"))
}

pub fn compute_cash_payload_hash(
    req: &CreateCashLedgerRequest,
    norm_alloc: &str,
    norm_dir: &str,
    norm_kind: &str,
    rounded_amt: Decimal,
    clean_notes: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    let canonical = format!(
        "{:?}|{:?}|{}|{}|{}|{}|{}|{:?}|{:?}",
        req.outlet_id,
        req.expense_category_id,
        norm_alloc,
        norm_dir,
        norm_kind,
        round_scale4(rounded_amt),
        req.occurred_at.timestamp(),
        clean_notes,
        req.proof_asset_id
    );
    hasher.update(canonical.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn escape_ilike(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len() + 4);
    for ch in trimmed.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    format!("%{out}%")
}
