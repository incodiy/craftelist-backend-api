-- 0040_product_studio_foundation.up.sql
-- Craftelist PostgreSQL 16 — Product Studio / R&D Product Planning Workbench (Enh-10)
-- SSOT: PRD-F-04, PRD-F-05, PRD-F-23, ADR-009/022/023, ERD.md §7.

-- 0. Prerequisite composite unique keys for tenant-scoped foreign keys
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_suppliers_tenant_id') THEN
        ALTER TABLE suppliers ADD CONSTRAINT uq_suppliers_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_recipes_tenant_id') THEN
        ALTER TABLE recipes ADD CONSTRAINT uq_recipes_tenant_id UNIQUE (tenant_id, id);
    END IF;
END $$;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'product_plan_status') THEN
        CREATE TYPE product_plan_status AS ENUM ('DRAFT', 'READY_FOR_LAUNCH', 'LAUNCHED', 'ARCHIVED');
    END IF;
END $$;

-- 1. substitution_groups (Dynamic Master Entity Law — replaces free-text substitution_group)
CREATE TABLE IF NOT EXISTS substitution_groups (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(60) NOT NULL,
    name VARCHAR(120) NOT NULL,
    description TEXT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT uq_substitution_groups_tenant_id UNIQUE (tenant_id, id)
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_substitution_groups_tenant_code_active
    ON substitution_groups (tenant_id, UPPER(code)) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_substitution_groups_tenant_id
    ON substitution_groups (tenant_id) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_substitution_groups_updated_at ON substitution_groups;
CREATE TRIGGER trg_substitution_groups_updated_at
    BEFORE UPDATE ON substitution_groups FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- Backfill lossless from existing non-empty free-text substitution_group values
INSERT INTO substitution_groups (id, tenant_id, code, name, is_active)
SELECT
    gen_random_uuid(),
    src.tenant_id,
    src.norm_code,
    INITCAP(REPLACE(src.norm_code, '_', ' ')),
    TRUE
FROM (
    SELECT DISTINCT tenant_id, UPPER(TRIM(substitution_group)) AS norm_code
    FROM inventory_items
    WHERE substitution_group IS NOT NULL AND TRIM(substitution_group) <> ''
    UNION
    SELECT DISTINCT tenant_id, UPPER(TRIM(substitution_group)) AS norm_code
    FROM recipe_ingredients
    WHERE substitution_group IS NOT NULL AND TRIM(substitution_group) <> ''
) src
ON CONFLICT (tenant_id, UPPER(code)) WHERE deleted_at IS NULL DO NOTHING;

-- 2. Extend existing tables (backward-compatible; ZERO new grants to craftelist_role_public)
ALTER TABLE tenants
    ADD COLUMN IF NOT EXISTS default_benchmark_margin_pct NUMERIC(7,4) NOT NULL DEFAULT 36.0000
        CHECK (default_benchmark_margin_pct >= 0 AND default_benchmark_margin_pct < 100);

ALTER TABLE inventory_items
    ADD COLUMN IF NOT EXISTS grams_per_base_unit NUMERIC(18,4) NULL
        CHECK (grams_per_base_unit IS NULL OR grams_per_base_unit > 0),
    ADD COLUMN IF NOT EXISTS preferred_supplier_id UUID NULL,
    ADD COLUMN IF NOT EXISTS substitution_group_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_inventory_items_preferred_supplier') THEN
        ALTER TABLE inventory_items
            ADD CONSTRAINT fk_inventory_items_preferred_supplier
            FOREIGN KEY (tenant_id, preferred_supplier_id) REFERENCES suppliers(tenant_id, id) ON DELETE RESTRICT;
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_inventory_items_substitution_group') THEN
        ALTER TABLE inventory_items
            ADD CONSTRAINT fk_inventory_items_substitution_group
            FOREIGN KEY (tenant_id, substitution_group_id) REFERENCES substitution_groups(tenant_id, id) ON DELETE RESTRICT;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_inventory_items_preferred_supplier_id
    ON inventory_items (preferred_supplier_id) WHERE preferred_supplier_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_inventory_items_substitution_group_id
    ON inventory_items (substitution_group_id) WHERE substitution_group_id IS NOT NULL;

UPDATE inventory_items ii
SET substitution_group_id = sg.id
FROM substitution_groups sg
WHERE sg.tenant_id = ii.tenant_id
  AND UPPER(sg.code) = UPPER(TRIM(ii.substitution_group))
  AND sg.deleted_at IS NULL
  AND ii.substitution_group IS NOT NULL
  AND TRIM(ii.substitution_group) <> ''
  AND ii.substitution_group_id IS NULL;

ALTER TABLE recipe_ingredients
    ADD COLUMN IF NOT EXISTS substitution_group_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_recipe_ingredients_substitution_group') THEN
        ALTER TABLE recipe_ingredients
            ADD CONSTRAINT fk_recipe_ingredients_substitution_group
            FOREIGN KEY (tenant_id, substitution_group_id) REFERENCES substitution_groups(tenant_id, id) ON DELETE RESTRICT;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_recipe_ingredients_substitution_group_id
    ON recipe_ingredients (substitution_group_id) WHERE substitution_group_id IS NOT NULL;

UPDATE recipe_ingredients ri
SET substitution_group_id = sg.id
FROM substitution_groups sg
WHERE sg.tenant_id = ri.tenant_id
  AND UPPER(sg.code) = UPPER(TRIM(ri.substitution_group))
  AND sg.deleted_at IS NULL
  AND ri.substitution_group IS NOT NULL
  AND TRIM(ri.substitution_group) <> ''
  AND ri.substitution_group_id IS NULL;

ALTER TABLE recipes
    ADD COLUMN IF NOT EXISTS bake_loss_pct NUMERIC(7,4) NOT NULL DEFAULT 0
        CHECK (bake_loss_pct >= 0 AND bake_loss_pct < 100);

-- 3. supplier_item_prices (multi-supplier quotes prior to PO; strictly OWNER-only)
CREATE TABLE IF NOT EXISTS supplier_item_prices (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    supplier_id UUID NOT NULL,
    inventory_item_id UUID NOT NULL,
    purchase_unit_id UUID NULL,
    pack_size_base_qty NUMERIC(18,4) NOT NULL DEFAULT 1 CHECK (pack_size_base_qty > 0),
    pack_price NUMERIC(18,4) NOT NULL CHECK (pack_price >= 0),
    unit_price_base NUMERIC(18,4) NOT NULL CHECK (unit_price_base >= 0),
    lead_time_days INTEGER NULL CHECK (lead_time_days IS NULL OR lead_time_days >= 0),
    moq_pack_qty NUMERIC(18,4) NULL CHECK (moq_pack_qty IS NULL OR moq_pack_qty > 0),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    quoted_at DATE NOT NULL DEFAULT CURRENT_DATE,
    expires_at DATE NULL,
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT fk_supplier_item_prices_supplier
        FOREIGN KEY (tenant_id, supplier_id) REFERENCES suppliers(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_supplier_item_prices_item
        FOREIGN KEY (tenant_id, inventory_item_id) REFERENCES inventory_items(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_supplier_item_prices_unit
        FOREIGN KEY (tenant_id, purchase_unit_id) REFERENCES units(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT uq_supplier_item_prices_item_id UNIQUE (tenant_id, inventory_item_id, id),
    CONSTRAINT chk_supplier_item_prices_expiry CHECK (expires_at IS NULL OR expires_at >= quoted_at)
);
CREATE INDEX IF NOT EXISTS idx_supplier_item_prices_item_active
    ON supplier_item_prices (tenant_id, inventory_item_id, is_active, expires_at) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_supplier_item_prices_supplier_id
    ON supplier_item_prices (tenant_id, supplier_id) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_supplier_item_prices_updated_at ON supplier_item_prices;
CREATE TRIGGER trg_supplier_item_prices_updated_at
    BEFORE UPDATE ON supplier_item_prices FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 4. product_plans (R&D drafts kept strictly isolated from live POS/Storefront catalog)
CREATE TABLE IF NOT EXISTS product_plans (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    category_id UUID NOT NULL,
    output_unit_id UUID NOT NULL,
    code VARCHAR(60) NULL,
    name VARCHAR(160) NOT NULL,
    status product_plan_status NOT NULL DEFAULT 'DRAFT',
    estimated_prep_minutes INTEGER NOT NULL DEFAULT 0 CHECK (estimated_prep_minutes >= 0 AND estimated_prep_minutes <= 10080),
    notes TEXT NULL,
    launched_product_id UUID NULL,
    launched_variant_id UUID NULL,
    launched_recipe_id UUID NULL,
    launched_scenario_id UUID NULL,
    created_by_user_id UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT uq_product_plans_tenant_id UNIQUE (tenant_id, id),
    CONSTRAINT fk_product_plans_category
        FOREIGN KEY (tenant_id, category_id) REFERENCES categories(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plans_output_unit
        FOREIGN KEY (tenant_id, output_unit_id) REFERENCES units(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plans_launched_product
        FOREIGN KEY (tenant_id, launched_product_id) REFERENCES products(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plans_launched_variant
        FOREIGN KEY (tenant_id, launched_variant_id) REFERENCES product_variants(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plans_launched_recipe
        FOREIGN KEY (tenant_id, launched_recipe_id) REFERENCES recipes(tenant_id, id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_product_plans_tenant_status
    ON product_plans (tenant_id, status, updated_at DESC) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_product_plans_category_id ON product_plans (category_id);
CREATE INDEX IF NOT EXISTS idx_product_plans_output_unit_id ON product_plans (output_unit_id);
CREATE INDEX IF NOT EXISTS idx_product_plans_created_by_user_id ON product_plans (created_by_user_id);
DROP TRIGGER IF EXISTS trg_product_plans_updated_at ON product_plans;
CREATE TRIGGER trg_product_plans_updated_at
    BEFORE UPDATE ON product_plans FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 5. product_plan_scenarios (multi-scenario Ekonomis / Standar / Premium)
CREATE TABLE IF NOT EXISTS product_plan_scenarios (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    plan_id UUID NOT NULL,
    name VARCHAR(80) NOT NULL,
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    recipe_multiplier NUMERIC(18,4) NOT NULL DEFAULT 1 CHECK (recipe_multiplier > 0),
    expected_yield_qty NUMERIC(18,4) NOT NULL DEFAULT 1 CHECK (expected_yield_qty > 0),
    bake_loss_pct NUMERIC(7,4) NOT NULL DEFAULT 0 CHECK (bake_loss_pct >= 0 AND bake_loss_pct < 100),
    labor_low_pct NUMERIC(7,4) NOT NULL DEFAULT 20 CHECK (labor_low_pct >= 0 AND labor_low_pct <= 1000),
    labor_high_pct NUMERIC(7,4) NOT NULL DEFAULT 30 CHECK (labor_high_pct >= 0 AND labor_high_pct <= 1000),
    ops_low_pct NUMERIC(7,4) NOT NULL DEFAULT 10 CHECK (ops_low_pct >= 0 AND ops_low_pct <= 1000),
    ops_high_pct NUMERIC(7,4) NOT NULL DEFAULT 20 CHECK (ops_high_pct >= 0 AND ops_high_pct <= 1000),
    risk_pct NUMERIC(7,4) NOT NULL DEFAULT 5 CHECK (risk_pct >= 0 AND risk_pct <= 1000),
    profit_low_pct NUMERIC(7,4) NOT NULL DEFAULT 30 CHECK (profit_low_pct >= 0 AND profit_low_pct <= 1000),
    profit_high_pct NUMERIC(7,4) NOT NULL DEFAULT 50 CHECK (profit_high_pct >= 0 AND profit_high_pct <= 1000),
    benchmark_margin_pct NUMERIC(7,4) NULL CHECK (benchmark_margin_pct IS NULL OR (benchmark_margin_pct >= 0 AND benchmark_margin_pct < 100)),
    selling_price_low NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (selling_price_low >= 0),
    selling_price_high NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (selling_price_high >= 0),
    po_quota_weight INTEGER NOT NULL DEFAULT 1 CHECK (po_quota_weight >= 1),
    fulfillment_mode product_fulfillment_mode NOT NULL DEFAULT 'HYBRID',
    avg_order_qty INTEGER NOT NULL DEFAULT 1 CHECK (avg_order_qty >= 1),
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT uq_product_plan_scenarios_tenant_id UNIQUE (tenant_id, id),
    CONSTRAINT fk_product_plan_scenarios_plan
        FOREIGN KEY (tenant_id, plan_id) REFERENCES product_plans(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT chk_plan_scen_labor_range CHECK (labor_high_pct >= labor_low_pct),
    CONSTRAINT chk_plan_scen_ops_range CHECK (ops_high_pct >= ops_low_pct),
    CONSTRAINT chk_plan_scen_profit_range CHECK (profit_high_pct >= profit_low_pct),
    CONSTRAINT chk_plan_scen_price_range CHECK (selling_price_high >= selling_price_low)
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_product_plan_scenarios_default
    ON product_plan_scenarios (tenant_id, plan_id) WHERE is_default = TRUE AND deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_product_plan_scenarios_plan_id
    ON product_plan_scenarios (plan_id) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_product_plan_scenarios_updated_at ON product_plan_scenarios;
CREATE TRIGGER trg_product_plan_scenarios_updated_at
    BEFORE UPDATE ON product_plan_scenarios FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'fk_product_plans_launched_scenario') THEN
        ALTER TABLE product_plans
            ADD CONSTRAINT fk_product_plans_launched_scenario
            FOREIGN KEY (tenant_id, launched_scenario_id) REFERENCES product_plan_scenarios(tenant_id, id) ON DELETE RESTRICT;
    END IF;
END $$;

-- 6. product_plan_lines (ingredient rows bound strictly to matching item supplier quotes)
CREATE TABLE IF NOT EXISTS product_plan_lines (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    scenario_id UUID NOT NULL,
    inventory_item_id UUID NOT NULL,
    qty_per_base_recipe NUMERIC(18,4) NOT NULL CHECK (qty_per_base_recipe >= 0),
    scales_with_yield BOOLEAN NOT NULL DEFAULT TRUE,
    is_packaging BOOLEAN NOT NULL DEFAULT FALSE,
    substitution_group_id UUID NULL,
    selected_supplier_price_id UUID NULL,
    override_unit_cost NUMERIC(18,4) NULL CHECK (override_unit_cost IS NULL OR override_unit_cost >= 0),
    sort_order INTEGER NOT NULL DEFAULT 0,
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT fk_product_plan_lines_scenario
        FOREIGN KEY (tenant_id, scenario_id) REFERENCES product_plan_scenarios(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plan_lines_item
        FOREIGN KEY (tenant_id, inventory_item_id) REFERENCES inventory_items(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plan_lines_sub_group
        FOREIGN KEY (tenant_id, substitution_group_id) REFERENCES substitution_groups(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_plan_lines_supplier_price
        FOREIGN KEY (tenant_id, inventory_item_id, selected_supplier_price_id)
        REFERENCES supplier_item_prices(tenant_id, inventory_item_id, id) ON DELETE RESTRICT
);
CREATE UNIQUE INDEX IF NOT EXISTS uq_product_plan_lines_active_item
    ON product_plan_lines (tenant_id, scenario_id, inventory_item_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_product_plan_lines_scenario_id
    ON product_plan_lines (scenario_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_product_plan_lines_item_id
    ON product_plan_lines (inventory_item_id);
CREATE INDEX IF NOT EXISTS idx_product_plan_lines_sub_group_id
    ON product_plan_lines (substitution_group_id) WHERE substitution_group_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_product_plan_lines_updated_at ON product_plan_lines;
CREATE TRIGGER trg_product_plan_lines_updated_at
    BEFORE UPDATE ON product_plan_lines FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 7. Least-privilege RLS & strict revocation from public/customer/webhook/superadmin/app_router
DO $$
DECLARE
    tbl TEXT;
BEGIN
    FOREACH tbl IN ARRAY ARRAY[
        'substitution_groups',
        'supplier_item_prices',
        'product_plans',
        'product_plan_scenarios',
        'product_plan_lines'
    ] LOOP
        EXECUTE format(
            'REVOKE ALL ON TABLE %I FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin, craftelist_role_public, craftelist_role_customer, craftelist_role_webhook, craftelist_role_worker',
            tbl
        );
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tbl);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation ON %I', tbl);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I FOR ALL TO craftelist_role_tenant ' ||
            'USING (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid) ' ||
            'WITH CHECK (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid)',
            tbl
        );
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE %I TO craftelist_role_tenant', tbl);
    END LOOP;
END $$;
