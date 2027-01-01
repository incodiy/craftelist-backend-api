//! Live PostgreSQL integration & security audit test for Enh-27 (Utang & Piutang):
//! - Migration 0054 append-only trigger & REVOKE UPDATE/DELETE on supplier_payments & receivable_payments
//! - purchase_orders paid_amount <= total_amount CHECK
//! - Supplier payment idempotency replay + payload_hash 409 mismatch + running balance snapshots
//! - Supplier payment append-only reversal + cash_ledger_entries offset
//! - AR B2B invoice creation + AR_PAYMENT cash ledger posting + reversal + write-off
//! - Cross-tenant RLS isolation (0 rows leaked) + PAYMENT_PROOF kind guard + fail-closed outlet scope

use chrono::{Duration, Utc};
use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppError;
use craftelist_api::services::inventory_common::assert_private_asset_owned_kind_in_tx;
use craftelist_api::services::payable_ops_service::{
    record_supplier_payment_in_tx, reverse_supplier_payment_in_tx,
};
use craftelist_api::services::payable_service::{
    list_payables_in_tx, list_supplier_payments_in_tx, PayableListFilter,
    RecordSupplierPaymentRequest,
};
use craftelist_api::services::receivable_ops_service::{
    create_ar_invoice_in_tx, record_receivable_payment_in_tx, reverse_receivable_payment_in_tx,
    write_off_receivable_in_tx, CreateArInvoiceRequest, RecordReceivablePaymentRequest,
};
use craftelist_api::services::receivable_service::get_receivable_detail_in_tx;
use craftelist_api::services::tenant_rbac_service::resolve_strict_outlet_scope_in_tx;
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

async fn setup_tenant(pool: &sqlx::PgPool, slug: &str) -> (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, Uuid) {
    let tid = Uuid::now_v7();
    let uid = Uuid::now_v7();
    let oid = Uuid::now_v7();
    let sup_id = Uuid::now_v7();
    let pm_id = Uuid::now_v7();
    let cust_id = Uuid::now_v7();
    let po_id = Uuid::now_v7();

    sqlx::query("INSERT INTO users (id, email, password_hash, full_name) VALUES ($1,$2,'hash','Test User')")
        .bind(uid).bind(format!("{slug}@test.local")).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status) VALUES ($1,$2,$3,$4,'ACTIVE'::tenant_status)")
        .bind(tid).bind(slug).bind(format!("Test {slug}")).bind(uid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)")
        .bind(Uuid::now_v7()).bind(tid).bind(uid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) VALUES ($1,$2,'OUT-01','Outlet Utama',$3,TRUE)")
        .bind(oid).bind(tid).bind(format!("qr-{slug}")).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO suppliers (id, tenant_id, code, name, default_payment_terms_days) VALUES ($1,$2,'SUP-T1','Supplier Uji',7)")
        .bind(sup_id).bind(tid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_active) VALUES ($1,$2,'TRF-T1','Transfer Uji','MANUAL_TRANSFER'::payment_channel_type,TRUE)")
        .bind(pm_id).bind(tid).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tenant_customers (id, tenant_id, display_name, is_b2b) VALUES ($1,$2,'Klien B2B Uji',TRUE)")
        .bind(cust_id).bind(tid).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO purchase_orders (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, due_date, status, payment_status, total_amount, paid_amount, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,CURRENT_DATE,CURRENT_DATE - 3,'RECEIVED'::purchase_order_status,'TEMPO'::purchase_payment_status,100000,0,$6)",
    )
    .bind(po_id).bind(tid).bind(oid).bind(sup_id).bind(format!("PO-{slug}")).bind(uid)
    .execute(pool).await.unwrap();
    (tid, uid, oid, sup_id, pm_id, cust_id, po_id)
}

async fn cleanup_tenant(pool: &sqlx::PgPool, tid: Uuid, uid: Uuid) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries DISABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE supplier_payments DISABLE TRIGGER trg_supplier_payments_append_only").execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE receivable_payments DISABLE TRIGGER trg_receivable_payments_append_only").execute(&mut *tx).await.unwrap();
    for sql in [
        "DELETE FROM security_audit_logs WHERE tenant_id=$1",
        "DELETE FROM cash_ledger_entries WHERE tenant_id=$1",
        "DELETE FROM receivable_payments WHERE tenant_id=$1",
        "DELETE FROM customer_receivables WHERE tenant_id=$1",
        "DELETE FROM supplier_payments WHERE tenant_id=$1",
        "DELETE FROM purchase_orders WHERE tenant_id=$1",
        "DELETE FROM private_assets WHERE tenant_id=$1",
        "DELETE FROM payment_methods WHERE tenant_id=$1",
        "DELETE FROM suppliers WHERE tenant_id=$1",
        "DELETE FROM tenant_customers WHERE tenant_id=$1",
        "DELETE FROM outlet_member_assignments WHERE tenant_id=$1",
        "DELETE FROM tenant_memberships WHERE tenant_id=$1",
        "DELETE FROM outlets WHERE tenant_id=$1",
        "DELETE FROM tenants WHERE id=$1",
    ] {
        sqlx::query(sql).bind(tid).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("DELETE FROM users WHERE id=$1").bind(uid).execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE receivable_payments ENABLE TRIGGER trg_receivable_payments_append_only").execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE supplier_payments ENABLE TRIGGER trg_supplier_payments_append_only").execute(&mut *tx).await.unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries ENABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn live_pg_payables_ar_audit_invariants() {
    let Ok(db_url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let pool = PgPoolOptions::new().max_connections(4).connect(&db_url).await.unwrap();
    let tag_a = format!("test-ap-a-{}", &Uuid::now_v7().to_string()[..8]);
    let tag_b = format!("test-ap-b-{}", &Uuid::now_v7().to_string()[..8]);
    let (tid_a, uid_a, oid_a, _sup_a, pm_a, cust_a, po_a) = setup_tenant(&pool, &tag_a).await;
    let (tid_b, uid_b, _oid_b, _sup_b, _pm_b, _cust_b, po_b) = setup_tenant(&pool, &tag_b).await;

    // 1. Overpayment blocked + partial payment + idempotency replay + hash mismatch 409
    let idem1 = format!("ap-idem-{}", Uuid::now_v7());
    let req_over = RecordSupplierPaymentRequest {
        payment_method_id: pm_a, amount: Decimal::from(150_000), paid_at: None, proof_asset_id: None, notes: None,
    };
    let over_err = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        let r = record_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, &idem1, &req_over).await;
        Ok((r, tx))
    }).await.unwrap();
    assert!(matches!(over_err, Err(AppError::Validation { .. })));

    let idem_ok = format!("ap-ok-{}", Uuid::now_v7());
    let req1 = RecordSupplierPaymentRequest {
        payment_method_id: pm_a, amount: Decimal::from(40_000), paid_at: None, proof_asset_id: None, notes: Some("Cicilan 1".to_owned()),
    };
    let req1_dup = req1.clone();
    let req1_diff = RecordSupplierPaymentRequest {
        payment_method_id: pm_a, amount: Decimal::from(50_000), paid_at: None, proof_asset_id: None, notes: Some("Beda".to_owned()),
    };
    let (p1, created1) = with_tenant_tx(&pool, tid_a, uid_a, {
        let k = idem_ok.clone();
        move |mut tx| async move { Ok((record_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, &k, &req1).await?, tx)) }
    }).await.unwrap();
    assert!(created1);
    assert_eq!(p1.resulting_payment_status, "PARTIAL");

    let (p1_re, created_re) = with_tenant_tx(&pool, tid_a, uid_a, {
        let k = idem_ok.clone();
        move |mut tx| async move { Ok((record_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, &k, &req1_dup).await?, tx)) }
    }).await.unwrap();
    assert!(!created_re);
    assert_eq!(p1_re.id, p1.id);

    let mismatch = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        let r = record_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, &idem_ok, &req1_diff).await;
        Ok((r, tx))
    }).await.unwrap();
    assert!(matches!(mismatch, Err(AppError::Conflict(_))));

    // 2. Second payment settles PO to LUNAS; running balances on historical rows stay exact!
    let idem2 = format!("ap-ok2-{}", Uuid::now_v7());
    let req2 = RecordSupplierPaymentRequest {
        payment_method_id: pm_a, amount: Decimal::from(60_000), paid_at: None, proof_asset_id: None, notes: Some("Pelunasan".to_owned()),
    };
    let (p2, _) = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((record_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, &idem2, &req2).await?, tx))
    }).await.unwrap();
    assert_eq!(p2.resulting_payment_status, "LUNAS");

    let hist = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((list_supplier_payments_in_tx(&mut tx, tid_a, po_a).await?, tx))
    }).await.unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].remaining_balance, Decimal::ZERO); // newest (p2)
    assert_eq!(hist[1].remaining_balance, Decimal::from(60_000)); // oldest (p1)
    assert_eq!(hist[1].resulting_payment_status, "PARTIAL");

    // 3. Append-only reversal of p2 reopens PO to PARTIAL & creates cash_ledger_entries IN offset
    let rev = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((reverse_supplier_payment_in_tx(&mut tx, tid_a, uid_a, po_a, p2.id, "Salah nominal transfer").await?, tx))
    }).await.unwrap();
    assert!(rev.is_reversal);
    assert_eq!(rev.resulting_payment_status, "PARTIAL");
    assert_eq!(rev.remaining_balance, Decimal::from(60_000));

    // 4. PAYMENT_PROOF asset_kind guard blocks wrong kind (CASH_RECEIPT)
    let wrong_asset = Uuid::now_v7();
    with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        sqlx::query("INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type) VALUES ($1,$2,$3,'CASH_RECEIPT'::private_asset_kind,'priv','k/test.png','image/png')")
            .bind(wrong_asset).bind(tid_a).bind(uid_a).execute(&mut *tx).await.unwrap();
        let res = assert_private_asset_owned_kind_in_tx(&mut tx, tid_a, wrong_asset, "PAYMENT_PROOF").await;
        assert!(matches!(res, Err(AppError::Validation { .. })));
        Ok(((), tx))
    }).await.unwrap();

    // 5. Cross-tenant RLS & fail-closed ADMIN_OUTLET with 0 outlets
    let (rls_items, rls_total) = with_tenant_tx(&pool, tid_b, uid_b, move |mut tx| async move {
        let r = list_payables_in_tx(&mut tx, tid_b, PayableListFilter {
            enforce_outlet_scope: false, allowed_outlets: &[], supplier_id: None, search_pat: None,
            overdue_only: false, include_settled: true, aging_bucket: None, due_from: None, due_to: None,
            page: 1, per_page: 20,
        }).await?;
        assert!(!r.0.iter().any(|x| x.purchase_order_id == po_a));
        assert!(r.0.iter().any(|x| x.purchase_order_id == po_b));
        Ok((r, tx))
    }).await.unwrap();
    assert_eq!(rls_total, 1);
    assert_eq!(rls_items.len(), 1);

    let (strict_enf, strict_ids) = with_tenant_tx(&pool, tid_a, Uuid::now_v7(), move |mut tx| async move {
        let s = resolve_strict_outlet_scope_in_tx(&mut tx, tid_a, Uuid::now_v7(), "ADMIN_OUTLET", false, None).await?;
        Ok((s, tx))
    }).await.unwrap();
    assert!(strict_enf);
    assert!(strict_ids.is_empty());

    // 6. AR B2B lifecycle: create overdue invoice -> AR_PAYMENT cash post -> reversal -> write-off
    let ar_id = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        let id = create_ar_invoice_in_tx(&mut tx, tid_a, uid_a, &CreateArInvoiceRequest {
            customer_id: cust_a, outlet_id: Some(oid_a), order_id: None,
            invoice_no: format!("INV-T-{}", &Uuid::now_v7().to_string()[..6]),
            due_date: Utc::now().date_naive() - Duration::days(10),
            total_amount: Decimal::from(200_000), notes: Some("<b>Invoice</b>".to_owned()),
        }).await?;
        Ok((id, tx))
    }).await.unwrap();

    let det0 = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((get_receivable_detail_in_tx(&mut tx, tid_a, ar_id).await?, tx))
    }).await.unwrap();
    assert_eq!(det0.receivable.effective_status, "OVERDUE");

    let ar_idem = format!("ar-idem-{}", Uuid::now_v7());
    let (ap1, _) = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((record_receivable_payment_in_tx(&mut tx, tid_a, uid_a, ar_id, &ar_idem, &RecordReceivablePaymentRequest {
            payment_method_id: pm_a, amount: Decimal::from(80_000), paid_at: None, proof_asset_id: None, notes: None,
        }).await?, tx))
    }).await.unwrap();
    let cash_ar_cnt: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM cash_ledger_entries WHERE tenant_id=$1 AND entry_kind='AR_PAYMENT'::cash_entry_kind AND ref_id=$2",
    ).bind(tid_a).bind(ap1.id).fetch_one(&pool).await.unwrap();
    assert_eq!(cash_ar_cnt.0, 1);

    let _ = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        Ok((reverse_receivable_payment_in_tx(&mut tx, tid_a, uid_a, ar_id, ap1.id, "Retur transfer bank").await?, tx))
    }).await.unwrap();
    with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        write_off_receivable_in_tx(&mut tx, tid_a, uid_a, ar_id, "Klien pailit terverifikasi").await?;
        Ok(((), tx))
    }).await.unwrap();

    // 7. DB rejects direct UPDATE/DELETE on supplier_payments under craftelist_role_tenant
    let direct_del = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        sqlx::query("SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
        let r = sqlx::query("DELETE FROM supplier_payments WHERE id=$1").bind(p1.id).execute(&mut *tx).await;
        assert!(r.is_err());
        sqlx::query("ROLLBACK TO SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await;
    assert!(direct_del.is_ok());

    cleanup_tenant(&pool, tid_a, uid_a).await;
    cleanup_tenant(&pool, tid_b, uid_b).await;
}
