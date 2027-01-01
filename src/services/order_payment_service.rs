use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::{AddOrderPaymentRequest, OrderPaymentDto};
pub use crate::services::order_payment_verify_service::verify_manual_payment_in_tx;
use crate::services::order_lines_service::fulfill_preorder_fefo_in_tx;
use crate::services::order_payment_guards::{
    ensure_payment_method_allowed, resolve_counter_confirmation, resolve_open_shift_in_tx,
    should_auto_complete_walk_in, validate_payment_kind_for_order,
};
use crate::services::order_service::{confirm_po_quota_in_tx, tenant_local_now_in_tx};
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
        Option<Uuid>,
        Option<Uuid>,
        String,
        String,
        Decimal,
        Option<Uuid>,
        DateTime<Utc>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, payment_method_id, cashier_shift_id, confirmed_by_user_id, \
                payment_kind::text, verification_status::text, \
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
        cashier_shift_id: p.2,
        confirmed_by_user_id: p.3,
        payment_kind: p.4,
        verification_status: p.5,
        amount: round_scale4(p.6).to_string(),
        proof_asset_id: p.7,
        paid_at: p.8,
    }))
}

pub(crate) async fn lock_order_for_payment(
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
    pub role: &'a str,
    pub order_id: Uuid,
    pub idem_key: &'a str,
    pub req: &'a AddOrderPaymentRequest,
    pub amount: Decimal,
    pub force_auto_verified: bool,
    pub provider_ref: Option<&'a str>,
    pub gateway_channel_code: Option<&'a str>,
    pub gateway_fee_amount: Decimal,
}

/// Inserts a payment inside an active transaction, enforcing idempotent replay,
/// active/non-gateway PM checks (`P0-1`), `order_type x payment_kind` (`P0-2`),
/// counter QRIS confirmation audit (`P0-4`), shift attribution (`P0-9`),
/// `PRE_ORDER` deposit liability, and non-regressing status transitions.
pub async fn record_order_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: RecordPaymentParams<'_>,
) -> AppResult<(OrderPaymentDto, Uuid)> {
    let (tenant_id, user_id, role, order_id, idem_key, req, amount, force_auto_verified) = (
        p.tenant_id,
        p.user_id,
        p.role,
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
    let kind = req.payment_kind.trim().to_ascii_uppercase();
    validate_payment_kind_for_order(&order_type, &kind, total, paid, amount)?;

    let (channel_type, pm_requires_manual) =
        ensure_payment_method_allowed(tx, tenant_id, req.payment_method_id, force_auto_verified)
            .await?;
    let (requires_manual, confirmed_by_user_id) = resolve_counter_confirmation(
        &channel_type,
        pm_requires_manual,
        force_auto_verified,
        req.counter_confirmed.unwrap_or(false),
        role,
        user_id,
    )?;
    let cashier_shift_id = if force_auto_verified {
        None
    } else {
        resolve_open_shift_in_tx(
            tx,
            tenant_id,
            outlet_id,
            user_id,
            role,
            req.cashier_shift_id,
            false,
        )
        .await?
    };

    let verification_status = if requires_manual {
        "PENDING_MANUAL"
    } else {
        "AUTO_VERIFIED"
    };
    let pay_id = Uuid::now_v7();
    let paid_at = Utc::now();

    let clean_prov_ref = p.provider_ref.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(120).collect::<String>());
    let clean_gw_ch = p.gateway_channel_code.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty()).map(|s| s.chars().take(40).collect::<String>());
    let gw_fee = round_scale4(p.gateway_fee_amount.max(Decimal::ZERO));

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, cashier_shift_id, \
             confirmed_by_user_id, payment_kind, verification_status, amount, \
             proof_asset_id, provider_ref, gateway_channel_code, gateway_fee_amount, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7::order_payment_kind,$8::payment_verification_status,\
                 $9,$10,$11,$12,$13,$14,$15)",
    )
    .bind(pay_id)
    .bind(tenant_id)
    .bind(order_id)
    .bind(req.payment_method_id)
    .bind(cashier_shift_id)
    .bind(confirmed_by_user_id)
    .bind(&kind)
    .bind(verification_status)
    .bind(amount)
    .bind(req.proof_asset_id)
    .bind(&clean_prov_ref)
    .bind(&clean_gw_ch)
    .bind(gw_fee)
    .bind(idem_key)
    .bind(paid_at)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    if confirmed_by_user_id.is_some() {
        sqlx::query(
            "INSERT INTO security_audit_logs \
                (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
             VALUES ($1,$2,$3,'ORDER_PAYMENT_COUNTER_CONFIRM','order_payments',$4,'ALLOW'::audit_result,$5)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(user_id)
        .bind(pay_id)
        .bind(serde_json::json!({
            "order_id": order_id,
            "channel_type": channel_type,
            "amount": amount.to_string(),
            "cashier_shift_id": cashier_shift_id
        }))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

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
        {
            use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
            let evt = if craftelist_core::is_online_gateway_channel(&channel_type) {
                "gateway_clearing_sale"
            } else {
                "pos_sale"
            };
            let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(outlet_id), MappedEventJournalInput {
                actor_user_id: user_id, event_type: evt, entry_date: paid_at.date_naive(),
                amount, description: &format!("Penerimaan pembayaran order {order_id}"),
                idempotency_key: &format!("opay-gl-{pay_id}"),
            }).await?;
        }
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
            req.complete_if_paid.unwrap_or(false),
        )
        .await?;
    }

    Ok((
        OrderPaymentDto {
            id: pay_id,
            payment_method_id: req.payment_method_id,
            cashier_shift_id,
            confirmed_by_user_id,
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
    complete_if_paid: bool,
) -> AppResult<()> {
    let new_paid = round_scale4(paid + amount);
    // All PRE_ORDER prepayments (DP or FULL before handover) stay in deposit_liability_amount.
    let new_deposit = if order_type == "PRE_ORDER" {
        round_scale4(deposit_liab + amount)
    } else {
        deposit_liab
    };
    let next_status = if complete_if_paid && new_paid >= total && status == "READY" {
        "COMPLETED"
    } else if order_type == "WALK_IN" && new_paid >= total {
        let (max_prep,): (i32,) = sqlx::query_as(
            "SELECT COALESCE(MAX(pv.prep_time_minutes), 0) FROM order_items oi \
             JOIN product_variants pv ON pv.id=oi.product_variant_id AND pv.tenant_id=oi.tenant_id \
             WHERE oi.tenant_id=$1 AND oi.order_id=$2",
        )
        .bind(tenant_id).bind(order_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        if max_prep > 0 {
            "IN_PRODUCTION"
        } else if should_auto_complete_walk_in(tx, tenant_id, outlet_id, max_prep).await? {
            "COMPLETED"
        } else {
            "READY"
        }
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
                     delivery_status = CASE WHEN fulfillment_type='DELIVERY' THEN 'DELIVERED'::delivery_status_enum ELSE delivery_status END, \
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
            if cogs > Decimal::ZERO {
                use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
                let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(outlet_id), MappedEventJournalInput {
                    actor_user_id: user_id, event_type: "pos_cogs", entry_date: Utc::now().date_naive(),
                    amount: cogs, description: &format!("HPP langsung pesanan {order_id}"),
                    idempotency_key: &format!("ocogs-gl-{order_id}"),
                }).await?;
            }
        } else {
            let walk_cogs: Decimal = sqlx::query_scalar(
                "SELECT total_direct_cogs_snapshot FROM orders WHERE id=$1 AND tenant_id=$2",
            ).bind(order_id).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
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
            if walk_cogs > Decimal::ZERO {
                use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
                let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(outlet_id), MappedEventJournalInput {
                    actor_user_id: user_id, event_type: "pos_cogs", entry_date: Utc::now().date_naive(),
                    amount: walk_cogs, description: &format!("HPP langsung pesanan {order_id}"),
                    idempotency_key: &format!("ocogs-gl-{order_id}"),
                }).await?;
            }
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
