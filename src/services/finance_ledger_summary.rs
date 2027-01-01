//! Server-side KPI summary and chart aggregations for Cash Ledger (`Enh-26`).

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::finance_ledger_service::{CASH_JOINS, FILTER_WHERE};
use crate::services::finance_ledger_types::{
    escape_ilike, CashLedgerCategoryBreakdownDto, CashLedgerDailyPointDto, CashLedgerFilter,
    CashLedgerKindBreakdownDto, CashLedgerSummaryDto,
};
use crate::services::recipe_hpp_types::map_db_err;

pub async fn get_cash_ledger_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: CashLedgerFilter,
) -> AppResult<CashLedgerSummaryDto> {
    let search = f
        .search
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(escape_ilike);

    type TotalsRow = (
        Decimal,
        Decimal,
        Decimal,
        Decimal,
        Decimal,
        Decimal,
        Decimal,
        Decimal,
        i64,
        i64,
    );
    let totals_sql = format!(
        "SELECT \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.direction='IN' THEN c.amount ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.direction='OUT' THEN c.amount ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.entry_kind='OPERATIONAL_EXPENSE' THEN CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.entry_kind='PAYROLL_EXPENSE' THEN CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.entry_kind='SUPPLIER_PAYMENT' THEN CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.entry_kind='CAPEX_OUT' THEN CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.entry_kind='PO_DEPOSIT_LIABILITY' THEN CASE WHEN c.direction='IN' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='PRIBADI' THEN CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COUNT(*), \
            COUNT(*) FILTER (WHERE rev.id IS NOT NULL OR c.reversal_of_id IS NOT NULL) \
         {CASH_JOINS} WHERE {FILTER_WHERE}"
    );
    let tr: TotalsRow = sqlx::query_as(&totals_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(true)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let daily_sql = format!(
        "SELECT (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date AS d, \
                COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.direction='IN' THEN c.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN c.allocation='BISNIS' AND c.direction='OUT' THEN c.amount ELSE 0 END), 0) \
         {CASH_JOINS} WHERE {FILTER_WHERE} GROUP BY 1 ORDER BY 1 ASC"
    );
    let daily_rows: Vec<(NaiveDate, Decimal, Decimal)> = sqlx::query_as(&daily_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(true)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let kind_sql = format!(
        "SELECT c.entry_kind::text, c.allocation::text, \
                COALESCE(SUM(CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END), 0), \
                COUNT(*) FILTER (WHERE c.reversal_of_id IS NULL) \
         {CASH_JOINS} WHERE {FILTER_WHERE} \
         GROUP BY 1, 2 ORDER BY ABS(SUM(CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END)) DESC"
    );
    let kind_rows: Vec<(String, String, Decimal, i64)> = sqlx::query_as(&kind_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(true)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let cat_sql = format!(
        "SELECT c.expense_category_id, ec.code, COALESCE(ec.name, 'Tanpa Kategori'), \
                COALESCE(SUM(CASE WHEN c.direction='OUT' THEN c.amount ELSE -c.amount END), 0), \
                COUNT(*) FILTER (WHERE c.reversal_of_id IS NULL) \
         {CASH_JOINS} WHERE {FILTER_WHERE} \
           AND c.allocation='BISNIS' AND c.entry_kind='OPERATIONAL_EXPENSE' \
         GROUP BY 1, 2, 3 ORDER BY 4 DESC"
    );
    type CatRow = (Option<Uuid>, Option<String>, String, Decimal, i64);
    let cat_rows: Vec<CatRow> = sqlx::query_as(&cat_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(true)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let total_in_biz = round_scale4(tr.0);
    let total_out_biz = round_scale4(tr.1);
    Ok(CashLedgerSummaryDto {
        total_in_biz,
        total_out_biz,
        net_cash_biz: round_scale4(total_in_biz - total_out_biz),
        opex_pnl_net: round_scale4(tr.2),
        payroll_pnl_net: round_scale4(tr.3),
        supplier_payment_net: round_scale4(tr.4),
        capex_out_net: round_scale4(tr.5),
        po_deposit_in_net: round_scale4(tr.6),
        personal_out_net: f.scope.allow_pribadi.then(|| round_scale4(tr.7)),
        personal_visible: f.scope.allow_pribadi,
        total_entries: tr.8,
        reversed_count: tr.9,
        daily_series: daily_rows
            .into_iter()
            .map(|(date, cin, cout)| CashLedgerDailyPointDto {
                date,
                cash_in_biz: round_scale4(cin),
                cash_out_biz: round_scale4(cout),
            })
            .collect(),
        by_kind: kind_rows
            .into_iter()
            .map(|(entry_kind, allocation, amt, tx_count)| CashLedgerKindBreakdownDto {
                entry_kind,
                allocation,
                net_amount: round_scale4(amt),
                tx_count,
            })
            .collect(),
        by_category: cat_rows
            .into_iter()
            .map(|(expense_category_id, category_code, category_name, amt, tx_count)| {
                CashLedgerCategoryBreakdownDto {
                    expense_category_id,
                    category_code,
                    category_name,
                    net_amount: round_scale4(amt),
                    tx_count,
                }
            })
            .collect(),
    })
}
