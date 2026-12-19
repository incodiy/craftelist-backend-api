use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{
    guard_last_active_owner, guard_owner_role_mutation, is_valid_tenant_role,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemberDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateMemberRequest {
    pub user_id: Uuid,
    pub role: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateMemberRequest {
    pub role: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AssignOutletsRequest {
    pub outlet_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrivacyRequestDto {
    pub id: Uuid,
    pub request_type: String,
    pub status: String,
}

pub fn validate_member_creation(actor_role: &str, target_role: &str) -> AppResult<()> {
    if !is_valid_tenant_role(target_role) {
        return Err(AppError::validation("role", "Peran tidak dikenali"));
    }
    guard_owner_role_mutation(actor_role, target_role)
}

pub fn validate_member_mutation(
    actor_role: &str,
    current_role: &str,
    is_currently_active: bool,
    new_role: Option<&str>,
    new_active: Option<bool>,
    remaining_active_owners: i64,
) -> AppResult<()> {
    guard_owner_role_mutation(actor_role, current_role)?;
    if let Some(nr) = new_role {
        if !is_valid_tenant_role(nr) {
            return Err(AppError::validation("role", "Peran tidak dikenali"));
        }
        guard_owner_role_mutation(actor_role, nr)?;
    }
    let losing_owner = current_role == "OWNER"
        && is_currently_active
        && (new_active == Some(false) || matches!(new_role, Some(nr) if nr != "OWNER"));
    guard_last_active_owner(losing_owner, remaining_active_owners)
}
