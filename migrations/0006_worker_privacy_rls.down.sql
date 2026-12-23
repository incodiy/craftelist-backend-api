-- 0006_worker_privacy_rls.down.sql
-- Rollback for 0006_worker_privacy_rls.up.sql

DROP POLICY IF EXISTS worker_privacy_export_assets_insert ON private_assets;
DROP POLICY IF EXISTS worker_privacy_export_assets_select ON private_assets;
DROP POLICY IF EXISTS worker_read_customer_saved_tenants ON customer_saved_tenants;
DROP POLICY IF EXISTS worker_read_tenant_memberships ON tenant_memberships;
DROP POLICY IF EXISTS worker_read_privacy_consents ON privacy_consents;
DROP POLICY IF EXISTS worker_read_order_items ON order_items;
DROP POLICY IF EXISTS worker_read_users ON users;

REVOKE SELECT, INSERT ON private_assets FROM craftelist_role_worker;
REVOKE SELECT ON
    users,
    privacy_consents,
    tenant_memberships,
    customer_saved_tenants,
    order_items
    FROM craftelist_role_worker;
