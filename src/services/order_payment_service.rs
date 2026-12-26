use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::{AddOrderPaymentRequest, OrderDto, OrderPaymentDto};
use crate::services::order_lines_service::fulfill_preorder_fefo_in_tx;
use crate::services::order_service::{
    confirm_po_quota_in_tx, load_order_detail_in_tx, release_po_quota_in_tx, tenant_local_now_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;

type OrderPayLock = (
    Uuid,
    String,
    String,
    Option<NaiveDate>,
    Option<DateTime<Utc>>,
    Decimal,
    Decimal,
    Decimal,
);

pub async fn find_existing_payment_by_idem(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    idem_key: &str,
) -> AppResult<Option<OrderPaymentDto>> {
    type Row = (
        Uuid,
        Uuid,
        String,
        String,
        Decimal,
        Option<Uuid>,
        DateTime<Utc>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, payment_method_id, payment_kind::text, verification_status::text, \
                amount, proof_asset_id, paid_at \
         FROM order_payments WHERE tenant_id=$1 AND idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(idem_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(row.map(|p| OrderPaymentDto {
        id: p.0,
        payment_method_id: p.1,
        payment_kind: p.2,
        verification_status: p.3,
        amount: round_scale4(p.4).to_string(),
        proof_asset_id: p.5,
        paid_at: p.6,
    }))
}

async fn lock_order_for_payment(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
) -> AppResult<OrderPayLock> {
    let locked: Option<OrderPayLock> = sqlx::query_as(
        "SELECT outlet_id, order_type::text, status::text, pickup_date, \
                reservation_expires_at, total_amount, paid_amount, deposit_liability_amount \
         FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
    )
    .bind(order_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    locked.ok_or_else(|| AppError::NotFound("Pesanan tidak ditemukan".to_owned()))
}

fn ensure_payable_amount(
    status: &str,
    total: Decimal,
    paid: Decimal,
    amount: Decimal,
) -> AppResult<()> {
    if matches!(status, "COMPLETED" | "VOIDED" | "REFUNDED" | "EXPIRED") {
        return Err(AppError::Conflict(
            "Tidak dapat mencatat pembayaran pada pesanan yang sudah selesai/dibatalkan/kedaluwarsa"
                .to_owned(),
        ));
    }
    let balance = round_scale4((total - paid).max(Decimal::ZERO));
    if amount > balance {
        return Err(AppError::Conflict(format!(
            "Nominal pembayaran ({amount}) melebihi sisa tagihan ({balance})"
        )));
    }
    Ok(())
}

pub struct RecordPaymentParams<'a> {
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub order_id: Uuid,
    pub idem_key: &'a str,
    pub req: &'a AddOrderPaymentRequest,
    pub amount: Decimal,
    pub force_auto_verified: bool,
}

/// Inserts a payment inside an active transaction, enforcing idempotent replay,
/// balance caps, `PRE_ORDER` deposit liability, and non-regressing status transitions.
pub async fn record_order_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: RecordPaymentParams<'_>,
) -> AppResult<(OrderPaymentDto, Uuid)> {
    let (tenant_id, user_id, order_id, idem_key, req, amount, force_auto_verified) = (
        p.tenant_id,
        p.user_id,
        p.order_id,
        p.idem_key,
        p.req,
        p.amount,
        p.force_auto_verified,
    );
    if let Some(existing) = find_existing_payment_by_idem(tx, tenant_id, idem_key).await? {
        let (outlet_id,): (Uuid,) =
            sqlx::query_as("SELECT outlet_id FROM orders WHERE id=$1 AND tenant_id=$2")
                .bind(order_id)
                .bind(tenant_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(map_db_err)?;
        return Ok((existing, outlet_id));
    }

    let (outlet_id, order_type, status, pickup_date, _exp, total, paid, deposit_liab) =
        lock_order_for_payment(tx, tenant_id, order_id).await?;
    ensure_payable_amount(&status, total, paid, amount)?;

    let pm: Option<(bool,)> = sqlx::query_as(
        "SELECT requires_manual_verification FROM payment_methods \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(req.payment_method_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((pm_requires_manual,)) = pm else {
        return Err(AppError::NotFound(
            "Metode pembayaran tidak ditemukan".to_owned(),
        ));
    };

    let requires_manual = if force_auto_verified {
        false
    } else {
        pm_requires_manual
    };
    let verification_status = if requires_manual {
        "PENDING_MANUAL"
    } else {
        "AUTO_VERIFIED"
    };
    let pay_id = Uuid::now_v7();
    let paid_at = Utc::now();
    let kind = req.payment_kind.trim().to_ascii_uppercase();

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, \
             verification_status, amount, proof_asset_id, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,$5::order_payment_kind,$6::payment_verification_status,\
                 $7,$8,$9,$10)",
    )
    .bind(pay_id)
    .bind(tenant_id)
    .bind(order_id)
    .bind(req.payment_method_id)
    .bind(&kind)
    .bind(verification_status)
    .bind(amount)
    .bind(req.proof_asset_id)
    .bind(idem_key)
    .bind(paid_at)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    if requires_manual {
        // Only move to AWAITING_VERIFICATION from PENDING_PAYMENT; never regress READY/IN_PRODUCTION.
        if status == "PENDING_PAYMENT" {
            sqlx::query(
                "UPDATE orders SET status='AWAITING_VERIFICATION'::order_status, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(tenant_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    } else {
        apply_verified_payment_in_tx(
            tx,
            tenant_id,
            user_id,
            order_id,
            outlet_id,
            &order_type,
            &status,
            pickup_date,
            total,
            paid,
            deposit_liab,
            amount,
        )
        .await?;
    }

    Ok((
        OrderPaymentDto {
            id: pay_id,
            payment_method_id: req.payment_method_id,
            payment_kind: kind,
            verification_status: verification_status.to_owned(),
            amount: amount.to_string(),
            proof_asset_id: req.proof_asset_id,
            paid_at,
        },
        outlet_id,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn apply_verified_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    order_id: Uuid,
    outlet_id: Uuid,
    order_type: &str,
    status: &str,
    pickup_date: Option<NaiveDate>,
    total: Decimal,
    paid: Decimal,
    deposit_liab: Decimal,
    amount: Decimal,
) -> AppResult<()> {
    let new_paid = round_scale4(paid + amount);
    // All PRE_ORDER prepayments (DP or FULL before handover) stay in deposit_liability_amount.
    let new_deposit = if order_type == "PRE_ORDER" {
        round_scale4(deposit_liab + amount)
    } else {
        deposit_liab
    };
    let next_status = if order_type == "WALK_IN" && new_paid >= total {
        let (max_prep,): (i32,) = sqlx::query_as(
            "SELECT COALESCE(MAX(pv.prep_time_minutes), 0) FROM order_items oi \
             JOIN product_variants pv ON pv.id=oi.product_variant_id AND pv.tenant_id=oi.tenant_id \
             WHERE oi.tenant_id=$1 AND oi.order_id=$2",
        )
        .bind(tenant_id).bind(order_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        if max_prep > 0 { "IN_PRODUCTION" } else { "READY" }
    } else if order_type == "PRE_ORDER" && status == "PENDING_PAYMENT" {
        "CONFIRMED"
    } else {
        status
    };

    if next_status == "COMPLETED" {
        if order_type == "PRE_ORDER" {
            let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
            let cogs = fulfill_preorder_fefo_in_tx(
                tx,
                tenant_id,
                outlet_id,
                order_id,
                user_id,
                local_today,
            )
            .await?;
            sqlx::query(
                "UPDATE orders \
                 SET paid_amount=$3, deposit_liability_amount=0, \
                     total_direct_cogs_snapshot = CASE WHEN total_direct_cogs_snapshot = 0 THEN $4 ELSE total_direct_cogs_snapshot END, \
                     status='COMPLETED'::order_status, completed_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(tenant_id)
            .bind(new_paid)
            .bind(cogs)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        } else {
            sqlx::query(
                "UPDATE orders \
                 SET paid_amount=$3, deposit_liability_amount=0, \
                     status='COMPLETED'::order_status, completed_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(tenant_id)
            .bind(new_paid)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    } else {
        sqlx::query(
            "UPDATE orders \
             SET paid_amount=$3, deposit_liability_amount=$4, \
                 status=$5::order_status, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_id)
        .bind(tenant_id)
        .bind(new_paid)
        .bind(new_deposit)
        .bind(next_status)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    if order_type == "PRE_ORDER"
        && matches!(status, "PENDING_PAYMENT" | "AWAITING_VERIFICATION")
        && next_status == "CONFIRMED"
    {
        confirm_po_quota_in_tx(tx, tenant_id, outlet_id, pickup_date, order_id).await?;
    }
    Ok(())
}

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
    .bind(serde_json::json!({ "order_id": order_id, "notes": clean_note }))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_order_detail_in_tx(tx, tenant_id, order_id).await
}
