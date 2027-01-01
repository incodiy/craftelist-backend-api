use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub type IngredientJoinedRow = (
    Uuid,
    Decimal,
    bool,
    bool,
    Option<String>,
    Option<Uuid>,
    String,
    String,
    String,
    Decimal,
    Option<String>,
    Option<Uuid>,
    String,
    Option<Decimal>,
    Uuid,
);

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct RecipeIngredientInput {
    pub inventory_item_id: Uuid,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Default, ToSchema)]
pub struct HppSimulateInput {
    pub recipe_multiplier: Option<String>,
    pub variant_id: Option<Uuid>,
    pub bake_loss_pct: Option<String>,
    #[serde(default)]
    pub substitutions: HashMap<String, Uuid>,
    /// Per-source-item substitutions keyed by source `sku_code` or `inventory_item_id` string.
    #[serde(default)]
    pub line_substitutions: HashMap<String, Uuid>,
    /// Explicit active supplier quote overrides keyed by `inventory_item_id`.
    #[serde(default)]
    pub supplier_price_overrides: HashMap<Uuid, Uuid>,
    pub labor_low_pct: Option<String>,
    pub labor_high_pct: Option<String>,
    pub ops_low_pct: Option<String>,
    pub ops_high_pct: Option<String>,
    pub risk_pct: Option<String>,
    pub profit_low_pct: Option<String>,
    pub profit_high_pct: Option<String>,
    pub custom_selling_price: Option<String>,
    pub avg_order_qty: Option<i32>,
    pub lookback_days: Option<i32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ExpandedLineDto {
    pub item_code: String,
    pub item_name: String,
    pub kind: String,
    pub total_qty: String,
    pub effective_unit_cost: String,
    pub batch_cost: String,
    pub weight_grams: String,
    pub share_pct: String,
    pub cost_source: String,
    pub supplier_label: Option<String>,
    pub substituted_from: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HppCostDriverDto {
    pub item_code: String,
    pub item_name: String,
    pub batch_cost: String,
    pub share_pct: String,
    pub cheapest_unit_cost: String,
    pub potential_saving_batch: String,
    pub cheapest_label: Option<String>,
    pub cheapest_moq_pack_qty: Option<String>,
    pub cheapest_is_substitution: bool,
    pub cheapest_moq_exceeds_batch: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HppChannelPreviewDto {
    pub provider: String,
    pub channel_code: String,
    pub label: String,
    pub bearer: String,
    pub avg_order_qty: i32,
    pub fee_per_order: String,
    pub fee_per_unit_merchant: String,
    pub net_profit_unit_low_after_fee: String,
    pub net_profit_unit_high_after_fee: String,
    pub net_margin_pct_low_after_fee: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct HppSimulationDto {
    pub sku_code: String,
    pub active_recipe_multiplier: String,
    pub effective_yield_qty: String,
    pub bake_loss_pct_used: String,
    pub direct_cogs_batch: String,
    pub ingredients_subtotal: String,
    pub packaging_subtotal: String,
    pub labor_low: String,
    pub labor_high: String,
    pub ops_low: String,
    pub ops_high: String,
    pub risk_cost: String,
    pub hpp_murni_batch_low: String,
    pub hpp_murni_batch_high: String,
    pub hpp_murni_low_unit: String,
    pub hpp_murni_high_unit: String,
    pub hpp_murni_unit_low_rounded: String,
    pub hpp_murni_unit_high_rounded: String,
    pub recommended_price_low: String,
    pub recommended_price_high: String,
    pub benchmark_price_unit: String,
    pub benchmark_margin_pct: String,
    pub active_selling_price_low: String,
    pub price_not_set: bool,
    pub selected_variant_id: Option<Uuid>,
    pub selected_variant_name: Option<String>,
    pub total_revenue_low: String,
    pub net_profit_batch_low: String,
    pub net_profit_unit_low: String,
    pub net_profit_unit_high: String,
    pub net_profit_unit_low_rounded: String,
    pub net_margin_pct_low: String,
    pub profit_unit_conservative_low: String,
    pub profit_unit_optimistic_high: String,
    pub margin_pct_conservative_low: String,
    pub margin_pct_optimistic_high: String,
    pub take_home_pay_batch_low: String,
    pub take_home_unit_low_rounded: String,
    pub raw_weight_batch_grams: String,
    pub baked_weight_batch_grams: String,
    pub net_weight_grams_per_unit: String,
    pub cost_per_100g_active: String,
    pub negative_margin_warning: bool,
    pub baseline_hpp_unit_low: String,
    pub baseline_hpp_unit_high: String,
    pub baseline_profit_unit_conservative: String,
    pub baseline_margin_pct_conservative: String,
    pub best_case_hpp_unit_low: String,
    pub worst_case_hpp_unit_high: String,
    pub best_case_reasons: Vec<String>,
    pub worst_case_reasons: Vec<String>,
    pub cost_drivers: Vec<HppCostDriverDto>,
    pub active_channel_count: usize,
    pub channel_preview_status: String,
    pub channel_preview_basis_price: String,
    pub channel_previews: Vec<HppChannelPreviewDto>,
    pub missing_cost_warnings: Vec<String>,
    pub skipped_candidate_warnings: Vec<String>,
    pub expanded_lines: Vec<ExpandedLineDto>,
}

pub fn parse_dec(field: &'static str, raw: &str) -> AppResult<Decimal> {
    Decimal::from_str(raw.trim())
        .map_err(|_| AppError::validation(field, "Format angka desimal tidak valid"))
}

pub fn parse_opt_dec(field: &'static str, raw: Option<&str>) -> AppResult<Option<Decimal>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => Ok(Some(parse_dec(field, v)?)),
        None => Ok(None),
    }
}

pub fn parse_non_neg_dec(field: &'static str, raw: &str) -> AppResult<Decimal> {
    let val = parse_dec(field, raw)?;
    if val < Decimal::ZERO {
        return Err(AppError::validation(field, "Nilai tidak boleh negatif"));
    }
    Ok(val)
}

pub fn parse_pos_dec(field: &'static str, raw: &str) -> AppResult<Decimal> {
    let val = parse_dec(field, raw)?;
    if val <= Decimal::ZERO {
        return Err(AppError::validation(field, "Nilai harus lebih dari 0"));
    }
    Ok(val)
}

pub fn parse_pct(field: &'static str, raw: Option<&str>, fallback: Decimal) -> AppResult<Decimal> {
    let val = parse_opt_dec(field, raw)?.unwrap_or(fallback);
    if val < Decimal::ZERO || val > Decimal::from(1000) {
        return Err(AppError::validation(
            field,
            "Persentase harus berada di rentang 0 hingga 1000",
        ));
    }
    Ok(val)
}

/// Validates overhead percentage ranges (`>= 0` and `low <= high`; `profit_high <= 1000`).
pub fn validate_overhead_bounds(
    labor_low: Decimal,
    labor_high: Decimal,
    ops_low: Decimal,
    ops_high: Decimal,
    risk: Decimal,
    profit_low: Decimal,
    profit_high: Decimal,
) -> AppResult<()> {
    if labor_high < labor_low {
        return Err(AppError::validation(
            "labor_high_pct",
            "Tenaga High (%) tidak boleh lebih kecil dari Tenaga Low (%)",
        ));
    }
    if ops_high < ops_low {
        return Err(AppError::validation(
            "ops_high_pct",
            "Ops High (%) tidak boleh lebih kecil dari Ops Low (%)",
        ));
    }
    if risk < Decimal::ZERO {
        return Err(AppError::validation("risk_pct", "Risiko (%) tidak boleh negatif"));
    }
    if profit_high < profit_low {
        return Err(AppError::validation(
            "profit_high_pct",
            "Profit High (%) tidak boleh lebih kecil dari Profit Low (%)",
        ));
    }
    Ok(())
}

pub fn map_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db_err) = err {
        match db_err.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Data duplikat sudah terdaftar".to_owned());
            }
            Some("23503") => {
                return AppError::validation(
                    "reference_id",
                    "Referensi data tidak ditemukan atau masih terikat",
                );
            }
            Some("23514") => {
                return AppError::validation("constraint", "Input melanggar aturan validasi data");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub fn infer_weight_grams_per_unit(unit_code: &str, is_packaging: bool) -> Decimal {
    craftelist_core::resolve_weight_grams_per_unit(None, unit_code, is_packaging).0
}

/// Enforces max 1-level SUB_RECIPE depth in both directions and rejects self-reference.
pub async fn validate_recipe_ingredients_depth(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    output_item_id: Uuid,
    output_item_type: &str,
    ingredients: &[RecipeIngredientInput],
) -> AppResult<()> {
    if ingredients.is_empty() {
        return Err(AppError::validation(
            "ingredients",
            "Minimal 1 bahan resep wajib diisi",
        ));
    }
    let mut seen = HashSet::with_capacity(ingredients.len());
    for ing in ingredients {
        if ing.inventory_item_id == output_item_id {
            return Err(AppError::validation(
                "ingredients",
                "Resep tidak boleh mereferensikan item output-nya sendiri sebagai bahan",
            ));
        }
        if !seen.insert(ing.inventory_item_id) {
            return Err(AppError::validation(
                "ingredients",
                "Bahan duplikat ditemukan dalam satu resep",
            ));
        }
        parse_non_neg_dec("qty_per_base_recipe", &ing.qty_per_base_recipe)?;
        let item_type: Option<(String,)> = sqlx::query_as(
            "SELECT item_type::text FROM inventory_items \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(ing.inventory_item_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let Some((t,)) = item_type else {
            return Err(AppError::validation(
                "inventory_item_id",
                "Bahan persediaan tidak ditemukan pada tenant ini",
            ));
        };
        if t == "SUB_RECIPE" {
            if output_item_type == "SUB_RECIPE" {
                return Err(AppError::validation(
                    "ingredients",
                    "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
                ));
            }
            let child_has_sub: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM recipes r \
                 JOIN recipe_ingredients ri ON ri.recipe_id = r.id AND ri.tenant_id = r.tenant_id AND ri.deleted_at IS NULL \
                 JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
                 WHERE r.tenant_id = $1 AND r.output_inventory_item_id = $2 \
                   AND r.is_active = true AND r.deleted_at IS NULL \
                   AND ii.item_type = 'SUB_RECIPE'",
            )
            .bind(tenant_id)
            .bind(ing.inventory_item_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;
            if child_has_sub.0 > 0 {
                return Err(AppError::validation(
                    "ingredients",
                    "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
                ));
            }
        }
    }
    Ok(())
}

pub fn norm_opt_str(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}
