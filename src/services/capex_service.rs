use chrono::{NaiveDate, NaiveTime, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::finance_service::compute_pnl_in_tx;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CapexAssetDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub name: String,
    pub purchase_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub acquisition_cost: Decimal,
    pub target_payback_months: Option<i32>,
    pub notes: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub accumulated_net_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub remaining_to_payback: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub payback_progress_pct: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub estimated_months_to_payback: Option<Decimal>,
    pub is_paid_back: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCapexRequest {
    pub outlet_id: Option<Uuid>,
    pub name: String,
    pub purchase_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub acquisition_cost: Decimal,
    pub target_payback_months: Option<i32>,
    pub notes: Option<String>,
    pub record_cash_out: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateCapexRequest {
    pub outlet_id: Option<Uuid>,
    pub name: Option<String>,
    pub purchase_date: Option<NaiveDate>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub acquisition_cost: Option<Decimal>,
    pub target_payback_months: Option<i32>,
    pub notes: Option<String>,
}

type CapexRow = (
    Uuid,
    Option<Uuid>,
    String,
    NaiveDate,
    Decimal,
    Option<i32>,
    Option<String>,
);

async fn enrich_capex_row(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    local_today: NaiveDate,
    row: CapexRow,
) -> AppResult<CapexAssetDto> {
    let (id, outlet_id, name, purchase_date, cost, target_months, notes) = row;
    let accumulated = if purchase_date <= local_today {
        let pnl = compute_pnl_in_tx(tx, tenant_id, purchase_date, local_today, outlet_id).await?;
        round_scale4(pnl.net_business_profit)
    } else {
        Decimal::ZERO
    };

    let positive_profit = accumulated.max(Decimal::ZERO);
    let remaining = round_scale4((cost - positive_profit).max(Decimal::ZERO));
    let is_paid_back = positive_profit >= cost;
    let pct = if cost > Decimal::ZERO {
        let raw = (positive_profit * Decimal::from(100)) / cost;
        raw.min(Decimal::from(100)).round_dp(2)
    } else {
        Decimal::ZERO
    };

    let estimated_months = if is_paid_back {
        Some(Decimal::ZERO.round_dp(2))
    } else if positive_profit > Decimal::ZERO && purchase_date <= local_today {
        let elapsed_days = (local_today - purchase_date).num_days().max(1);
        let elapsed_months = Decimal::from(elapsed_days) / Decimal::from(30);
        let monthly_rate = positive_profit / elapsed_months.max(Decimal::new(1, 2));
        if monthly_rate > Decimal::ZERO {
            Some((remaining / monthly_rate).round_dp(2))
        } else {
            None
        }
    } else {
        None
    };

    Ok(CapexAssetDto {
        id,
        outlet_id,
        name,
        purchase_date,
        acquisition_cost: round_scale4(cost),
        target_payback_months: target_months,
        notes,
        accumulated_net_profit: accumulated,
        remaining_to_payback: remaining,
        payback_progress_pct: pct,
        estimated_months_to_payback: estimated_months,
        is_paid_back,
    })
}

pub async fn list_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<CapexAssetDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM capex_assets \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND ($2::uuid IS NULL OR outlet_id=$2)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rows: Vec<CapexRow> = sqlx::query_as(
        "SELECT id, outlet_id, name, purchase_date, acquisition_cost, target_payback_months, notes \
         FROM capex_assets \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND ($2::uuid IS NULL OR outlet_id=$2) \
         ORDER BY purchase_date DESC, created_at DESC \
         LIMIT $3 OFFSET $4",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(enrich_capex_row(tx, tenant_id, local_today, row).await?);
    }
    Ok((out, total))
}

pub async fn create_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    idem_key: Option<&str>,
    req: &CreateCapexRequest,
) -> AppResult<CapexAssetDto> {
    let clean_name = ammonia::clean(req.name.trim());
    if clean_name.is_empty() {
        return Err(AppError::validation("name", "Nama aset CapEx wajib diisi"));
    }
    if req.acquisition_cost <= Decimal::ZERO {
        return Err(AppError::validation(
            "acquisition_cost",
            "Nilai akuisisi CapEx wajib lebih besar dari 0",
        ));
    }
    if let Some(m) = req.target_payback_months {
        if m <= 0 {
            return Err(AppError::validation(
                "target_payback_months",
                "Target balik modal wajib lebih dari 0 bulan",
            ));
        }
    }
    if let Some(oid) = req.outlet_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
    }

    let id = Uuid::now_v7();
    let cost = round_scale4(req.acquisition_cost);
    let clean_notes = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);

    let inserted: CapexRow = sqlx::query_as(
        "INSERT INTO capex_assets \
            (id, tenant_id, outlet_id, name, purchase_date, acquisition_cost, target_payback_months, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
         RETURNING id, outlet_id, name, purchase_date, acquisition_cost, target_payback_months, notes",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(&clean_name)
    .bind(req.purchase_date)
    .bind(cost)
    .bind(req.target_payback_months)
    .bind(&clean_notes)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    // Record CAPEX_OUT cash outflow (strictly excluded from P&L OPERATIONAL_EXPENSE)
    if req.record_cash_out.unwrap_or(true) {
        let cash_idem = idem_key
            .map(|k| format!("capex:{k}"))
            .unwrap_or_else(|| format!("capex:{id}"));
        let occurred = req
            .purchase_date
            .and_time(NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default())
            .and_utc();
        let cash_note = format!("Investasi CapEx: {clean_name}");
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
                (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
                 occurred_at, ref_table, ref_id, notes, idempotency_key) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                     'CAPEX_OUT'::cash_entry_kind,$4,$5,'capex_assets',$6,$7,$8) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(req.outlet_id)
        .bind(cost)
        .bind(occurred.min(Utc::now()))
        .bind(id)
        .bind(&cash_note)
        .bind(&cash_idem)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    enrich_capex_row(tx, tenant_id, local_today, inserted).await
}

pub async fn update_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    capex_id: Uuid,
    req: &UpdateCapexRequest,
) -> AppResult<CapexAssetDto> {
    if let Some(c) = req.acquisition_cost {
        if c <= Decimal::ZERO {
            return Err(AppError::validation(
                "acquisition_cost",
                "Nilai akuisisi CapEx wajib lebih besar dari 0",
            ));
        }
    }
    if let Some(m) = req.target_payback_months {
        if m <= 0 {
            return Err(AppError::validation(
                "target_payback_months",
                "Target balik modal wajib lebih dari 0 bulan",
            ));
        }
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let clean_notes = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);

    let updated: Option<CapexRow> = sqlx::query_as(
        "UPDATE capex_assets SET \
            outlet_id = COALESCE($3, outlet_id), \
            name = COALESCE($4, name), \
            purchase_date = COALESCE($5, purchase_date), \
            acquisition_cost = COALESCE($6, acquisition_cost), \
            target_payback_months = COALESCE($7, target_payback_months), \
            notes = COALESCE($8, notes), \
            updated_at = NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL \
         RETURNING id, outlet_id, name, purchase_date, acquisition_cost, target_payback_months, notes",
    )
    .bind(capex_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(&clean_name)
    .bind(req.purchase_date)
    .bind(req.acquisition_cost.map(round_scale4))
    .bind(req.target_payback_months)
    .bind(&clean_notes)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let row = updated.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    enrich_capex_row(tx, tenant_id, local_today, row).await
}

pub async fn delete_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    capex_id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE capex_assets SET deleted_at=NOW(), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(capex_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()));
    }
    Ok(())
}
