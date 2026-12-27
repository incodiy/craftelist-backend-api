-- 0035_reporting_hub_enterprise.down.sql
-- Reverts Wave E Reporting Hub tables & worker export policies cleanly (UP -> DOWN -> UP safe).

DROP POLICY IF EXISTS worker_report_export_assets_select ON private_assets;
DROP POLICY IF EXISTS worker_report_export_assets_insert ON private_assets;
DROP POLICY IF EXISTS worker_export_jobs_rw ON data_export_jobs;
REVOKE SELECT, INSERT, UPDATE ON TABLE data_export_jobs FROM craftelist_role_worker;

DROP TABLE IF EXISTS report_schedules;
DROP TABLE IF EXISTS daily_metric_rollups;
DROP TYPE IF EXISTS report_schedule_channel;
DROP TYPE IF EXISTS report_schedule_cadence;

-- Note: PG16 forbids ALTER TYPE ... REMOVE VALUE; recreate types cleanly if no rows use new values.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM private_assets WHERE asset_kind::text = 'EXPORT_FILE') THEN
        DROP POLICY IF EXISTS public_private_assets_rw ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_select ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_insert ON private_assets;
        ALTER TABLE private_assets ALTER COLUMN asset_kind TYPE TEXT USING asset_kind::text;
        DROP TYPE private_asset_kind;
        CREATE TYPE private_asset_kind AS ENUM (
            'PAYMENT_PROOF', 'IMPORT_FILE', 'PRIVACY_EXPORT', 'INVOICE_PDF',
            'ATTENDANCE_SELFIE', 'LEAVE_ATTACHMENT', 'PAYSLIP_PDF'
        );
        ALTER TABLE private_assets ALTER COLUMN asset_kind TYPE private_asset_kind USING asset_kind::private_asset_kind;
        CREATE POLICY public_private_assets_rw ON private_assets FOR ALL TO craftelist_role_public
            USING ((tenant_id = (NULLIF(current_setting('app.public_tenant_id', true), ''))::uuid) AND (asset_kind = 'PAYMENT_PROOF'::private_asset_kind))
            WITH CHECK ((tenant_id = (NULLIF(current_setting('app.public_tenant_id', true), ''))::uuid) AND (asset_kind = 'PAYMENT_PROOF'::private_asset_kind));
        CREATE POLICY worker_privacy_export_assets_insert ON private_assets FOR INSERT TO craftelist_role_worker
            WITH CHECK (asset_kind = 'PRIVACY_EXPORT'::private_asset_kind);
        CREATE POLICY worker_privacy_export_assets_select ON private_assets FOR SELECT TO craftelist_role_worker
            USING (asset_kind = 'PRIVACY_EXPORT'::private_asset_kind);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM data_export_jobs
        WHERE report_type::text IN ('HR_ATTENDANCE_PAYROLL', 'GL_TRIAL_BALANCE', 'GATEWAY_INV_RECON')
    ) THEN
        ALTER TABLE data_export_jobs ALTER COLUMN report_type TYPE TEXT USING report_type::text;
        DROP TYPE export_report_type;
        CREATE TYPE export_report_type AS ENUM (
            'SALES_SUMMARY', 'BATCH_HPP', 'FEFO_MOVEMENTS', 'CASHIER_SHIFTS', 'PROFIT_AND_LOSS'
        );
        ALTER TABLE data_export_jobs ALTER COLUMN report_type TYPE export_report_type USING report_type::export_report_type;
    END IF;
END $$;
