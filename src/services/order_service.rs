use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use craftelist_core::{round_scale4, OrderStatus};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::routes::order_dto::{
    CreateOrderRequest, OrderDto, OrderItemDto, OrderItemModifierDto, OrderPaymentDto,
};
use crate::services::queue_service::format_queue_label;
use crate::services::recipe_hpp_types::map_db_err;
pub use crate::services::po_quota_service::{
    confirm_po_quota_in_tx, release_po_quota_in_tx, reserve_po_quota_in_tx,
};

pub fn can_view_order_cost(role: &str, is_superadmin: bool) -> bool {
    is_superadmin || matches!(role, ROLE_OWNER | ROLE_ADMIN)
}

#[derive(Debug, sqlx::FromRow)]
pub struct OrderHeaderRow {
    pub id: Uuid,
    pub order_no: String,
    pub outlet_id: Uuid,
    pub outlet_name: Option<String>,
    pub cashier_shift_id: Option<Uuid>,
    pub channel: String,
    pub order_type: String,
    pub fulfillment_type: String,
    pub status: String,
    pub pickup_date: Option<NaiveDate>,
    pub production_start_date: Option<NaiveDate>,
    pub serving_at: Option<DateTime<Utc>>,
    pub reservation_expires_at: Option<DateTime<Utc>>,
    pub subtotal_amount: Decimal,
    pub discount_amount: Decimal,
    pub tax_amount: Decimal,
    pub service_charge_amount: Decimal,
    pub delivery_fee_amount: Decimal,
    pub total_amount: Decimal,
    pub paid_amount: Decimal,
    pub deposit_liability_amount: Decimal,
    pub total_direct_cogs_snapshot: Decimal,
    pub queue_prefix: Option<String>,
    pub queue_no: Option<i32>,
    pub estimated_ready_at: Option<DateTime<Utc>>,
    pub customer_name: Option<String>,
    pub customer_phone: Option<String>,
    pub customer_email: Option<String>,
    pub delivery_address: Option<String>,
    pub courier_id: Option<Uuid>,
    pub courier_name: Option<String>,
    pub courier_kind: Option<String>,
    pub delivery_driver_name: Option<String>,
    pub delivery_driver_phone: Option<String>,
    pub delivery_tracking_ref: Option<String>,
    pub delivery_status: String,
    pub void_reason_kind: Option<String>,
    pub voided_at: Option<DateTime<Utc>>,
    pub refunded_at: Option<DateTime<Utc>>,
    pub offline_stock_conflict: bool,
    pub notes: Option<String>,
    pub completed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

pub fn map_order_header(r: OrderHeaderRow, include_cost: bool) -> OrderDto {
    let balance = (r.total_amount - r.paid_amount).max(Decimal::ZERO);
    let queue_label = format_queue_label(r.queue_prefix.as_deref(), r.queue_no);
    OrderDto {
        id: r.id,
        order_no: r.order_no,
        outlet_id: r.outlet_id,
        outlet_name: r.outlet_name,
        cashier_shift_id: r.cashier_shift_id,
        channel: r.channel,
        order_type: r.order_type,
        fulfillment_type: r.fulfillment_type,
        status: r.status, pickup_date: r.pickup_date, production_start_date: r.production_start_date,
        serving_at: r.serving_at, reservation_expires_at: r.reservation_expires_at,
        subtotal_amount: round_scale4(r.subtotal_amount).to_string(),
        discount_amount: round_scale4(r.discount_amount).to_string(),
        tax_amount: round_scale4(r.tax_amount).to_string(),
        service_charge_amount: round_scale4(r.service_charge_amount).to_string(),
        delivery_fee_amount: round_scale4(r.delivery_fee_amount).to_string(),
        total_amount: round_scale4(r.total_amount).to_string(),
        paid_amount: round_scale4(r.paid_amount).to_string(),
        balance_due: round_scale4(balance).to_string(),
        deposit_liability_amount: round_scale4(r.deposit_liability_amount).to_string(),
        total_direct_cogs_snapshot: include_cost.then(|| round_scale4(r.total_direct_cogs_snapshot).to_string()),
        queue_prefix: r.queue_prefix, queue_no: r.queue_no, queue_label,
        estimated_ready_at: r.estimated_ready_at,
        customer_name: r.customer_name, customer_phone: r.customer_phone,
        customer_email: r.customer_email,
        delivery_address: r.delivery_address, courier_id: r.courier_id,
        courier_name: r.courier_name, courier_kind: r.courier_kind,
        delivery_driver_name: r.delivery_driver_name, delivery_driver_phone: r.delivery_driver_phone,
        delivery_tracking_ref: r.delivery_tracking_ref, delivery_status: r.delivery_status,
        void_reason_kind: r.void_reason_kind, voided_at: r.voided_at, refunded_at: r.refunded_at,
        offline_stock_conflict: r.offline_stock_conflict,
        notes: r.notes, completed_at: r.completed_at, created_at: r.created_at,
        items: Vec::new(), payments: Vec::new(), production_batches: Vec::new(),
    }
}

/// Resolves current local date & time in the tenant's IANA timezone via PostgreSQL 16.
pub async fn tenant_local_now_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<(NaiveDate, NaiveTime)> {
    let row: (NaiveDate, NaiveTime) = sqlx::query_as(
        "SELECT (NOW() AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta'))::date, \
                (NOW() AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta'))::time \
         FROM tenants WHERE id=$1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(row)
}

/// Resolves flat delivery fee for an active outlet delivery zone (returns 0 for pickup/unspecified).
pub async fn resolve_delivery_fee_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    fulfillment: &str,
    zone_id: Option<Uuid>,
) -> AppResult<Decimal> {
    if fulfillment != "DELIVERY" {
        return Ok(Decimal::ZERO);
    }
    let Some(zid) = zone_id else {
        return Ok(Decimal::ZERO);
    };
    let zrow: Option<(Decimal,)> = sqlx::query_as(
        "SELECT flat_fee FROM delivery_zones \
         WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND is_active=TRUE AND deleted_at IS NULL",
    )
    .bind(zid)
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((fee,)) = zrow else {
        return Err(AppError::NotFound(
            "Zona pengiriman tidak ditemukan".to_owned(),
        ));
    };
    Ok(round_scale4(fee))
}

pub fn generate_order_no(prefix: &str, id: Uuid) -> String {
    let hex = id.simple().to_string();
    let tail = &hex[hex.len() - 8..].to_ascii_uppercase();
    format!("{prefix}-{}-{tail}", Utc::now().format("%Y%m%d"))
}

pub fn parse_order_status(raw: &str) -> AppResult<OrderStatus> {
    match raw {
        "PENDING_PAYMENT" => Ok(OrderStatus::AwaitingPayment),
        "AWAITING_VERIFICATION" => Ok(OrderStatus::AwaitingVerification),
        "CONFIRMED" => Ok(OrderStatus::Confirmed),
        "IN_PRODUCTION" => Ok(OrderStatus::InProduction),
        "READY" => Ok(OrderStatus::Ready),
        "COMPLETED" => Ok(OrderStatus::Completed),
        "EXPIRED" => Ok(OrderStatus::Expired),
        "VOIDED" => Ok(OrderStatus::Voided),
        "REFUNDED" => Ok(OrderStatus::Refunded),
        other => Err(AppError::Conflict(format!(
            "Status pesanan tidak dikenal: '{other}'"
        ))),
    }
}

pub async fn load_order_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
) -> AppResult<OrderDto> {
    let row: Option<OrderHeaderRow> = sqlx::query_as(
        "SELECT o.id, o.order_no, o.outlet_id, out.name AS outlet_name, o.cashier_shift_id, o.channel::text AS channel, \
                o.order_type::text AS order_type, o.fulfillment_type::text AS fulfillment_type, \
                o.status::text AS status, o.pickup_date, o.production_start_date, o.serving_at, o.reservation_expires_at, \
                o.subtotal_amount, o.discount_amount, o.tax_amount, o.service_charge_amount, o.delivery_fee_amount, \
                o.total_amount, o.paid_amount, o.deposit_liability_amount, \
                o.total_direct_cogs_snapshot, o.queue_prefix, o.queue_no, o.estimated_ready_at, \
                tc.display_name AS customer_name, tc.phone AS customer_phone, tc.email AS customer_email, o.delivery_address, \
                o.courier_id, c.name AS courier_name, c.courier_kind::text AS courier_kind, \
                o.delivery_driver_name, o.delivery_driver_phone, o.delivery_tracking_ref, \
                o.delivery_status::text AS delivery_status, \
                o.void_reason_kind::text AS void_reason_kind, o.voided_at, o.refunded_at, o.offline_stock_conflict, o.notes, \
                o.completed_at, o.created_at \
         FROM orders o \
         LEFT JOIN outlets out ON out.id = o.outlet_id AND out.tenant_id = o.tenant_id \
         LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
         LEFT JOIN couriers c ON c.id = o.courier_id AND c.tenant_id = o.tenant_id \
         WHERE o.id=$1 AND o.tenant_id=$2",
    )
    .bind(order_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    let Some(header) = row else {
        return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
    };
    let mut dto = map_order_header(header, true);

    type ItemRow = (
        Uuid,
        Uuid,
        String,
        String,
        Decimal,
        i32,
        Decimal,
        Decimal,
        Option<String>,
    );
    let items: Vec<ItemRow> = sqlx::query_as(
        "SELECT id, product_variant_id, sku_snapshot, name_snapshot, qty, \
                po_quota_weight_snapshot, unit_price_snapshot, line_total, notes \
         FROM order_items WHERE tenant_id=$1 AND order_id=$2 ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out_items = Vec::with_capacity(items.len());
    for it in items {
        type ModRow = (Uuid, Uuid, String, Decimal, Option<DateTime<Utc>>);
        let mods: Vec<ModRow> = sqlx::query_as(
            "SELECT id, product_modifier_id, modifier_name_snapshot, price_delta_snapshot, \
                    stock_deducted_at \
             FROM order_item_modifiers \
             WHERE tenant_id=$1 AND order_item_id=$2 ORDER BY created_at ASC",
        )
        .bind(tenant_id)
        .bind(it.0)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;

        out_items.push(OrderItemDto {
            id: it.0,
            product_variant_id: it.1,
            sku_snapshot: it.2,
            name_snapshot: it.3,
            qty: round_scale4(it.4).to_string(),
            po_quota_weight_snapshot: it.5,
            unit_price_snapshot: round_scale4(it.6).to_string(),
            line_total: round_scale4(it.7).to_string(),
            notes: it.8,
            modifiers: mods
                .into_iter()
                .map(|m| OrderItemModifierDto {
                    id: m.0,
                    product_modifier_id: m.1,
                    modifier_name: m.2,
                    price_delta: round_scale4(m.3).to_string(),
                    stock_deducted_at: m.4,
                })
                .collect(),
        });
    }
    dto.items = out_items;

    type PayRow = (
        Uuid,
        Uuid,
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        Decimal,
        Option<Uuid>,
        DateTime<Utc>,
    );
    let pays: Vec<PayRow> = sqlx::query_as(
        "SELECT id, payment_method_id, cashier_shift_id, confirmed_by_user_id, \
                payment_kind::text, verification_status::text, \
                amount, proof_asset_id, paid_at \
         FROM order_payments WHERE tenant_id=$1 AND order_id=$2 ORDER BY paid_at ASC",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    dto.payments = pays.into_iter().map(|p| OrderPaymentDto {
        id: p.0, payment_method_id: p.1, cashier_shift_id: p.2, confirmed_by_user_id: p.3,
        payment_kind: p.4, verification_status: p.5, amount: round_scale4(p.6).to_string(),
        proof_asset_id: p.7, paid_at: p.8,
    }).collect();
    dto.production_batches =
        crate::services::order_query_service::load_order_production_batches_in_tx(
            tx, tenant_id, order_id,
        )
        .await?;
    Ok(dto)
}

const ALLOWED_CHANNELS: &[&str] = &[
    "WEB_POS",
    "DESKTOP_POS",
    "MOBILE_POS",
    "STOREFRONT_WEB",
    "CUSTOMER_APP",
];

pub fn validate_create_order_input(
    req: &CreateOrderRequest,
) -> AppResult<(String, String, String)> {
    let channel = req.channel.trim().to_ascii_uppercase();
    if !ALLOWED_CHANNELS.contains(&channel.as_str()) {
        return Err(AppError::validation(
            "channel",
            "Channel pesanan tidak valid",
        ));
    }
    let order_type = req.order_type.trim().to_ascii_uppercase();
    if order_type != "WALK_IN" && order_type != "PRE_ORDER" {
        return Err(AppError::validation(
            "order_type",
            "order_type wajib WALK_IN atau PRE_ORDER",
        ));
    }
    let fulfillment = req.fulfillment_type.trim().to_ascii_uppercase();
    if fulfillment != "PICKUP" && fulfillment != "DELIVERY" {
        return Err(AppError::validation(
            "fulfillment_type",
            "fulfillment_type wajib PICKUP atau DELIVERY",
        ));
    }
    if req.items.is_empty() {
        return Err(AppError::validation(
            "items",
            "Pesanan wajib memiliki minimal 1 item",
        ));
    }
    if order_type == "PRE_ORDER" && req.pickup_date.is_none() && req.serving_at.is_none() {
        return Err(AppError::validation(
            "pickup_date",
            "pickup_date atau serving_at wajib diisi untuk PRE_ORDER",
        ));
    }
    Ok((channel, order_type, fulfillment))
}
