-- 0004_runtime_role_grants.up.sql
-- Craftelist PostgreSQL 16 — Append-Only Runtime Role Grants & Webhook Policies
-- Extends 0003_rls_policies_and_views.up.sql without modifying applied migrations (Invariant #5).

-- 1. Superadmin: manage subscription_plans catalog
GRANT INSERT, UPDATE ON subscription_plans TO craftelist_role_superadmin;

-- 2. Auth role: read default plan during onboarding & manage own UU PDP privacy requests
GRANT SELECT ON subscription_plans TO craftelist_role_auth;
GRANT SELECT, INSERT, UPDATE ON privacy_requests TO craftelist_role_auth;

CREATE POLICY auth_own_privacy_requests ON privacy_requests
    FOR ALL TO craftelist_role_auth
    USING (user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid)
    WITH CHECK (user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid);

-- 3. Webhook role: read webhook HMAC secret & deleted_at (encrypted_api_key stays strictly denied)
GRANT SELECT (encrypted_webhook_secret, key_version, deleted_at)
    ON tenant_payment_gateway_configs TO craftelist_role_webhook;

-- 4. Webhook role: scoped platform invoice/subscription settlement
GRANT SELECT, UPDATE ON subscription_invoices, tenant_subscriptions, tenants
    TO craftelist_role_webhook;

CREATE POLICY webhook_platform_invoices ON subscription_invoices
    FOR ALL TO craftelist_role_webhook
    USING (id = NULLIF(current_setting('app.webhook_invoice_id', true), '')::uuid)
    WITH CHECK (id = NULLIF(current_setting('app.webhook_invoice_id', true), '')::uuid);

CREATE POLICY webhook_platform_subs ON tenant_subscriptions
    FOR ALL TO craftelist_role_webhook
    USING (tenant_id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid);

CREATE POLICY webhook_platform_tenants ON tenants
    FOR ALL TO craftelist_role_webhook
    USING (id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid)
    WITH CHECK (id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid);
