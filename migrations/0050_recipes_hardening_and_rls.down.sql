-- Revert Enh-21 recipe hardening, version chain columns, and indexes.
DROP INDEX IF EXISTS idx_security_audit_logs_entity;
DROP INDEX IF EXISTS idx_recipes_created_by_user_id;
DROP INDEX IF EXISTS idx_recipes_previous_recipe_id;
DROP INDEX IF EXISTS idx_recipes_tenant_active;
DROP INDEX IF EXISTS uq_recipes_active_per_output_item;

ALTER TABLE recipes
    DROP CONSTRAINT IF EXISTS chk_recipes_profit_bounds,
    DROP CONSTRAINT IF EXISTS chk_recipes_risk_non_neg,
    DROP CONSTRAINT IF EXISTS chk_recipes_ops_bounds,
    DROP CONSTRAINT IF EXISTS chk_recipes_labor_bounds,
    DROP CONSTRAINT IF EXISTS fk_recipes_created_by_user,
    DROP CONSTRAINT IF EXISTS fk_recipes_previous_recipe;

ALTER TABLE recipes
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS change_note,
    DROP COLUMN IF EXISTS previous_recipe_id;

-- Restore prior public column-level grants from 0011 and policies from 0005.
GRANT SELECT (
    id, tenant_id, output_inventory_item_id, name, version, is_active,
    base_recipe_multiplier, expected_yield_qty, created_at, updated_at, deleted_at
) ON recipes TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe,
    scales_with_yield, is_packaging, substitution_group, created_at, updated_at, deleted_at
) ON recipe_ingredients TO craftelist_role_public;

CREATE POLICY public_recipes_read ON recipes
    FOR SELECT TO craftelist_role_public
    USING (deleted_at IS NULL AND is_active = true AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_recipe_ingredients_read ON recipe_ingredients
    FOR SELECT TO craftelist_role_public
    USING (deleted_at IS NULL AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);
