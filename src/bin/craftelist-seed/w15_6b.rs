use chrono::{Duration, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::error::AppResult;
use craftelist_api::services::capex_service::{create_capex_in_tx, CreateCapexRequest};

use crate::f1_f2::SeedTenantContext;

fn dec(v: &str) -> Decimal {
    v.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct CapexSeed<'a> {
    outlet_id: Option<Uuid>,
    name: &'a str,
    days_ago: i64,
    cost: &'a str,
    target_months: i32,
    idem_key: &'a str,
}

async fn ensure_capex_seed(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    s: CapexSeed<'_>,
) -> AppResult<()> {
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM capex_assets WHERE tenant_id=$1 AND name=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(s.name)
    .fetch_optional(&mut **tx)
    .await?;
    if exists.is_some() {
        return Ok(());
    }
    let purchase_date = (Utc::now() - Duration::days(s.days_ago)).date_naive();
    create_capex_in_tx(
        tx,
        tenant_id,
        Some(s.idem_key),
        &CreateCapexRequest {
            outlet_id: s.outlet_id,
            name: s.name.to_owned(),
            purchase_date,
            acquisition_cost: dec(s.cost),
            target_payback_months: Some(s.target_months),
            notes: Some("Data demo investasi peralatan produksi Wave 1.5".to_owned()),
            record_cash_out: Some(true),
        },
    )
    .await?;
    Ok(())
}

async fn ensure_promo_seed(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    code: &str,
    promo_type: &str,
    discount_value: &str,
    min_order_amount: &str,
    quota_total: i32,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM promotions WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((pid,)) = existing {
        return Ok(pid);
    }
    let pid = Uuid::now_v7();
    let valid_from = Utc::now() - Duration::days(7);
    let valid_until = Utc::now() + Duration::days(60);
    sqlx::query(
        "INSERT INTO promotions \
            (id, tenant_id, code, promo_type, discount_value, min_order_amount, \
             quota_total, quota_used, valid_from, valid_until, is_active) \
         VALUES ($1,$2,$3,$4::promo_type,$5,$6,$7,0,$8,$9,TRUE)",
    )
    .bind(pid)
    .bind(tenant_id)
    .bind(code)
    .bind(promo_type)
    .bind(round_scale4(dec(discount_value)))
    .bind(round_scale4(dec(min_order_amount)))
    .bind(quota_total)
    .bind(valid_from)
    .bind(valid_until)
    .execute(&mut **tx)
    .await?;
    Ok(pid)
}

async fn ensure_today_promo_order(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    hemat10_id: Uuid,
) -> AppResult<()> {
    let tenant_id = tctx.oven_tenant_id;
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM orders WHERE tenant_id=$1 AND order_no='SEED-POS-PROMO-001' LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    if exists.is_some() {
        return Ok(());
    }

    let var: Option<(Uuid, String, String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT pv.id, pv.sku_code, pv.name, pv.selling_price, ii.reference_unit_cost \
         FROM product_variants pv \
         JOIN inventory_items ii ON ii.id = pv.linked_inventory_item_id \
         WHERE pv.tenant_id=$1 AND pv.deleted_at IS NULL AND pv.is_active=TRUE \
         ORDER BY pv.selling_price DESC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((var_id, sku, vname, sell_price, unit_cogs)) = var else {
        return Ok(());
    };

    let pm_cash: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND channel_type='CASH'::payment_channel_type AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((pm_id,)) = pm_cash else {
        return Ok(());
    };

    let qty = dec("2");
    let subtotal = round_scale4(sell_price * qty);
    let discount = round_scale4(subtotal * dec("10") / dec("100"));
    let total = round_scale4(subtotal - discount);
    let total_cogs = round_scale4(unit_cogs * qty);
    let order_id = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, status, \
             subtotal_amount, discount_amount, tax_amount, service_charge_amount, delivery_fee_amount, \
             total_amount, paid_amount, deposit_liability_amount, total_direct_cogs_snapshot, \
             notes, idempotency_key, completed_at) \
         VALUES ($1,$2,$3,'SEED-POS-PROMO-001','WEB_POS'::order_channel,'WALK_IN'::order_type,\
                 'PICKUP'::order_fulfillment_type,'COMPLETED'::order_status,\
                 $4,$5,0,0,0,$6,$6,0,$7,'Transaksi promo demo HEMAT10','seed-w15-ord-promo-001',NOW())",
    )
    .bind(order_id)
    .bind(tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(subtotal)
    .bind(discount)
    .bind(total)
    .bind(total_cogs)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_items \
            (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, qty, \
             po_quota_weight_snapshot, unit_price_snapshot, unit_direct_cogs_snapshot, line_total) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,1,$8,$9,$10)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(order_id)
    .bind(var_id)
    .bind(&sku)
    .bind(&vname)
    .bind(qty)
    .bind(sell_price)
    .bind(unit_cogs)
    .bind(subtotal)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, \
             amount, paid_at, idempotency_key) \
         VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                 $5,NOW(),'seed-w15-pay-promo-001')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(order_id)
    .bind(pm_id)
    .bind(total)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "UPDATE promotions SET quota_used = quota_used + 1, updated_at = NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(hemat10_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Seeds Phase 6 Task `6b` demo data idempotently (`PRD-F-18`, `PRD-F-19`, `PRD-F-21`, `PRD-F-22`).
pub async fn run_w15_6b(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let oven_tid = tctx.oven_tenant_id;
    let owner_uid = tctx.owner_id;
    let tctx_clone = tctx.clone();

    // 1. Oven Ibu: 2 CapEx assets + 3 active promos + 1 discounted completed order today
    with_tenant_tx(pool, oven_tid, owner_uid, move |mut tx| async move {
        let out_dago: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE tenant_id=$1 AND code='OUT-BDG-02' AND deleted_at IS NULL LIMIT 1",
        )
        .bind(oven_tid)
        .fetch_optional(&mut *tx)
        .await?;

        ensure_capex_seed(
            &mut tx,
            oven_tid,
            CapexSeed {
                outlet_id: Some(tctx_clone.out_pusat_id),
                name: "Oven Deck Gas 2 Loyang Otomatis",
                days_ago: 45,
                cost: "18500000",
                target_months: 12,
                idem_key: "seed-w15-capex-001",
            },
        )
        .await?;
        ensure_capex_seed(
            &mut tx,
            oven_tid,
            CapexSeed {
                outlet_id: out_dago.map(|r| r.0),
                name: "Planetary Mixer Heavy Duty 20L",
                days_ago: 20,
                cost: "9200000",
                target_months: 10,
                idem_key: "seed-w15-capex-002",
            },
        )
        .await?;

        let hemat10_id = ensure_promo_seed(
            &mut tx, oven_tid, "HEMAT10", "PERCENT", "10", "50000", 100,
        )
        .await?;
        ensure_promo_seed(
            &mut tx,
            oven_tid,
            "POTONG15K",
            "FIXED_AMOUNT",
            "15000",
            "100000",
            50,
        )
        .await?;
        ensure_promo_seed(
            &mut tx,
            oven_tid,
            "HAMPERSDUO",
            "BUNDLE",
            "12000",
            "80000",
            30,
        )
        .await?;

        ensure_today_promo_order(&mut tx, &tctx_clone, hemat10_id).await?;
        Ok(((), tx))
    })
    .await?;

    // 2. Roti Nusantara (Tenant 2): enable PB1 10% + Service Charge 5% demo (PRD-F-19)
    let roti_row: Option<(Uuid, Uuid)> = with_auth_tx(pool, |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT id, owner_user_id FROM tenants WHERE slug='roti-nusantara' AND deleted_at IS NULL LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        Ok((r, tx))
    })
    .await?;
    if let Some((roti_tid, roti_owner)) = roti_row {
        with_tenant_tx(pool, roti_tid, roti_owner, move |mut tx| async move {
            sqlx::query(
                "UPDATE tenants \
                 SET tax_enabled=TRUE, tax_rate_pct=10.0000, service_charge_pct=5.0000, updated_at=NOW() \
                 WHERE id=$1 AND deleted_at IS NULL",
            )
            .bind(roti_tid)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        })
        .await?;
    }

    Ok(())
}
