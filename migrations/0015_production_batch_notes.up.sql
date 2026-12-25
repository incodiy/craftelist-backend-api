-- Append-only migration: persist optional kitchen notes on production batches
ALTER TABLE production_batches
    ADD COLUMN IF NOT EXISTS notes TEXT NULL;
