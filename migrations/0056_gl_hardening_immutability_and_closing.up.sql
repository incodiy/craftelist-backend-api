-- 0056_gl_hardening_immutability_and_closing.up.sql
-- Enh-29: Double-Entry GL Hardening (PRD-F-28, INV-05/06/07/11/12/15, ADR-025)
-- Adds reversal_reason, payload_hash, entry_no uniqueness, DB append-only immutability triggers,
-- and least-privilege REVOKE UPDATE/DELETE on posted/append-only GL tables.

ALTER TABLE journal_entries
    ADD COLUMN IF NOT EXISTS reversal_reason TEXT NULL,
    ADD COLUMN IF NOT EXISTS payload_hash TEXT NULL;

ALTER TABLE journal_entries
    DROP CONSTRAINT IF EXISTS chk_journal_entries_posted_at;
ALTER TABLE journal_entries
    ADD CONSTRAINT chk_journal_entries_posted_at
    CHECK (status <> 'POSTED'::journal_status OR posted_at IS NOT NULL);

CREATE UNIQUE INDEX IF NOT EXISTS uq_journal_entries_tenant_entry_no
    ON journal_entries (tenant_id, entry_no);

CREATE INDEX IF NOT EXISTS idx_journal_entries_tenant_status
    ON journal_entries (tenant_id, status);

CREATE INDEX IF NOT EXISTS idx_journal_entries_tenant_source
    ON journal_entries (tenant_id, entry_source);

-- Prevent editing/deleting journal_lines once parent journal_entry is POSTED or REVERSED.
CREATE OR REPLACE FUNCTION prevent_posted_journal_line_mutation()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_status journal_status;
    v_entry_id UUID;
BEGIN
    IF TG_OP = 'DELETE' THEN
        v_entry_id := OLD.journal_entry_id;
    ELSE
        v_entry_id := NEW.journal_entry_id;
    END IF;
    SELECT status INTO v_status FROM journal_entries WHERE id = v_entry_id;
    IF v_status IN ('POSTED'::journal_status, 'REVERSED'::journal_status) THEN
        RAISE EXCEPTION 'Baris jurnal berstatus % bersifat append-only dan tidak dapat diubah/dihapus', v_status
            USING ERRCODE = '55000';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_journal_lines_immutable ON journal_lines;
CREATE TRIGGER trg_journal_lines_immutable
    BEFORE UPDATE OR DELETE ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION prevent_posted_journal_line_mutation();

-- Enforce immutable journal headers post-POSTING; only DRAFT->POSTED and POSTED->REVERSED allowed.
CREATE OR REPLACE FUNCTION enforce_journal_entry_immutability()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.status <> 'DRAFT'::journal_status THEN
            RAISE EXCEPTION 'Jurnal berstatus % tidak dapat dihapus (gunakan reversal)', OLD.status
                USING ERRCODE = '55000';
        END IF;
        RETURN OLD;
    END IF;

    IF OLD.status = 'DRAFT'::journal_status THEN
        IF NEW.status NOT IN ('DRAFT'::journal_status, 'POSTED'::journal_status) THEN
            RAISE EXCEPTION 'Transisi status jurnal tidak sah: DRAFT -> %', NEW.status
                USING ERRCODE = '23514';
        END IF;
        RETURN NEW;
    END IF;

    IF OLD.status = 'POSTED'::journal_status THEN
        IF NEW.status <> 'REVERSED'::journal_status THEN
            RAISE EXCEPTION 'Jurnal POSTED hanya boleh berubah status ke REVERSED'
                USING ERRCODE = '55000';
        END IF;
        IF NEW.entry_no <> OLD.entry_no
           OR NEW.entry_date <> OLD.entry_date
           OR NEW.entry_source <> OLD.entry_source
           OR NEW.description <> OLD.description
           OR NEW.posted_at IS DISTINCT FROM OLD.posted_at THEN
            RAISE EXCEPTION 'Isi jurnal POSTED bersifat immutable dan tidak dapat diubah'
                USING ERRCODE = '55000';
        END IF;
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'Jurnal REVERSED bersifat final dan tidak dapat diubah'
        USING ERRCODE = '55000';
END;
$$;

DROP TRIGGER IF EXISTS trg_journal_entries_immutable ON journal_entries;
CREATE TRIGGER trg_journal_entries_immutable
    BEFORE UPDATE OR DELETE ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION enforce_journal_entry_immutability();

-- Generic append-only trigger for closing runs & gateway settlement logs.
CREATE OR REPLACE FUNCTION prevent_gl_append_only_mutation()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'Tabel % bersifat append-only dan tidak dapat diubah atau dihapus', TG_TABLE_NAME
        USING ERRCODE = '55000';
END;
$$;

DROP TRIGGER IF EXISTS trg_year_end_closing_append_only ON year_end_closing_runs;
CREATE TRIGGER trg_year_end_closing_append_only
    BEFORE UPDATE OR DELETE ON year_end_closing_runs
    FOR EACH ROW EXECUTE FUNCTION prevent_gl_append_only_mutation();

DROP TRIGGER IF EXISTS trg_gateway_settlements_append_only ON gateway_settlements;
CREATE TRIGGER trg_gateway_settlements_append_only
    BEFORE UPDATE OR DELETE ON gateway_settlements
    FOR EACH ROW EXECUTE FUNCTION prevent_gl_append_only_mutation();

DROP TRIGGER IF EXISTS trg_gateway_settlement_items_append_only ON gateway_settlement_items;
CREATE TRIGGER trg_gateway_settlement_items_append_only
    BEFORE UPDATE OR DELETE ON gateway_settlement_items
    FOR EACH ROW EXECUTE FUNCTION prevent_gl_append_only_mutation();

-- Least-privilege grants for craftelist_role_tenant
REVOKE UPDATE, DELETE ON TABLE year_end_closing_runs, gateway_settlements, gateway_settlement_items
    FROM craftelist_role_tenant;
