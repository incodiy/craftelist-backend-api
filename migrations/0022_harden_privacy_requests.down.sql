-- Migration 0022 (DOWN): Revert privacy_requests reason column and auth UU PDP grants

DROP POLICY IF EXISTS auth_read_own_saved_tenants ON customer_saved_tenants;
DROP POLICY IF EXISTS auth_insert_own_privacy_audit ON security_audit_logs;

REVOKE SELECT ON customer_saved_tenants FROM craftelist_role_auth;
REVOKE INSERT ON security_audit_logs FROM craftelist_role_auth;

ALTER TABLE privacy_requests
    DROP COLUMN IF EXISTS reason;
