-- 0006_worker_privacy_rls.up.sql
-- Craftelist PostgreSQL 16 — Append-Only Worker Least-Privilege Grants for UU PDP Export
-- Task 5g (F7: craftelist-worker privacy export job). Extends 0003/0004 without altering applied migrations.

GRANT SELECT ON
    users,
    privacy_consents,
    tenant_memberships,
    customer_saved_tenants,
    order_items
    TO craftelist_role_worker;

GRANT SELECT, INSERT ON private_assets TO craftelist_role_worker;

CREATE POLICY worker_read_order_items ON order_items
    FOR SELECT TO craftelist_role_worker USING (true);

CREATE POLICY worker_read_users ON users
    FOR SELECT TO craftelist_role_worker USING (true);

CREATE POLICY worker_read_privacy_consents ON privacy_consents
    FOR SELECT TO craftelist_role_worker USING (true);

CREATE POLICY worker_read_tenant_memberships ON tenant_memberships
    FOR SELECT TO craftelist_role_worker USING (true);

CREATE POLICY worker_read_customer_saved_tenants ON customer_saved_tenants
    FOR SELECT TO craftelist_role_worker USING (true);

CREATE POLICY worker_privacy_export_assets_select ON private_assets
    FOR SELECT TO craftelist_role_worker
    USING (asset_kind = 'PRIVACY_EXPORT');

CREATE POLICY worker_privacy_export_assets_insert ON private_assets
    FOR INSERT TO craftelist_role_worker
    WITH CHECK (asset_kind = 'PRIVACY_EXPORT');
