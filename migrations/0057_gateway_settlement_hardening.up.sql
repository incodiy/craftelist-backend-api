-- Migration 0057: Gateway Settlement Hardening, Anti-Double-Settlement & Append-Only Reversal (Enh-30)

ALTER TABLE gateway_settlements
    ADD COLUMN IF NOT EXISTS outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS proof_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS reversal_of_id UUID NULL REFERENCES gateway_settlements(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS reversal_reason TEXT NULL,
    ADD COLUMN IF NOT EXISTS payload_hash TEXT NULL,
    ADD COLUMN IF NOT EXISTS journal_status VARCHAR(32) NOT NULL DEFAULT 'PRE_CUTOVER';

-- Existing rows with a linked journal entry are POSTED; historical rows remain PRE_CUTOVER.
-- Temporarily disable only the append-only trigger for this schema migration backfill.
ALTER TABLE gateway_settlements DISABLE TRIGGER trg_gateway_settlements_append_only;
UPDATE gateway_settlements
SET journal_status = CASE WHEN journal_entry_id IS NOT NULL THEN 'POSTED' ELSE 'PRE_CUTOVER' END
WHERE journal_status = 'PRE_CUTOVER' AND journal_entry_id IS NOT NULL;
ALTER TABLE gateway_settlements ENABLE TRIGGER trg_gateway_settlements_append_only;

ALTER TABLE gateway_settlements
    DROP CONSTRAINT IF EXISTS chk_gw_settle_journal_status;
ALTER TABLE gateway_settlements
    ADD CONSTRAINT chk_gw_settle_journal_status
    CHECK (journal_status IN ('POSTED', 'PRE_CUTOVER', 'REVERSAL'));

ALTER TABLE gateway_settlements
    DROP CONSTRAINT IF EXISTS chk_gw_settle_reversal_reason;
ALTER TABLE gateway_settlements
    ADD CONSTRAINT chk_gw_settle_reversal_reason
    CHECK (reversal_of_id IS NULL OR length(trim(COALESCE(reversal_reason, ''))) >= 5);

ALTER TABLE gateway_settlements
    DROP CONSTRAINT IF EXISTS chk_gw_settle_bank_ref_nonempty;
ALTER TABLE gateway_settlements
    ADD CONSTRAINT chk_gw_settle_bank_ref_nonempty
    CHECK (length(trim(bank_reference)) > 0);

DROP INDEX IF EXISTS uq_gw_settle_provider_bank_ref;

-- Prevent duplicate active (non-reversed) bank_reference per (tenant, provider),
-- while allowing re-entry of the same bank reference after a batch reversal.
CREATE OR REPLACE FUNCTION check_gw_settlement_no_dup_active_ref()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.reversal_of_id IS NOT NULL THEN
        RETURN NEW;
    END IF;
    IF EXISTS (
        SELECT 1 FROM gateway_settlements gs
        WHERE gs.tenant_id = NEW.tenant_id
          AND gs.provider = NEW.provider
          AND UPPER(gs.bank_reference) = UPPER(NEW.bank_reference)
          AND gs.reversal_of_id IS NULL
          AND NOT EXISTS (
              SELECT 1 FROM gateway_settlements rev
              WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id
          )
    ) THEN
        RAISE EXCEPTION 'Referensi bank % untuk provider % sudah aktif tercatat', NEW.bank_reference, NEW.provider
            USING ERRCODE = '23505';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_gw_settle_no_dup_active_ref ON gateway_settlements;
CREATE TRIGGER trg_gw_settle_no_dup_active_ref
    BEFORE INSERT ON gateway_settlements
    FOR EACH ROW EXECUTE FUNCTION check_gw_settlement_no_dup_active_ref();

CREATE UNIQUE INDEX IF NOT EXISTS uq_gw_settle_reversal_of
    ON gateway_settlements (tenant_id, reversal_of_id)
    WHERE reversal_of_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_gw_settle_payout_date
    ON gateway_settlements (tenant_id, payout_date DESC);

CREATE INDEX IF NOT EXISTS idx_gw_settle_outlet_id
    ON gateway_settlements (outlet_id) WHERE outlet_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_gw_settle_proof_asset_id
    ON gateway_settlements (proof_asset_id) WHERE proof_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_gw_settle_created_by
    ON gateway_settlements (created_by_user_id) WHERE created_by_user_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_gw_settle_items_order_payment_id
    ON gateway_settlement_items (tenant_id, order_payment_id)
    WHERE order_payment_id IS NOT NULL;

-- Prevent double-settlement of the same order_payment_id while allowing re-settlement
-- after the original settlement batch has been reversed (append-only reversal).
CREATE OR REPLACE FUNCTION check_gw_settlement_item_no_double()
RETURNS TRIGGER LANGUAGE plpgsql AS $$
DECLARE
    parent_is_reversal BOOLEAN;
    conflict_exists BOOLEAN;
BEGIN
    IF NEW.order_payment_id IS NULL OR NEW.item_kind <> 'PAYMENT'::settlement_item_kind THEN
        RETURN NEW;
    END IF;

    SELECT (reversal_of_id IS NOT NULL) INTO parent_is_reversal
    FROM gateway_settlements
    WHERE id = NEW.settlement_id AND tenant_id = NEW.tenant_id;

    IF COALESCE(parent_is_reversal, FALSE) THEN
        RETURN NEW;
    END IF;

    SELECT EXISTS (
        SELECT 1
        FROM gateway_settlement_items gsi
        JOIN gateway_settlements gs ON gs.id = gsi.settlement_id AND gs.tenant_id = gsi.tenant_id
        WHERE gsi.tenant_id = NEW.tenant_id
          AND gsi.order_payment_id = NEW.order_payment_id
          AND gsi.item_kind = 'PAYMENT'::settlement_item_kind
          AND gs.reversal_of_id IS NULL
          AND NOT EXISTS (
              SELECT 1 FROM gateway_settlements rev
              WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id
          )
    ) INTO conflict_exists;

    IF conflict_exists THEN
        RAISE EXCEPTION 'order_payment_id % sudah masuk batch settlement aktif (double-settlement ditolak)', NEW.order_payment_id
            USING ERRCODE = '23505';
    END IF;

    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_gw_settle_items_no_double ON gateway_settlement_items;
CREATE TRIGGER trg_gw_settle_items_no_double
    BEFORE INSERT ON gateway_settlement_items
    FOR EACH ROW EXECUTE FUNCTION check_gw_settlement_item_no_double();
