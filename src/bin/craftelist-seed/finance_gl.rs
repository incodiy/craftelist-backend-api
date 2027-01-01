use chrono::Utc;
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;
use craftelist_api::services::gl_ar_gateway_service::{
    create_gateway_settlement_in_tx, create_receivable_in_tx,
};
use craftelist_api::services::gl_core_service::provision_default_coa_in_tx;
use craftelist_api::services::gl_types::{
    CreateGatewaySettlementRequest, CreateReceivableRequest, SettlementItemInputDto,
};

use crate::f1_f2::SeedTenantContext;

/// Idempotent Wave D Finance FULL demo seeder (`CoA`, 18 mapping rules, sample B2B AR,
/// recurring expense, and gateway settlement with payment + negative refund).
pub async fn run_finance_gl_seed(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let outlet = tctx.out_pusat_id;
    let today = Utc::now().date_naive();

    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        provision_default_coa_in_tx(&mut tx, tid).await?;

        // Backfill useful_life_months safely (never exceed acquisition_cost)
        sqlx::query(
            "UPDATE capex_assets SET useful_life_months = 36, \
                    salvage_value = CASE WHEN salvage_value > acquisition_cost THEN 0 ELSE salvage_value END, \
                    depreciation_start_date = COALESCE(depreciation_start_date, purchase_date) \
             WHERE tenant_id = $1 AND useful_life_months IS NULL",
        )
        .bind(tid).execute(&mut *tx).await?;

        // Idempotent B2B customer + receivable
        let cust_id: Uuid = if let Some((existing,)) = sqlx::query_as::<_, (Uuid,)>(
            "SELECT id FROM tenant_customers WHERE tenant_id = $1 AND display_name = 'Cafe Kopi Senja B2B' AND deleted_at IS NULL LIMIT 1",
        ).bind(tid).fetch_optional(&mut *tx).await? {
            existing
        } else {
            let cid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO tenant_customers (id, tenant_id, display_name, email, is_b2b, credit_limit, payment_term_days, billing_address) \
                 VALUES ($1,$2,'Cafe Kopi Senja B2B','ap@kopisenja.demo.local',TRUE,10000000,14,'Jl. Braga No. 12, Bandung')",
            )
            .bind(cid).bind(tid).execute(&mut *tx).await?;
            cid
        };

        let inv_exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM customer_receivables WHERE tenant_id = $1 AND invoice_no = 'INV-B2B-SEED-001'",
        ).bind(tid).fetch_optional(&mut *tx).await?;
        if let Some((inv_id,)) = inv_exists {
            sqlx::query(
                "UPDATE customer_receivables SET outlet_id = COALESCE(outlet_id, $3), created_by_user_id = COALESCE(created_by_user_id, $4) \
                 WHERE id = $1 AND tenant_id = $2",
            )
            .bind(inv_id).bind(tid).bind(outlet).bind(owner)
            .execute(&mut *tx).await?;
        } else {
            let new_inv_id = create_receivable_in_tx(
                &mut tx,
                tid,
                &CreateReceivableRequest {
                    customer_id: cust_id,
                    order_id: None,
                    invoice_no: "INV-B2B-SEED-001".to_owned(),
                    due_date: today + chrono::Duration::days(14),
                    total_amount: Decimal::from(2_500_000),
                    notes: Some("Seed: Pasokan mingguan croissant B2B".to_owned()),
                },
            ).await?;
            sqlx::query(
                "UPDATE customer_receivables SET outlet_id = $3, created_by_user_id = $4 WHERE id = $1 AND tenant_id = $2",
            )
            .bind(new_inv_id).bind(tid).bind(outlet).bind(owner)
            .execute(&mut *tx).await?;
        }

        // Idempotent recurring expense
        let exp_cat: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM expense_categories WHERE tenant_id = $1 LIMIT 1",
        ).bind(tid).fetch_optional(&mut *tx).await?;
        if let Some((cat_id,)) = exp_cat {
            let rec_exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM recurring_expenses WHERE tenant_id = $1 AND name = 'Seed: Sewa Outlet Pusat'",
            ).bind(tid).fetch_optional(&mut *tx).await?;
            if rec_exists.is_none() {
                sqlx::query(
                    "INSERT INTO recurring_expenses (id, tenant_id, outlet_id, expense_category_id, name, amount, cadence, next_run_date, is_active) \
                     VALUES ($1,$2,$3,$4,'Seed: Sewa Outlet Pusat',8500000,'MONTHLY'::recurring_cadence,$5,TRUE)",
                )
                .bind(Uuid::now_v7()).bind(tid).bind(outlet).bind(cat_id)
                .bind(today + chrono::Duration::days(30)).execute(&mut *tx).await?;
            }
        }

        // Idempotent online gateway payment samples (1 settled in SEED-MT-PAYOUT-001, 1 unsettled T+0)
        let dyn_pm_id: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM payment_methods WHERE tenant_id = $1 AND code = 'QRIS-DYN' AND deleted_at IS NULL LIMIT 1",
        ).bind(tid).fetch_optional(&mut *tx).await?;

        let mut settled_op_id: Option<Uuid> = None;
        if let Some((pm_id,)) = dyn_pm_id {
            let ensure_gw_order = |order_no: &'static str, total: Decimal, paid_at_offset_days: i64, prov_ref: &'static str, fee: Decimal, idem: &'static str| {
                let pool_tx_note = format!("Seed: Transaksi online QRIS Dinamis ({prov_ref})");
                (order_no, total, paid_at_offset_days, prov_ref, fee, idem, pool_tx_note)
            };
            for (ono, tot, d_ago, pref, fee, idem, note) in [
                ensure_gw_order("SEED-GW-ORDER-001", Decimal::from(500_000), 2, "MT-TX-SEED-001", Decimal::from(3_500), "seed-op-gw-001"),
                ensure_gw_order("SEED-GW-ORDER-002", Decimal::from(245_000), 1, "MT-TX-SEED-002", Decimal::from(1_715), "seed-op-gw-002"),
            ] {
                let ord_id: Uuid = if let Some((eid,)) = sqlx::query_as::<_, (Uuid,)>(
                    "SELECT id FROM orders WHERE tenant_id = $1 AND order_no = $2 LIMIT 1",
                ).bind(tid).bind(ono).fetch_optional(&mut *tx).await? {
                    eid
                } else {
                    let oid = Uuid::now_v7();
                    let created = Utc::now() - chrono::Duration::days(d_ago);
                    sqlx::query(
                        "INSERT INTO orders \
                         (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, status, \
                          subtotal_amount, total_amount, paid_amount, idempotency_key, notes, completed_at, created_at) \
                         VALUES ($1,$2,$3,$4,'STOREFRONT_WEB'::order_channel,'WALK_IN'::order_type,'PICKUP'::order_fulfillment_type,\
                                 'COMPLETED'::order_status,$5,$5,$5,$6,$7,$8,$8)",
                    )
                    .bind(oid).bind(tid).bind(outlet).bind(ono).bind(tot)
                    .bind(format!("seed-ord-{ono}")).bind(&note).bind(created)
                    .execute(&mut *tx).await?;
                    oid
                };

                let op_id: Uuid = if let Some((epid,)) = sqlx::query_as::<_, (Uuid,)>(
                    "SELECT id FROM order_payments WHERE tenant_id = $1 AND idempotency_key = $2 LIMIT 1",
                ).bind(tid).bind(idem).fetch_optional(&mut *tx).await? {
                    epid
                } else {
                    let pid = Uuid::now_v7();
                    let paid_at = Utc::now() - chrono::Duration::days(d_ago);
                    sqlx::query(
                        "INSERT INTO order_payments \
                         (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, \
                          amount, gateway_fee_amount, gateway_channel_code, provider_ref, idempotency_key, paid_at) \
                         VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                                 $5,$6,'QRIS',$7,$8,$9)",
                    )
                    .bind(pid).bind(tid).bind(ord_id).bind(pm_id).bind(tot).bind(fee)
                    .bind(pref).bind(idem).bind(paid_at)
                    .execute(&mut *tx).await?;
                    pid
                };

                if ono == "SEED-GW-ORDER-001" {
                    settled_op_id = Some(op_id);
                }
            }
        }

        // Idempotent gateway settlement with positive PAYMENT + negative REFUND
        create_gateway_settlement_in_tx(
            &mut tx,
            tid,
            owner,
            &CreateGatewaySettlementRequest {
                provider: "MIDTRANS".to_owned(),
                payout_date: today,
                bank_reference: "SEED-MT-PAYOUT-001".to_owned(),
                net_received: Decimal::from(396_100),
                idempotency_key: "seed-gw-settle-001".to_owned(),
                items: vec![
                    SettlementItemInputDto {
                        order_payment_id: settled_op_id,
                        item_kind: "PAYMENT".to_owned(),
                        gross_amount: Decimal::from(500_000),
                        fee_amount: Decimal::from(3_500),
                        ppn_fee_amount: Decimal::from(385),
                        memo: Some("Batch QRIS harian (MT-TX-SEED-001)".to_owned()),
                    },
                    SettlementItemInputDto {
                        order_payment_id: None,
                        item_kind: "REFUND".to_owned(),
                        gross_amount: Decimal::from(-100_000),
                        fee_amount: Decimal::ZERO,
                        ppn_fee_amount: Decimal::ZERO,
                        memo: Some("Refund pesanan batal".to_owned()),
                    },
                ],
            },
        ).await?;

        Ok(((), tx))
    })
    .await?;

    Ok(())
}
