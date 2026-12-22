use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::db::rls_tx::{with_auth_tx, with_auth_user_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::security::jwt::{generate_refresh_token, hash_refresh_token, issue_access_token};
use crate::security::password::{hash_password, verify_password};
use crate::services::auto_seed::seed_tenant_defaults;
use crate::AppState;

#[derive(Debug, Deserialize, ToSchema)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    pub full_name: String,
    pub business_name: String,
    pub business_slug: String,
    pub privacy_consent_accepted: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in_seconds: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthUserDto {
    pub user_id: Uuid,
    pub email: String,
    pub full_name: String,
    pub is_superadmin: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserTenantMembershipDto {
    pub tenant_id: Uuid,
    pub tenant_slug: String,
    pub business_name: String,
    pub role: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RegisterResponse {
    pub user: AuthUserDto,
    pub tenant_id: Uuid,
    pub tokens: TokenPair,
}

/// Lists active tenant memberships for an authenticated user via `craftelist_role_auth` RLS.
pub async fn list_user_memberships(
    state: &AppState,
    user_id: Uuid,
) -> AppResult<Vec<UserTenantMembershipDto>> {
    let rows: Vec<(Uuid, String, String, String)> =
        with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
            let list = sqlx::query_as(
                "SELECT tm.tenant_id, t.slug, t.business_name, tm.role::text \
                 FROM tenant_memberships tm \
                 JOIN tenants t ON t.id = tm.tenant_id \
                 WHERE tm.user_id = $1 AND tm.is_active = TRUE \
                   AND tm.deleted_at IS NULL AND t.deleted_at IS NULL \
                 ORDER BY t.created_at ASC, tm.created_at ASC",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await?;
            Ok((list, tx))
        })
        .await?;

    Ok(rows
        .into_iter()
        .map(
            |(tenant_id, tenant_slug, business_name, role)| UserTenantMembershipDto {
                tenant_id,
                tenant_slug,
                business_name,
                role,
            },
        )
        .collect())
}

pub async fn register(state: &AppState, req: RegisterRequest) -> AppResult<RegisterResponse> {
    if !req.privacy_consent_accepted {
        return Err(AppError::validation(
            "privacy_consent_accepted",
            "Persetujuan kebijakan privasi (UU PDP) wajib dicentang",
        ));
    }
    let email = req.email.trim().to_ascii_lowercase();
    if !email.contains('@') {
        return Err(AppError::validation("email", "Format email tidak valid"));
    }
    let password_hash = hash_password(&req.password)?;
    let user_id = Uuid::now_v7();
    let tenant_id = Uuid::now_v7();
    let refresh_raw = generate_refresh_token();
    let refresh_hash = hash_refresh_token(&refresh_raw);
    let refresh_expires = Utc::now() + Duration::days(state.config.jwt_refresh_ttl_days);
    let full_name = req.full_name.trim().to_owned();
    let business_name = req.business_name.trim().to_owned();
    let business_slug = req.business_slug.trim().to_ascii_lowercase();
    let email_clone = email.clone();
    let full_name_clone = full_name.clone();

    with_auth_tx(&state.pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
             VALUES ($1, $2, $3, $4, 'USER'::platform_role)",
        )
        .bind(user_id)
        .bind(&email_clone)
        .bind(&password_hash)
        .bind(&full_name_clone)
        .execute(&mut *tx)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(ref db) if db.code().as_deref() == Some("23505") => {
                AppError::Conflict("Email sudah terdaftar".to_owned())
            }
            other => AppError::Database(other),
        })?;

        sqlx::query(
            "INSERT INTO tenants (id, slug, business_name, owner_user_id, status) \
             VALUES ($1, $2, $3, $4, 'TRIAL'::tenant_status)",
        )
        .bind(tenant_id)
        .bind(&business_slug)
        .bind(&business_name)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
             VALUES ($1, $2, $3, 'OWNER'::tenant_member_role, TRUE)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        let default_plan: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM subscription_plans WHERE is_active = TRUE AND deleted_at IS NULL \
             ORDER BY monthly_price ASC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((plan_id,)) = default_plan {
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO tenant_subscriptions (id, tenant_id, plan_id, billing_mode, billing_cycle, status, current_period_start, current_period_end) \
                 VALUES ($1, $2, $3, 'TRIAL'::subscription_billing_mode, 'NONE'::subscription_billing_cycle, 'TRIAL'::subscription_status, $4, $5)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(plan_id)
            .bind(now)
            .bind(now + Duration::days(14))
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "INSERT INTO privacy_consents (id, user_id, tenant_id, controller_scope, policy_version) \
             VALUES ($1, $2, $3, 'PLATFORM'::privacy_controller_scope, '1.0')",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(&refresh_hash)
        .bind(refresh_expires)
        .execute(&mut *tx)
        .await?;

        Ok(((), tx))
    })
    .await?;

    with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        seed_tenant_defaults(&mut tx, tenant_id).await?;
        Ok(((), tx))
    })
    .await?;

    let tokens = build_token_pair(&state.config, user_id, &email, false, refresh_raw)?;
    Ok(RegisterResponse {
        user: AuthUserDto {
            user_id,
            email,
            full_name,
            is_superadmin: false,
        },
        tenant_id,
        tokens,
    })
}

pub async fn login(state: &AppState, req: LoginRequest) -> AppResult<TokenPair> {
    let email = req.email.trim().to_ascii_lowercase();
    let email_clone = email.clone();

    let found: Option<(Uuid, String, bool)> = with_auth_tx(&state.pg, move |mut tx| async move {
        let row = sqlx::query_as(
            "SELECT id, password_hash, (platform_role = 'SUPERADMIN') FROM users \
             WHERE email = $1 AND deleted_at IS NULL",
        )
        .bind(&email_clone)
        .fetch_optional(&mut *tx)
        .await?;
        Ok((row, tx))
    })
    .await?;

    let (user_id, password_hash, is_superadmin) =
        found.ok_or_else(|| AppError::Unauthorized("Email atau password salah".to_owned()))?;
    if !verify_password(&req.password, &password_hash)? {
        return Err(AppError::Unauthorized(
            "Email atau password salah".to_owned(),
        ));
    }

    let refresh_raw = generate_refresh_token();
    let refresh_hash = hash_refresh_token(&refresh_raw);
    let expires_at = Utc::now() + Duration::days(state.config.jwt_refresh_ttl_days);
    with_auth_tx(&state.pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(&refresh_hash)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await?;

    build_token_pair(&state.config, user_id, &email, is_superadmin, refresh_raw)
}

type RefreshTokenRow = (
    Uuid,
    Uuid,
    Option<chrono::DateTime<Utc>>,
    chrono::DateTime<Utc>,
    String,
    bool,
);

pub async fn refresh(state: &AppState, req: RefreshRequest) -> AppResult<TokenPair> {
    let old_hash = hash_refresh_token(req.refresh_token.trim());
    let new_raw = generate_refresh_token();
    let new_hash = hash_refresh_token(&new_raw);
    let new_token_id = Uuid::now_v7();
    let new_expires = Utc::now() + Duration::days(state.config.jwt_refresh_ttl_days);

    let (user_id, email, is_superadmin) = with_auth_tx(&state.pg, move |mut tx| async move {
        let row: Option<RefreshTokenRow> =
            sqlx::query_as(
                "SELECT rt.id, rt.user_id, rt.revoked_at, rt.expires_at, u.email, (u.platform_role = 'SUPERADMIN') \
                 FROM refresh_tokens rt JOIN users u ON u.id = rt.user_id \
                 WHERE rt.token_hash = $1 FOR UPDATE",
            )
            .bind(&old_hash)
            .fetch_optional(&mut *tx)
            .await?;

        let (token_id, user_id, revoked_at, expires_at, email, is_superadmin) =
            row.ok_or_else(|| AppError::Unauthorized("Refresh token tidak valid".to_owned()))?;

        // Reuse detection: revoke all active refresh tokens for this user immediately.
        if revoked_at.is_some() {
            sqlx::query("UPDATE refresh_tokens SET revoked_at = NOW() WHERE user_id = $1 AND revoked_at IS NULL")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            return Err(AppError::Unauthorized("Refresh token sudah digunakan kembali".to_owned()));
        }

        if expires_at < Utc::now() {
            return Err(AppError::Unauthorized("Refresh token kedaluwarsa".to_owned()));
        }

        sqlx::query(
            "INSERT INTO refresh_tokens (id, user_id, token_hash, expires_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(new_token_id)
        .bind(user_id)
        .bind(&new_hash)
        .bind(new_expires)
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE refresh_tokens SET revoked_at = NOW(), replaced_by_id = $2 WHERE id = $1")
            .bind(token_id)
            .bind(new_token_id)
            .execute(&mut *tx)
            .await?;

        Ok(((user_id, email, is_superadmin), tx))
    })
    .await?;

    build_token_pair(&state.config, user_id, &email, is_superadmin, new_raw)
}

pub async fn logout(state: &AppState, refresh_token: &str) -> AppResult<()> {
    let hash = hash_refresh_token(refresh_token.trim());
    with_auth_tx(&state.pg, move |mut tx| async move {
        sqlx::query("UPDATE refresh_tokens SET revoked_at = NOW() WHERE token_hash = $1 AND revoked_at IS NULL")
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
        Ok(((), tx))
    })
    .await
}

fn build_token_pair(
    config: &AppConfig,
    user_id: Uuid,
    email: &str,
    is_superadmin: bool,
    refresh_token: String,
) -> AppResult<TokenPair> {
    let access_token = issue_access_token(
        &config.jwt_secret,
        user_id,
        email,
        is_superadmin,
        config.jwt_access_ttl_minutes,
    )?;
    Ok(TokenPair {
        access_token,
        refresh_token,
        token_type: "Bearer".to_owned(),
        expires_in_seconds: config.jwt_access_ttl_minutes * 60,
    })
}
