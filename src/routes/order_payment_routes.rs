use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use craftelist_core::round_scale4;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{
    AddOrderPaymentRequest, OrderDto, OrderPaymentDto, VerifyPaymentRequest,
};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::order_payment_service::{
    record_order_payment_in_tx, verify_manual_payment_in_tx, RecordPaymentParams,
};
use crate::services::recipe_hpp_types::parse_pos_dec;
use crate::AppState;

pub async fn add_order_payment(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<AddOrderPaymentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OrderPaymentDto>>)> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let idem_key = require_idempotency_key(&headers)?;
    let kind = req.payment_kind.trim().to_ascii_uppercase();
    if !matches!(kind.as_str(), "FULL" | "DEPOSIT_DP" | "BALANCE_SETTLEMENT") {
        return Err(AppError::validation(
            "payment_kind",
            "payment_kind wajib FULL, DEPOSIT_DP, atau BALANCE_SETTLEMENT",
        ));
    }
    let amount = round_scale4(parse_pos_dec("amount", &req.amount)?);

    let (dto, outlet_id) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let res = record_order_payment_in_tx(
                &mut tx,
                RecordPaymentParams {
                    tenant_id: t.tenant_id,
                    user_id: t.user.user_id,
                    role: &t.role,
                    order_id,
                    idem_key: &idem_key,
                    req: &req,
                    amount,
                    force_auto_verified: false,
                    provider_ref: None,
                    gateway_channel_code: None,
                    gateway_fee_amount: rust_decimal::Decimal::ZERO,
                },
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(outlet_id)).await;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Pembayaran pesanan dicatat")),
    ))
}

pub async fn verify_order_payment(
    State(st): State<AppState>,
    t: TenantContext,
    Path((order_id, payment_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<VerifyPaymentRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let decision = req.decision.trim().to_ascii_uppercase();
    if decision != "APPROVE" && decision != "REJECT" {
        return Err(AppError::validation(
            "decision",
            "decision wajib APPROVE atau REJECT",
        ));
    }

    let include_cost = crate::services::order_service::can_view_order_cost(&t.role, t.user.is_superadmin);
    let mut dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let detail = verify_manual_payment_in_tx(
                &mut tx,
                t.tenant_id,
                t.user.user_id,
                order_id,
                payment_id,
                &decision,
                req.notes.as_deref(),
            )
            .await?;
            Ok((detail, tx))
        },
    )
    .await?;

    if !include_cost {
        dto.total_direct_cogs_snapshot = None;
    }
    Ok(Json(ApiEnvelope::ok(dto, "Verifikasi pembayaran diproses")))
}
