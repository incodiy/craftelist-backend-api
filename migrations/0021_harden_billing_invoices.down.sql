-- Migration 0021 (DOWN): Revert billing invoice hardening

DROP POLICY IF EXISTS webhook_insert_billing_audit ON security_audit_logs;
REVOKE INSERT ON security_audit_logs FROM craftelist_role_webhook;
REVOKE SELECT ON subscription_plans FROM craftelist_role_webhook;

ALTER TABLE subscription_invoices
    DROP CONSTRAINT IF EXISTS subscription_invoices_subscription_id_fkey;

ALTER TABLE subscription_invoices
    ADD CONSTRAINT subscription_invoices_subscription_id_fkey
        FOREIGN KEY (subscription_id)
        REFERENCES tenant_subscriptions(id)
        ON DELETE RESTRICT;

ALTER TABLE tenant_subscriptions
    DROP CONSTRAINT IF EXISTS uq_tenant_subscriptions_tenant_id;

DROP INDEX IF EXISTS idx_subscription_invoices_plan_id;

ALTER TABLE subscription_invoices
    DROP COLUMN IF EXISTS billing_cycle,
    DROP COLUMN IF EXISTS plan_id;
