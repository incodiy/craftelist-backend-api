-- 0032_hr_lite_kiosk.down.sql
-- Reverts Wave B HR LITE schema and safely reverts private_asset_kind enum (recreates dependent RLS policies).

DROP FUNCTION IF EXISTS resolve_kiosk_device_by_token_hash(CHAR(64));

DROP TABLE IF EXISTS public_holidays;
DROP TABLE IF EXISTS attendance_logs;
DROP TABLE IF EXISTS employee_schedules;
DROP TABLE IF EXISTS work_shift_templates;
DROP TABLE IF EXISTS outlet_kiosk_devices;
DROP TABLE IF EXISTS employees;
DROP TABLE IF EXISTS job_positions;
DROP TABLE IF EXISTS departments;

DROP TYPE IF EXISTS attendance_source;
DROP TYPE IF EXISTS employee_status;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM private_assets WHERE asset_kind::text = 'ATTENDANCE_SELFIE'
    ) THEN
        RAISE EXCEPTION 'Rollback dibatalkan: masih terdapat private_assets dengan asset_kind ATTENDANCE_SELFIE';
    END IF;

    IF EXISTS (
        SELECT 1 FROM pg_enum e
        JOIN pg_type t ON t.oid = e.enumtypid
        WHERE t.typname = 'private_asset_kind'
          AND e.enumlabel = 'ATTENDANCE_SELFIE'
    ) THEN
        DROP POLICY IF EXISTS public_private_assets_rw ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_select ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_insert ON private_assets;

        ALTER TYPE private_asset_kind RENAME TO private_asset_kind_old;
        CREATE TYPE private_asset_kind AS ENUM ('PAYMENT_PROOF', 'IMPORT_FILE', 'PRIVACY_EXPORT', 'INVOICE_PDF');
        ALTER TABLE private_assets
            ALTER COLUMN asset_kind TYPE private_asset_kind
            USING asset_kind::text::private_asset_kind;
        DROP TYPE private_asset_kind_old;

        CREATE POLICY public_private_assets_rw ON private_assets
            FOR ALL TO craftelist_role_public
            USING (
                tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
                AND asset_kind = 'PAYMENT_PROOF'::private_asset_kind
            )
            WITH CHECK (
                tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
                AND asset_kind = 'PAYMENT_PROOF'::private_asset_kind
            );

        CREATE POLICY worker_privacy_export_assets_select ON private_assets
            FOR SELECT TO craftelist_role_worker
            USING (asset_kind = 'PRIVACY_EXPORT'::private_asset_kind);

        CREATE POLICY worker_privacy_export_assets_insert ON private_assets
            FOR INSERT TO craftelist_role_worker
            WITH CHECK (asset_kind = 'PRIVACY_EXPORT'::private_asset_kind);
    END IF;
END $$;
