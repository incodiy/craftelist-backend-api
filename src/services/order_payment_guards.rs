use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::services::recipe_hpp_types::map_db_err;

const GATEWAY_AUTO_CHANNELS: &[&str] = &["DYNAMIC_QRIS", "VIRTUAL_ACCOUNT", "EWALLET"];

/// Validates that a payment method exists, belongs to `tenant_id`, is active,
/// and blocks manual `AUTO_VERIFIED` recording on automated gateway channels (`P0-1`).
pub async fn ensure_payment_method_allowed(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    payment_method_id: Uuid,
    force_auto_verified: bool,
) -> AppResult<(String, bool)> {
    let pm: Option<(String, bool, bool)> = sqlx::query_as(
        "SELECT channel_type::text, requires_manual_verification, is_active \
         FROM payment_methods \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(payment_method_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let Some((channel_type, requires_manual, is_active)) = pm else {
        return Err(AppError::NotFound(
            "Metode pembayaran tidak ditemukan".to_owned(),
        ));
    };
    if !is_active {
        return Err(AppError::validation(
            "payment_method_id",
            "Metode pembayaran sedang nonaktif dan tidak dapat digunakan",
        ));
    }
    if !force_auto_verified && GATEWAY_AUTO_CHANNELS.contains(&channel_type.as_str()) {
        return Err(AppError::validation(
            "payment_method_id",
            "Kanal gateway otomatis (Dynamic QRIS/VA/E-Wallet) wajib diselesaikan melalui pembayaran online/webhook terverifikasi, bukan pencatatan manual",
        ));
    }
    Ok((channel_type, requires_manual))
}

/// Validates `order_type x payment_kind` and ensures `FULL` equals exact remaining balance (`P0-2`).
pub fn validate_payment_kind_for_order(
    order_type: &str,
    payment_kind: &str,
    total: Decimal,
    paid: Decimal,
    amount: Decimal,
) -> AppResult<()> {
    let balance = round_scale4((total - paid).max(Decimal::ZERO));
    if amount <= Decimal::ZERO {
        return Err(AppError::validation(
            "amount",
            "Nominal pembayaran wajib lebih dari 0",
        ));
    }
    if order_type == "WALK_IN" && payment_kind == "DEPOSIT_DP" {
        return Err(AppError::validation(
            "payment_kind",
            "Pesanan Walk-In tidak menggunakan DEPOSIT_DP; gunakan FULL atau BALANCE_SETTLEMENT untuk split bayar",
        ));
    }
    if payment_kind == "FULL" && amount != balance {
        return Err(AppError::Conflict(format!(
            "Pembayaran FULL ({amount}) harus sama dengan sisa tagihan ({balance})"
        )));
    }
    if amount > balance {
        return Err(AppError::Conflict(format!(
            "Nominal pembayaran ({amount}) melebihi sisa tagihan ({balance})"
        )));
    }
    Ok(())
}

/// Resolves whether a payment requires manual verification or was explicitly confirmed
/// face-to-face at the cashier counter on `STATIC_QRIS` (`P0-4`).
pub fn resolve_counter_confirmation(
    channel_type: &str,
    pm_requires_manual: bool,
    force_auto_verified: bool,
    counter_confirmed: bool,
    role: &str,
    actor_user_id: Uuid,
) -> AppResult<(bool, Option<Uuid>)> {
    if force_auto_verified {
        return Ok((false, None));
    }
    if counter_confirmed {
        if channel_type != "STATIC_QRIS" {
            return Err(AppError::validation(
                "counter_confirmed",
                "Konfirmasi kasir tatap muka hanya berlaku untuk kanal STATIC_QRIS",
            ));
        }
        if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_CASHIER) {
            return Err(AppError::Forbidden(
                "Peran Anda tidak diizinkan mengonfirmasi pembayaran QRIS kasir".to_owned(),
            ));
        }
        return Ok((false, Some(actor_user_id)));
    }
    Ok((pm_requires_manual, None))
}

/// Resolves and verifies an OPEN cashier shift belonging to `(tenant_id, outlet_id)`.
/// Enforces ownership so `CASHIER` cannot attach transactions to another cashier's shift (`P0-13`).
pub async fn resolve_open_shift_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    actor_user_id: Uuid,
    role: &str,
    requested_shift_id: Option<Uuid>,
    required: bool,
) -> AppResult<Option<Uuid>> {
    if actor_user_id.is_nil() {
        return Ok(None);
    }
    let found: Option<(Uuid, Uuid)> = if let Some(sid) = requested_shift_id {
        sqlx::query_as(
            "SELECT id, cashier_user_id FROM cashier_shifts \
             WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND status='OPEN'",
        )
        .bind(sid)
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?
    } else {
        sqlx::query_as(
            "SELECT id, cashier_user_id FROM cashier_shifts \
             WHERE tenant_id=$1 AND outlet_id=$2 AND cashier_user_id=$3 AND status='OPEN' \
             LIMIT 1",
        )
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(actor_user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?
    };

    match found {
        Some((sid, owner_uid)) => {
            if role == ROLE_CASHIER && owner_uid != actor_user_id {
                return Err(AppError::Forbidden(
                    "Kasir tidak dapat mencatat transaksi ke shift kasir milik staf lain".to_owned(),
                ));
            }
            Ok(Some(sid))
        }
        None if required => Err(AppError::Conflict(
            "Shift kasir berstatus OPEN wajib dibuka terlebih dahulu sebelum transaksi POS"
                .to_owned(),
        )),
        None => Ok(None),
    }
}

/// Checks if a fully paid `WALK_IN` order should auto-complete directly (`P0-3`).
/// Returns `true` only when `outlets.auto_complete_walk_in_ready = TRUE` and max prep time is `0`.
pub async fn should_auto_complete_walk_in(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    max_prep_minutes: i32,
) -> AppResult<bool> {
    if max_prep_minutes > 0 {
        return Ok(false);
    }
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT auto_complete_walk_in_ready FROM outlets WHERE id=$1 AND tenant_id=$2",
    )
    .bind(outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(row.map(|(v,)| v).unwrap_or(false))
}
