-- 0041_substitution_mn_and_plan_opt_out.up.sql
-- Craftelist PostgreSQL 16 — M:N Substitution Groups, Quality Tier, Ratio & Opt-Out Flag (Enh-12)
-- SSOT: PRD-F-04, PRD-F-05, ADR-009/022/023, ERD.md §7.

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'substitution_tier') THEN
        CREATE TYPE substitution_tier AS ENUM ('PREMIUM', 'STANDARD', 'ECONOMY');
    END IF;
END $$;

-- 1. M:N pivot table: inventory_item_substitution_groups
-- Allows one ingredient to belong to multiple substitution groups with explicit ratio & tier.
CREATE TABLE IF NOT EXISTS inventory_item_substitution_groups (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    inventory_item_id UUID NOT NULL,
    substitution_group_id UUID NOT NULL,
    substitution_ratio NUMERIC(12,4) NOT NULL DEFAULT 1.0000
        CHECK (substitution_ratio > 0),
    quality_tier substitution_tier NOT NULL DEFAULT 'STANDARD',
    is_default BOOLEAN NOT NULL DEFAULT FALSE,
    compatibility_note VARCHAR(300) NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CONSTRAINT fk_item_sub_groups_item
        FOREIGN KEY (tenant_id, inventory_item_id) REFERENCES inventory_items(tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_item_sub_groups_group
        FOREIGN KEY (tenant_id, substitution_group_id) REFERENCES substitution_groups(tenant_id, id) ON DELETE RESTRICT
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_item_sub_groups_active_pair
    ON inventory_item_substitution_groups (tenant_id, inventory_item_id, substitution_group_id)
    WHERE deleted_at IS NULL;

CREATE UNIQUE INDEX IF NOT EXISTS uq_item_sub_groups_default_item
    ON inventory_item_substitution_groups (tenant_id, inventory_item_id)
    WHERE is_default = TRUE AND deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_item_sub_groups_tenant_id
    ON inventory_item_substitution_groups (tenant_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_item_sub_groups_item_id
    ON inventory_item_substitution_groups (inventory_item_id) WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS idx_item_sub_groups_group_id
    ON inventory_item_substitution_groups (substitution_group_id) WHERE deleted_at IS NULL;

DROP TRIGGER IF EXISTS trg_item_sub_groups_updated_at ON inventory_item_substitution_groups;
CREATE TRIGGER trg_item_sub_groups_updated_at
    BEFORE UPDATE ON inventory_item_substitution_groups
    FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- Backfill lossless from existing single-group pointer on inventory_items
INSERT INTO inventory_item_substitution_groups (
    id, tenant_id, inventory_item_id, substitution_group_id,
    substitution_ratio, quality_tier, is_default, compatibility_note
)
SELECT
    gen_random_uuid(),
    ii.tenant_id,
    ii.id,
    ii.substitution_group_id,
    1.0000,
    'STANDARD'::substitution_tier,
    TRUE,
    NULL
FROM inventory_items ii
WHERE ii.substitution_group_id IS NOT NULL
  AND ii.deleted_at IS NULL
ON CONFLICT (tenant_id, inventory_item_id, substitution_group_id)
    WHERE deleted_at IS NULL DO NOTHING;

-- 2. Explicit opt-out flag on product_plan_lines (fixes silent fallback to item default group)
ALTER TABLE product_plan_lines
    ADD COLUMN IF NOT EXISTS disable_substitution BOOLEAN NOT NULL DEFAULT FALSE;

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_product_plan_lines_sub_opt_out') THEN
        ALTER TABLE product_plan_lines
            ADD CONSTRAINT chk_product_plan_lines_sub_opt_out
            CHECK (NOT (disable_substitution = TRUE AND substitution_group_id IS NOT NULL));
    END IF;
END $$;

-- 3. Least-privilege RLS & strict revocation from public/customer/webhook/superadmin/app_router/worker
REVOKE ALL ON TABLE inventory_item_substitution_groups
    FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin, craftelist_role_public,
         craftelist_role_customer, craftelist_role_webhook, craftelist_role_worker;
ALTER TABLE inventory_item_substitution_groups ENABLE ROW LEVEL SECURITY;
ALTER TABLE inventory_item_substitution_groups FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation ON inventory_item_substitution_groups;
CREATE POLICY tenant_isolation ON inventory_item_substitution_groups
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE inventory_item_substitution_groups TO craftelist_role_tenant;
