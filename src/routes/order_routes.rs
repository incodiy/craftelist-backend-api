use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{Duration, NaiveTime, Utc};
use craftelist_core::{
    validate_order_transition, OrderPricingInput, OrderStatus, OrderTransitionContext,
};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::order_dto::{
    CreateOrderRequest, ListOrdersQuery, OrderDto, TransitionOrderStatusRequest,
};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::notification_service::enqueue_with_24h_dedup_in_tx;
use crate::services::order_delivery_service::{
    resolve_delivery_with_courier_in_tx, DeliveryResolveInput, validate_po_schedule,
};
use crate::services::order_lines_service::{
    fulfill_preorder_fefo_in_tx, insert_order_items_in_tx, LineInsertCtx,
};
use crate::services::order_service::{
    can_view_order_cost, generate_order_no, load_order_detail_in_tx, map_order_header,
    parse_order_status, reserve_po_quota_in_tx, tenant_local_now_in_tx,
    validate_create_order_input, OrderHeaderRow,
};
use crate::services::promotion_service::redeem_promo_and_price_order_in_tx;
use crate::services::queue_service::{
    allocate_order_queue_in_tx, count_active_walkin_ahead_in_tx,
    max_prep_minutes_for_variants_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

pub async fn list_orders(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<ListOrdersQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<OrderDto>>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let outlet_id = q.outlet_id;
    let status = q.status.map(|s| s.trim().to_ascii_uppercase());
    let order_type = q.order_type.map(|s| s.trim().to_ascii_uppercase());
    let pickup_date = q.pickup_date;

    let (rows, total) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM orders \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::text IS NULL OR status::text=$3) \
               AND ($4::text IS NULL OR order_type::text=$4) \
               AND ($5::date IS NULL OR pickup_date=$5)",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(&status)
            .bind(&order_type)
            .bind(pickup_date)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let list: Vec<OrderHeaderRow> = sqlx::query_as(
                "SELECT o.id, o.order_no, o.outlet_id, o.cashier_shift_id, o.channel::text AS channel, \
                    o.order_type::text AS order_type, o.fulfillment_type::text AS fulfillment_type, \
                    o.status::text AS status, o.pickup_date, o.production_start_date, o.serving_at, o.reservation_expires_at, \
                    o.subtotal_amount, o.discount_amount, o.tax_amount, o.service_charge_amount, o.delivery_fee_amount, \
                    o.total_amount, o.paid_amount, o.deposit_liability_amount, \
                    o.total_direct_cogs_snapshot, o.queue_prefix, o.queue_no, o.estimated_ready_at, \
                    tc.display_name AS customer_name, tc.phone AS customer_phone, o.delivery_address, \
                    o.courier_id, c.name AS courier_name, c.courier_kind::text AS courier_kind, \
                    o.delivery_driver_name, o.delivery_driver_phone, o.delivery_tracking_ref, \
                    o.delivery_status::text AS delivery_status, \
                    o.void_reason_kind::text AS void_reason_kind, o.offline_stock_conflict, o.notes, \
                    o.completed_at, o.created_at \
             FROM orders o \
             LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
             LEFT JOIN couriers c ON c.id = o.courier_id AND c.tenant_id = o.tenant_id \
             WHERE o.tenant_id=$1 AND ($2::uuid IS NULL OR o.outlet_id=$2) AND ($3::text IS NULL OR o.status::text=$3) \
               AND ($4::text IS NULL OR o.order_type::text=$4) AND ($5::date IS NULL OR o.pickup_date=$5) \
             ORDER BY o.created_at DESC LIMIT $6 OFFSET $7",
            )
            .bind(t.tenant_id).bind(outlet_id).bind(&status).bind(&order_type)
            .bind(pickup_date).bind(i64::from(per_page)).bind(i64::from(offset))
            .fetch_all(&mut *tx).await.map_err(map_db_err)?;

            Ok(((list, total.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(|r| map_order_header(r, include_cost)).collect(),
        page_meta(page, per_page, total),
        "Daftar pesanan",
    )))
}

pub async fn get_order(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let mut dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;
    if !include_cost { dto.total_direct_cogs_snapshot = None; }
    Ok(Json(ApiEnvelope::ok(dto, "Detail pesanan")))
}

/// Server-authoritative order creation (Walk-In POS FEFO + Open-Shift guard; PO weighted quota + TTL `SP-11`).
pub async fn create_order(
    State(st): State<AppState>,
    t: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateOrderRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OrderDto>>)> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let idem_key = require_idempotency_key(&headers)?;
    let (channel, order_type, fulfillment) = validate_create_order_input(&req)?;

    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let order_id = req.client_order_id.unwrap_or_else(Uuid::now_v7);
    let clean_notes = req.notes.as_deref().map(|s| ammonia::clean(s.trim()));
    let clean_addr = req
        .delivery_address
        .as_deref()
        .map(|s| ammonia::clean(s.trim()));

    let dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let existing: Option<(Uuid,)> =
                sqlx::query_as("SELECT id FROM orders WHERE tenant_id=$1 AND idempotency_key=$2")
                    .bind(t.tenant_id)
                    .bind(&idem_key)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
            if let Some((eid,)) = existing {
                let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, eid).await?;
                return Ok((detail, tx));
            }

            let outlet: Option<(bool, i32, Option<NaiveTime>, i32)> = sqlx::query_as(
                "SELECT is_open, daily_po_quota, po_cutoff_time, po_reservation_ttl_minutes \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(req.outlet_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((is_open, default_quota, cutoff_time, ttl_minutes)) = outlet else {
                return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
            };
            if order_type == "WALK_IN" && !is_open {
                return Err(AppError::Conflict("Outlet sedang tutup dan tidak menerima pesanan Walk-In".to_owned()));
            }

            let mut resolved_shift_id = req.cashier_shift_id;
            if channel == "WEB_POS" || order_type == "WALK_IN" {
                let shift_row: Option<(Uuid,)> = if let Some(sid) = req.cashier_shift_id {
                    sqlx::query_as(
                        "SELECT id FROM cashier_shifts \
                     WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND status='OPEN'",
                    )
                    .bind(sid)
                    .bind(t.tenant_id)
                    .bind(req.outlet_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?
                } else {
                    sqlx::query_as(
                        "SELECT id FROM cashier_shifts \
                     WHERE tenant_id=$1 AND outlet_id=$2 AND cashier_user_id=$3 AND status='OPEN'",
                    )
                    .bind(t.tenant_id)
                    .bind(req.outlet_id)
                    .bind(t.user.user_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?
                };
                let Some((sid,)) = shift_row else {
                    return Err(AppError::Conflict(
                    "Shift kasir berstatus OPEN wajib dibuka terlebih dahulu sebelum transaksi POS"
                        .to_owned(),
                ));
                };
                resolved_shift_id = Some(sid);
            }

            let (tax_enabled, tax_pct, svc_pct, tenant_tz): (bool, Decimal, Decimal, String) =
                sqlx::query_as("SELECT tax_enabled, tax_rate_pct, service_charge_pct, timezone FROM tenants WHERE id=$1")
                    .bind(t.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;

            let (local_today, local_now_time) =
                tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
            let today = local_today;
            let eff_pickup_date = req.pickup_date.or_else(|| req.serving_at.map(|dt| dt.date_naive()));
            validate_po_schedule(req.production_start_date, req.serving_at, eff_pickup_date)?;
            if order_type == "PRE_ORDER" {
                if let Some(pd) = eff_pickup_date {
                    if pd < local_today {
                        return Err(AppError::validation("pickup_date", "Tanggal ambil PO tidak boleh di masa lalu"));
                    }
                    if pd == local_today && cutoff_time.is_some_and(|cutoff| local_now_time > cutoff) {
                        return Err(AppError::Conflict("Slot Pre-Order hari ini sudah melewati jam cut-off (SP-11)".to_owned()));
                    }
                }
            }

            let deliv = resolve_delivery_with_courier_in_tx(
                &mut tx,
                t.tenant_id,
                DeliveryResolveInput {
                    outlet_id: req.outlet_id,
                    fulfillment: &fulfillment,
                    zone_id: req.delivery_zone_id,
                    courier_id: req.courier_id,
                    driver_name: req.delivery_driver_name.as_deref(),
                    driver_phone: req.delivery_driver_phone.as_deref(),
                    tracking_ref: req.delivery_tracking_ref.as_deref(),
                },
            ).await?;
            let delivery_fee = deliv.fee;

            let order_no = generate_order_no(if order_type == "PRE_ORDER" { "PO" } else { "POS" }, order_id);
            let reservation_expires_at = (order_type == "PRE_ORDER")
                .then(|| Utc::now() + Duration::minutes(i64::from(ttl_minutes)));

            sqlx::query(
                "INSERT INTO orders \
                (id, tenant_id, outlet_id, cashier_shift_id, customer_id, delivery_zone_id, \
                 delivery_address, notes, order_no, channel, order_type, fulfillment_type, \
                 status, pickup_date, production_start_date, serving_at, reservation_expires_at, \
                 courier_id, delivery_driver_name, delivery_driver_phone, delivery_tracking_ref, \
                 delivery_status, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::order_channel,$11::order_type,\
                     $12::order_fulfillment_type,'PENDING_PAYMENT'::order_status,$13,$14,$15,$16,\
                     $17,$18,$19,$20,$21::delivery_status_enum,$22)",
            )
            .bind(order_id).bind(t.tenant_id).bind(req.outlet_id).bind(resolved_shift_id)
            .bind(req.customer_id).bind(req.delivery_zone_id).bind(&clean_addr).bind(&clean_notes)
            .bind(&order_no).bind(&channel).bind(&order_type).bind(&fulfillment)
            .bind(eff_pickup_date).bind(req.production_start_date).bind(req.serving_at)
            .bind(reservation_expires_at).bind(deliv.courier_id).bind(&deliv.driver_name)
            .bind(&deliv.driver_phone).bind(&deliv.tracking_ref).bind(deliv.status).bind(&idem_key)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            let sum = insert_order_items_in_tx(
                &mut tx,
                LineInsertCtx {
                    tenant_id: t.tenant_id,
                    outlet_id: req.outlet_id,
                    user_id: Some(t.user.user_id),
                    order_id,
                    order_type: &order_type,
                    idem_key: &idem_key,
                    today,
                },
                &req.items,
            )
            .await?;

            if order_type == "PRE_ORDER" {
                let pd = eff_pickup_date.ok_or_else(|| AppError::validation("pickup_date", "Wajib diisi"))?;
                reserve_po_quota_in_tx(&mut tx, t.tenant_id, req.outlet_id, pd, default_quota, sum.total_quota_weight, None).await?;
            }

            let pricing = redeem_promo_and_price_order_in_tx(
                &mut tx,
                t.tenant_id,
                req.outlet_id,
                req.promo_code.as_deref(),
                sum.total_item_qty,
                OrderPricingInput {
                    subtotal: sum.subtotal,
                    delivery_fee,
                    tax_enabled,
                    tax_rate_pct: tax_pct,
                    service_charge_pct: svc_pct,
                },
            )
            .await?;

            let v_ids: Vec<Uuid> = req.items.iter().map(|i| i.product_variant_id).collect();
            let max_prep = max_prep_minutes_for_variants_in_tx(&mut tx, t.tenant_id, &v_ids).await?;
            let ahead = if order_type == "WALK_IN" { count_active_walkin_ahead_in_tx(&mut tx, t.tenant_id, req.outlet_id, order_id, today, &tenant_tz).await? } else { 0 };
            let qalloc = allocate_order_queue_in_tx(&mut tx, t.tenant_id, req.outlet_id, eff_pickup_date.unwrap_or(today), &order_type, max_prep, ahead).await?;
            sqlx::query(
                "UPDATE orders SET subtotal_amount=$3, discount_amount=$4, tax_amount=$5, service_charge_amount=$6, \
                 delivery_fee_amount=$7, total_amount=$8, total_direct_cogs_snapshot=$9, queue_prefix=$10, queue_no=$11, estimated_ready_at=$12, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id).bind(t.tenant_id).bind(pricing.subtotal_amount).bind(pricing.discount_amount)
            .bind(pricing.tax_amount).bind(pricing.service_charge_amount).bind(pricing.delivery_fee_amount)
            .bind(pricing.total_amount).bind(craftelist_core::round_scale4(sum.total_direct_cogs))
            .bind(&qalloc.prefix).bind(qalloc.queue_no).bind(qalloc.estimated_ready_at)
            .execute(&mut *tx).await.map_err(map_db_err)?;
            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    ).await?;
    let mut dto = dto;
    if !include_cost { dto.total_direct_cogs_snapshot = None; }
    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(req.outlet_id)).await;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Pesanan dibuat"))))
}

pub async fn transition_order_status(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    Json(req): Json<TransitionOrderStatusRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let target_raw = req.target_status.trim().to_ascii_uppercase();
    let target_enum = parse_order_status(&target_raw)?;

    let dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let locked: Option<(Uuid, String, String, Decimal, Decimal)> = sqlx::query_as(
                "SELECT outlet_id, order_type::text, status::text, total_amount, paid_amount FROM orders \
             WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, order_type, cur_raw, total, paid)) = locked else {
                return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
            };
            let cur_enum = parse_order_status(&cur_raw)?;
            validate_order_transition(cur_enum, target_enum, OrderTransitionContext::default())
                .map_err(|e| AppError::Conflict(e.to_string()))?;

            if target_enum == OrderStatus::Completed && paid < total {
                return Err(AppError::Conflict(
                    "Pesanan belum lunas; lunasi sisa tagihan sebelum menyelesaikan pesanan"
                        .to_owned(),
                ));
            }

            if target_enum == OrderStatus::Completed {
                let cogs_snapshot = if order_type == "PRE_ORDER" {
                    let (local_today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
                    fulfill_preorder_fefo_in_tx(
                        &mut tx,
                        t.tenant_id,
                        outlet_id,
                        order_id,
                        t.user.user_id,
                        local_today,
                    )
                    .await?
                } else {
                    Decimal::ZERO
                };
                sqlx::query(
                    "UPDATE orders \
                 SET status='COMPLETED'::order_status, deposit_liability_amount=0, \
                     total_direct_cogs_snapshot = CASE WHEN $3 > 0 THEN $3 ELSE total_direct_cogs_snapshot END, \
                     completed_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
                )
                .bind(order_id)
                .bind(t.tenant_id)
                .bind(cogs_snapshot)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            } else {
                sqlx::query(
                    "UPDATE orders SET status=$3::order_status, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
                )
                .bind(order_id)
                .bind(t.tenant_id)
                .bind(&target_raw)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;

                if order_type == "PRE_ORDER"
                    && matches!(
                        target_raw.as_str(),
                        "CONFIRMED" | "IN_PRODUCTION" | "READY"
                    )
                {
                    let event_type = match target_raw.as_str() {
                        "CONFIRMED" => "PO_CONFIRMED",
                        "IN_PRODUCTION" => "PO_IN_PRODUCTION",
                        _ => "PO_READY",
                    };
                    let dedup = format!("ORDER_STATUS:{event_type}:{order_id}");
                    let _ = enqueue_with_24h_dedup_in_tx(
                        &mut tx,
                        t.tenant_id,
                        "WHATSAPP",
                        event_type,
                        &dedup,
                        &order_id.to_string(),
                    )
                    .await?;
                }
            }

            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;

    let mut dto = dto;
    if !include_cost { dto.total_direct_cogs_snapshot = None; }
    Ok(Json(ApiEnvelope::ok(dto, "Status pesanan diperbarui")))
}
