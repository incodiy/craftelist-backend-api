-- 0035_reporting_hub_enterprise.up.sql
-- Craftelist PostgreSQL 16 — Wave E: Reporting Hub, Daily Metric Rollups & Safe-Link Report Schedules
-- SSOT: PRD-F-26, ADR-022/023, ERD.md Domain 11. Run WITHOUT single-transaction wrapper (ALTER TYPE).

ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'EXPORT_FILE';
ALTER TYPE export_report_type ADD VALUE IF NOT EXISTS 'HR_ATTENDANCE_PAYROLL';
ALTER TYPE export_report_type ADD VALUE IF NOT EXISTS 'GL_TRIAL_BALANCE';
ALTER TYPE export_report_type ADD VALUE IF NOT EXISTS 'GATEWAY_INV_RECON';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'report_schedule_cadence') THEN
        CREATE TYPE report_schedule_cadence AS ENUM ('DAILY', 'WEEKLY', 'MONTHLY');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'report_schedule_channel') THEN
        CREATE TYPE report_schedule_channel AS ENUM ('EMAIL', 'WHATSAPP');
    END IF;
END $$;

-- 1. daily_metric_rollups (worker cache isolating heavy analytics from Web POS)
CREATE TABLE IF NOT EXISTS daily_metric_rollups (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    metric_date DATE NOT NULL,
    orders_count INT NOT NULL DEFAULT 0 CHECK (orders_count >= 0),
    gross_revenue NUMERIC(18,4) NOT NULL DEFAULT 0,
    net_revenue NUMERIC(18,4) NOT NULL DEFAULT 0,
    direct_cogs NUMERIC(18,4) NOT NULL DEFAULT 0,
    waste_expense NUMERIC(18,4) NOT NULL DEFAULT 0,
    business_expense NUMERIC(18,4) NOT NULL DEFAULT 0,
    gateway_fee NUMERIC(18,4) NOT NULL DEFAULT 0,
    payroll_expense NUMERIC(18,4) NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_daily_metric_rollups_scope
    ON daily_metric_rollups (tenant_id, outlet_id, metric_date) NULLS NOT DISTINCT;
CREATE INDEX IF NOT EXISTS idx_daily_metric_rollups_tenant_date
    ON daily_metric_rollups (tenant_id, metric_date DESC);
DROP TRIGGER IF EXISTS trg_daily_metric_rollups_updated_at ON daily_metric_rollups;
CREATE TRIGGER trg_daily_metric_rollups_updated_at
    BEFORE UPDATE ON daily_metric_rollups FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 2. report_schedules (safe-link-only delivery: zero sensitive PDF/XLSX email attachments)
CREATE TABLE IF NOT EXISTS report_schedules (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    created_by_user_id UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    report_type VARCHAR(60) NOT NULL,
    export_format export_file_format NOT NULL DEFAULT 'CSV',
    cadence report_schedule_cadence NOT NULL DEFAULT 'WEEKLY',
    channel report_schedule_channel NOT NULL DEFAULT 'EMAIL',
    recipient_target VARCHAR(255) NOT NULL,
    filter_params_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    last_run_at TIMESTAMPTZ NULL,
    next_run_at TIMESTAMPTZ NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_report_schedules_tenant_id
    ON report_schedules (tenant_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_report_schedules_due
    ON report_schedules (next_run_at) WHERE is_active = TRUE AND deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_report_schedules_updated_at ON report_schedules;
CREATE TRIGGER trg_report_schedules_updated_at
    BEFORE UPDATE ON report_schedules FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- RLS & Least-Privilege Grants
REVOKE ALL ON daily_metric_rollups, report_schedules
    FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin;

ALTER TABLE daily_metric_rollups ENABLE ROW LEVEL SECURITY;
ALTER TABLE daily_metric_rollups FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation ON daily_metric_rollups;
CREATE POLICY tenant_isolation ON daily_metric_rollups FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
DROP POLICY IF EXISTS worker_rollups_rw ON daily_metric_rollups;
CREATE POLICY worker_rollups_rw ON daily_metric_rollups FOR ALL TO craftelist_role_worker
    USING (TRUE) WITH CHECK (TRUE);
GRANT SELECT, INSERT, UPDATE ON TABLE daily_metric_rollups TO craftelist_role_tenant, craftelist_role_worker;

ALTER TABLE report_schedules ENABLE ROW LEVEL SECURITY;
ALTER TABLE report_schedules FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation ON report_schedules;
CREATE POLICY tenant_isolation ON report_schedules FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
DROP POLICY IF EXISTS worker_report_schedules_rw ON report_schedules;
CREATE POLICY worker_report_schedules_rw ON report_schedules FOR SELECT TO craftelist_role_worker
    USING (deleted_at IS NULL AND is_active = TRUE);
DROP POLICY IF EXISTS worker_report_schedules_upd ON report_schedules;
CREATE POLICY worker_report_schedules_upd ON report_schedules FOR UPDATE TO craftelist_role_worker
    USING (deleted_at IS NULL) WITH CHECK (deleted_at IS NULL);
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE report_schedules TO craftelist_role_tenant;
GRANT SELECT, UPDATE ON TABLE report_schedules TO craftelist_role_worker;

-- Worker access for async PDF data_export_jobs & EXPORT_FILE private_assets
DROP POLICY IF EXISTS worker_export_jobs_rw ON data_export_jobs;
CREATE POLICY worker_export_jobs_rw ON data_export_jobs FOR ALL TO craftelist_role_worker
    USING (deleted_at IS NULL) WITH CHECK (deleted_at IS NULL);
GRANT SELECT, INSERT, UPDATE ON TABLE data_export_jobs TO craftelist_role_worker;

DROP POLICY IF EXISTS worker_report_export_assets_insert ON private_assets;
CREATE POLICY worker_report_export_assets_insert ON private_assets FOR INSERT TO craftelist_role_worker
    WITH CHECK (asset_kind = 'EXPORT_FILE'::private_asset_kind);
DROP POLICY IF EXISTS worker_report_export_assets_select ON private_assets;
CREATE POLICY worker_report_export_assets_select ON private_assets FOR SELECT TO craftelist_role_worker
    USING (asset_kind = 'EXPORT_FILE'::private_asset_kind);
