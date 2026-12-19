-- 0003_rls_policies_and_views.up.sql
-- Craftelist PostgreSQL 16 — Row-Level Security Policies, Grants & Sterile Public Views
-- Single PgPool + NOINHERIT craftelist_app_router + SET LOCAL ROLE (ADR-016).

-- ============================================================================
-- 1. FAIL-CLOSED BASELINE: REVOKE ALL FROM PUBLIC & craftelist_app_router
-- ============================================================================

REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA public FROM PUBLIC;

REVOKE ALL ON ALL TABLES IN SCHEMA public FROM craftelist_app_router;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM craftelist_app_router;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA public FROM craftelist_app_router;

GRANT USAGE ON SCHEMA public TO
    craftelist_role_tenant,
    craftelist_role_customer,
    craftelist_role_public,
    craftelist_role_webhook,
    craftelist_role_worker,
    craftelist_role_auth,
    craftelist_role_superadmin;

-- ============================================================================
-- 2. ENABLE & FORCE ROW LEVEL SECURITY ON ALL TENANT/SCOPED TABLES
-- ============================================================================

DO $$
DECLARE
    t TEXT;
    rls_tables TEXT[] := ARRAY[
        'tenants',
        'tenant_subscriptions',
        'subscription_invoices',
        'outlets',
        'tenant_memberships',
        'outlet_member_assignments',
        'privacy_consents',
        'privacy_requests',
        'public_media_assets',
        'private_assets',
        'tenant_customers',
        'warehouses',
        'storage_locations',
        'categories',
        'units',
        'unit_conversions',
        'suppliers',
        'waste_reasons',
        'payment_methods',
        'tenant_payment_gateway_configs',
        'expense_categories',
        'delivery_zones',
        'inventory_items',
        'products',
        'product_variants',
        'modifier_groups',
        'product_modifiers',
        'product_modifier_group_links',
        'recipes',
        'recipe_ingredients',
        'purchase_orders',
        'purchase_order_items',
        'supplier_payments',
        'inventory_lots',
        'stock_movements',
        'production_batches',
        'production_batch_orders',
        'lot_write_offs',
        'stock_opnames',
        'stock_opname_lines',
        'stock_transfers',
        'stock_transfer_items',
        'cashier_shifts',
        'po_daily_quotas',
        'orders',
        'order_items',
        'order_item_modifiers',
        'order_payments',
        'pos_sync_receipts',
        'cash_ledger_entries',
        'capex_assets',
        'promotions',
        'notification_logs',
        'data_import_jobs',
        'security_audit_logs'
    ];
BEGIN
    FOREACH t IN ARRAY rls_tables LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
    END LOOP;
END
$$;

-- ============================================================================
-- 3. TENANT ROLE (craftelist_role_tenant) — STRICT tenant_id ISOLATION
-- ============================================================================

-- Self-RLS on tenants
GRANT SELECT, UPDATE ON tenants TO craftelist_role_tenant;
CREATE POLICY tenant_self_isolation ON tenants
    FOR ALL TO craftelist_role_tenant
    USING (id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

-- Tenant read-only on global subscription_plans
GRANT SELECT ON subscription_plans TO craftelist_role_tenant;

-- Standard tenant-scoped CRUD tables
DO $$
DECLARE
    t TEXT;
    tenant_tables TEXT[] := ARRAY[
        'tenant_subscriptions',
        'subscription_invoices',
        'outlets',
        'tenant_memberships',
        'outlet_member_assignments',
        'privacy_consents',
        'privacy_requests',
        'public_media_assets',
        'private_assets',
        'tenant_customers',
        'warehouses',
        'storage_locations',
        'categories',
        'units',
        'unit_conversions',
        'suppliers',
        'waste_reasons',
        'payment_methods',
        'tenant_payment_gateway_configs',
        'expense_categories',
        'delivery_zones',
        'inventory_items',
        'products',
        'product_variants',
        'modifier_groups',
        'product_modifiers',
        'product_modifier_group_links',
        'recipes',
        'recipe_ingredients',
        'purchase_orders',
        'purchase_order_items',
        'supplier_payments',
        'inventory_lots',
        'stock_movements',
        'production_batches',
        'production_batch_orders',
        'lot_write_offs',
        'stock_opnames',
        'stock_opname_lines',
        'stock_transfers',
        'stock_transfer_items',
        'cashier_shifts',
        'po_daily_quotas',
        'orders',
        'order_items',
        'order_item_modifiers',
        'order_payments',
        'pos_sync_receipts',
        'cash_ledger_entries',
        'capex_assets',
        'promotions',
        'notification_logs',
        'data_import_jobs',
        'security_audit_logs'
    ];
BEGIN
    FOREACH t IN ARRAY tenant_tables LOOP
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON %I TO craftelist_role_tenant', t);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I FOR ALL TO craftelist_role_tenant ' ||
            'USING (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid) ' ||
            'WITH CHECK (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid)',
            t
        );
    END LOOP;
END
$$;

-- ============================================================================
-- 4. CUSTOMER ROLE (craftelist_role_customer) — OWN ORDERS ACROSS TENANTS
-- ============================================================================

GRANT SELECT ON tenant_customers, orders, order_items, order_payments TO craftelist_role_customer;
GRANT SELECT, INSERT, UPDATE, DELETE ON customer_saved_tenants TO craftelist_role_customer;

CREATE POLICY customer_own_profile_read ON tenant_customers
    FOR SELECT TO craftelist_role_customer
    USING (global_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid);

CREATE POLICY customer_own_orders_read ON orders
    FOR SELECT TO craftelist_role_customer
    USING (
        EXISTS (
            SELECT 1 FROM tenant_customers tc
            WHERE tc.id = orders.customer_id
              AND tc.tenant_id = orders.tenant_id
              AND tc.global_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid
        )
    );

CREATE POLICY customer_own_order_items_read ON order_items
    FOR SELECT TO craftelist_role_customer
    USING (
        EXISTS (
            SELECT 1 FROM orders o
            JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id
            WHERE o.id = order_items.order_id
              AND o.tenant_id = order_items.tenant_id
              AND tc.global_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid
        )
    );

CREATE POLICY customer_own_order_payments_read ON order_payments
    FOR SELECT TO craftelist_role_customer
    USING (
        EXISTS (
            SELECT 1 FROM orders o
            JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id
            WHERE o.id = order_payments.order_id
              AND o.tenant_id = order_payments.tenant_id
              AND tc.global_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid
        )
    );

-- ============================================================================
-- 5. PUBLIC ROLE (craftelist_role_public) — READ-ONLY STERILE STOREFRONT
-- ============================================================================

GRANT SELECT ON outlets, public_media_assets, products, product_variants,
    modifier_groups, product_modifiers, product_modifier_group_links, payment_methods
    TO craftelist_role_public;

CREATE POLICY public_opt_in_outlets_read ON outlets
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND (
            directory_opt_in = true
            OR tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        )
    );

CREATE POLICY public_media_assets_read ON public_media_assets
    FOR SELECT TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_products_read ON products
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_published_storefront = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_product_variants_read ON product_variants
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_modifier_groups_read ON modifier_groups
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_product_modifiers_read ON product_modifiers
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_modifier_group_links_read ON product_modifier_group_links
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

CREATE POLICY public_payment_methods_read ON payment_methods
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

-- Sterile public views (explicit safe columns; zero SELECT *, zero HPP/margin/PII)
CREATE VIEW public_tenant_storefront_view AS
SELECT
    t.id,
    t.slug,
    t.business_name,
    t.timezone,
    t.status,
    t.white_label_enabled
FROM tenants t
WHERE t.deleted_at IS NULL
  AND t.status IN ('TRIAL', 'ACTIVE', 'GRACE_PERIOD');

CREATE VIEW public_directory_outlets_view AS
SELECT
    o.id,
    o.tenant_id,
    t.slug AS tenant_slug,
    t.business_name AS tenant_name,
    o.name AS outlet_name,
    o.city,
    o.district,
    o.latitude,
    o.longitude,
    o.is_open,
    o.operating_hours_json,
    o.qr_token
FROM outlets o
JOIN tenants t ON t.id = o.tenant_id
WHERE o.deleted_at IS NULL
  AND t.deleted_at IS NULL
  AND o.directory_opt_in = true
  AND t.status IN ('TRIAL', 'ACTIVE', 'GRACE_PERIOD');

GRANT SELECT ON public_tenant_storefront_view, public_directory_outlets_view TO craftelist_role_public;

-- ============================================================================
-- 6. WEBHOOK ROLE (craftelist_role_webhook) — TOKEN HASH LOOKUP ONLY
-- ============================================================================

GRANT SELECT (id, tenant_id, provider, is_enabled, webhook_token_hash)
    ON tenant_payment_gateway_configs TO craftelist_role_webhook;

CREATE POLICY webhook_token_lookup ON tenant_payment_gateway_configs
    FOR SELECT TO craftelist_role_webhook
    USING (webhook_token_hash = current_setting('app.webhook_token_hash', true));

-- ============================================================================
-- 7. WORKER ROLE (craftelist_role_worker) — BACKGROUND JOBS ONLY
-- ============================================================================

GRANT SELECT, INSERT, UPDATE, DELETE ON
    orders, po_daily_quotas, tenant_subscriptions, notification_logs, privacy_requests
    TO craftelist_role_worker;
GRANT SELECT ON inventory_lots TO craftelist_role_worker;

CREATE POLICY worker_all_tenants_orders ON orders FOR ALL TO craftelist_role_worker USING (true) WITH CHECK (true);
CREATE POLICY worker_all_tenants_quotas ON po_daily_quotas FOR ALL TO craftelist_role_worker USING (true) WITH CHECK (true);
CREATE POLICY worker_all_tenants_subs ON tenant_subscriptions FOR ALL TO craftelist_role_worker USING (true) WITH CHECK (true);
CREATE POLICY worker_all_tenants_notifs ON notification_logs FOR ALL TO craftelist_role_worker USING (true) WITH CHECK (true);
CREATE POLICY worker_all_tenants_privacy ON privacy_requests FOR ALL TO craftelist_role_worker USING (true) WITH CHECK (true);
CREATE POLICY worker_all_tenants_lots ON inventory_lots FOR SELECT TO craftelist_role_worker USING (true);

-- ============================================================================
-- 8. AUTH ROLE (craftelist_role_auth) — LOGIN, REFRESH & ONBOARDING
-- ============================================================================

GRANT SELECT, INSERT, UPDATE ON users, user_device_tokens, refresh_tokens TO craftelist_role_auth;
GRANT SELECT, INSERT ON privacy_consents TO craftelist_role_auth;
GRANT SELECT, INSERT ON tenants TO craftelist_role_auth;
GRANT SELECT, INSERT ON tenant_subscriptions TO craftelist_role_auth;
GRANT SELECT, INSERT, UPDATE, DELETE ON tenant_memberships TO craftelist_role_auth;

CREATE POLICY auth_privacy_consents ON privacy_consents
    FOR ALL TO craftelist_role_auth
    USING (user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid)
    WITH CHECK (true);

CREATE POLICY auth_onboarding_tenants ON tenants
    FOR INSERT TO craftelist_role_auth WITH CHECK (true);

CREATE POLICY auth_onboarding_tenants_select ON tenants
    FOR SELECT TO craftelist_role_auth USING (true);

CREATE POLICY auth_onboarding_subs ON tenant_subscriptions
    FOR INSERT TO craftelist_role_auth WITH CHECK (true);

CREATE POLICY auth_onboarding_subs_select ON tenant_subscriptions
    FOR SELECT TO craftelist_role_auth USING (true);

CREATE POLICY auth_onboarding_memberships ON tenant_memberships
    FOR ALL TO craftelist_role_auth
    USING (user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid)
    WITH CHECK (true);

-- ============================================================================
-- 9. SUPERADMIN ROLE (craftelist_role_superadmin) — PLATFORM/BILLING/AUDIT ONLY
-- ============================================================================

GRANT SELECT ON subscription_plans, outlets, subscription_invoices TO craftelist_role_superadmin;
GRANT SELECT, UPDATE ON tenants TO craftelist_role_superadmin;
GRANT SELECT, INSERT, UPDATE, DELETE ON tenant_subscriptions, security_audit_logs TO craftelist_role_superadmin;

CREATE POLICY superadmin_platform_tenants ON tenants
    FOR SELECT TO craftelist_role_superadmin USING (true);

CREATE POLICY superadmin_platform_tenants_update ON tenants
    FOR UPDATE TO craftelist_role_superadmin USING (true) WITH CHECK (true);

CREATE POLICY superadmin_platform_outlets ON outlets
    FOR SELECT TO craftelist_role_superadmin USING (true);

CREATE POLICY superadmin_platform_subs ON tenant_subscriptions
    FOR ALL TO craftelist_role_superadmin USING (true) WITH CHECK (true);

CREATE POLICY superadmin_platform_invoices ON subscription_invoices
    FOR SELECT TO craftelist_role_superadmin USING (true);

CREATE POLICY superadmin_platform_audit ON security_audit_logs
    FOR ALL TO craftelist_role_superadmin USING (true) WITH CHECK (true);
