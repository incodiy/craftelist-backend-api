use chrono::NaiveDate;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::rls_tx::with_worker_tx;
use crate::error::{AppError, AppResult};
use crate::services::order_service::release_po_quota_in_tx;
use crate::services::order_void_service::restore_order_stock_in_tx;
use crate::services::promotion_ops_service::release_promo_quota_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::storage::s3::S3Signer;

/// Closes `G-13`: expires `PENDING_PAYMENT` orders whose `reservation_expires_at`
/// has elapsed, releases reserved PO quota, and records a `notification_logs` entry.
pub async fn sweep_expired_reservations(pool: &PgPool) -> AppResult<u64> {
    with_worker_tx(pool, None, |mut tx| async move {
        let rows: Vec<(Uuid, Uuid, Uuid, String, Option<NaiveDate>, String)> = sqlx::query_as(
            "SELECT id, tenant_id, outlet_id, order_type::text, pickup_date, order_no \
             FROM orders \
             WHERE status = 'PENDING_PAYMENT'::order_status \
               AND reservation_expires_at IS NOT NULL \
               AND reservation_expires_at < NOW() \
             ORDER BY reservation_expires_at ASC \
             LIMIT 100 \
             FOR UPDATE SKIP LOCKED",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut expired_count: u64 = 0;
        for (order_id, tenant_id, outlet_id, order_type, pickup_date, order_no) in rows {
            if order_type == "PRE_ORDER" {
                release_po_quota_in_tx(&mut tx, tenant_id, outlet_id, pickup_date, order_id, false)
                    .await?;
            } else if order_type == "WALK_IN" {
                let idem_expire = format!("ttl-expire:{order_id}");
                restore_order_stock_in_tx(&mut tx, tenant_id, outlet_id, order_id, &idem_expire, None)
                    .await?;
            }
            release_promo_quota_in_tx(&mut tx, tenant_id, order_id, "ORDER_TTL_EXPIRED").await?;

            sqlx::query(
                "UPDATE orders \
                 SET status = 'EXPIRED'::order_status, \
                     updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2",
            )
            .bind(order_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let dedup = format!("ORDER_TTL_EXPIRED:{order_id}");
            sqlx::query(
                "INSERT INTO notification_logs \
                    (id, tenant_id, order_id, channel, event_type, dedup_key, recipient_masked, status) \
                 SELECT $1, $2, $5, 'EMAIL'::notification_channel, 'ORDER_TTL_EXPIRED', $3, $4, \
                        'QUEUED'::notification_status \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM notification_logs WHERE tenant_id = $2 AND dedup_key = $3 \
                 )",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(&dedup)
            .bind(&order_no)
            .bind(order_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            expired_count += 1;
        }

        Ok((expired_count, tx))
    })
    .await
}

/// Transitions SaaS subscriptions across lifecycle states:
/// - `ACTIVE`/`TRIAL` past `current_period_end` -> `GRACE_PERIOD` (`grace_until = NOW() + 7 days`)
/// - `GRACE_PERIOD` past `grace_until` -> `EXPIRED`
pub async fn transition_billing_grace(pool: &PgPool) -> AppResult<(u64, u64)> {
    with_worker_tx(pool, None, |mut tx| async move {
        let to_grace = sqlx::query(
            "UPDATE tenant_subscriptions \
             SET status = 'GRACE_PERIOD'::subscription_status, \
                 grace_until = COALESCE(grace_until, NOW() + INTERVAL '7 days'), \
                 updated_at = NOW() \
             WHERE deleted_at IS NULL \
               AND status IN ('ACTIVE'::subscription_status, 'TRIAL'::subscription_status) \
               AND billing_mode <> 'INTERNAL_COMPED'::subscription_billing_mode \
               AND current_period_end IS NOT NULL \
               AND current_period_end < NOW()",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?
        .rows_affected();

        let to_expired = sqlx::query(
            "UPDATE tenant_subscriptions \
             SET status = 'EXPIRED'::subscription_status, \
                 updated_at = NOW() \
             WHERE deleted_at IS NULL \
               AND status = 'GRACE_PERIOD'::subscription_status \
               AND billing_mode <> 'INTERNAL_COMPED'::subscription_billing_mode \
               AND grace_until IS NOT NULL \
               AND grace_until < NOW()",
        )
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?
        .rows_affected();

        Ok(((to_grace, to_expired), tx))
    })
    .await
}

/// Processes pending UU PDP `EXPORT` requests (`AC #4`).
/// Builds the user's JSON snapshot, registers a `private_assets` (`PRIVACY_EXPORT`) record
/// with its SHA-256 digest and byte size, and marks the request `COMPLETED`.
pub async fn process_privacy_exports(pool: &PgPool, s3: &S3Signer) -> AppResult<u64> {
    with_worker_tx(pool, None, |mut tx| async move {
        let pending: Vec<(Uuid, Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, user_id, tenant_id \
             FROM privacy_requests \
             WHERE request_type = 'EXPORT'::privacy_request_type \
               AND status = 'PENDING'::privacy_request_status \
               AND deleted_at IS NULL \
             ORDER BY created_at ASC \
             LIMIT 20 \
             FOR UPDATE SKIP LOCKED",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut processed: u64 = 0;
        for (req_id, user_id, tenant_id) in pending {
            sqlx::query(
                "UPDATE privacy_requests SET status = 'PROCESSING'::privacy_request_status, \
                 updated_at = NOW() WHERE id = $1",
            )
            .bind(req_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let user_row: Option<(String, String, Option<String>)> =
                sqlx::query_as("SELECT email, full_name, phone FROM users WHERE id = $1 LIMIT 1")
                    .bind(user_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;

            let consents: Vec<(Option<Uuid>, String, String, chrono::DateTime<chrono::Utc>)> =
                sqlx::query_as(
                    "SELECT tenant_id, controller_scope::text, policy_version, consented_at \
                     FROM privacy_consents WHERE user_id = $1 ORDER BY consented_at ASC",
                )
                .bind(user_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;

            let memberships: Vec<(Uuid, String, bool)> = sqlx::query_as(
                "SELECT tenant_id, role::text, is_active \
                 FROM tenant_memberships WHERE user_id = $1 AND deleted_at IS NULL",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let saved_tenants: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT tenant_id, saved_via::text \
                 FROM customer_saved_tenants WHERE customer_user_id = $1 AND deleted_at IS NULL",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let payload = json!({
                "request_id": req_id,
                "user_id": user_id,
                "profile": user_row.map(|(email, full_name, phone)| json!({
                    "email": email,
                    "full_name": full_name,
                    "phone": phone,
                })),
                "consents": consents.into_iter().map(|(tid, scope, pv, at)| json!({
                    "tenant_id": tid, "controller_scope": scope, "policy_version": pv, "consented_at": at
                })).collect::<Vec<_>>(),
                "tenant_memberships": memberships.into_iter().map(|(tid, r, a)| json!({
                    "tenant_id": tid, "role": r, "is_active": a
                })).collect::<Vec<_>>(),
                "saved_tenants": saved_tenants.into_iter().map(|(tid, v)| json!({
                    "tenant_id": tid, "saved_via": v
                })).collect::<Vec<_>>(),
            });

            let bytes = serde_json::to_vec(&payload)
                .map_err(|e| AppError::Internal(format!("privacy export serialize error: {e}")))?;
            let sha256_hex = hex::encode(Sha256::digest(&bytes));
            let size_bytes = bytes.len() as i64;
            let asset_id = Uuid::now_v7();
            let object_key = match tenant_id {
                Some(tid) => {
                    S3Signer::build_private_asset_key(tid, "privacy_export", asset_id, "json")?
                }
                None => format!("private/privacy/{user_id}/{asset_id}.json"),
            };

            sqlx::query(
                "INSERT INTO private_assets \
                    (id, tenant_id, owner_user_id, asset_kind, storage_bucket, \
                     object_key, mime_type, size_bytes, sha256_hex) \
                 VALUES ($1,$2,$3,'PRIVACY_EXPORT'::private_asset_kind,$4,$5,\
                         'application/json',$6,$7)",
            )
            .bind(asset_id)
            .bind(tenant_id)
            .bind(user_id)
            .bind(&s3.private_bucket)
            .bind(&object_key)
            .bind(size_bytes)
            .bind(&sha256_hex)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            sqlx::query(
                "UPDATE privacy_requests \
                 SET status = 'COMPLETED'::privacy_request_status, \
                     export_asset_id = $2, \
                     completed_at = NOW(), \
                     updated_at = NOW() \
                 WHERE id = $1",
            )
            .bind(req_id)
            .bind(asset_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            processed += 1;
        }

        Ok((processed, tx))
    })
    .await
}
