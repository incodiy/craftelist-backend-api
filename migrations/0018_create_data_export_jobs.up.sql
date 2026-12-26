-- Migration 0018 (UP): Full Operational & Financial Report Exports (PRD-F-26)
-- Adds EXPORT_FILE asset kind (future Fase B async MinIO storage) and creates
-- tenant-isolated data_export_jobs audit table with ENABLE + FORCE RLS.

ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'EXPORT_FILE';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'export_report_type') THEN
        CREATE TYPE export_report_type AS ENUM (
            'SALES_SUMMARY',
            'BATCH_HPP',
            'FEFO_MOVEMENTS',
            'CASHIER_SHIFTS',
            'PROFIT_AND_LOSS'
        );
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'export_file_format') THEN
        CREATE TYPE export_file_format AS ENUM ('CSV', 'XLSX', 'PDF');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'export_job_status') THEN
        CREATE TYPE export_job_status AS ENUM ('QUEUED', 'PROCESSING', 'COMPLETED', 'FAILED');
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS data_export_jobs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    requested_by_user_id UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    report_type export_report_type NOT NULL,
    export_format export_file_format NOT NULL DEFAULT 'CSV',
    filter_params_json JSONB NOT NULL,
    output_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
    status export_job_status NOT NULL DEFAULT 'QUEUED',
    row_count INT NOT NULL DEFAULT 0 CHECK (row_count >= 0),
    error_summary TEXT NULL,
    completed_at TIMESTAMPTZ NULL,
    expires_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_data_export_jobs_tenant_status_created
    ON data_export_jobs (tenant_id, status, created_at DESC)
    WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_data_export_jobs_output_asset_id
    ON data_export_jobs (output_asset_id)
    WHERE output_asset_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_data_export_jobs_requested_by_user_id
    ON data_export_jobs (requested_by_user_id);

ALTER TABLE data_export_jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE data_export_jobs FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON data_export_jobs;
CREATE POLICY tenant_isolation ON data_export_jobs
    FOR ALL
    TO craftelist_role_tenant
    USING (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid)
    WITH CHECK (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE data_export_jobs TO craftelist_role_tenant;
