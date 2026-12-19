use crate::error::{AppError, AppResult};

pub const SUBSCRIPTION_SUSPENDED: &str = "SUSPENDED";
pub const BILLING_MODE_INTERNAL_COMPED: &str = "INTERNAL_COMPED";

#[derive(Debug, Clone)]
pub struct PlanQuotaSnapshot {
    pub status: String,
    pub billing_mode: String,
    pub max_outlets: i32,
    pub max_users: i32,
    pub active_outlets: i64,
    pub active_users: i64,
}

/// Ensures the tenant subscription is not suspended before allowing mutations.
pub fn assert_subscription_active(snapshot: &PlanQuotaSnapshot) -> AppResult<()> {
    if snapshot.status == SUBSCRIPTION_SUSPENDED {
        return Err(AppError::Forbidden(
            "Langganan tenant sedang ditangguhkan (SUSPENDED)".to_owned(),
        ));
    }
    Ok(())
}

/// Enforces `max_outlets` quota (`0` means unlimited).
pub fn assert_outlet_quota(snapshot: &PlanQuotaSnapshot) -> AppResult<()> {
    assert_subscription_active(snapshot)?;
    if snapshot.max_outlets > 0 && snapshot.active_outlets >= i64::from(snapshot.max_outlets) {
        return Err(AppError::Forbidden(format!(
            "Kuota outlet paket telah tercapai ({}/{})",
            snapshot.active_outlets, snapshot.max_outlets
        )));
    }
    Ok(())
}

/// Enforces `max_users` quota (`0` means unlimited).
pub fn assert_member_quota(snapshot: &PlanQuotaSnapshot) -> AppResult<()> {
    assert_subscription_active(snapshot)?;
    if snapshot.max_users > 0 && snapshot.active_users >= i64::from(snapshot.max_users) {
        return Err(AppError::Forbidden(format!(
            "Kuota staf paket telah tercapai ({}/{})",
            snapshot.active_users, snapshot.max_users
        )));
    }
    Ok(())
}
