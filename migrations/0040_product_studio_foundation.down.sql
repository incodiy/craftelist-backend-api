-- 0040_product_studio_foundation.down.sql
-- Reverts 0040_product_studio_foundation.up.sql cleanly (UP -> DOWN -> UP safe).

ALTER TABLE product_plans DROP CONSTRAINT IF EXISTS fk_product_plans_launched_scenario;

DROP TABLE IF EXISTS product_plan_lines;
DROP TABLE IF EXISTS product_plan_scenarios;
DROP TABLE IF EXISTS product_plans;
DROP TYPE IF EXISTS product_plan_status;
DROP TABLE IF EXISTS supplier_item_prices;

ALTER TABLE recipes DROP COLUMN IF EXISTS bake_loss_pct;

DROP INDEX IF EXISTS idx_recipe_ingredients_substitution_group_id;
ALTER TABLE recipe_ingredients DROP CONSTRAINT IF EXISTS fk_recipe_ingredients_substitution_group;
ALTER TABLE recipe_ingredients DROP COLUMN IF EXISTS substitution_group_id;

DROP INDEX IF EXISTS idx_inventory_items_substitution_group_id;
DROP INDEX IF EXISTS idx_inventory_items_preferred_supplier_id;
ALTER TABLE inventory_items DROP CONSTRAINT IF EXISTS fk_inventory_items_substitution_group;
ALTER TABLE inventory_items DROP CONSTRAINT IF EXISTS fk_inventory_items_preferred_supplier;
ALTER TABLE inventory_items DROP COLUMN IF EXISTS substitution_group_id;
ALTER TABLE inventory_items DROP COLUMN IF EXISTS preferred_supplier_id;
ALTER TABLE inventory_items DROP COLUMN IF EXISTS grams_per_base_unit;

ALTER TABLE tenants DROP COLUMN IF EXISTS default_benchmark_margin_pct;

DROP TABLE IF EXISTS substitution_groups;

ALTER TABLE recipes DROP CONSTRAINT IF EXISTS uq_recipes_tenant_id;
ALTER TABLE suppliers DROP CONSTRAINT IF EXISTS uq_suppliers_tenant_id;
