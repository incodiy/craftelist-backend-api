-- 0031_entitlements_and_rbac_roles.up.sql
-- Craftelist PostgreSQL 16 — Wave A1: Dynamic Feature Entitlements (ADR-022, PRD-F-34) & RBAC 8 Roles (ADR-024)
-- IMPORTANT: ALTER TYPE ... ADD VALUE statements run outside explicit transaction blocks and are NOT
-- referenced by DML in this migration (PostgreSQL 16 safety requirement).

ALTER TYPE tenant_member_role ADD VALUE IF NOT EXISTS 'HR_ADMIN';
ALTER TYPE tenant_member_role ADD VALUE IF NOT EXISTS 'FINANCE_ADMIN';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'module_tier') THEN
        CREATE TYPE module_tier AS ENUM ('OFF', 'LITE', 'FULL');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'module_usage_tier') THEN
        CREATE TYPE module_usage_tier AS ENUM ('LITE', 'FULL');
    END IF;
END $$;

-- 1. Global catalog of configurable feature modules
CREATE TABLE IF NOT EXISTS feature_modules (
    id UUID PRIMARY KEY,
    code VARCHAR(40) NOT NULL UNIQUE,
    name VARCHAR(120) NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    allowed_tiers JSONB NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    sort_order INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT chk_feature_modules_allowed_tiers_array CHECK (jsonb_typeof(allowed_tiers) = 'array')
);

DROP TRIGGER IF EXISTS trg_feature_modules_updated_at ON feature_modules;
CREATE TRIGGER trg_feature_modules_updated_at
    BEFORE UPDATE ON feature_modules
    FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 2. Default tier & typed config JSON per SaaS plan
CREATE TABLE IF NOT EXISTS plan_entitlements (
    id UUID PRIMARY KEY,
    plan_id UUID NOT NULL REFERENCES subscription_plans(id) ON DELETE RESTRICT,
    module_code VARCHAR(40) NOT NULL REFERENCES feature_modules(code) ON DELETE RESTRICT,
    tier module_tier NOT NULL DEFAULT 'OFF',
    config_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_plan_entitlements_plan_module UNIQUE (plan_id, module_code),
    CONSTRAINT chk_plan_entitlements_config_object CHECK (jsonb_typeof(config_json) = 'object')
);
CREATE INDEX IF NOT EXISTS idx_plan_entitlements_plan_id ON plan_entitlements (plan_id);
CREATE INDEX IF NOT EXISTS idx_plan_entitlements_module_code ON plan_entitlements (module_code);

DROP TRIGGER IF EXISTS trg_plan_entitlements_updated_at ON plan_entitlements;
CREATE TRIGGER trg_plan_entitlements_updated_at
    BEFORE UPDATE ON plan_entitlements
    FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 3. Per-tenant override (Superadmin mutable, Tenant read-only RLS)
CREATE TABLE IF NOT EXISTS tenant_entitlement_overrides (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    module_code VARCHAR(40) NOT NULL REFERENCES feature_modules(code) ON DELETE RESTRICT,
    tier module_tier NOT NULL,
    config_json JSONB NULL,
    reason TEXT NOT NULL,
    override_by_user_id UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    expires_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_tenant_entitlement_overrides UNIQUE (tenant_id, module_code),
    CONSTRAINT chk_tenant_override_reason_len CHECK (char_length(trim(reason)) >= 5),
    CONSTRAINT chk_tenant_override_config_object CHECK (config_json IS NULL OR jsonb_typeof(config_json) = 'object')
);
CREATE INDEX IF NOT EXISTS idx_tenant_ent_ov_tenant_id ON tenant_entitlement_overrides (tenant_id);
CREATE INDEX IF NOT EXISTS idx_tenant_ent_ov_module_code ON tenant_entitlement_overrides (module_code);
CREATE INDEX IF NOT EXISTS idx_tenant_ent_ov_actor ON tenant_entitlement_overrides (override_by_user_id);

DROP TRIGGER IF EXISTS trg_tenant_ent_ov_updated_at ON tenant_entitlement_overrides;
CREATE TRIGGER trg_tenant_ent_ov_updated_at
    BEFORE UPDATE ON tenant_entitlement_overrides
    FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 4. Lightweight historical usage marker (prevents mass SELECT EXISTS on cache miss)
CREATE TABLE IF NOT EXISTS tenant_module_usage (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    module_code VARCHAR(40) NOT NULL REFERENCES feature_modules(code) ON DELETE RESTRICT,
    tier_level module_usage_tier NOT NULL,
    has_historical_data BOOLEAN NOT NULL DEFAULT TRUE,
    first_used_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, module_code, tier_level)
);
CREATE INDEX IF NOT EXISTS idx_tenant_module_usage_module ON tenant_module_usage (module_code);

DROP TRIGGER IF EXISTS trg_tenant_module_usage_updated_at ON tenant_module_usage;
CREATE TRIGGER trg_tenant_module_usage_updated_at
    BEFORE UPDATE ON tenant_module_usage
    FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 5. DB-level invariant: tier must belong to feature_modules.allowed_tiers
CREATE OR REPLACE FUNCTION validate_entitlement_tier_allowed()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_allowed JSONB;
BEGIN
    SELECT allowed_tiers INTO v_allowed
    FROM feature_modules
    WHERE code = NEW.module_code;

    IF v_allowed IS NULL THEN
        RAISE EXCEPTION 'feature_module % tidak ditemukan', NEW.module_code
            USING ERRCODE = '23503';
    END IF;

    IF NOT (v_allowed ? NEW.tier::text) THEN
        RAISE EXCEPTION 'tier % tidak diizinkan untuk modul % (allowed: %)',
            NEW.tier::text, NEW.module_code, v_allowed::text
            USING ERRCODE = '23514';
    END IF;

    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_plan_entitlements_tier_check ON plan_entitlements;
CREATE TRIGGER trg_plan_entitlements_tier_check
    BEFORE INSERT OR UPDATE ON plan_entitlements
    FOR EACH ROW EXECUTE FUNCTION validate_entitlement_tier_allowed();

DROP TRIGGER IF EXISTS trg_tenant_override_tier_check ON tenant_entitlement_overrides;
CREATE TRIGGER trg_tenant_override_tier_check
    BEFORE INSERT OR UPDATE ON tenant_entitlement_overrides
    FOR EACH ROW EXECUTE FUNCTION validate_entitlement_tier_allowed();

-- 6. Zero-trust SECURITY DEFINER dependency flag helper for Platform Superadmin
-- Superadmin keeps ZERO raw SELECT access to tenant purchase_orders / supplier_payments / HR / GL tables.
CREATE OR REPLACE FUNCTION get_tenant_dependency_flags(p_tenant_id UUID)
RETURNS TABLE(active_tempo_po_count BIGINT, has_supplier_payment_history BOOLEAN)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT
        COALESCE((
            SELECT COUNT(*)::BIGINT
            FROM purchase_orders po
            WHERE po.tenant_id = p_tenant_id
              AND po.deleted_at IS NULL
              AND po.status <> 'CANCELLED'
              AND po.payment_status IN ('TEMPO', 'PARTIAL')
        ), 0::BIGINT) AS active_tempo_po_count,
        EXISTS(
            SELECT 1
            FROM supplier_payments sp
            WHERE sp.tenant_id = p_tenant_id
        ) AS has_supplier_payment_history;
$$;

REVOKE ALL ON FUNCTION get_tenant_dependency_flags(UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION get_tenant_dependency_flags(UUID) TO craftelist_role_superadmin;

-- 7. Seed global feature_modules catalog (idempotent)
INSERT INTO feature_modules (id, code, name, description, allowed_tiers, is_active, sort_order)
VALUES
    ('01950000-0000-7000-8000-000000000101', 'hr', 'SDM & Karyawan', 'Manajemen karyawan, shift, mode kiosk absensi, cuti/lembur, kasbon, dan payroll Indonesia (BPJS & PPh 21 TER).', '["OFF","LITE","FULL"]'::jsonb, TRUE, 1),
    ('01950000-0000-7000-8000-000000000102', 'finance', 'Keuangan & Akuntansi', 'Buku kas BISNIS/PRIBADI, utang supplier, CapEx, serta akuntansi double-entry GL, piutang B2B, dan rekonsiliasi gateway.', '["OFF","LITE","FULL"]'::jsonb, TRUE, 2),
    ('01950000-0000-7000-8000-000000000103', 'reporting', 'Laporan & Analitik', 'Pusat laporan operasional, ekspor sinkron CSV/XLSX (LITE), hingga analitik lintas outlet, PDF async, dan jadwal distribusi aman (FULL).', '["OFF","LITE","FULL"]'::jsonb, TRUE, 3),
    ('01950000-0000-7000-8000-000000000104', 'white_label', 'White-Label & Custom Domain', 'Menghapus label Craftelist pada storefront dan mengaktifkan custom domain merek tenant.', '["OFF","FULL"]'::jsonb, TRUE, 4),
    ('01950000-0000-7000-8000-000000000105', 'multi_level_bom', 'Resep Multi-Level (BOM)', 'Mengizinkan komposisi sub-resep bertingkat lebih dari 1 level untuk produksi kompleks.', '["OFF","FULL"]'::jsonb, TRUE, 5)
ON CONFLICT (code) DO UPDATE SET
    name = EXCLUDED.name,
    description = EXCLUDED.description,
    allowed_tiers = EXCLUDED.allowed_tiers,
    sort_order = EXCLUDED.sort_order,
    updated_at = NOW();

-- 8. Backfill plan_entitlements for existing subscription_plans (including white_label_enabled)
INSERT INTO plan_entitlements (id, plan_id, module_code, tier, config_json)
SELECT
    gen_random_uuid(),
    sp.id,
    fm.code,
    CASE
        WHEN fm.code = 'white_label' THEN
            (CASE WHEN sp.white_label_enabled THEN 'FULL' ELSE 'OFF' END)::module_tier
        WHEN fm.code = 'hr' THEN
            (CASE upper(sp.code)
                WHEN 'ENTERPRISE' THEN 'FULL'
                WHEN 'GROWTH' THEN 'LITE'
                WHEN 'PRO' THEN 'LITE'
                ELSE 'OFF'
            END)::module_tier
        WHEN fm.code = 'finance' THEN
            (CASE upper(sp.code)
                WHEN 'ENTERPRISE' THEN 'FULL'
                WHEN 'PRO' THEN 'FULL'
                ELSE 'LITE'
            END)::module_tier
        WHEN fm.code = 'reporting' THEN
            (CASE upper(sp.code)
                WHEN 'ENTERPRISE' THEN 'FULL'
                WHEN 'PRO' THEN 'FULL'
                WHEN 'GROWTH' THEN 'FULL'
                ELSE 'LITE'
            END)::module_tier
        WHEN fm.code = 'multi_level_bom' THEN
            (CASE upper(sp.code)
                WHEN 'ENTERPRISE' THEN 'FULL'
                ELSE 'OFF'
            END)::module_tier
        ELSE 'OFF'::module_tier
    END,
    CASE
        WHEN fm.code = 'hr' AND upper(sp.code) = 'ENTERPRISE' THEN
            '{"kiosk_mode_enabled":true,"dual_approval_payroll":true,"max_employees":null,"allow_ter_payroll":true,"allow_leave_overtime":true}'::jsonb
        WHEN fm.code = 'hr' AND upper(sp.code) IN ('GROWTH','PRO') THEN
            '{"kiosk_mode_enabled":true,"dual_approval_payroll":false,"max_employees":15,"allow_ter_payroll":false,"allow_leave_overtime":false}'::jsonb
        WHEN fm.code = 'finance' AND upper(sp.code) IN ('ENTERPRISE','PRO') THEN
            '{"allow_gl":true,"allow_b2b_ar":true,"allow_gateway_reconciliation":true,"allow_capex_depreciation":true,"allow_year_end_closing":true}'::jsonb
        WHEN fm.code = 'finance' THEN
            '{"allow_gl":false,"allow_b2b_ar":false,"allow_gateway_reconciliation":false,"allow_capex_depreciation":false,"allow_year_end_closing":false}'::jsonb
        WHEN fm.code = 'reporting' AND upper(sp.code) IN ('ENTERPRISE','PRO','GROWTH') THEN
            '{"max_range_days":null,"allow_multi_outlet_compare":true,"allow_pdf_async":true,"allow_schedules":true,"allow_enterprise_reports":true}'::jsonb
        WHEN fm.code = 'reporting' THEN
            '{"max_range_days":90,"allow_multi_outlet_compare":false,"allow_pdf_async":false,"allow_schedules":false,"allow_enterprise_reports":false}'::jsonb
        WHEN fm.code = 'white_label' AND sp.white_label_enabled THEN
            '{"custom_domain_enabled":true,"hide_powered_by":true}'::jsonb
        WHEN fm.code = 'white_label' THEN
            '{"custom_domain_enabled":false,"hide_powered_by":false}'::jsonb
        WHEN fm.code = 'multi_level_bom' AND upper(sp.code) = 'ENTERPRISE' THEN
            '{"max_nesting_depth":5}'::jsonb
        WHEN fm.code = 'multi_level_bom' THEN
            '{"max_nesting_depth":1}'::jsonb
        ELSE '{}'::jsonb
    END
FROM subscription_plans sp
CROSS JOIN feature_modules fm
WHERE sp.deleted_at IS NULL
ON CONFLICT (plan_id, module_code) DO NOTHING;

-- 9. RLS & Least-Privilege Grants (fail-closed)
REVOKE ALL ON feature_modules, plan_entitlements, tenant_entitlement_overrides, tenant_module_usage
    FROM PUBLIC, craftelist_app_router;

GRANT SELECT ON feature_modules TO craftelist_role_tenant, craftelist_role_superadmin, craftelist_role_worker, craftelist_role_auth;
GRANT INSERT, UPDATE ON feature_modules TO craftelist_role_superadmin;

GRANT SELECT ON plan_entitlements TO craftelist_role_tenant, craftelist_role_superadmin, craftelist_role_worker, craftelist_role_auth;
GRANT INSERT, UPDATE, DELETE ON plan_entitlements TO craftelist_role_superadmin;

ALTER TABLE tenant_entitlement_overrides ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_entitlement_overrides FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS superadmin_manage_overrides ON tenant_entitlement_overrides;
CREATE POLICY superadmin_manage_overrides ON tenant_entitlement_overrides
    FOR ALL TO craftelist_role_superadmin
    USING (true)
    WITH CHECK (true);

DROP POLICY IF EXISTS tenant_read_own_overrides ON tenant_entitlement_overrides;
CREATE POLICY tenant_read_own_overrides ON tenant_entitlement_overrides
    FOR SELECT TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS worker_read_tenant_overrides ON tenant_entitlement_overrides;
CREATE POLICY worker_read_tenant_overrides ON tenant_entitlement_overrides
    FOR SELECT TO craftelist_role_worker
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

GRANT SELECT, INSERT, UPDATE, DELETE ON tenant_entitlement_overrides TO craftelist_role_superadmin;
GRANT SELECT ON tenant_entitlement_overrides TO craftelist_role_tenant, craftelist_role_worker;

ALTER TABLE tenant_module_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_module_usage FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation_module_usage ON tenant_module_usage;
CREATE POLICY tenant_isolation_module_usage ON tenant_module_usage
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS superadmin_read_module_usage ON tenant_module_usage;
CREATE POLICY superadmin_read_module_usage ON tenant_module_usage
    FOR SELECT TO craftelist_role_superadmin
    USING (true);

GRANT SELECT, INSERT, UPDATE ON tenant_module_usage TO craftelist_role_tenant;
GRANT SELECT ON tenant_module_usage TO craftelist_role_superadmin;
