use chrono::{DateTime, Utc};
use craftelist_core::{
    evaluate_dependency_guards, validate_allowed_tier, validate_module_config,
    DependencyEvaluation, ModuleTier,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FeatureModuleDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub description: String,
    pub allowed_tiers: Vec<String>,
    pub is_active: bool,
    pub sort_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlanEntitlementDto {
    pub module_code: String,
    pub module_name: String,
    pub description: String,
    pub allowed_tiers: Vec<String>,
    pub tier: String,
    pub config_json: Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertPlanEntitlementItem {
    pub module_code: String,
    pub tier: String,
    #[serde(default)]
    pub config_json: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdatePlanEntitlementsRequest {
    pub items: Vec<UpsertPlanEntitlementItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResolvedTenantEntitlementDto {
    pub module_code: String,
    pub module_name: String,
    pub description: String,
    pub allowed_tiers: Vec<String>,
    pub plan_tier: String,
    pub active_tier: String,
    pub archived_tiers: Vec<String>,
    pub config: Value,
    pub override_active: bool,
    pub override_reason: Option<String>,
    pub override_expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantDependencyFlagsDto {
    pub active_tempo_po_count: i64,
    pub has_supplier_payment_history: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantEntitlementsOverviewDto {
    pub tenant_id: Uuid,
    pub plan_id: Uuid,
    pub plan_code: String,
    pub plan_name: String,
    pub entitlements: Vec<ResolvedTenantEntitlementDto>,
    pub dependency_flags: TenantDependencyFlagsDto,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertTenantOverrideRequest {
    pub tier: String,
    pub config_json: Option<Value>,
    pub reason: String,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedTenantEntitlements {
    pub plan_id: Uuid,
    pub entitlements: Vec<ResolvedTenantEntitlementDto>,
}

pub fn parse_allowed_tiers(val: &Value) -> Vec<ModuleTier> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| ModuleTier::parse(s).ok())
                .collect()
        })
        .unwrap_or_default()
}

pub fn allowed_tiers_strings(val: &Value) -> Vec<String> {
    parse_allowed_tiers(val)
        .into_iter()
        .map(|t| t.as_str().to_owned())
        .collect()
}

pub fn map_entitlement_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23514") => return AppError::validation("tier", db.message().to_owned()),
            Some("23503") => {
                return AppError::NotFound("Modul atau paket tidak ditemukan".to_owned())
            }
            Some("22P02") => {
                return AppError::validation("tier", "Format tier atau JSON tidak valid")
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub fn validate_entitlement_change(
    module_code: &str,
    allowed_tiers_json: &Value,
    target_tier_str: &str,
    config_json: Option<&Value>,
    flags: &TenantDependencyFlagsDto,
    effective_finance_tier: ModuleTier,
) -> AppResult<(ModuleTier, DependencyEvaluation)> {
    let target_tier = ModuleTier::parse(target_tier_str)
        .map_err(|e| AppError::validation("tier", e.to_string()))?;
    let allowed = parse_allowed_tiers(allowed_tiers_json);
    validate_allowed_tier(target_tier, &allowed)
        .map_err(|e| AppError::validation("tier", e.to_string()))?;
    if let Some(cfg) = config_json {
        validate_module_config(module_code, cfg)
            .map_err(|e| AppError::validation("config_json", e.to_string()))?;
    }
    let eval = evaluate_dependency_guards(
        module_code,
        target_tier,
        flags.active_tempo_po_count,
        flags.has_supplier_payment_history,
        effective_finance_tier,
    );
    Ok((target_tier, eval))
}
