use axum::routing::{get, post};
use axum::Router;

use crate::routes::pos_sync_routes;
use crate::AppState;

/// Wave 2 (*Offline POS Sync*) sub-router (`Phase 7`, Task `7a-api`).
pub fn build_w2_router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/pos/sync/batch",
            post(pos_sync_routes::sync_pos_batch),
        )
        .route("/api/v1/pos/sync/pull", get(pos_sync_routes::sync_pos_pull))
}
