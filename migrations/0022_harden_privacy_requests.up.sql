-- Migration 0022 (UP): Add reason column to privacy_requests and least-privilege auth grants for UU PDP (PRD-F-02, ADR-016)

ALTER TABLE privacy_requests
    ADD COLUMN IF NOT EXISTS reason TEXT NULL;

GRANT INSERT ON security_audit_logs TO craftelist_role_auth;
GRANT SELECT ON customer_saved_tenants TO craftelist_role_auth;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies
        WHERE schemaname = 'public'
          AND tablename = 'security_audit_logs'
          AND policyname = 'auth_insert_own_privacy_audit'
    ) THEN
        CREATE POLICY auth_insert_own_privacy_audit ON security_audit_logs
            FOR INSERT TO craftelist_role_auth
            WITH CHECK (actor_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_policies
        WHERE schemaname = 'public'
          AND tablename = 'customer_saved_tenants'
          AND policyname = 'auth_read_own_saved_tenants'
    ) THEN
        CREATE POLICY auth_read_own_saved_tenants ON customer_saved_tenants
            FOR SELECT TO craftelist_role_auth
            USING (customer_user_id = NULLIF(current_setting('app.current_user_id', true), '')::uuid);
    END IF;
END $$;
