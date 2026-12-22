use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{
    AddOrderPaymentRequest, OrderDto, OrderPaymentDto, VerifyPaymentRequest,
};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::order_service::{confirm_po_quota_in_tx, load_order_detail_in_tx};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};
use crate::AppState;

pub async fn add_order_payment(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<AddOrderPaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OrderPaymentDto>>)> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let idem_key = require_idempotency_key(&headers)?;
    let kind = req.payment_kind.trim().to_ascii_uppercase();
    if !matches!(kind.as_str(), "FULL" | "DEPOSIT_DP" | "BALANCE_SETTLEMENT") {
        return Err(AppError::validation(
            "payment_kind",
            "payment_kind wajib FULL, DEPOSIT_DP, atau BALANCE_SETTLEMENT",
        ));
    }
    let amount = round_scale4(parse_pos_dec("amount", &req.amount)?);

    let (dto, outlet_id) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            type PayLockRow = (
                Uuid,
                String,
                String,
                Option<NaiveDate>,
                Decimal,
                Decimal,
                Decimal,
            );
            let locked: Option<PayLockRow> = sqlx::query_as(
                "SELECT outlet_id, order_type::text, status::text, pickup_date, \
                        total_amount, paid_amount, deposit_liability_amount \
                 FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, order_type, status, pickup_date, total, paid, deposit_liab)) =
                locked
            else {
                return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
            };
            if matches!(status.as_str(), "VOIDED" | "REFUNDED" | "EXPIRED") {
                return Err(AppError::Conflict(
                    "Tidak dapat mencatat pembayaran pada pesanan yang dibatalkan/kedaluwarsa"
                        .to_owned(),
                ));
            }

            let pm: Option<(bool,)> = sqlx::query_as(
                "SELECT requires_manual_verification FROM payment_methods \
             WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(req.payment_method_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((requires_manual,)) = pm else {
                return Err(AppError::NotFound(
                    "Metode pembayaran tidak ditemukan".to_owned(),
                ));
            };

            let verification_status = if requires_manual {
                "PENDING_MANUAL"
            } else {
                "AUTO_VERIFIED"
            };
            let pay_id = Uuid::now_v7();
            let paid_at = Utc::now();

            sqlx::query(
                "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, \
                 verification_status, amount, proof_asset_id, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,$5::order_payment_kind,$6::payment_verification_status,\
                     $7,$8,$9,$10)",
            )
            .bind(pay_id)
            .bind(t.tenant_id)
            .bind(order_id)
            .bind(req.payment_method_id)
            .bind(&kind)
            .bind(verification_status)
            .bind(amount)
            .bind(req.proof_asset_id)
            .bind(&idem_key)
            .bind(paid_at)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            if requires_manual {
                sqlx::query(
                "UPDATE orders SET status='AWAITING_VERIFICATION'::order_status, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
            } else {
                let new_paid = round_scale4(paid + amount);
                let is_po_dp = order_type == "PRE_ORDER" && kind == "DEPOSIT_DP";
                let new_deposit = if is_po_dp {
                    round_scale4(deposit_liab + amount)
                } else {
                    deposit_liab
                };
                let next_status = if order_type == "WALK_IN" && new_paid >= total {
                    "COMPLETED"
                } else if order_type == "PRE_ORDER" && status == "PENDING_PAYMENT" {
                    "CONFIRMED"
                } else {
                    status.as_str()
                };

                if next_status == "COMPLETED" {
                    sqlx::query(
                        "UPDATE orders \
                     SET paid_amount=$3, deposit_liability_amount=0, \
                         status='COMPLETED'::order_status, completed_at=NOW(), updated_at=NOW() \
                     WHERE id=$1 AND tenant_id=$2",
                    )
                    .bind(order_id)
                    .bind(t.tenant_id)
                    .bind(new_paid)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                } else {
                    sqlx::query(
                        "UPDATE orders \
                     SET paid_amount=$3, deposit_liability_amount=$4, \
                         status=$5::order_status, updated_at=NOW() \
                     WHERE id=$1 AND tenant_id=$2",
                    )
                    .bind(order_id)
                    .bind(t.tenant_id)
                    .bind(new_paid)
                    .bind(new_deposit)
                    .bind(next_status)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                }

                if order_type == "PRE_ORDER" && status == "PENDING_PAYMENT" {
                    confirm_po_quota_in_tx(&mut tx, t.tenant_id, outlet_id, pickup_date, order_id)
                        .await?;
                }
            }

            let dto = OrderPaymentDto {
                id: pay_id,
                payment_method_id: req.payment_method_id,
                payment_kind: kind,
                verification_status: verification_status.to_owned(),
                amount: amount.to_string(),
                proof_asset_id: req.proof_asset_id,
                paid_at,
            };
            Ok(((dto, outlet_id), tx))
        },
    )
    .await?;

    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(outlet_id)).await;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Pembayaran pesanan dicatat")),
    ))
}

pub async fn verify_order_payment(
    State(st): State<AppState>,
    t: TenantContext,
    Path((order_id, payment_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<VerifyPaymentRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let decision = req.decision.trim().to_ascii_uppercase();
    if decision != "APPROVE" && decision != "REJECT" {
        return Err(AppError::validation(
            "decision",
            "decision wajib APPROVE atau REJECT",
        ));
    }

    let dto = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let ord: Option<(Uuid, String, String, Option<NaiveDate>, Decimal, Decimal)> =
            sqlx::query_as(
                "SELECT outlet_id, order_type::text, status::text, pickup_date, \
                        paid_amount, deposit_liability_amount \
                 FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let Some((outlet_id, order_type, status, pickup_date, paid, deposit_liab)) = ord else {
            return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
        };
        if status != "AWAITING_VERIFICATION" {
            return Err(AppError::Conflict(
                "Hanya pesanan berstatus AWAITING_VERIFICATION yang dapat diverifikasi".to_owned(),
            ));
        }

        let pay: Option<(String, Decimal, String)> = sqlx::query_as(
            "SELECT payment_kind::text, amount, verification_status::text \
             FROM order_payments WHERE id=$1 AND order_id=$2 AND tenant_id=$3 FOR UPDATE",
        )
        .bind(payment_id)
        .bind(order_id)
        .bind(t.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((pay_kind, pay_amount, ver_status)) = pay else {
            return Err(AppError::NotFound("Pembayaran tidak ditemukan".to_owned()));
        };
        if ver_status != "PENDING_MANUAL" {
            return Err(AppError::Conflict(
                "Pembayaran sudah diverifikasi sebelumnya".to_owned(),
            ));
        }

        if decision == "APPROVE" {
            sqlx::query(
                "UPDATE order_payments SET verification_status='VERIFIED'::payment_verification_status \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(payment_id)
            .bind(t.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let new_paid = round_scale4(paid + pay_amount);
            let new_dep = if order_type == "PRE_ORDER" && pay_kind == "DEPOSIT_DP" {
                round_scale4(deposit_liab + pay_amount)
            } else {
                deposit_liab
            };
            sqlx::query(
                "UPDATE orders \
                 SET status='CONFIRMED'::order_status, paid_amount=$3, \
                     deposit_liability_amount=$4, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .bind(new_paid)
            .bind(new_dep)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            if order_type == "PRE_ORDER" {
                confirm_po_quota_in_tx(&mut tx, t.tenant_id, outlet_id, pickup_date, order_id)
                    .await?;
            }
        } else {
            sqlx::query(
                "UPDATE order_payments SET verification_status='REJECTED'::payment_verification_status \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(payment_id)
            .bind(t.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
            sqlx::query(
                "UPDATE orders SET status='PENDING_PAYMENT'::order_status, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        }

        let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
        Ok((detail, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(dto, "Verifikasi pembayaran diproses")))
}
