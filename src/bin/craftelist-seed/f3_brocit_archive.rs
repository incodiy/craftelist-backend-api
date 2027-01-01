//! Idempotent BROCIT_SYSTEM_v2.1.xlsx historical archive seeder for `oven-ibu` (Enh-22):
//! 12 `ARSIP` purchase orders (Rp 401.000, no 2023 lots), 16 real CapEx assets (Rp 16.779.520),
//! 3 sales orders (Rp 505.000), and 2 cash ledger entries (BISNIS Rp 22.000, PRIBADI Rp 74.200).

use chrono::{NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;
use craftelist_api::services::capex_service::{create_capex_in_tx, CreateCapexRequest};

use crate::f1_f2::SeedTenantContext;

fn dec(v: &str) -> Decimal {
    v.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).expect("valid brocit date")
}

async fn ensure_supplier(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    code: &str,
    name: &str,
) -> AppResult<Uuid> {
    sqlx::query(
        "INSERT INTO suppliers (id, tenant_id, code, name, default_payment_terms_days) \
         VALUES ($1,$2,$3,$4,0) \
         ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(code).bind(name)
    .execute(&mut **tx).await?;
    let (sid,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM suppliers WHERE tenant_id=$1 AND code=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(code).fetch_one(&mut **tx).await?;
    Ok(sid)
}

async fn ensure_expense_category(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    code: &str,
    name: &str,
    alloc: &str,
) -> AppResult<Uuid> {
    let ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM expense_categories WHERE tenant_id=$1 AND (code=$2 OR UPPER(name)=UPPER($3)) AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(code).bind(name).fetch_optional(&mut **tx).await?;
    if let Some((id,)) = ex {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,TRUE)",
    )
    .bind(id).bind(tid).bind(code).bind(name).bind(alloc)
    .execute(&mut **tx).await?;
    Ok(id)
}

async fn ensure_customer(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    display_name: &str,
    note: &str,
) -> AppResult<Uuid> {
    let ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM tenant_customers WHERE tenant_id=$1 AND display_name=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(display_name).fetch_optional(&mut **tx).await?;
    if let Some((id,)) = ex {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant_customers (id, tenant_id, display_name, notes) VALUES ($1,$2,$3,$4)",
    )
    .bind(id).bind(tid).bind(display_name).bind(note)
    .execute(&mut **tx).await?;
    Ok(id)
}

struct ArsipPo<'a> {
    po_no: &'a str,
    date: NaiveDate,
    sku: &'a str,
    supplier_code: &'a str,
    supplier_name: &'a str,
    qty_pack: &'a str,
    pack_size: &'a str,
    pack_price: &'a str,
    note_label: &'a str,
}

struct BrocitOrder<'a> {
    order_no: &'a str,
    date: NaiveDate,
    customer: &'a str,
    order_type: &'a str,
    status: &'a str,
    sku: &'a str,
    qty: &'a str,
    unit_price: &'a str,
    paid: &'a str,
    note: &'a str,
}

async fn seed_arsip_pos(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let rows = [
        ArsipPo { po_no: "ARSIP-BROCIT-01", date: d(2023, 8, 30), sku: "BHN-04", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "2", pack_size: "200", pack_price: "10000", note_label: "Blueband" },
        ArsipPo { po_no: "ARSIP-BROCIT-02", date: d(2023, 8, 30), sku: "BHN-13", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "2", pack_size: "250", pack_price: "15000", note_label: "Prochiz repack" },
        ArsipPo { po_no: "ARSIP-BROCIT-03", date: d(2023, 9, 3), sku: "BHN-04", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "2", pack_size: "200", pack_price: "9000", note_label: "Blueband" },
        ArsipPo { po_no: "ARSIP-BROCIT-04", date: d(2023, 9, 3), sku: "BHN-04", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "2", pack_size: "200", pack_price: "9000", note_label: "Royal Palmia" },
        ArsipPo { po_no: "ARSIP-BROCIT-05", date: d(2023, 9, 3), sku: "BHN-14", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "1", pack_size: "2000", pack_price: "105000", note_label: "Prochiz 2kg" },
        ArsipPo { po_no: "ARSIP-BROCIT-06", date: d(2023, 9, 3), sku: "BHN-08", supplier_code: "SUP-01", supplier_name: "PT Bogasari Distributor", qty_pack: "2", pack_size: "1000", pack_price: "15000", note_label: "Segitiga Biru" },
        ArsipPo { po_no: "ARSIP-BROCIT-07", date: d(2023, 9, 7), sku: "BHN-04", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "1", pack_size: "200", pack_price: "9000", note_label: "Margarin arsip" },
        ArsipPo { po_no: "ARSIP-BROCIT-08", date: d(2023, 9, 7), sku: "BHN-10", supplier_code: "SUP-02", supplier_name: "CV Cokelat Nusantara", qty_pack: "1", pack_size: "165", pack_price: "38000", note_label: "Van Houten 165g" },
        ArsipPo { po_no: "ARSIP-BROCIT-09", date: d(2023, 9, 7), sku: "BHN-01", supplier_code: "SUP-DONA", supplier_name: "TK. DONA CILANGKAP", qty_pack: "1", pack_size: "250", pack_price: "21000", note_label: "DCC Colatta 250g" },
        ArsipPo { po_no: "ARSIP-BROCIT-10", date: d(2023, 10, 12), sku: "BHN-10", supplier_code: "SUP-02", supplier_name: "CV Cokelat Nusantara", qty_pack: "1", pack_size: "165", pack_price: "38000", note_label: "Van Houten 165g" },
        ArsipPo { po_no: "ARSIP-BROCIT-11", date: d(2023, 10, 12), sku: "BHN-04", supplier_code: "SUP-03", supplier_name: "Toko Bahan Kue Prima", qty_pack: "2", pack_size: "200", pack_price: "9500", note_label: "Royal Palmia" },
        ArsipPo { po_no: "ARSIP-BROCIT-12", date: d(2024, 1, 26), sku: "BHN-11", supplier_code: "SUP-02", supplier_name: "CV Cokelat Nusantara", qty_pack: "1", pack_size: "500", pack_price: "55000", note_label: "Bensdorp repack" },
    ];
    for r in rows {
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM purchase_orders WHERE tenant_id=$1 AND po_number=$2 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(r.po_no).fetch_optional(&mut **tx).await?;
        if exists.is_some() {
            continue;
        }
        let sid = ensure_supplier(tx, tid, r.supplier_code, r.supplier_name).await?;
        let (item_id,): (Uuid,) = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(r.sku).fetch_one(&mut **tx).await?;
        let qp = dec(r.qty_pack);
        let pp = dec(r.pack_price);
        let total = (qp * pp).round_dp(4);
        let qty_base = (qp * dec(r.pack_size)).round_dp(4);
        let po_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO purchase_orders \
             (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
              total_amount, paid_amount, payment_status, status) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$7,'LUNAS'::purchase_payment_status,'RECEIVED'::purchase_order_status)",
        )
        .bind(po_id).bind(tid).bind(tctx.out_pusat_id).bind(sid).bind(r.po_no).bind(r.date).bind(total)
        .execute(&mut **tx).await?;
        sqlx::query(
            "INSERT INTO purchase_order_items \
             (id, tenant_id, purchase_order_id, inventory_item_id, qty_purchased, \
              qty_base_received, pack_price, actual_total_cost, update_reference_cost, \
              lot_code, expiry_date, storage_location_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,FALSE,$9,$10,$11)",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(po_id).bind(item_id).bind(qp).bind(qty_base)
        .bind(pp).bind(total).bind(format!("{} ({})", r.po_no, r.note_label)).bind(r.date).bind(tctx.rak_kering_id)
        .execute(&mut **tx).await?;

        // Pra-cutover historical supplier payment (keeps paid_amount == SUM(supplier_payments) without touching current cash).
        let pm_row: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM payment_methods WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY CASE WHEN code='CASH' THEN 0 ELSE 1 END, created_at ASC LIMIT 1",
        )
        .bind(tid)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((pm_id,)) = pm_row {
            let paid_ts = r.date.and_hms_opt(12, 0, 0).map(|dt| dt.and_utc()).unwrap_or_else(chrono::Utc::now);
            sqlx::query(
                "INSERT INTO supplier_payments \
                 (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key, notes) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
                 ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(tid)
            .bind(po_id)
            .bind(pm_id)
            .bind(total)
            .bind(paid_ts)
            .bind(format!("brocit-archive-pay-{}", r.po_no.to_ascii_lowercase()))
            .bind("Pembayaran historis pra-cutover BROCIT_SYSTEM_v2.1.xlsx")
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

async fn seed_capex(tx: &mut Transaction<'_, Postgres>, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let cat_defs: [(&str, &str, i32, &str); 4] = [
        ("MESIN", "Mesin Berat Produksi", 60, "10.00"),
        ("LOYANG", "Loyang & Cetakan", 36, "0.00"),
        ("PERLENGKAPAN", "Perlengkapan & Alat Kecil", 18, "0.00"),
        ("UTILITAS", "Utilitas & Gas", 60, "0.00"),
    ];
    let mut cat_ids = std::collections::HashMap::<&str, Uuid>::new();
    for (code, cname, life, salvage_pct) in cat_defs {
        let cid: Uuid = if let Some((eid,)) = sqlx::query_as::<_, (Uuid,)>(
            "SELECT id FROM capex_categories WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(code).fetch_optional(&mut **tx).await? {
            eid
        } else {
            let nid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO capex_categories (id, tenant_id, code, name, default_useful_life_months, default_salvage_pct, is_active) \
                 VALUES ($1,$2,$3,$4,$5,$6,TRUE)",
            )
            .bind(nid).bind(tid).bind(code).bind(cname).bind(life).bind(dec(salvage_pct))
            .execute(&mut **tx).await?;
            nid
        };
        cat_ids.insert(code, cid);
    }

    type BrocitCapexSeed<'a> = (&'a str, &'a str, &'a str, NaiveDate, &'a str, i32, &'a str, &'a str);
    let items: [BrocitCapexSeed<'_>; 16] = [
        ("CPX-001", "MESIN", "PLANETARY MIXER SINMAG SM-101", d(2023, 8, 27), "10162000", 60, "1016200", "brocit-capex-01"),
        ("CPX-002", "MESIN", "OVEN GAS ZEPPELIN BLACK G-LUX-85", d(2023, 8, 27), "4976800", 60, "497680", "brocit-capex-02"),
        ("CPX-003", "PERLENGKAPAN", "OVEN MITT", d(2023, 8, 30), "166500", 18, "0", "brocit-capex-03"),
        ("CPX-004", "PERLENGKAPAN", "CHEFIO SPATULA SET SILICONE", d(2023, 8, 30), "120000", 18, "0", "brocit-capex-04"),
        ("CPX-005", "PERLENGKAPAN", "CHEFIO ROLLING PIN MARBLE", d(2023, 8, 30), "222400", 24, "0", "brocit-capex-05"),
        ("CPX-006", "LOYANG", "CHEFIO LOYANG BROWNIES 32x20x4", d(2023, 8, 30), "125000", 36, "0", "brocit-capex-06"),
        ("CPX-007", "PERLENGKAPAN", "CHEFIO PALETTE KNIVES", d(2023, 8, 30), "45000", 18, "0", "brocit-capex-07"),
        ("CPX-008", "LOYANG", "CHEFIO LOYANG ROTI TAWAR (2 pcs)", d(2023, 8, 30), "95000", 36, "0", "brocit-capex-08"),
        ("CPX-009", "LOYANG", "CHEFIO LOYANG BUTTER CAKE GRANITE", d(2023, 8, 30), "300000", 36, "0", "brocit-capex-09"),
        ("CPX-010", "LOYANG", "ACE KRISCHEF 60x40 LOYANG (2 pcs)", d(2023, 8, 30), "323820", 36, "0", "brocit-capex-10"),
        ("CPX-011", "UTILITAS", "TABUNG GAS + ISI (150 + 22)", d(2023, 8, 30), "172000", 60, "0", "brocit-capex-11"),
        ("CPX-012", "PERLENGKAPAN", "KUAS SILIKON", d(2023, 8, 30), "10000", 12, "0", "brocit-capex-12"),
        ("CPX-013", "PERLENGKAPAN", "BOTOL SAUS", d(2023, 8, 30), "14000", 12, "0", "brocit-capex-13"),
        ("CPX-014", "PERLENGKAPAN", "TAPE CUTTER", d(2023, 9, 3), "32000", 18, "0", "brocit-capex-14"),
        ("CPX-015", "PERLENGKAPAN", "TAPE KECIL (2 pcs)", d(2023, 9, 3), "10000", 12, "0", "brocit-capex-15"),
        ("CPX-016", "PERLENGKAPAN", "PARUTAN KEJU", d(2023, 9, 3), "5000", 12, "0", "brocit-capex-16"),
    ];
    let scope = craftelist_api::services::capex_types::CapexScope {
        enforce_outlet_scope: false,
        allowed_outlet_ids: Vec::new(),
    };
    for (asset_code, cat_code, name, purchase_date, cost, life, salvage, idem_key) in items {
        let cat_id = cat_ids.get(cat_code).copied();
        let ex: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM capex_assets WHERE tenant_id=$1 AND name=$2 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(name).fetch_optional(&mut **tx).await?;
        if let Some((eid,)) = ex {
            sqlx::query(
                "UPDATE capex_assets SET category_id=COALESCE(category_id,$3), asset_code=COALESCE(asset_code,$4), \
                        useful_life_months=$5, salvage_value=$6, depreciation_start_date=COALESCE(depreciation_start_date,$7), \
                        created_by_user_id=COALESCE(created_by_user_id,$8), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(eid).bind(tid).bind(cat_id).bind(asset_code).bind(life).bind(dec(salvage))
            .bind(purchase_date).bind(owner).execute(&mut **tx).await?;
            continue;
        }
        create_capex_in_tx(
            tx, tid, owner, &scope, Some(idem_key),
            &CreateCapexRequest {
                outlet_id: Some(tctx.out_pusat_id),
                category_id: cat_id,
                asset_code: Some(asset_code.to_owned()),
                name: name.to_owned(),
                serial_number: None,
                vendor_name: None,
                warranty_until: None,
                purchase_date,
                acquisition_cost: dec(cost),
                salvage_value: Some(dec(salvage)),
                useful_life_months: Some(life),
                depreciation_start_date: Some(purchase_date),
                target_payback_months: Some(12),
                notes: Some("Investasi peralatan riil BROCIT_SYSTEM_v2.1.xlsx (pra-cutover)".to_owned()),
                proof_asset_id: None,
                record_cash_out: Some(false),
            },
        )
        .await?;
    }
    Ok(())
}

async fn seed_orders_and_cash(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let pm_trf: (Uuid,) = sqlx::query_as(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).fetch_one(&mut **tx).await?;
    let orders = [
        BrocitOrder { order_no: "BROCIT-ORD-001", date: d(2026, 12, 15), customer: "Nisa", order_type: "WALK_IN", status: "COMPLETED", sku: "BCV-NIS", qty: "2", unit_price: "85000", paid: "170000", note: "Penjualan LUNAS BROCIT_SYSTEM_v2.1.xlsx" },
        BrocitOrder { order_no: "BROCIT-ORD-002", date: d(2026, 12, 16), customer: "Pelanggan Reguler", order_type: "PRE_ORDER", status: "CONFIRMED", sku: "BCG-REG", qty: "5", unit_price: "55000", paid: "150000", note: "Penjualan DP BROCIT_SYSTEM_v2.1.xlsx" },
        BrocitOrder { order_no: "BROCIT-ORD-003", date: d(2026, 12, 17), customer: "Ibu RT", order_type: "WALK_IN", status: "EXPIRED", sku: "BCV-PLS", qty: "12", unit_price: "5000", paid: "0", note: "Arsip arisan BROCIT_SYSTEM_v2.1.xlsx (kedaluwarsa melewati batas TTL bayar)" },
    ];
    for o in orders {
        let ex: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM orders WHERE tenant_id=$1 AND order_no=$2 LIMIT 1",
        )
        .bind(tid).bind(o.order_no).fetch_optional(&mut **tx).await?;
        if let Some((ex_id,)) = ex {
            if o.order_no == "BROCIT-ORD-003" {
                sqlx::query(
                    "UPDATE orders SET status='EXPIRED'::order_status, notes=$3, updated_at=NOW() \
                     WHERE id=$1 AND tenant_id=$2 AND status='PENDING_PAYMENT'::order_status",
                )
                .bind(ex_id).bind(tid).bind(o.note)
                .execute(&mut **tx).await?;
            }
            continue;
        }
        let cid = ensure_customer(tx, tid, o.customer, "Pelanggan BROCIT_SYSTEM_v2.1.xlsx").await?;
        let (vid, vname, unit_cogs): (Uuid, String, Decimal) = sqlx::query_as(
            "SELECT pv.id, pv.name, COALESCE(ii.reference_unit_cost, 0) \
             FROM product_variants pv \
             LEFT JOIN inventory_items ii ON ii.id=pv.linked_inventory_item_id AND ii.tenant_id=pv.tenant_id \
             WHERE pv.tenant_id=$1 AND UPPER(pv.sku_code)=UPPER($2) AND pv.deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(o.sku).fetch_one(&mut **tx).await?;
        let qty = dec(o.qty);
        let up = dec(o.unit_price);
        let total = (qty * up).round_dp(4);
        let paid = dec(o.paid);
        let dep = if o.order_type == "PRE_ORDER" { paid } else { Decimal::ZERO };
        let occurred = Utc.from_utc_datetime(&o.date.and_hms_opt(10, 0, 0).expect("valid time"));
        let oid = Uuid::now_v7();
        let completed_at = (o.status == "COMPLETED").then_some(occurred);
        sqlx::query(
            "INSERT INTO orders \
             (id, tenant_id, outlet_id, customer_id, order_no, channel, order_type, fulfillment_type, \
              status, pickup_date, subtotal_amount, total_amount, paid_amount, deposit_liability_amount, \
              total_direct_cogs_snapshot, notes, idempotency_key, completed_at, created_at) \
             VALUES ($1,$2,$3,$4,$5,'WEB_POS'::order_channel,$6::order_type,'PICKUP'::order_fulfillment_type,\
                     $7::order_status,$8,$9,$9,$10,$11,$12,$13,$14,$15,$16)",
        )
        .bind(oid).bind(tid).bind(tctx.out_pusat_id).bind(cid).bind(o.order_no).bind(o.order_type)
        .bind(o.status).bind(o.date).bind(total).bind(paid).bind(dep)
        .bind((unit_cogs * qty).round_dp(4)).bind(o.note)
        .bind(format!("seed-{}", o.order_no.to_ascii_lowercase()))
        .bind(completed_at).bind(occurred)
        .execute(&mut **tx).await?;
        sqlx::query(
            "INSERT INTO order_items \
             (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, qty, \
              po_quota_weight_snapshot, unit_price_snapshot, unit_direct_cogs_snapshot, line_total, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,1,$8,$9,$10,'Item BROCIT_SYSTEM_v2.1.xlsx')",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(oid).bind(vid).bind(o.sku).bind(&vname)
        .bind(qty).bind(up).bind(unit_cogs.round_dp(4)).bind(total)
        .execute(&mut **tx).await?;
        if paid > Decimal::ZERO {
            let pkind = if o.status == "COMPLETED" { "FULL" } else { "DEPOSIT_DP" };
            sqlx::query(
                "INSERT INTO order_payments \
                 (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, \
                  amount, idempotency_key, paid_at) \
                 VALUES ($1,$2,$3,$4,$5::order_payment_kind,'VERIFIED'::payment_verification_status,$6,$7,$8) \
                 ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
            )
            .bind(Uuid::now_v7()).bind(tid).bind(oid).bind(pm_trf.0).bind(pkind).bind(paid)
            .bind(format!("seed-pay-{}", o.order_no.to_ascii_lowercase())).bind(occurred)
            .execute(&mut **tx).await?;
        }
    }

    // Keep po_daily_quotas synced for 2026-12-16 so /po-quotas/reconcile reports 0 drift.
    let po_date = d(2026, 12, 16);
    let conf_qty: (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(CEIL(oi.qty * oi.po_quota_weight_snapshot))::bigint, 0) \
         FROM orders o JOIN order_items oi ON oi.order_id=o.id AND oi.tenant_id=o.tenant_id \
         WHERE o.tenant_id=$1 AND o.outlet_id=$2 AND o.order_type='PRE_ORDER'::order_type \
           AND o.pickup_date=$3 AND o.status IN ('CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status,'COMPLETED'::order_status)",
    )
    .bind(tid).bind(tctx.out_pusat_id).bind(po_date).fetch_one(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO po_daily_quotas (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed) \
         VALUES ($1,$2,$3,$4,40,0,$5) \
         ON CONFLICT (tenant_id, outlet_id, target_date) DO UPDATE SET quota_confirmed=EXCLUDED.quota_confirmed, updated_at=NOW()",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(tctx.out_pusat_id).bind(po_date).bind(conf_qty.0 as i32)
    .execute(&mut **tx).await?;

    let gas_cat = ensure_expense_category(tx, tid, "GAS_LPG", "Gas LPG", "BISNIS").await?;
    let other_cat = ensure_expense_category(tx, tid, "LAINNYA", "Lainnya", "PRIBADI").await?;
    let kas_at = Utc.from_utc_datetime(&d(2026, 12, 15).and_hms_opt(14, 0, 0).expect("valid time"));
    for (cat_id, alloc, kind, amount, note, key) in [
        (gas_cat, "BISNIS", "OPERATIONAL_EXPENSE", "22000", "Isi Ulang Gas 3kg Oven (BROCIT)", "seed-brocit-cash-001"),
        (other_cat, "PRIBADI", "OWNER_DRAW", "74200", "Belanja Beras Rumah Tangga (BROCIT)", "seed-brocit-cash-002"),
    ] {
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
             (id, tenant_id, outlet_id, expense_category_id, allocation, direction, entry_kind, \
              amount, occurred_at, notes, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5::expense_allocation,'OUT'::cash_direction,$6::cash_entry_kind,$7,$8,$9,$10) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(tctx.out_pusat_id).bind(cat_id).bind(alloc)
        .bind(kind).bind(dec(amount)).bind(kas_at).bind(note).bind(key)
        .execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn run_f3_brocit_archive(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let ctx = tctx.clone();
    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        seed_arsip_pos(&mut tx, &ctx).await?;
        seed_capex(&mut tx, &ctx).await?;
        seed_orders_and_cash(&mut tx, &ctx).await?;
        Ok(((), tx))
    })
    .await
}
