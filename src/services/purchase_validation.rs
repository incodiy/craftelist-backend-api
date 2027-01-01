//! Pure request parsing & transactional reference validation for Purchases (`Enh-24`).

use std::collections::HashSet;

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::master_routes::non_empty;
use crate::routes::purchase_routes::CreatePurchaseRequest;
use crate::services::inventory_common::assert_active_payment_method_in_tx;
use crate::services::recipe_hpp_types::{
    map_db_err, parse_non_neg_dec, parse_opt_dec, parse_pos_dec,
};

pub struct ParsedPurchaseLine {
    pub item_id: Uuid,
    pub qty_purchased: Decimal,
    pub qty_base_received: Decimal,
    pub pack_price: Decimal,
    pub actual_total_cost: Decimal,
    pub actual_unit_cost: Decimal,
    pub update_ref: bool,
    pub lot_code: String,
    pub expiry_date: Option<NaiveDate>,
    pub storage_location_id: Uuid,
}

pub struct ValidatedPurchase {
    pub pay_status: String,
    pub total_amount: Decimal,
    pub paid_amount: Decimal,
    pub payment_method_id: Option<Uuid>,
    pub lines: Vec<ParsedPurchaseLine>,
}

/// Parses and validates business rules on a purchase creation request before opening a DB tx.
pub fn parse_and_validate_purchase(req: &CreatePurchaseRequest) -> AppResult<ValidatedPurchase> {
    if req.items.is_empty() {
        return Err(AppError::validation(
            "items",
            "Minimal 1 item pembelian wajib diisi",
        ));
    }
    let pay_status = req.payment_status.trim().to_ascii_uppercase();
    if !matches!(pay_status.as_str(), "LUNAS" | "PARTIAL" | "TEMPO") {
        return Err(AppError::validation(
            "payment_status",
            "Status bayar harus LUNAS, PARTIAL, atau TEMPO",
        ));
    }
    if let Some(due) = req.due_date {
        if due < req.purchase_date {
            return Err(AppError::validation(
                "due_date",
                "Tanggal jatuh tempo tidak boleh lebih awal dari tanggal pembelian",
            ));
        }
    }

    let mut seen_lots = HashSet::with_capacity(req.items.len());
    let mut total_amount = Decimal::ZERO;
    let mut lines = Vec::with_capacity(req.items.len());

    for (idx, it) in req.items.iter().enumerate() {
        let qp = parse_pos_dec("qty_purchased", &it.qty_purchased)?;
        let qb = parse_pos_dec("qty_base_received", &it.qty_base_received)?;
        let pp = parse_non_neg_dec("pack_price", &it.pack_price)?;
        let cost = parse_non_neg_dec("actual_total_cost", &it.actual_total_cost)?;
        let lot_code = non_empty("lot_code", &it.lot_code)?;
        if lot_code.len() > 80 {
            return Err(AppError::validation(
                "lot_code",
                format!("Baris {}: kode lot maksimal 80 karakter", idx + 1),
            ));
        }
        let lot_key = lot_code.to_ascii_uppercase();
        if !seen_lots.insert(lot_key) {
            return Err(AppError::validation(
                "lot_code",
                format!(
                    "Baris {}: kode lot '{lot_code}' duplikat dalam satu pembelian",
                    idx + 1
                ),
            ));
        }
        let unit_cost = round_scale4(cost / qb);
        total_amount += cost;
        // SP-06 guard: never wipe HPP reference_unit_cost down to Rp 0 from a free/bonus lot.
        let update_ref = it.update_reference_cost.unwrap_or(true) && unit_cost > Decimal::ZERO;
        lines.push(ParsedPurchaseLine {
            item_id: it.inventory_item_id,
            qty_purchased: qp,
            qty_base_received: qb,
            pack_price: pp,
            actual_total_cost: cost,
            actual_unit_cost: unit_cost,
            update_ref,
            lot_code,
            expiry_date: it.expiry_date,
            storage_location_id: it.storage_location_id,
        });
    }

    let paid_input = parse_opt_dec("paid_amount", req.paid_amount.as_deref())?;
    let paid_amount = match pay_status.as_str() {
        "LUNAS" => total_amount,
        "TEMPO" => Decimal::ZERO,
        _ => {
            let p = paid_input.unwrap_or(Decimal::ZERO);
            if p <= Decimal::ZERO || p >= total_amount {
                return Err(AppError::validation(
                    "paid_amount",
                    "Untuk status PARTIAL, paid_amount harus > 0 dan < total_amount",
                ));
            }
            p
        }
    };

    if paid_amount > Decimal::ZERO && req.payment_method_id.is_none() {
        return Err(AppError::validation(
            "payment_method_id",
            "Metode pembayaran wajib dipilih untuk status Lunas atau Sebagian",
        ));
    }

    Ok(ValidatedPurchase {
        pay_status,
        total_amount,
        paid_amount,
        payment_method_id: if paid_amount > Decimal::ZERO {
            req.payment_method_id
        } else {
            None
        },
        lines,
    })
}

pub async fn validate_purchase_refs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreatePurchaseRequest,
    val: &ValidatedPurchase,
    today: NaiveDate,
) -> AppResult<()> {
    let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(req.outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if outlet_ok.is_none() {
        return Err(AppError::NotFound(
            "Outlet penerima tidak ditemukan".to_owned(),
        ));
    }

    let sup_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM suppliers WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(req.supplier_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if sup_ok.is_none() {
        return Err(AppError::NotFound("Pemasok tidak ditemukan".to_owned()));
    }

    if let Some(pm_id) = val.payment_method_id {
        let _ = assert_active_payment_method_in_tx(tx, tenant_id, pm_id).await?;
    }

    for (idx, line) in val.lines.iter().enumerate() {
        if let Some(exp) = line.expiry_date {
            if exp < today {
                return Err(AppError::validation(
                    "expiry_date",
                    format!(
                        "Baris {}: tanggal kedaluwarsa tidak boleh sudah lewat (SP-02)",
                        idx + 1
                    ),
                ));
            }
        }

        let item_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(line.item_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if item_ok.is_none() {
            return Err(AppError::NotFound(format!(
                "Baris {}: item persediaan tidak ditemukan",
                idx + 1
            )));
        }

        let loc_row: Option<(Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT w.outlet_id, w.is_central_kitchen \
             FROM storage_locations sl \
             JOIN warehouses w ON w.id = sl.warehouse_id AND w.deleted_at IS NULL \
             WHERE sl.id=$1 AND sl.tenant_id=$2 AND sl.deleted_at IS NULL",
        )
        .bind(line.storage_location_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        match loc_row {
            None => {
                return Err(AppError::NotFound(format!(
                    "Baris {}: lokasi simpan tidak ditemukan",
                    idx + 1
                )));
            }
            Some((loc_outlet, is_ck)) if !is_ck && loc_outlet != Some(req.outlet_id) => {
                return Err(AppError::validation(
                    "storage_location_id",
                    format!(
                        "Baris {}: lokasi simpan bukan milik outlet penerima atau gudang pusat",
                        idx + 1
                    ),
                ));
            }
            Some(_) => {}
        }

        let dup_lot: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_lots \
             WHERE tenant_id=$1 AND source_type='PURCHASE'::inventory_lot_source_type \
               AND UPPER(lot_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id)
        .bind(&line.lot_code)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if dup_lot.is_some() {
            return Err(AppError::Conflict(format!(
                "Baris {}: kode lot '{}' sudah digunakan pada pembelian sebelumnya",
                idx + 1,
                line.lot_code
            )));
        }
    }

    Ok(())
}
