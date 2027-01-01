//! Shared DRY validation, timezone-safe timestamp, advisory lock, and lot-code helpers
//! for Purchases, FEFO Lots, Opnames, Transfers, and Supplier Payables (`Enh-24`).

use chrono::{DateTime, NaiveDate, Utc};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

/// Maximum database column length of `inventory_lots.lot_code`.
pub const MAX_LOT_CODE_LEN: usize = 80;

/// Single source of truth for inventory alerts Redis cache keys (`v3`).
pub const ALERTS_CACHE_PREFIX: &str = "craftelist:alerts:v3";

/// Acquires a transaction-scoped advisory lock keyed on `(tenant_id, scope, idempotency_key)`
/// so concurrent duplicate retries serialize cleanly instead of racing on unique indexes.
pub async fn advisory_xact_lock_idem(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &str,
    idem_key: &str,
) -> AppResult<()> {
    let lock_key = format!("craftelist:{scope}:{tenant_id}:{idem_key}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock_key)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    Ok(())
}

/// Validates that `waste_reason_id` belongs to `tenant_id`, is not deleted, and is active.
pub async fn assert_active_waste_reason_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    waste_reason_id: Uuid,
) -> AppResult<String> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT name, is_active FROM waste_reasons \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(waste_reason_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    match row {
        Some((name, true)) => Ok(name),
        Some((_, false)) => Err(AppError::validation(
            "waste_reason_id",
            "Alasan waste sudah tidak aktif",
        )),
        None => Err(AppError::NotFound(
            "Alasan waste tidak ditemukan pada tenant ini".to_owned(),
        )),
    }
}

/// Validates that `payment_method_id` belongs to `tenant_id`, is not deleted, and is active.
pub async fn assert_active_payment_method_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    payment_method_id: Uuid,
) -> AppResult<String> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT name, is_active FROM payment_methods \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(payment_method_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    match row {
        Some((name, true)) => Ok(name),
        Some((_, false)) => Err(AppError::validation(
            "payment_method_id",
            "Metode pembayaran sedang tidak aktif",
        )),
        None => Err(AppError::NotFound(
            "Metode pembayaran tidak ditemukan pada tenant ini".to_owned(),
        )),
    }
}

/// Ensures an attached `proof_asset_id` resides in `private_assets` for the active tenant (`INV-04`).
pub async fn assert_private_asset_owned_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    asset_id: Uuid,
) -> AppResult<()> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM private_assets \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(asset_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if row.is_none() {
        return Err(AppError::NotFound(
            "Bukti pembayaran privat tidak ditemukan pada tenant ini".to_owned(),
        ));
    }
    Ok(())
}

/// Ensures an attached private asset belongs to the tenant and matches the expected `private_asset_kind`.
pub async fn assert_private_asset_owned_kind_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    asset_id: Uuid,
    expected_kind: &str,
) -> AppResult<()> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT asset_kind::text FROM private_assets \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(asset_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    match row {
        Some((kind,)) if kind == expected_kind => Ok(()),
        Some(_) => Err(AppError::validation(
            "proof_asset_id",
            format!("Jenis berkas lampiran wajib {expected_kind}"),
        )),
        None => Err(AppError::NotFound(
            "Bukti pembayaran privat tidak ditemukan pada tenant ini".to_owned(),
        )),
    }
}

/// Computes a tenant-timezone-aware timestamp (local noon for backdated entries) in PostgreSQL.
/// Eliminates hardcoded UTC+7 offsets across WIB/WITA/WIT/international tenants.
pub async fn resolve_tenant_entry_timestamp_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    entry_date: NaiveDate,
    tenant_today: NaiveDate,
) -> AppResult<DateTime<Utc>> {
    if entry_date == tenant_today {
        return Ok(Utc::now());
    }
    let (ts,): (DateTime<Utc>,) = sqlx::query_as(
        "SELECT (($2::date + TIME '12:00:00') AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta')) \
         FROM tenants WHERE id = $1",
    )
    .bind(tenant_id)
    .bind(entry_date)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(ts)
}

/// Builds a deterministic transfer destination lot code guaranteed to fit `VARCHAR(80)`
/// even across arbitrarily deep chained transfers (`A -> B -> C -> D`).
pub fn format_transfer_dest_lot_code(src_code: &str, transfer_code: &str) -> String {
    let candidate = format!("{src_code}-{transfer_code}");
    if candidate.len() <= MAX_LOT_CODE_LEN {
        return candidate;
    }
    let trf_tail = transfer_code
        .rsplit('-')
        .next()
        .unwrap_or(transfer_code);
    let suffix = format!("-T{trf_tail}");
    let keep = MAX_LOT_CODE_LEN.saturating_sub(suffix.len());
    let mut prefix: String = src_code.chars().take(keep).collect();
    while prefix.ends_with('-') {
        prefix.pop();
    }
    format!("{prefix}{suffix}")
}

/// Derives `write_off_source_context` for opname shortages based on lot expiry date vs tenant today.
pub fn resolve_opname_write_off_context(
    expiry_date: Option<NaiveDate>,
    tenant_today: NaiveDate,
) -> &'static str {
    if expiry_date.is_some_and(|d| d < tenant_today) {
        "EXPIRED"
    } else {
        "SPOILAGE"
    }
}

/// Normalizes optional note strings (trim + empty -> None + `ammonia::clean` defense-in-depth).
pub fn clean_optional_note(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean)
}
