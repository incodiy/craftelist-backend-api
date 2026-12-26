use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_auth_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{
    guard_last_active_owner, guard_owner_role_mutation, is_valid_tenant_role,
};
use crate::security::password::hash_password;
use crate::services::quota_guard::{assert_member_quota, PlanQuotaSnapshot};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MemberDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub full_name: String,
    pub email: Option<String>,
    pub role: String,
    pub is_active: bool,
    pub outlet_ids: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateMemberRequest {
    pub user_id: Option<Uuid>,
    pub identifier: Option<String>,
    pub email: Option<String>,
    pub full_name: Option<String>,
    pub password: Option<String>,
    pub role: String,
    #[serde(default)]
    pub outlet_ids: Vec<Uuid>,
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
    let trimmed = target_role.trim();
    if !is_valid_tenant_role(trimmed) {
        return Err(AppError::validation("role", "Peran tidak dikenali"));
    }
    guard_owner_role_mutation(actor_role, trimmed)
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
    let trimmed_new_role = new_role.map(str::trim);
    if let Some(nr) = trimmed_new_role {
        if !is_valid_tenant_role(nr) {
            return Err(AppError::validation("role", "Peran tidak dikenali"));
        }
        guard_owner_role_mutation(actor_role, nr)?;
    }
    let losing_owner = current_role == "OWNER"
        && is_currently_active
        && (new_active == Some(false) || matches!(trimmed_new_role, Some(nr) if nr != "OWNER"));
    guard_last_active_owner(losing_owner, remaining_active_owners)
}

/// Deduplicates UUID slice while preserving original ordering.
pub fn dedup_uuids(ids: &[Uuid]) -> Vec<Uuid> {
    let mut seen = HashSet::with_capacity(ids.len());
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if seen.insert(*id) {
            out.push(*id);
        }
    }
    out
}

pub fn validate_email_identifier(raw: &str) -> AppResult<String> {
    let email = raw.trim().to_ascii_lowercase();
    if email.is_empty() || email.len() > 255 {
        return Err(AppError::validation(
            "identifier",
            "Email wajib diisi (maksimal 255 karakter)",
        ));
    }
    let parts: Vec<&str> = email.split('@').collect();
    if parts.len() != 2 || parts[0].is_empty() || !parts[1].contains('.') || email.contains(' ') {
        return Err(AppError::validation("identifier", "Format email tidak valid"));
    }
    Ok(email)
}

pub fn validate_staff_full_name(raw: &str) -> AppResult<String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 160 {
        return Err(AppError::validation(
            "full_name",
            "Nama lengkap wajib diisi (1-160 karakter)",
        ));
    }
    Ok(name.to_owned())
}

pub fn map_member_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict(
                    "Pengguna sudah terdaftar sebagai staf aktif pada tenant ini".to_owned(),
                );
            }
            Some("23503") => {
                return AppError::validation(
                    "user_id",
                    "Pengguna atau outlet referensi tidak ditemukan",
                );
            }
            Some("22P02") => {
                return AppError::validation("role", "Format input peran atau UUID tidak valid");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub async fn validate_outlets_owned_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    raw_ids: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    let deduped = dedup_uuids(raw_ids);
    if deduped.is_empty() {
        return Ok(deduped);
    }
    let found: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM outlets \
         WHERE tenant_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(&deduped)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    if found.0 != deduped.len() as i64 {
        return Err(AppError::validation(
            "outlet_ids",
            "Satu atau lebih outlet tidak ditemukan atau bukan milik tenant ini",
        ));
    }
    Ok(deduped)
}

pub async fn insert_member_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    membership_id: Uuid,
    metadata: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
         (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, 'tenant_memberships', $5, 'ALLOW'::audit_result, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(membership_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    Ok(())
}

/// Resolves `(full_name, email)` strictly for tenant-scoped `user_ids` via `craftelist_role_auth`.
pub async fn resolve_users_map(
    pool: &PgPool,
    user_ids: Vec<Uuid>,
) -> AppResult<HashMap<Uuid, (String, Option<String>)>> {
    let deduped = dedup_uuids(&user_ids);
    if deduped.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, Option<String>)> = with_auth_tx(pool, move |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT id, full_name, email FROM users WHERE id = ANY($1) AND deleted_at IS NULL",
        )
        .bind(&deduped)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        Ok((r, tx))
    })
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, email)| (id, (name, email)))
        .collect())
}

/// Resolves an existing user (by `user_id` or `identifier`/`email`) or provisions a new staff user.
pub async fn resolve_or_create_staff_user(
    pool: &PgPool,
    req: &CreateMemberRequest,
) -> AppResult<(Uuid, bool)> {
    if let Some(uid) = req.user_id {
        let found: Option<(Uuid,)> = with_auth_tx(pool, move |mut tx| async move {
            let r = sqlx::query_as("SELECT id FROM users WHERE id = $1 AND deleted_at IS NULL")
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_member_db_err)?;
            Ok((r, tx))
        })
        .await?;
        return found
            .map(|(id,)| (id, false))
            .ok_or_else(|| AppError::NotFound("Pengguna tidak ditemukan".to_owned()));
    }

    let raw_email = req
        .identifier
        .as_deref()
        .or(req.email.as_deref())
        .ok_or_else(|| {
            AppError::validation("identifier", "Email atau ID pengguna wajib diisi")
        })?;
    let email = validate_email_identifier(raw_email)?;
    let email_lookup = email.clone();
    let existing: Option<(Uuid,)> = with_auth_tx(pool, move |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT id FROM users WHERE LOWER(email) = $1 AND deleted_at IS NULL",
        )
        .bind(&email_lookup)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        Ok((r, tx))
    })
    .await?;

    if let Some((uid,)) = existing {
        return Ok((uid, false));
    }

    let full_name_raw = req
        .full_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let password_raw = req
        .password
        .as_deref()
        .filter(|s| !s.is_empty());
    let (Some(name_raw), Some(pwd_raw)) = (full_name_raw, password_raw) else {
        return Err(AppError::NotFound(
            "Email belum terdaftar. Isi nama lengkap dan kata sandi sementara (minimal 8 karakter) untuk membuat akun staf baru".to_owned(),
        ));
    };

    let full_name = validate_staff_full_name(name_raw)?;
    let password_hash = hash_password(pwd_raw)?;
    let new_user_id = Uuid::now_v7();
    with_auth_tx(pool, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
             VALUES ($1, $2, $3, $4, 'USER'::platform_role)",
        )
        .bind(new_user_id)
        .bind(&email)
        .bind(&password_hash)
        .bind(&full_name)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(ref db) if db.code().as_deref() == Some("23505") => {
                AppError::Conflict("Email sudah terdaftar".to_owned())
            }
            other => map_member_db_err(other),
        })?;
        Ok(((), tx))
    })
    .await?;
    Ok((new_user_id, true))
}

pub async fn load_outlet_map(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    membership_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, Vec<Uuid>>> {
    if membership_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT oma.membership_id, oma.outlet_id \
         FROM outlet_member_assignments oma \
         JOIN outlets o ON o.id = oma.outlet_id AND o.tenant_id = oma.tenant_id \
         WHERE oma.tenant_id = $1 AND oma.membership_id = ANY($2) AND o.deleted_at IS NULL \
         ORDER BY o.code ASC",
    )
    .bind(tenant_id)
    .bind(membership_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    let mut map: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (mid, oid) in rows {
        map.entry(mid).or_default().push(oid);
    }
    Ok(map)
}

pub async fn lock_active_owners(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<i64> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM tenant_memberships \
         WHERE tenant_id = $1 AND role = 'OWNER' AND is_active = TRUE AND deleted_at IS NULL \
         FOR UPDATE",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    Ok(rows.len() as i64)
}

pub async fn check_member_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    lock_members: bool,
) -> AppResult<()> {
    let active_users = if lock_members {
        let rows: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM tenant_memberships \
             WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(tenant_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_member_db_err)?;
        rows.len() as i64
    } else {
        let cnt: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM tenant_memberships \
             WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_member_db_err)?;
        cnt.0
    };
    let qrow: Option<(String, String, i32, i32)> = sqlx::query_as(
        "SELECT ts.status::text, ts.billing_mode::text, sp.max_outlets, sp.max_users \
         FROM tenant_subscriptions ts \
         JOIN subscription_plans sp ON sp.id = ts.plan_id \
         WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
         ORDER BY ts.created_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    if let Some((status, billing_mode, max_outlets, max_users)) = qrow {
        assert_member_quota(&PlanQuotaSnapshot {
            status,
            billing_mode,
            max_outlets,
            max_users,
            active_outlets: 0,
            active_users,
        })?;
    }
    Ok(())
}

pub async fn replace_outlets_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    membership_id: Uuid,
    outlet_ids: &[Uuid],
) -> AppResult<()> {
    sqlx::query(
        "DELETE FROM outlet_member_assignments WHERE tenant_id = $1 AND membership_id = $2",
    )
    .bind(tenant_id)
    .bind(membership_id)
    .execute(&mut **tx)
    .await
    .map_err(map_member_db_err)?;
    for oid in outlet_ids {
        sqlx::query(
            "INSERT INTO outlet_member_assignments (id, tenant_id, membership_id, outlet_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(membership_id)
        .bind(oid)
        .execute(&mut **tx)
        .await
        .map_err(map_member_db_err)?;
    }
    Ok(())
}
