-- 0047_promotions_overhaul_and_redemptions.down.sql
-- Rollback for 0047_promotions_overhaul_and_redemptions.up.sql

DROP POLICY IF EXISTS worker_promotions_quota_update ON promotions;
DROP POLICY IF EXISTS worker_promotions_select ON promotions;
DROP POLICY IF EXISTS public_promotions_quota_update ON promotions;
DROP POLICY IF EXISTS public_promotions_select ON promotions;

REVOKE UPDATE (quota_used, updated_at) ON promotions FROM craftelist_role_worker;
REVOKE SELECT ON promotions FROM craftelist_role_worker;

CREATE POLICY public_active_promotions_rw ON promotions
    FOR ALL TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    )
    WITH CHECK (
        deleted_at IS NULL
        AND is_active = true
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

DROP TABLE IF EXISTS tenant_role_policies;
DROP TABLE IF EXISTS promotion_bundle_items;
DROP TABLE IF EXISTS promotion_redemptions;

DROP INDEX IF EXISTS idx_orders_promotion_id;
ALTER TABLE orders
    DROP COLUMN IF EXISTS promo_code_snapshot,
    DROP COLUMN IF EXISTS promotion_id;

ALTER TABLE promotions
    DROP CONSTRAINT IF EXISTS chk_promotions_percent_cap,
    DROP CONSTRAINT IF EXISTS chk_promotions_valid_window,
    DROP COLUMN IF EXISTS bundle_min_qty,
    DROP COLUMN IF EXISTS channel_scope,
    DROP COLUMN IF EXISTS max_uses_per_customer,
    DROP COLUMN IF EXISTS max_discount_amount,
    DROP COLUMN IF EXISTS description,
    DROP COLUMN IF EXISTS title;
