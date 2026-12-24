-- 0007_promotions_public_rls.up.sql
-- Craftelist PostgreSQL 16 — Append-Only Promotions Unique Index & Public Storefront RLS
-- Phase 6 Task 6b (PRD-F-22). Extends 0002..0006 without altering applied migrations (Invariant #5).

-- 1. Prevent duplicate active promo codes per tenant (case-insensitive)
CREATE UNIQUE INDEX IF NOT EXISTS uq_promotions_tenant_code_active
    ON promotions (tenant_id, UPPER(code))
    WHERE deleted_at IS NULL;

-- 2. Least-privilege grant for public storefront voucher validation & atomic quota_used increment
GRANT SELECT, UPDATE (quota_used, updated_at)
    ON promotions TO craftelist_role_public;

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
