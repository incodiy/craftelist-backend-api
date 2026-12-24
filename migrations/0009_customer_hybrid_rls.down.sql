-- 0009_customer_hybrid_rls.down.sql
DROP POLICY IF EXISTS customer_saved_tenants_own_rw ON customer_saved_tenants;
REVOKE SELECT ON public_tenant_storefront_view FROM craftelist_role_customer;
