-- Migration 0021 (UP): Harden SaaS billing invoices, composite FKs, webhook grants, and clean test plans (PRD-F-03, ADR-012, ADR-016)

ALTER TABLE subscription_invoices
    ADD COLUMN IF NOT EXISTS plan_id UUID NULL REFERENCES subscription_plans(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS billing_cycle subscription_billing_cycle NOT NULL DEFAULT 'MONTHLY'::subscription_billing_cycle;

CREATE INDEX IF NOT EXISTS idx_subscription_invoices_plan_id
    ON subscription_invoices (plan_id)
    WHERE plan_id IS NOT NULL;

-- Backfill plan_id on historical invoices from their linked subscription
UPDATE subscription_invoices si
SET plan_id = ts.plan_id
FROM tenant_subscriptions ts
WHERE ts.id = si.subscription_id
  AND si.plan_id IS NULL;

-- Ensure composite uniqueness on tenant_subscriptions for cross-tenant FK integrity
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_tenant_subscriptions_tenant_id'
    ) THEN
        ALTER TABLE tenant_subscriptions
            ADD CONSTRAINT uq_tenant_subscriptions_tenant_id UNIQUE (tenant_id, id);
    END IF;
END $$;

ALTER TABLE subscription_invoices
    DROP CONSTRAINT IF EXISTS subscription_invoices_subscription_id_fkey;

ALTER TABLE subscription_invoices
    ADD CONSTRAINT subscription_invoices_subscription_id_fkey
        FOREIGN KEY (tenant_id, subscription_id)
        REFERENCES tenant_subscriptions(tenant_id, id)
        ON DELETE RESTRICT;

-- Deactivate polluted test-runner plans without breaking historical FK links
UPDATE subscription_plans
SET is_active = FALSE,
    updated_at = NOW()
WHERE code ~ '^(COMP|STARTER)_[0-9A-F]{12}$'
  AND is_active = TRUE;

-- Least-privilege grants for platform webhook settlement (white_label_enabled sync + audit log)
GRANT SELECT ON subscription_plans TO craftelist_role_webhook;
GRANT INSERT ON security_audit_logs TO craftelist_role_webhook;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies
        WHERE schemaname = 'public'
          AND tablename = 'security_audit_logs'
          AND policyname = 'webhook_insert_billing_audit'
    ) THEN
        CREATE POLICY webhook_insert_billing_audit ON security_audit_logs
            FOR INSERT TO craftelist_role_webhook
            WITH CHECK (tenant_id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid);
    END IF;
END $$;
