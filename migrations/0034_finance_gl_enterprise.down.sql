-- 0034_finance_gl_enterprise.down.sql
-- Cleanly reverts Wave D Finance GL schema and extended columns.

DROP TABLE IF EXISTS gateway_settlement_items;
DROP TABLE IF EXISTS gateway_settlements;
DROP TABLE IF EXISTS recurring_expenses;
DROP TABLE IF EXISTS customer_receivables;
DROP TABLE IF EXISTS asset_depreciation_runs;
DROP TABLE IF EXISTS year_end_closing_runs;
DROP TABLE IF EXISTS journal_lines;
DROP TABLE IF EXISTS journal_entries;
DROP TABLE IF EXISTS fiscal_periods;
DROP TABLE IF EXISTS account_mapping_rules;
DROP TABLE IF EXISTS chart_of_accounts;

DROP FUNCTION IF EXISTS check_journal_entry_balanced();

ALTER TABLE capex_assets
    DROP COLUMN IF EXISTS depreciation_start_date,
    DROP COLUMN IF EXISTS depreciation_method,
    DROP COLUMN IF EXISTS salvage_value,
    DROP COLUMN IF EXISTS useful_life_months;

ALTER TABLE tenant_customers
    DROP COLUMN IF EXISTS billing_address,
    DROP COLUMN IF EXISTS payment_term_days,
    DROP COLUMN IF EXISTS credit_limit,
    DROP COLUMN IF EXISTS tax_id_npwp_hint,
    DROP COLUMN IF EXISTS tax_id_npwp_encrypted,
    DROP COLUMN IF EXISTS is_b2b;

DROP TYPE IF EXISTS settlement_item_kind;
DROP TYPE IF EXISTS recurring_cadence;
DROP TYPE IF EXISTS receivable_status;
DROP TYPE IF EXISTS journal_status;
DROP TYPE IF EXISTS gl_cutover_status;
DROP TYPE IF EXISTS fiscal_period_status;
DROP TYPE IF EXISTS normal_balance;
DROP TYPE IF EXISTS account_type;
DROP TYPE IF EXISTS depreciation_method;
