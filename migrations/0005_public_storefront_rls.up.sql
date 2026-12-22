-- 0005_public_storefront_rls.up.sql
-- Craftelist PostgreSQL 16 — Append-Only Public Storefront RLS & Least-Privilege Grants
-- Task 5f (PRD-F-11 & PRD-F-12 guest proof). Extends 0003/0004 without altering applied migrations.

-- 1. Safe column-level read on tenants (zero owner_user_id / internal fields)
GRANT SELECT (
    id, slug, business_name, timezone, status,
    white_label_enabled, tax_enabled, tax_rate_pct, service_charge_pct, deleted_at
) ON tenants TO craftelist_role_public;

CREATE POLICY public_active_tenants_read ON tenants
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND status IN ('TRIAL', 'ACTIVE', 'GRACE_PERIOD')
        AND (
            id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
            OR current_setting('app.public_tenant_id', true) IS NULL
            OR current_setting('app.public_tenant_id', true) = ''
        )
    );

-- 2. Storefront delivery zones & read-only catalog helpers scoped to app.public_tenant_id
GRANT SELECT ON delivery_zones, recipes, recipe_ingredients, inventory_items
    TO craftelist_role_public;

CREATE POLICY public_delivery_zones_read ON delivery_zones
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_recipes_read ON recipes
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_recipe_ingredients_read ON recipe_ingredients
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_inventory_items_read ON inventory_items
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

-- 3. Guest checkout & tracking (strictly tenant-scoped + tracking_token_hash on order read/update)
GRANT SELECT, INSERT, UPDATE ON
    tenant_customers, po_daily_quotas, orders, order_items,
    order_item_modifiers, order_payments, private_assets,
    stock_movements, inventory_lots
    TO craftelist_role_public;

CREATE POLICY public_tenant_customers_rw ON tenant_customers
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_po_daily_quotas_rw ON po_daily_quotas
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_orders_insert ON orders
    FOR INSERT TO craftelist_role_public
    WITH CHECK (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND channel IN ('STOREFRONT_WEB', 'CUSTOMER_APP')
    );

CREATE POLICY public_orders_tracking_select ON orders
    FOR SELECT TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND tracking_token_hash IS NOT NULL
        AND tracking_token_hash = NULLIF(current_setting('app.public_tracking_token_hash', true), '')
    );

CREATE POLICY public_orders_tracking_update ON orders
    FOR UPDATE TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND tracking_token_hash IS NOT NULL
        AND tracking_token_hash = NULLIF(current_setting('app.public_tracking_token_hash', true), '')
    )
    WITH CHECK (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND tracking_token_hash IS NOT NULL
        AND tracking_token_hash = NULLIF(current_setting('app.public_tracking_token_hash', true), '')
    );

CREATE POLICY public_order_items_rw ON order_items
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_order_item_modifiers_rw ON order_item_modifiers
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_order_payments_rw ON order_payments
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_private_assets_rw ON private_assets
    FOR ALL TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND asset_kind = 'PAYMENT_PROOF'
    )
    WITH CHECK (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND asset_kind = 'PAYMENT_PROOF'
    );

CREATE POLICY public_stock_movements_rw ON stock_movements
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_inventory_lots_rw ON inventory_lots
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);
