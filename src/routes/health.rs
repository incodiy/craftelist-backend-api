use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

use crate::response::ApiEnvelope;
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct HealthStatus {
    pub status: String,
    pub database: String,
    pub redis: String,
}

#[utoipa::path(get, path = "/health/live", responses((status = 200, description = "Liveness probe")))]
pub async fn live() -> Json<ApiEnvelope<HealthStatus>> {
    Json(ApiEnvelope::ok(
        HealthStatus {
            status: "ok".to_owned(),
            database: "skipped".to_owned(),
            redis: "skipped".to_owned(),
        },
        "Service alive",
    ))
}

#[utoipa::path(
    get,
    path = "/health/ready",
    responses(
        (status = 200, description = "Readiness probe ok"),
        (status = 503, description = "Dependency not ready")
    )
)]
pub async fn ready(State(state): State<AppState>) -> (StatusCode, Json<ApiEnvelope<HealthStatus>>) {
    let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pg)
        .await
        .is_ok();

    let mut conn = state.redis.clone();
    let redis_ok = redis::cmd("PING")
        .query_async::<String>(&mut conn)
        .await
        .map(|s| s == "PONG")
        .unwrap_or(false);

    let all_ok = db_ok && redis_ok;
    let status_code = if all_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let payload = HealthStatus {
        status: if all_ok { "ready" } else { "degraded" }.to_owned(),
        database: if db_ok { "ok" } else { "down" }.to_owned(),
        redis: if redis_ok { "ok" } else { "down" }.to_owned(),
    };
    (
        status_code,
        Json(ApiEnvelope::ok(
            payload,
            if all_ok {
                "Service ready"
            } else {
                "Service degraded"
            },
        )),
    )
}
