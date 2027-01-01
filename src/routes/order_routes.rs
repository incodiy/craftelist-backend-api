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
use crate::services::notification_service::{enqueue_with_24h_dedup_in_tx, mask_phone};
use crate::services::order_query_service::list_orders_filtered_in_tx;
use crate::services::order_delivery_service::{
    resolve_delivery_with_courier_in_tx, DeliveryResolveInput, validate_po_schedule,
};
use crate::services::order_lines_service::{
    fulfill_preorder_fefo_in_tx, insert_order_items_in_tx, LineInsertCtx,
};
use crate::services::order_payment_guards::resolve_open_shift_in_tx;
use crate::services::order_service::{
    can_view_order_cost, generate_order_no, load_order_detail_in_tx, map_order_header,
    parse_order_status, reserve_po_quota_in_tx, tenant_local_now_in_tx,
    validate_create_order_input,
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
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let (rows, total, page, per_page) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let res = list_orders_filtered_in_tx(&mut tx, t.tenant_id, &q).await?;
            Ok((res, tx))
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

            type OutletRuleTuple = (bool, i32, bool, Vec<i16>, bool, Option<NaiveTime>, i32);
            let outlet: Option<OutletRuleTuple> = sqlx::query_as(
                "SELECT is_open, daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays, po_cutoff_time, po_reservation_ttl_minutes \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(req.outlet_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((is_open, default_quota, po_unlim, closed_wd, auto_hol, cutoff_time, ttl_minutes)) = outlet else {
                return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
            };
            let po_rule = crate::services::po_quota_service::OutletPoRule {
                daily_po_quota: default_quota,
                po_quota_unlimited: po_unlim,
                closed_weekdays: closed_wd,
                auto_close_national_holidays: auto_hol,
            };
            if order_type == "WALK_IN" && !is_open {
                return Err(AppError::Conflict("Outlet sedang tutup dan tidak menerima pesanan Walk-In".to_owned()));
            }

            let resolved_shift_id = if channel == "WEB_POS" || order_type == "WALK_IN" {
                resolve_open_shift_in_tx(
                    &mut tx,
                    t.tenant_id,
                    req.outlet_id,
                    t.user.user_id,
                    &t.role,
                    req.cashier_shift_id,
                    true,
                )
                .await?
            } else {
                req.cashier_shift_id
            };

            let (tax_enabled, tax_pct, svc_pct, tenant_tz): (bool, Decimal, Decimal, String) =
                sqlx::query_as("SELECT tax_enabled, tax_rate_pct, service_charge_pct, timezone FROM tenants WHERE id=$1")
                    .bind(t.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;

            let (local_today, local_now_time) =
                tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
            let today = local_today;
            let serving_local_date = if let Some(dt) = req.serving_at {
                let tz_eff = if tenant_tz.trim().is_empty() { "Asia/Jakarta" } else { tenant_tz.trim() };
                let (d,): (chrono::NaiveDate,) = sqlx::query_as(
                    "SELECT ($1::timestamptz AT TIME ZONE $2)::date",
                )
                .bind(dt)
                .bind(tz_eff)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
                Some(d)
            } else {
                None
            };
            let eff_pickup_date = req.pickup_date.or(serving_local_date);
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
            let walk_in_ttl = st.config.walk_in_reservation_ttl_minutes;
            let reservation_expires_at = Some(if order_type == "PRE_ORDER" {
                Utc::now() + Duration::minutes(i64::from(ttl_minutes))
            } else {
                Utc::now() + Duration::minutes(walk_in_ttl)
            });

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
                reserve_po_quota_in_tx(&mut tx, t.tenant_id, req.outlet_id, pd, &po_rule, sum.total_quota_weight, None).await?;
            }

            let item_qtys: Vec<(Uuid, Decimal)> = req
                .items
                .iter()
                .filter_map(|i| i.qty.trim().parse::<Decimal>().ok().map(|q| (i.product_variant_id, q)))
                .collect();
            let redeemed = redeem_promo_and_price_order_in_tx(
                &mut tx,
                crate::services::promotion_service::PromoRedeemCtx {
                    tenant_id: t.tenant_id,
                    order_id,
                    order_outlet_id: req.outlet_id,
                    customer_id: req.customer_id,
                    channel: &channel,
                    promo_code: req.promo_code.as_deref(),
                    total_item_qty: sum.total_item_qty,
                    item_qtys: &item_qtys,
                    cogs_snapshot: sum.total_direct_cogs,
                    pricing_input: OrderPricingInput {
                        subtotal: sum.subtotal,
                        delivery_fee,
                        tax_enabled,
                        tax_rate_pct: tax_pct,
                        service_charge_pct: svc_pct,
                    },
                },
            )
            .await?;
            let pricing = redeemed.pricing;

            let v_ids: Vec<Uuid> = req.items.iter().map(|i| i.product_variant_id).collect();
            let max_prep = max_prep_minutes_for_variants_in_tx(&mut tx, t.tenant_id, &v_ids).await?;
            let ahead = if order_type == "WALK_IN" { count_active_walkin_ahead_in_tx(&mut tx, t.tenant_id, req.outlet_id, order_id, today, &tenant_tz).await? } else { 0 };
            let qalloc = allocate_order_queue_in_tx(&mut tx, t.tenant_id, req.outlet_id, eff_pickup_date.unwrap_or(today), &order_type, max_prep, ahead).await?;
            sqlx::query(
                "UPDATE orders SET subtotal_amount=$3, discount_amount=$4, tax_amount=$5, service_charge_amount=$6, \
                 delivery_fee_amount=$7, total_amount=$8, total_direct_cogs_snapshot=$9, queue_prefix=$10, queue_no=$11, \
                 estimated_ready_at=$12, promotion_id=$13, promo_code_snapshot=$14, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id).bind(t.tenant_id).bind(pricing.subtotal_amount).bind(pricing.discount_amount)
            .bind(pricing.tax_amount).bind(pricing.service_charge_amount).bind(pricing.delivery_fee_amount)
            .bind(pricing.total_amount).bind(craftelist_core::round_scale4(sum.total_direct_cogs))
            .bind(&qalloc.prefix).bind(qalloc.queue_no).bind(qalloc.estimated_ready_at)
            .bind(redeemed.promotion_id).bind(&redeemed.promo_code_snapshot)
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
            let locked: Option<(Uuid, String, String, String, Decimal, Decimal)> = sqlx::query_as(
                "SELECT outlet_id, order_type::text, fulfillment_type::text, status::text, total_amount, paid_amount FROM orders \
             WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, order_type, fulfillment_type, cur_raw, total, paid)) = locked else {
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
                let mark_deliv = fulfillment_type == "DELIVERY" && req.mark_delivered.unwrap_or(true);
                sqlx::query(
                    "UPDATE orders \
                 SET status='COMPLETED'::order_status, deposit_liability_amount=0, \
                     delivery_status = CASE WHEN $4 THEN 'DELIVERED'::delivery_status_enum ELSE delivery_status END, \
                     total_direct_cogs_snapshot = CASE WHEN $3 > 0 THEN $3 ELSE total_direct_cogs_snapshot END, \
                     completed_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
                )
                .bind(order_id)
                .bind(t.tenant_id)
                .bind(cogs_snapshot)
                .bind(mark_deliv)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                let eff_cogs: Decimal = if cogs_snapshot > Decimal::ZERO {
                    cogs_snapshot
                } else {
                    sqlx::query_scalar("SELECT total_direct_cogs_snapshot FROM orders WHERE id=$1 AND tenant_id=$2")
                        .bind(order_id).bind(t.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?
                };
                if eff_cogs > Decimal::ZERO {
                    use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
                    let _ = post_mapped_event_journal_with_outlet_in_tx(&mut tx, t.tenant_id, Some(outlet_id), MappedEventJournalInput {
                        actor_user_id: t.user.user_id, event_type: "pos_cogs", entry_date: chrono::Utc::now().date_naive(),
                        amount: eff_cogs, description: &format!("HPP langsung pesanan {order_id}"),
                        idempotency_key: &format!("ocogs-gl-{order_id}"),
                    }).await?;
                }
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
                    let cust_phone: Option<(Option<String>,)> = sqlx::query_as(
                        "SELECT tc.phone FROM orders o \
                         LEFT JOIN tenant_customers tc ON tc.id=o.customer_id AND tc.tenant_id=o.tenant_id \
                         WHERE o.id=$1 AND o.tenant_id=$2",
                    )
                    .bind(order_id)
                    .bind(t.tenant_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                    if let Some((Some(phone),)) = cust_phone {
                        if !phone.trim().is_empty() {
                            let event_type = match target_raw.as_str() {
                                "CONFIRMED" => "PO_CONFIRMED",
                                "IN_PRODUCTION" => "PO_IN_PRODUCTION",
                                _ => "PO_READY",
                            };
                            let dedup = format!("ORDER_STATUS:{event_type}:{order_id}");
                            let _ = enqueue_with_24h_dedup_in_tx(
                                &mut tx,
                                t.tenant_id,
                                Some(order_id),
                                "WHATSAPP",
                                event_type,
                                &dedup,
                                &mask_phone(&phone),
                            )
                            .await?;
                        }
                    }
                }
            }

            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok(((detail, outlet_id), tx))
        },
    )
    .await?;

    let (mut dto, outlet_id) = dto;
    if !include_cost { dto.total_direct_cogs_snapshot = None; }
    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(outlet_id)).await;
    Ok(Json(ApiEnvelope::ok(dto, "Status pesanan diperbarui")))
}
