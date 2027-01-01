-- 0053_cash_ledger_hardening_and_audit.up.sql
-- Enh-26 (PRD-F-13, SP-07): Cash Ledger append-only enforcement, audit actors,
-- reversal lineage, idempotency payload hash, private receipt attachment (CASH_RECEIPT),
-- and oven-ibu seed category backfill before enabling immutability trigger.

ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'CASH_RECEIPT';

ALTER TABLE cash_ledger_entries
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS reversal_of_id UUID NULL REFERENCES cash_ledger_entries(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS reversal_reason TEXT NULL,
    ADD COLUMN IF NOT EXISTS payload_hash CHAR(64) NULL,
    ADD COLUMN IF NOT EXISTS proof_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_cash_ledger_entries_created_by_user_id
    ON cash_ledger_entries (created_by_user_id);
CREATE INDEX IF NOT EXISTS idx_cash_ledger_entries_reversal_of_id
    ON cash_ledger_entries (reversal_of_id);
CREATE INDEX IF NOT EXISTS idx_cash_ledger_entries_proof_asset_id
    ON cash_ledger_entries (proof_asset_id);
CREATE INDEX IF NOT EXISTS idx_cash_ledger_entries_ref_lookup
    ON cash_ledger_entries (tenant_id, ref_table, ref_id)
    WHERE ref_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_cash_ledger_entries_reversal_of
    ON cash_ledger_entries (tenant_id, reversal_of_id)
    WHERE reversal_of_id IS NOT NULL;

-- Backfill oven-ibu f7.rs cash entries whose expense_category_id remained NULL
-- because legacy f7.rs searched for GAS-LISTRIK / UPAH.
DO $$
DECLARE
    v_tid UUID;
    v_gas_id UUID;
    v_listrik_id UUID;
    v_upah_id UUID;
BEGIN
    SELECT id INTO v_tid FROM tenants WHERE slug = 'oven-ibu' AND deleted_at IS NULL LIMIT 1;
    IF v_tid IS NOT NULL THEN
        SELECT id INTO v_gas_id FROM expense_categories
         WHERE tenant_id = v_tid AND code = 'GAS_LPG' AND deleted_at IS NULL LIMIT 1;
        IF v_gas_id IS NULL THEN
            v_gas_id := gen_random_uuid();
            INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational)
            VALUES (v_gas_id, v_tid, 'GAS_LPG', 'Gas LPG', 'BISNIS'::expense_allocation, TRUE);
        END IF;

        SELECT id INTO v_listrik_id FROM expense_categories
         WHERE tenant_id = v_tid AND code = 'LISTRIK_AIR' AND deleted_at IS NULL LIMIT 1;
        IF v_listrik_id IS NULL THEN
            v_listrik_id := gen_random_uuid();
            INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational)
            VALUES (v_listrik_id, v_tid, 'LISTRIK_AIR', 'Listrik & Air', 'BISNIS'::expense_allocation, TRUE);
        END IF;

        SELECT id INTO v_upah_id FROM expense_categories
         WHERE tenant_id = v_tid AND code = 'UPAH_HARIAN' AND deleted_at IS NULL LIMIT 1;
        IF v_upah_id IS NULL THEN
            v_upah_id := gen_random_uuid();
            INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational)
            VALUES (v_upah_id, v_tid, 'UPAH_HARIAN', 'Upah Harian', 'BISNIS'::expense_allocation, TRUE);
        END IF;

        UPDATE cash_ledger_entries SET expense_category_id = v_gas_id
         WHERE tenant_id = v_tid AND idempotency_key = 'seed-f7-cash-gas-001' AND expense_category_id IS NULL;
        UPDATE cash_ledger_entries SET expense_category_id = v_listrik_id
         WHERE tenant_id = v_tid AND idempotency_key = 'seed-f7-cash-listrik-001' AND expense_category_id IS NULL;
        UPDATE cash_ledger_entries SET expense_category_id = v_upah_id
         WHERE tenant_id = v_tid AND idempotency_key = 'seed-f7-cash-upah-001' AND expense_category_id IS NULL;
    END IF;
END $$;

-- Enforce strict append-only integrity on cash_ledger_entries (INV-15).
REVOKE UPDATE, DELETE ON cash_ledger_entries FROM craftelist_role_tenant;

CREATE OR REPLACE FUNCTION prevent_cash_ledger_mutation()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'cash_ledger_entries bersifat append-only; gunakan entri pembalik (reversal)'
        USING ERRCODE = '23514';
END;
$$;

DROP TRIGGER IF EXISTS trg_cash_ledger_append_only ON cash_ledger_entries;
CREATE TRIGGER trg_cash_ledger_append_only
    BEFORE UPDATE OR DELETE ON cash_ledger_entries
    FOR EACH ROW
    EXECUTE FUNCTION prevent_cash_ledger_mutation();
