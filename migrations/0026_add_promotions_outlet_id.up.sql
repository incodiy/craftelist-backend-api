-- 0026_add_promotions_outlet_id.up.sql
-- Craftelist PostgreSQL 16 — Optional per-outlet scoping for promotions (NULL = all outlets).
-- Batch 3 Global Outlet Filter (`PRD-F-22`). Append-only migration (Invariant #5 & #6).

ALTER TABLE promotions
    ADD COLUMN IF NOT EXISTS outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_promotions_outlet_id
    ON promotions (outlet_id)
    WHERE outlet_id IS NOT NULL;
