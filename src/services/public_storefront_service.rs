use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rand::RngCore;
use redis::AsyncCommands;
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_public_tx;
use crate::error::{AppError, AppResult};
use crate::routes::public_storefront_dto::{
    PublicOrderItemDto, PublicOrderPaymentDto, PublicOrderStatusDto,
};
use crate::security::jwt::verify_access_token;
use crate::services::queue_service::format_queue_label;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

pub const SAFE_PO_UNAVAILABLE_MSG: &str = "Slot Pre-Order sementara tidak tersedia";
pub const MAX_GUEST_PROOF_BYTES: i64 = 5_242_880;
pub const PROOF_RATE_LIMIT_MAX: i64 = 10;
pub const PROOF_RATE_LIMIT_WINDOW_SECS: i64 = 300;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ResolvedPublicTenant {
    pub id: Uuid,
    pub slug: String,
    pub business_name: String,
    pub timezone: String,
    pub white_label_enabled: bool,
    pub tax_enabled: bool,
    pub tax_rate_pct: Decimal,
    pub service_charge_pct: Decimal,
    pub logo_asset_id: Option<Uuid>,
    pub hero_banner_asset_id: Option<Uuid>,
    pub tagline: Option<String>,
    pub story_html: Option<String>,
    pub brand_primary_color: Option<String>,
    pub display_font_key: Option<String>,
    pub whatsapp_number: Option<String>,
    pub instagram_handle: Option<String>,
}

pub fn normalize_slug(raw: &str) -> AppResult<String> {
    let s = raw.trim().to_ascii_lowercase();
    let ok = !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(AppError::NotFound("Storefront tidak ditemukan".to_owned()));
    }
    Ok(s)
}

pub async fn resolve_public_tenant(
    state: &AppState,
    raw_slug: &str,
) -> AppResult<ResolvedPublicTenant> {
    let slug = normalize_slug(raw_slug)?;
    let found: Option<ResolvedPublicTenant> = with_public_tx(&state.pg, None, move |mut tx| async move {
        let row = sqlx::query_as(
            "SELECT id, slug, business_name, timezone, white_label_enabled, \
                    tax_enabled, tax_rate_pct, service_charge_pct, logo_asset_id, \
                    hero_banner_asset_id, tagline, story_html, brand_primary_color, \
                    display_font_key, whatsapp_number, instagram_handle \
             FROM tenants \
             WHERE slug = $1 AND deleted_at IS NULL \
               AND status IN ('TRIAL', 'ACTIVE', 'GRACE_PERIOD')",
        )
        .bind(&slug)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok((row, tx))
    })
    .await?;

    found.ok_or_else(|| AppError::NotFound("Storefront tidak ditemukan".to_owned()))
}

pub fn generate_tracking_token() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let raw = hex::encode(bytes);
    let hash = hash_tracking_token(&raw);
    (raw, hash)
}

pub fn hash_tracking_token(raw: &str) -> String {
    hex::encode(Sha256::digest(raw.trim().as_bytes()))
}

pub fn validate_tracking_token_input(raw: &str) -> AppResult<String> {
    let t = raw.trim();
    if t.len() < 24 {
        return Err(AppError::Unauthorized(
            "Token pelacakan pesanan tidak valid".to_owned(),
        ));
    }
    Ok(hash_tracking_token(t))
}

pub fn extract_optional_user_id(headers: &HeaderMap, jwt_secret: &str) -> Option<Uuid> {
    let hdr = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let tok = hdr.strip_prefix("Bearer ")?.trim();
    if tok.is_empty() {
        return None;
    }
    verify_access_token(jwt_secret, tok).ok().map(|c| c.sub)
}

pub fn proof_mime_to_ext(mime: &str) -> AppResult<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" => Ok("jpg"),
        "image/png" => Ok("png"),
        "image/webp" => Ok("webp"),
        "application/pdf" => Ok("pdf"),
        _ => Err(AppError::validation(
            "mime_type",
            "Format file wajib image/jpeg, image/png, image/webp, atau application/pdf",
        )),
    }
}

pub async fn check_guest_proof_rate_limit(
    redis: &redis::aio::ConnectionManager,
    tenant_id: Uuid,
    order_no: &str,
) -> AppResult<()> {
    let mut conn = redis.clone();
    let key = format!("ratelimit:guest_proof:{tenant_id}:{order_no}");
    let count: i64 = conn.incr(&key, 1).await.unwrap_or(1);
    if count == 1 {
        let _: Result<bool, _> = conn.expire(&key, PROOF_RATE_LIMIT_WINDOW_SECS).await;
    }
    if count > PROOF_RATE_LIMIT_MAX {
        return Err(AppError::Conflict(
            "Terlalu banyak permintaan unggah bukti. Coba beberapa menit lagi".to_owned(),
        ));
    }
    Ok(())
}

pub async fn upsert_public_customer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    global_user_id: Option<Uuid>,
    name: &str,
    phone: &str,
) -> AppResult<Uuid> {
    let clean_name = ammonia::clean(name.trim());
    let clean_phone = ammonia::clean(phone.trim());
    if let Some(uid) = global_user_id {
        let existing: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM tenant_customers \
             WHERE tenant_id=$1 AND global_user_id=$2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(uid)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if let Some((cid,)) = existing {
            sqlx::query(
                "UPDATE tenant_customers SET display_name=$2, phone=$3, \
                 total_orders_count=total_orders_count+1, updated_at=NOW() WHERE id=$1",
            )
            .bind(cid)
            .bind(&clean_name)
            .bind(&clean_phone)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            return Ok(cid);
        }
    }

    let cid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant_customers \
            (id, tenant_id, global_user_id, display_name, phone, total_orders_count) \
         VALUES ($1, $2, $3, $4, $5, 1)",
    )
    .bind(cid)
    .bind(tenant_id)
    .bind(global_user_id)
    .bind(&clean_name)
    .bind(&clean_phone)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(cid)
}

#[derive(Debug, sqlx::FromRow)]
struct PublicOrderRow {
    id: Uuid,
    order_no: String,
    outlet_id: Uuid,
    order_type: String,
    fulfillment_type: String,
    status: String,
    total_amount: Decimal,
    paid_amount: Decimal,
    delivery_fee_amount: Decimal,
    pickup_date: Option<NaiveDate>,
    reservation_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    queue_prefix: Option<String>,
    queue_no: Option<i32>,
    estimated_ready_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn load_public_order_status_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_no: &str,
) -> AppResult<PublicOrderStatusDto> {
    let row: Option<PublicOrderRow> = sqlx::query_as(
        "SELECT id, order_no, outlet_id, order_type::text AS order_type, \
                fulfillment_type::text AS fulfillment_type, status::text AS status, \
                total_amount, paid_amount, delivery_fee_amount, pickup_date, \
                reservation_expires_at, queue_prefix, queue_no, estimated_ready_at, created_at \
         FROM orders WHERE tenant_id=$1 AND order_no=$2",
    )
    .bind(tenant_id)
    .bind(order_no)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(o) = row else {
        return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
    };

    type ItemRow = (String, Decimal, Decimal, Decimal, Option<String>);
    let items: Vec<ItemRow> = sqlx::query_as(
        "SELECT name_snapshot, qty, unit_price_snapshot, line_total, notes \
         FROM order_items WHERE tenant_id=$1 AND order_id=$2 ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(o.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    type PayRow = (
        Uuid,
        Uuid,
        String,
        String,
        Decimal,
        chrono::DateTime<chrono::Utc>,
    );
    let payments: Vec<PayRow> = sqlx::query_as(
        "SELECT id, payment_method_id, payment_kind::text, verification_status::text, \
                amount, paid_at \
         FROM order_payments WHERE tenant_id=$1 AND order_id=$2 ORDER BY paid_at ASC",
    )
    .bind(tenant_id)
    .bind(o.id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let balance = (o.total_amount - o.paid_amount).max(Decimal::ZERO);
    Ok(PublicOrderStatusDto {
        order_no: o.order_no,
        outlet_id: o.outlet_id,
        order_type: o.order_type,
        fulfillment_type: o.fulfillment_type,
        status: o.status,
        total_amount: round_scale4(o.total_amount).to_string(),
        paid_amount: round_scale4(o.paid_amount).to_string(),
        balance_due: round_scale4(balance).to_string(),
        delivery_fee_amount: round_scale4(o.delivery_fee_amount).to_string(),
        pickup_date: o.pickup_date,
        reservation_expires_at: o.reservation_expires_at,
        queue_label: format_queue_label(o.queue_prefix.as_deref(), o.queue_no),
        estimated_ready_at: o.estimated_ready_at,
        created_at: o.created_at,
        items: items
            .into_iter()
            .map(|i| PublicOrderItemDto {
                name_snapshot: i.0,
                qty: round_scale4(i.1).to_string(),
                unit_price_snapshot: round_scale4(i.2).to_string(),
                line_total: round_scale4(i.3).to_string(),
                notes: i.4,
            })
            .collect(),
        payments: payments
            .into_iter()
            .map(|p| PublicOrderPaymentDto {
                id: p.0,
                payment_method_id: p.1,
                payment_kind: p.2,
                verification_status: p.3,
                amount: round_scale4(p.4).to_string(),
                paid_at: p.5,
            })
            .collect(),
    })
}
