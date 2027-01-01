-- 0056_gl_hardening_immutability_and_closing.down.sql
-- Reverts Enh-29 GL immutability triggers, indexes, constraints, and columns.

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE year_end_closing_runs, gateway_settlements, gateway_settlement_items
    TO craftelist_role_tenant;

DROP TRIGGER IF EXISTS trg_gateway_settlement_items_append_only ON gateway_settlement_items;
DROP TRIGGER IF EXISTS trg_gateway_settlements_append_only ON gateway_settlements;
DROP TRIGGER IF EXISTS trg_year_end_closing_append_only ON year_end_closing_runs;
DROP TRIGGER IF EXISTS trg_journal_entries_immutable ON journal_entries;
DROP TRIGGER IF EXISTS trg_journal_lines_immutable ON journal_lines;

DROP FUNCTION IF EXISTS prevent_gl_append_only_mutation();
DROP FUNCTION IF EXISTS enforce_journal_entry_immutability();
DROP FUNCTION IF EXISTS prevent_posted_journal_line_mutation();

DROP INDEX IF EXISTS idx_journal_entries_tenant_source;
DROP INDEX IF EXISTS idx_journal_entries_tenant_status;
DROP INDEX IF EXISTS uq_journal_entries_tenant_entry_no;

ALTER TABLE journal_entries
    DROP CONSTRAINT IF EXISTS chk_journal_entries_posted_at,
    DROP COLUMN IF EXISTS payload_hash,
    DROP COLUMN IF EXISTS reversal_reason;
