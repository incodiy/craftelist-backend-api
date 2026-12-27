-- Migration 0030 (DOWN): Rollback enhanced payment gateway columns & tables
-- Note: PostgreSQL does not drop single ENUM value ('ESPAY') without recreating the type.

REVOKE SELECT (environment, merchant_id, encrypted_signature_key, encrypted_callback_password)
    ON tenant_payment_gateway_configs FROM craftelist_role_webhook;

ALTER TABLE order_payments
    DROP COLUMN IF EXISTS gateway_channel_code,
    DROP COLUMN IF EXISTS gateway_fee_amount;

ALTER TABLE orders
    DROP COLUMN IF EXISTS payment_fee_bearer_snapshot,
    DROP COLUMN IF EXISTS payment_fee_merchant_amount,
    DROP COLUMN IF EXISTS payment_fee_amount;

REVOKE ALL ON TABLE gateway_webhook_logs FROM craftelist_role_webhook;
REVOKE ALL ON TABLE gateway_webhook_logs FROM craftelist_role_tenant;
DROP POLICY IF EXISTS webhook_insert_log ON gateway_webhook_logs;
DROP POLICY IF EXISTS tenant_isolation_insert ON gateway_webhook_logs;
DROP POLICY IF EXISTS tenant_isolation_read ON gateway_webhook_logs;
DROP TABLE IF EXISTS gateway_webhook_logs;

REVOKE ALL ON TABLE tenant_gateway_channel_configs FROM craftelist_role_tenant;
DROP POLICY IF EXISTS tenant_isolation ON tenant_gateway_channel_configs;
DROP TABLE IF EXISTS tenant_gateway_channel_configs;

DROP INDEX IF EXISTS uq_gateway_primary_per_tenant;
ALTER TABLE tenant_payment_gateway_configs DROP CONSTRAINT IF EXISTS uq_tenant_gateway_provider_env;

ALTER TABLE tenant_payment_gateway_configs
    DROP COLUMN IF EXISTS last_test_message,
    DROP COLUMN IF EXISTS last_test_latency_ms,
    DROP COLUMN IF EXISTS last_test_status,
    DROP COLUMN IF EXISTS last_tested_at,
    DROP COLUMN IF EXISTS auto_confirm_order,
    DROP COLUMN IF EXISTS expiry_minutes,
    DROP COLUMN IF EXISTS fee_tax_rate_percent,
    DROP COLUMN IF EXISTS fee_split_merchant_pct,
    DROP COLUMN IF EXISTS fee_bearer,
    DROP COLUMN IF EXISTS callback_password_hint,
    DROP COLUMN IF EXISTS signature_key_hint,
    DROP COLUMN IF EXISTS webhook_secret_hint,
    DROP COLUMN IF EXISTS api_key_hint,
    DROP COLUMN IF EXISTS encrypted_callback_password,
    DROP COLUMN IF EXISTS encrypted_signature_key,
    DROP COLUMN IF EXISTS public_client_key,
    DROP COLUMN IF EXISTS merchant_id,
    DROP COLUMN IF EXISTS checkout_mode,
    DROP COLUMN IF EXISTS is_active_primary,
    DROP COLUMN IF EXISTS environment;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_tenant_gateway_provider'
    ) THEN
        ALTER TABLE tenant_payment_gateway_configs
            ADD CONSTRAINT uq_tenant_gateway_provider UNIQUE (tenant_id, provider);
    END IF;
END $$;

DROP TYPE IF EXISTS gateway_fee_calc_mode;
DROP TYPE IF EXISTS gateway_fee_bearer;
DROP TYPE IF EXISTS gateway_checkout_mode;
DROP TYPE IF EXISTS gateway_environment;
