//! Hardened Gateway Reconciliation routes (`Enh-30`):
//! - Dynamic entitlement flag `allow_gateway_reconciliation`
//! - Dynamic RBAC `finance.view_gl`, `finance.manage_gl`, `finance.reverse_ledger`
//! - Paginated settlements, summary/charts, unsettled online payments picker, CSV preview, proof signed URL, append-only reversal.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{NaiveDate, Utc};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::routes::media::SignedGetResponse;
use crate::services::entitlement_service::assert_module_access;
use crate::services::gateway_recon_query::{
    enrich_settlement_actors, get_gateway_recon_summary_in_tx, get_settlement_detail_v2_in_tx,
    list_settlements_paginated_in_tx, list_unsettled_gateway_payments_in_tx,
};
use crate::services::gateway_recon_service::{
    create_settlement_v2_in_tx, get_settlement_proof_asset_in_tx, preview_settlement_csv_in_tx,
    reverse_settlement_in_tx,
};
use crate::services::gateway_recon_types::{
    CreateSettlementV2Request, CsvSettlementPreviewDto, GatewayReconSettlementDetailDto,
    GatewayReconSettlementDto, GatewayReconSummaryDto, ImportSettlementCsvRequest,
    ReverseSettlementRequest, SettlementListFilter, UnsettledGatewayPaymentDto,
    UnsettledPaymentFilter,
};
use crate::services::tenant_rbac_defs::{
    PERM_FIN_MANAGE_GL, PERM_FIN_REVERSE_LEDGER, PERM_FIN_VIEW_GL,
};
use crate::services::tenant_rbac_service::ensure_finance_perm_in_tx;
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/finance/reconciliation/summary",
            get(get_recon_summary),
        )
        .route(
            "/api/v1/finance/reconciliation/unsettled-payments",
            get(list_unsettled_payments),
        )
        .route(
            "/api/v1/finance/reconciliation/settlements",
            get(list_settlements).post(create_settlement),
        )
        .route(
            "/api/v1/finance/reconciliation/settlements/import-csv-preview",
            post(import_csv_preview),
        )
        .route(
            "/api/v1/finance/reconciliation/settlements/{id}",
            get(get_settlement_detail),
        )
        .route(
            "/api/v1/finance/reconciliation/settlements/{id}/reverse",
            post(reverse_settlement),
        )
        .route(
            "/api/v1/finance/reconciliation/settlements/{id}/proof-url",
            get(get_settlement_proof_url),
        )
}

#[derive(Debug, Deserialize)]
pub struct ListSettlementsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub provider: Option<String>,
    pub search: Option<String>,
    pub has_variance: Option<bool>,
    pub include_reversed: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ReconSummaryQuery {
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct UnsettledQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub search: Option<String>,
    pub channel_type: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub outlet_id: Option<Uuid>,
}

async fn guard_recon(
    state: &AppState,
    ctx: &TenantContext,
    perm: &'static str,
    is_mutation: bool,
) -> AppResult<()> {
    let ent = assert_module_access(
        state,
        ctx.tenant_id,
        ctx.user.user_id,
        "finance",
        ModuleTier::Full,
        is_mutation,
    )
    .await?;
    if !ent
        .config
        .get("allow_gateway_reconciliation")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Err(AppError::forbidden_code(
            "GATEWAY_RECON_LOCKED",
            "Fitur Rekonsiliasi Gateway (allow_gateway_reconciliation) belum diaktifkan pada paket tenant ini.",
        ));
    }
    let role = ctx.role.clone();
    let is_sup = ctx.user.is_superadmin;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(
            &mut tx,
            ctx.tenant_id,
            &role,
            is_sup,
            perm,
            "Anda tidak memiliki izin mengakses Rekonsiliasi Gateway",
        )
        .await?;
        Ok(((), tx))
    })
    .await?;
    Ok(())
}

pub async fn get_recon_summary(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ReconSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<GatewayReconSummaryDto>>> {
    guard_recon(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let dto = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((
                get_gateway_recon_summary_in_tx(&mut tx, ctx.tenant_id, q.date_from, q.date_to)
                    .await?,
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan rekonsiliasi gateway dimuat")))
}

pub async fn list_unsettled_payments(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<UnsettledQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<UnsettledGatewayPaymentDto>>>> {
    guard_recon(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let filter = UnsettledPaymentFilter {
        search: q.search,
        channel_type: q.channel_type,
        date_from: q.date_from,
        date_to: q.date_to,
        outlet_id: q.outlet_id,
    };
    let (items, total) = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((
                list_unsettled_gateway_payments_in_tx(
                    &mut tx,
                    ctx.tenant_id,
                    &filter,
                    page,
                    per_page,
                )
                .await?,
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Transaksi clearing gateway belum cair dimuat",
    )))
}

pub async fn list_settlements(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListSettlementsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<GatewayReconSettlementDto>>>> {
    guard_recon(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let filter = SettlementListFilter {
        date_from: q.date_from,
        date_to: q.date_to,
        provider: q.provider,
        search: q.search,
        has_variance: q.has_variance.unwrap_or(false),
        include_reversed: q.include_reversed.unwrap_or(false),
    };
    let (mut items, total) = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((
                list_settlements_paginated_in_tx(&mut tx, ctx.tenant_id, &filter, page, per_page)
                    .await?,
                tx,
            ))
        },
    )
    .await?;
    enrich_settlement_actors(&state.pg, &mut items).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Riwayat settlement gateway dimuat",
    )))
}

pub async fn create_settlement(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateSettlementV2Request>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_recon(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let (id, created) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = create_settlement_v2_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    let msg = if created {
        "Settlement gateway berhasil direkonsiliasi"
    } else {
        "Settlement sudah tercatat (idempotent)"
    };
    Ok((status, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), msg))))
}

pub async fn get_settlement_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<GatewayReconSettlementDetailDto>>> {
    guard_recon(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let mut dto = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((get_settlement_detail_v2_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
        },
    )
    .await?;
    enrich_settlement_actors(&state.pg, std::slice::from_mut(&mut dto.summary)).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail settlement gateway dimuat")))
}

pub async fn reverse_settlement(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<ReverseSettlementRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_recon(&state, &ctx, PERM_FIN_REVERSE_LEDGER, true).await?;
    let rev_id = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let rid = reverse_settlement_in_tx(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                id,
                &req.reason,
                req.idempotency_key.as_deref(),
            )
            .await?;
            Ok((rid, tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(
            serde_json::json!({ "id": rev_id }),
            "Batch settlement berhasil dibalik (append-only)",
        )),
    ))
}

pub async fn get_settlement_proof_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    guard_recon(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let (bucket, object_key, asset_id) = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((get_settlement_proof_asset_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
        },
    )
    .await?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let signed_url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse { asset_id, signed_url, expires_in_seconds: ttl },
        "Signed URL bukti rekening koran berhasil dibuat",
    )))
}

pub async fn import_csv_preview(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<ImportSettlementCsvRequest>,
) -> AppResult<Json<ApiEnvelope<CsvSettlementPreviewDto>>> {
    guard_recon(&state, &ctx, PERM_FIN_MANAGE_GL, false).await?;
    let dto = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((preview_settlement_csv_in_tx(&mut tx, ctx.tenant_id, &req.csv_content).await?, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Pratinjau CSV rekening koran selesai diproses")))
}
