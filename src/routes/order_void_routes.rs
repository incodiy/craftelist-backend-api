use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{OrderDto, VoidOrRefundOrderRequest};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::order_void_service::{process_void_or_refund_in_tx, VoidOrderParams};
use crate::services::recipe_hpp_types::parse_opt_dec;
use crate::AppState;

/// Void, Refund, or DP Forfeit enforcing `SP-09` (no auto-restock for damaged food return)
/// and `ADR-017` (`COMPLETED -> VOIDED` requires `INPUT_ERROR_UNHANDLED` + same day or open shift).
pub async fn void_or_refund_order(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<VoidOrRefundOrderRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let idem_key = require_idempotency_key(&headers)?;
    let action = req.action.trim().to_ascii_uppercase();
    if !matches!(action.as_str(), "VOID" | "REFUND" | "DP_FORFEIT") {
        return Err(AppError::validation(
            "action",
            "action wajib VOID, REFUND, atau DP_FORFEIT",
        ));
    }
    let reason_kind = req.void_reason_kind.trim().to_ascii_uppercase();
    if !matches!(
        reason_kind.as_str(),
        "INPUT_ERROR_UNHANDLED" | "DAMAGED_FOOD_RETURN" | "CUSTOMER_CANCEL_PO"
    ) {
        return Err(AppError::validation(
            "void_reason_kind",
            "void_reason_kind tidak valid",
        ));
    }
    let refund_amt = parse_opt_dec("refund_amount", req.refund_amount.as_deref())?;

    let (dto, outlet_id) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let res = process_void_or_refund_in_tx(
                &mut tx,
                VoidOrderParams {
                    tenant_id: t.tenant_id,
                    actor_user_id: t.user.user_id,
                    order_id,
                    idem_key: &idem_key,
                    action: &action,
                    reason_kind: &reason_kind,
                    refund_amt,
                    req: &req,
                },
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    invalidate_alerts_cache(&st.redis, t.tenant_id, Some(outlet_id)).await;
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Aksi void/refund/DP hangus berhasil diproses",
    )))
}
