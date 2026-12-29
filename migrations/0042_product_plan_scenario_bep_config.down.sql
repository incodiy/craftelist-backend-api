-- 0042_product_plan_scenario_bep_config.down.sql
-- Reverts Enh-14 BEP configuration column cleanly.

ALTER TABLE product_plan_scenarios
    DROP CONSTRAINT IF EXISTS chk_product_plan_scenarios_bep_json_object;

ALTER TABLE product_plan_scenarios
    DROP COLUMN IF EXISTS bep_config_json;
