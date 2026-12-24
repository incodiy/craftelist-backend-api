-- 0008_worker_notifications_rls.down.sql
-- Rollback for Phase 6 Task 6c worker notification grants & dedup index.

DROP INDEX IF EXISTS idx_notification_logs_dedup_recent;
DROP POLICY IF EXISTS worker_all_tenants_read ON tenants;
DROP POLICY IF EXISTS worker_all_tenants_inventory_items ON inventory_items;
REVOKE SELECT ON user_device_tokens, tenants, inventory_items FROM craftelist_role_worker;
