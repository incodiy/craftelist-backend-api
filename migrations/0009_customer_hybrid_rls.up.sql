-- 0009_customer_hybrid_rls.up.sql
-- Phase 8 Task 8a-api: Ensure zero-trust RLS policies for craftelist_role_customer
-- on customer_saved_tenants (cross-tenant own rows) and safe read-only tenant/outlet join.

GRANT SELECT ON public_tenant_storefront_view TO craftelist_role_customer;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies
        WHERE schemaname = 'public'
          AND tablename = 'customer_saved_tenants'
          AND policyname = 'customer_saved_tenants_own_rw'
    ) THEN
        CREATE POLICY customer_saved_tenants_own_rw ON customer_saved_tenants
            FOR ALL TO craftelist_role_customer
            USING (customer_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid)
            WITH CHECK (customer_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid);
    END IF;
END $$;
