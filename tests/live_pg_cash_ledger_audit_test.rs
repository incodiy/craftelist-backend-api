use chrono::{NaiveDate, Utc};
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::services::finance_service::{
    compute_pnl_in_tx, create_cash_ledger_entry_in_tx, get_cash_ledger_summary_in_tx,
    list_cash_ledger_in_tx, reverse_cash_ledger_entry_in_tx, CashLedgerFilter, CashLedgerScope,
    CreateCashLedgerRequest, ReverseCashLedgerRequest,
};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn dec(s: &str) -> Decimal {
    s.parse::<Decimal>().expect("valid decimal")
}

async fn setup_tenant(pool: &sqlx::PgPool, tag: &str) -> (Uuid, Uuid, Uuid, Uuid) {
    let tid = Uuid::now_v7();
    let uid = Uuid::now_v7();
    let out_a = Uuid::now_v7();
    let out_b = Uuid::now_v7();
    let email = format!("owner-cl-{tag}@test.local");
    let slug = format!("test-cl-{tag}");
    let bname = format!("Bakery CL {tag}");
    let code_a = format!("A-{tag}");
    let code_b = format!("B-{tag}");

    with_auth_tx(pool, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,'Owner CL','hash')")
            .bind(uid).bind(&email).execute(&mut *tx).await.expect("user");
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, timezone, status) VALUES ($1,$2,$3,$4,'Asia/Jakarta','ACTIVE'::tenant_status)")
            .bind(tid).bind(&slug).bind(&bname).bind(uid).execute(&mut *tx).await.expect("tenant");
        sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role) VALUES ($1,$2,$3,'OWNER'::tenant_member_role)")
            .bind(Uuid::now_v7()).bind(tid).bind(uid).execute(&mut *tx).await.expect("member");
        Ok(((), tx))
    }).await.expect("auth tx");

    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) VALUES ($1,$2,$3,'Outlet A',$4,true)")
            .bind(out_a).bind(tid).bind(&code_a).bind(format!("qr-{code_a}")).execute(&mut *tx).await.expect("out a");
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) VALUES ($1,$2,$3,'Outlet B',$4,true)")
            .bind(out_b).bind(tid).bind(&code_b).bind(format!("qr-{code_b}")).execute(&mut *tx).await.expect("out b");
        Ok(((), tx))
    }).await.expect("outlet tx");

    (tid, uid, out_a, out_b)
}

async fn cleanup_test_tenant(admin_url: &str, tid: Uuid, uid: Uuid) {
    let admin = PgPoolOptions::new().max_connections(1).connect(admin_url).await.expect("admin pool");
    let mut tx = admin.begin().await.expect("admin begin");
    sqlx::query("ALTER TABLE cash_ledger_entries DISABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *tx).await.expect("disable trg");
    sqlx::query("DELETE FROM security_audit_logs WHERE tenant_id = $1").bind(tid).execute(&mut *tx).await.expect("del audit");
    sqlx::query("DELETE FROM cash_ledger_entries WHERE tenant_id = $1").bind(tid).execute(&mut *tx).await.expect("del cash");
    sqlx::query("DELETE FROM expense_categories WHERE tenant_id = $1").bind(tid).execute(&mut *tx).await.expect("del ec");
    sqlx::query("DELETE FROM outlets WHERE tenant_id = $1").bind(tid).execute(&mut *tx).await.expect("del out");
    sqlx::query("DELETE FROM tenant_memberships WHERE tenant_id = $1").bind(tid).execute(&mut *tx).await.expect("del tm");
    sqlx::query("DELETE FROM tenants WHERE id = $1").bind(tid).execute(&mut *tx).await.expect("del t");
    sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&mut *tx).await.expect("del u");
    sqlx::query("ALTER TABLE cash_ledger_entries ENABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *tx).await.expect("enable trg");
    tx.commit().await.expect("admin commit");
}

#[tokio::test]
async fn t_enh26_cash_ledger_append_only_reversal_scope_and_rls() {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let admin_url = std::env::var("MIGRATION_DATABASE_URL").ok();
    let pool = PgPoolOptions::new().max_connections(5).connect(&db_url).await.expect("pool");
    let tag_a = Uuid::now_v7().simple().to_string()[24..].to_owned();
    let tag_b = Uuid::now_v7().simple().to_string()[24..].to_owned();
    let (tid_a, uid_a, out_a, out_b) = setup_tenant(&pool, &tag_a).await;
    let (tid_b, uid_b, _, _) = setup_tenant(&pool, &tag_b).await;
    let today = NaiveDate::from_ymd_opt(2027, 1, 2).expect("date");
    let ts = today.and_hms_opt(10, 0, 0).expect("hms").and_utc();

    let (opex_id, sys_id) = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        let cat_priv = Uuid::now_v7();
        sqlx::query("INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation) VALUES ($1,$2,'PRIVTEST','Pribadi','PRIBADI'::expense_allocation)")
            .bind(cat_priv).bind(tid_a).execute(&mut *tx).await.expect("cat");

        assert!(create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-mismatch", &CreateCashLedgerRequest {
            outlet_id: Some(out_a), expense_category_id: Some(cat_priv),
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OPERATIONAL_EXPENSE".to_owned(), amount: dec("50000"),
            occurred_at: ts, notes: None, proof_asset_id: None,
        }).await.is_err());

        let (opex, created) = create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-opex-1", &CreateCashLedgerRequest {
            outlet_id: Some(out_a), expense_category_id: None,
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OPERATIONAL_EXPENSE".to_owned(), amount: dec("100000"),
            occurred_at: ts, notes: Some("Gas 12kg".to_owned()), proof_asset_id: None,
        }).await.expect("opex");
        assert!(created);

        let (replay, created2) = create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-opex-1", &CreateCashLedgerRequest {
            outlet_id: Some(out_a), expense_category_id: None,
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OPERATIONAL_EXPENSE".to_owned(), amount: dec("100000"),
            occurred_at: ts, notes: Some("Gas 12kg".to_owned()), proof_asset_id: None,
        }).await.expect("replay");
        assert!(!created2);
        assert_eq!(replay.id, opex.id);

        assert!(create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-opex-1", &CreateCashLedgerRequest {
            outlet_id: Some(out_a), expense_category_id: None,
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OPERATIONAL_EXPENSE".to_owned(), amount: dec("120000"),
            occurred_at: ts, notes: Some("Gas 12kg".to_owned()), proof_asset_id: None,
        }).await.is_err());

        let _ = create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-priv-1", &CreateCashLedgerRequest {
            outlet_id: None, expense_category_id: Some(cat_priv),
            allocation: "PRIBADI".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OWNER_DRAW".to_owned(), amount: dec("75000"),
            occurred_at: ts, notes: Some("Rumah".to_owned()), proof_asset_id: None,
        }).await.expect("priv");
        let _ = create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-out-b", &CreateCashLedgerRequest {
            outlet_id: Some(out_b), expense_category_id: None,
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "OPERATIONAL_EXPENSE".to_owned(), amount: dec("25000"),
            occurred_at: ts, notes: Some("Outlet B".to_owned()), proof_asset_id: None,
        }).await.expect("out b");

        assert!(create_cash_ledger_entry_in_tx(&mut tx, tid_a, uid_a, "cl-sys-manual", &CreateCashLedgerRequest {
            outlet_id: Some(out_a), expense_category_id: None,
            allocation: "BISNIS".to_owned(), direction: "OUT".to_owned(),
            entry_kind: "PAYROLL_EXPENSE".to_owned(), amount: dec("500000"),
            occurred_at: ts, notes: None, proof_asset_id: None,
        }).await.is_err());

        let sys_entry_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
                (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,'SUPPLIER_PAYMENT'::cash_entry_kind,10000,$4,'supplier_payments',$5,'cl-sys-row',$6)",
        )
        .bind(sys_entry_id).bind(tid_a).bind(out_a).bind(ts).bind(Uuid::now_v7()).bind(uid_a)
        .execute(&mut *tx).await.expect("sys row");

        let scoped = CashLedgerScope { allow_pribadi: false, enforce_outlet_scope: true, allowed_outlet_ids: vec![out_a] };
        let (s_rows, s_tot) = list_cash_ledger_in_tx(&mut tx, tid_a, CashLedgerFilter {
            allocation: Some("BISNIS".to_owned()), direction: None, entry_kind: None,
            expense_category_id: None, outlet_id: None, search: None, include_reversed: true,
            date_from: None, date_to: None, scope: scoped.clone(), page: 1, per_page: 20,
        }).await.expect("scoped list");
        assert_eq!(s_tot, 2); // opex + sys_entry on Outlet A only
        assert!(s_rows.iter().all(|r| r.outlet_id == Some(out_a)));

        let sum_scoped = get_cash_ledger_summary_in_tx(&mut tx, tid_a, CashLedgerFilter {
            allocation: Some("BISNIS".to_owned()), direction: None, entry_kind: None,
            expense_category_id: None, outlet_id: None, search: None, include_reversed: true,
            date_from: None, date_to: None, scope: scoped, page: 1, per_page: 20,
        }).await.expect("sum scoped");
        assert!(!sum_scoped.personal_visible);
        assert!(sum_scoped.personal_out_net.is_none());

        Ok(((opex.id, sys_entry_id), tx))
    }).await.expect("create tx");

    // Append-only UPDATE & DELETE must fail in separate transactions
    let upd_err = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        sqlx::query("UPDATE cash_ledger_entries SET amount=1 WHERE id=$1")
            .bind(opex_id).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await;
    assert!(upd_err.is_err(), "UPDATE on cash_ledger_entries must be blocked");

    let del_err = with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        sqlx::query("DELETE FROM cash_ledger_entries WHERE id=$1")
            .bind(opex_id).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await;
    assert!(del_err.is_err(), "DELETE on cash_ledger_entries must be blocked");

    // Reversal guards + P&L net math
    let owner_scope = CashLedgerScope { allow_pribadi: true, enforce_outlet_scope: false, allowed_outlet_ids: Vec::new() };
    with_tenant_tx(&pool, tid_a, uid_a, move |mut tx| async move {
        assert!(reverse_cash_ledger_entry_in_tx(
            &mut tx, tid_a, uid_a, sys_id, "cl-rev-sys",
            &ReverseCashLedgerRequest { reason: "Coba balik otomatis".to_owned() },
            &owner_scope,
        ).await.is_err());

        let (rev, created) = reverse_cash_ledger_entry_in_tx(
            &mut tx, tid_a, uid_a, opex_id, "cl-rev-1",
            &ReverseCashLedgerRequest { reason: "Salah input nominal".to_owned() },
            &owner_scope,
        ).await.expect("reverse");
        assert!(created);
        assert_eq!(rev.direction, "IN");
        assert_eq!(rev.reversal_of_id, Some(opex_id));

        assert!(reverse_cash_ledger_entry_in_tx(
            &mut tx, tid_a, uid_a, opex_id, "cl-rev-2",
            &ReverseCashLedgerRequest { reason: "Dobel balik".to_owned() },
            &owner_scope,
        ).await.is_err());

        assert!(reverse_cash_ledger_entry_in_tx(
            &mut tx, tid_a, uid_a, rev.id, "cl-rev-3",
            &ReverseCashLedgerRequest { reason: "Balik pembalik".to_owned() },
            &owner_scope,
        ).await.is_err());

        let today_now = Utc::now().date_naive();
        let pnl = compute_pnl_in_tx(&mut tx, tid_a, today.min(today_now), today.max(today_now), None).await.expect("pnl");
        assert_eq!(pnl.business_operational_expense, dec("25000"));
        assert_eq!(pnl.personal_cash_out, dec("75000"));
        Ok(((), tx))
    }).await.expect("rev tx");

    // Cross-tenant RLS isolation: Tenant B sees 0 rows of Tenant A
    with_tenant_tx(&pool, tid_b, uid_b, move |mut tx| async move {
        let (rows, tot) = list_cash_ledger_in_tx(&mut tx, tid_b, CashLedgerFilter {
            allocation: None, direction: None, entry_kind: None,
            expense_category_id: None, outlet_id: None, search: None, include_reversed: true,
            date_from: None, date_to: None,
            scope: CashLedgerScope { allow_pribadi: true, enforce_outlet_scope: false, allowed_outlet_ids: Vec::new() },
            page: 1, per_page: 20,
        }).await.expect("rls list");
        assert_eq!(tot, 0);
        assert!(rows.is_empty());
        Ok(((), tx))
    }).await.expect("rls tx");

    if let Some(ref url) = admin_url {
        cleanup_test_tenant(url, tid_a, uid_a).await;
        cleanup_test_tenant(url, tid_b, uid_b).await;
    }
}
