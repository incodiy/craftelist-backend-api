-- 0004_runtime_role_grants.down.sql
-- Reverts 0004_runtime_role_grants.up.sql atomically.

DROP POLICY IF EXISTS webhook_platform_tenants ON tenants;
DROP POLICY IF EXISTS webhook_platform_subs ON tenant_subscriptions;
DROP POLICY IF EXISTS webhook_platform_invoices ON subscription_invoices;
REVOKE SELECT, UPDATE ON tenants, tenant_subscriptions, subscription_invoices
    FROM craftelist_role_webhook;

REVOKE SELECT (encrypted_webhook_secret, key_version, deleted_at)
    ON tenant_payment_gateway_configs FROM craftelist_role_webhook;

DROP POLICY IF EXISTS auth_own_privacy_requests ON privacy_requests;
REVOKE SELECT, INSERT, UPDATE ON privacy_requests FROM craftelist_role_auth;
REVOKE SELECT ON subscription_plans FROM craftelist_role_auth;

REVOKE INSERT, UPDATE ON subscription_plans FROM craftelist_role_superadmin;
