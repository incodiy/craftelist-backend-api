use sqlx::{Postgres, Transaction};

use craftelist_api::error::AppResult;

/// Ensures every active `subscription_plans` row has complete default `plan_entitlements`
/// rows for all active `feature_modules` (`ADR-022`, idempotent & double-run safe).
pub async fn seed_default_plan_entitlements(tx: &mut Transaction<'_, Postgres>) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO plan_entitlements (id, plan_id, module_code, tier, config_json) \
         SELECT \
           gen_random_uuid(), sp.id, fm.code, \
           CASE \
             WHEN fm.code = 'white_label' THEN (CASE WHEN sp.white_label_enabled THEN 'FULL' ELSE 'OFF' END)::module_tier \
             WHEN fm.code = 'hr' THEN (CASE upper(sp.code) WHEN 'ENTERPRISE' THEN 'FULL' WHEN 'GROWTH' THEN 'LITE' WHEN 'PRO' THEN 'LITE' ELSE 'OFF' END)::module_tier \
             WHEN fm.code = 'finance' THEN (CASE upper(sp.code) WHEN 'ENTERPRISE' THEN 'FULL' WHEN 'PRO' THEN 'FULL' ELSE 'LITE' END)::module_tier \
             WHEN fm.code = 'reporting' THEN (CASE upper(sp.code) WHEN 'ENTERPRISE' THEN 'FULL' WHEN 'PRO' THEN 'FULL' WHEN 'GROWTH' THEN 'FULL' ELSE 'LITE' END)::module_tier \
             WHEN fm.code = 'multi_level_bom' THEN (CASE upper(sp.code) WHEN 'ENTERPRISE' THEN 'FULL' ELSE 'OFF' END)::module_tier \
             ELSE 'OFF'::module_tier \
           END, \
           CASE \
             WHEN fm.code = 'hr' AND upper(sp.code) = 'ENTERPRISE' THEN '{\"kiosk_mode_enabled\":true,\"dual_approval_payroll\":true,\"max_employees\":null,\"allow_ter_payroll\":true,\"allow_leave_overtime\":true}'::jsonb \
             WHEN fm.code = 'hr' AND upper(sp.code) IN ('GROWTH','PRO') THEN '{\"kiosk_mode_enabled\":true,\"dual_approval_payroll\":false,\"max_employees\":15,\"allow_ter_payroll\":false,\"allow_leave_overtime\":false}'::jsonb \
             WHEN fm.code = 'finance' AND upper(sp.code) IN ('ENTERPRISE','PRO') THEN '{\"allow_gl\":true,\"allow_b2b_ar\":true,\"allow_gateway_reconciliation\":true,\"allow_capex_depreciation\":true,\"allow_year_end_closing\":true}'::jsonb \
             WHEN fm.code = 'finance' THEN '{\"allow_gl\":false,\"allow_b2b_ar\":false,\"allow_gateway_reconciliation\":false,\"allow_capex_depreciation\":false,\"allow_year_end_closing\":false}'::jsonb \
             WHEN fm.code = 'reporting' AND upper(sp.code) IN ('ENTERPRISE','PRO','GROWTH') THEN '{\"max_range_days\":null,\"allow_multi_outlet_compare\":true,\"allow_pdf_async\":true,\"allow_schedules\":true,\"allow_enterprise_reports\":true}'::jsonb \
             WHEN fm.code = 'reporting' THEN '{\"max_range_days\":90,\"allow_multi_outlet_compare\":false,\"allow_pdf_async\":false,\"allow_schedules\":false,\"allow_enterprise_reports\":false}'::jsonb \
             WHEN fm.code = 'white_label' AND sp.white_label_enabled THEN '{\"custom_domain_enabled\":true,\"hide_powered_by\":true}'::jsonb \
             WHEN fm.code = 'white_label' THEN '{\"custom_domain_enabled\":false,\"hide_powered_by\":false}'::jsonb \
             WHEN fm.code = 'multi_level_bom' AND upper(sp.code) = 'ENTERPRISE' THEN '{\"max_nesting_depth\":5}'::jsonb \
             WHEN fm.code = 'multi_level_bom' THEN '{\"max_nesting_depth\":1}'::jsonb \
             ELSE '{}'::jsonb \
           END \
         FROM subscription_plans sp \
         CROSS JOIN feature_modules fm \
         WHERE sp.deleted_at IS NULL AND fm.is_active = TRUE \
         ON CONFLICT (plan_id, module_code) DO NOTHING",
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}
