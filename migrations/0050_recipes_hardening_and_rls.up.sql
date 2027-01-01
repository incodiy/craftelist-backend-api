-- Enh-21: Recipes & B.O.M hardening, immutable version chain, and revoke unnecessary public grants.
-- 1. Zero public endpoint reads recipes or recipe_ingredients; revoke all 22 column grants & drop public policies.
DROP POLICY IF EXISTS public_recipes_read ON recipes;
DROP POLICY IF EXISTS public_recipe_ingredients_read ON recipe_ingredients;
REVOKE SELECT ON recipes, recipe_ingredients FROM craftelist_role_public;

-- 2. Immutable recipe version chain columns (replaces unsafe in-place edits when production batches exist).
ALTER TABLE recipes
    ADD COLUMN IF NOT EXISTS previous_recipe_id UUID NULL,
    ADD COLUMN IF NOT EXISTS change_note TEXT NULL,
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_recipes_previous_recipe'
    ) THEN
        ALTER TABLE recipes
            ADD CONSTRAINT fk_recipes_previous_recipe
            FOREIGN KEY (tenant_id, previous_recipe_id)
            REFERENCES recipes(tenant_id, id)
            ON DELETE RESTRICT;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_recipes_created_by_user'
    ) THEN
        ALTER TABLE recipes
            ADD CONSTRAINT fk_recipes_created_by_user
            FOREIGN KEY (created_by_user_id)
            REFERENCES users(id)
            ON DELETE RESTRICT;
    END IF;
END $$;

-- 3. Overhead percentage bounds CHECK constraints (profit_high_pct allows >= 100%, e.g. BCV-PLS = 90..100%).
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_recipes_labor_bounds') THEN
        ALTER TABLE recipes
            ADD CONSTRAINT chk_recipes_labor_bounds
            CHECK (labor_low_pct >= 0 AND labor_high_pct >= labor_low_pct);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_recipes_ops_bounds') THEN
        ALTER TABLE recipes
            ADD CONSTRAINT chk_recipes_ops_bounds
            CHECK (ops_low_pct >= 0 AND ops_high_pct >= ops_low_pct);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_recipes_risk_non_neg') THEN
        ALTER TABLE recipes
            ADD CONSTRAINT chk_recipes_risk_non_neg
            CHECK (risk_pct >= 0);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_recipes_profit_bounds') THEN
        ALTER TABLE recipes
            ADD CONSTRAINT chk_recipes_profit_bounds
            CHECK (profit_low_pct >= 0 AND profit_high_pct >= profit_low_pct);
    END IF;
END $$;

-- 4. One active recipe per output_inventory_item_id; older revisions archived as is_active = FALSE.
CREATE UNIQUE INDEX IF NOT EXISTS uq_recipes_active_per_output_item
    ON recipes (tenant_id, output_inventory_item_id)
    WHERE deleted_at IS NULL AND is_active = TRUE;

CREATE INDEX IF NOT EXISTS idx_recipes_tenant_active
    ON recipes (tenant_id, is_active)
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_recipes_previous_recipe_id
    ON recipes (previous_recipe_id)
    WHERE previous_recipe_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_recipes_created_by_user_id
    ON recipes (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_security_audit_logs_entity
    ON security_audit_logs (tenant_id, entity_table, entity_id, occurred_at DESC);
