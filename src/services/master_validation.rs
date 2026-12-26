use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Deserialize)]
pub struct MasterListQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub search: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub active_only: Option<bool>,
}

pub const COURIER_KINDS: &[&str] = &["INTERNAL", "INSTANT_APP", "EXPEDITION"];
pub const DELIVERY_STATUSES: &[&str] = &[
    "NOT_REQUIRED",
    "PENDING_DISPATCH",
    "OUT_FOR_DELIVERY",
    "DELIVERED",
];

pub const CATEGORY_SCOPES: &[&str] = &["INVENTORY", "PRODUCT", "BOTH"];
pub const UNIT_DIMENSIONS: &[&str] = &["MASS", "VOLUME", "COUNT"];
pub const PAYMENT_CHANNELS: &[&str] = &[
    "CASH",
    "STATIC_QRIS",
    "MANUAL_TRANSFER",
    "DYNAMIC_QRIS",
    "VIRTUAL_ACCOUNT",
    "EWALLET",
];
pub const EXPENSE_ALLOCATIONS: &[&str] = &["BISNIS", "PRIBADI"];

pub fn map_master_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db_err) = err {
        match db_err.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Kode atau kombinasi data master sudah terdaftar".to_owned());
            }
            Some("23503") => {
                return AppError::validation(
                    "reference_id",
                    "Referensi data tidak ditemukan atau masih terikat transaksi",
                );
            }
            Some("23514") => {
                return AppError::validation("constraint", "Nilai melanggar aturan validasi basis data");
            }
            Some("22P02") => {
                return AppError::validation("input", "Format nilai atau pilihan tidak valid");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub fn validate_enum(field: &'static str, raw: &str, allowed: &[&str]) -> AppResult<String> {
    let val = raw.trim().to_uppercase();
    if allowed.contains(&val.as_str()) {
        Ok(val)
    } else {
        Err(AppError::validation(
            field,
            format!("Nilai tidak valid. Pilihan: {}", allowed.join(", ")),
        ))
    }
}

pub fn validate_opt_enum(
    field: &'static str,
    raw: Option<&str>,
    allowed: &[&str],
) -> AppResult<Option<String>> {
    match raw {
        Some(v) => Ok(Some(validate_enum(field, v, allowed)?)),
        None => Ok(None),
    }
}

pub fn validate_text_len(field: &'static str, raw: &str, max_len: usize) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation(field, "Wajib diisi"));
    }
    if trimmed.chars().count() > max_len {
        return Err(AppError::validation(field, format!("Maksimal {max_len} karakter")));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_opt_text_len(
    field: &'static str,
    raw: Option<String>,
    max_len: usize,
) -> AppResult<Option<String>> {
    match raw {
        Some(s) => {
            let t = s.trim();
            if t.chars().count() > max_len {
                return Err(AppError::validation(field, format!("Maksimal {max_len} karakter")));
            }
            Ok(Some(t.to_owned()))
        }
        None => Ok(None),
    }
}

pub fn validate_non_neg_dec(field: &'static str, v: Decimal) -> AppResult<Decimal> {
    if v < Decimal::ZERO {
        Err(AppError::validation(field, "Nilai tidak boleh negatif"))
    } else {
        Ok(v)
    }
}

pub fn validate_pos_dec(field: &'static str, v: Decimal) -> AppResult<Decimal> {
    if v <= Decimal::ZERO {
        Err(AppError::validation(field, "Nilai harus lebih dari 0"))
    } else {
        Ok(v)
    }
}

pub fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn normalize_search(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", escape_like(s)))
}

async fn assert_exists(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
    id: Uuid,
    tenant_id: Uuid,
    field: &'static str,
    msg: &'static str,
) -> AppResult<()> {
    let found: Option<(Uuid,)> = sqlx::query_as(sql)
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_master_db_err)?;
    if found.is_none() {
        return Err(AppError::validation(field, msg));
    }
    Ok(())
}

pub async fn assert_outlet_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Option<Uuid>,
) -> AppResult<()> {
    let Some(v) = id else { return Ok(()); };
    assert_exists(
        tx,
        "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        v, tenant_id, "outlet_id", "Outlet tidak ditemukan pada tenant ini",
    ).await
}

pub async fn assert_warehouse_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    assert_exists(
        tx,
        "SELECT id FROM warehouses WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        id, tenant_id, "warehouse_id", "Gudang tidak ditemukan pada tenant ini",
    ).await
}

pub async fn assert_category_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Option<Uuid>,
    self_id: Option<Uuid>,
) -> AppResult<()> {
    let Some(v) = id else { return Ok(()); };
    if self_id == Some(v) {
        return Err(AppError::validation("parent_id", "Kategori tidak boleh menjadi induk dirinya sendiri"));
    }
    assert_exists(
        tx,
        "SELECT id FROM categories WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        v, tenant_id, "parent_id", "Kategori induk tidak ditemukan pada tenant ini",
    ).await
}

pub async fn assert_unit_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    field: &'static str,
) -> AppResult<()> {
    assert_exists(
        tx,
        "SELECT id FROM units WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        id, tenant_id, field, "Satuan tidak ditemukan pada tenant ini",
    ).await
}

pub async fn assert_qris_asset_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Option<Uuid>,
) -> AppResult<()> {
    let Some(v) = id else { return Ok(()); };
    assert_exists(
        tx,
        "SELECT id FROM public_media_assets WHERE id = $1 AND tenant_id = $2 AND media_kind = 'STATIC_QRIS'",
        v, tenant_id, "static_qris_asset_id", "Aset gambar QRIS statis tidak ditemukan pada tenant ini",
    ).await
}
