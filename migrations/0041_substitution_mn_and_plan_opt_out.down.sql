-- 0041_substitution_mn_and_plan_opt_out.down.sql
-- Reverts 0041_substitution_mn_and_plan_opt_out.up.sql cleanly (UP -> DOWN -> UP safe).

ALTER TABLE product_plan_lines DROP CONSTRAINT IF EXISTS chk_product_plan_lines_sub_opt_out;
ALTER TABLE product_plan_lines DROP COLUMN IF EXISTS disable_substitution;

DROP POLICY IF EXISTS tenant_isolation ON inventory_item_substitution_groups;
DROP TABLE IF EXISTS inventory_item_substitution_groups;
DROP TYPE IF EXISTS substitution_tier;
