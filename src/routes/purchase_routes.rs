use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::{non_empty, page_meta};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::{
    map_db_err, parse_non_neg_dec, parse_opt_dec, parse_pos_dec,
};
use crate::AppState;

type PoRow = (
    Uuid,
    String,
    Uuid,
    Uuid,
    NaiveDate,
    Decimal,
    Decimal,
    String,
    Option<NaiveDate>,
    String,
);

#[derive(Debug, Deserialize, ToSchema)]
pub struct PurchaseOrderItemInput {
    pub inventory_item_id: Uuid,
    pub qty_purchased: String,
    pub qty_base_received: String,
    pub pack_price: String,
    pub actual_total_cost: String,
    pub update_reference_cost: Option<bool>,
    pub lot_code: String,
    pub expiry_date: Option<NaiveDate>,
    pub storage_location_id: Uuid,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreatePurchaseRequest {
    pub outlet_id: Uuid,
    pub supplier_id: Uuid,
    pub purchase_date: NaiveDate,
    pub payment_status: String,
    pub paid_amount: Option<String>,
    pub payment_method_id: Option<Uuid>,
    pub due_date: Option<NaiveDate>,
    pub items: Vec<PurchaseOrderItemInput>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PurchaseOrderDto {
    pub id: Uuid,
    pub po_number: String,
    pub outlet_id: Uuid,
    pub supplier_id: Uuid,
    pub purchase_date: NaiveDate,
    pub total_amount: String,
    pub paid_amount: String,
    pub payment_status: String,
    pub due_date: Option<NaiveDate>,
    pub status: String,
}

fn map_po(r: PoRow) -> PurchaseOrderDto {
    PurchaseOrderDto {
        id: r.0,
        po_number: r.1,
        outlet_id: r.2,
        supplier_id: r.3,
        purchase_date: r.4,
        total_amount: r.5.to_string(),
        paid_amount: r.6.to_string(),
        payment_status: r.7,
        due_date: r.8,
        status: r.9,
    }
}

pub async fn list_purchases(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PurchaseOrderDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (p, pp, off) = normalize_pagination(&q);
    let (rows, tot): (Vec<PoRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM purchase_orders WHERE tenant_id=$1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<PoRow> = sqlx::query_as(
                "SELECT id, po_number, outlet_id, supplier_id, purchase_date, total_amount, \
                        paid_amount, payment_status::text, due_date, status::text \
                 FROM purchase_orders WHERE tenant_id=$1 AND deleted_at IS NULL \
                 ORDER BY purchase_date DESC, created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(ctx.tenant_id)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_po).collect(),
        page_meta(p, pp, tot),
        "Daftar pembelian bahan",
    )))
}

struct ParsedLine {
    item_id: Uuid,
    qty_purchased: Decimal,
    qty_base_received: Decimal,
    pack_price: Decimal,
    actual_total_cost: Decimal,
    actual_unit_cost: Decimal,
    update_ref: bool,
    lot_code: String,
    expiry_date: Option<NaiveDate>,
    storage_location_id: Uuid,
}

pub async fn create_purchase(
    State(st): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreatePurchaseRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PurchaseOrderDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem = require_idempotency_key(&headers)?;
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

    let mut total_amount = Decimal::ZERO;
    let mut parsed_lines = Vec::with_capacity(req.items.len());
    for it in &req.items {
        let qp = parse_pos_dec("qty_purchased", &it.qty_purchased)?;
        let qb = parse_pos_dec("qty_base_received", &it.qty_base_received)?;
        let pp = parse_non_neg_dec("pack_price", &it.pack_price)?;
        let cost = parse_non_neg_dec("actual_total_cost", &it.actual_total_cost)?;
        let lot_code = non_empty("lot_code", &it.lot_code)?;
        let unit_cost = round_scale4(cost / qb);
        total_amount += cost;
        parsed_lines.push(ParsedLine {
            item_id: it.inventory_item_id,
            qty_purchased: qp,
            qty_base_received: qb,
            pack_price: pp,
            actual_total_cost: cost,
            actual_unit_cost: unit_cost,
            update_ref: it.update_reference_cost.unwrap_or(true),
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

    let first_idem = format!("po:{idem}:0");
    let po_id = Uuid::now_v7();
    let po_hex = po_id.simple().to_string();
    let short_tag = po_hex[po_hex.len() - 8..].to_ascii_uppercase();
    let po_number = format!("PO-{}-{short_tag}", req.purchase_date.format("%Y%m%d"));
    let outlet_id = req.outlet_id;
    let pm_opt = req.payment_method_id;
    let idem_for_pay = idem.clone();
    let po_number_for_pay = po_number.clone();

    let (replayed, dto): (bool, PurchaseOrderDto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let existing: Option<(Option<Uuid>,)> = sqlx::query_as(
                "SELECT ref_id FROM stock_movements \
                 WHERE tenant_id=$1 AND idempotency_key=$2 AND ref_table='purchase_orders'",
            )
            .bind(ctx.tenant_id)
            .bind(&first_idem)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;

            if let Some((Some(existing_po_id),)) = existing {
                let row: PoRow = sqlx::query_as(
                    "SELECT id, po_number, outlet_id, supplier_id, purchase_date, total_amount, \
                            paid_amount, payment_status::text, due_date, status::text \
                     FROM purchase_orders WHERE id=$1 AND tenant_id=$2",
                )
                .bind(existing_po_id)
                .bind(ctx.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
                return Ok(((true, map_po(row)), tx));
            }

            let (today, _) = crate::services::order_service::tenant_local_now_in_tx(&mut tx, ctx.tenant_id).await?;
            for line in &parsed_lines {
                if let Some(exp) = line.expiry_date {
                    if exp < today {
                        return Err(AppError::validation(
                            "expiry_date",
                            "Tanggal kedaluwarsa pada pembelian baru tidak boleh sudah lewat (SP-02)",
                        ));
                    }
                }
            }

            if paid_amount > Decimal::ZERO {
                if let Some(pm_id) = pm_opt {
                    let pm_ok: Option<(Uuid,)> = sqlx::query_as(
                        "SELECT id FROM payment_methods WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                    )
                    .bind(pm_id)
                    .bind(ctx.tenant_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                    if pm_ok.is_none() {
                        return Err(AppError::NotFound("Metode pembayaran tidak ditemukan".to_owned()));
                    }
                }
            }

            let row: PoRow = sqlx::query_as(
                "INSERT INTO purchase_orders \
                    (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
                     total_amount, paid_amount, payment_status, due_date, status) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::purchase_payment_status,$10,\
                         'RECEIVED'::purchase_order_status) \
                 RETURNING id, po_number, outlet_id, supplier_id, purchase_date, total_amount, \
                           paid_amount, payment_status::text, due_date, status::text",
            )
            .bind(po_id)
            .bind(ctx.tenant_id)
            .bind(req.outlet_id)
            .bind(req.supplier_id)
            .bind(&po_number)
            .bind(req.purchase_date)
            .bind(total_amount)
            .bind(paid_amount)
            .bind(&pay_status)
            .bind(req.due_date)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            for (idx, line) in parsed_lines.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO purchase_order_items \
                        (id, tenant_id, purchase_order_id, inventory_item_id, qty_purchased, \
                         qty_base_received, pack_price, actual_total_cost, update_reference_cost, \
                         lot_code, expiry_date, storage_location_id) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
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
                .execute(&mut *tx)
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
                .bind(ctx.tenant_id)
                .bind(req.outlet_id)
                .bind(line.storage_location_id)
                .bind(line.item_id)
                .bind(&line.lot_code)
                .bind(po_id)
                .bind(line.expiry_date)
                .bind(line.qty_base_received)
                .bind(line.actual_total_cost)
                .bind(line.actual_unit_cost)
                .execute(&mut *tx)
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
                .bind(ctx.tenant_id)
                .bind(req.outlet_id)
                .bind(lot_id)
                .bind(line.item_id)
                .bind(line.qty_base_received)
                .bind(line.actual_total_cost)
                .bind(po_id)
                .bind(format!("po:{idem}:{idx}"))
                .bind(ctx.user.user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;

                if line.update_ref {
                    sqlx::query(
                        "UPDATE inventory_items SET reference_unit_cost=$3, updated_at=NOW() \
                         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                    )
                    .bind(line.item_id)
                    .bind(ctx.tenant_id)
                    .bind(line.actual_unit_cost)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                }
            }

            if paid_amount > Decimal::ZERO {
                let (ref_table, ref_id) = if let Some(pm_id) = pm_opt {
                    let pay_id = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO supplier_payments \
                            (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key) \
                         VALUES ($1,$2,$3,$4,$5,NOW(),$6) \
                         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
                    )
                    .bind(pay_id)
                    .bind(ctx.tenant_id)
                    .bind(po_id)
                    .bind(pm_id)
                    .bind(paid_amount)
                    .bind(format!("po:{idem_for_pay}:pay"))
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                    ("supplier_payments", pay_id)
                } else {
                    ("purchase_orders", po_id)
                };

                sqlx::query(
                    "INSERT INTO cash_ledger_entries \
                        (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
                         occurred_at, ref_table, ref_id, notes, idempotency_key) \
                     VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                             'SUPPLIER_PAYMENT'::cash_entry_kind,$4,NOW(),$5,$6,$7,$8) \
                     ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(req.outlet_id)
                .bind(paid_amount)
                .bind(ref_table)
                .bind(ref_id)
                .bind(format!("Pembayaran pembelian {po_number_for_pay}"))
                .bind(format!("po:{idem_for_pay}:cash"))
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }

            Ok(((false, map_po(row)), tx))
        },
    )
    .await?;

    if !replayed {
        invalidate_alerts_cache(&st.redis, ctx.tenant_id, Some(outlet_id)).await;
    }
    let status = if replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let msg = if replayed {
        "Pembelian sudah pernah dicatat (idempoten)"
    } else {
        "Pembelian dicatat dan lot FEFO diterbitkan"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}
