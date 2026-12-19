use axum::extract::FromRequestParts;
use axum::http::header::{HeaderName, AUTHORIZATION};
use axum::http::request::Parts;
use uuid::Uuid;

use crate::db::rls_tx::with_auth_user_tx;
use crate::error::{AppError, AppResult};
use crate::security::jwt::{verify_access_token, AccessClaims};
use crate::AppState;

pub static HEADER_TENANT_ID: HeaderName = HeaderName::from_static("x-tenant-id");

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub email: String,
    pub is_superadmin: bool,
    pub claims: AccessClaims,
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AppError::Unauthorized("Header Authorization diperlukan".to_owned()))?;
        let token = header
            .strip_prefix("Bearer ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Unauthorized("Format Bearer token tidak valid".to_owned()))?;
        let claims = verify_access_token(&state.config.jwt_secret, token)?;
        Ok(Self {
            user_id: claims.sub,
            email: claims.email.clone(),
            is_superadmin: claims.is_superadmin,
            claims,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TenantContext {
    pub user: AuthUser,
    pub tenant_id: Uuid,
    pub role: String,
}

impl TenantContext {
    pub fn require_roles(&self, allowed: &[&str]) -> AppResult<()> {
        if self.user.is_superadmin || allowed.contains(&self.role.as_str()) {
            return Ok(());
        }
        Err(AppError::Forbidden(
            "Anda tidak memiliki izin untuk tindakan ini".to_owned(),
        ))
    }
}

impl FromRequestParts<AppState> for TenantContext {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;
        let raw_tenant = parts
            .headers
            .get(&HEADER_TENANT_ID)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AppError::BadRequest("Header X-Tenant-Id diperlukan".to_owned()))?;
        let tenant_id = Uuid::parse_str(raw_tenant.trim())
            .map_err(|_| AppError::BadRequest("Format X-Tenant-Id bukan UUID valid".to_owned()))?;

        let user_id = user.user_id;
        let role: Option<String> =
            with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
                let row: Option<(String,)> = sqlx::query_as(
                    "SELECT role::text FROM tenant_memberships \
                 WHERE tenant_id = $1 AND user_id = $2 AND is_active = TRUE AND deleted_at IS NULL",
                )
                .bind(tenant_id)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
                Ok((row.map(|r| r.0), tx))
            })
            .await?;

        let role = role.ok_or_else(|| {
            AppError::Forbidden("Akses tenant ditolak: bukan anggota aktif".to_owned())
        })?;

        Ok(Self {
            user,
            tenant_id,
            role,
        })
    }
}
