use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use reqwest::redirect::Policy;
use reqwest::header::LOCATION;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::media_library_routes::sanitize_meta_text;
use crate::security::ssrf_guard::{
    detect_magic_mime, parse_and_validate_remote_url, resolve_and_pin_public_addr,
    sanitize_svg_bytes, validate_public_kind_mime_ext, INGEST_TIMEOUT, MAX_INGEST_BYTES,
    MAX_INGEST_REDIRECTS,
};
use crate::storage::s3::S3Signer;
use crate::AppState;

#[derive(Debug, Deserialize, ToSchema)]
pub struct IngestRemoteMediaRequest {
    pub url: String,
    #[serde(default)]
    pub media_kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IngestRemoteMediaResponse {
    pub id: Uuid,
    pub media_kind: String,
    pub public_url: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256_hex: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub duplicate_existing_id: Option<Uuid>,
}

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/media/ingest-url", post(ingest_remote_media))
}

fn infer_media_kind_from_mime(mime: &str) -> &'static str {
    if mime == "image/svg+xml" {
        "VECTOR_SVG"
    } else if mime.starts_with("video/") {
        "BRAND_VIDEO"
    } else if mime.starts_with("audio/") {
        "BRAND_AUDIO"
    } else if mime == "application/pdf"
        || mime == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    {
        "BRAND_DOCUMENT"
    } else {
        "PRODUCT_IMAGE"
    }
}

async fn fetch_remote_bytes_ssrf_safe(raw_url: &str) -> AppResult<(reqwest::Url, Vec<u8>)> {
    let mut current_url = parse_and_validate_remote_url(raw_url)?;
    for hop in 0..=MAX_INGEST_REDIRECTS {
        let (host, pinned_addr) = resolve_and_pin_public_addr(&current_url).await?;
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(INGEST_TIMEOUT)
            .connect_timeout(std::time::Duration::from_secs(5))
            .resolve(&host, pinned_addr)
            .user_agent("CraftelistMediaIngest/1.0")
            .build()
            .map_err(|e| AppError::Internal(format!("ingest client init error: {e}")))?;

        let mut resp = client
            .get(current_url.clone())
            .send()
            .await
            .map_err(|_| AppError::validation("url", "Gagal mengunduh file dari URL tujuan"))?;

        if resp.status().is_redirection() {
            if hop == MAX_INGEST_REDIRECTS {
                return Err(AppError::validation(
                    "url",
                    "Terlalu banyak redirect pada URL tujuan",
                ));
            }
            let loc = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| AppError::validation("url", "Redirect tidak memiliki header Location"))?;
            let next_url = current_url
                .join(loc)
                .map_err(|_| AppError::validation("url", "Header redirect tidak valid"))?;
            current_url = parse_and_validate_remote_url(next_url.as_str())?;
            continue;
        }

        if !resp.status().is_success() {
            return Err(AppError::validation(
                "url",
                format!("Server tujuan mengembalikan status HTTP {}", resp.status().as_u16()),
            ));
        }

        if let Some(len) = resp.content_length() {
            if len as usize > MAX_INGEST_BYTES {
                return Err(AppError::validation(
                    "url",
                    "Ukuran file remote melebihi batas maksimal 5 MB",
                ));
            }
        }

        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| AppError::validation("url", "Koneksi terputus saat mengunduh file"))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_INGEST_BYTES {
                return Err(AppError::validation(
                    "url",
                    "Ukuran file remote melebihi batas maksimal 5 MB",
                ));
            }
            buf.extend_from_slice(&chunk);
        }
        if buf.is_empty() {
            return Err(AppError::validation("url", "File remote kosong (0 byte)"));
        }
        return Ok((current_url, buf));
    }
    Err(AppError::validation("url", "Gagal memproses redirect URL"))
}

/// `POST /api/v1/media/ingest-url` — SSRF-guarded remote fetch, magic-byte validation,
/// server-side SVG sanitization, SHA-256 hash, and immutable MinIO upload.
pub async fn ingest_remote_media(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<IngestRemoteMediaRequest>,
) -> AppResult<Json<ApiEnvelope<IngestRemoteMediaResponse>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (final_url, raw_bytes) = fetch_remote_bytes_ssrf_safe(&req.url).await?;

    let (detected_mime, detected_ext) = detect_magic_mime(&raw_bytes).ok_or_else(|| {
        AppError::validation(
            "url",
            "Format file tidak didukung (verifikasi magic bytes gagal)",
        )
    })?;

    let requested_kind = req
        .media_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| infer_media_kind_from_mime(detected_mime));
    let (media_kind, mime_type, valid_ext) =
        validate_public_kind_mime_ext(requested_kind, detected_mime, detected_ext)?;

    let final_bytes = if mime_type == "image/svg+xml" {
        sanitize_svg_bytes(&raw_bytes)?
    } else {
        raw_bytes
    };
    let sha256_hex = hex::encode(Sha256::digest(&final_bytes));
    let size_bytes = final_bytes.len() as i64;

    let duplicate_existing_id: Option<Uuid> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        {
            let sha = sha256_hex.clone();
            move |mut tx| async move {
                let row: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM public_media_assets
                     WHERE tenant_id = $1 AND sha256_hex = $2 AND deleted_at IS NULL
                     ORDER BY created_at DESC LIMIT 1",
                )
                .bind(ctx.tenant_id)
                .bind(&sha)
                .fetch_optional(&mut *tx)
                .await?;
                Ok((row.map(|r| r.0), tx))
            }
        },
    )
    .await?;

    let asset_id = Uuid::now_v7();
    let object_key = S3Signer::build_public_media_key(ctx.tenant_id, asset_id, &valid_ext)?;
    state
        .s3
        .put_object_bytes(
            &state.s3.public_media_bucket,
            &object_key,
            &mime_type,
            &final_bytes,
        )
        .await?;

    let public_url = format!(
        "{}/{}/{}",
        state.s3.public_endpoint(),
        state.s3.public_media_bucket,
        object_key
    );
    let inferred_name = final_url
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .filter(|s| !s.is_empty());
    let title = sanitize_meta_text(req.title.as_deref().or(inferred_name), 200);
    let category = sanitize_meta_text(req.category.as_deref(), 80);

    let bucket_clone = state.s3.public_media_bucket.clone();
    let key_clone = object_key.clone();
    let url_clone = public_url.clone();
    let kind_clone = media_kind.clone();
    let mime_clone = mime_type.clone();
    let sha_clone = sha256_hex.clone();
    let title_clone = title.clone();
    let cat_clone = category.clone();

    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO public_media_assets
                    (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type, size_bytes, sha256_hex, title, category)
                 VALUES ($1, $2, $3::public_media_kind, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(&kind_clone)
            .bind(&bucket_clone)
            .bind(&key_clone)
            .bind(&url_clone)
            .bind(&mime_clone)
            .bind(size_bytes)
            .bind(&sha_clone)
            .bind(&title_clone)
            .bind(&cat_clone)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        IngestRemoteMediaResponse {
            id: asset_id,
            media_kind,
            public_url,
            mime_type,
            size_bytes,
            sha256_hex,
            title,
            category,
            duplicate_existing_id,
        },
        "Media remote berhasil diverifikasi dan disimpan",
    )))
}
