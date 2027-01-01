use chrono::{Duration, NaiveDate, Utc};
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::services::finance_service::{
    compute_pnl_in_tx, create_cash_ledger_entry_in_tx, list_cash_ledger_in_tx, CashLedgerFilter,
    CashLedgerScope, CreateCashLedgerRequest,
};
use craftelist_api::worker::jobs::{sweep_expired_reservations, transition_billing_grace};
use rust_decimal::Decimal;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

fn dec(s: &str) -> Decimal {
    s.parse::<Decimal>().unwrap()
}

async fn test_pool() -> sqlx::PgPool {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pool")
}

async fn setup_tenant_and_outlet(pool: &sqlx::PgPool, suffix: &str) -> (Uuid, Uuid, Uuid, Uuid) {
    let tid = Uuid::now_v7();
    let uid = Uuid::now_v7();
    let oid = Uuid::now_v7();
    let pm_id = Uuid::now_v7();
    let email = format!("owner-5g-{suffix}@test.local");
    let slug = format!("test-5g-{suffix}");
    let bname = format!("Bakery 5g {suffix}");
    let ocode = format!("O-{suffix}");

    with_auth_tx(pool, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,'Owner Test','hash')",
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

    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) \
             VALUES ($1,$2,$3,'Outlet 5g',$4,true)",
        )
        .bind(oid)
        .bind(tid)
        .bind(&ocode)
        .bind(format!("qr-{ocode}"))
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_active) \
             VALUES ($1,$2,'TUNAI','Tunai','CASH'::payment_channel_type,true)",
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

    (tid, uid, oid, pm_id)
}

#[tokio::test]
async fn t_5g_01_pnl_double_count_free_and_cross_month_ac5() {
    let pool = test_pool().await;
    let suffix = Uuid::new_v4().simple().to_string();
    let suffix = &suffix[..8];
    let (tid, uid, oid, pm_id) = setup_tenant_and_outlet(&pool, suffix).await;

    let nov_date = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
    let dec_date = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let nov_ts = nov_date.and_hms_opt(10, 0, 0).unwrap().and_utc();
    let dec_ts = dec_date.and_hms_opt(10, 0, 0).unwrap().and_utc();

    with_tenant_tx(&pool, tid, uid, move |mut tx| async move {
        let ord_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO orders \
                (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, \
                 status, total_amount, paid_amount, total_direct_cogs_snapshot, completed_at, idempotency_key) \
             VALUES ($1,$2,$3,'ORD-5G-1','WEB_POS'::order_channel,'PRE_ORDER'::order_type,\
                     'PICKUP'::order_fulfillment_type,'REFUNDED'::order_status,\
                     220000,220000,100000,$4,'k-ord-5g-1')",
        )
        .bind(ord_id)
        .bind(tid)
        .bind(oid)
        .bind(dec_ts)
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, amount, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,'DEPOSIT_DP'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,50000,'k-dp',$5)",
        )
        .bind(Uuid::now_v7())
        .bind(tid)
        .bind(ord_id)
        .bind(pm_id)
        .bind(nov_ts)
        .execute(&mut *tx)
        .await
        .unwrap();

        let jan_ts = NaiveDate::from_ymd_opt(2027, 1, 5)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap()
            .and_utc();
        sqlx::query(
            "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, amount, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,'REFUND'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,20000,'k-ref',$5)",
        )
        .bind(Uuid::now_v7())
        .bind(tid)
        .bind(ord_id)
        .bind(pm_id)
        .bind(jan_ts)
        .execute(&mut *tx)
        .await
        .unwrap();

        for (alloc, kind, amt, key) in [
            ("BISNIS", "OPERATIONAL_EXPENSE", "40000", "k-c1"),
            ("PRIBADI", "OWNER_DRAW", "99000", "k-c2"),
        ] {
            let (entry, created) = create_cash_ledger_entry_in_tx(
                &mut tx,
                tid,
                uid,
                key,
                &CreateCashLedgerRequest {
                    outlet_id: Some(oid),
                    expense_category_id: None,
                    allocation: alloc.to_owned(),
                    direction: "OUT".to_owned(),
                    entry_kind: kind.to_owned(),
                    amount: dec(amt),
                    occurred_at: dec_ts,
                    notes: None,
                    proof_asset_id: None,
                },
            )
            .await
            .unwrap();
            assert!(created);
            assert_eq!(entry.amount, dec(amt));
        }

        // System-linked entries (SUPPLIER_PAYMENT, CAPEX_OUT) must be rejected on manual create
        // and recorded via their source module with ref_table/ref_id.
        for (kind, amt, key, ref_tbl) in [
            ("SUPPLIER_PAYMENT", "500000", "k-c3", "supplier_payments"),
            ("CAPEX_OUT", "1000000", "k-c4", "capex_assets"),
        ] {
            assert!(create_cash_ledger_entry_in_tx(
                &mut tx,
                tid,
                uid,
                &format!("{key}-manual"),
                &CreateCashLedgerRequest {
                    outlet_id: Some(oid),
                    expense_category_id: None,
                    allocation: "BISNIS".to_owned(),
                    direction: "OUT".to_owned(),
                    entry_kind: kind.to_owned(),
                    amount: dec(amt),
                    occurred_at: dec_ts,
                    notes: None,
                    proof_asset_id: None,
                },
            )
            .await
            .is_err());
            sqlx::query(
                "INSERT INTO cash_ledger_entries \
                    (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, ref_table, ref_id, idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,$4::cash_entry_kind,$5,$6,$7,$8,$9,$10)",
            )
            .bind(Uuid::now_v7()).bind(tid).bind(oid).bind(kind).bind(dec(amt)).bind(dec_ts)
            .bind(ref_tbl).bind(Uuid::now_v7()).bind(key).bind(uid)
            .execute(&mut *tx)
            .await
            .unwrap();
        }

        let nov_pnl = compute_pnl_in_tx(&mut tx, tid, nov_date, nov_date, None)
            .await
            .unwrap();
        assert_eq!(nov_pnl.gross_revenue_completed, Decimal::ZERO);
        assert_eq!(nov_pnl.net_business_profit, Decimal::ZERO);

        let dec_pnl = compute_pnl_in_tx(&mut tx, tid, dec_date, dec_date, None)
            .await
            .unwrap();
        assert_eq!(dec_pnl.gross_revenue_completed, dec("220000"));
        assert_eq!(dec_pnl.refund_contra_revenue, Decimal::ZERO);
        assert_eq!(dec_pnl.direct_cogs_actual, dec("100000"));
        assert_eq!(dec_pnl.gross_profit, dec("120000"));
        assert_eq!(dec_pnl.business_operational_expense, dec("40000"));
        assert_eq!(dec_pnl.net_business_profit, dec("80000"));
        assert_eq!(dec_pnl.personal_cash_out, dec("99000"));

        let jan_date = NaiveDate::from_ymd_opt(2027, 1, 5).unwrap();
        let jan_pnl = compute_pnl_in_tx(&mut tx, tid, jan_date, jan_date, None)
            .await
            .unwrap();
        assert_eq!(jan_pnl.refund_contra_revenue, dec("20000"));
        assert_eq!(jan_pnl.net_revenue, dec("-20000"));

        let (rows, total) = list_cash_ledger_in_tx(
            &mut tx,
            tid,
            CashLedgerFilter {
                allocation: Some("BISNIS".to_owned()),
                direction: None,
                entry_kind: None,
                expense_category_id: None,
                outlet_id: None,
                search: None,
                include_reversed: true,
                date_from: None,
                date_to: None,
                scope: CashLedgerScope {
                    allow_pribadi: true,
                    enforce_outlet_scope: false,
                    allowed_outlet_ids: Vec::new(),
                },
                page: 1,
                per_page: 20,
            },
        )
        .await
        .unwrap();
        assert_eq!(total, 3);
        assert_eq!(rows.len(), 3);

        Ok(((), tx))
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn t_5g_02_worker_ttl_sweeper_and_billing_grace() {
    let pool = test_pool().await;
    let suffix = Uuid::new_v4().simple().to_string();
    let suffix = &suffix[..8];
    let (tid, uid, oid, _pm_id) = setup_tenant_and_outlet(&pool, suffix).await;

    let pickup = Utc::now().date_naive() + Duration::days(2);
    let quota_id = Uuid::now_v7();
    let ord_id = Uuid::now_v7();
    let sub_id = Uuid::now_v7();
    let order_no = format!("TTL-{suffix}");
    let idem_key = format!("k-ttl-{suffix}");

    with_tenant_tx(&pool, tid, uid, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO po_daily_quotas (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed) \
             VALUES ($1,$2,$3,$4,10,2,0)",
        )
        .bind(quota_id)
        .bind(tid)
        .bind(oid)
        .bind(pickup)
        .execute(&mut *tx)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO orders \
                (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, \
                 status, pickup_date, reservation_expires_at, total_amount, paid_amount, idempotency_key) \
             VALUES ($1,$2,$3,$4,'STOREFRONT_WEB'::order_channel,'PRE_ORDER'::order_type,\
                     'PICKUP'::order_fulfillment_type,'PENDING_PAYMENT'::order_status,\
                     $5,NOW() - INTERVAL '5 minutes',50000,0,$6)",
        )
        .bind(ord_id)
        .bind(tid)
        .bind(oid)
        .bind(&order_no)
        .bind(pickup)
        .bind(&idem_key)
        .execute(&mut *tx)
        .await
        .unwrap();

        let plan_id: Uuid = sqlx::query_scalar("SELECT id FROM subscription_plans LIMIT 1")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tenant_subscriptions \
                (id, tenant_id, plan_id, billing_mode, billing_cycle, status, current_period_start, current_period_end) \
             VALUES ($1,$2,$3,'PAID'::subscription_billing_mode,'MONTHLY'::subscription_billing_cycle,\
                     'ACTIVE'::subscription_status,NOW() - INTERVAL '32 days',NOW() - INTERVAL '2 days')",
        )
        .bind(sub_id)
        .bind(tid)
        .bind(plan_id)
        .execute(&mut *tx)
        .await
        .unwrap();

        Ok(((), tx))
    })
    .await
    .unwrap();

    let expired = sweep_expired_reservations(&pool).await.unwrap();
    assert!(expired >= 1);

    let (to_grace, _) = transition_billing_grace(&pool).await.unwrap();
    assert!(to_grace >= 1);

    with_tenant_tx(&pool, tid, uid, move |mut tx| async move {
        let (status,): (String,) = sqlx::query_as("SELECT status::text FROM orders WHERE id=$1")
            .bind(ord_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(status, "EXPIRED");

        let (sub_status,): (String,) =
            sqlx::query_as("SELECT status::text FROM tenant_subscriptions WHERE id=$1")
                .bind(sub_id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(sub_status, "GRACE_PERIOD");

        Ok(((), tx))
    })
    .await
    .unwrap();
}
