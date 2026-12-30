use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::notification_service::{
    build_order_notification_message, build_whatsapp_share_url, list_notification_logs_in_tx,
    mask_email, mask_phone, validate_order_channel, validate_order_event_type, NotificationLogDto,
    NotificationLogFilter, OrderNotificationResultDto, SendOrderNotificationRequest,
};
use crate::services::order_service::load_order_detail_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListNotificationLogsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub order_id: Option<Uuid>,
    pub channel: Option<String>,
    pub status: Option<String>,
    pub event_type: Option<String>,
}

/// `GET /api/v1/notifications/logs` — Paginated multi-channel notification logs (`PRD-F-15`, `PRD-F-16`).
pub async fn list_notification_logs(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListNotificationLogsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<NotificationLogDto>>>> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "KITCHEN_WAREHOUSE"])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let filter = NotificationLogFilter {
        order_id: q.order_id,
        channel: q
            .channel
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase()),
        status: q
            .status
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase()),
        event_type: q
            .event_type
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_ascii_uppercase()),
        page,
        per_page,
    };

    let (items, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = list_notification_logs_in_tx(&mut tx, ctx.tenant_id, filter).await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Riwayat notifikasi berhasil dimuat",
    )))
}

/// `POST /api/v1/orders/{order_id}/notifications/send` — Queue digital receipt or PO status update
/// via WhatsApp/Email with PII masking and official `wa.me` share URL (`PRD-F-16`).
pub async fn send_order_notification(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(order_id): Path<Uuid>,
    Json(req): Json<SendOrderNotificationRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OrderNotificationResultDto>>)> {
    require_roles(&ctx.role, &["OWNER", "ADMIN_OUTLET", "CASHIER"])?;
    let channel = validate_order_channel(&req.channel)?;
    let event_type = validate_order_event_type(&req.event_type)?;
    let explicit_recipient = req.recipient.clone();

    let result = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let (business_name,): (String,) =
                sqlx::query_as("SELECT business_name FROM tenants WHERE id = $1")
                    .bind(ctx.tenant_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(map_db_err)?;

            let order = load_order_detail_in_tx(&mut tx, ctx.tenant_id, order_id).await?;
            let raw_recipient = explicit_recipient
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    if channel == "WHATSAPP" {
                        order.customer_phone.clone()
                    } else {
                        order.customer_email.clone()
                    }
                })
                .ok_or_else(|| {
                    AppError::validation(
                        "recipient",
                        "Tujuan penerima (nomor WhatsApp atau email) wajib diisi",
                    )
                })?;

            let recipient_masked = if channel == "EMAIL" {
                mask_email(&raw_recipient)
            } else {
                mask_phone(&raw_recipient)
            };

            let message_preview =
                build_order_notification_message(&business_name, &order, event_type);
            let whatsapp_share_url = if channel == "WHATSAPP" {
                build_whatsapp_share_url(&raw_recipient, &message_preview)
            } else {
                None
            };

            let dedup = format!("ORDER_MSG:{event_type}:{order_id}:{channel}");
            if !req.force_resend.unwrap_or(false) {
                let recent: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM notification_logs \
                     WHERE tenant_id=$1 AND dedup_key=$2 \
                       AND created_at >= NOW() - INTERVAL '15 minutes' LIMIT 1",
                )
                .bind(ctx.tenant_id)
                .bind(&dedup)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if recent.is_some() {
                    return Err(AppError::Conflict(
                        "Notifikasi serupa baru saja diantrekan (< 15 menit). Aktifkan Kirim Ulang jika memang perlu mengirim kembali.".to_owned(),
                    ));
                }
            }

            let log_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO notification_logs \
                    (id, tenant_id, order_id, channel, event_type, dedup_key, recipient_masked, status) \
                 VALUES ($1, $2, $3, $4::notification_channel, $5, $6, $7, 'QUEUED'::notification_status)",
            )
            .bind(log_id)
            .bind(ctx.tenant_id)
            .bind(order_id)
            .bind(channel)
            .bind(event_type)
            .bind(&dedup)
            .bind(&recipient_masked)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok((
                OrderNotificationResultDto {
                    log_id,
                    channel: channel.to_owned(),
                    event_type: event_type.to_owned(),
                    status: "QUEUED".to_owned(),
                    recipient_masked,
                    message_preview,
                    whatsapp_share_url,
                },
                tx,
            ))
        },
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(
            result,
            "Notifikasi pesanan berhasil diantrekan",
        )),
    ))
}
