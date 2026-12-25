use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::master_routes::non_empty;
use crate::routes::purchase_detail_routes::fetch_po_previews_batch;
use crate::routes::purchase_routes::{map_po, CreatePurchaseRequest, PoRow, PurchaseOrderDto};
use crate::services::order_service::tenant_local_now_in_tx;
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

fn resolve_entry_timestamp(purchase_date: NaiveDate, tenant_today: NaiveDate) -> DateTime<Utc> {
    if purchase_date == tenant_today {
        return Utc::now();
    }
    let midday = NaiveTime::from_hms_opt(12, 0, 0).unwrap_or(NaiveTime::MIN);
    let local_naive = purchase_date.and_time(midday);
    // Align backdated ledger/payment timestamps with Asia/Jakarta noon (UTC 05:00).
    let utc_naive = local_naive - chrono::Duration::hours(7);
    Utc.from_utc_datetime(&utc_naive)
}

async fn validate_refs_in_tx(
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
        return Err(AppError::NotFound("Outlet penerima tidak ditemukan".to_owned()));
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
        let pm_ok: Option<(bool,)> = sqlx::query_as(
            "SELECT is_active FROM payment_methods WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(pm_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        match pm_ok {
            None => {
                return Err(AppError::NotFound(
                    "Metode pembayaran tidak ditemukan".to_owned(),
                ));
            }
            Some((false,)) => {
                return Err(AppError::validation(
                    "payment_method_id",
                    "Metode pembayaran sedang tidak aktif",
                ));
            }
            Some((true,)) => {}
        }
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

async fn load_po_dto(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    po_id: Uuid,
) -> AppResult<PurchaseOrderDto> {
    let row: PoRow = sqlx::query_as(
        "SELECT po.id, po.po_number, po.outlet_id, o.name, po.supplier_id, \
                s.code, s.name, s.phone, po.purchase_date, po.total_amount, \
                po.paid_amount, po.payment_status::text, po.due_date, po.status::text \
         FROM purchase_orders po \
         JOIN outlets o ON o.id = po.outlet_id \
         JOIN suppliers s ON s.id = po.supplier_id \
         WHERE po.id=$1 AND po.tenant_id=$2",
    )
    .bind(po_id)
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let (mut counts, mut previews) = fetch_po_previews_batch(tx, tenant_id, &[po_id]).await?;
    let cnt = counts.remove(&po_id).unwrap_or(0);
    let prev = previews.remove(&po_id).unwrap_or_default();
    Ok(map_po(row, cnt, prev))
}

/// Inserts a purchase order, FEFO lots, stock movements, optional reference cost updates,
/// supplier payment, and cash ledger entry atomically inside an active tenant RLS transaction.
pub async fn create_purchase_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    idem: &str,
    req: &CreatePurchaseRequest,
    val: &ValidatedPurchase,
) -> AppResult<(bool, PurchaseOrderDto)> {
    let first_idem = format!("po:{idem}:0");
    let existing: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT ref_id FROM stock_movements \
         WHERE tenant_id=$1 AND idempotency_key=$2 AND ref_table='purchase_orders'",
    )
    .bind(tenant_id)
    .bind(&first_idem)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    if let Some((Some(existing_po_id),)) = existing {
        let dto = load_po_dto(tx, tenant_id, existing_po_id).await?;
        return Ok((true, dto));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    validate_refs_in_tx(tx, tenant_id, req, val, today).await?;

    let po_id = Uuid::now_v7();
    let po_hex = po_id.simple().to_string();
    let short_tag = po_hex[po_hex.len() - 8..].to_ascii_uppercase();
    let po_number = format!("PO-{}-{short_tag}", req.purchase_date.format("%Y%m%d"));

    sqlx::query(
        "INSERT INTO purchase_orders \
            (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
             total_amount, paid_amount, payment_status, due_date, status) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::purchase_payment_status,$10,\
                 'RECEIVED'::purchase_order_status)",
    )
    .bind(po_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(req.supplier_id)
    .bind(&po_number)
    .bind(req.purchase_date)
    .bind(val.total_amount)
    .bind(val.paid_amount)
    .bind(&val.pay_status)
    .bind(req.due_date)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, line) in val.lines.iter().enumerate() {
        sqlx::query(
            "INSERT INTO purchase_order_items \
                (id, tenant_id, purchase_order_id, inventory_item_id, qty_purchased, \
                 qty_base_received, pack_price, actual_total_cost, update_reference_cost, \
                 lot_code, expiry_date, storage_location_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(po_id)
        .bind(line.item_id)
        .bind(line.qty_purchased)
        .bind(line.qty_base_received)
        .bind(line.pack_price)
        .bind(line.actual_total_cost)
        .bind(line.update_ref)
        .bind(&line.lot_code)
        .bind(line.expiry_date)
        .bind(line.storage_location_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        let lot_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, \
                 lot_code, source_type, source_ref_id, expiry_date, qty_initial, \
                 qty_remaining, initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'PURCHASE'::inventory_lot_source_type,$7,$8,\
                     $9,$9,$10,$10,$11)",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .bind(req.outlet_id)
        .bind(line.storage_location_id)
        .bind(line.item_id)
        .bind(&line.lot_code)
        .bind(po_id)
        .bind(line.expiry_date)
        .bind(line.qty_base_received)
        .bind(line.actual_total_cost)
        .bind(line.actual_unit_cost)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, \
                 idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'PURCHASE_IN'::stock_movement_type,$6,$7,\
                     'purchase_orders',$8,$9,$10)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(req.outlet_id)
        .bind(lot_id)
        .bind(line.item_id)
        .bind(line.qty_base_received)
        .bind(line.actual_total_cost)
        .bind(po_id)
        .bind(format!("po:{idem}:{idx}"))
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if line.update_ref {
            sqlx::query(
                "UPDATE inventory_items SET reference_unit_cost=$3, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(line.item_id)
            .bind(tenant_id)
            .bind(line.actual_unit_cost)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }

    if val.paid_amount > Decimal::ZERO {
        let pm_id = val.payment_method_id.ok_or_else(|| {
            AppError::validation(
                "payment_method_id",
                "Metode pembayaran wajib dipilih untuk status Lunas atau Sebagian",
            )
        })?;
        let entry_at = resolve_entry_timestamp(req.purchase_date, today);
        let pay_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO supplier_payments \
                (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$6,$7) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(pay_id)
        .bind(tenant_id)
        .bind(po_id)
        .bind(pm_id)
        .bind(val.paid_amount)
        .bind(entry_at)
        .bind(format!("po:{idem}:pay"))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO cash_ledger_entries \
                (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
                 occurred_at, ref_table, ref_id, notes, idempotency_key) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                     'SUPPLIER_PAYMENT'::cash_entry_kind,$4,$5,'supplier_payments',$6,$7,$8) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(req.outlet_id)
        .bind(val.paid_amount)
        .bind(entry_at)
        .bind(pay_id)
        .bind(format!("Pembayaran pembelian {po_number}"))
        .bind(format!("po:{idem}:cash"))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    let dto = load_po_dto(tx, tenant_id, po_id).await?;
    Ok((false, dto))
}
