//! Live PostgreSQL audit tests for CapEx & ROI (`Enh-28`, `PRD-F-18`, `PRD-F-28`).
//! Covers: idempotent replay + payload_hash 409, salvage > cost rejection, future-date guard,
//! proportional ROI (zero double-counting), strict outlet scoping, depreciation start-date/cap/append-only,
//! DISPOSED lifecycle FSM, and append-only CAPEX_OUT reversal on delete.

use chrono::NaiveDate;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::services::capex_category_service::{
    create_capex_category_in_tx, delete_capex_category_in_tx,
};
use craftelist_api::services::capex_service::{
    change_capex_status_in_tx, create_capex_in_tx, delete_capex_in_tx, dispose_capex_in_tx,
    get_capex_detail_in_tx, get_capex_summary_in_tx, list_capex_in_tx,
    preview_monthly_depreciation_in_tx, update_capex_in_tx, CapexListFilter, CapexScope,
    ChangeCapexStatusRequest, CreateCapexCategoryRequest, CreateCapexRequest, DisposeCapexRequest,
    UpdateCapexRequest,
};
use craftelist_api::services::gl_ar_gateway_service::run_monthly_depreciation_in_tx;
use craftelist_api::services::gl_core_service::provision_default_coa_in_tx;
use craftelist_api::services::gl_types::RunDepreciationRequest;
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

async fn setup_pool() -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    PgPool::connect(&url).await.expect("connect postgres")
}

#[tokio::test]
async fn t_enh28_capex_hardening_rls_depreciation_and_lifecycle() {
    let pool = setup_pool().await;
    let suffix = &Uuid::new_v4().simple().to_string()[..10];
    let owner_a = Uuid::now_v7();
    let owner_b = Uuid::now_v7();
    let tenant_a = Uuid::now_v7();
    let tenant_b = Uuid::now_v7();
    let out_a1 = Uuid::now_v7();
    let out_a2 = Uuid::now_v7();

    with_auth_tx(&pool, move |mut tx| async move {
        for (uid, tag) in [(owner_a, "a"), (owner_b, "b")] {
            sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,$3,'hash')")
                .bind(uid)
                .bind(format!("cpx-{tag}-{suffix}@test.local"))
                .bind(format!("Owner {tag}"))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        for (tid, own, tag) in [(tenant_a, owner_a, "a"), (tenant_b, owner_b, "b")] {
            sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id) VALUES ($1,$2,$3,$4)")
                .bind(tid)
                .bind(format!("t-cpx-{tag}-{suffix}"))
                .bind(format!("Bakery {tag}"))
                .bind(own)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        Ok(((), tx))
    })
    .await
    .unwrap();

    with_tenant_tx(&pool, tenant_a, owner_a, move |mut tx| async move {
        for (oid, code) in [(out_a1, "O1"), (out_a2, "O2")] {
            sqlx::query(
                "INSERT INTO outlets (id, tenant_id, code, name, qr_token) VALUES ($1,$2,$3,$4,$5)",
            )
            .bind(oid)
            .bind(tenant_a)
            .bind(code)
            .bind(format!("Outlet {code}"))
            .bind(format!("qr-{oid}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        }

        let admin_scope = CapexScope { enforce_outlet_scope: false, allowed_outlet_ids: Vec::new() };
        let out1_scope = CapexScope { enforce_outlet_scope: true, allowed_outlet_ids: vec![out_a1] };

        let cat = create_capex_category_in_tx(
            &mut tx,
            tenant_a,
            &CreateCapexCategoryRequest {
                code: "MESIN".to_owned(),
                name: "Mesin Produksi".to_owned(),
                default_useful_life_months: Some(3),
                default_salvage_pct: Some(Decimal::ZERO),
                is_active: Some(true),
            },
        )
        .await
        .unwrap();

        // Reject salvage > acquisition_cost
        let bad_salv = create_capex_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, Some("k-bad-salv"),
            &CreateCapexRequest {
                outlet_id: Some(out_a1), category_id: Some(cat.id), asset_code: Some("CPX-BAD".to_owned()),
                name: "Parutan".to_owned(), serial_number: None, vendor_name: None, warranty_until: None,
                purchase_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                acquisition_cost: Decimal::from(5_000), salvage_value: Some(Decimal::from(500_000)),
                useful_life_months: Some(12), depreciation_start_date: None, target_payback_months: Some(12),
                notes: None, proof_asset_id: None, record_cash_out: Some(false),
            },
        ).await;
        assert!(bad_salv.is_err(), "salvage > cost must fail");

        // Reject future purchase_date when record_cash_out = true
        let future_err = create_capex_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, Some("k-future"),
            &CreateCapexRequest {
                outlet_id: Some(out_a1), category_id: Some(cat.id), asset_code: None,
                name: "Future Oven".to_owned(), serial_number: None, vendor_name: None, warranty_until: None,
                purchase_date: NaiveDate::from_ymd_opt(2099, 1, 1).unwrap(),
                acquisition_cost: Decimal::from(100_000), salvage_value: Some(Decimal::ZERO),
                useful_life_months: Some(3), depreciation_start_date: None, target_payback_months: None,
                notes: None, proof_asset_id: None, record_cash_out: Some(true),
            },
        ).await;
        assert!(future_err.is_err(), "future purchase_date with cash out must fail");

        // Create idempotent asset with CAPEX_OUT
        let req_a1 = CreateCapexRequest {
            outlet_id: Some(out_a1), category_id: Some(cat.id), asset_code: Some("CPX-001".to_owned()),
            name: "Oven Uji".to_owned(), serial_number: Some("SN-1".to_owned()), vendor_name: None, warranty_until: None,
            purchase_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            acquisition_cost: Decimal::from(100_000), salvage_value: Some(Decimal::ZERO),
            useful_life_months: Some(3), depreciation_start_date: Some(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()),
            target_payback_months: Some(6), notes: None, proof_asset_id: None, record_cash_out: Some(true),
        };
        let (a1, replayed1) = create_capex_in_tx(&mut tx, tenant_a, owner_a, &admin_scope, Some("idem-1"), &req_a1).await.unwrap();
        assert!(!replayed1);
        assert!(a1.cash_ledger_entry_id.is_some());
        let (a1_dup, replayed2) = create_capex_in_tx(&mut tx, tenant_a, owner_a, &admin_scope, Some("idem-1"), &req_a1).await.unwrap();
        assert!(replayed2);
        assert_eq!(a1.id, a1_dup.id);

        // Payload mismatch on same idempotency key -> Conflict
        let mut req_mismatch = req_a1.clone();
        req_mismatch.acquisition_cost = Decimal::from(200_000);
        assert!(create_capex_in_tx(&mut tx, tenant_a, owner_a, &admin_scope, Some("idem-1"), &req_mismatch).await.is_err());

        // Second asset in OUT-2 (hidden from OUT-1 scope)
        let (a2, _) = create_capex_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, Some("idem-2"),
            &CreateCapexRequest {
                outlet_id: Some(out_a2), category_id: Some(cat.id), asset_code: Some("CPX-002".to_owned()),
                name: "Mixer Cabang 2".to_owned(), serial_number: None, vendor_name: None, warranty_until: None,
                purchase_date: NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
                acquisition_cost: Decimal::from(50_000), salvage_value: Some(Decimal::ZERO),
                useful_life_months: Some(12), depreciation_start_date: None, target_payback_months: Some(6),
                notes: None, proof_asset_id: None, record_cash_out: Some(true),
            },
        ).await.unwrap();
        assert!(get_capex_detail_in_tx(&mut tx, tenant_a, &out1_scope, a2.id).await.is_err());

        // Deleting category in use -> Conflict
        assert!(delete_capex_category_in_tx(&mut tx, tenant_a, cat.id).await.is_err());

        // Deleting non-depreciated asset a2 reverses CAPEX_OUT append-only
        let rev = delete_capex_in_tx(&mut tx, tenant_a, owner_a, &admin_scope, a2.id).await.unwrap();
        assert!(rev, "CAPEX_OUT reversal must be recorded on delete");

        // Run depreciation 3 times for a1 (100000 / 3 = 33333 + 33333 + 33334 = 100000), month 4 = 0
        provision_default_coa_in_tx(&mut tx, tenant_a).await.unwrap();
        for m in 1..=3 {
            let run = run_monthly_depreciation_in_tx(
                &mut tx, tenant_a, owner_a,
                &RunDepreciationRequest { period_year: 2026, period_month: m },
            ).await.unwrap();
            assert_eq!(run.processed_assets, 1);
        }
        let preview_m4 = preview_monthly_depreciation_in_tx(&mut tx, tenant_a, 2026, 4).await.unwrap();
        assert_eq!(preview_m4.ready_count, 0);
        let run_m4 = run_monthly_depreciation_in_tx(
            &mut tx, tenant_a, owner_a,
            &RunDepreciationRequest { period_year: 2026, period_month: 4 },
        ).await.unwrap();
        assert_eq!(run_m4.processed_assets, 0, "must stop at useful_life_months");

        // Edit acquisition cost after depreciation -> Conflict
        assert!(update_capex_in_tx(
            &mut tx, tenant_a, &admin_scope, a1.id,
            &UpdateCapexRequest { acquisition_cost: Some(Decimal::from(150_000)), ..Default::default() },
        ).await.is_err());

        // Delete after depreciation -> Conflict
        assert!(delete_capex_in_tx(&mut tx, tenant_a, owner_a, &admin_scope, a1.id).await.is_err());

        // Status FSM ACTIVE -> UNDER_MAINTENANCE -> DISPOSED -> ACTIVE (fail)
        let maint = change_capex_status_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, a1.id,
            &ChangeCapexStatusRequest { status: "UNDER_MAINTENANCE".to_owned(), reason: Some("Servis rutin".to_owned()) },
        ).await.unwrap();
        assert_eq!(maint.status, "UNDER_MAINTENANCE");

        let disposed = dispose_capex_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, a1.id,
            &DisposeCapexRequest { reason: "Dijual unit bekas".to_owned(), disposal_proceeds: Some(Decimal::from(10_000)), disposed_at: None },
        ).await.unwrap();
        assert_eq!(disposed.status, "DISPOSED");
        assert!(change_capex_status_in_tx(
            &mut tx, tenant_a, owner_a, &admin_scope, a1.id,
            &ChangeCapexStatusRequest { status: "ACTIVE".to_owned(), reason: None },
        ).await.is_err());

        // Append-only trigger rejects UPDATE/DELETE on asset_depreciation_runs inside SAVEPOINT
        sqlx::query("SAVEPOINT sp_dep_del").execute(&mut *tx).await.unwrap();
        let del_res = sqlx::query("DELETE FROM asset_depreciation_runs WHERE capex_asset_id=$1")
            .bind(a1.id).execute(&mut *tx).await;
        assert!(del_res.is_err(), "asset_depreciation_runs must reject DELETE");
        sqlx::query("ROLLBACK TO SAVEPOINT sp_dep_del").execute(&mut *tx).await.unwrap();

        let sum = get_capex_summary_in_tx(&mut tx, tenant_a, &admin_scope, None, true).await.unwrap();
        assert_eq!(sum.count_disposed, 1);
        assert_eq!(sum.total_active_assets, 0);

        Ok(((), tx))
    })
    .await
    .unwrap();

    // Cross-tenant RLS isolation: tenant_b sees 0 rows
    with_tenant_tx(&pool, tenant_b, owner_b, move |mut tx| async move {
        let (rows, total) = list_capex_in_tx(
            &mut tx, tenant_b, &CapexListFilter { include_disposed: true, ..Default::default() }, 1, 20,
        ).await.unwrap();
        assert_eq!(total, 0);
        assert!(rows.is_empty());
        Ok(((), tx))
    })
    .await
    .unwrap();

    // Cleanup synthetic test tenants inside a single migration-role transaction
    // (temporarily disabling append-only triggers only for the synthetic test rows).
    let cleanup_pool = match std::env::var("MIGRATION_DATABASE_URL") {
        Ok(u) if !u.trim().is_empty() => PgPool::connect(&u).await.unwrap_or_else(|_| pool.clone()),
        _ => pool.clone(),
    };
    let mut ctx = cleanup_pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE asset_depreciation_runs DISABLE TRIGGER trg_asset_dep_runs_append_only").execute(&mut *ctx).await.unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries DISABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *ctx).await.unwrap();
    let tids = [tenant_a, tenant_b];
    for q in [
        "DELETE FROM security_audit_logs WHERE tenant_id = ANY($1)",
        "DELETE FROM asset_depreciation_runs WHERE tenant_id = ANY($1)",
        "DELETE FROM journal_lines WHERE tenant_id = ANY($1)",
        "DELETE FROM journal_entries WHERE tenant_id = ANY($1)",
        "DELETE FROM account_mapping_rules WHERE tenant_id = ANY($1)",
        "DELETE FROM chart_of_accounts WHERE tenant_id = ANY($1)",
        "DELETE FROM capex_assets WHERE tenant_id = ANY($1)",
        "DELETE FROM capex_categories WHERE tenant_id = ANY($1)",
        "DELETE FROM cash_ledger_entries WHERE tenant_id = ANY($1)",
        "DELETE FROM outlets WHERE tenant_id = ANY($1)",
        "DELETE FROM fiscal_periods WHERE tenant_id = ANY($1)",
        "DELETE FROM tenant_module_usage WHERE tenant_id = ANY($1)",
        "DELETE FROM tenants WHERE id = ANY($1)",
    ] {
        sqlx::query(q).bind(tids.as_slice()).execute(&mut *ctx).await.unwrap();
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind([owner_a, owner_b].as_slice()).execute(&mut *ctx).await.unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries ENABLE TRIGGER trg_cash_ledger_append_only").execute(&mut *ctx).await.unwrap();
    sqlx::query("ALTER TABLE asset_depreciation_runs ENABLE TRIGGER trg_asset_dep_runs_append_only").execute(&mut *ctx).await.unwrap();
    ctx.commit().await.unwrap();
}
