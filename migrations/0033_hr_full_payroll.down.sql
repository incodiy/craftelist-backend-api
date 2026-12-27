-- 0033_hr_full_payroll.down.sql
-- Reverts Wave C HR FULL & Payroll schema cleanly and restores enum definitions safely.

DROP TABLE IF EXISTS payroll_items;
DROP TABLE IF EXISTS payroll_runs;
DROP TABLE IF EXISTS tax_ter_brackets;
DROP TABLE IF EXISTS payroll_components;
DROP TABLE IF EXISTS employee_cash_advances;
DROP TABLE IF EXISTS overtime_requests;
DROP TABLE IF EXISTS leave_requests;
DROP TABLE IF EXISTS leave_types;

DROP TYPE IF EXISTS payroll_posting_mode;
DROP TYPE IF EXISTS payroll_run_status;
DROP TYPE IF EXISTS payroll_run_kind;
DROP TYPE IF EXISTS ter_category;
DROP TYPE IF EXISTS payroll_component_type;
DROP TYPE IF EXISTS cash_advance_status;
DROP TYPE IF EXISTS overtime_request_status;
DROP TYPE IF EXISTS leave_request_status;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM private_assets WHERE asset_kind::text IN ('LEAVE_ATTACHMENT', 'PAYSLIP_PDF')
    ) THEN
        RAISE EXCEPTION 'Rollback dibatalkan: masih terdapat private_assets dengan asset_kind LEAVE_ATTACHMENT atau PAYSLIP_PDF';
    END IF;

    IF EXISTS (
        SELECT 1 FROM pg_enum e JOIN pg_type t ON t.oid = e.enumtypid
        WHERE t.typname = 'private_asset_kind' AND e.enumlabel IN ('LEAVE_ATTACHMENT', 'PAYSLIP_PDF')
    ) THEN
        DROP POLICY IF EXISTS public_private_assets_rw ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_select ON private_assets;
        DROP POLICY IF EXISTS worker_privacy_export_assets_insert ON private_assets;

        ALTER TYPE private_asset_kind RENAME TO private_asset_kind_old;
        CREATE TYPE private_asset_kind AS ENUM ('PAYMENT_PROOF', 'IMPORT_FILE', 'PRIVACY_EXPORT', 'INVOICE_PDF', 'ATTENDANCE_SELFIE');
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

    IF EXISTS (
        SELECT 1 FROM cash_ledger_entries WHERE entry_kind::text IN ('EMPLOYEE_CASH_ADVANCE', 'PAYROLL_EXPENSE')
    ) THEN
        RAISE EXCEPTION 'Rollback dibatalkan: masih terdapat cash_ledger_entries dengan entry_kind EMPLOYEE_CASH_ADVANCE atau PAYROLL_EXPENSE';
    END IF;

    IF EXISTS (
        SELECT 1 FROM pg_enum e JOIN pg_type t ON t.oid = e.enumtypid
        WHERE t.typname = 'cash_entry_kind' AND e.enumlabel IN ('EMPLOYEE_CASH_ADVANCE', 'PAYROLL_EXPENSE')
    ) THEN
        ALTER TYPE cash_entry_kind RENAME TO cash_entry_kind_old;
        CREATE TYPE cash_entry_kind AS ENUM (
            'OPERATIONAL_EXPENSE', 'OWNER_DRAW', 'PO_DEPOSIT_LIABILITY',
            'ORDER_REVENUE', 'DP_FORFEIT_OTHER_INCOME', 'SUPPLIER_PAYMENT',
            'REFUND_OUT', 'CAPITAL_INJECTION', 'CAPEX_OUT'
        );
        ALTER TABLE cash_ledger_entries
            ALTER COLUMN entry_kind TYPE cash_entry_kind
            USING entry_kind::text::cash_entry_kind;
        DROP TYPE cash_entry_kind_old;
    END IF;
END $$;
