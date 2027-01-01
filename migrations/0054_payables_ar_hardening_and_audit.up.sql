-- Enh-27: Payables & Receivables Hardening, Append-Only Audit, AR Payment History & AR_PAYMENT Cash Kind
-- UP -> DOWN -> UP safe (PG cannot drop enum values; AR_PAYMENT label stays harmlessly on rollback).

ALTER TYPE cash_entry_kind ADD VALUE IF NOT EXISTS 'AR_PAYMENT';

-- 1. Enforce non-overpaid invariant on purchase_orders (matches customer_receivables).
ALTER TABLE purchase_orders
  DROP CONSTRAINT IF EXISTS chk_purchase_orders_paid_lte_total;
ALTER TABLE purchase_orders
  ADD CONSTRAINT chk_purchase_orders_paid_lte_total CHECK (paid_amount <= total_amount);

-- 2. Append-only reversal & idempotency payload hash columns on supplier_payments.
ALTER TABLE supplier_payments
  ADD COLUMN IF NOT EXISTS reversal_of_id UUID NULL REFERENCES supplier_payments(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS reversal_reason TEXT NULL,
  ADD COLUMN IF NOT EXISTS payload_hash TEXT NULL;

ALTER TABLE supplier_payments
  DROP CONSTRAINT IF EXISTS supplier_payments_amount_check;
ALTER TABLE supplier_payments
  ADD CONSTRAINT chk_supplier_payments_amount_nonzero CHECK (
    (reversal_of_id IS NULL AND amount > 0)
    OR (reversal_of_id IS NOT NULL AND amount < 0)
  );

CREATE UNIQUE INDEX IF NOT EXISTS uq_supplier_payments_reversal_of
  ON supplier_payments (tenant_id, reversal_of_id)
  WHERE reversal_of_id IS NOT NULL;

CREATE OR REPLACE FUNCTION trg_fn_block_ap_ar_payment_mutation()
RETURNS TRIGGER AS $$
BEGIN
  RAISE EXCEPTION 'Payment ledger % is append-only (use reversal entry instead)', TG_TABLE_NAME
    USING ERRCODE = '42501';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS trg_supplier_payments_append_only ON supplier_payments;
CREATE TRIGGER trg_supplier_payments_append_only
  BEFORE UPDATE OR DELETE ON supplier_payments
  FOR EACH ROW
  EXECUTE FUNCTION trg_fn_block_ap_ar_payment_mutation();

REVOKE UPDATE, DELETE ON TABLE supplier_payments FROM craftelist_role_tenant;
GRANT SELECT, INSERT ON TABLE supplier_payments TO craftelist_role_tenant;

-- 3. Harden customer_receivables with outlet scoping, actor audit, soft delete, and indexes.
ALTER TABLE customer_receivables
  ADD COLUMN IF NOT EXISTS outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ NULL;

CREATE INDEX IF NOT EXISTS idx_cust_rec_order_id
  ON customer_receivables (order_id) WHERE order_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_cust_rec_outlet_id
  ON customer_receivables (outlet_id) WHERE outlet_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_cust_rec_created_by
  ON customer_receivables (created_by_user_id) WHERE created_by_user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_cust_rec_due_open
  ON customer_receivables (tenant_id, due_date)
  WHERE status NOT IN ('PAID'::receivable_status, 'WRITTEN_OFF'::receivable_status)
    AND deleted_at IS NULL;

-- 4. Append-only receivable_payments installment history table (RLS enforced).
CREATE TABLE IF NOT EXISTS receivable_payments (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
  receivable_id UUID NOT NULL REFERENCES customer_receivables(id) ON DELETE RESTRICT,
  payment_method_id UUID NOT NULL REFERENCES payment_methods(id) ON DELETE RESTRICT,
  amount NUMERIC(18,4) NOT NULL,
  paid_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  proof_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
  notes TEXT NULL,
  idempotency_key VARCHAR(120) NOT NULL,
  payload_hash TEXT NULL,
  reversal_of_id UUID NULL REFERENCES receivable_payments(id) ON DELETE RESTRICT,
  reversal_reason TEXT NULL,
  created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  CONSTRAINT uq_receivable_payments_idem UNIQUE (tenant_id, idempotency_key),
  CONSTRAINT chk_receivable_payments_amount_nonzero CHECK (
    (reversal_of_id IS NULL AND amount > 0)
    OR (reversal_of_id IS NOT NULL AND amount < 0)
  )
);

CREATE INDEX IF NOT EXISTS idx_receivable_payments_tenant_id
  ON receivable_payments (tenant_id);
CREATE INDEX IF NOT EXISTS idx_receivable_payments_receivable_id
  ON receivable_payments (receivable_id);
CREATE INDEX IF NOT EXISTS idx_receivable_payments_payment_method_id
  ON receivable_payments (payment_method_id);
CREATE INDEX IF NOT EXISTS idx_receivable_payments_proof_asset_id
  ON receivable_payments (proof_asset_id) WHERE proof_asset_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_receivable_payments_created_by
  ON receivable_payments (created_by_user_id) WHERE created_by_user_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_receivable_payments_reversal_of
  ON receivable_payments (tenant_id, reversal_of_id)
  WHERE reversal_of_id IS NOT NULL;

ALTER TABLE receivable_payments ENABLE ROW LEVEL SECURITY;
ALTER TABLE receivable_payments FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON receivable_payments;
CREATE POLICY tenant_isolation ON receivable_payments
  FOR ALL TO craftelist_role_tenant
  USING (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid)
  WITH CHECK (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid);

REVOKE ALL ON TABLE receivable_payments FROM PUBLIC, craftelist_role_public, craftelist_role_customer;
GRANT SELECT, INSERT ON TABLE receivable_payments TO craftelist_role_tenant;

DROP TRIGGER IF EXISTS trg_receivable_payments_append_only ON receivable_payments;
CREATE TRIGGER trg_receivable_payments_append_only
  BEFORE UPDATE OR DELETE ON receivable_payments
  FOR EACH ROW
  EXECUTE FUNCTION trg_fn_block_ap_ar_payment_mutation();
