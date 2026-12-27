use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const VALID_SOURCE_CHANNELS: &[&str] = &["WEB", "MOBILE_APP", "API"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrivacyTicketDto {
    pub id: Uuid,
    pub request_type: String,
    pub source_channel: String,
    pub status: String,
    pub reason: Option<String>,
    pub export_asset_id: Option<Uuid>,
    pub completed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrivacyConsentDto {
    pub id: Uuid,
    pub tenant_id: Option<Uuid>,
    pub controller_scope: String,
    pub policy_version: String,
    pub consented_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct PrivacyRequestPayload {
    pub source_channel: Option<String>,
    pub reason: Option<String>,
}

pub fn validate_source_channel(raw: Option<&str>) -> AppResult<String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("WEB".to_owned()),
        Some(ch) => {
            let upper = ch.to_ascii_uppercase();
            if VALID_SOURCE_CHANNELS.contains(&upper.as_str()) {
                Ok(upper)
            } else {
                Err(AppError::validation(
                    "source_channel",
                    "Kanal sumber harus WEB, MOBILE_APP, atau API",
                ))
            }
        }
    }
}

pub fn validate_privacy_reason(raw: Option<&str>) -> AppResult<Option<String>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(r) => {
            if r.chars().count() > 500 {
                return Err(AppError::validation(
                    "reason",
                    "Alasan maksimal 500 karakter",
                ));
            }
            Ok(Some(r.to_owned()))
        }
    }
}

pub fn can_cancel_privacy_request(status: &str) -> bool {
    status == "PENDING"
}

pub fn map_privacy_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("22P02") => {
                return AppError::validation("source_channel", "Format input privasi tidak valid");
            }
            Some("23505") => {
                return AppError::Conflict("Permintaan privasi serupa masih diproses".to_owned());
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub async fn insert_privacy_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Option<Uuid>,
    actor_user_id: Uuid,
    action: &str,
    request_id: Uuid,
    metadata: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
         (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, 'privacy_requests', $5, 'ALLOW'::audit_result, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(request_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_privacy_db_err)?;
    Ok(())
}

/// Builds a strictly self-scoped UU PDP JSON snapshot inside an authenticated transaction.
/// Never includes `password_hash`, refresh tokens, or gateway secrets.
pub async fn build_user_export_json_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    user_id: Uuid,
) -> AppResult<serde_json::Value> {
    type PrivUserRow = (String, Option<String>, Option<String>, bool, DateTime<Utc>);
    let user_row: Option<PrivUserRow> =
        sqlx::query_as(
            "SELECT full_name, email, phone, is_anonymized, created_at \
             FROM users WHERE id = $1 LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_privacy_db_err)?;

    let consents: Vec<(Option<Uuid>, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT tenant_id, controller_scope::text, policy_version, consented_at \
         FROM privacy_consents WHERE user_id = $1 ORDER BY consented_at ASC",
    )
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_privacy_db_err)?;

    let memberships: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT tenant_id, role::text, is_active \
         FROM tenant_memberships WHERE user_id = $1 AND deleted_at IS NULL",
    )
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_privacy_db_err)?;

    let saved_tenants: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT tenant_id, saved_via::text \
         FROM customer_saved_tenants WHERE customer_user_id = $1 AND deleted_at IS NULL",
    )
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_privacy_db_err)?;

    Ok(json!({
        "request_id": request_id,
        "exported_at": Utc::now(),
        "user_id": user_id,
        "profile": user_row.map(|(full_name, email, phone, is_anonymized, created_at)| json!({
            "full_name": full_name,
            "email": email,
            "phone": phone,
            "is_anonymized": is_anonymized,
            "created_at": created_at,
        })),
        "consents": consents.into_iter().map(|(tid, scope, ver, at)| json!({
            "tenant_id": tid,
            "controller_scope": scope,
            "policy_version": ver,
            "consented_at": at,
        })).collect::<Vec<_>>(),
        "tenant_memberships": memberships.into_iter().map(|(tid, role, active)| json!({
            "tenant_id": tid,
            "role": role,
            "is_active": active,
        })).collect::<Vec<_>>(),
        "saved_tenants": saved_tenants.into_iter().map(|(tid, via)| json!({
            "tenant_id": tid,
            "saved_via": via,
        })).collect::<Vec<_>>(),
    }))
}
