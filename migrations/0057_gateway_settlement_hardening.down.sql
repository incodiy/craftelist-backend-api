-- Rollback Migration 0057

DROP TRIGGER IF EXISTS trg_gw_settle_no_dup_active_ref ON gateway_settlements;
DROP FUNCTION IF EXISTS check_gw_settlement_no_dup_active_ref();
DROP TRIGGER IF EXISTS trg_gw_settle_items_no_double ON gateway_settlement_items;
DROP FUNCTION IF EXISTS check_gw_settlement_item_no_double();

DROP INDEX IF EXISTS idx_gw_settle_items_order_payment_id;
DROP INDEX IF EXISTS idx_gw_settle_created_by;
DROP INDEX IF EXISTS idx_gw_settle_proof_asset_id;
DROP INDEX IF EXISTS idx_gw_settle_outlet_id;
DROP INDEX IF EXISTS idx_gw_settle_payout_date;
DROP INDEX IF EXISTS uq_gw_settle_reversal_of;
DROP INDEX IF EXISTS uq_gw_settle_provider_bank_ref;

ALTER TABLE gateway_settlements
    DROP CONSTRAINT IF EXISTS chk_gw_settle_bank_ref_nonempty,
    DROP CONSTRAINT IF EXISTS chk_gw_settle_reversal_reason,
    DROP CONSTRAINT IF EXISTS chk_gw_settle_journal_status,
    DROP COLUMN IF EXISTS journal_status,
    DROP COLUMN IF EXISTS payload_hash,
    DROP COLUMN IF EXISTS reversal_reason,
    DROP COLUMN IF EXISTS reversal_of_id,
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS proof_asset_id,
    DROP COLUMN IF EXISTS outlet_id;
