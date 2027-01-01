-- 0053_cash_ledger_hardening_and_audit.down.sql
-- Reverts Enh-26 cash_ledger_entries hardening (enum value CASH_RECEIPT retained safely).

DROP TRIGGER IF EXISTS trg_cash_ledger_append_only ON cash_ledger_entries;
DROP FUNCTION IF EXISTS prevent_cash_ledger_mutation();

GRANT UPDATE, DELETE ON cash_ledger_entries TO craftelist_role_tenant;

DROP INDEX IF EXISTS uq_cash_ledger_entries_reversal_of;
DROP INDEX IF EXISTS idx_cash_ledger_entries_ref_lookup;
DROP INDEX IF EXISTS idx_cash_ledger_entries_proof_asset_id;
DROP INDEX IF EXISTS idx_cash_ledger_entries_reversal_of_id;
DROP INDEX IF EXISTS idx_cash_ledger_entries_created_by_user_id;

ALTER TABLE cash_ledger_entries
    DROP COLUMN IF EXISTS proof_asset_id,
    DROP COLUMN IF EXISTS payload_hash,
    DROP COLUMN IF EXISTS reversal_reason,
    DROP COLUMN IF EXISTS reversal_of_id,
    DROP COLUMN IF EXISTS created_by_user_id;
