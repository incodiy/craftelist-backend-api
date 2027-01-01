-- Revert Enh-27 (0054): note enum value cash_entry_kind 'AR_PAYMENT' is retained safely (PG limitation).

DROP TRIGGER IF EXISTS trg_receivable_payments_append_only ON receivable_payments;
DROP POLICY IF EXISTS tenant_isolation ON receivable_payments;
DROP TABLE IF EXISTS receivable_payments;

DROP INDEX IF EXISTS idx_cust_rec_due_open;
DROP INDEX IF EXISTS idx_cust_rec_created_by;
DROP INDEX IF EXISTS idx_cust_rec_outlet_id;
DROP INDEX IF EXISTS idx_cust_rec_order_id;
ALTER TABLE customer_receivables
  DROP COLUMN IF EXISTS deleted_at,
  DROP COLUMN IF EXISTS created_by_user_id,
  DROP COLUMN IF EXISTS outlet_id;

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE supplier_payments TO craftelist_role_tenant;
DROP TRIGGER IF EXISTS trg_supplier_payments_append_only ON supplier_payments;
DROP FUNCTION IF EXISTS trg_fn_block_ap_ar_payment_mutation();

DROP INDEX IF EXISTS uq_supplier_payments_reversal_of;
ALTER TABLE supplier_payments
  DROP CONSTRAINT IF EXISTS chk_supplier_payments_amount_nonzero;
ALTER TABLE supplier_payments
  ADD CONSTRAINT supplier_payments_amount_check CHECK (amount > 0);
ALTER TABLE supplier_payments
  DROP COLUMN IF EXISTS payload_hash,
  DROP COLUMN IF EXISTS reversal_reason,
  DROP COLUMN IF EXISTS reversal_of_id;

ALTER TABLE purchase_orders
  DROP CONSTRAINT IF EXISTS chk_purchase_orders_paid_lte_total;
