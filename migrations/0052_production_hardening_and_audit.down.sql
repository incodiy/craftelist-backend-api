-- Rollback Migration 0052: Production batch hardening & audit columns (Enh-25).

DROP INDEX IF EXISTS uq_production_batches_idem;
DROP INDEX IF EXISTS idx_production_batches_tenant_created;
DROP INDEX IF EXISTS idx_production_batches_tenant_status;
DROP INDEX IF EXISTS idx_production_batches_cancelled_by_user_id;
DROP INDEX IF EXISTS idx_production_batches_completed_by_user_id;
DROP INDEX IF EXISTS idx_production_batches_started_by_user_id;
DROP INDEX IF EXISTS idx_production_batches_created_by_user_id;

ALTER TABLE production_batches
    DROP CONSTRAINT IF EXISTS chk_production_batches_modifier_cost_non_neg,
    DROP CONSTRAINT IF EXISTS chk_production_batches_waste_non_neg,
    DROP CONSTRAINT IF EXISTS chk_production_batches_unit_cogs_non_neg,
    DROP CONSTRAINT IF EXISTS chk_production_batches_total_mat_cost_non_neg;

ALTER TABLE production_batches
    DROP COLUMN IF EXISTS cancelled_by_user_id,
    DROP COLUMN IF EXISTS cancelled_at,
    DROP COLUMN IF EXISTS completed_by_user_id,
    DROP COLUMN IF EXISTS started_by_user_id,
    DROP COLUMN IF EXISTS started_at,
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS idempotency_key,
    DROP COLUMN IF EXISTS modifier_material_cost;
