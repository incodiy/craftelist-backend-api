-- 0031_entitlements_and_rbac_roles.down.sql
-- Reverts Wave A1 Entitlements & recreates tenant_member_role back to 4 values (PG16 safe pattern).

DROP FUNCTION IF EXISTS get_tenant_dependency_flags(UUID);

DROP TRIGGER IF EXISTS trg_tenant_override_tier_check ON tenant_entitlement_overrides;
DROP TRIGGER IF EXISTS trg_plan_entitlements_tier_check ON plan_entitlements;
DROP FUNCTION IF EXISTS validate_entitlement_tier_allowed();

DROP TABLE IF EXISTS tenant_module_usage;
DROP TABLE IF EXISTS tenant_entitlement_overrides;
DROP TABLE IF EXISTS plan_entitlements;
DROP TABLE IF EXISTS feature_modules;

DROP TYPE IF EXISTS module_usage_tier;
DROP TYPE IF EXISTS module_tier;

-- Guard & recreate tenant_member_role without HR_ADMIN / FINANCE_ADMIN (PG16 forbids DROP VALUE)
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM tenant_memberships
        WHERE role::text IN ('HR_ADMIN', 'FINANCE_ADMIN')
    ) THEN
        RAISE EXCEPTION 'Rollback dibatalkan: masih terdapat tenant_memberships dengan peran HR_ADMIN atau FINANCE_ADMIN';
    END IF;

    IF EXISTS (
        SELECT 1 FROM pg_enum e
        JOIN pg_type t ON t.oid = e.enumtypid
        WHERE t.typname = 'tenant_member_role'
          AND e.enumlabel IN ('HR_ADMIN', 'FINANCE_ADMIN')
    ) THEN
        ALTER TYPE tenant_member_role RENAME TO tenant_member_role_old;
        CREATE TYPE tenant_member_role AS ENUM ('OWNER', 'ADMIN_OUTLET', 'CASHIER', 'KITCHEN_WAREHOUSE');
        ALTER TABLE tenant_memberships
            ALTER COLUMN role TYPE tenant_member_role
            USING role::text::tenant_member_role;
        DROP TYPE tenant_member_role_old;
    END IF;
END $$;
