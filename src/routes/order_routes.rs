use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{Duration, NaiveTime, Utc};
use craftelist_core::{
    round_scale4, validate_order_transition, OrderStatus, OrderTransitionContext,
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
use crate::services::order_lines_service::{insert_order_items_in_tx, LineInsertCtx};
use crate::services::order_service::{
    generate_order_no, load_order_detail_in_tx, map_order_header, parse_order_status,
    OrderHeaderRow,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

const ALLOWED_CHANNELS: &[&str] = &[
    "WEB_POS",
    "DESKTOP_POS",
    "MOBILE_POS",
    "STOREFRONT_WEB",
    "CUSTOMER_APP",
];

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
                "SELECT id, order_no, outlet_id, cashier_shift_id, channel::text AS channel, \
                    order_type::text AS order_type, fulfillment_type::text AS fulfillment_type, \
                    status::text AS status, pickup_date, reservation_expires_at, \
                    subtotal_amount, tax_amount, service_charge_amount, total_amount, paid_amount, \
                    deposit_liability_amount, total_direct_cogs_snapshot, \
                    void_reason_kind::text AS void_reason_kind, offline_stock_conflict, notes, \
                    completed_at, created_at \
             FROM orders \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::text IS NULL OR status::text=$3) \
               AND ($4::text IS NULL OR order_type::text=$4) \
               AND ($5::date IS NULL OR pickup_date=$5) \
             ORDER BY created_at DESC \
             LIMIT $6 OFFSET $7",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(&status)
            .bind(&order_type)
            .bind(pickup_date)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok(((list, total.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_order_header).collect(),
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
    let dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;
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
    if order_type == "PRE_ORDER" && req.pickup_date.is_none() {
        return Err(AppError::validation(
            "pickup_date",
            "pickup_date wajib diisi untuk PRE_ORDER",
        ));
    }

    let order_id = req.client_order_id.unwrap_or_else(Uuid::now_v7);
    let clean_notes = req.notes.as_deref().map(|s| ammonia::clean(s.trim()));
    let clean_addr = req
        .delivery_address
        .as_deref()
        .map(|s| ammonia::clean(s.trim()));

    let dto = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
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
        let Some((_, default_quota, cutoff_time, ttl_minutes)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };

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

        let (tax_enabled, tax_pct, svc_pct): (bool, Decimal, Decimal) = sqlx::query_as(
            "SELECT tax_enabled, tax_rate_pct, service_charge_pct FROM tenants WHERE id=$1",
        )
        .bind(t.tenant_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let today = Utc::now().date_naive();
        if order_type == "PRE_ORDER" {
            if let Some(pd) = req.pickup_date {
                if pd < today {
                    return Err(AppError::validation(
                        "pickup_date",
                        "Tanggal ambil PO tidak boleh di masa lalu",
                    ));
                }
                if pd == today {
                    if let Some(cutoff) = cutoff_time {
                        if Utc::now().time() > cutoff {
                            return Err(AppError::Conflict(
                                "Slot Pre-Order hari ini sudah melewati jam cut-off (SP-11)"
                                    .to_owned(),
                            ));
                        }
                    }
                }
            }
        }

        let order_no = generate_order_no(
            if order_type == "PRE_ORDER" {
                "PO"
            } else {
                "POS"
            },
            order_id,
        );
        let reservation_expires_at = if order_type == "PRE_ORDER" {
            Some(Utc::now() + Duration::minutes(i64::from(ttl_minutes)))
        } else {
            None
        };

        sqlx::query(
            "INSERT INTO orders \
                (id, tenant_id, outlet_id, cashier_shift_id, customer_id, delivery_address, \
                 notes, order_no, channel, order_type, fulfillment_type, status, pickup_date, \
                 reservation_expires_at, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::order_channel,$10::order_type,\
                     $11::order_fulfillment_type,'PENDING_PAYMENT'::order_status,$12,$13,$14)",
        )
        .bind(order_id)
        .bind(t.tenant_id)
        .bind(req.outlet_id)
        .bind(resolved_shift_id)
        .bind(req.customer_id)
        .bind(&clean_addr)
        .bind(&clean_notes)
        .bind(&order_no)
        .bind(&channel)
        .bind(&order_type)
        .bind(&fulfillment)
        .bind(req.pickup_date)
        .bind(reservation_expires_at)
        .bind(&idem_key)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let sum = insert_order_items_in_tx(
            &mut tx,
            LineInsertCtx {
                tenant_id: t.tenant_id,
                outlet_id: req.outlet_id,
                user_id: t.user.user_id,
                order_id,
                order_type: &order_type,
                idem_key: &idem_key,
                today,
            },
            &req.items,
        )
        .await?;

        if order_type == "PRE_ORDER" {
            let pd = req
                .pickup_date
                .ok_or_else(|| AppError::validation("pickup_date", "Wajib diisi"))?;
            sqlx::query(
                "INSERT INTO po_daily_quotas \
                    (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed) \
                 VALUES ($1,$2,$3,$4,$5,0,0) \
                 ON CONFLICT (tenant_id, outlet_id, target_date) DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(t.tenant_id)
            .bind(req.outlet_id)
            .bind(pd)
            .bind(default_quota)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let (qid, qlimit, qres, qconf): (Uuid, i32, i32, i32) = sqlx::query_as(
                "SELECT id, quota_limit, quota_reserved, quota_confirmed \
                 FROM po_daily_quotas \
                 WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
            )
            .bind(t.tenant_id)
            .bind(req.outlet_id)
            .bind(pd)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if qlimit > 0 && qres + qconf + sum.total_quota_weight > qlimit {
                return Err(AppError::Conflict(format!(
                    "Kuota harian PO penuh untuk tanggal {pd} (sisa {}, dibutuhkan {})",
                    (qlimit - qres - qconf).max(0),
                    sum.total_quota_weight
                )));
            }
            sqlx::query(
                "UPDATE po_daily_quotas SET quota_reserved = quota_reserved + $3, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(qid)
            .bind(t.tenant_id)
            .bind(sum.total_quota_weight)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        }

        let tax_amount = if tax_enabled {
            round_scale4(sum.subtotal * tax_pct / Decimal::from(100))
        } else {
            Decimal::ZERO
        };
        let svc_amount = round_scale4(sum.subtotal * svc_pct / Decimal::from(100));
        let total_amount = round_scale4(sum.subtotal + tax_amount + svc_amount);

        sqlx::query(
            "UPDATE orders \
             SET subtotal_amount=$3, tax_amount=$4, service_charge_amount=$5, \
                 total_amount=$6, total_direct_cogs_snapshot=$7, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_id)
        .bind(t.tenant_id)
        .bind(sum.subtotal)
        .bind(tax_amount)
        .bind(svc_amount)
        .bind(total_amount)
        .bind(round_scale4(sum.total_direct_cogs))
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
        Ok((detail, tx))
    })
    .await?;

    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(req.outlet_id)).await;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Pesanan dibuat")),
    ))
}

pub async fn transition_order_status(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    Json(req): Json<TransitionOrderStatusRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let target_raw = req.target_status.trim().to_ascii_uppercase();
    let target_enum = parse_order_status(&target_raw)?;

    let dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let locked: Option<(String, Decimal, Decimal)> = sqlx::query_as(
                "SELECT status::text, total_amount, paid_amount FROM orders \
             WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((cur_raw, total, paid)) = locked else {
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
                sqlx::query(
                    "UPDATE orders \
                 SET status='COMPLETED'::order_status, deposit_liability_amount=0, \
                     completed_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
                )
                .bind(order_id)
                .bind(t.tenant_id)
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
            }

            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(dto, "Status pesanan diperbarui")))
}
