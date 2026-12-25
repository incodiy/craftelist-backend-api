-- 0014_inventory_lot_code_unique.up.sql
-- Enforce unique active lot_code per tenant for PURCHASE lots (`Kode Lot Unik`).
-- TRANSFER lots are intentionally excluded because destination lots inherit source lot_code.

CREATE UNIQUE INDEX IF NOT EXISTS uq_inventory_lots_purchase_code_active
    ON inventory_lots (tenant_id, UPPER(lot_code))
    WHERE source_type = 'PURCHASE'::inventory_lot_source_type
      AND deleted_at IS NULL;
