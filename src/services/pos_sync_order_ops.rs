use chrono::{DateTime, Utc};
use craftelist_core::{round_scale4, OrderPricingInput};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::order_dto::OrderItemInput;
use crate::services::order_lines_service::{insert_order_items_in_tx, LineInsertCtx};
use crate::services::order_service::{generate_order_no, tenant_local_now_in_tx};
use crate::services::pos_sync_types::{
    PosSyncEventInput, SyncOrderItemPayload, SyncOrderLocalVoidPayload, SyncOrderSalePayload,
};
use crate::services::promotion_service::redeem_promo_and_price_order_in_tx;
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

pub async fn handle_order_sale(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    actor_id: Uuid,
    ev: &PosSyncEventInput,
) -> AppResult<(Option<Uuid>, &'static str, Option<String>)> {
    let p: SyncOrderSalePayload = serde_json::from_value(ev.payload.clone())
        .map_err(|e| AppError::validation("payload", format!("ORDER_SALE tidak valid: {e}")))?;
    if p.items.is_empty() {
        return Err(AppError::validation(
            "payload.items",
            "ORDER_SALE wajib memiliki minimal 1 item",
        ));
    }

    let channel = p
        .channel
        .as_deref()
        .unwrap_or("DESKTOP_POS")
        .trim()
        .to_ascii_uppercase();
    let order_type = p
        .order_type
        .as_deref()
        .unwrap_or("WALK_IN")
        .trim()
        .to_ascii_uppercase();
    let fulfillment = p
        .fulfillment_type
        .as_deref()
        .unwrap_or("PICKUP")
        .trim()
        .to_ascii_uppercase();
    let order_id = Uuid::now_v7();
    let order_no = generate_order_no("POS", order_id);
    let idem_key = format!("sync:{}", ev.client_event_id);
    let notes = p.notes.as_deref().map(|s| ammonia::clean(s.trim()));
    let created_at = p.created_at.unwrap_or_else(Utc::now);

    let (tax_enabled, tax_pct, svc_pct): (bool, Decimal, Decimal) = sqlx::query_as(
        "SELECT tax_enabled, tax_rate_pct, service_charge_pct FROM tenants WHERE id=$1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;

    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, cashier_shift_id, customer_id, notes, order_no, \
             local_receipt_seq, channel, order_type, fulfillment_type, status, pickup_date, \
             offline_created, offline_stock_conflict, client_event_id, idempotency_key, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::order_channel,$10::order_type,\
                 $11::order_fulfillment_type,'PENDING_PAYMENT'::order_status,$12,\
                 TRUE,FALSE,$13,$14,$15)",
    )
    .bind(order_id)
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(p.cashier_shift_id)
    .bind(p.customer_id)
    .bind(&notes)
    .bind(&order_no)
    .bind(ev.local_receipt_seq)
    .bind(&channel)
    .bind(&order_type)
    .bind(&fulfillment)
    .bind(p.pickup_date)
    .bind(ev.client_event_id)
    .bind(&idem_key)
    .bind(created_at)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let item_inputs: Vec<OrderItemInput> = p
        .items
        .iter()
        .map(|it| OrderItemInput {
            product_variant_id: it.product_variant_id,
            qty: it.qty.clone(),
            modifier_ids: it.modifier_ids.clone(),
            notes: it.notes.clone(),
        })
        .collect();

    sqlx::query("SAVEPOINT sp_pos_fefo")
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

    let fefo_try = insert_order_items_in_tx(
        tx,
        LineInsertCtx {
            tenant_id,
            outlet_id,
            user_id: Some(actor_id),
            order_id,
            order_type: &order_type,
            idem_key: &idem_key,
            today,
        },
        &item_inputs,
    )
    .await;

    let (subtotal, direct_cogs, total_item_qty, conflict_detail) = match fefo_try {
        Ok(sum) => {
            sqlx::query("RELEASE SAVEPOINT sp_pos_fefo")
                .execute(&mut **tx)
                .await
                .map_err(map_db_err)?;
            (
                sum.subtotal,
                sum.total_direct_cogs,
                sum.total_item_qty,
                None,
            )
        }
        Err(AppError::Conflict(msg)) => {
            sqlx::query("ROLLBACK TO SAVEPOINT sp_pos_fefo")
                .execute(&mut **tx)
                .await
                .map_err(map_db_err)?;
            sqlx::query("RELEASE SAVEPOINT sp_pos_fefo")
                .execute(&mut **tx)
                .await
                .map_err(map_db_err)?;
            let (sub, qty_sum) =
                insert_items_without_fefo(tx, tenant_id, order_id, &p.items).await?;
            (sub, Decimal::ZERO, qty_sum, Some(format!("SP-01: {msg}")))
        }
        Err(other) => return Err(other),
    };

    let item_qtys: Vec<(Uuid, Decimal)> = item_inputs
        .iter()
        .filter_map(|i| i.qty.trim().parse::<Decimal>().ok().map(|q| (i.product_variant_id, q)))
        .collect();
    let redeemed = redeem_promo_and_price_order_in_tx(
        tx,
        crate::services::promotion_service::PromoRedeemCtx {
            tenant_id,
            order_id,
            order_outlet_id: outlet_id,
            customer_id: None,
            channel: "POS",
            promo_code: p.promo_code.as_deref(),
            total_item_qty,
            item_qtys: &item_qtys,
            cogs_snapshot: direct_cogs,
            pricing_input: OrderPricingInput {
                subtotal,
                delivery_fee: Decimal::ZERO,
                tax_enabled,
                tax_rate_pct: tax_pct,
                service_charge_pct: svc_pct,
            },
        },
    )
    .await?;
    let pricing = redeemed.pricing;

    let mut paid_total = Decimal::ZERO;
    for (idx, pay) in p.payments.iter().enumerate() {
        let amt = round_scale4(parse_pos_dec("payments.amount", &pay.amount)?);
        let paid_at: DateTime<Utc> = pay.paid_at.unwrap_or(created_at);
        paid_total += amt;
        sqlx::query(
            "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, \
                 amount, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,\
                     'AUTO_VERIFIED'::payment_verification_status,$5,$6,$7)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(order_id)
        .bind(pay.payment_method_id)
        .bind(amt)
        .bind(format!("{idem_key}:pay:{idx}"))
        .bind(paid_at)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    let is_paid = paid_total >= pricing.total_amount && pricing.total_amount >= Decimal::ZERO;
    let status = if is_paid && !p.payments.is_empty() {
        "COMPLETED"
    } else {
        "PENDING_PAYMENT"
    };
    let completed_at = if status == "COMPLETED" {
        Some(created_at)
    } else {
        None
    };

    sqlx::query(
        "UPDATE orders \
         SET subtotal_amount=$3, discount_amount=$4, tax_amount=$5, service_charge_amount=$6, \
             total_amount=$7, paid_amount=$8, total_direct_cogs_snapshot=$9, \
             offline_stock_conflict=$10, status=$11::order_status, completed_at=$12, \
             promotion_id=$13, promo_code_snapshot=$14, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(order_id)
    .bind(tenant_id)
    .bind(pricing.subtotal_amount)
    .bind(pricing.discount_amount)
    .bind(pricing.tax_amount)
    .bind(pricing.service_charge_amount)
    .bind(pricing.total_amount)
    .bind(round_scale4(paid_total))
    .bind(round_scale4(direct_cogs))
    .bind(conflict_detail.is_some())
    .bind(status)
    .bind(completed_at)
    .bind(redeemed.promotion_id)
    .bind(&redeemed.promo_code_snapshot)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let sync_status = if conflict_detail.is_some() {
        "APPLIED_WITH_CONFLICT"
    } else {
        "APPLIED"
    };
    Ok((Some(order_id), sync_status, conflict_detail))
}

async fn insert_items_without_fefo(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
    items: &[SyncOrderItemPayload],
) -> AppResult<(Decimal, Decimal)> {
    let mut subtotal = Decimal::ZERO;
    let mut qty_sum = Decimal::ZERO;
    for it in items {
        let qty = round_scale4(parse_pos_dec("items.qty", &it.qty)?);
        qty_sum += qty;
        let var: Option<(String, String, i32, Decimal)> = sqlx::query_as(
            "SELECT sku_code, name, po_quota_weight, selling_price \
             FROM product_variants WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(it.product_variant_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((sku, vname, qw, price)) = var else {
            return Err(AppError::NotFound(
                "Varian produk tidak ditemukan".to_owned(),
            ));
        };
        let line_total = round_scale4(price * qty);
        subtotal += line_total;
        sqlx::query(
            "INSERT INTO order_items \
                (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
                 qty, po_quota_weight_snapshot, unit_price_snapshot, unit_direct_cogs_snapshot, \
                 line_total, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,0,$10,$11)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(order_id)
        .bind(it.product_variant_id)
        .bind(&sku)
        .bind(&vname)
        .bind(qty)
        .bind(qw)
        .bind(price)
        .bind(line_total)
        .bind(it.notes.as_deref().map(|s| ammonia::clean(s.trim())))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok((round_scale4(subtotal), round_scale4(qty_sum)))
}

pub async fn handle_local_void(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    ev: &PosSyncEventInput,
) -> AppResult<(Option<Uuid>, &'static str, Option<String>)> {
    let p: SyncOrderLocalVoidPayload =
        serde_json::from_value(ev.payload.clone()).unwrap_or(SyncOrderLocalVoidPayload {
            paired_sale_client_id: None,
            reason_notes: None,
            voided_at: None,
        });
    let paired_cid = ev.paired_sale_client_id.or(p.paired_sale_client_id);
    let Some(sale_cid) = paired_cid else {
        return Ok((
            None,
            "APPLIED_WITH_CONFLICT",
            Some("ORDER_LOCAL_VOID tidak menyertakan paired_sale_client_id".to_owned()),
        ));
    };

    let orig: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, cashier_shift_id FROM orders \
         WHERE tenant_id=$1 AND client_event_id=$2 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(sale_cid)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((orig_id, shift_id)) = orig else {
        return Ok((
            None,
            "APPLIED_WITH_CONFLICT",
            Some(format!(
                "Order asal untuk paired_sale_client_id={sale_cid} belum ditemukan"
            )),
        ));
    };

    let voided_at = p.voided_at.unwrap_or_else(Utc::now);
    sqlx::query(
        "UPDATE orders \
         SET status='VOIDED'::order_status, \
             void_reason_kind='INPUT_ERROR_UNHANDLED'::order_void_reason_kind, \
             voided_at=$3, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(orig_id)
    .bind(tenant_id)
    .bind(voided_at)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let void_order_id = Uuid::now_v7();
    let void_no = generate_order_no("VOID", void_order_id);
    let notes = p.reason_notes.as_deref().map(|s| ammonia::clean(s.trim()));
    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, cashier_shift_id, notes, order_no, local_receipt_seq, \
             channel, order_type, fulfillment_type, status, void_reason_kind, voided_at, \
             offline_created, offline_stock_conflict, voided_order_id, client_event_id, \
             idempotency_key) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,'DESKTOP_POS'::order_channel,'WALK_IN'::order_type,\
                 'PICKUP'::order_fulfillment_type,'VOIDED'::order_status,\
                 'INPUT_ERROR_UNHANDLED'::order_void_reason_kind,$8,TRUE,FALSE,$9,$10,$11)",
    )
    .bind(void_order_id)
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(shift_id)
    .bind(&notes)
    .bind(&void_no)
    .bind(ev.local_receipt_seq)
    .bind(voided_at)
    .bind(orig_id)
    .bind(ev.client_event_id)
    .bind(format!("sync-void:{}", ev.client_event_id))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((Some(void_order_id), "APPLIED", None))
}
