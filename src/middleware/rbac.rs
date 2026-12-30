use crate::error::{AppError, AppResult};

pub const ROLE_OWNER: &str = "OWNER";
pub const ROLE_ADMIN_OUTLET: &str = "ADMIN_OUTLET";
pub const ROLE_ADMIN: &str = ROLE_ADMIN_OUTLET;
pub const ROLE_CASHIER: &str = "CASHIER";
pub const ROLE_KITCHEN_WAREHOUSE: &str = "KITCHEN_WAREHOUSE";
pub const ROLE_KITCHEN: &str = ROLE_KITCHEN_WAREHOUSE;
pub const ROLE_HR_ADMIN: &str = "HR_ADMIN";
pub const ROLE_FINANCE_ADMIN: &str = "FINANCE_ADMIN";

pub const ALL_TENANT_ROLES: &[&str] = &[
    ROLE_OWNER,
    ROLE_ADMIN_OUTLET,
    ROLE_CASHIER,
    ROLE_KITCHEN_WAREHOUSE,
    ROLE_HR_ADMIN,
    ROLE_FINANCE_ADMIN,
];

/// Centralized dashboard RBAC matrices (single SSOT for `/` landing access & widget scopes).
pub const OWNER_COCKPIT_ROLES: &[&str] = &[ROLE_OWNER];
pub const OPERATIONAL_PULSE_ROLES: &[&str] = &[
    ROLE_OWNER,
    ROLE_ADMIN_OUTLET,
    ROLE_CASHIER,
    ROLE_KITCHEN_WAREHOUSE,
    ROLE_HR_ADMIN,
    ROLE_FINANCE_ADMIN,
];
pub const PULSE_OPERATIONS_ROLES: &[&str] = &[
    ROLE_OWNER,
    ROLE_ADMIN_OUTLET,
    ROLE_CASHIER,
    ROLE_KITCHEN_WAREHOUSE,
];
pub const PULSE_HR_ROLES: &[&str] = &[ROLE_OWNER, ROLE_HR_ADMIN];
pub const PULSE_FINANCE_ROLES: &[&str] = &[ROLE_OWNER, ROLE_FINANCE_ADMIN];

pub fn role_in(actor_role: &str, allowed: &[&str]) -> bool {
    allowed.contains(&actor_role)
}

pub fn is_valid_tenant_role(role: &str) -> bool {
    ALL_TENANT_ROLES.contains(&role)
}

/// Ensures the caller's role is present in the allowed list, returning 403 otherwise.
pub fn require_roles(actor_role: &str, allowed: &[&str]) -> AppResult<()> {
    if allowed.contains(&actor_role) {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Peran akun tidak memiliki akses ke operasi ini".to_owned(),
        ))
    }
}

/// Prevents non-OWNER accounts from creating, promoting, or mutating OWNER memberships.
pub fn guard_owner_role_mutation(actor_role: &str, target_role: &str) -> AppResult<()> {
    if target_role == ROLE_OWNER && actor_role != ROLE_OWNER {
        return Err(AppError::Forbidden(
            "Hanya OWNER yang dapat mengelola peran OWNER".to_owned(),
        ));
    }
    Ok(())
}

/// Prevents disabling, deleting, or demoting the last active OWNER of a tenant.
pub fn guard_last_active_owner(
    is_target_active_owner: bool,
    remaining_active_owners: i64,
) -> AppResult<()> {
    if is_target_active_owner && remaining_active_owners <= 1 {
        return Err(AppError::Conflict(
            "Tidak dapat menonaktifkan atau menghapus satu-satunya OWNER aktif".to_owned(),
        ));
    }
    Ok(())
}
