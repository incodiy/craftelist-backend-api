-- Migration 0020 (UP): Harden RBAC composite tenant FKs on outlet_member_assignments (PRD-F-02, ADR-016)
-- Prevents cross-tenant outlet or membership injection even if called directly via SQL,
-- because PostgreSQL FK checks bypass RLS policies.

DELETE FROM outlet_member_assignments oma
USING tenant_memberships tm, outlets o
WHERE tm.id = oma.membership_id
  AND o.id = oma.outlet_id
  AND (oma.tenant_id <> tm.tenant_id OR oma.tenant_id <> o.tenant_id);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_tenant_memberships_tenant_id'
    ) THEN
        ALTER TABLE tenant_memberships
            ADD CONSTRAINT uq_tenant_memberships_tenant_id UNIQUE (tenant_id, id);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'uq_outlets_tenant_id'
    ) THEN
        ALTER TABLE outlets
            ADD CONSTRAINT uq_outlets_tenant_id UNIQUE (tenant_id, id);
    END IF;
END $$;

ALTER TABLE outlet_member_assignments
    DROP CONSTRAINT IF EXISTS outlet_member_assignments_membership_id_fkey,
    DROP CONSTRAINT IF EXISTS outlet_member_assignments_outlet_id_fkey;

ALTER TABLE outlet_member_assignments
    ADD CONSTRAINT outlet_member_assignments_membership_id_fkey
        FOREIGN KEY (tenant_id, membership_id)
        REFERENCES tenant_memberships(tenant_id, id)
        ON DELETE RESTRICT,
    ADD CONSTRAINT outlet_member_assignments_outlet_id_fkey
        FOREIGN KEY (tenant_id, outlet_id)
        REFERENCES outlets(tenant_id, id)
        ON DELETE RESTRICT;
