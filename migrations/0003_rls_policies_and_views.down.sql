-- 0003_rls_policies_and_views.down.sql
-- Clean rollback of public views, RLS policies, grants, and RLS flags.

DROP VIEW IF EXISTS public_directory_outlets_view;
DROP VIEW IF EXISTS public_tenant_storefront_view;

-- Drop explicit non-tenant policies
DROP POLICY IF EXISTS superadmin_platform_audit ON security_audit_logs;
DROP POLICY IF EXISTS superadmin_platform_invoices ON subscription_invoices;
DROP POLICY IF EXISTS superadmin_platform_subs ON tenant_subscriptions;
DROP POLICY IF EXISTS superadmin_platform_outlets ON outlets;
DROP POLICY IF EXISTS superadmin_platform_tenants_update ON tenants;
DROP POLICY IF EXISTS superadmin_platform_tenants ON tenants;

DROP POLICY IF EXISTS auth_onboarding_memberships ON tenant_memberships;
DROP POLICY IF EXISTS auth_onboarding_subs_select ON tenant_subscriptions;
DROP POLICY IF EXISTS auth_onboarding_subs ON tenant_subscriptions;
DROP POLICY IF EXISTS auth_onboarding_tenants_select ON tenants;
DROP POLICY IF EXISTS auth_onboarding_tenants ON tenants;
DROP POLICY IF EXISTS auth_privacy_consents ON privacy_consents;

DROP POLICY IF EXISTS worker_all_tenants_lots ON inventory_lots;
DROP POLICY IF EXISTS worker_all_tenants_privacy ON privacy_requests;
DROP POLICY IF EXISTS worker_all_tenants_notifs ON notification_logs;
DROP POLICY IF EXISTS worker_all_tenants_subs ON tenant_subscriptions;
DROP POLICY IF EXISTS worker_all_tenants_quotas ON po_daily_quotas;
DROP POLICY IF EXISTS worker_all_tenants_orders ON orders;

DROP POLICY IF EXISTS webhook_token_lookup ON tenant_payment_gateway_configs;

DROP POLICY IF EXISTS public_payment_methods_read ON payment_methods;
DROP POLICY IF EXISTS public_modifier_group_links_read ON product_modifier_group_links;
DROP POLICY IF EXISTS public_product_modifiers_read ON product_modifiers;
DROP POLICY IF EXISTS public_modifier_groups_read ON modifier_groups;
DROP POLICY IF EXISTS public_product_variants_read ON product_variants;
DROP POLICY IF EXISTS public_products_read ON products;
DROP POLICY IF EXISTS public_media_assets_read ON public_media_assets;
DROP POLICY IF EXISTS public_opt_in_outlets_read ON outlets;

DROP POLICY IF EXISTS customer_own_order_payments_read ON order_payments;
DROP POLICY IF EXISTS customer_own_order_items_read ON order_items;
DROP POLICY IF EXISTS customer_own_orders_read ON orders;
DROP POLICY IF EXISTS customer_own_profile_read ON tenant_customers;

DROP POLICY IF EXISTS tenant_self_isolation ON tenants;

-- Drop tenant_isolation policies and disable RLS across all RLS tables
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
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation ON %I', t);
        EXECUTE format('ALTER TABLE %I NO FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I DISABLE ROW LEVEL SECURITY', t);
    END LOOP;
END
$$;

-- Revoke grants from sub-roles
DO $$
DECLARE
    r TEXT;
    sub_roles TEXT[] := ARRAY[
        'craftelist_role_tenant',
        'craftelist_role_customer',
        'craftelist_role_public',
        'craftelist_role_webhook',
        'craftelist_role_worker',
        'craftelist_role_auth',
        'craftelist_role_superadmin'
    ];
BEGIN
    FOREACH r IN ARRAY sub_roles LOOP
        EXECUTE format('REVOKE ALL PRIVILEGES ON ALL TABLES IN SCHEMA public FROM %I', r);
        EXECUTE format('REVOKE ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public FROM %I', r);
        EXECUTE format('REVOKE USAGE ON SCHEMA public FROM %I', r);
    END LOOP;
END
$$;
