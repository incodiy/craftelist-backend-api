use axum::extract::{Path, State};
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::storage::s3::S3Signer;
use crate::AppState;

#[derive(Debug, Deserialize, ToSchema)]
pub struct PublicMediaUploadRequest {
    pub media_kind: String,
    pub ext: String,
    pub mime_type: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PrivateAssetUploadRequest {
    pub asset_kind: String,
    pub ext: String,
    pub mime_type: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PresignedUploadResponse {
    pub asset_id: Uuid,
    pub bucket: String,
    pub object_key: String,
    pub upload_url: String,
    pub expires_in_seconds: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SignedGetResponse {
    pub asset_id: Uuid,
    pub signed_url: String,
    pub expires_in_seconds: u64,
}

#[utoipa::path(
    post,
    path = "/api/v1/media/upload-url",
    request_body = PublicMediaUploadRequest,
    responses((status = 200, description = "Pre-signed PUT URL for public media"))
)]
pub async fn public_media_upload_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<PublicMediaUploadRequest>,
) -> AppResult<Json<ApiEnvelope<PresignedUploadResponse>>> {
    let asset_id = Uuid::now_v7();
    let object_key = S3Signer::build_public_media_key(ctx.tenant_id, asset_id, &req.ext)?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let upload_url =
        state
            .s3
            .presign_put(&state.s3.public_media_bucket, &object_key, ttl, Utc::now())?;
    let public_url = format!(
        "{}/{}/{}",
        state.config.s3_endpoint.trim_end_matches('/'),
        state.s3.public_media_bucket,
        object_key
    );

    let key_clone = object_key.clone();
    let bucket_clone = state.s3.public_media_bucket.clone();
    let media_kind = req.media_kind.trim().to_ascii_uppercase();
    let mime_type = req.mime_type.trim().to_owned();
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type) \
                 VALUES ($1, $2, $3::public_media_kind, $4, $5, $6, $7)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(&media_kind)
            .bind(&bucket_clone)
            .bind(&key_clone)
            .bind(&public_url)
            .bind(&mime_type)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        PresignedUploadResponse {
            asset_id,
            bucket: state.s3.public_media_bucket.clone(),
            object_key,
            upload_url,
            expires_in_seconds: ttl,
        },
        "URL upload media publik berhasil dibuat",
    )))
}

#[utoipa::path(
    post,
    path = "/api/v1/assets/upload-url",
    request_body = PrivateAssetUploadRequest,
    responses((status = 200, description = "Pre-signed PUT URL for private asset"))
)]
pub async fn private_asset_upload_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<PrivateAssetUploadRequest>,
) -> AppResult<Json<ApiEnvelope<PresignedUploadResponse>>> {
    let asset_id = Uuid::now_v7();
    let object_key =
        S3Signer::build_private_asset_key(ctx.tenant_id, &req.asset_kind, asset_id, &req.ext)?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let upload_url =
        state
            .s3
            .presign_put(&state.s3.private_bucket, &object_key, ttl, Utc::now())?;

    let key_clone = object_key.clone();
    let bucket_clone = state.s3.private_bucket.clone();
    let asset_kind = req.asset_kind.trim().to_ascii_uppercase();
    let mime_type = req.mime_type.trim().to_owned();
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type) \
                 VALUES ($1, $2, $3, $4::private_asset_kind, $5, $6, $7)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(ctx.user.user_id)
            .bind(&asset_kind)
            .bind(&bucket_clone)
            .bind(&key_clone)
            .bind(&mime_type)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        PresignedUploadResponse {
            asset_id,
            bucket: state.s3.private_bucket.clone(),
            object_key,
            upload_url,
            expires_in_seconds: ttl,
        },
        "URL upload aset privat berhasil dibuat",
    )))
}

#[utoipa::path(
    get,
    path = "/api/v1/assets/{asset_id}/signed-url",
    params(("asset_id" = Uuid, Path, description = "Private asset UUID")),
    responses((status = 200, description = "Short-lived signed GET URL"))
)]
pub async fn private_asset_signed_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<SignedGetResponse>>> {
    let found: Option<(String, String)> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "SELECT storage_bucket, object_key FROM private_assets \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;

    let (bucket, object_key) =
        found.ok_or_else(|| AppError::NotFound("Aset privat tidak ditemukan".to_owned()))?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let signed_url = state
        .s3
        .presign_get(&bucket, &object_key, ttl, Utc::now())?;

    Ok(Json(ApiEnvelope::ok(
        SignedGetResponse {
            asset_id,
            signed_url,
            expires_in_seconds: ttl,
        },
        "Signed URL aset privat berhasil dibuat",
    )))
}
