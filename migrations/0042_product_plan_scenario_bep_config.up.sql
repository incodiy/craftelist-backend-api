-- 0042_product_plan_scenario_bep_config.up.sql
-- Craftelist PostgreSQL 16 — Persistent BEP Configuration per Product Studio Scenario (Enh-14)
-- SSOT: PRD-F-05, ERD.md §7. Inherits FORCE RLS and strict public/non-tenant denial on product_plan_scenarios.

ALTER TABLE product_plan_scenarios
    ADD COLUMN IF NOT EXISTS bep_config_json JSONB NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'chk_product_plan_scenarios_bep_json_object'
    ) THEN
        ALTER TABLE product_plan_scenarios
            ADD CONSTRAINT chk_product_plan_scenarios_bep_json_object
            CHECK (bep_config_json IS NULL OR jsonb_typeof(bep_config_json) = 'object');
    END IF;
END $$;
