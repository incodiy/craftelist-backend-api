-- Migration 0030 (UP): Enhanced Multi-Slot BYO Payment Gateway System (PRD-F-12, PRD-F-13)
-- 1. Adds ESPAY provider and explicit FSM enums for environment, checkout mode, fee bearer & calc mode.
-- 2. Upgrades tenant_payment_gateway_configs from UNIQUE(tenant_id, provider) to UNIQUE(tenant_id, provider, environment).
-- 3. Creates tenant_gateway_channel_configs & append-only gateway_webhook_logs with forced RLS.
-- 4. Adds fee snapshot columns to orders & order_payments.
-- 5. Preserves ADR-016: craftelist_role_webhook remains strictly DENIED SELECT on encrypted_api_key.

ALTER TYPE payment_gateway_provider ADD VALUE IF NOT EXISTS 'ESPAY';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'gateway_environment') THEN
        CREATE TYPE gateway_environment AS ENUM ('SANDBOX', 'PRODUCTION');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'gateway_checkout_mode') THEN
        CREATE TYPE gateway_checkout_mode AS ENUM ('HOSTED', 'CORE_API');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'gateway_fee_bearer') THEN
        CREATE TYPE gateway_fee_bearer AS ENUM ('CUSTOMER', 'MERCHANT', 'SPLIT');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'gateway_fee_calc_mode') THEN
        CREATE TYPE gateway_fee_calc_mode AS ENUM ('FLAT', 'PERCENT', 'MIXED');
    END IF;
END $$;

ALTER TABLE tenant_payment_gateway_configs
    ADD COLUMN IF NOT EXISTS environment gateway_environment NOT NULL DEFAULT 'SANDBOX',
    ADD COLUMN IF NOT EXISTS is_active_primary BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS checkout_mode gateway_checkout_mode NOT NULL DEFAULT 'HOSTED',
    ADD COLUMN IF NOT EXISTS merchant_id VARCHAR(120) NULL,
    ADD COLUMN IF NOT EXISTS public_client_key VARCHAR(255) NULL,
    ADD COLUMN IF NOT EXISTS encrypted_signature_key BYTEA NULL,
    ADD COLUMN IF NOT EXISTS encrypted_callback_password BYTEA NULL,
    ADD COLUMN IF NOT EXISTS api_key_hint VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS webhook_secret_hint VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS signature_key_hint VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS callback_password_hint VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS fee_bearer gateway_fee_bearer NOT NULL DEFAULT 'CUSTOMER',
    ADD COLUMN IF NOT EXISTS fee_split_merchant_pct NUMERIC(5,2) NOT NULL DEFAULT 50.00 CHECK (fee_split_merchant_pct >= 0 AND fee_split_merchant_pct <= 100),
    ADD COLUMN IF NOT EXISTS fee_tax_rate_percent NUMERIC(5,2) NOT NULL DEFAULT 11.00 CHECK (fee_tax_rate_percent >= 0 AND fee_tax_rate_percent <= 50),
    ADD COLUMN IF NOT EXISTS expiry_minutes INT NOT NULL DEFAULT 1440 CHECK (expiry_minutes >= 15 AND expiry_minutes <= 10080),
    ADD COLUMN IF NOT EXISTS auto_confirm_order BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS last_tested_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS last_test_status VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS last_test_latency_ms INT NULL,
    ADD COLUMN IF NOT EXISTS last_test_message VARCHAR(255) NULL;

-- Replace legacy UNIQUE(tenant_id, provider) with UNIQUE(tenant_id, provider, environment)
ALTER TABLE tenant_payment_gateway_configs DROP CONSTRAINT IF EXISTS uq_tenant_gateway_provider;
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_tenant_gateway_provider_env'
    ) THEN
        ALTER TABLE tenant_payment_gateway_configs
            ADD CONSTRAINT uq_tenant_gateway_provider_env UNIQUE (tenant_id, provider, environment);
    END IF;
END $$;

CREATE UNIQUE INDEX IF NOT EXISTS uq_gateway_primary_per_tenant
    ON tenant_payment_gateway_configs (tenant_id)
    WHERE is_active_primary = TRUE AND deleted_at IS NULL;

-- Ensure at most one existing enabled slot is flagged primary without breaking legacy rows
WITH first_enabled AS (
    SELECT DISTINCT ON (tenant_id) id
    FROM tenant_payment_gateway_configs
    WHERE is_enabled = TRUE AND deleted_at IS NULL
    ORDER BY tenant_id, updated_at DESC
)
UPDATE tenant_payment_gateway_configs g
SET is_active_primary = TRUE
FROM first_enabled fe
WHERE g.id = fe.id
  AND NOT EXISTS (
      SELECT 1 FROM tenant_payment_gateway_configs g2
      WHERE g2.tenant_id = g.tenant_id AND g2.is_active_primary = TRUE AND g2.deleted_at IS NULL
  );

-- Channel enablement & gross-up MDR rules per (tenant_id, gateway_config_id, channel_code)
CREATE TABLE IF NOT EXISTS tenant_gateway_channel_configs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    gateway_config_id UUID NOT NULL REFERENCES tenant_payment_gateway_configs(id) ON DELETE RESTRICT,
    channel_code VARCHAR(40) NOT NULL,
    label VARCHAR(120) NOT NULL,
    category VARCHAR(32) NOT NULL DEFAULT 'VA',
    is_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    fee_mode gateway_fee_calc_mode NOT NULL DEFAULT 'FLAT',
    flat_fee_amount NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (flat_fee_amount >= 0),
    percent_fee_rate NUMERIC(6,4) NOT NULL DEFAULT 0 CHECK (percent_fee_rate >= 0 AND percent_fee_rate < 50),
    include_ppn BOOLEAN NOT NULL DEFAULT TRUE,
    payment_method_id UUID NULL REFERENCES payment_methods(id) ON DELETE RESTRICT,
    sort_order INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_gateway_channel_config UNIQUE (gateway_config_id, channel_code)
);
CREATE INDEX IF NOT EXISTS idx_gw_channel_tenant_id ON tenant_gateway_channel_configs (tenant_id);
CREATE INDEX IF NOT EXISTS idx_gw_channel_config_id ON tenant_gateway_channel_configs (gateway_config_id);
CREATE INDEX IF NOT EXISTS idx_gw_channel_payment_method_id ON tenant_gateway_channel_configs (payment_method_id) WHERE payment_method_id IS NOT NULL;

ALTER TABLE tenant_gateway_channel_configs ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_gateway_channel_configs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation ON tenant_gateway_channel_configs;
CREATE POLICY tenant_isolation ON tenant_gateway_channel_configs
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenant_gateway_channel_configs TO craftelist_role_tenant;

-- Append-only masked audit log for connection pings, outbound charges & inbound webhooks
CREATE TABLE IF NOT EXISTS gateway_webhook_logs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    gateway_config_id UUID NULL REFERENCES tenant_payment_gateway_configs(id) ON DELETE SET NULL,
    provider payment_gateway_provider NOT NULL,
    environment gateway_environment NOT NULL,
    direction VARCHAR(16) NOT NULL CHECK (direction IN ('INBOUND', 'OUTBOUND', 'TEST_PING')),
    event_type VARCHAR(80) NOT NULL,
    order_no VARCHAR(60) NULL,
    http_status INT NOT NULL DEFAULT 0,
    latency_ms INT NULL,
    signature_valid BOOLEAN NULL,
    idempotency_key VARCHAR(160) NULL,
    payload_masked_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    error_summary TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_gw_logs_tenant_created ON gateway_webhook_logs (tenant_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_gw_logs_config_id ON gateway_webhook_logs (gateway_config_id) WHERE gateway_config_id IS NOT NULL;

ALTER TABLE gateway_webhook_logs ENABLE ROW LEVEL SECURITY;
ALTER TABLE gateway_webhook_logs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_read ON gateway_webhook_logs;
CREATE POLICY tenant_isolation_read ON gateway_webhook_logs
    FOR SELECT TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
DROP POLICY IF EXISTS tenant_isolation_insert ON gateway_webhook_logs;
CREATE POLICY tenant_isolation_insert ON gateway_webhook_logs
    FOR INSERT TO craftelist_role_tenant
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);
DROP POLICY IF EXISTS webhook_insert_log ON gateway_webhook_logs;
CREATE POLICY webhook_insert_log ON gateway_webhook_logs
    FOR INSERT TO craftelist_role_webhook
    WITH CHECK (
        tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid
        OR tenant_id = NULLIF(current_setting('app.webhook_tenant_id', true), '')::uuid
    );
GRANT SELECT, INSERT ON TABLE gateway_webhook_logs TO craftelist_role_tenant;
GRANT INSERT ON TABLE gateway_webhook_logs TO craftelist_role_webhook;

-- Fee snapshot columns on orders & order_payments (Invariant #11 & #15)
ALTER TABLE orders
    ADD COLUMN IF NOT EXISTS payment_fee_amount NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (payment_fee_amount >= 0),
    ADD COLUMN IF NOT EXISTS payment_fee_merchant_amount NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (payment_fee_merchant_amount >= 0),
    ADD COLUMN IF NOT EXISTS payment_fee_bearer_snapshot gateway_fee_bearer NULL;

ALTER TABLE order_payments
    ADD COLUMN IF NOT EXISTS gateway_fee_amount NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (gateway_fee_amount >= 0),
    ADD COLUMN IF NOT EXISTS gateway_channel_code VARCHAR(40) NULL;

-- Column-level grants for craftelist_role_webhook (encrypted_api_key stays STRICTLY DENIED per ADR-016)
GRANT SELECT (environment, merchant_id, encrypted_signature_key, encrypted_callback_password)
    ON tenant_payment_gateway_configs TO craftelist_role_webhook;
