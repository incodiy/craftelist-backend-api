use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::{with_auth_user_tx, with_tenant_tx};
use craftelist_api::error::AppResult;
use craftelist_api::services::device_token_service::{
    upsert_device_token_in_tx, RegisterDeviceTokenRequest,
};
use craftelist_api::services::notification_service::enqueue_with_24h_dedup_in_tx;

use crate::f1_f2::SeedTenantContext;

/// Seeds Phase 6 Task `6c` demo data idempotently (`PRD-F-15` & `PRD-F-16`).
pub async fn run_w15_6c(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let oven_tid = tctx.oven_tenant_id;
    let owner_uid = tctx.owner_id;

    // 1. Register 1 deterministic demo WEB device token for the owner (PRD-F-15)
    with_auth_user_tx(pool, owner_uid, move |mut tx| async move {
        let _ = upsert_device_token_in_tx(
            &mut tx,
            owner_uid,
            &RegisterDeviceTokenRequest {
                platform: "WEB".to_owned(),
                fcm_token: "seed-demo-web-fcm-token-ovenibu-owner-01".to_owned(),
                device_label: Some("Browser Owner Oven Ibu (Demo)".to_owned()),
            },
        )
        .await?;
        Ok(((), tx))
    })
    .await?;

    // 2. Seed sample notification logs with 24h dedup_key idempotency (PRD-F-15 & PRD-F-16)
    with_tenant_tx(pool, oven_tid, owner_uid, move |mut tx| async move {
        let samples: [(&str, &str, &str, &str); 4] = [
            (
                "FCM_PUSH",
                "LOW_STOCK",
                "seed-w15-6c-low-stock-01",
                "BHN-21",
            ),
            (
                "EMAIL",
                "EXPIRING_SOON_H3",
                "seed-w15-6c-expiring-h3-01",
                "LOT-SEED-002",
            ),
            (
                "WHATSAPP",
                "PO_READY",
                "seed-w15-6c-po-ready-01",
                "628***123",
            ),
            (
                "EMAIL",
                "DIGITAL_RECEIPT",
                "seed-w15-6c-receipt-01",
                "bu***@demo.local",
            ),
        ];

        for (channel, event_type, dedup_key, masked) in samples {
            let exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM notification_logs WHERE tenant_id = $1 AND dedup_key = $2 LIMIT 1",
            )
            .bind(oven_tid)
            .bind(dedup_key)
            .fetch_optional(&mut *tx)
            .await?;
            if exists.is_none() {
                let _ = enqueue_with_24h_dedup_in_tx(
                    &mut tx, oven_tid, None, channel, event_type, dedup_key, masked,
                )
                .await?;
            }
        }
        Ok(((), tx))
    })
    .await?;

    Ok(())
}
