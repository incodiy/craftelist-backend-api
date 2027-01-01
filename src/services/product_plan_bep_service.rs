//! Product Studio 3-layer BEP defaults & server-authoritative preview service (`PRD-F-05`, Enh-13).

use craftelist_core::{
    check_entitlement_access, compute_bep_projection, round_scale4, AccessDecision,
    BepProjectionInput, BepProjectionOutput, ModuleTier, ResolvedEntitlement,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::entitlement_service::resolve_all_tenant_entitlements;
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_opt_dec};
use crate::AppState;

/// Compact CapEx asset option for the Product Studio BEP Payback picker.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BepCapexAssetOptionDto {
    pub id: Uuid,
    pub name: String,
    pub acquisition_cost: String,
    pub target_payback_months: Option<i32>,
}

/// Active recurring fixed-expense item normalized to monthly cost.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BepRecurringItemDto {
    pub id: Uuid,
    pub name: String,
    pub raw_amount: String,
    pub cadence: String,
    pub monthly_amount: String,
}

/// Persistent per-scenario BEP configuration stored in `product_plan_scenarios.bep_config_json`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BepScenarioConfigDto {
    pub monthly_fixed_cost_override: Option<String>,
    pub expense_share_pct: Option<String>,
    pub capital_mode: Option<String>,
    pub selected_capex_ids: Option<Vec<Uuid>>,
    pub manual_capital: Option<String>,
    pub capital_share_pct: Option<String>,
    pub days_per_month: Option<u32>,
    pub daily_target_units: Option<String>,
    pub target_payback_months: Option<String>,
    pub payback_after_fixed_bep: Option<bool>,
}

/// Live DB-sourced defaults for the Product Studio BEP panel (honest entitlement degradation).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BepDefaultsDto {
    pub capex_assets: Vec<BepCapexAssetOptionDto>,
    pub total_capex_cost: String,
    pub recurring_available: bool,
    pub recurring_expenses_monthly: String,
    pub recurring_items: Vec<BepRecurringItemDto>,
    pub recurring_unavailable_reason: Option<String>,
    pub active_product_count: i64,
    pub default_expense_share_pct: String,
    pub default_capital_share_pct: String,
}

/// Request payload for `POST /api/v1/product-plans/bep-preview`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct BepPreviewRequest {
    pub selling_price_unit: String,
    pub hpp_batch_high: String,
    pub variable_cost_per_unit: String,
    pub active_hpp_unit_high: String,
    pub monthly_fixed_cost: String,
    pub expense_share_pct: Option<String>,
    pub capital_amount: String,
    pub capital_share_pct: Option<String>,
    pub daily_target_units: Option<String>,
    pub target_payback_months: Option<String>,
    pub days_per_month: Option<u32>,
    #[serde(default)]
    pub payback_after_fixed_bep: Option<bool>,
}

/// Validates a per-scenario BEP configuration JSON payload before persistence.
pub fn validate_bep_config(cfg: &BepScenarioConfigDto) -> AppResult<serde_json::Value> {
    if let Some(d) = cfg.days_per_month {
        if !(1..=31).contains(&d) {
            return Err(AppError::validation(
                "bep_config_json.days_per_month",
                "Hari kerja per bulan harus antara 1 dan 31",
            ));
        }
    }
    if let Some(mode) = cfg.capital_mode.as_deref() {
        if !matches!(mode, "capex" | "manual") {
            return Err(AppError::validation(
                "bep_config_json.capital_mode",
                "Mode modal BEP harus 'capex' atau 'manual'",
            ));
        }
    }
    for (field, raw) in [
        ("bep_config_json.monthly_fixed_cost_override", cfg.monthly_fixed_cost_override.as_deref()),
        ("bep_config_json.manual_capital", cfg.manual_capital.as_deref()),
        ("bep_config_json.daily_target_units", cfg.daily_target_units.as_deref()),
        ("bep_config_json.target_payback_months", cfg.target_payback_months.as_deref()),
    ] {
        if let Some(s) = raw.filter(|v| !v.trim().is_empty()) {
            let _ = parse_non_neg_dec(field, s)?;
        }
    }
    for (field, raw) in [
        ("bep_config_json.expense_share_pct", cfg.expense_share_pct.as_deref()),
        ("bep_config_json.capital_share_pct", cfg.capital_share_pct.as_deref()),
    ] {
        if let Some(s) = raw.filter(|v| !v.trim().is_empty()) {
            let v = parse_non_neg_dec(field, s)?;
            if v < Decimal::new(1, 2) || v > Decimal::from(100) {
                return Err(AppError::validation(field, "Porsi BEP harus antara 0.01% dan 100%"));
            }
        }
    }
    serde_json::to_value(cfg).map_err(|e| AppError::validation("bep_config_json", e.to_string()))
}

/// Normalizes a recurring expense amount to a monthly equivalent using exact `Decimal` math.
pub fn normalize_recurring_to_monthly(amount: Decimal, cadence: &str) -> Decimal {
    match cadence.trim().to_ascii_uppercase().as_str() {
        "QUARTERLY" => round_scale4(amount / Decimal::from(3)),
        "YEARLY" => round_scale4(amount / Decimal::from(12)),
        _ => round_scale4(amount),
    }
}

/// Loads active `capex_assets` and (only if `FINANCE FULL` is entitled) monthly `recurring_expenses`.
pub async fn load_bep_defaults_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    has_finance_full_read: bool,
) -> AppResult<BepDefaultsDto> {
    let capex_rows: Vec<(Uuid, String, Decimal, Option<i32>)> = sqlx::query_as(
        "SELECT id, name, acquisition_cost, target_payback_months \
         FROM capex_assets \
         WHERE tenant_id = $1 AND deleted_at IS NULL AND status <> 'DISPOSED'::capex_status \
         ORDER BY purchase_date DESC, created_at DESC \
         LIMIT 200",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut total_capex = Decimal::ZERO;
    let capex_assets = capex_rows
        .into_iter()
        .map(|(id, name, cost, target_payback_months)| {
            total_capex += cost;
            BepCapexAssetOptionDto {
                id,
                name,
                acquisition_cost: round_scale4(cost).normalize().to_string(),
                target_payback_months,
            }
        })
        .collect();

    let (active_product_count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM products WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (recurring_available, recurring_monthly, recurring_items, recurring_reason) =
        if has_finance_full_read {
            let rec_rows: Vec<(Uuid, String, Decimal, String)> = sqlx::query_as(
                "SELECT id, name, amount, cadence::text FROM recurring_expenses \
                 WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL \
                 ORDER BY name ASC",
            )
            .bind(tenant_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?;
            let mut sum = Decimal::ZERO;
            let items = rec_rows
                .into_iter()
                .map(|(id, name, amt, cadence)| {
                    let monthly = normalize_recurring_to_monthly(amt, &cadence);
                    sum += monthly;
                    BepRecurringItemDto {
                        id,
                        name,
                        raw_amount: round_scale4(amt).normalize().to_string(),
                        cadence,
                        monthly_amount: monthly.normalize().to_string(),
                    }
                })
                .collect();
            (true, round_scale4(sum), items, None)
        } else {
            (
                false,
                Decimal::ZERO,
                Vec::new(),
                Some(
                    "Memerlukan modul Finance FULL — isi biaya tetap bulanan secara manual atau aktifkan paket."
                        .to_owned(),
                ),
            )
        };

    Ok(BepDefaultsDto {
        capex_assets,
        total_capex_cost: round_scale4(total_capex).normalize().to_string(),
        recurring_available,
        recurring_expenses_monthly: recurring_monthly.normalize().to_string(),
        recurring_items,
        recurring_unavailable_reason: recurring_reason,
        active_product_count,
        default_expense_share_pct: "20".to_owned(),
        default_capital_share_pct: "20".to_owned(),
    })
}

/// Checks whether the tenant may read `FINANCE FULL` records (active or archived read-only).
pub async fn can_read_finance_full(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<bool> {
    let all = resolve_all_tenant_entitlements(state, tenant_id, user_id).await?;
    let Some(dto) = all.into_iter().find(|e| e.module_code == "finance") else {
        return Ok(false);
    };
    let resolved = ResolvedEntitlement {
        active_tier: ModuleTier::parse(&dto.active_tier).unwrap_or(ModuleTier::Off),
        archived_tiers: dto
            .archived_tiers
            .iter()
            .filter_map(|s| ModuleTier::parse(s).ok())
            .collect(),
        config: dto.config,
        override_active: dto.override_active,
    };
    Ok(matches!(
        check_entitlement_access(&resolved, ModuleTier::Full, false),
        AccessDecision::Allow
    ))
}

/// Validates request strings and runs pure Rust 3-layer BEP calculation.
pub fn preview_bep(req: &BepPreviewRequest) -> AppResult<BepProjectionOutput> {
    let default_share = Decimal::from(20);
    let input = BepProjectionInput {
        selling_price_unit: parse_non_neg_dec("selling_price_unit", &req.selling_price_unit)?,
        hpp_batch_high: parse_non_neg_dec("hpp_batch_high", &req.hpp_batch_high)?,
        variable_cost_per_unit: parse_non_neg_dec(
            "variable_cost_per_unit",
            &req.variable_cost_per_unit,
        )?,
        active_hpp_unit_high: parse_non_neg_dec("active_hpp_unit_high", &req.active_hpp_unit_high)?,
        monthly_fixed_cost: parse_non_neg_dec("monthly_fixed_cost", &req.monthly_fixed_cost)?,
        expense_share_pct: parse_opt_dec("expense_share_pct", req.expense_share_pct.as_deref())?
            .unwrap_or(default_share),
        capital_amount: parse_non_neg_dec("capital_amount", &req.capital_amount)?,
        capital_share_pct: parse_opt_dec("capital_share_pct", req.capital_share_pct.as_deref())?
            .unwrap_or(default_share),
        daily_target_units: parse_opt_dec("daily_target_units", req.daily_target_units.as_deref())?,
        target_payback_months: parse_opt_dec(
            "target_payback_months",
            req.target_payback_months.as_deref(),
        )?,
        days_per_month: req.days_per_month,
        payback_after_fixed_bep: req.payback_after_fixed_bep.unwrap_or(false),
    };
    compute_bep_projection(&input).map_err(|e| AppError::validation("bep", e.to_string()))
}
