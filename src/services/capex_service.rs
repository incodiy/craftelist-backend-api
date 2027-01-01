//! CapEx & ROI read/analytics service (`PRD-F-18`, `PRD-F-28`, `Enh-28`).
//! Computes portfolio-level ROI with proportional allocation (zero double-counting, zero N+1 P&L).

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, NaiveDate};
use craftelist_core::{
    compute_portfolio_and_allocated_roi, compute_straight_line_period_depreciation,
    generate_depreciation_schedule, round_scale4, CapexStatus, DepreciationPeriodInput,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

pub use crate::services::capex_ops_service::{
    change_capex_status_in_tx, create_capex_in_tx, delete_capex_in_tx, dispose_capex_in_tx,
    enrich_capex_actors, get_capex_proof_asset_in_tx, update_capex_in_tx,
};
pub use crate::services::capex_types::*;
use crate::error::{AppError, AppResult};
use crate::services::finance_service::compute_pnl_in_tx;
use crate::services::gl_journal_service::{assert_period_open_in_tx, is_gl_cutover_active_in_tx};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct RawCapexRow {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub category_id: Option<Uuid>,
    pub category_code: Option<String>,
    pub category_name: Option<String>,
    pub asset_code: Option<String>,
    pub name: String,
    pub serial_number: Option<String>,
    pub vendor_name: Option<String>,
    pub warranty_until: Option<NaiveDate>,
    pub purchase_date: NaiveDate,
    pub acquisition_cost: Decimal,
    pub salvage_value: Decimal,
    pub useful_life_months: Option<i32>,
    pub depreciation_method: String,
    pub depreciation_start_date: Option<NaiveDate>,
    pub target_payback_months: Option<i32>,
    pub status: String,
    pub notes: Option<String>,
    pub proof_asset_id: Option<Uuid>,
    pub cash_ledger_entry_id: Option<Uuid>,
    pub created_by_user_id: Option<Uuid>,
    pub disposed_at: Option<chrono::DateTime<Utc>>,
    pub disposal_proceeds: Option<Decimal>,
    pub disposal_reason: Option<String>,
    pub acc_dep: Decimal,
    pub dep_months: i64,
}

use chrono::Utc;

pub(crate) const CAPEX_SELECT: &str = "\
    ca.id, ca.outlet_id, o.name AS outlet_name, \
    ca.category_id, cc.code AS category_code, cc.name AS category_name, \
    ca.asset_code, ca.name, ca.serial_number, ca.vendor_name, ca.warranty_until, \
    ca.purchase_date, ca.acquisition_cost, ca.salvage_value, ca.useful_life_months, \
    ca.depreciation_method::text AS depreciation_method, ca.depreciation_start_date, \
    ca.target_payback_months, ca.status::text AS status, ca.notes, \
    ca.proof_asset_id, ca.cash_ledger_entry_id, ca.created_by_user_id, \
    ca.disposed_at, ca.disposal_proceeds, ca.disposal_reason, \
    COALESCE(dep.acc_dep, 0) AS acc_dep, COALESCE(dep.dep_months, 0) AS dep_months \
    FROM capex_assets ca \
    LEFT JOIN outlets o ON o.id = ca.outlet_id AND o.tenant_id = ca.tenant_id \
    LEFT JOIN capex_categories cc ON cc.id = ca.category_id AND cc.tenant_id = ca.tenant_id \
    LEFT JOIN ( \
        SELECT capex_asset_id, SUM(amount) AS acc_dep, COUNT(*)::bigint AS dep_months \
        FROM asset_depreciation_runs WHERE tenant_id = $1 GROUP BY capex_asset_id \
    ) dep ON dep.capex_asset_id = ca.id";

fn scope_allows_row(scope: &CapexScope, outlet_id: Option<Uuid>) -> bool {
    if !scope.enforce_outlet_scope {
        return true;
    }
    outlet_id.map(|oid| scope.allowed_outlet_ids.contains(&oid)).unwrap_or(false)
}

pub(crate) fn assert_capex_row_scope(scope: &CapexScope, outlet_id: Option<Uuid>) -> AppResult<()> {
    if !scope_allows_row(scope, outlet_id) {
        return Err(AppError::Forbidden(
            "Anda tidak memiliki akses ke aset CapEx cabang lain atau pusat".to_owned(),
        ));
    }
    Ok(())
}

async fn load_all_scoped_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
) -> AppResult<Vec<RawCapexRow>> {
    let sql = format!(
        "SELECT {CAPEX_SELECT} \
         WHERE ca.tenant_id = $1 AND ca.deleted_at IS NULL \
           AND (NOT $2::bool OR (ca.outlet_id IS NOT NULL AND ca.outlet_id = ANY($3::uuid[]))) \
         ORDER BY ca.purchase_date DESC, ca.created_at DESC"
    );
    sqlx::query_as(&sql)
        .bind(tenant_id)
        .bind(scope.enforce_outlet_scope)
        .bind(&scope.allowed_outlet_ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)
}

fn enrich_with_alloc(
    r: RawCapexRow,
    local_today: NaiveDate,
    alloc: Option<&craftelist_core::AssetRoiAllocation>,
) -> CapexAssetDto {
    let status = CapexStatus::parse(&r.status).unwrap_or(CapexStatus::Active);
    let dep_start = r.depreciation_start_date.unwrap_or(r.purchase_date);
    let dep_eval = compute_straight_line_period_depreciation(&DepreciationPeriodInput {
        status,
        acquisition_cost: r.acquisition_cost,
        salvage_value: r.salvage_value,
        useful_life_months: r.useful_life_months,
        depreciation_start_date: dep_start,
        already_depreciated: r.acc_dep,
        months_already_run: r.dep_months,
        period_year: local_today.year(),
        period_month: local_today.month(),
    })
    .ok();
    let acc_dep = round_scale4(r.acc_dep);
    let nbv = round_scale4((r.acquisition_cost - acc_dep).max(r.salvage_value.min(r.acquisition_cost)));
    let (monthly_est, dep_status) = dep_eval
        .map(|d| (d.amount, d.status.as_str().to_owned()))
        .unwrap_or((Decimal::ZERO, "NON_DEPRECIABLE".to_owned()));
    let cost_weight_pct = alloc.map(|a| a.cost_weight_pct).unwrap_or(Decimal::ZERO);
    let acc_profit = alloc.map(|a| a.allocated_net_profit).unwrap_or(Decimal::ZERO);
    let remaining = alloc
        .map(|a| a.remaining_to_payback)
        .unwrap_or_else(|| if status == CapexStatus::Disposed { Decimal::ZERO } else { round_scale4(r.acquisition_cost) });
    let pct = alloc.map(|a| a.payback_progress_pct).unwrap_or(Decimal::ZERO);
    let est_mo = alloc.and_then(|a| a.estimated_months_to_payback);
    let is_paid = alloc.map(|a| a.is_paid_back).unwrap_or(false);

    CapexAssetDto {
        id: r.id, outlet_id: r.outlet_id, outlet_name: r.outlet_name,
        category_id: r.category_id, category_code: r.category_code, category_name: r.category_name,
        asset_code: r.asset_code, name: r.name, serial_number: r.serial_number,
        vendor_name: r.vendor_name, warranty_until: r.warranty_until,
        purchase_date: r.purchase_date, acquisition_cost: round_scale4(r.acquisition_cost),
        salvage_value: round_scale4(r.salvage_value), useful_life_months: r.useful_life_months,
        depreciation_method: r.depreciation_method, depreciation_start_date: r.depreciation_start_date,
        target_payback_months: r.target_payback_months, status: r.status, notes: r.notes,
        proof_asset_id: r.proof_asset_id, cash_ledger_entry_id: r.cash_ledger_entry_id,
        is_pre_cutover: r.cash_ledger_entry_id.is_none(),
        created_by_user_id: r.created_by_user_id, created_by_name: None,
        disposed_at: r.disposed_at, disposal_proceeds: r.disposal_proceeds.map(round_scale4),
        disposal_reason: r.disposal_reason,
        accumulated_depreciation: acc_dep, net_book_value: nbv,
        monthly_depreciation_est: monthly_est, months_depreciated: r.dep_months,
        depreciation_status: dep_status, has_depreciation_runs: r.dep_months > 0,
        cost_weight_pct, accumulated_net_profit: acc_profit,
        remaining_to_payback: remaining, payback_progress_pct: pct,
        estimated_months_to_payback: est_mo, is_paid_back: is_paid,
    }
}

/// Computes single-query-per-outlet portfolio ROI (eliminates N+1 P&L and 16× double-counting).
async fn build_roi_map_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    local_today: NaiveDate,
    rows: &[RawCapexRow],
    outlet_filter: Option<Uuid>,
) -> AppResult<(craftelist_core::PortfolioRoiResult, Option<NaiveDate>, HashMap<Uuid, craftelist_core::AssetRoiAllocation>)> {
    let active: Vec<&RawCapexRow> = rows
        .iter()
        .filter(|r| r.status != "DISPOSED" && outlet_filter.map(|o| r.outlet_id == Some(o)).unwrap_or(true))
        .collect();
    let min_date = active.iter().map(|r| r.purchase_date).min();
    let portfolio_profit = match min_date {
        Some(start) if start <= local_today => {
            let pnl = compute_pnl_in_tx(tx, tenant_id, start, local_today, outlet_filter).await?;
            round_scale4(pnl.net_business_profit)
        }
        _ => Decimal::ZERO,
    };
    let inputs: Vec<(Uuid, Decimal, i64)> = active
        .iter()
        .map(|r| {
            let days = (local_today - r.purchase_date).num_days().max(0);
            (r.id, r.acquisition_cost, days)
        })
        .collect();
    let result = compute_portfolio_and_allocated_roi(portfolio_profit, &inputs);
    let map = result.allocations.iter().cloned().map(|a| (a.asset_id, a)).collect();
    Ok((result, min_date, map))
}

pub async fn list_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    filter: &CapexListFilter,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<CapexAssetDto>, i64)> {
    let scope = CapexScope {
        enforce_outlet_scope: filter.enforce_outlet_scope,
        allowed_outlet_ids: filter.allowed_outlet_ids.clone(),
    };
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let all_rows = load_all_scoped_rows(tx, tenant_id, &scope).await?;
    let (_, _, alloc_map) = build_roi_map_in_tx(tx, tenant_id, local_today, &all_rows, filter.outlet_id).await?;

    let needle = filter.search.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let status_f = filter.status.as_deref().map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let roi_f = filter.roi_status.as_deref().map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());

    let filtered: Vec<CapexAssetDto> = all_rows
        .into_iter()
        .filter(|r| {
            if !filter.include_disposed && status_f.is_none() && r.status == "DISPOSED" { return false; }
            if let Some(oid) = filter.outlet_id { if r.outlet_id != Some(oid) { return false; } }
            if let Some(cid) = filter.category_id { if r.category_id != Some(cid) { return false; } }
            if let Some(ref st) = status_f { if r.status != *st { return false; } }
            if let Some(df) = filter.date_from { if r.purchase_date < df { return false; } }
            if let Some(dt) = filter.date_to { if r.purchase_date > dt { return false; } }
            if let Some(ref q) = needle {
                let hay = format!(
                    "{} {} {} {} {}",
                    r.name, r.asset_code.as_deref().unwrap_or(""),
                    r.vendor_name.as_deref().unwrap_or(""),
                    r.serial_number.as_deref().unwrap_or(""),
                    r.category_name.as_deref().unwrap_or("")
                ).to_ascii_lowercase();
                if !hay.contains(q) { return false; }
            }
            true
        })
        .map(|r| {
            let alloc = alloc_map.get(&r.id);
            enrich_with_alloc(r, local_today, alloc)
        })
        .filter(|dto| match roi_f.as_deref() {
            Some("PAID_BACK") => dto.is_paid_back,
            Some("IN_PROGRESS") => !dto.is_paid_back && dto.status != "DISPOSED",
            Some("PRE_CUTOVER") => dto.is_pre_cutover,
            Some("FULLY_DEPRECIATED") => dto.depreciation_status == "FULLY_DEPRECIATED",
            _ => true,
        })
        .collect();

    let total = filtered.len() as i64;
    let limit = per_page.clamp(1, 100) as usize;
    let offset = ((page.max(1) - 1) as usize).saturating_mul(limit);
    let paged = filtered.into_iter().skip(offset).take(limit).collect();
    Ok((paged, total))
}

pub async fn get_capex_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
) -> AppResult<CapexAssetDto> {
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let all_rows = load_all_scoped_rows(tx, tenant_id, scope).await?;
    let exists_raw = all_rows.iter().find(|r| r.id == capex_id).cloned().ok_or_else(|| {
        AppError::NotFound("Aset CapEx tidak ditemukan atau berada di luar cakupan cabang Anda".to_owned())
    })?;
    let (_, _, alloc_map) = build_roi_map_in_tx(tx, tenant_id, local_today, &all_rows, exists_raw.outlet_id).await?;
    Ok(enrich_with_alloc(exists_raw, local_today, alloc_map.get(&capex_id)))
}

pub async fn get_capex_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
    outlet_id: Option<Uuid>,
    has_finance_full_dep: bool,
) -> AppResult<CapexSummaryDto> {
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let all_rows = load_all_scoped_rows(tx, tenant_id, scope).await?;
    let scoped: Vec<RawCapexRow> = all_rows
        .into_iter()
        .filter(|r| outlet_id.map(|o| r.outlet_id == Some(o)).unwrap_or(true))
        .collect();
    let (portfolio, min_date, alloc_map) = build_roi_map_in_tx(tx, tenant_id, local_today, &scoped, outlet_id).await?;
    let gl_cutover_active = is_gl_cutover_active_in_tx(tx, tenant_id).await?;

    let mut count_active = 0i64;
    let mut count_maintenance = 0i64;
    let mut count_disposed = 0i64;
    let mut count_pre_cutover = 0i64;
    let mut count_fully_dep = 0i64;
    let mut acc_dep_total = Decimal::ZERO;
    let mut nbv_total = Decimal::ZERO;
    let mut monthly_run_rate = Decimal::ZERO;
    let mut by_cat_map: BTreeMap<String, CapexCategoryBreakdownDto> = BTreeMap::new();
    let mut by_st_map: BTreeMap<String, CapexStatusBreakdownDto> = BTreeMap::new();
    let mut active_dtos = Vec::new();

    for r in scoped {
        let alloc = alloc_map.get(&r.id);
        let dto = enrich_with_alloc(r, local_today, alloc);
        match dto.status.as_str() {
            "ACTIVE" => count_active += 1,
            "UNDER_MAINTENANCE" => count_maintenance += 1,
            "DISPOSED" => count_disposed += 1,
            _ => {}
        }
        let st_ent = by_st_map.entry(dto.status.clone()).or_insert_with(|| CapexStatusBreakdownDto {
            status: dto.status.clone(), asset_count: 0, total_cost: Decimal::ZERO,
        });
        st_ent.asset_count += 1;
        st_ent.total_cost = round_scale4(st_ent.total_cost + dto.acquisition_cost);

        if dto.status != "DISPOSED" {
            if dto.is_pre_cutover { count_pre_cutover += 1; }
            if dto.depreciation_status == "FULLY_DEPRECIATED" { count_fully_dep += 1; }
            acc_dep_total = round_scale4(acc_dep_total + dto.accumulated_depreciation);
            nbv_total = round_scale4(nbv_total + dto.net_book_value);
            monthly_run_rate = round_scale4(monthly_run_rate + dto.monthly_depreciation_est);
            let cname = dto.category_name.clone().unwrap_or_else(|| "Tanpa Kategori".to_owned());
            let cat_ent = by_cat_map.entry(cname.clone()).or_insert_with(|| CapexCategoryBreakdownDto {
                category_id: dto.category_id, category_name: cname, asset_count: 0,
                total_cost: Decimal::ZERO, net_book_value: Decimal::ZERO,
            });
            cat_ent.asset_count += 1;
            cat_ent.total_cost = round_scale4(cat_ent.total_cost + dto.acquisition_cost);
            cat_ent.net_book_value = round_scale4(cat_ent.net_book_value + dto.net_book_value);
            active_dtos.push(dto);
        }
    }

    let mut projection_12m = Vec::with_capacity(12);
    let mut sim_state: Vec<(CapexAssetDto, Decimal, i64)> = active_dtos
        .into_iter()
        .map(|d| (d.clone(), d.accumulated_depreciation, d.months_depreciated))
        .collect();
    let base_idx = local_today.year() * 12 + (local_today.month() as i32 - 1);
    for m in 0..12 {
        let cur = base_idx + m;
        let y = cur.div_euclid(12);
        let mo = (cur.rem_euclid(12) + 1) as u32;
        let mut mo_dep = Decimal::ZERO;
        let mut mo_nbv = Decimal::ZERO;
        for (dto, acc, runs) in sim_state.iter_mut() {
            let status = CapexStatus::parse(&dto.status).unwrap_or(CapexStatus::Active);
            let res = compute_straight_line_period_depreciation(&DepreciationPeriodInput {
                status, acquisition_cost: dto.acquisition_cost, salvage_value: dto.salvage_value,
                useful_life_months: dto.useful_life_months,
                depreciation_start_date: dto.depreciation_start_date.unwrap_or(dto.purchase_date),
                already_depreciated: *acc, months_already_run: *runs, period_year: y, period_month: mo,
            })
            .map_err(|e| AppError::validation("depreciation", e.to_string()))?;
            if res.amount > Decimal::ZERO {
                *acc = round_scale4(*acc + res.amount);
                *runs += 1;
            }
            mo_dep = round_scale4(mo_dep + res.amount);
            mo_nbv = round_scale4(mo_nbv + res.net_book_value_after);
        }
        projection_12m.push(CapexProjectionPointDto {
            period_label: format!("{y:04}-{mo:02}"),
            monthly_depreciation: mo_dep,
            projected_nbv: mo_nbv,
        });
    }

    Ok(CapexSummaryDto {
        total_active_assets: count_active + count_maintenance,
        count_active, count_maintenance, count_disposed, count_pre_cutover, count_fully_depreciated: count_fully_dep,
        total_acquisition_cost: portfolio.total_active_cost,
        accumulated_depreciation_total: acc_dep_total,
        net_book_value_total: nbv_total,
        monthly_depreciation_run_rate: monthly_run_rate,
        portfolio_net_profit: portfolio.portfolio_net_profit,
        portfolio_roi_from: min_date, portfolio_roi_to: local_today,
        portfolio_remaining_to_payback: portfolio.remaining_to_payback,
        portfolio_payback_pct: portfolio.payback_progress_pct,
        portfolio_is_paid_back: portfolio.is_paid_back,
        has_finance_full_depreciation: has_finance_full_dep, gl_cutover_active,
        by_category: by_cat_map.into_values().collect(),
        by_status: by_st_map.into_values().collect(),
        projection_12m,
    })
}

pub async fn check_capex_code_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    raw_code: Option<&str>,
    prefix_hint: Option<&str>,
    exclude_id: Option<Uuid>,
) -> AppResult<CapexCodeCheckDto> {
    let prefix = prefix_hint
        .map(|s| s.chars().filter(|c| c.is_ascii_alphanumeric()).take(4).collect::<String>().to_ascii_uppercase())
        .filter(|s| s.len() >= 2)
        .unwrap_or_else(|| "CPX".to_owned());
    let (cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM capex_assets WHERE tenant_id=$1")
        .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let mut seq = (cnt + 1) as usize;
    let suggested = loop {
        let cand = format!("{prefix}-{seq:03}");
        let taken: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM capex_assets WHERE tenant_id=$1 AND UPPER(asset_code)=$2 AND deleted_at IS NULL LIMIT 1",
        ).bind(tenant_id).bind(&cand).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if taken.is_none() || seq > cnt as usize + 50 { break cand; }
        seq += 1;
    };
    let code = raw_code.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty()).unwrap_or_else(|| suggested.clone());
    let dup: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM capex_assets WHERE tenant_id=$1 AND UPPER(asset_code)=$2 AND deleted_at IS NULL AND ($3::uuid IS NULL OR id<>$3) LIMIT 1",
    ).bind(tenant_id).bind(&code).bind(exclude_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    Ok(CapexCodeCheckDto { code, available: dup.is_none(), suggested_code: suggested })
}

pub async fn get_capex_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
) -> AppResult<Vec<CapexScheduleItemDto>> {
    type SchedAssetRow = (Option<Uuid>, Decimal, Decimal, Option<i32>, NaiveDate, Option<NaiveDate>);
    let r: Option<SchedAssetRow> = sqlx::query_as(
        "SELECT outlet_id, acquisition_cost, salvage_value, useful_life_months, purchase_date, depreciation_start_date \
         FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    ).bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, cost, salvage, life, pdate, dstart) = r.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    assert_capex_row_scope(scope, oid)?;
    let runs: Vec<(i32, i32, Option<Uuid>)> = sqlx::query_as(
        "SELECT period_year, period_month, journal_entry_id FROM asset_depreciation_runs WHERE tenant_id=$1 AND capex_asset_id=$2",
    ).bind(tenant_id).bind(capex_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let posted_map: HashMap<(i32, u32), Option<Uuid>> = runs.into_iter().map(|(y, m, j)| ((y, m as u32), j)).collect();
    let rows = generate_depreciation_schedule(cost, salvage, life, dstart.unwrap_or(pdate))
        .map_err(|e| AppError::validation("depreciation", e.to_string()))?;
    Ok(rows.into_iter().map(|row| {
        let key = (row.period_year, row.period_month);
        CapexScheduleItemDto {
            month_index: row.month_index, period_year: row.period_year, period_month: row.period_month,
            amount: row.amount, accumulated: row.accumulated, net_book_value: row.net_book_value,
            is_final_adjustment: row.is_final_adjustment, is_posted: posted_map.contains_key(&key),
            journal_entry_id: posted_map.get(&key).cloned().flatten(),
        }
    }).collect())
}

pub async fn preview_monthly_depreciation_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    period_year: i32,
    period_month: i32,
) -> AppResult<DepreciationPreviewDto> {
    if !(1..=12).contains(&period_month) {
        return Err(AppError::validation("period_month", "Bulan periode harus 1–12"));
    }
    let entry_date = NaiveDate::from_ymd_opt(period_year, period_month as u32, 1)
        .ok_or_else(|| AppError::validation("period_year", "Periode tidak valid"))?;
    let gl_cutover_active = is_gl_cutover_active_in_tx(tx, tenant_id).await?;
    let period_closed = assert_period_open_in_tx(tx, tenant_id, entry_date).await.is_err();
    let rows = load_all_scoped_rows(tx, tenant_id, &CapexScope { enforce_outlet_scope: false, allowed_outlet_ids: Vec::new() }).await?;
    let posted_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT capex_asset_id FROM asset_depreciation_runs WHERE tenant_id=$1 AND period_year=$2 AND period_month=$3",
    ).bind(tenant_id).bind(period_year).bind(period_month).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let mut ready_items = Vec::new();
    let mut skipped_items = Vec::new();
    let mut already_posted_count = 0i64;
    let mut total_amount = Decimal::ZERO;

    for r in rows {
        let already_posted = posted_ids.contains(&r.id);
        let status = CapexStatus::parse(&r.status).unwrap_or(CapexStatus::Active);
        let eval = compute_straight_line_period_depreciation(&DepreciationPeriodInput {
            status, acquisition_cost: r.acquisition_cost, salvage_value: r.salvage_value,
            useful_life_months: r.useful_life_months,
            depreciation_start_date: r.depreciation_start_date.unwrap_or(r.purchase_date),
            already_depreciated: r.acc_dep, months_already_run: r.dep_months,
            period_year, period_month: period_month as u32,
        }).map_err(|e| AppError::validation("depreciation", e.to_string()))?;
        let item = DepreciationPreviewItemDto {
            capex_asset_id: r.id, asset_code: r.asset_code, asset_name: r.name,
            status: eval.status.as_str().to_owned(), amount: eval.amount,
            net_book_value_after: eval.net_book_value_after,
            is_final_adjustment: eval.is_final_adjustment, already_posted,
            reason: if already_posted { Some("Sudah diposting di periode ini".to_owned()) } else { eval.reason },
        };
        if already_posted { already_posted_count += 1; skipped_items.push(item); }
        else if eval.amount > Decimal::ZERO { total_amount = round_scale4(total_amount + eval.amount); ready_items.push(item); }
        else { skipped_items.push(item); }
    }
    Ok(DepreciationPreviewDto {
        period_year, period_month, gl_cutover_active, period_closed,
        ready_count: ready_items.len() as i64, already_posted_count,
        skipped_count: skipped_items.len() as i64, total_amount, ready_items, skipped_items,
    })
}
