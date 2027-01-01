use chrono::Utc;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::OrderDto;
use crate::services::order_payment_service::lock_order_for_payment;
use crate::services::order_service::{
    confirm_po_quota_in_tx, load_order_detail_in_tx, release_po_quota_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;

/// Verifies or rejects a `PENDING_MANUAL` payment without regressing `READY`/`IN_PRODUCTION`
/// orders or double-confirming PO quotas (`SP-11`).
pub async fn verify_manual_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    order_id: Uuid,
    payment_id: Uuid,
    decision: &str,
    notes: Option<&str>,
) -> AppResult<OrderDto> {
    let (outlet_id, order_type, status, pickup_date, expires_at, _total, paid, deposit_liab) =
        lock_order_for_payment(tx, tenant_id, order_id).await?;
    if !matches!(
        status.as_str(),
        "AWAITING_VERIFICATION" | "CONFIRMED" | "IN_PRODUCTION" | "READY"
    ) {
        return Err(AppError::Conflict(
            "Status pesanan saat ini tidak mendukung verifikasi pembayaran manual".to_owned(),
        ));
    }

    let pay: Option<(Decimal, String)> = sqlx::query_as(
        "SELECT amount, verification_status::text \
         FROM order_payments WHERE id=$1 AND order_id=$2 AND tenant_id=$3 FOR UPDATE",
    )
    .bind(payment_id)
    .bind(order_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((pay_amount, ver_status)) = pay else {
        return Err(AppError::NotFound("Pembayaran tidak ditemukan".to_owned()));
    };
    if ver_status != "PENDING_MANUAL" {
        return Err(AppError::Conflict(
            "Pembayaran sudah diverifikasi sebelumnya".to_owned(),
        ));
    }

    let clean_note = notes
        .map(|s| ammonia::clean(s.trim()))
        .filter(|s| !s.is_empty());
    let ttl_expired_at_approval = expires_at.map(|e| e < Utc::now()).unwrap_or(false);

    if decision == "APPROVE" {
        sqlx::query(
            "UPDATE order_payments SET verification_status='VERIFIED'::payment_verification_status \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(payment_id)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let new_paid = round_scale4(paid + pay_amount);
        let new_dep = if order_type == "PRE_ORDER" {
            round_scale4(deposit_liab + pay_amount)
        } else {
            deposit_liab
        };
        let is_initial_verify = status == "AWAITING_VERIFICATION";
        let next_status = if is_initial_verify {
            "CONFIRMED"
        } else {
            status.as_str()
        };

        sqlx::query(
            "UPDATE orders \
             SET status=$3::order_status, paid_amount=$4, deposit_liability_amount=$5, \
                 notes=CASE WHEN $6::text IS NULL THEN notes ELSE COALESCE(notes || ' | ', '') || $6 END, \
                 updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_id)
        .bind(tenant_id)
        .bind(next_status)
        .bind(new_paid)
        .bind(new_dep)
        .bind(&clean_note)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if order_type == "PRE_ORDER" && is_initial_verify {
            confirm_po_quota_in_tx(tx, tenant_id, outlet_id, pickup_date, order_id).await?;
        }

        let pay_meta: Option<(Option<String>, Option<chrono::DateTime<Utc>>)> = sqlx::query_as(
            "SELECT pm.channel_type::text, op.paid_at \
             FROM order_payments op \
             LEFT JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
             WHERE op.id = $1 AND op.tenant_id = $2",
        )
        .bind(payment_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if let Some((channel_opt, paid_at_opt)) = pay_meta {
            use crate::services::gl_journal_service::{
                post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput,
            };
            let is_gw = channel_opt
                .as_deref()
                .map(craftelist_core::is_online_gateway_channel)
                .unwrap_or(false);
            let evt = if is_gw {
                "gateway_clearing_sale"
            } else {
                "pos_sale"
            };
            let entry_date = paid_at_opt.unwrap_or_else(Utc::now).date_naive();
            let _ = post_mapped_event_journal_with_outlet_in_tx(
                tx,
                tenant_id,
                Some(outlet_id),
                MappedEventJournalInput {
                    actor_user_id,
                    event_type: evt,
                    entry_date,
                    amount: pay_amount,
                    description: &format!("Verifikasi pembayaran manual order {order_id}"),
                    idempotency_key: &format!("opay-gl-{payment_id}"),
                },
            )
            .await?;
        }
    } else {
        sqlx::query(
            "UPDATE order_payments SET verification_status='REJECTED'::payment_verification_status \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(payment_id)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if status == "AWAITING_VERIFICATION" {
            let ttl_passed = expires_at.map(|e| e < Utc::now()).unwrap_or(false);
            let next_status = if ttl_passed {
                "EXPIRED"
            } else {
                "PENDING_PAYMENT"
            };
            sqlx::query(
                "UPDATE orders \
                 SET status=$3::order_status, \
                     notes=CASE WHEN $4::text IS NULL THEN notes ELSE COALESCE(notes || ' | ', '') || $4 END, \
                     updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(tenant_id)
            .bind(next_status)
            .bind(&clean_note)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            if ttl_passed && order_type == "PRE_ORDER" {
                release_po_quota_in_tx(tx, tenant_id, outlet_id, pickup_date, order_id, false)
                    .await?;
            }
        }
    }

    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,$4,'order_payments',$5,'ALLOW'::audit_result,$6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(if decision == "APPROVE" {
        "ORDER_PAYMENT_APPROVE"
    } else {
        "ORDER_PAYMENT_REJECT"
    })
    .bind(payment_id)
    .bind(serde_json::json!({
        "order_id": order_id,
        "notes": clean_note,
        "ttl_expired_at_approval": ttl_expired_at_approval
    }))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_order_detail_in_tx(tx, tenant_id, order_id).await
}
