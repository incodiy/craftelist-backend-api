use axum::extract::{Query, State};
use axum::Json;

use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::pos_sync_pull_service::pull_pos_catalog;
use crate::services::pos_sync_service::process_sync_batch;
use crate::services::pos_sync_types::{
    PosSyncBatchData, PosSyncBatchRequest, PosSyncPullData, PosSyncPullQuery,
};
use crate::AppState;

/// Push batch outbox luring (max 50 events, idempotent replay & `ORDER_LOCAL_VOID` append-only pair).
pub async fn sync_pos_batch(
    State(st): State<AppState>,
    t: TenantContext,
    Json(req): Json<PosSyncBatchRequest>,
) -> AppResult<Json<ApiEnvelope<PosSyncBatchData>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let data = process_sync_batch(&st, &t, &req).await?;
    Ok(Json(ApiEnvelope::ok(
        data,
        "Batch sinkronisasi POS diproses",
    )))
}

/// Delta pull katalog, metode bayar, lot stok, pajak/service charge, & promo aktif untuk cache luring.
pub async fn sync_pos_pull(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<PosSyncPullQuery>,
) -> AppResult<Json<ApiEnvelope<PosSyncPullData>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let data = pull_pos_catalog(&st, &t, &q).await?;
    Ok(Json(ApiEnvelope::ok(data, "Delta sinkronisasi POS")))
}
