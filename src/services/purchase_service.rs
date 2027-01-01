use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::purchase_detail_routes::fetch_po_previews_batch;
use crate::routes::purchase_routes::{
    map_po, CreatePurchaseRequest, PoRow, PurchaseOrderDto, PurchaseSummaryDto,
};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, clean_optional_note, resolve_tenant_entry_timestamp_in_tx,
};
use crate::services::order_service::tenant_local_now_in_tx;
pub use crate::services::purchase_validation::{
    parse_and_validate_purchase, ParsedPurchaseLine, ValidatedPurchase,
};
use crate::services::purchase_validation::validate_purchase_refs_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

async fn load_po_dto(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    po_id: Uuid,
    cost_visible: bool,
) -> AppResult<PurchaseOrderDto> {
    let row: PoRow = sqlx::query_as(
        "SELECT po.id, po.po_number, po.outlet_id, o.name, po.supplier_id, \
                s.code, s.name, s.phone, po.purchase_date, po.total_amount, \
                po.paid_amount, po.payment_status::text, po.due_date, po.status::text, po.notes \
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
    Ok(map_po(row, cnt, prev, cost_visible))
}

pub async fn get_purchase_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
    cost_visible: bool,
) -> AppResult<PurchaseSummaryDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let row: (i64, Decimal, Decimal, i64, Decimal, i64, Option<NaiveDate>) = sqlx::query_as(
        "SELECT \
           COUNT(*), \
           COALESCE(SUM(total_amount), 0), \
           COALESCE(SUM(paid_amount), 0), \
           COUNT(*) FILTER (WHERE payment_status <> 'LUNAS'::purchase_payment_status), \
           COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)) FILTER (WHERE payment_status <> 'LUNAS'::purchase_payment_status), 0), \
           COUNT(*) FILTER (WHERE payment_status <> 'LUNAS'::purchase_payment_status AND due_date IS NOT NULL AND due_date < $3), \
           MIN(due_date) FILTER (WHERE payment_status <> 'LUNAS'::purchase_payment_status AND due_date IS NOT NULL) \
         FROM purchase_orders \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR outlet_id = ANY($2::uuid[]))",
    )
    .bind(tenant_id)
    .bind(allowed_outlets)
    .bind(today)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(PurchaseSummaryDto {
        total_count: row.0,
        total_amount: cost_visible.then(|| round_scale4(row.1).to_string()),
        paid_amount: cost_visible.then(|| round_scale4(row.2).to_string()),
        unpaid_count: row.3,
        unpaid_balance: cost_visible.then(|| round_scale4(row.4).to_string()),
        overdue_count: row.5,
        nearest_due_date: row.6,
        cost_visible,
    })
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
    cost_visible: bool,
) -> AppResult<(bool, PurchaseOrderDto)> {
    advisory_xact_lock_idem(tx, tenant_id, "po", idem).await?;

    let existing_po: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM purchase_orders \
         WHERE tenant_id=$1 AND idempotency_key=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(idem)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((po_id,)) = existing_po {
        let dto = load_po_dto(tx, tenant_id, po_id, cost_visible).await?;
        return Ok((true, dto));
    }

    let first_idem = format!("po:{idem}:0");
    let existing_mov: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT ref_id FROM stock_movements \
         WHERE tenant_id=$1 AND idempotency_key=$2 AND ref_table='purchase_orders'",
    )
    .bind(tenant_id)
    .bind(&first_idem)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((Some(existing_po_id),)) = existing_mov {
        let dto = load_po_dto(tx, tenant_id, existing_po_id, cost_visible).await?;
        return Ok((true, dto));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    validate_purchase_refs_in_tx(tx, tenant_id, req, val, today).await?;

    let po_id = Uuid::now_v7();
    let po_hex = po_id.simple().to_string();
    let short_tag = po_hex[po_hex.len() - 8..].to_ascii_uppercase();
    let po_number = format!("PO-{}-{short_tag}", req.purchase_date.format("%Y%m%d"));
    let notes = clean_optional_note(req.notes.as_deref());

    sqlx::query(
        "INSERT INTO purchase_orders \
            (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
             total_amount, paid_amount, payment_status, due_date, status, \
             idempotency_key, created_by_user_id, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::purchase_payment_status,$10,\
                 'RECEIVED'::purchase_order_status,$11,$12,$13)",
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
    .bind(idem)
    .bind(user_id)
    .bind(&notes)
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
        let entry_at =
            resolve_tenant_entry_timestamp_in_tx(tx, tenant_id, req.purchase_date, today).await?;
        let pay_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO supplier_payments \
                (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, \
                 idempotency_key, notes, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(pay_id)
        .bind(tenant_id)
        .bind(po_id)
        .bind(pm_id)
        .bind(val.paid_amount)
        .bind(entry_at)
        .bind(format!("po:{idem}:pay"))
        .bind(&notes)
        .bind(user_id)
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

    let dto = load_po_dto(tx, tenant_id, po_id, cost_visible).await?;
    Ok((false, dto))
}
