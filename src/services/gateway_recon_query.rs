//! Read-side queries for Gateway Reconciliation (`Enh-30`):
//! paginated settlements, full detail with order/journal references, server-side KPI summary
//! with daily series & provider breakdown, and unsettled online `order_payments` clearing queue.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{compute_net_unsettled_amount, round_scale4};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::finance_ledger_types::escape_ilike;
use crate::services::gateway_recon_types::{
    GatewayReconItemDetailDto, GatewayReconSettlementDetailDto, GatewayReconSettlementDto,
    GatewayReconSummaryDto, ReconClearingAgingDto, ReconDailyPointDto, ReconProviderBreakdownDto,
    SettlementListFilter, UnsettledGatewayPaymentDto, UnsettledPaymentFilter,
};
use crate::services::gl_types::map_gl_db_err;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_ops_service::fetch_actor_names;

#[derive(sqlx::FromRow)]
struct SetRow {
    id: Uuid,
    outlet_id: Option<Uuid>,
    provider: String,
    payout_date: NaiveDate,
    bank_reference: String,
    gross_amount: Decimal,
    total_mdr_fee: Decimal,
    total_ppn_fee: Decimal,
    variance_amount: Decimal,
    net_received: Decimal,
    journal_entry_id: Option<Uuid>,
    journal_entry_no: Option<String>,
    journal_status: String,
    proof_asset_id: Option<Uuid>,
    reversal_of_id: Option<Uuid>,
    reversed_by_id: Option<Uuid>,
    reversal_reason: Option<String>,
    created_by_user_id: Option<Uuid>,
    items_count: i64,
    created_at: DateTime<Utc>,
}

fn map_set_row(r: SetRow) -> GatewayReconSettlementDto {
    let total_fee = round_scale4(r.total_mdr_fee + r.total_ppn_fee);
    GatewayReconSettlementDto {
        id: r.id,
        outlet_id: r.outlet_id,
        provider: r.provider,
        payout_date: r.payout_date,
        bank_reference: r.bank_reference,
        gross_amount: r.gross_amount,
        total_mdr_fee: r.total_mdr_fee,
        total_ppn_fee: r.total_ppn_fee,
        total_fee_amount: total_fee,
        variance_amount: r.variance_amount,
        net_received: r.net_received,
        journal_entry_id: r.journal_entry_id,
        journal_entry_no: r.journal_entry_no,
        journal_status: r.journal_status,
        proof_asset_id: r.proof_asset_id,
        is_reversal: r.reversal_of_id.is_some(),
        reversal_of_id: r.reversal_of_id,
        reversed_by_id: r.reversed_by_id,
        reversal_reason: r.reversal_reason,
        created_by_user_id: r.created_by_user_id,
        created_by_name: None,
        items_count: r.items_count,
        created_at: r.created_at,
    }
}

pub async fn enrich_settlement_actors(
    pool: &sqlx::PgPool,
    rows: &mut [GatewayReconSettlementDto],
) -> AppResult<()> {
    let ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|r| r.created_by_user_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let names = fetch_actor_names(pool, ids).await?;
    for r in rows {
        if let Some(uid) = r.created_by_user_id {
            r.created_by_name = names.get(&uid).cloned();
        }
    }
    Ok(())
}

pub async fn list_settlements_paginated_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: &SettlementListFilter,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<GatewayReconSettlementDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;
    let prov = f.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase);
    let pat = f.search.as_deref().filter(|s| !s.trim().is_empty()).map(escape_ilike);

    let where_sql = "\
        s.tenant_id = $1 \
        AND ($2::date IS NULL OR s.payout_date >= $2) \
        AND ($3::date IS NULL OR s.payout_date <= $3) \
        AND ($4::text IS NULL OR s.provider::text = $4) \
        AND ($5::text IS NULL OR s.bank_reference ILIKE $5 ESCAPE '\\' OR COALESCE(je.entry_no,'') ILIKE $5 ESCAPE '\\') \
        AND (NOT $6::bool OR s.variance_amount <> 0) \
        AND ($7::bool OR (s.reversal_of_id IS NULL AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = s.tenant_id AND rev.reversal_of_id = s.id)))";

    let (total,): (i64,) = sqlx::query_as(&format!(
        "SELECT COUNT(*) FROM gateway_settlements s \
         LEFT JOIN journal_entries je ON je.id = s.journal_entry_id AND je.tenant_id = s.tenant_id \
         WHERE {where_sql}"
    ))
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(prov.as_deref())
    .bind(pat.as_deref()).bind(f.has_variance).bind(f.include_reversed)
    .fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    let rows: Vec<SetRow> = sqlx::query_as(&format!(
        "SELECT s.id, s.outlet_id, s.provider::text AS provider, s.payout_date, s.bank_reference, \
                s.gross_amount, s.total_mdr_fee, s.total_ppn_fee, s.variance_amount, s.net_received, \
                s.journal_entry_id, je.entry_no AS journal_entry_no, s.journal_status, s.proof_asset_id, \
                s.reversal_of_id, rev.id AS reversed_by_id, s.reversal_reason, s.created_by_user_id, \
                (SELECT COUNT(*) FROM gateway_settlement_items i WHERE i.tenant_id = s.tenant_id AND i.settlement_id = s.id) AS items_count, \
                s.created_at \
         FROM gateway_settlements s \
         LEFT JOIN journal_entries je ON je.id = s.journal_entry_id AND je.tenant_id = s.tenant_id \
         LEFT JOIN gateway_settlements rev ON rev.tenant_id = s.tenant_id AND rev.reversal_of_id = s.id \
         WHERE {where_sql} \
         ORDER BY s.payout_date DESC, s.created_at DESC \
         LIMIT $8 OFFSET $9"
    ))
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(prov.as_deref())
    .bind(pat.as_deref()).bind(f.has_variance).bind(f.include_reversed)
    .bind(limit).bind(offset)
    .fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    Ok((rows.into_iter().map(map_set_row).collect(), total))
}

pub async fn get_settlement_detail_v2_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<GatewayReconSettlementDetailDto> {
    let row: Option<SetRow> = sqlx::query_as(
        "SELECT s.id, s.outlet_id, s.provider::text AS provider, s.payout_date, s.bank_reference, \
                s.gross_amount, s.total_mdr_fee, s.total_ppn_fee, s.variance_amount, s.net_received, \
                s.journal_entry_id, je.entry_no AS journal_entry_no, s.journal_status, s.proof_asset_id, \
                s.reversal_of_id, rev.id AS reversed_by_id, s.reversal_reason, s.created_by_user_id, \
                (SELECT COUNT(*) FROM gateway_settlement_items i WHERE i.tenant_id = s.tenant_id AND i.settlement_id = s.id) AS items_count, \
                s.created_at \
         FROM gateway_settlements s \
         LEFT JOIN journal_entries je ON je.id = s.journal_entry_id AND je.tenant_id = s.tenant_id \
         LEFT JOIN gateway_settlements rev ON rev.tenant_id = s.tenant_id AND rev.reversal_of_id = s.id \
         WHERE s.id = $1 AND s.tenant_id = $2",
    )
    .bind(id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let summary = row
        .map(map_set_row)
        .ok_or_else(|| AppError::NotFound("Batch settlement gateway tidak ditemukan".to_owned()))?;

    type ItemRow = (
        Uuid, Option<Uuid>, Option<String>, Option<String>, Option<String>,
        String, Decimal, Decimal, Decimal, Option<String>,
    );
    let items_raw: Vec<ItemRow> = sqlx::query_as(
        "SELECT i.id, i.order_payment_id, o.order_no, op.provider_ref, op.gateway_channel_code, \
                i.item_kind::text, i.gross_amount, i.fee_amount, i.ppn_fee_amount, i.memo \
         FROM gateway_settlement_items i \
         LEFT JOIN order_payments op ON op.id = i.order_payment_id AND op.tenant_id = i.tenant_id \
         LEFT JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         WHERE i.tenant_id = $1 AND i.settlement_id = $2 \
         ORDER BY i.created_at ASC, i.id ASC",
    )
    .bind(tenant_id).bind(id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let items = items_raw
        .into_iter()
        .map(|i| GatewayReconItemDetailDto {
            id: i.0, order_payment_id: i.1, order_no: i.2, provider_ref: i.3,
            gateway_channel_code: i.4, item_kind: i.5, gross_amount: i.6,
            fee_amount: i.7, ppn_fee_amount: i.8, memo: i.9,
        })
        .collect();

    Ok(GatewayReconSettlementDetailDto { summary, items })
}

fn clearing_bucket_for_days(days: i64) -> &'static str {
    if days <= 0 {
        "T0"
    } else if days == 1 {
        "T1"
    } else if days == 2 {
        "T2"
    } else {
        "GT_T2"
    }
}

pub async fn list_unsettled_gateway_payments_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: &UnsettledPaymentFilter,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<UnsettledGatewayPaymentDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let pat = f.search.as_deref().filter(|s| !s.trim().is_empty()).map(escape_ilike);
    let ch = f.channel_type.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase);

    let where_sql = "\
        op.tenant_id = $1 \
        AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status, 'VERIFIED'::payment_verification_status) \
        AND op.payment_kind <> 'DP_FORFEIT'::order_payment_kind \
        AND pm.channel_type IN ('DYNAMIC_QRIS'::payment_channel_type, 'VIRTUAL_ACCOUNT'::payment_channel_type, 'EWALLET'::payment_channel_type) \
        AND ($2::text IS NULL OR pm.channel_type::text = $2) \
        AND ($3::date IS NULL OR op.paid_at::date >= $3) \
        AND ($4::date IS NULL OR op.paid_at::date <= $4) \
        AND ($5::uuid IS NULL OR o.outlet_id = $5) \
        AND ($6::text IS NULL OR o.order_no ILIKE $6 ESCAPE '\\' OR COALESCE(op.provider_ref,'') ILIKE $6 ESCAPE '\\' OR COALESCE(op.gateway_channel_code,'') ILIKE $6 ESCAPE '\\') \
        AND NOT EXISTS ( \
            SELECT 1 FROM gateway_settlement_items gsi \
            JOIN gateway_settlements gs ON gs.id = gsi.settlement_id AND gs.tenant_id = gsi.tenant_id \
            WHERE gsi.tenant_id = op.tenant_id AND gsi.order_payment_id = op.id \
              AND gs.reversal_of_id IS NULL \
              AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id) \
        )";

    let (total,): (i64,) = sqlx::query_as(&format!(
        "SELECT COUNT(*) FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE {where_sql}"
    ))
    .bind(tenant_id).bind(ch.as_deref()).bind(f.date_from).bind(f.date_to)
    .bind(f.outlet_id).bind(pat.as_deref())
    .fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    type OpRow = (
        Uuid, Uuid, String, Uuid, String, String, String, String, String,
        Option<String>, Option<String>, Decimal, Decimal, DateTime<Utc>,
    );
    let rows: Vec<OpRow> = sqlx::query_as(&format!(
        "SELECT op.id, o.id, o.order_no, o.outlet_id, outl.name, pm.name, pm.channel_type::text, \
                op.payment_kind::text, op.verification_status::text, op.provider_ref, \
                op.gateway_channel_code, op.amount, op.gateway_fee_amount, op.paid_at \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN outlets outl ON outl.id = o.outlet_id AND outl.tenant_id = o.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE {where_sql} \
         ORDER BY op.paid_at ASC, op.id ASC \
         LIMIT $7 OFFSET $8"
    ))
    .bind(tenant_id).bind(ch.as_deref()).bind(f.date_from).bind(f.date_to)
    .bind(f.outlet_id).bind(pat.as_deref()).bind(limit).bind(offset)
    .fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let out = rows
        .into_iter()
        .map(|r| {
            let days = (today - r.13.date_naive()).num_days().max(0);
            let signed = round_scale4(compute_net_unsettled_amount(&r.7, r.11));
            UnsettledGatewayPaymentDto {
                id: r.0, order_id: r.1, order_no: r.2, outlet_id: r.3, outlet_name: r.4,
                payment_method_name: r.5, channel_type: r.6, payment_kind: r.7,
                verification_status: r.8, provider_ref: r.9, gateway_channel_code: r.10,
                amount: r.11, signed_clearing_amount: signed, gateway_fee_amount: r.12,
                paid_at: r.13, days_in_clearing: days,
                clearing_bucket: clearing_bucket_for_days(days).to_owned(),
            }
        })
        .collect();
    Ok((out, total))
}

pub async fn get_gateway_recon_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: Option<NaiveDate>,
    date_to: Option<NaiveDate>,
) -> AppResult<GatewayReconSummaryDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let cutover_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE')",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    let (reversed_batches,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM gateway_settlements WHERE tenant_id = $1 AND reversal_of_id IS NOT NULL \
         AND ($2::date IS NULL OR payout_date >= $2) AND ($3::date IS NULL OR payout_date <= $3)",
    ).bind(tenant_id).bind(date_from).bind(date_to).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    type ActiveRow = (String, NaiveDate, Decimal, Decimal, Decimal, Decimal, Decimal);
    let active_rows: Vec<ActiveRow> = sqlx::query_as(
        "SELECT s.provider::text, s.payout_date, s.gross_amount, s.total_mdr_fee, s.total_ppn_fee, \
                s.variance_amount, s.net_received \
         FROM gateway_settlements s \
         WHERE s.tenant_id = $1 AND s.reversal_of_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = s.tenant_id AND rev.reversal_of_id = s.id) \
           AND ($2::date IS NULL OR s.payout_date >= $2) \
           AND ($3::date IS NULL OR s.payout_date <= $3) \
         ORDER BY s.payout_date ASC",
    ).bind(tenant_id).bind(date_from).bind(date_to).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let (mut total_gross, mut total_fees, mut total_net, mut total_var) =
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    let mut variance_batches = 0i64;
    let mut daily_map: BTreeMap<NaiveDate, (Decimal, Decimal, Decimal, i64)> = BTreeMap::new();
    let mut prov_map: HashMap<String, (i64, Decimal, Decimal, Decimal, Decimal)> = HashMap::new();

    for (prov, pdate, gross, mdr, ppn, var, net) in &active_rows {
        let fee = round_scale4(*mdr + *ppn);
        total_gross += *gross;
        total_fees += fee;
        total_net += *net;
        total_var += *var;
        if *var != Decimal::ZERO { variance_batches += 1; }

        let d = daily_map.entry(*pdate).or_insert((Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, 0));
        d.0 += *net; d.1 += fee; d.2 += *var; d.3 += 1;

        let p = prov_map.entry(prov.clone()).or_insert((0, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO));
        p.0 += 1; p.1 += *gross; p.2 += fee; p.3 += *net; p.4 += *var;
    }

    let daily_series = daily_map.into_iter().map(|(date, v)| ReconDailyPointDto {
        date, net_received: round_scale4(v.0), total_fee: round_scale4(v.1),
        variance_amount: round_scale4(v.2), batch_count: v.3,
    }).collect();

    let mut by_provider: Vec<ReconProviderBreakdownDto> = prov_map.into_iter().map(|(provider, v)| {
        ReconProviderBreakdownDto {
            provider, batch_count: v.0, gross_amount: round_scale4(v.1),
            total_fee: round_scale4(v.2), net_received: round_scale4(v.3), variance_amount: round_scale4(v.4),
        }
    }).collect();
    by_provider.sort_by(|a, b| b.net_received.cmp(&a.net_received));

    // Unsettled online clearing aging across active tenant
    let unsettled_rows: Vec<(String, Decimal, DateTime<Utc>)> = sqlx::query_as(
        "SELECT op.payment_kind::text, op.amount, op.paid_at \
         FROM order_payments op \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id = $1 \
           AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status, 'VERIFIED'::payment_verification_status) \
           AND op.payment_kind <> 'DP_FORFEIT'::order_payment_kind \
           AND pm.channel_type IN ('DYNAMIC_QRIS'::payment_channel_type, 'VIRTUAL_ACCOUNT'::payment_channel_type, 'EWALLET'::payment_channel_type) \
           AND NOT EXISTS ( \
               SELECT 1 FROM gateway_settlement_items gsi \
               JOIN gateway_settlements gs ON gs.id = gsi.settlement_id AND gs.tenant_id = gsi.tenant_id \
               WHERE gsi.tenant_id = op.tenant_id AND gsi.order_payment_id = op.id \
                 AND gs.reversal_of_id IS NULL \
                 AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id) \
           )",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let mut aging_map: HashMap<&'static str, (i64, Decimal)> =
        [("T0", (0, Decimal::ZERO)), ("T1", (0, Decimal::ZERO)), ("T2", (0, Decimal::ZERO)), ("GT_T2", (0, Decimal::ZERO))]
            .into_iter().collect();
    let mut unsettled_amount = Decimal::ZERO;
    for (pkind, amt, paid_at) in &unsettled_rows {
        let signed = compute_net_unsettled_amount(pkind, *amt);
        unsettled_amount += signed;
        let bucket = clearing_bucket_for_days((today - paid_at.date_naive()).num_days().max(0));
        if let Some(entry) = aging_map.get_mut(bucket) {
            entry.0 += 1;
            entry.1 += signed;
        }
    }
    let clearing_aging = ["T0", "T1", "T2", "GT_T2"]
        .into_iter()
        .map(|b| {
            let (cnt, amt) = aging_map.get(b).copied().unwrap_or((0, Decimal::ZERO));
            ReconClearingAgingDto { bucket: b.to_owned(), count: cnt, amount: round_scale4(amt) }
        })
        .collect();

    Ok(GatewayReconSummaryDto {
        total_batches: active_rows.len() as i64,
        variance_batches,
        reversed_batches,
        total_gross: round_scale4(total_gross),
        total_fees: round_scale4(total_fees),
        total_net_received: round_scale4(total_net),
        total_variance: round_scale4(total_var),
        unsettled_count: unsettled_rows.len() as i64,
        unsettled_amount: round_scale4(unsettled_amount),
        gl_cutover_status: if cutover_active { "ACTIVE" } else { "PENDING_CUTOVER" }.to_owned(),
        daily_series,
        by_provider,
        clearing_aging,
    })
}
