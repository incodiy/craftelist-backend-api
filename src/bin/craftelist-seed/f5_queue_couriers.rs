use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::error::AppResult;

use crate::f1_f2::SeedTenantContext;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

/// Seeds Dynamic Master #11 demo couriers and 3 active queue orders dated TODAY
/// so `/pos/queue` renders live non-empty data immediately after seeding.
pub async fn seed_couriers_and_today_queue(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    open_shift_id: Uuid,
) -> AppResult<()> {
    let today = Utc::now().date_naive();

    let couriers = [
        (
            "01960000-0000-7000-8000-00000000f521",
            None::<Uuid>,
            "KUR-INT",
            "Kurir Internal Toko",
            "INTERNAL",
            "12000",
            35,
            Some("Budi Santoso"),
            Some("081298765432"),
            Some("Motor Box • D 4210 ZB"),
        ),
        (
            "01960000-0000-7000-8000-00000000f522",
            Some(tctx.out_pusat_id),
            "GOSEND",
            "GoSend Instant",
            "INSTANT_APP",
            "18000",
            40,
            None,
            None,
            Some("Booking via Aplikasi"),
        ),
    ];
    for (cid_s, oid, code, name, kind, fee, est, cname, cphone, veh) in couriers {
        let cid = Uuid::parse_str(cid_s).unwrap();
        sqlx::query(
            "INSERT INTO couriers \
                (id, tenant_id, outlet_id, code, name, courier_kind, default_fee, \
                 estimated_minutes, contact_name, contact_phone, vehicle_info, is_active) \
             VALUES ($1,$2,$3,$4,$5,$6::courier_kind_enum,$7,$8,$9,$10,$11,TRUE) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(cid)
        .bind(tctx.oven_tenant_id)
        .bind(oid)
        .bind(code)
        .bind(name)
        .bind(kind)
        .bind(dec(fee))
        .bind(est)
        .bind(cname)
        .bind(cphone)
        .bind(veh)
        .execute(&mut **tx)
        .await?;
    }

    let queue_defs = [
        (
            "01960000-0000-7000-8000-00000000f531",
            "SEED-Q-A001",
            "WALK_IN",
            "IN_PRODUCTION",
            "A",
            1,
            "BCG-REG",
            12_i64,
        ),
        (
            "01960000-0000-7000-8000-00000000f532",
            "SEED-Q-A002",
            "WALK_IN",
            "READY",
            "A",
            2,
            "RSK-06",
            0_i64,
        ),
        (
            "01960000-0000-7000-8000-00000000f533",
            "SEED-Q-P001",
            "PRE_ORDER",
            "IN_PRODUCTION",
            "P",
            1,
            "CRB-01",
            90_i64,
        ),
    ];
    for (oid_s, ono, otype, st, pfx, qno, sku, eta_mins) in queue_defs {
        let oid = Uuid::parse_str(oid_s).unwrap();
        let eta = (eta_mins > 0).then(|| Utc::now() + Duration::minutes(eta_mins));
        let exists: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM orders WHERE id=$1 AND tenant_id=$2")
                .bind(oid)
                .bind(tctx.oven_tenant_id)
                .fetch_optional(&mut **tx)
                .await?;
        if exists.is_some() {
            sqlx::query(
                "UPDATE orders SET created_at=NOW(), status=$3::order_status, \
                 queue_prefix=$4, queue_no=$5, estimated_ready_at=$6, \
                 production_start_date=CASE WHEN order_type='PRE_ORDER' AND production_start_date < CURRENT_DATE THEN (NOW() AT TIME ZONE 'Asia/Jakarta')::date + 2 ELSE production_start_date END, \
                 serving_at=CASE WHEN order_type='PRE_ORDER' AND serving_at < NOW() THEN NOW() + INTERVAL '3 days' ELSE serving_at END \
                 WHERE id=$1 AND tenant_id=$2 AND order_no LIKE 'SEED-Q-%'",
            )
            .bind(oid)
            .bind(tctx.oven_tenant_id)
            .bind(st)
            .bind(pfx)
            .bind(qno)
            .bind(eta)
            .execute(&mut **tx)
            .await?;
        } else {
            let var: Option<(Uuid, String, Decimal, i32)> = sqlx::query_as(
                "SELECT id, name, selling_price, po_quota_weight FROM product_variants \
                 WHERE tenant_id=$1 AND sku_code=$2 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tctx.oven_tenant_id)
            .bind(sku)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some((vid, vname, price, qw)) = var {
                let pstart = (otype == "PRE_ORDER").then_some(today);
                let pserv = (otype == "PRE_ORDER").then(|| Utc::now() + Duration::hours(4));
                sqlx::query(
                    "INSERT INTO orders \
                        (id, tenant_id, outlet_id, cashier_shift_id, order_no, channel, \
                         order_type, fulfillment_type, status, pickup_date, production_start_date, \
                         serving_at, subtotal_amount, total_amount, paid_amount, \
                         queue_prefix, queue_no, estimated_ready_at, idempotency_key) \
                     VALUES ($1,$2,$3,$4,$5,'WEB_POS'::order_channel,$6::order_type,\
                             'PICKUP'::order_fulfillment_type,$7::order_status,$8,$9,$10,\
                             $11,$11,$11,$12,$13,$14,$15) ON CONFLICT (id) DO NOTHING",
                )
                .bind(oid)
                .bind(tctx.oven_tenant_id)
                .bind(tctx.out_pusat_id)
                .bind(open_shift_id)
                .bind(ono)
                .bind(otype)
                .bind(st)
                .bind(today)
                .bind(pstart)
                .bind(pserv)
                .bind(price)
                .bind(pfx)
                .bind(qno)
                .bind(eta)
                .bind(format!("seed-q-{}", ono.to_ascii_lowercase()))
                .execute(&mut **tx)
                .await?;
                sqlx::query(
                    "INSERT INTO order_items \
                        (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
                         qty, po_quota_weight_snapshot, unit_price_snapshot, line_total) \
                     VALUES ($1,$2,$3,$4,$5,$6,1,$7,$8,$8) ON CONFLICT DO NOTHING",
                )
                .bind(Uuid::now_v7())
                .bind(tctx.oven_tenant_id)
                .bind(oid)
                .bind(vid)
                .bind(sku)
                .bind(&vname)
                .bind(qw)
                .bind(price)
                .execute(&mut **tx)
                .await?;
            }
        }
        sqlx::query(
            "INSERT INTO outlet_daily_queue_counters (id, tenant_id, outlet_id, queue_date, prefix, last_no) \
             VALUES ($1,$2,$3,$4,$5,$6) \
             ON CONFLICT (tenant_id, outlet_id, queue_date, prefix) \
             DO UPDATE SET last_no = GREATEST(outlet_daily_queue_counters.last_no, EXCLUDED.last_no)",
        )
        .bind(Uuid::now_v7())
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(today)
        .bind(pfx)
        .bind(qno)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
