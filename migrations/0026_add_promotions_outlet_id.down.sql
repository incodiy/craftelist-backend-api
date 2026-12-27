-- 0026_add_promotions_outlet_id.down.sql
-- Rollback for optional per-outlet scoping on promotions.

DROP INDEX IF EXISTS idx_promotions_outlet_id;

ALTER TABLE promotions
    DROP COLUMN IF EXISTS outlet_id;
