-- 0007_promotions_public_rls.down.sql
-- Rollback for Phase 6 Task 6b promotions public RLS & unique active code index.

DROP POLICY IF EXISTS public_active_promotions_rw ON promotions;
REVOKE SELECT, UPDATE (quota_used, updated_at) ON promotions FROM craftelist_role_public;
DROP INDEX IF EXISTS uq_promotions_tenant_code_active;
