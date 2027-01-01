use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gl_types::map_gl_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateAccountRequest {
    pub name: Option<String>,
    pub parent_id: Option<Uuid>,
    pub clear_parent: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateRecurringExpenseRequest {
    pub outlet_id: Option<Uuid>,
    pub clear_outlet: Option<bool>,
    pub expense_category_id: Option<Uuid>,
    pub name: Option<String>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub amount: Option<Decimal>,
    pub cadence: Option<String>,
    pub next_run_date: Option<NaiveDate>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateReceivableRequest {
    pub due_date: Option<NaiveDate>,
    pub notes: Option<String>,
    pub clear_notes: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountLedgerLineDto {
    pub line_id: Uuid,
    pub journal_entry_id: Uuid,
    pub entry_no: String,
    pub entry_date: NaiveDate,
    pub entry_source: String,
    pub status: String,
    pub description: String,
    #[schema(value_type = String)]
    pub debit: Decimal,
    #[schema(value_type = String)]
    pub credit: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewaySettlementItemDto {
    pub id: Uuid,
    pub order_payment_id: Option<Uuid>,
    pub item_kind: String,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub fee_amount: Decimal,
    #[schema(value_type = String)]
    pub ppn_fee_amount: Decimal,
    pub memo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewaySettlementDetailDto {
    pub id: Uuid,
    pub provider: String,
    pub payout_date: NaiveDate,
    pub bank_reference: String,
    #[schema(value_type = String)]
    pub gross_amount: Decimal,
    #[schema(value_type = String)]
    pub total_mdr_fee: Decimal,
    #[schema(value_type = String)]
    pub total_ppn_fee: Decimal,
    #[schema(value_type = String)]
    pub variance_amount: Decimal,
    #[schema(value_type = String)]
    pub net_received: Decimal,
    pub journal_entry_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub items: Vec<GatewaySettlementItemDto>,
}

pub async fn update_account_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateAccountRequest,
) -> AppResult<()> {
    let existing: Option<(bool,)> = sqlx::query_as(
        "SELECT is_system_account FROM chart_of_accounts \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    let (is_system,) =
        existing.ok_or_else(|| AppError::NotFound("Akun CoA tidak ditemukan".to_owned()))?;

    if is_system && req.is_active == Some(false) {
        return Err(AppError::Conflict(
            "Akun sistem bawaan tidak dapat dinonaktifkan".to_owned(),
        ));
    }
    if req.is_active == Some(false) {
        let used: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM journal_lines WHERE tenant_id = $1 AND account_id = $2",
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_gl_db_err)?;
        if used.0 > 0 {
            return Err(AppError::Conflict(
                "Akun sudah memiliki mutasi jurnal dan tidak dapat dinonaktifkan".to_owned(),
            ));
        }
    }
    if req.parent_id == Some(id) {
        return Err(AppError::validation(
            "parent_id",
            "Akun tidak dapat menjadi induk dari dirinya sendiri",
        ));
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let clear_parent = req.clear_parent.unwrap_or(false);

    sqlx::query(
        "UPDATE chart_of_accounts SET \
            name = COALESCE($3, name), \
            parent_id = CASE WHEN $4::boolean THEN NULL ELSE COALESCE($5, parent_id) END, \
            is_active = COALESCE($6, is_active), \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&clean_name)
    .bind(clear_parent)
    .bind(req.parent_id)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    Ok(())
}

pub async fn update_recurring_expense_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateRecurringExpenseRequest,
) -> AppResult<()> {
    if let Some(amt) = req.amount {
        if amt <= Decimal::ZERO {
            return Err(AppError::validation(
                "amount",
                "Nominal beban rutin wajib lebih besar dari 0",
            ));
        }
    }
    let cadence = match req.cadence.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let up = raw.to_ascii_uppercase();
            if !matches!(up.as_str(), "MONTHLY" | "QUARTERLY" | "YEARLY") {
                return Err(AppError::validation(
                    "cadence",
                    "Cadence harus MONTHLY, QUARTERLY, atau YEARLY",
                ));
            }
            Some(up)
        }
        None => None,
    };
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let clear_outlet = req.clear_outlet.unwrap_or(false);

    let res = sqlx::query(
        "UPDATE recurring_expenses SET \
            outlet_id = CASE WHEN $3::boolean THEN NULL ELSE COALESCE($4, outlet_id) END, \
            expense_category_id = COALESCE($5, expense_category_id), \
            name = COALESCE($6, name), \
            amount = COALESCE($7, amount), \
            cadence = COALESCE($8::recurring_cadence, cadence), \
            next_run_date = COALESCE($9, next_run_date), \
            is_active = COALESCE($10, is_active), \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(clear_outlet)
    .bind(req.outlet_id)
    .bind(req.expense_category_id)
    .bind(&clean_name)
    .bind(req.amount)
    .bind(&cadence)
    .bind(req.next_run_date)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Beban rutin tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn delete_recurring_expense_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE recurring_expenses SET deleted_at = NOW(), is_active = FALSE, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Beban rutin tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn update_receivable_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateReceivableRequest,
) -> AppResult<()> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM customer_receivables WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    let (status,) = row.ok_or_else(|| AppError::NotFound("Piutang tidak ditemukan".to_owned()))?;
    if status == "PAID" || status == "WRITTEN_OFF" {
        return Err(AppError::Conflict(format!(
            "Piutang berstatus {status} tidak dapat diubah"
        )));
    }
    let clean_notes = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let clear_notes = req.clear_notes.unwrap_or(false);

    sqlx::query(
        "UPDATE customer_receivables SET \
            due_date = COALESCE($3, due_date), \
            notes = CASE WHEN $4::boolean THEN NULL ELSE COALESCE($5, notes) END, \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.due_date)
    .bind(clear_notes)
    .bind(&clean_notes)
    .execute(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    Ok(())
}

pub async fn get_account_ledger_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    account_id: Uuid,
    date_from: Option<NaiveDate>,
    date_to: Option<NaiveDate>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<AccountLedgerLineDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;

    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM chart_of_accounts WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(account_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    if exists.is_none() {
        return Err(AppError::NotFound("Akun CoA tidak ditemukan".to_owned()));
    }

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM journal_lines l \
         JOIN journal_entries e ON e.id = l.journal_entry_id \
         WHERE l.tenant_id = $1 AND l.account_id = $2 AND e.status IN ('POSTED','REVERSED') \
           AND ($3::date IS NULL OR e.entry_date >= $3) \
           AND ($4::date IS NULL OR e.entry_date <= $4)",
    )
    .bind(tenant_id)
    .bind(account_id)
    .bind(date_from)
    .bind(date_to)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;

    type LedgerRow = (Uuid, Uuid, String, NaiveDate, String, String, String, Decimal, Decimal, Option<String>);
    let rows: Vec<LedgerRow> = sqlx::query_as(
        "SELECT l.id, e.id, e.entry_no, e.entry_date, e.entry_source, e.status::text, \
                e.description, l.debit, l.credit, l.memo \
         FROM journal_lines l \
         JOIN journal_entries e ON e.id = l.journal_entry_id \
         WHERE l.tenant_id = $1 AND l.account_id = $2 AND e.status IN ('POSTED','REVERSED') \
           AND ($3::date IS NULL OR e.entry_date >= $3) \
           AND ($4::date IS NULL OR e.entry_date <= $4) \
         ORDER BY e.entry_date DESC, e.created_at DESC \
         LIMIT $5 OFFSET $6",
    )
    .bind(tenant_id)
    .bind(account_id)
    .bind(date_from)
    .bind(date_to)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;

    let items = rows
        .into_iter()
        .map(|r| AccountLedgerLineDto {
            line_id: r.0,
            journal_entry_id: r.1,
            entry_no: r.2,
            entry_date: r.3,
            entry_source: r.4,
            status: r.5,
            description: r.6,
            debit: r.7,
            credit: r.8,
            memo: r.9,
        })
        .collect();
    Ok((items, total))
}

pub async fn get_gateway_settlement_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<GatewaySettlementDetailDto> {
    type SRow = (Uuid, String, NaiveDate, String, Decimal, Decimal, Decimal, Decimal, Decimal, Option<Uuid>, DateTime<Utc>);
    let row: Option<SRow> = sqlx::query_as(
        "SELECT id, provider::text, payout_date, bank_reference, gross_amount, total_mdr_fee, \
                total_ppn_fee, variance_amount, net_received, journal_entry_id, created_at \
         FROM gateway_settlements WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    let r = row.ok_or_else(|| AppError::NotFound("Batch settlement tidak ditemukan".to_owned()))?;

    type ItemRow = (Uuid, Option<Uuid>, String, Decimal, Decimal, Decimal, Option<String>);
    let items_raw: Vec<ItemRow> = sqlx::query_as(
        "SELECT id, order_payment_id, item_kind::text, gross_amount, fee_amount, ppn_fee_amount, memo \
         FROM gateway_settlement_items WHERE tenant_id = $1 AND settlement_id = $2 ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;

    Ok(GatewaySettlementDetailDto {
        id: r.0,
        provider: r.1,
        payout_date: r.2,
        bank_reference: r.3,
        gross_amount: r.4,
        total_mdr_fee: r.5,
        total_ppn_fee: r.6,
        variance_amount: r.7,
        net_received: r.8,
        journal_entry_id: r.9,
        created_at: r.10,
        items: items_raw
            .into_iter()
            .map(|i| GatewaySettlementItemDto {
                id: i.0,
                order_payment_id: i.1,
                item_kind: i.2,
                gross_amount: i.3,
                fee_amount: i.4,
                ppn_fee_amount: i.5,
                memo: i.6,
            })
            .collect(),
    })
}
