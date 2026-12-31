-- 0047_promotions_overhaul_and_redemptions.up.sql
-- Craftelist PostgreSQL 16 — Promotions Overhaul (Enh-19 / PRD-F-22) & Configurable RBAC Policies
-- Append-only migration (Invariant #5, #6, #7).

-- 1. Extend promotions with campaign metadata, cap, per-customer limit, channel scope & bundle qty
ALTER TABLE promotions
    ADD COLUMN IF NOT EXISTS title VARCHAR(120) NULL,
    ADD COLUMN IF NOT EXISTS description TEXT NULL,
    ADD COLUMN IF NOT EXISTS max_discount_amount NUMERIC(18,4) NULL
        CHECK (max_discount_amount IS NULL OR max_discount_amount > 0),
    ADD COLUMN IF NOT EXISTS max_uses_per_customer INT NULL
        CHECK (max_uses_per_customer IS NULL OR max_uses_per_customer > 0),
    ADD COLUMN IF NOT EXISTS channel_scope VARCHAR(20) NOT NULL DEFAULT 'ALL'
        CHECK (channel_scope IN ('ALL', 'POS', 'STOREFRONT')),
    ADD COLUMN IF NOT EXISTS bundle_min_qty INT NOT NULL DEFAULT 2
        CHECK (bundle_min_qty >= 2);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'chk_promotions_valid_window'
          AND conrelid = 'public.promotions'::regclass
    ) THEN
        ALTER TABLE promotions
            ADD CONSTRAINT chk_promotions_valid_window CHECK (valid_until > valid_from);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'chk_promotions_percent_cap'
          AND conrelid = 'public.promotions'::regclass
    ) THEN
        ALTER TABLE promotions
            ADD CONSTRAINT chk_promotions_percent_cap
            CHECK (promo_type <> 'PERCENT' OR discount_value <= 100);
    END IF;
END $$;

-- 2. Traceable order -> promotion snapshot (append-only history survives promo edits/soft-deletes)
ALTER TABLE orders
    ADD COLUMN IF NOT EXISTS promotion_id UUID NULL REFERENCES promotions(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS promo_code_snapshot VARCHAR(60) NULL;

CREATE INDEX IF NOT EXISTS idx_orders_promotion_id
    ON orders (promotion_id)
    WHERE promotion_id IS NOT NULL;

-- 3. Promotion redemption ledger (1 row per order, prevents double-redeem & ghost quota leaks)
CREATE TABLE IF NOT EXISTS promotion_redemptions (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    promotion_id UUID NOT NULL REFERENCES promotions(id) ON DELETE RESTRICT,
    order_id UUID NOT NULL REFERENCES orders(id) ON DELETE RESTRICT,
    customer_id UUID NULL REFERENCES tenant_customers(id) ON DELETE RESTRICT,
    outlet_id UUID NOT NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    channel VARCHAR(20) NOT NULL,
    discount_amount NUMERIC(18,4) NOT NULL CHECK (discount_amount >= 0),
    subtotal_snapshot NUMERIC(18,4) NOT NULL CHECK (subtotal_snapshot >= 0),
    cogs_snapshot NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (cogs_snapshot >= 0),
    status VARCHAR(20) NOT NULL CHECK (status IN ('APPLIED', 'RELEASED')),
    released_reason VARCHAR(40) NULL,
    redeemed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    released_at TIMESTAMPTZ NULL,
    UNIQUE (tenant_id, order_id)
);

CREATE INDEX IF NOT EXISTS idx_promo_redemptions_promo_status
    ON promotion_redemptions (tenant_id, promotion_id, status);
CREATE INDEX IF NOT EXISTS idx_promo_redemptions_promo_customer
    ON promotion_redemptions (tenant_id, promotion_id, customer_id)
    WHERE customer_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_promo_redemptions_order_id
    ON promotion_redemptions (order_id);
CREATE INDEX IF NOT EXISTS idx_promo_redemptions_outlet_id
    ON promotion_redemptions (outlet_id);

ALTER TABLE promotion_redemptions ENABLE ROW LEVEL SECURITY;
ALTER TABLE promotion_redemptions FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON promotion_redemptions;
CREATE POLICY tenant_isolation ON promotion_redemptions
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_redemptions_select ON promotion_redemptions;
CREATE POLICY public_redemptions_select ON promotion_redemptions
    FOR SELECT TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_redemptions_insert ON promotion_redemptions;
CREATE POLICY public_redemptions_insert ON promotion_redemptions
    FOR INSERT TO craftelist_role_public
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS worker_redemptions_select ON promotion_redemptions;
CREATE POLICY worker_redemptions_select ON promotion_redemptions
    FOR SELECT TO craftelist_role_worker
    USING (true);

DROP POLICY IF EXISTS worker_redemptions_update ON promotion_redemptions;
CREATE POLICY worker_redemptions_update ON promotion_redemptions
    FOR UPDATE TO craftelist_role_worker
    USING (true)
    WITH CHECK (true);

-- 4. Optional explicit bundle SKU composition (empty = any `bundle_min_qty` items)
CREATE TABLE IF NOT EXISTS promotion_bundle_items (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    promotion_id UUID NOT NULL REFERENCES promotions(id) ON DELETE RESTRICT,
    product_variant_id UUID NOT NULL REFERENCES product_variants(id) ON DELETE RESTRICT,
    required_qty NUMERIC(18,4) NOT NULL CHECK (required_qty > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, promotion_id, product_variant_id)
);

CREATE INDEX IF NOT EXISTS idx_promo_bundle_items_promotion_id
    ON promotion_bundle_items (promotion_id);
CREATE INDEX IF NOT EXISTS idx_promo_bundle_items_variant_id
    ON promotion_bundle_items (product_variant_id);

ALTER TABLE promotion_bundle_items ENABLE ROW LEVEL SECURITY;
ALTER TABLE promotion_bundle_items FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON promotion_bundle_items;
CREATE POLICY tenant_isolation ON promotion_bundle_items
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_bundle_items_select ON promotion_bundle_items;
CREATE POLICY public_bundle_items_select ON promotion_bundle_items
    FOR SELECT TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

-- 5. Configurable tenant RBAC policy overrides (reusable for Settings RBAC matrix)
CREATE TABLE IF NOT EXISTS tenant_role_policies (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    permission_key VARCHAR(80) NOT NULL,
    role tenant_member_role NOT NULL,
    is_allowed BOOLEAN NOT NULL DEFAULT FALSE,
    updated_by UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, permission_key, role)
);

CREATE INDEX IF NOT EXISTS idx_tenant_role_policies_lookup
    ON tenant_role_policies (tenant_id, permission_key);
CREATE INDEX IF NOT EXISTS idx_tenant_role_policies_updated_by
    ON tenant_role_policies (updated_by)
    WHERE updated_by IS NOT NULL;

ALTER TABLE tenant_role_policies ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_role_policies FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON tenant_role_policies;
CREATE POLICY tenant_isolation ON tenant_role_policies
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

-- 6. Split public FOR ALL policy on promotions into least-privilege SELECT / UPDATE + worker policies
DROP POLICY IF EXISTS public_active_promotions_rw ON promotions;
DROP POLICY IF EXISTS public_promotions_select ON promotions;
DROP POLICY IF EXISTS public_promotions_quota_update ON promotions;
DROP POLICY IF EXISTS worker_promotions_select ON promotions;
DROP POLICY IF EXISTS worker_promotions_quota_update ON promotions;

CREATE POLICY public_promotions_select ON promotions
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND channel_scope IN ('ALL', 'STOREFRONT')
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_promotions_quota_update ON promotions
    FOR UPDATE TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND channel_scope IN ('ALL', 'STOREFRONT')
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    )
    WITH CHECK (
        deleted_at IS NULL
        AND is_active = true
        AND channel_scope IN ('ALL', 'STOREFRONT')
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY worker_promotions_select ON promotions
    FOR SELECT TO craftelist_role_worker
    USING (true);

CREATE POLICY worker_promotions_quota_update ON promotions
    FOR UPDATE TO craftelist_role_worker
    USING (true)
    WITH CHECK (true);

-- Explicit least-privilege grants
GRANT SELECT, INSERT, UPDATE, DELETE ON promotion_redemptions TO craftelist_role_tenant;
GRANT SELECT, INSERT, UPDATE, DELETE ON promotion_bundle_items TO craftelist_role_tenant;
GRANT SELECT, INSERT, UPDATE, DELETE ON tenant_role_policies TO craftelist_role_tenant;

GRANT SELECT ON promotion_redemptions TO craftelist_role_public;
GRANT INSERT ON promotion_redemptions TO craftelist_role_public;
GRANT SELECT ON promotion_bundle_items TO craftelist_role_public;

GRANT SELECT, UPDATE (quota_used, updated_at) ON promotions TO craftelist_role_worker;
GRANT SELECT, UPDATE ON promotion_redemptions TO craftelist_role_worker;
