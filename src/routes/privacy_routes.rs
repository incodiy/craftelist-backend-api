use axum::extract::State;
use axum::Json;
use uuid::Uuid;

use crate::db::rls_tx::with_auth_user_tx;
use crate::error::AppResult;
use crate::middleware::auth::AuthUser;
use crate::response::ApiEnvelope;
use crate::services::member_service::PrivacyRequestDto;
use crate::AppState;

pub async fn request_export(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<PrivacyRequestDto>>> {
    let req_id = Uuid::now_v7();
    let row: (Uuid, String, String) =
        with_auth_user_tx(&state.pg, user.user_id, move |mut tx| async move {
            let r = sqlx::query_as(
                "INSERT INTO privacy_requests (id, user_id, request_type, source_channel, status) \
                 VALUES ($1, $2, 'EXPORT'::privacy_request_type, 'WEB'::privacy_source_channel, 'PENDING'::privacy_request_status) \
                 RETURNING id, request_type::text, status::text",
            )
            .bind(req_id)
            .bind(user.user_id)
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        })
        .await?;
    Ok(Json(ApiEnvelope::ok(
        PrivacyRequestDto {
            id: row.0,
            request_type: row.1,
            status: row.2,
        },
        "Permintaan ekspor data UU PDP diterima",
    )))
}

pub async fn request_delete(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<PrivacyRequestDto>>> {
    let req_id = Uuid::now_v7();
    let row: (Uuid, String, String) =
        with_auth_user_tx(&state.pg, user.user_id, move |mut tx| async move {
            let r = sqlx::query_as(
                "INSERT INTO privacy_requests (id, user_id, request_type, source_channel, status) \
                 VALUES ($1, $2, 'DELETION'::privacy_request_type, 'WEB'::privacy_source_channel, 'PENDING'::privacy_request_status) \
                 RETURNING id, request_type::text, status::text",
            )
            .bind(req_id)
            .bind(user.user_id)
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        })
        .await?;
    Ok(Json(ApiEnvelope::ok(
        PrivacyRequestDto {
            id: row.0,
            request_type: row.1,
            status: row.2,
        },
        "Permintaan penghapusan akun UU PDP diterima",
    )))
}
