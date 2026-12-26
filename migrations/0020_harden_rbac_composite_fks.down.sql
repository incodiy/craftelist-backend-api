-- Migration 0020 (DOWN): Revert composite tenant FKs on outlet_member_assignments to single-column FKs

ALTER TABLE outlet_member_assignments
    DROP CONSTRAINT IF EXISTS outlet_member_assignments_membership_id_fkey,
    DROP CONSTRAINT IF EXISTS outlet_member_assignments_outlet_id_fkey;

ALTER TABLE outlet_member_assignments
    ADD CONSTRAINT outlet_member_assignments_membership_id_fkey
        FOREIGN KEY (membership_id)
        REFERENCES tenant_memberships(id)
        ON DELETE RESTRICT,
    ADD CONSTRAINT outlet_member_assignments_outlet_id_fkey
        FOREIGN KEY (outlet_id)
        REFERENCES outlets(id)
        ON DELETE RESTRICT;

ALTER TABLE tenant_memberships
    DROP CONSTRAINT IF EXISTS uq_tenant_memberships_tenant_id;

ALTER TABLE outlets
    DROP CONSTRAINT IF EXISTS uq_outlets_tenant_id;
