use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use chrono::NaiveDate;
use craftelist_core::{
    round_scale4, validate_order_transition, OrderStatus, OrderTransitionContext,
};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{OrderDto, VoidOrRefundOrderRequest};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::order_service::{
    load_order_detail_in_tx, parse_order_status, release_po_quota_in_tx,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_opt_dec};
use crate::AppState;

/// Void, Refund, or DP Forfeit enforcing `SP-09` (no auto-restock for damaged food return)
/// and `OrderTransitionContext` (`COMPLETED -> VOIDED` requires OPEN shift).
pub async fn void_or_refund_order(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<VoidOrRefundOrderRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let action = req.action.trim().to_ascii_uppercase();
    if !matches!(action.as_str(), "VOID" | "REFUND" | "DP_FORFEIT") {
        return Err(AppError::validation(
            "action",
            "action wajib VOID, REFUND, atau DP_FORFEIT",
        ));
    }
    let reason_kind = req.void_reason_kind.trim().to_ascii_uppercase();
    if !matches!(
        reason_kind.as_str(),
        "INPUT_ERROR_UNHANDLED" | "DAMAGED_FOOD_RETURN" | "CUSTOMER_CANCEL_PO"
    ) {
        return Err(AppError::validation(
            "void_reason_kind",
            "void_reason_kind tidak valid",
        ));
    }
    let refund_amt = parse_opt_dec("refund_amount", req.refund_amount.as_deref())?;

    let (dto, outlet_id) = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        type LockRow = (
            Uuid,
            Option<Uuid>,
            String,
            String,
            Option<NaiveDate>,
            Decimal,
            Decimal,
        );
        let ord: Option<LockRow> = sqlx::query_as(
            "SELECT outlet_id, cashier_shift_id, order_type::text, status::text, \
                    pickup_date, paid_amount, deposit_liability_amount \
             FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(order_id)
        .bind(t.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((outlet_id, shift_id, order_type, status, pickup_date, paid, dep_liab)) = ord
        else {
            return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
        };

        let is_shift_open = if let Some(sid) = shift_id {
            let s: Option<(String,)> =
                sqlx::query_as("SELECT status::text FROM cashier_shifts WHERE id=$1 AND tenant_id=$2")
                    .bind(sid)
                    .bind(t.tenant_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
            s.map(|x| x.0 == "OPEN").unwrap_or(false)
        } else {
            false
        };

        let cur_status = parse_order_status(&status)?;
        let target_enum = if action == "REFUND" {
            OrderStatus::Refunded
        } else {
            OrderStatus::Voided
        };
        let target_sql = if action == "REFUND" { "REFUNDED" } else { "VOIDED" };

        validate_order_transition(
            cur_status,
            target_enum,
            OrderTransitionContext {
                is_same_accounting_period_or_open_shift: is_shift_open,
                has_damaged_food_return: reason_kind == "DAMAGED_FOOD_RETURN",
            },
        )
        .map_err(|e| AppError::Conflict(e.to_string()))?;

        // Restore stock ONLY on INPUT_ERROR_UNHANDLED while shift is OPEN (never DAMAGED_FOOD_RETURN per SP-09)
        if reason_kind == "INPUT_ERROR_UNHANDLED" && is_shift_open {
            type MoveRow = (Uuid, Uuid, Decimal, Decimal);
            let consumed: Vec<MoveRow> = sqlx::query_as(
                "SELECT inventory_lot_id, inventory_item_id, -qty_delta, -value_delta \
                 FROM stock_movements \
                 WHERE tenant_id=$1 AND ref_table='orders' AND ref_id=$2 \
                   AND movement_type IN ('SALE_CONSUME','MODIFIER_CONSUME')",
            )
            .bind(t.tenant_id)
            .bind(order_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (idx, (lot_id, item_id, qty_restore, val_restore)) in
                consumed.into_iter().enumerate()
            {
                if qty_restore <= Decimal::ZERO {
                    continue;
                }
                sqlx::query(
                    "UPDATE inventory_lots \
                     SET qty_remaining = qty_remaining + $3, \
                         remaining_value = remaining_value + $4, updated_at=NOW() \
                     WHERE id=$1 AND tenant_id=$2",
                )
                .bind(lot_id)
                .bind(t.tenant_id)
                .bind(qty_restore)
                .bind(val_restore)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;

                sqlx::query(
                    "INSERT INTO stock_movements \
                        (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                         movement_type, qty_delta, value_delta, ref_table, ref_id, \
                         idempotency_key, created_by_user_id) \
                     VALUES ($1,$2,$3,$4,$5,'VOID_RESTORE'::stock_movement_type,$6,$7,\
                             'orders',$8,$9,$10)",
                )
                .bind(Uuid::now_v7())
                .bind(t.tenant_id)
                .bind(outlet_id)
                .bind(lot_id)
                .bind(item_id)
                .bind(qty_restore)
                .bind(val_restore)
                .bind(order_id)
                .bind(format!("{idem_key}:restore:{idx}"))
                .bind(t.user.user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }
        }

        if order_type == "PRE_ORDER" {
            let was_confirmed = matches!(status.as_str(), "CONFIRMED" | "IN_PRODUCTION" | "READY");
            release_po_quota_in_tx(&mut tx, t.tenant_id, outlet_id, pickup_date, order_id, was_confirmed)
                .await?;
        }

        if action == "REFUND" || action == "DP_FORFEIT" {
            let amt = refund_amt.unwrap_or(if action == "DP_FORFEIT" { dep_liab } else { paid });
            if amt > Decimal::ZERO {
                let pm: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT payment_method_id FROM order_payments \
                     WHERE tenant_id=$1 AND order_id=$2 ORDER BY paid_at DESC LIMIT 1",
                )
                .bind(t.tenant_id)
                .bind(order_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if let Some((pm_id,)) = pm {
                    let pkind = if action == "DP_FORFEIT" { "DP_FORFEIT" } else { "REFUND" };
                    sqlx::query(
                        "INSERT INTO order_payments \
                            (id, tenant_id, order_id, payment_method_id, payment_kind, \
                             verification_status, amount, idempotency_key, paid_at) \
                         VALUES ($1,$2,$3,$4,$5::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                                 $6,$7,NOW())",
                    )
                    .bind(Uuid::now_v7())
                    .bind(t.tenant_id)
                    .bind(order_id)
                    .bind(pm_id)
                    .bind(pkind)
                    .bind(round_scale4(amt))
                    .bind(format!("{idem_key}:pay"))
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                }
            }
        }

        let clean_reason = ammonia::clean(req.reason.trim());
        sqlx::query(
            "UPDATE orders \
             SET status=$3::order_status, void_reason_kind=$4::order_void_reason_kind, \
                 deposit_liability_amount=0, notes=COALESCE(notes || ' | ', '') || $5, \
                 voided_at=CASE WHEN $3='VOIDED' THEN NOW() ELSE voided_at END, \
                 refunded_at=CASE WHEN $3='REFUNDED' THEN NOW() ELSE refunded_at END, \
                 updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_id)
        .bind(t.tenant_id)
        .bind(target_sql)
        .bind(&reason_kind)
        .bind(&clean_reason)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
        Ok(((detail, outlet_id), tx))
    })
    .await?;

    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(outlet_id)).await;
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Aksi void/refund/DP hangus berhasil diproses",
    )))
}
