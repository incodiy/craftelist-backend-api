use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct OrderSeed<'a> {
    order_no: &'a str,
    shift_id: Option<Uuid>,
    order_type: &'a str,
    status: &'a str,
    pickup_offset_days: Option<i64>,
    variant_sku: &'a str,
    qty: &'a str,
    paid_amount: &'a str,
    deposit_liability: &'a str,
    pm_code: &'a str,
    payment_kind: &'a str,
    verification_status: &'a str,
    proof_asset_id: Option<Uuid>,
    void_reason_kind: Option<&'a str>,
}

async fn ensure_order(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    s: OrderSeed<'_>,
) -> AppResult<()> {
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM orders WHERE tenant_id=$1 AND order_no=$2")
            .bind(tctx.oven_tenant_id)
            .bind(s.order_no)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some((oid,)) = exists {
        let today = Utc::now().date_naive();
        if s.order_type == "PRE_ORDER"
            && matches!(
                s.status,
                "AWAITING_VERIFICATION" | "CONFIRMED" | "IN_PRODUCTION" | "READY"
            )
        {
            if let Some(off) = s.pickup_offset_days {
                let target_pickup = today + Duration::days(off);
                sqlx::query(
                    "UPDATE orders SET pickup_date = $3, updated_at = NOW() \
                     WHERE tenant_id=$1 AND id=$2 AND pickup_date < $4 \
                       AND status IN ('AWAITING_VERIFICATION','CONFIRMED','IN_PRODUCTION','READY')",
                )
                .bind(tctx.oven_tenant_id)
                .bind(oid)
                .bind(target_pickup)
                .bind(today)
                .execute(&mut **tx)
                .await?;
            }
        }
        // Refresh expired demo reservation TTL on SEED-PO-ORD-001 when still awaiting manual review.
        if s.order_no == "SEED-PO-ORD-001" && s.status == "AWAITING_VERIFICATION" {
            sqlx::query(
                "UPDATE orders SET reservation_expires_at = NOW() + INTERVAL '2 hours' \
                 WHERE tenant_id=$1 AND id=$2 AND status='AWAITING_VERIFICATION'::order_status \
                   AND (reservation_expires_at IS NULL OR reservation_expires_at < NOW())",
            )
            .bind(tctx.oven_tenant_id)
            .bind(oid)
            .execute(&mut **tx)
            .await?;
        }
        if let Some(pid) = s.proof_asset_id {
            sqlx::query(
                "UPDATE order_payments SET proof_asset_id=$3 \
                 WHERE tenant_id=$1 AND order_id=$2 AND proof_asset_id IS NULL",
            )
            .bind(tctx.oven_tenant_id)
            .bind(oid)
            .bind(pid)
            .execute(&mut **tx)
            .await?;
        }
        // Idempotently heal stale SEED-% COGS snapshots against linked inventory reference cost.
        if s.status != "PENDING_PAYMENT" && s.order_no.starts_with("SEED-") {
            sqlx::query(
                "UPDATE order_items oi \
                 SET unit_direct_cogs_snapshot = ROUND(COALESCE(ii.reference_unit_cost, 0), 4) \
                 FROM product_variants pv \
                 LEFT JOIN inventory_items ii ON ii.id = pv.linked_inventory_item_id AND ii.tenant_id = pv.tenant_id \
                 WHERE oi.tenant_id=$1 AND oi.order_id=$2 \
                   AND pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
                   AND oi.unit_direct_cogs_snapshot IS DISTINCT FROM ROUND(COALESCE(ii.reference_unit_cost, 0), 4)",
            )
            .bind(tctx.oven_tenant_id)
            .bind(oid)
            .execute(&mut **tx)
            .await?;
            sqlx::query(
                "UPDATE orders o \
                 SET total_direct_cogs_snapshot = COALESCE(( \
                     SELECT ROUND(SUM(oi.qty * oi.unit_direct_cogs_snapshot), 4) \
                     FROM order_items oi WHERE oi.tenant_id=o.tenant_id AND oi.order_id=o.id \
                 ), 0) \
                 WHERE o.tenant_id=$1 AND o.id=$2",
            )
            .bind(tctx.oven_tenant_id)
            .bind(oid)
            .execute(&mut **tx)
            .await?;
        }
        return Ok(());
    }

    let var: Option<(Uuid, String, Decimal, i32, Decimal)> = sqlx::query_as(
        "SELECT pv.id, pv.name, pv.selling_price, pv.po_quota_weight, \
                COALESCE(ii.reference_unit_cost, 0) \
         FROM product_variants pv \
         LEFT JOIN inventory_items ii ON ii.id = pv.linked_inventory_item_id \
         WHERE pv.tenant_id=$1 AND pv.sku_code=$2 AND pv.deleted_at IS NULL LIMIT 1",
    )
    .bind(tctx.oven_tenant_id)
    .bind(s.variant_sku)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((vid, vname, unit_price, quota_w, unit_cogs)) = var else {
        return Err(AppError::Internal(format!(
            "seed variant missing: {}",
            s.variant_sku
        )));
    };

    let pm: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tctx.oven_tenant_id)
    .bind(s.pm_code)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((pm_id,)) = pm else {
        return Err(AppError::Internal(format!(
            "seed payment method missing: {}",
            s.pm_code
        )));
    };

    let order_id = Uuid::now_v7();
    let qty_dec = dec(s.qty);
    let total = (unit_price * qty_dec).round_dp(4);
    let paid = dec(s.paid_amount);
    let dep = dec(s.deposit_liability);
    let today = Utc::now().date_naive();
    let pickup_date = s.pickup_offset_days.map(|d| today + Duration::days(d));
    let completed = s.status == "COMPLETED";
    let voided = s.status == "VOIDED";
    let res_exp = if s.order_type == "PRE_ORDER" && s.status == "AWAITING_VERIFICATION" {
        Some(Utc::now() + Duration::minutes(45))
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, cashier_shift_id, order_no, channel, order_type, \
             fulfillment_type, status, pickup_date, reservation_expires_at, \
             subtotal_amount, total_amount, paid_amount, deposit_liability_amount, \
             total_direct_cogs_snapshot, void_reason_kind, idempotency_key, completed_at, voided_at) \
         VALUES ($1,$2,$3,$4,$5,'WEB_POS'::order_channel,$6::order_type,\
                 'PICKUP'::order_fulfillment_type,$7::order_status,$8,$9,$10,$10,$11,$12,\
                 $13,$14::order_void_reason_kind,$15,\
                 CASE WHEN $16 THEN NOW() ELSE NULL END,\
                 CASE WHEN $17 THEN NOW() ELSE NULL END)",
    )
    .bind(order_id)
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(s.shift_id)
    .bind(s.order_no)
    .bind(s.order_type)
    .bind(s.status)
    .bind(pickup_date)
    .bind(res_exp)
    .bind(total)
    .bind(paid)
    .bind(dep)
    .bind((unit_cogs * qty_dec).round_dp(4))
    .bind(s.void_reason_kind)
    .bind(format!("seed-{}", s.order_no.to_ascii_lowercase()))
    .bind(completed)
    .bind(voided)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_items \
            (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
             qty, po_quota_weight_snapshot, unit_price_snapshot, unit_direct_cogs_snapshot, \
             line_total, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'Seed sample item')",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(order_id)
    .bind(vid)
    .bind(s.variant_sku)
    .bind(&vname)
    .bind(qty_dec)
    .bind(quota_w)
    .bind(unit_price)
    .bind(unit_cogs.round_dp(4))
    .bind(total)
    .execute(&mut **tx)
    .await?;

    let pay_amt = if paid > Decimal::ZERO {
        paid
    } else {
        (total * dec("0.5")).round_dp(4)
    };
    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, \
             amount, proof_asset_id, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,$5::order_payment_kind,$6::payment_verification_status,\
                 $7,$8,$9,NOW()) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(order_id)
    .bind(pm_id)
    .bind(s.payment_kind)
    .bind(s.verification_status)
    .bind(pay_amt)
    .bind(s.proof_asset_id)
    .bind(format!("seed-pay-{}", s.order_no.to_ascii_lowercase()))
    .execute(&mut **tx)
    .await?;

    Ok(())
}

pub async fn run_f5(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tctx_c = tctx.clone();
    with_tenant_tx(
        pool,
        tctx.oven_tenant_id,
        tctx.owner_id,
        move |mut tx| async move {
            let today = Utc::now().date_naive();

            let closed_exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM cashier_shifts WHERE tenant_id=$1 AND device_id='SEED-SHIFT-CLOSED' LIMIT 1",
            )
            .bind(tctx_c.oven_tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let closed_id = if let Some((id,)) = closed_exists {
                id
            } else {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO cashier_shifts \
                        (id, tenant_id, outlet_id, cashier_user_id, device_id, opened_at, \
                         opening_cash, closed_at, expected_cash, actual_counted_cash, \
                         cash_variance, status) \
                     VALUES ($1,$2,$3,$4,'SEED-SHIFT-CLOSED',NOW() - INTERVAL '1 day',200000,\
                             NOW() - INTERVAL '16 hours',255000,255000,0,'CLOSED'::cashier_shift_status)",
                )
                .bind(id)
                .bind(tctx_c.oven_tenant_id)
                .bind(tctx_c.out_pusat_id)
                .bind(tctx_c.owner_id)
                .execute(&mut *tx)
                .await?;
                id
            };

            let open_exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM cashier_shifts \
                 WHERE tenant_id=$1 AND outlet_id=$2 AND cashier_user_id=$3 AND status='OPEN' LIMIT 1",
            )
            .bind(tctx_c.oven_tenant_id)
            .bind(tctx_c.out_pusat_id)
            .bind(tctx_c.owner_id)
            .fetch_optional(&mut *tx)
            .await?;
            let open_id = if let Some((id,)) = open_exists {
                id
            } else {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO cashier_shifts \
                        (id, tenant_id, outlet_id, cashier_user_id, device_id, opened_at, \
                         opening_cash, status) \
                     VALUES ($1,$2,$3,$4,'SEED-SHIFT-OPEN',NOW(),300000,'OPEN'::cashier_shift_status)",
                )
                .bind(id)
                .bind(tctx_c.oven_tenant_id)
                .bind(tctx_c.out_pusat_id)
                .bind(tctx_c.owner_id)
                .execute(&mut *tx)
                .await?;
                id
            };

            for offset in 0..3_i64 {
                let target = today + Duration::days(offset);
                sqlx::query(
                    "INSERT INTO po_daily_quotas \
                        (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited) \
                     VALUES ($1,$2,$3,$4,40,0,0,FALSE,FALSE) \
                     ON CONFLICT (tenant_id, outlet_id, target_date) DO NOTHING",
                )
                .bind(Uuid::now_v7())
                .bind(tctx_c.oven_tenant_id)
                .bind(tctx_c.out_pusat_id)
                .bind(target)
                .execute(&mut *tx)
                .await?;
            }

            // Private payment proof asset for SEED-PO-ORD-001 (Invariant #4)
            let proof_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f501").unwrap();
            let proof_key = format!("private/{}/PAYMENT_PROOF/{proof_id}.png", tctx_c.oven_tenant_id);
            sqlx::query(
                "INSERT INTO private_assets \
                    (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes) \
                 VALUES ($1,$2,$3,'PAYMENT_PROOF'::private_asset_kind,'craftelist-private-assets',$4,'image/png',1024) \
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(proof_id)
            .bind(tctx_c.oven_tenant_id)
            .bind(tctx_c.owner_id)
            .bind(&proof_key)
            .execute(&mut *tx)
            .await?;

            ensure_order(
                &mut tx,
                &tctx_c,
                OrderSeed {
                    order_no: "SEED-POS-001",
                    shift_id: Some(closed_id),
                    order_type: "WALK_IN",
                    status: "COMPLETED",
                    pickup_offset_days: None,
                    variant_sku: "BCG-REG",
                    qty: "1",
                    paid_amount: "55000",
                    deposit_liability: "0",
                    pm_code: "TUNAI",
                    payment_kind: "FULL",
                    verification_status: "AUTO_VERIFIED",
                    proof_asset_id: None,
                    void_reason_kind: None,
                },
            )
            .await?;
            ensure_order(
                &mut tx,
                &tctx_c,
                OrderSeed {
                    order_no: "SEED-PO-ORD-001",
                    shift_id: Some(open_id),
                    order_type: "PRE_ORDER",
                    status: "AWAITING_VERIFICATION",
                    pickup_offset_days: Some(1),
                    variant_sku: "RSK-06",
                    qty: "2",
                    paid_amount: "0",
                    deposit_liability: "0",
                    pm_code: "TRF-BCA",
                    payment_kind: "DEPOSIT_DP",
                    verification_status: "PENDING_MANUAL",
                    proof_asset_id: Some(proof_id),
                    void_reason_kind: None,
                },
            )
            .await?;
            ensure_order(
                &mut tx,
                &tctx_c,
                OrderSeed {
                    order_no: "SEED-PO-ORD-002",
                    shift_id: Some(open_id),
                    order_type: "PRE_ORDER",
                    status: "CONFIRMED",
                    pickup_offset_days: Some(1),
                    variant_sku: "BCG-REG",
                    qty: "2",
                    paid_amount: "55000",
                    deposit_liability: "55000",
                    pm_code: "TUNAI",
                    payment_kind: "DEPOSIT_DP",
                    verification_status: "AUTO_VERIFIED",
                    proof_asset_id: None,
                    void_reason_kind: None,
                },
            )
            .await?;
            ensure_order(
                &mut tx,
                &tctx_c,
                OrderSeed {
                    order_no: "SEED-PO-ORD-003",
                    shift_id: Some(open_id),
                    order_type: "PRE_ORDER",
                    status: "READY",
                    pickup_offset_days: Some(2),
                    variant_sku: "RSK-12",
                    qty: "1",
                    paid_amount: "35000",
                    deposit_liability: "35000",
                    pm_code: "QRIS",
                    payment_kind: "DEPOSIT_DP",
                    verification_status: "AUTO_VERIFIED",
                    proof_asset_id: None,
                    void_reason_kind: None,
                },
            )
            .await?;
            ensure_order(
                &mut tx,
                &tctx_c,
                OrderSeed {
                    order_no: "SEED-POS-VOID-001",
                    shift_id: Some(closed_id),
                    order_type: "WALK_IN",
                    status: "VOIDED",
                    pickup_offset_days: None,
                    variant_sku: "CRB-01",
                    qty: "1",
                    paid_amount: "0",
                    deposit_liability: "0",
                    pm_code: "TUNAI",
                    payment_kind: "FULL",
                    verification_status: "AUTO_VERIFIED",
                    proof_asset_id: None,
                    void_reason_kind: Some("INPUT_ERROR_UNHANDLED"),
                },
            )
            .await?;

            crate::f5_queue_couriers::seed_couriers_and_today_queue(&mut tx, &tctx_c, open_id).await?;
            craftelist_api::services::po_quota_service::reconcile_po_quotas_in_tx(
                &mut tx,
                tctx_c.oven_tenant_id,
                None,
            )
            .await?;
            Ok(((), tx))
        },
    )
    .await
}
