-- 0010_customer_saved_tenants_force_rls.down.sql
ALTER TABLE customer_saved_tenants NO FORCE ROW LEVEL SECURITY;
ALTER TABLE customer_saved_tenants DISABLE ROW LEVEL SECURITY;
