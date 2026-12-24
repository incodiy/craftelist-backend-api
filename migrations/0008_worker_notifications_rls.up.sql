-- 0008_worker_notifications_rls.up.sql
-- Craftelist PostgreSQL 16 — Append-Only Worker Notification Grants & Dedup Cooldown Index
-- Phase 6 Task 6c (PRD-F-15, PRD-F-16). Extends 0002..0007 without altering applied migrations (Invariant #5).

-- 1. Least-privilege SELECT grants for craftelist_role_worker to evaluate inventory alerts & device tokens
GRANT SELECT ON inventory_items, tenants, user_device_tokens TO craftelist_role_worker;

-- 2. Explicit RLS policies for craftelist_role_worker
CREATE POLICY worker_all_tenants_inventory_items ON inventory_items
    FOR SELECT TO craftelist_role_worker USING (true);
CREATE POLICY worker_all_tenants_read ON tenants
    FOR SELECT TO craftelist_role_worker USING (true);

-- 3. Supporting index for 24-hour dedup_key cooldown checks on notification_logs
CREATE INDEX IF NOT EXISTS idx_notification_logs_dedup_recent
    ON notification_logs (tenant_id, dedup_key, created_at DESC)
    WHERE dedup_key IS NOT NULL;
