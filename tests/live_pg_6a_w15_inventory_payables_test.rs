use chrono::{Duration, Utc};
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::error::AppError;
use craftelist_api::services::finance_service::compute_pnl_in_tx;
use craftelist_api::services::opname_service::{
    create_opname_in_tx, list_opnames_in_tx, post_opname_in_tx, CreateOpnameLineInput,
    CreateOpnameRequest, OpnameListFilter,
};
use craftelist_api::services::payable_service::{
    list_payables_in_tx, record_supplier_payment_in_tx, PayableListFilter,
    RecordSupplierPaymentRequest,
};
use craftelist_api::services::transfer_ops_service::{receive_transfer_in_tx, ship_transfer_in_tx};
use craftelist_api::services::transfer_service::{
    create_transfer_in_tx, list_transfers_in_tx, CreateTransferItemInput, CreateTransferRequest,
    ReceiveTransferRequest, TransferListFilter,
};
use craftelist_api::services::waste_analytics_service::compute_waste_analytics_in_tx;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn dec(s: &str) -> Decimal {
    s.parse::<Decimal>().unwrap()
}

struct Fixture6a {
    tid: Uuid,
    uid: Uuid,
    out1: Uuid,
    out2: Uuid,
    wh1: Uuid,
    loc1: Uuid,
    loc2: Uuid,
    item_id: Uuid,
    supplier_id: Uuid,
    waste_reason_id: Uuid,
    pm_id: Uuid,
}

async fn test_pool() -> sqlx::PgPool {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pool")
}

async fn setup_fixture(pool: &sqlx::PgPool, suffix: &str) -> Fixture6a {
    let tid = Uuid::now_v7();
    let uid = Uuid::now_v7();
    let out1 = Uuid::now_v7();
    let out2 = Uuid::now_v7();
    let wh1 = Uuid::now_v7();
    let wh2 = Uuid::now_v7();
    let loc1 = Uuid::now_v7();
    let loc2 = Uuid::now_v7();
    let unit_id = Uuid::now_v7();
    let item_id = Uuid::now_v7();
    let supplier_id = Uuid::now_v7();
    let waste_reason_id = Uuid::now_v7();
    let pm_id = Uuid::now_v7();

    let email = format!("owner-6a-{suffix}@test.local");
    let slug = format!("test-6a-{suffix}");
    let bname = format!("Bakery 6a {suffix}");

    with_auth_tx(pool, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,'Owner 6a','hash')",
        )
        .bind(uid)
        .bind(&email)
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO tenants (id, slug, business_name, owner_user_id, timezone, status) \
             VALUES ($1,$2,$3,$4,'Asia/Jakarta','ACTIVE'::tenant_status)",
        )
        .bind(tid)
        .bind(&slug)
        .bind(&bname)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role) \
             VALUES ($1,$2,$3,'OWNER'::tenant_member_role)",
        )
        .bind(Uuid::now_v7())
        .bind(tid)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    let sfx = suffix.to_owned();
    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        for (oid, code) in [(out1, format!("O1-{sfx}")), (out2, format!("O2-{sfx}"))] {
            sqlx::query(
                "INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) \
                 VALUES ($1,$2,$3,'Outlet',$4,true)",
            )
            .bind(oid)
            .bind(tid)
            .bind(&code)
            .bind(format!("qr-{code}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        for (wid, oid, code) in [(wh1, out1, "WH1"), (wh2, out2, "WH2")] {
            sqlx::query(
                "INSERT INTO warehouses (id, tenant_id, outlet_id, code, name) VALUES ($1,$2,$3,$4,'Gudang')",
            )
            .bind(wid)
            .bind(tid)
            .bind(oid)
            .bind(code)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        for (lid, wid, code) in [(loc1, wh1, "LOC1"), (loc2, wh2, "LOC2")] {
            sqlx::query(
                "INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) \
                 VALUES ($1,$2,$3,$4,'Rak','AMBIENT')",
            )
            .bind(lid)
            .bind(tid)
            .bind(wid)
            .bind(code)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        let cat_id = Uuid::now_v7();
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'INVENTORY'::category_scope,'Bahan')")
            .bind(cat_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,true)")
            .bind(unit_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_items (id, tenant_id, category_id, base_unit_id, sku_code, name, item_type, reference_unit_cost) VALUES ($1,$2,$3,$4,'FLOUR-1','Tepung','RAW_MATERIAL'::inventory_item_type,20)")
            .bind(item_id).bind(tid).bind(cat_id).bind(unit_id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO suppliers (id, tenant_id, code, name) VALUES ($1,$2,'SUP1','PT Tepung Jaya')")
            .bind(supplier_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO waste_reasons (id, tenant_id, code, name) VALUES ($1,$2,'TUMPAH','Tumpah / Susut')")
            .bind(waste_reason_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_active) \
             VALUES ($1,$2,'TRF','Transfer','MANUAL_TRANSFER'::payment_channel_type,true)",
        )
        .bind(pm_id)
        .bind(tid)
        .execute(&mut *tx)
        .await
        .unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    Fixture6a {
        tid,
        uid,
        out1,
        out2,
        wh1,
        loc1,
        loc2,
        item_id,
        supplier_id,
        waste_reason_id,
        pm_id,
    }
}

#[tokio::test]
async fn t_6a_01_opname_zero_absorption_waste_analytics_and_409() {
    let pool = test_pool().await;
    let sfx = &Uuid::new_v4().simple().to_string()[..8];
    let f = setup_fixture(&pool, sfx).await;
    let lot1 = Uuid::now_v7();
    let lot2 = Uuid::now_v7();
    let today = Utc::now().date_naive();

    with_tenant_tx(&pool, f.tid, f.uid, move |mut tx| async move {
        // lot1: 100g @ Rp 20 = Rp 2000 -> counted 90g (10g shrinkage = Rp 200 waste)
        // lot2: 10g @ Rp 33.3333 = Rp 333.3333 -> counted 0g (0g == Rp 0 absorption!)
        for (lid, code, q, v, uc) in [
            (lot1, "LOT-OPN-1", dec("100"), dec("2000"), dec("20")),
            (lot2, "LOT-OPN-2", dec("10"), dec("333.3333"), dec("33.3333")),
        ] {
            sqlx::query(
                "INSERT INTO inventory_lots \
                    (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                     source_type, expiry_date, qty_initial, qty_remaining, initial_total_value, \
                     remaining_value, actual_unit_cost) \
                 VALUES ($1,$2,$3,$4,$5,$6,'PURCHASE'::inventory_lot_source_type,$7,$8,$8,$9,$9,$10)",
            )
            .bind(lid)
            .bind(f.tid)
            .bind(f.out1)
            .bind(f.loc1)
            .bind(f.item_id)
            .bind(code)
            .bind(today + Duration::days(30))
            .bind(q)
            .bind(v)
            .bind(uc)
            .execute(&mut *tx)
            .await
            .unwrap();
        }

        let opn = create_opname_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            &CreateOpnameRequest {
                outlet_id: f.out1,
                warehouse_id: f.wh1,
                notes: None,
                lines: vec![
                    CreateOpnameLineInput {
                        inventory_lot_id: lot1,
                        counted_qty: dec("90"),
                        waste_reason_id: Some(f.waste_reason_id),
                    },
                    CreateOpnameLineInput {
                        inventory_lot_id: lot2,
                        counted_qty: Decimal::ZERO,
                        waste_reason_id: Some(f.waste_reason_id),
                    },
                ],
            },
            true,
        )
        .await
        .unwrap();
        assert_eq!(opn.status, "DRAFT");

        let (posted, replayed) = post_opname_in_tx(&mut tx, f.tid, f.uid, opn.id, "idem-opn-1", false, true)
            .await
            .unwrap();
        assert!(!replayed);
        assert_eq!(posted.status, "POSTED");

        // Re-posting with a new idempotency key must return 409 Conflict
        let repost = post_opname_in_tx(&mut tx, f.tid, f.uid, opn.id, "idem-opn-2", false, true).await;
        assert!(matches!(repost, Err(AppError::Conflict(_))));

        // Verify 0g == Rp 0 on lot2
        let (q2, v2): (Decimal, Decimal) =
            sqlx::query_as("SELECT qty_remaining, remaining_value FROM inventory_lots WHERE id=$1")
                .bind(lot2)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(q2, Decimal::ZERO);
        assert_eq!(v2, Decimal::ZERO);

        // Verify Waste Analytics totals Rp 200 + Rp 333.3333 = Rp 533.3333
        let wa = compute_waste_analytics_in_tx(&mut tx, f.tid, today, today, Some(f.out1))
            .await
            .unwrap();
        assert_eq!(wa.total_waste_value, dec("533.3333"));
        assert_eq!(wa.by_reason.len(), 1);

        Ok(((), tx))
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn t_6a_02_inter_outlet_transfer_fefo_sp02_and_payables_no_double_count() {
    let pool = test_pool().await;
    let sfx = &Uuid::new_v4().simple().to_string()[..8];
    let f = setup_fixture(&pool, sfx).await;
    let sfx_b = &Uuid::new_v4().simple().to_string()[..8];
    let fb = setup_fixture(&pool, sfx_b).await;

    let fresh_lot = Uuid::now_v7();
    let expired_lot = Uuid::now_v7();
    let po_id = Uuid::now_v7();
    let today = Utc::now().date_naive();
    let fresh_exp = today + Duration::days(20);

    with_tenant_tx(&pool, f.tid, f.uid, move |mut tx| async move {
        for (lid, code, exp) in [
            (fresh_lot, "LOT-FRESH", fresh_exp),
            (expired_lot, "LOT-EXP", today - Duration::days(2)),
        ] {
            sqlx::query(
                "INSERT INTO inventory_lots \
                    (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                     source_type, expiry_date, qty_initial, qty_remaining, initial_total_value, \
                     remaining_value, actual_unit_cost) \
                 VALUES ($1,$2,$3,$4,$5,$6,'PURCHASE'::inventory_lot_source_type,$7,100,100,2500,2500,25)",
            )
            .bind(lid)
            .bind(f.tid)
            .bind(f.out1)
            .bind(f.loc1)
            .bind(f.item_id)
            .bind(code)
            .bind(exp)
            .execute(&mut *tx)
            .await
            .unwrap();
        }

        // SP-02: expired lot transfer must be rejected with 409 Conflict
        let exp_res = create_transfer_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            &CreateTransferRequest {
                from_outlet_id: f.out1,
                to_outlet_id: f.out2,
                notes: None,
                items: vec![CreateTransferItemInput {
                    source_lot_id: expired_lot,
                    qty_sent: dec("10"),
                }],
            },
            true,
        )
        .await;
        assert!(matches!(exp_res, Err(AppError::Conflict(_))));

        // Valid transfer: DRAFT -> IN_TRANSIT -> RECEIVED
        let trf = create_transfer_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            &CreateTransferRequest {
                from_outlet_id: f.out1,
                to_outlet_id: f.out2,
                notes: None,
                items: vec![CreateTransferItemInput {
                    source_lot_id: fresh_lot,
                    qty_sent: dec("40"),
                }],
            },
            true,
        )
        .await
        .unwrap();
        let (shipped, ship_replayed) = ship_transfer_in_tx(&mut tx, f.tid, f.uid, trf.id, "idem-ship-1", true)
            .await
            .unwrap();
        assert!(!ship_replayed);
        assert_eq!(shipped.status, "IN_TRANSIT");

        // Double-ship with a different key must return 409 Conflict
        let reship = ship_transfer_in_tx(&mut tx, f.tid, f.uid, trf.id, "idem-ship-2", true).await;
        assert!(matches!(reship, Err(AppError::Conflict(_))));

        let (received, rec_replayed) = receive_transfer_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            trf.id,
            "idem-rec-1",
            &ReceiveTransferRequest {
                dest_storage_location_id: f.loc2,
                items: None,
            },
            true,
        )
        .await
        .unwrap();
        assert!(!rec_replayed);
        assert_eq!(received.status, "RECEIVED");
        let dest_lot_id = received.items[0].dest_lot_id.unwrap();
        let (dest_exp, dest_cost, dest_qty): (Option<chrono::NaiveDate>, Decimal, Decimal) =
            sqlx::query_as(
                "SELECT expiry_date, actual_unit_cost, qty_remaining FROM inventory_lots WHERE id=$1",
            )
            .bind(dest_lot_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(dest_exp, Some(fresh_exp));
        assert_eq!(dest_cost, dec("25"));
        assert_eq!(dest_qty, dec("40"));

        // PRD-F-31: TEMPO purchase -> partial -> full LUNAS + zero P&L opex double-counting
        sqlx::query(
            "INSERT INTO purchase_orders \
                (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
                 total_amount, paid_amount, payment_status, due_date, status) \
             VALUES ($1,$2,$3,$4,'PO-TEMPO-6A',$5,300000,0,'TEMPO'::purchase_payment_status,\
                     $6,'RECEIVED'::purchase_order_status)",
        )
        .bind(po_id)
        .bind(f.tid)
        .bind(f.out1)
        .bind(f.supplier_id)
        .bind(today)
        .bind(today - Duration::days(1))
        .execute(&mut *tx)
        .await
        .unwrap();

        let (payables, tot_p) = list_payables_in_tx(
            &mut tx,
            f.tid,
            PayableListFilter {
                enforce_outlet_scope: false,
                allowed_outlets: &[],
                supplier_id: None,
                search_pat: None,
                overdue_only: false,
                include_settled: false,
                aging_bucket: None,
                due_from: None,
                due_to: None,
                page: 1,
                per_page: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(tot_p, 1);
        assert!(payables[0].is_overdue);

        // Overpayment rejected
        let over = record_supplier_payment_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            po_id,
            "idem-over",
            &RecordSupplierPaymentRequest {
                payment_method_id: f.pm_id,
                amount: dec("350000"),
                paid_at: None,
                proof_asset_id: None,
                notes: None,
            },
        )
        .await;
        assert!(over.is_err());

        // Partial 100k -> PARTIAL
        let (p1, c1) = record_supplier_payment_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            po_id,
            "idem-pay-1",
            &RecordSupplierPaymentRequest {
                payment_method_id: f.pm_id,
                amount: dec("100000"),
                paid_at: None,
                proof_asset_id: None,
                notes: None,
            },
        )
        .await
        .unwrap();
        assert!(c1);
        assert_eq!(p1.resulting_payment_status, "PARTIAL");
        assert_eq!(p1.remaining_balance, dec("200000"));

        // Final 200k -> LUNAS
        let (p2, _) = record_supplier_payment_in_tx(
            &mut tx,
            f.tid,
            f.uid,
            po_id,
            "idem-pay-2",
            &RecordSupplierPaymentRequest {
                payment_method_id: f.pm_id,
                amount: dec("200000"),
                paid_at: None,
                proof_asset_id: None,
                notes: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(p2.resulting_payment_status, "LUNAS");

        // Verify SUPPLIER_PAYMENT does NOT pollute P&L business_operational_expense!
        let pnl = compute_pnl_in_tx(&mut tx, f.tid, today, today, None)
            .await
            .unwrap();
        assert_eq!(pnl.business_operational_expense, Decimal::ZERO);

        Ok(((), tx))
    })
    .await
    .unwrap();

    // Cross-tenant RLS isolation: Tenant B sees 0 records of Tenant A
    with_tenant_tx(&pool, fb.tid, fb.uid, move |mut tx| async move {
        let (_, opn_b) = list_opnames_in_tx(
            &mut tx,
            fb.tid,
            OpnameListFilter {
                allowed_outlets: &[],
                warehouse_id: None,
                status: None,
                search_pat: None,
                page: 1,
                per_page: 20,
            },
            true,
        )
        .await
        .unwrap();
        let (_, trf_b) = list_transfers_in_tx(
            &mut tx,
            fb.tid,
            TransferListFilter {
                allowed_outlets: &[],
                status: None,
                search_pat: None,
                page: 1,
                per_page: 20,
            },
            true,
        )
        .await
        .unwrap();
        let (_, pay_b) = list_payables_in_tx(
            &mut tx,
            fb.tid,
            PayableListFilter {
                enforce_outlet_scope: false,
                allowed_outlets: &[],
                supplier_id: None,
                search_pat: None,
                overdue_only: false,
                include_settled: true,
                aging_bucket: None,
                due_from: None,
                due_to: None,
                page: 1,
                per_page: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(opn_b, 0);
        assert_eq!(trf_b, 0);
        assert_eq!(pay_b, 0);
        Ok(((), tx))
    })
    .await
    .unwrap();
}
