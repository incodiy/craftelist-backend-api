-- 0010_customer_saved_tenants_force_rls.up.sql
-- Gate G4 Task 9b Security Audit remediation: enable & FORCE RLS on customer_saved_tenants.
ALTER TABLE customer_saved_tenants ENABLE ROW LEVEL SECURITY;
ALTER TABLE customer_saved_tenants FORCE ROW LEVEL SECURITY;
