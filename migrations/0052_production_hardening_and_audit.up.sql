-- Migration 0052: Production batch hardening — modifier cost isolation, audit actors,
-- idempotency key, non-negative monetary CHECKs, and query indexes (Enh-25).

ALTER TABLE production_batches
    ADD COLUMN IF NOT EXISTS modifier_material_cost NUMERIC(18,4) NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS idempotency_key VARCHAR(120) NULL,
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS started_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS started_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS completed_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS cancelled_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS cancelled_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_production_batches_total_mat_cost_non_neg') THEN
        ALTER TABLE production_batches
            ADD CONSTRAINT chk_production_batches_total_mat_cost_non_neg CHECK (total_actual_material_cost >= 0);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_production_batches_unit_cogs_non_neg') THEN
        ALTER TABLE production_batches
            ADD CONSTRAINT chk_production_batches_unit_cogs_non_neg CHECK (unit_direct_cogs >= 0);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_production_batches_waste_non_neg') THEN
        ALTER TABLE production_batches
            ADD CONSTRAINT chk_production_batches_waste_non_neg CHECK (waste_spoilage_expense >= 0);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_production_batches_modifier_cost_non_neg') THEN
        ALTER TABLE production_batches
            ADD CONSTRAINT chk_production_batches_modifier_cost_non_neg CHECK (modifier_material_cost >= 0);
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_production_batches_created_by_user_id
    ON production_batches (created_by_user_id);
CREATE INDEX IF NOT EXISTS idx_production_batches_started_by_user_id
    ON production_batches (started_by_user_id);
CREATE INDEX IF NOT EXISTS idx_production_batches_completed_by_user_id
    ON production_batches (completed_by_user_id);
CREATE INDEX IF NOT EXISTS idx_production_batches_cancelled_by_user_id
    ON production_batches (cancelled_by_user_id);
CREATE INDEX IF NOT EXISTS idx_production_batches_tenant_status
    ON production_batches (tenant_id, status) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_production_batches_tenant_created
    ON production_batches (tenant_id, created_at DESC) WHERE deleted_at IS NULL;

CREATE UNIQUE INDEX IF NOT EXISTS uq_production_batches_idem
    ON production_batches (tenant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL AND deleted_at IS NULL;
