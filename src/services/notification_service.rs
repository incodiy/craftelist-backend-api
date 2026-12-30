use chrono::{DateTime, Utc};
use craftelist_core::format_idr;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::OrderDto;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NotificationLogDto {
    pub id: Uuid,
    pub order_id: Option<Uuid>,
    pub channel: String,
    pub event_type: String,
    pub dedup_key: Option<String>,
    pub recipient_masked: String,
    pub status: String,
    pub error_summary: Option<String>,
    pub sent_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SendOrderNotificationRequest {
    pub channel: String,
    pub event_type: String,
    pub recipient: Option<String>,
    #[serde(default)]
    pub force_resend: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderNotificationResultDto {
    pub log_id: Uuid,
    pub channel: String,
    pub event_type: String,
    pub status: String,
    pub recipient_masked: String,
    pub message_preview: String,
    pub whatsapp_share_url: Option<String>,
}

type LogRow = (
    Uuid,
    Option<Uuid>,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

fn map_log_row(r: LogRow) -> NotificationLogDto {
    NotificationLogDto {
        id: r.0,
        order_id: r.1,
        channel: r.2,
        event_type: r.3,
        dedup_key: r.4,
        recipient_masked: r.5,
        status: r.6,
        error_summary: r.7,
        sent_at: r.8,
        created_at: r.9,
    }
}

pub fn validate_order_channel(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "EMAIL" => Ok("EMAIL"),
        "WHATSAPP" => Ok("WHATSAPP"),
        _ => Err(AppError::validation(
            "channel",
            "Kanal notifikasi pesanan wajib EMAIL atau WHATSAPP",
        )),
    }
}

pub fn validate_order_event_type(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "DIGITAL_RECEIPT" => Ok("DIGITAL_RECEIPT"),
        "PO_CONFIRMED" => Ok("PO_CONFIRMED"),
        "PO_IN_PRODUCTION" => Ok("PO_IN_PRODUCTION"),
        "PO_READY" => Ok("PO_READY"),
        "PO_BALANCE_REMINDER" => Ok("PO_BALANCE_REMINDER"),
        _ => Err(AppError::validation(
            "event_type",
            "event_type tidak valid untuk notifikasi pesanan",
        )),
    }
}

pub fn mask_email(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((local, domain)) = trimmed.split_once('@') else {
        return "***".to_owned();
    };
    let head: String = local.chars().take(2).collect();
    format!("{head}***@{domain}")
}

pub fn mask_phone(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() <= 5 {
        return "***".to_owned();
    }
    let head = &digits[..3];
    let tail = &digits[digits.len() - 3..];
    format!("{head}***{tail}")
}

pub fn normalize_wa_phone(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 8 {
        return None;
    }
    if let Some(rest) = digits.strip_prefix('0') {
        Some(format!("62{rest}"))
    } else {
        Some(digits)
    }
}

pub fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn build_whatsapp_share_url(phone: &str, message: &str) -> Option<String> {
    let normalized = normalize_wa_phone(phone)?;
    let encoded = encode_uri_component(message);
    Some(format!("https://wa.me/{normalized}?text={encoded}"))
}

pub fn build_order_notification_message(
    business_name: &str,
    order: &OrderDto,
    event_type: &str,
) -> String {
    let total = order
        .total_amount
        .parse()
        .map(format_idr)
        .unwrap_or_else(|_| order.total_amount.clone());
    let paid = order
        .paid_amount
        .parse()
        .map(format_idr)
        .unwrap_or_else(|_| order.paid_amount.clone());
    let balance = order
        .balance_due
        .parse()
        .map(format_idr)
        .unwrap_or_else(|_| order.balance_due.clone());
    let pickup = order
        .pickup_date
        .map(|d| d.to_string())
        .unwrap_or_else(|| "-".to_owned());

    match event_type {
        "PO_CONFIRMED" => format!(
            "Halo dari {business_name}! Pre-Order #{} telah DIKONFIRMASI. Jadwal ambil: {pickup}. Total: {total}, Dibayar: {paid}. Terima kasih!",
            order.order_no
        ),
        "PO_IN_PRODUCTION" => format!(
            "Halo dari {business_name}! Pre-Order #{} sedang kami PANGGANG / PRODUKSI. Estimasi ambil: {pickup}.",
            order.order_no
        ),
        "PO_READY" => format!(
            "Kabar baik dari {business_name}! Pre-Order #{} sudah SIAP DIAMBIL. Sisa tagihan: {balance}.",
            order.order_no
        ),
        "PO_BALANCE_REMINDER" => format!(
            "Pengingat dari {business_name}: Pre-Order #{} memiliki sisa tagihan {balance} (jadwal ambil {pickup}).",
            order.order_no
        ),
        _ => format!(
            "Struk Digital {business_name} — Order #{} ({}). Total: {total} | Dibayar: {paid} | Sisa: {balance}. Terima kasih telah berbelanja!",
            order.order_no, order.status
        ),
    }
}

/// Inserts a notification log only if no matching `(tenant_id, dedup_key)` exists within the
/// last 24 hours (`PRD-F-15` cooldown law). Returns `Some(id)` when enqueued, `None` when deduped.
pub async fn enqueue_with_24h_dedup_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Option<Uuid>,
    channel: &str,
    event_type: &str,
    dedup_key: &str,
    recipient_masked: &str,
) -> AppResult<Option<Uuid>> {
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM notification_logs \
         WHERE tenant_id = $1 AND dedup_key = $2 \
           AND created_at >= NOW() - INTERVAL '24 hours' \
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(dedup_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if exists.is_some() {
        return Ok(None);
    }

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO notification_logs \
            (id, tenant_id, order_id, channel, event_type, dedup_key, recipient_masked, status) \
         VALUES ($1, $2, $3, $4::notification_channel, $5, $6, $7, 'QUEUED'::notification_status)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(order_id)
    .bind(channel)
    .bind(event_type)
    .bind(dedup_key)
    .bind(recipient_masked)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(Some(id))
}

pub struct NotificationLogFilter {
    pub order_id: Option<Uuid>,
    pub channel: Option<String>,
    pub status: Option<String>,
    pub event_type: Option<String>,
    pub page: i64,
    pub per_page: i64,
}

pub async fn list_notification_logs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: NotificationLogFilter,
) -> AppResult<(Vec<NotificationLogDto>, i64)> {
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM notification_logs \
         WHERE tenant_id = $1 \
           AND ($2::uuid IS NULL OR order_id = $2) \
           AND ($3::text IS NULL OR channel::text = $3) \
           AND ($4::text IS NULL OR status::text = $4) \
           AND ($5::text IS NULL OR event_type = $5)",
    )
    .bind(tenant_id)
    .bind(f.order_id)
    .bind(f.channel.as_deref())
    .bind(f.status.as_deref())
    .bind(f.event_type.as_deref())
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rows: Vec<LogRow> = sqlx::query_as(
        "SELECT id, order_id, channel::text, event_type, dedup_key, recipient_masked, \
                status::text, error_summary, sent_at, created_at \
         FROM notification_logs \
         WHERE tenant_id = $1 \
           AND ($2::uuid IS NULL OR order_id = $2) \
           AND ($3::text IS NULL OR channel::text = $3) \
           AND ($4::text IS NULL OR status::text = $4) \
           AND ($5::text IS NULL OR event_type = $5) \
         ORDER BY created_at DESC \
         LIMIT $6 OFFSET $7",
    )
    .bind(tenant_id)
    .bind(f.order_id)
    .bind(f.channel.as_deref())
    .bind(f.status.as_deref())
    .bind(f.event_type.as_deref())
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((rows.into_iter().map(map_log_row).collect(), total))
}
