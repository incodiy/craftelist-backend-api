use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::rls_tx::with_worker_tx;
use crate::error::AppResult;
use crate::services::notification_service::{enqueue_with_24h_dedup_in_tx, mask_email};
use crate::services::recipe_hpp_types::map_db_err;

/// Scans active tenants for `LOW_STOCK`, `EXPIRING_SOON` (H-7 / H-3), and
/// `EXPIRED_PENDING_WRITEOFF`, enqueuing `notification_logs` entries with a strict
/// 24-hour DB `dedup_key` cooldown (`PRD-F-15`).
pub async fn enqueue_inventory_alerts(pool: &PgPool) -> AppResult<u64> {
    with_worker_tx(pool, None, |mut tx| async move {
        let mut enqueued: u64 = 0;

        // 1. LOW_STOCK alerts
        let low_rows: Vec<(Uuid, Uuid, String, Decimal, Decimal)> = sqlx::query_as(
            "SELECT ii.tenant_id, ii.id, ii.sku_code, ii.min_stock_alert, \
                    COALESCE(SUM(l.qty_remaining) FILTER ( \
                        WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
                          AND (l.expiry_date IS NULL OR l.expiry_date >= CURRENT_DATE) \
                    ), 0) AS avail \
             FROM inventory_items ii \
             JOIN tenants t ON t.id = ii.tenant_id AND t.deleted_at IS NULL \
             LEFT JOIN inventory_lots l \
               ON l.inventory_item_id = ii.id AND l.tenant_id = ii.tenant_id \
             WHERE ii.deleted_at IS NULL AND ii.min_stock_alert > 0 \
             GROUP BY ii.tenant_id, ii.id, ii.sku_code, ii.min_stock_alert \
             HAVING COALESCE(SUM(l.qty_remaining) FILTER ( \
                        WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
                          AND (l.expiry_date IS NULL OR l.expiry_date >= CURRENT_DATE) \
                    ), 0) < ii.min_stock_alert \
             LIMIT 100",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        for (tid, item_id, sku, _min_q, _avail) in low_rows {
            let dedup = format!("LOW_STOCK:{item_id}");
            if enqueue_with_24h_dedup_in_tx(&mut tx, tid, None, "FCM_PUSH", "LOW_STOCK", &dedup, &sku)
                .await?
                .is_some()
            {
                enqueued += 1;
            }
        }

        // 2. EXPIRING_SOON (H-7 / H-3) & EXPIRED_PENDING_WRITEOFF
        let lot_rows: Vec<(Uuid, Uuid, String, NaiveDate)> = sqlx::query_as(
            "SELECT l.tenant_id, l.id, l.lot_code, l.expiry_date \
             FROM inventory_lots l \
             JOIN tenants t ON t.id = l.tenant_id AND t.deleted_at IS NULL \
             WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
               AND l.expiry_date IS NOT NULL \
               AND l.expiry_date <= (CURRENT_DATE + INTERVAL '7 days')::date \
             LIMIT 100",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let today = chrono::Utc::now().date_naive();
        for (tid, lot_id, lot_code, exp_date) in lot_rows {
            let event_type = if exp_date < today {
                "EXPIRED_PENDING_WRITEOFF"
            } else if exp_date <= today + chrono::Duration::days(3) {
                "EXPIRING_SOON_H3"
            } else {
                "EXPIRING_SOON_H7"
            };
            let dedup = format!("{event_type}:{lot_id}");
            if enqueue_with_24h_dedup_in_tx(&mut tx, tid, None, "EMAIL", event_type, &dedup, &lot_code)
                .await?
                .is_some()
            {
                enqueued += 1;
            }
        }

        Ok((enqueued, tx))
    })
    .await
}

/// Checks external notification provider readiness from `.env`.
/// Honest policy: never fakes `SENT` when provider credentials are absent.
#[derive(Debug, Clone)]
pub struct NotificationEnvReadiness {
    pub fcm_configured: bool,
    pub smtp_configured: bool,
    pub whatsapp_configured: bool,
}

impl NotificationEnvReadiness {
    pub fn from_env() -> Self {
        let has = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
        };
        Self {
            fcm_configured: has("FCM_SERVER_KEY"),
            smtp_configured: has("SMTP_HOST"),
            whatsapp_configured: has("WHATSAPP_API_URL"),
        }
    }

    pub fn is_channel_configured(&self, channel: &str) -> bool {
        match channel {
            "FCM_PUSH" => self.fcm_configured,
            "EMAIL" => self.smtp_configured,
            "WHATSAPP" => self.whatsapp_configured,
            _ => false,
        }
    }
}

/// Evaluates queued notifications against `.env` provider credentials.
/// Leaves unconfigured channels honestly in `QUEUED` state with an explicit note rather
/// than fabricating a fake `SENT` status (`Zero Mock / Honest State`).
pub async fn report_unconfigured_queue_health(pool: &PgPool) -> AppResult<(u64, u64)> {
    let readiness = NotificationEnvReadiness::from_env();
    with_worker_tx(pool, None, |mut tx| async move {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, channel::text FROM notification_logs \
             WHERE status = 'QUEUED'::notification_status \
             ORDER BY created_at ASC LIMIT 200",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut ready: u64 = 0;
        let mut waiting_env: u64 = 0;
        for (_id, ch) in rows {
            if readiness.is_channel_configured(&ch) {
                ready += 1;
            } else {
                waiting_env += 1;
            }
        }
        Ok(((ready, waiting_env), tx))
    })
    .await
}

/// Helper for safe masked owner email lookup when preparing alert summaries.
pub fn safe_masked_email(email: Option<&str>) -> String {
    email.map(mask_email).unwrap_or_else(|| "***".to_owned())
}
