use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_auth_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::media::PresignedUploadResponse;
use crate::services::entitlement_service::assert_module_access;
use crate::services::hr_kiosk_service::{
    load_kiosk_schedule_in_tx, record_kiosk_clock_in_tx, resolve_kiosk_device_in_auth_tx,
    KioskClockOutcome, ResolvedKioskDevice,
};
use crate::services::hr_types::{KioskClockRequest, KioskClockResultDto, KioskScheduleEntryDto};
use crate::AppState;

const HEADER_KIOSK_TOKEN: &str = "x-kiosk-token";

#[derive(Debug, Deserialize)]
pub struct KioskSelfieUploadRequest {
    pub ext: String,
    pub mime_type: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/hr/kiosk/schedule", get(get_kiosk_schedule))
        .route("/api/v1/hr/kiosk/selfie-upload-url", post(create_kiosk_selfie_upload_url))
        .route("/api/v1/hr/kiosk/clock", post(post_kiosk_clock))
}

async fn authenticate_kiosk(state: &AppState, headers: &HeaderMap) -> AppResult<ResolvedKioskDevice> {
    let raw = headers
        .get(HEADER_KIOSK_TOKEN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Unauthorized("Header X-Kiosk-Token diperlukan".to_owned()))?;
    let token = raw.to_owned();
    let dev = with_auth_tx(&state.pg, move |mut tx| async move {
        Ok((resolve_kiosk_device_in_auth_tx(&mut tx, &token).await?, tx))
    })
    .await?;

    let ent = assert_module_access(
        state,
        dev.tenant_id,
        Uuid::nil(),
        "hr",
        ModuleTier::Lite,
        true,
    )
    .await?;
    let kiosk_enabled = ent
        .config
        .get("kiosk_mode_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !kiosk_enabled {
        return Err(AppError::forbidden_code(
            "KIOSK_DISABLED",
            "Mode Kiosk absensi tidak aktif pada paket tenant ini.",
        ));
    }
    Ok(dev)
}

/// `GET /api/v1/hr/kiosk/schedule` — Strictly scoped to the device's outlet, zero PII.
pub async fn get_kiosk_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<ApiEnvelope<Vec<KioskScheduleEntryDto>>>> {
    let dev = authenticate_kiosk(&state, &headers).await?;
    let tenant_id = dev.tenant_id;
    let data = with_tenant_tx(&state.pg, tenant_id, Uuid::nil(), move |mut tx| async move {
        Ok((load_kiosk_schedule_in_tx(&mut tx, &dev).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Jadwal kiosk hari ini")))
}

/// `POST /api/v1/hr/kiosk/selfie-upload-url` — Presigned private MinIO upload for kiosk selfie.
pub async fn create_kiosk_selfie_upload_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<KioskSelfieUploadRequest>,
) -> AppResult<Json<ApiEnvelope<PresignedUploadResponse>>> {
    let dev = authenticate_kiosk(&state, &headers).await?;
    let mime = req.mime_type.trim().to_ascii_lowercase();
    let ext = req.ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let ok = matches!(
        (mime.as_str(), ext.as_str()),
        ("image/jpeg" | "image/jpg", "jpg" | "jpeg")
            | ("image/png", "png")
            | ("image/webp", "webp")
    );
    if !ok {
        return Err(AppError::validation(
            "mime_type",
            "Foto selfie kiosk wajib JPEG, PNG, atau WebP",
        ));
    }
    let asset_id = Uuid::now_v7();
    let object_key = format!("tenants/{}/attendance-selfie/{asset_id}.{ext}", dev.tenant_id);
    let bucket = state.config.s3_private_bucket.clone();
    let upload_url = state
        .s3
        .presign_put(&bucket, &object_key, state.config.s3_signed_url_ttl_seconds, Utc::now())?;
    let tenant_id = dev.tenant_id;
    let b_ins = bucket.clone();
    let ok_ins = object_key.clone();
    with_tenant_tx(&state.pg, tenant_id, Uuid::nil(), move |mut tx| async move {
        sqlx::query(
            "INSERT INTO private_assets (id, tenant_id, asset_kind, storage_bucket, object_key, mime_type) \
             VALUES ($1, $2, 'ATTENDANCE_SELFIE'::private_asset_kind, $3, $4, $5)",
        )
        .bind(asset_id)
        .bind(tenant_id)
        .bind(&b_ins)
        .bind(&ok_ins)
        .bind(&mime)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(
        PresignedUploadResponse {
            asset_id,
            bucket,
            upload_url,
            public_url: None,
            object_key,
            expires_in_seconds: state.config.s3_signed_url_ttl_seconds,
        },
        "URL unggah selfie kiosk siap",
    )))
}

/// `POST /api/v1/hr/kiosk/clock` — PIN/QR verified clock-in/out with mandatory selfie & lockout.
pub async fn post_kiosk_clock(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<KioskClockRequest>,
) -> AppResult<Json<ApiEnvelope<KioskClockResultDto>>> {
    let dev = authenticate_kiosk(&state, &headers).await?;
    let tenant_id = dev.tenant_id;
    let outcome = with_tenant_tx(&state.pg, tenant_id, Uuid::nil(), move |mut tx| async move {
        Ok((record_kiosk_clock_in_tx(&mut tx, &dev, &req).await?, tx))
    })
    .await?;
    match outcome {
        KioskClockOutcome::Recorded(result) => {
            Ok(Json(ApiEnvelope::ok(result, "Absensi kiosk berhasil dicatat")))
        }
        KioskClockOutcome::InvalidCredential { locked } => Err(AppError::Unauthorized(if locked {
            "Kredensial kiosk salah. Akun terkunci sementara 15 menit.".to_owned()
        } else {
            "PIN atau QR karyawan tidak cocok.".to_owned()
        })),
    }
}
