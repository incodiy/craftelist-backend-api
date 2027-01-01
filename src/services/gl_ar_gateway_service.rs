use craftelist_core::{compute_straight_line_period_depreciation, CapexStatus, DepreciationPeriodInput};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gateway_recon_service::create_settlement_v2_in_tx;
use crate::services::gateway_recon_types::{CreateSettlementItemV2, CreateSettlementV2Request};
use crate::services::gl_journal_service::{
    assert_period_open_in_tx, post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput,
};
use crate::services::gl_types::{
    map_gl_db_err, mark_finance_full_usage_in_tx, AssetDepreciationRunDto,
    CreateGatewaySettlementRequest, CreateReceivableRequest, CreateRecurringExpenseRequest,
    CustomerReceivableDto, GatewaySettlementDto, PayReceivableRequest, RecurringExpenseDto,
    RunDepreciationRequest,
};
use crate::services::receivable_ops_service::{record_receivable_payment_in_tx, RecordReceivablePaymentRequest};
use chrono::{DateTime, NaiveDate, Utc};

pub async fn list_receivables_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<CustomerReceivableDto>> {
    type ReceivableRow = (Uuid, Uuid, String, String, NaiveDate, Decimal, Decimal, String, Option<String>);
    let rows: Vec<ReceivableRow> = sqlx::query_as(
        "SELECT r.id, r.customer_id, c.display_name, r.invoice_no, r.due_date, r.total_amount, r.paid_amount, r.status::text, r.notes \
         FROM customer_receivables r JOIN tenant_customers c ON c.id = r.customer_id \
         WHERE r.tenant_id = $1 AND r.deleted_at IS NULL ORDER BY r.due_date ASC LIMIT 200",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| CustomerReceivableDto {
        id: r.0, customer_id: r.1, customer_name: r.2, invoice_no: r.3,
        due_date: r.4, total_amount: r.5, paid_amount: r.6, status: r.7, notes: r.8,
    }).collect())
}

pub async fn create_receivable_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, req: &CreateReceivableRequest) -> AppResult<Uuid> {
    if req.total_amount <= Decimal::ZERO { return Err(AppError::validation("total_amount", "Nominal piutang harus > 0")); }
    let clean_notes = req.notes.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ammonia::clean);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO customer_receivables (id, tenant_id, customer_id, order_id, invoice_no, due_date, total_amount, paid_amount, status, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,0,'OPEN'::receivable_status,$8)",
    ).bind(id).bind(tenant_id).bind(req.customer_id).bind(req.order_id).bind(req.invoice_no.trim())
    .bind(req.due_date).bind(craftelist_core::round_scale4(req.total_amount)).bind(&clean_notes)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

/// Delegates to `Enh-27` append-only `record_receivable_payment_in_tx` (zero bypass!).
pub async fn pay_receivable_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
    idem_key: &str,
    req: &PayReceivableRequest,
) -> AppResult<()> {
    let pm_id = match req.payment_method_id {
        Some(mid) => mid,
        None => sqlx::query_scalar(
            "SELECT id FROM payment_methods WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL \
             ORDER BY (channel_type = 'MANUAL_TRANSFER'::payment_channel_type) DESC, created_at ASC LIMIT 1",
        ).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?
        .ok_or_else(|| AppError::validation("payment_method_id", "Tidak ada metode pembayaran aktif"))?,
    };
    let _ = record_receivable_payment_in_tx(tx, tenant_id, actor_user_id, id, idem_key, &RecordReceivablePaymentRequest {
        payment_method_id: pm_id, amount: req.amount, paid_at: None, proof_asset_id: None, notes: req.notes.clone(),
    }).await?;
    Ok(())
}

pub async fn list_depreciation_runs_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<AssetDepreciationRunDto>> {
    type DepRunRow = (Uuid, Uuid, String, i32, i32, Decimal, Option<Uuid>);
    let rows: Vec<DepRunRow> = sqlx::query_as(
        "SELECT d.id, d.capex_asset_id, c.name, d.period_year, d.period_month, d.amount, d.journal_entry_id \
         FROM asset_depreciation_runs d JOIN capex_assets c ON c.id = d.capex_asset_id \
         WHERE d.tenant_id = $1 ORDER BY d.period_year DESC, d.period_month DESC LIMIT 200",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| AssetDepreciationRunDto {
        id: r.0, capex_asset_id: r.1, asset_name: r.2, period_year: r.3, period_month: r.4, amount: r.5, journal_entry_id: r.6,
    }).collect())
}

pub struct DepreciationRunSummary {
    pub processed_assets: usize,
    pub skipped_assets: usize,
    pub total_amount: Decimal,
}

pub async fn run_monthly_depreciation_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &RunDepreciationRequest,
) -> AppResult<DepreciationRunSummary> {
    if !(1..=12).contains(&req.period_month) {
        return Err(AppError::validation("period_month", "Bulan periode harus 1–12"));
    }
    let entry_date = NaiveDate::from_ymd_opt(req.period_year, req.period_month as u32, 1)
        .ok_or_else(|| AppError::validation("period_year", "Periode tidak valid"))?;
    assert_period_open_in_tx(tx, tenant_id, entry_date).await?;

    type DepAssetRow = (Uuid, Option<Uuid>, String, String, Decimal, Decimal, Option<i32>, NaiveDate);
    let assets: Vec<DepAssetRow> = sqlx::query_as(
        "SELECT id, outlet_id, name, status::text, acquisition_cost, salvage_value, useful_life_months, \
                COALESCE(depreciation_start_date, purchase_date) \
         FROM capex_assets WHERE tenant_id = $1 AND deleted_at IS NULL AND status <> 'DISPOSED'::capex_status \
         ORDER BY purchase_date ASC, id ASC FOR UPDATE",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let (mut count, mut skipped, mut total_amount) = (0usize, 0usize, Decimal::ZERO);
    for (aid, outlet_id, name, status_raw, cost, salvage, life, dep_start) in assets {
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM asset_depreciation_runs WHERE tenant_id = $1 AND capex_asset_id = $2 AND period_year = $3 AND period_month = $4",
        ).bind(tenant_id).bind(aid).bind(req.period_year).bind(req.period_month).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
        if exists.is_some() { skipped += 1; continue; }
        let (acc_dep, run_cnt): (Decimal, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(amount), 0), COUNT(*)::bigint FROM asset_depreciation_runs WHERE tenant_id = $1 AND capex_asset_id = $2",
        ).bind(tenant_id).bind(aid).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
        let eval = compute_straight_line_period_depreciation(&DepreciationPeriodInput {
            status: CapexStatus::parse(&status_raw).unwrap_or(CapexStatus::Active),
            acquisition_cost: cost, salvage_value: salvage, useful_life_months: life,
            depreciation_start_date: dep_start, already_depreciated: acc_dep, months_already_run: run_cnt,
            period_year: req.period_year, period_month: req.period_month as u32,
        }).map_err(|e| AppError::validation("capex", e.to_string()))?;
        if eval.amount <= Decimal::ZERO { skipped += 1; continue; }
        let jid = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, outlet_id, MappedEventJournalInput {
            actor_user_id, event_type: "capex_depreciation", entry_date, amount: eval.amount,
            description: &format!("Penyusutan {name} {:04}-{:02}", req.period_year, req.period_month),
            idempotency_key: &format!("dep-{aid}-{:04}{:02}", req.period_year, req.period_month),
        }).await?;
        sqlx::query(
            "INSERT INTO asset_depreciation_runs (id, tenant_id, capex_asset_id, period_year, period_month, amount, journal_entry_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        ).bind(Uuid::now_v7()).bind(tenant_id).bind(aid).bind(req.period_year).bind(req.period_month)
        .bind(eval.amount).bind(jid).execute(&mut **tx).await.map_err(map_gl_db_err)?;
        total_amount += eval.amount;
        count += 1;
    }
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(DepreciationRunSummary { processed_assets: count, skipped_assets: skipped, total_amount: craftelist_core::round_scale4(total_amount) })
}

pub async fn list_recurring_expenses_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<RecurringExpenseDto>> {
    type RecExpRow = (Uuid, Option<Uuid>, Uuid, String, String, Decimal, String, NaiveDate, bool);
    let rows: Vec<RecExpRow> = sqlx::query_as(
        "SELECT r.id, r.outlet_id, r.expense_category_id, c.name, r.name, r.amount, r.cadence::text, r.next_run_date, r.is_active \
         FROM recurring_expenses r JOIN expense_categories c ON c.id = r.expense_category_id \
         WHERE r.tenant_id = $1 AND r.deleted_at IS NULL ORDER BY r.next_run_date ASC",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| RecurringExpenseDto {
        id: r.0, outlet_id: r.1, expense_category_id: r.2, category_name: r.3,
        name: r.4, amount: r.5, cadence: r.6, next_run_date: r.7, is_active: r.8,
    }).collect())
}

pub async fn create_recurring_expense_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, req: &CreateRecurringExpenseRequest) -> AppResult<Uuid> {
    let cad = req.cadence.trim().to_ascii_uppercase();
    if !matches!(cad.as_str(), "MONTHLY" | "QUARTERLY" | "YEARLY") {
        return Err(AppError::validation("cadence", "Cadence harus MONTHLY, QUARTERLY, atau YEARLY"));
    }
    if req.amount <= Decimal::ZERO { return Err(AppError::validation("amount", "Nominal beban rutin harus > 0")); }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO recurring_expenses (id, tenant_id, outlet_id, expense_category_id, name, amount, cadence, next_run_date, is_active) \
         VALUES ($1,$2,$3,$4,$5,$6,$7::recurring_cadence,$8,TRUE)",
    ).bind(id).bind(tenant_id).bind(req.outlet_id).bind(req.expense_category_id)
    .bind(ammonia::clean(req.name.trim())).bind(req.amount).bind(&cad).bind(req.next_run_date)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

pub async fn list_gateway_settlements_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<GatewaySettlementDto>> {
    type SRow = (Uuid, String, NaiveDate, String, Decimal, Decimal, Decimal, Decimal, Decimal, Option<Uuid>, i64, DateTime<Utc>);
    let rows: Vec<SRow> = sqlx::query_as(
        "SELECT s.id, s.provider::text, s.payout_date, s.bank_reference, s.gross_amount, s.total_mdr_fee, \
                s.total_ppn_fee, s.variance_amount, s.net_received, s.journal_entry_id, COUNT(i.id), s.created_at \
         FROM gateway_settlements s LEFT JOIN gateway_settlement_items i ON i.settlement_id = s.id \
         WHERE s.tenant_id = $1 GROUP BY s.id ORDER BY s.payout_date DESC, s.created_at DESC LIMIT 100",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| GatewaySettlementDto {
        id: r.0, provider: r.1, payout_date: r.2, bank_reference: r.3, gross_amount: r.4, total_mdr_fee: r.5,
        total_ppn_fee: r.6, variance_amount: r.7, net_received: r.8, journal_entry_id: r.9, items_count: r.10, created_at: r.11,
    }).collect())
}

/// Delegates to hardened `Enh-30` `create_settlement_v2_in_tx` (zero duplicate logic).
pub async fn create_gateway_settlement_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateGatewaySettlementRequest,
) -> AppResult<Uuid> {
    let v2 = CreateSettlementV2Request {
        provider: req.provider.clone(),
        payout_date: req.payout_date,
        bank_reference: req.bank_reference.clone(),
        net_received: req.net_received,
        idempotency_key: req.idempotency_key.clone(),
        outlet_id: None,
        proof_asset_id: None,
        items: req
            .items
            .iter()
            .map(|i| CreateSettlementItemV2 {
                order_payment_id: i.order_payment_id,
                item_kind: i.item_kind.clone(),
                gross_amount: i.gross_amount,
                fee_amount: i.fee_amount,
                ppn_fee_amount: i.ppn_fee_amount,
                memo: i.memo.clone(),
            })
            .collect(),
    };
    let (id, _) = create_settlement_v2_in_tx(tx, tenant_id, actor_user_id, &v2).await?;
    Ok(id)
}
