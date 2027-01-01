use axum::extract::{Path, State};
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::storage::s3::S3Signer;
use crate::AppState;

const MAX_PUBLIC_MEDIA_BYTES: u64 = 5 * 1024 * 1024;

use crate::routes::media_library_routes::{normalize_sha256, sanitize_meta_text};
use crate::security::ssrf_guard::validate_public_kind_mime_ext;

#[derive(Debug, Deserialize, ToSchema)]
pub struct PublicMediaUploadRequest {
    pub media_kind: String,
    pub ext: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub sha256_hex: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
}

const VALID_PRIVATE_ASSET_KINDS: &[&str] = &[
    "PAYMENT_PROOF",
    "IMPORT_FILE",
    "PRIVACY_EXPORT",
    "INVOICE_PDF",
    "ATTENDANCE_SELFIE",
    "LEAVE_ATTACHMENT",
    "PAYSLIP_PDF",
    "CASH_RECEIPT",
];
const MAX_IMPORT_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PRIVATE_ASSET_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Deserialize, ToSchema)]
pub struct PrivateAssetUploadRequest {
    pub asset_kind: String,
    pub ext: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

fn validate_private_asset_request(
    asset_kind: &str,
    mime_type: &str,
    ext: &str,
    size_bytes: Option<u64>,
    role: &str,
) -> AppResult<(String, String, String)> {
    let kind = asset_kind.trim().to_ascii_uppercase();
    if !VALID_PRIVATE_ASSET_KINDS.contains(&kind.as_str()) {
        return Err(AppError::validation(
            "asset_kind",
            "asset_kind tidak valid",
        ));
    }
    if kind == "PRIVACY_EXPORT" {
        return Err(AppError::Forbidden(
            "Aset PRIVACY_EXPORT hanya dibuat oleh sistem worker".to_owned(),
        ));
    }
    if kind == "CASH_RECEIPT" && !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_FINANCE_ADMIN) {
        return Err(AppError::Forbidden(
            "Hanya Owner, Admin Outlet, atau Finance Admin yang diizinkan mengunggah bukti kas".to_owned(),
        ));
    }
    if matches!(kind.as_str(), "IMPORT_FILE" | "INVOICE_PDF")
        && !matches!(role, ROLE_OWNER | ROLE_ADMIN)
    {
        return Err(AppError::Forbidden(
            "Hanya Owner atau Admin Outlet yang diizinkan mengunggah jenis aset ini".to_owned(),
        ));
    }
    let mime = mime_type.trim().to_ascii_lowercase();
    let clean_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let max_bytes = match kind.as_str() {
        "IMPORT_FILE" => {
            let ok_mime = matches!(
                mime.as_str(),
                "text/csv" | "application/vnd.ms-excel" | "text/plain"
            );
            if !ok_mime || clean_ext != "csv" {
                return Err(AppError::validation(
                    "mime_type",
                    "File impor wajib berformat CSV (.csv / text/csv)",
                ));
            }
            MAX_IMPORT_FILE_BYTES
        }
        "INVOICE_PDF" | "PAYSLIP_PDF" => {
            if mime != "application/pdf" || clean_ext != "pdf" {
                return Err(AppError::validation(
                    "mime_type",
                    "Dokumen wajib berformat PDF (.pdf)",
                ));
            }
            MAX_PRIVATE_ASSET_BYTES
        }
        "LEAVE_ATTACHMENT" => {
            let ok = matches!(
                (mime.as_str(), clean_ext.as_str()),
                ("image/jpeg" | "image/jpg", "jpg" | "jpeg")
                    | ("image/png", "png")
                    | ("image/webp", "webp")
                    | ("application/pdf", "pdf")
            );
            if !ok {
                return Err(AppError::validation(
                    "mime_type",
                    "Lampiran cuti wajib JPEG, PNG, WebP, atau PDF",
                ));
            }
            MAX_PRIVATE_ASSET_BYTES
        }
        "ATTENDANCE_SELFIE" => {
            let ok = matches!(
                (mime.as_str(), clean_ext.as_str()),
                ("image/jpeg" | "image/jpg", "jpg" | "jpeg")
                    | ("image/png", "png")
                    | ("image/webp", "webp")
            );
            if !ok {
                return Err(AppError::validation(
                    "mime_type",
                    "Foto selfie absensi wajib JPEG, PNG, atau WebP",
                ));
            }
            MAX_PRIVATE_ASSET_BYTES
        }
        _ => {
            let ok = matches!(
                (mime.as_str(), clean_ext.as_str()),
                ("image/jpeg" | "image/jpg", "jpg" | "jpeg")
                    | ("image/png", "png")
                    | ("image/webp", "webp")
                    | ("application/pdf", "pdf")
            );
            if !ok {
                return Err(AppError::validation(
                    "mime_type",
                    "Bukti bayar wajib JPEG, PNG, WebP, atau PDF",
                ));
            }
            MAX_PRIVATE_ASSET_BYTES
        }
    };
    if let Some(sz) = size_bytes {
        if sz == 0 || sz > max_bytes {
            return Err(AppError::validation(
                "size_bytes",
                format!("Ukuran file harus antara 1 byte dan {} MB", max_bytes / (1024 * 1024)),
            ));
        }
    }
    Ok((kind, mime, clean_ext))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PresignedUploadResponse {
    pub asset_id: Uuid,
    pub bucket: String,
    pub object_key: String,
    pub upload_url: String,
    pub public_url: Option<String>,
    pub expires_in_seconds: u64,
}

pub fn validate_public_media_request(
    media_kind: &str,
    mime_type: &str,
    ext: &str,
    size_bytes: Option<u64>,
) -> AppResult<(String, String, String)> {
    let validated = validate_public_kind_mime_ext(media_kind, mime_type, ext)?;
    if let Some(sz) = size_bytes {
        if sz == 0 || sz > MAX_PUBLIC_MEDIA_BYTES {
            return Err(AppError::validation(
                "size_bytes",
                "Ukuran file media harus antara 1 byte dan 5 MB",
            ));
        }
    }
    Ok(validated)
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
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (media_kind, mime_type, valid_ext) =
        validate_public_media_request(&req.media_kind, &req.mime_type, &req.ext, req.size_bytes)?;
    let asset_id = Uuid::now_v7();
    let object_key = S3Signer::build_public_media_key(ctx.tenant_id, asset_id, &valid_ext)?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let upload_url =
        state
            .s3
            .presign_put(&state.s3.public_media_bucket, &object_key, ttl, Utc::now())?;
    let public_url = format!(
        "{}/{}/{}",
        state.s3.public_endpoint(),
        state.s3.public_media_bucket,
        object_key
    );

    let key_clone = object_key.clone();
    let bucket_clone = state.s3.public_media_bucket.clone();
    let public_url_clone = public_url.clone();
    let size_bytes_i64 = req.size_bytes.map(|s| s as i64);
    let sha256_hex = match req.sha256_hex.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(normalize_sha256(raw)?),
        _ => None,
    };
    let title = sanitize_meta_text(req.title.as_deref(), 200);
    let category = sanitize_meta_text(req.category.as_deref(), 80);
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type, size_bytes, sha256_hex, title, category) \
                 VALUES ($1, $2, $3::public_media_kind, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(&media_kind)
            .bind(&bucket_clone)
            .bind(&key_clone)
            .bind(&public_url_clone)
            .bind(&mime_type)
            .bind(size_bytes_i64)
            .bind(&sha256_hex)
            .bind(&title)
            .bind(&category)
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
            public_url: Some(public_url),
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
    let (asset_kind, mime_type, valid_ext) = validate_private_asset_request(
        &req.asset_kind,
        &req.mime_type,
        &req.ext,
        req.size_bytes,
        ctx.role.as_str(),
    )?;
    let asset_id = Uuid::now_v7();
    let object_key =
        S3Signer::build_private_asset_key(ctx.tenant_id, &asset_kind, asset_id, &valid_ext)?;
    let ttl = state.s3.signed_url_ttl_seconds;
    let upload_url =
        state
            .s3
            .presign_put(&state.s3.private_bucket, &object_key, ttl, Utc::now())?;

    let key_clone = object_key.clone();
    let bucket_clone = state.s3.private_bucket.clone();
    let size_bytes_i64 = req.size_bytes.map(|s| s as i64);
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes) \
                 VALUES ($1, $2, $3, $4::private_asset_kind, $5, $6, $7, $8)",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(ctx.user.user_id)
            .bind(&asset_kind)
            .bind(&bucket_clone)
            .bind(&key_clone)
            .bind(&mime_type)
            .bind(size_bytes_i64)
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
            public_url: None,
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
    let role_for_guard = ctx.role.clone();
    let uid_for_guard = ctx.user.user_id;
    type AssetGuardRow = (String, String, String, Option<Uuid>, Option<String>, bool, bool, bool);
    let found: Option<AssetGuardRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row = sqlx::query_as(
                "SELECT pa.storage_bucket, pa.object_key, pa.asset_kind::text, pa.owner_user_id, \
                        (SELECT c.allocation::text FROM cash_ledger_entries c \
                         WHERE c.tenant_id = pa.tenant_id AND c.proof_asset_id = pa.id LIMIT 1), \
                        EXISTS(SELECT 1 FROM supplier_payments sp WHERE sp.tenant_id = pa.tenant_id AND sp.proof_asset_id = pa.id), \
                        EXISTS(SELECT 1 FROM receivable_payments rp WHERE rp.tenant_id = pa.tenant_id AND rp.proof_asset_id = pa.id), \
                        EXISTS(SELECT 1 FROM capex_assets ca WHERE ca.tenant_id = pa.tenant_id AND ca.proof_asset_id = pa.id) \
                 FROM private_assets pa \
                 WHERE pa.id = $1 AND pa.tenant_id = $2 AND pa.deleted_at IS NULL",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((row, tx))
        },
    )
    .await?;

    let (bucket, object_key, asset_kind, owner_uid, cash_alloc, is_sup_proof, is_ar_proof, is_capex_proof) =
        found.ok_or_else(|| AppError::NotFound("Aset privat tidak ditemukan".to_owned()))?;
    if asset_kind == "CASH_RECEIPT" || is_capex_proof {
        if !matches!(
            role_for_guard.as_str(),
            ROLE_OWNER | ROLE_ADMIN | ROLE_FINANCE_ADMIN
        ) {
            return Err(AppError::Forbidden(
                "Anda tidak memiliki akses ke bukti struk kas atau aset CapEx".to_owned(),
            ));
        }
        if cash_alloc.as_deref() == Some("PRIBADI") && role_for_guard != ROLE_OWNER {
            return Err(AppError::Forbidden(
                "Bukti kas PRIBADI hanya dapat diakses oleh OWNER".to_owned(),
            ));
        }
    }
    if asset_kind == "PAYMENT_PROOF" {
        if (is_sup_proof || is_ar_proof || is_capex_proof)
            && !matches!(role_for_guard.as_str(), ROLE_OWNER | ROLE_ADMIN | ROLE_FINANCE_ADMIN)
        {
            return Err(AppError::Forbidden(
                "Bukti pembayaran AP/AR/CapEx hanya dapat diakses oleh peran keuangan atau manajemen".to_owned(),
            ));
        }
        if !is_sup_proof
            && !is_ar_proof
            && !is_capex_proof
            && role_for_guard == ROLE_KITCHEN
            && owner_uid != Some(uid_for_guard)
        {
            return Err(AppError::Forbidden(
                "Anda tidak memiliki akses ke bukti pembayaran ini".to_owned(),
            ));
        }
    }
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
