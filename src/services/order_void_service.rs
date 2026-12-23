use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{
    round_scale4, validate_order_transition, OrderStatus, OrderTransitionContext,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::{OrderDto, VoidOrRefundOrderRequest};
use crate::services::order_service::{
    load_order_detail_in_tx, parse_order_status, release_po_quota_in_tx, tenant_local_now_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;

type VoidLockRow = (
    Uuid,
    Option<Uuid>,
    String,
    String,
    Option<NaiveDate>,
    Decimal,
    Decimal,
    Option<DateTime<Utc>>,
);

pub struct VoidOrderParams<'a> {
    pub tenant_id: Uuid,
    pub actor_user_id: Uuid,
    pub order_id: Uuid,
    pub idem_key: &'a str,
    pub action: &'a str,
    pub reason_kind: &'a str,
    pub refund_amt: Option<Decimal>,
    pub req: &'a VoidOrRefundOrderRequest,
}

pub async fn process_void_or_refund_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: VoidOrderParams<'_>,
) -> AppResult<(OrderDto, Uuid)> {
    let (tenant_id, actor_user_id, order_id, idem_key, action, reason_kind, refund_amt, req) = (
        p.tenant_id,
        p.actor_user_id,
        p.order_id,
        p.idem_key,
        p.action,
        p.reason_kind,
        p.refund_amt,
        p.req,
    );
    // Idempotent replay check via security_audit_logs
    let replay: Option<(Uuid,)> = sqlx::query_as(
        "SELECT entity_id FROM security_audit_logs \
         WHERE tenant_id=$1 AND entity_table='orders' AND entity_id=$2 \
           AND metadata_json->>'idempotency_key' = $3 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(order_id)
    .bind(idem_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if replay.is_some() {
        let (outlet_id,): (Uuid,) =
            sqlx::query_as("SELECT outlet_id FROM orders WHERE id=$1 AND tenant_id=$2")
                .bind(order_id)
                .bind(tenant_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(map_db_err)?;
        let detail = load_order_detail_in_tx(tx, tenant_id, order_id).await?;
        return Ok((detail, outlet_id));
    }

    let ord: Option<VoidLockRow> = sqlx::query_as(
        "SELECT outlet_id, cashier_shift_id, order_type::text, status::text, \
                pickup_date, paid_amount, deposit_liability_amount, completed_at \
         FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
    )
    .bind(order_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id, shift_id, order_type, status, pickup_date, paid, dep_liab, completed_at)) =
        ord
    else {
        return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
    };

    let is_shift_open = check_shift_open_in_tx(tx, tenant_id, shift_id).await?;
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let is_same_day = if let Some(cat) = completed_at {
        let row: (NaiveDate,) = sqlx::query_as(
            "SELECT ($1::timestamptz AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta'))::date \
             FROM tenants WHERE id=$2",
        )
        .bind(cat)
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
        row.0 == local_today
    } else {
        false
    };

    if action == "DP_FORFEIT" && (order_type != "PRE_ORDER" || dep_liab <= Decimal::ZERO) {
        return Err(AppError::Conflict(
            "DP_FORFEIT hanya berlaku untuk PRE_ORDER yang memiliki titipan DP aktif".to_owned(),
        ));
    }
    if action == "REFUND" {
        let effective = refund_amt.unwrap_or(paid);
        if effective <= Decimal::ZERO || effective > paid {
            return Err(AppError::Conflict(format!(
                "Nominal refund ({effective}) wajib lebih dari 0 dan tidak melebihi paid_amount ({paid})"
            )));
        }
    }

    let cur_status = parse_order_status(&status)?;
    let target_enum = if action == "REFUND" {
        OrderStatus::Refunded
    } else {
        OrderStatus::Voided
    };
    let target_sql = if action == "REFUND" {
        "REFUNDED"
    } else {
        "VOIDED"
    };

    validate_order_transition(
        cur_status,
        target_enum,
        OrderTransitionContext {
            is_same_accounting_period_or_open_shift: is_shift_open || is_same_day,
            is_input_error_unhandled: reason_kind == "INPUT_ERROR_UNHANDLED",
            has_damaged_food_return: reason_kind == "DAMAGED_FOOD_RETURN",
        },
    )
    .map_err(|e| AppError::Conflict(e.to_string()))?;

    // Restore stock ONLY on INPUT_ERROR_UNHANDLED while shift is OPEN (never DAMAGED_FOOD_RETURN per SP-09)
    if reason_kind == "INPUT_ERROR_UNHANDLED" && is_shift_open {
        restore_order_stock_in_tx(tx, tenant_id, outlet_id, order_id, idem_key, actor_user_id)
            .await?;
    }

    if order_type == "PRE_ORDER" {
        let was_confirmed = matches!(status.as_str(), "CONFIRMED" | "IN_PRODUCTION" | "READY");
        release_po_quota_in_tx(
            tx,
            tenant_id,
            outlet_id,
            pickup_date,
            order_id,
            was_confirmed,
        )
        .await?;
    }

    if action == "REFUND" || action == "DP_FORFEIT" {
        let amt = refund_amt.unwrap_or(if action == "DP_FORFEIT" {
            dep_liab
        } else {
            paid
        });
        record_void_payment_in_tx(tx, tenant_id, order_id, idem_key, action, amt).await?;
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
    .bind(tenant_id)
    .bind(target_sql)
    .bind(reason_kind)
    .bind(&clean_reason)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,$4,'orders',$5,'ALLOW'::audit_result,$6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(format!("ORDER_{action}"))
    .bind(order_id)
    .bind(serde_json::json!({
        "idempotency_key": idem_key,
        "void_reason_kind": reason_kind,
        "refund_amount": refund_amt.map(|d| d.to_string()),
        "reason": clean_reason
    }))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let detail = load_order_detail_in_tx(tx, tenant_id, order_id).await?;
    Ok((detail, outlet_id))
}

async fn check_shift_open_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    shift_id: Option<Uuid>,
) -> AppResult<bool> {
    let Some(sid) = shift_id else {
        return Ok(false);
    };
    let s: Option<(String,)> =
        sqlx::query_as("SELECT status::text FROM cashier_shifts WHERE id=$1 AND tenant_id=$2")
            .bind(sid)
            .bind(tenant_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_db_err)?;
    Ok(s.map(|x| x.0 == "OPEN").unwrap_or(false))
}

async fn restore_order_stock_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    order_id: Uuid,
    idem_key: &str,
    user_id: Uuid,
) -> AppResult<()> {
    type MoveRow = (Uuid, Uuid, Decimal, Decimal);
    let consumed: Vec<MoveRow> = sqlx::query_as(
        "SELECT inventory_lot_id, inventory_item_id, -qty_delta, -value_delta \
         FROM stock_movements \
         WHERE tenant_id=$1 AND ref_table='orders' AND ref_id=$2 \
           AND movement_type IN ('SALE_CONSUME','MODIFIER_CONSUME')",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, (lot_id, item_id, qty_restore, val_restore)) in consumed.into_iter().enumerate() {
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
        .bind(tenant_id)
        .bind(qty_restore)
        .bind(val_restore)
        .execute(&mut **tx)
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
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(lot_id)
        .bind(item_id)
        .bind(qty_restore)
        .bind(val_restore)
        .bind(order_id)
        .bind(format!("{idem_key}:restore:{idx}"))
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

async fn record_void_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
    idem_key: &str,
    action: &str,
    amt: Decimal,
) -> AppResult<()> {
    if amt <= Decimal::ZERO {
        return Ok(());
    }
    let pm: Option<(Uuid,)> = sqlx::query_as(
        "SELECT payment_method_id FROM order_payments \
         WHERE tenant_id=$1 AND order_id=$2 ORDER BY paid_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((pm_id,)) = pm {
        let pkind = if action == "DP_FORFEIT" {
            "DP_FORFEIT"
        } else {
            "REFUND"
        };
        sqlx::query(
            "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, \
                 verification_status, amount, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,$5::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                     $6,$7,NOW())",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(order_id)
        .bind(pm_id)
        .bind(pkind)
        .bind(round_scale4(amt))
        .bind(format!("{idem_key}:pay"))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}
