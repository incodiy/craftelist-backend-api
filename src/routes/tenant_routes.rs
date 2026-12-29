use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::outlet_service;
use crate::services::outlet_types::{
    CreateOutletRequest, ListOutletsQuery, OutletDetailDto, OutletDto, SuggestOutletCodeQuery,
    SuggestedOutletCodeDto, UpdateOutletRequest, UpdateOutletStatusRequest,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_service::{
    validate_benchmark_margin, validate_brand_color, validate_business_name,
    validate_display_font_key, validate_instagram_handle, validate_tax_rate,
    validate_timezone_iana, validate_whatsapp_number, TenantProfileDto, UpdateTenantProfileRequest,
};
use crate::AppState;

#[derive(Debug, sqlx::FromRow)]
struct TenantRow {
    id: Uuid,
    slug: String,
    business_name: String,
    timezone: String,
    tax_enabled: bool,
    tax_rate_pct: Decimal,
    service_charge_pct: Decimal,
    default_benchmark_margin_pct: Decimal,
    status: String,
    white_label_enabled: bool,
    logo_asset_id: Option<Uuid>,
    logo_public_url: Option<String>,
    hero_banner_asset_id: Option<Uuid>,
    hero_banner_public_url: Option<String>,
    tagline: Option<String>,
    story_html: Option<String>,
    brand_primary_color: Option<String>,
    display_font_key: Option<String>,
    whatsapp_number: Option<String>,
    instagram_handle: Option<String>,
}

const TENANT_SEL: &str = "SELECT t.id, t.slug, t.business_name, t.timezone, t.tax_enabled, \
    t.tax_rate_pct, t.service_charge_pct, t.default_benchmark_margin_pct, t.status::text AS status, t.white_label_enabled, \
    t.logo_asset_id, m.public_url AS logo_public_url, \
    t.hero_banner_asset_id, b.public_url AS hero_banner_public_url, \
    t.tagline, t.story_html, t.brand_primary_color, t.display_font_key, \
    t.whatsapp_number, t.instagram_handle \
    FROM tenants t \
    LEFT JOIN public_media_assets m ON m.id = t.logo_asset_id AND m.tenant_id = t.id \
    LEFT JOIN public_media_assets b ON b.id = t.hero_banner_asset_id AND b.tenant_id = t.id";

fn map_tenant(r: TenantRow) -> TenantProfileDto {
    TenantProfileDto {
        id: r.id,
        slug: r.slug,
        business_name: r.business_name,
        timezone: r.timezone,
        tax_enabled: r.tax_enabled,
        tax_rate_pct: r.tax_rate_pct.to_string(),
        service_charge_pct: r.service_charge_pct.to_string(),
        default_benchmark_margin_pct: r.default_benchmark_margin_pct.normalize().to_string(),
        status: r.status,
        white_label_enabled: r.white_label_enabled,
        logo_asset_id: r.logo_asset_id,
        logo_public_url: r.logo_public_url,
        hero_banner_asset_id: r.hero_banner_asset_id,
        hero_banner_public_url: r.hero_banner_public_url,
        tagline: r.tagline,
        story_html: r.story_html,
        brand_primary_color: r.brand_primary_color,
        display_font_key: r.display_font_key,
        whatsapp_number: r.whatsapp_number,
        instagram_handle: r.instagram_handle,
    }
}

pub async fn get_profile(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<TenantProfileDto>>> {
    let row: Option<TenantRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!("{TENANT_SEL} WHERE t.id = $1 AND t.deleted_at IS NULL");
            let r = sqlx::query_as(&sql)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Profil tenant tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_tenant(r), "Profil tenant")))
}

pub async fn update_profile(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpdateTenantProfileRequest>,
) -> AppResult<Json<ApiEnvelope<TenantProfileDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let business_name = match req.business_name.as_deref() {
        Some(raw) => Some(validate_business_name(raw)?),
        None => None,
    };
    let timezone = match req.timezone.as_deref() {
        Some(raw) => Some(validate_timezone_iana(raw)?),
        None => None,
    };
    if let Some(t) = req.tax_rate_pct {
        validate_tax_rate(t, "tax_rate_pct")?;
    }
    if let Some(s) = req.service_charge_pct {
        validate_tax_rate(s, "service_charge_pct")?;
    }
    if let Some(bm) = req.default_benchmark_margin_pct {
        validate_benchmark_margin(bm)?;
    }
    let clear_logo = req.clear_logo.unwrap_or(false);
    let logo_asset_id = req.logo_asset_id;
    let clear_banner = req.clear_hero_banner.unwrap_or(false);
    let hero_banner_asset_id = req.hero_banner_asset_id;
    let tagline = req.tagline.as_deref().map(|s| {
        let stripped = ammonia::Builder::empty().clean(s.trim()).to_string();
        stripped
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .chars()
            .take(180)
            .collect::<String>()
    });
    let story_html = req
        .story_html
        .as_deref()
        .map(|s| ammonia::clean(s.trim()));
    let brand_primary_color = match req.brand_primary_color.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(String::new()),
        Some(raw) => Some(validate_brand_color(raw)?),
        None => None,
    };
    let display_font_key = match req.display_font_key.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(String::new()),
        Some(raw) => Some(validate_display_font_key(raw)?),
        None => None,
    };
    let whatsapp_number = match req.whatsapp_number.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(String::new()),
        Some(raw) => Some(validate_whatsapp_number(raw)?),
        None => None,
    };
    let instagram_handle = match req.instagram_handle.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(String::new()),
        Some(raw) => Some(validate_instagram_handle(raw)?),
        None => None,
    };
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;

    let row: Option<TenantRow> = with_tenant_tx(
        &state.pg,
        tenant_id,
        user_id,
        move |mut tx| async move {
            if let Some(aid) = logo_asset_id {
                let ok: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM public_media_assets \
                     WHERE id = $1 AND tenant_id = $2 AND media_kind = 'TENANT_LOGO'::public_media_kind",
                )
                .bind(aid)
                .bind(tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if ok.is_none() {
                    return Err(AppError::validation(
                        "logo_asset_id",
                        "Aset logo tidak ditemukan atau bukan milik tenant ini",
                    ));
                }
            }
            if let Some(bid) = hero_banner_asset_id {
                let ok: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM public_media_assets \
                     WHERE id = $1 AND tenant_id = $2 AND media_kind = 'STOREFRONT_BANNER'::public_media_kind",
                )
                .bind(bid)
                .bind(tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if ok.is_none() {
                    return Err(AppError::validation(
                        "hero_banner_asset_id",
                        "Aset banner hero tidak ditemukan atau bukan jenis STOREFRONT_BANNER milik tenant ini",
                    ));
                }
            }

            let updated: Option<(Uuid,)> = sqlx::query_as(
                "UPDATE tenants SET \
                   business_name = COALESCE($2, business_name), \
                   timezone = COALESCE($3, timezone), \
                   tax_enabled = COALESCE($4, tax_enabled), \
                   tax_rate_pct = COALESCE($5, tax_rate_pct), \
                   service_charge_pct = COALESCE($6, service_charge_pct), \
                   logo_asset_id = CASE WHEN $7::boolean THEN NULL ELSE COALESCE($8, logo_asset_id) END, \
                   hero_banner_asset_id = CASE WHEN $9::boolean THEN NULL ELSE COALESCE($10, hero_banner_asset_id) END, \
                   tagline = CASE WHEN $11::text IS NOT NULL THEN NULLIF($11, '') ELSE tagline END, \
                   story_html = CASE WHEN $12::text IS NOT NULL THEN NULLIF($12, '') ELSE story_html END, \
                   brand_primary_color = CASE WHEN $13::text IS NOT NULL THEN NULLIF($13, '') ELSE brand_primary_color END, \
                   display_font_key = CASE WHEN $14::text IS NOT NULL THEN NULLIF($14, '') ELSE display_font_key END, \
                   whatsapp_number = CASE WHEN $15::text IS NOT NULL THEN NULLIF($15, '') ELSE whatsapp_number END, \
                   instagram_handle = CASE WHEN $16::text IS NOT NULL THEN NULLIF($16, '') ELSE instagram_handle END, \
                   default_benchmark_margin_pct = COALESCE($17, default_benchmark_margin_pct), \
                   updated_at = NOW() \
                 WHERE id = $1 AND deleted_at IS NULL \
                 RETURNING id",
            )
            .bind(tenant_id)
            .bind(&business_name)
            .bind(&timezone)
            .bind(req.tax_enabled)
            .bind(req.tax_rate_pct)
            .bind(req.service_charge_pct)
            .bind(clear_logo)
            .bind(logo_asset_id)
            .bind(clear_banner)
            .bind(hero_banner_asset_id)
            .bind(&tagline)
            .bind(&story_html)
            .bind(&brand_primary_color)
            .bind(&display_font_key)
            .bind(&whatsapp_number)
            .bind(&instagram_handle)
            .bind(req.default_benchmark_margin_pct)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if updated.is_none() {
                return Ok((None, tx));
            }

            let meta = serde_json::json!({
                "business_name_changed": business_name.is_some(),
                "timezone_changed": timezone.is_some(),
                "tax_enabled": req.tax_enabled,
                "tax_rate_pct": req.tax_rate_pct.map(|d| d.to_string()),
                "service_charge_pct": req.service_charge_pct.map(|d| d.to_string()),
                "logo_changed": clear_logo || logo_asset_id.is_some(),
                "branding_changed": clear_banner || hero_banner_asset_id.is_some() || tagline.is_some() || story_html.is_some() || brand_primary_color.is_some() || display_font_key.is_some() || whatsapp_number.is_some() || instagram_handle.is_some(),
            });
            sqlx::query(
                "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
                 VALUES ($1, $2, $3, 'TENANT_PROFILE_UPDATE', 'tenants', $2, 'ALLOW'::audit_result, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(user_id)
            .bind(meta)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let sql = format!("{TENANT_SEL} WHERE t.id = $1 AND t.deleted_at IS NULL");
            let r = sqlx::query_as(&sql)
                .bind(tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    let r = row.ok_or_else(|| AppError::NotFound("Profil tenant tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(map_tenant(r), "Profil diperbarui")))
}

pub async fn list_outlets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListOutletsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<OutletDto>>>> {
    let (data, page, per_page, total) = outlet_service::list_outlets(&state, &ctx, &q).await?;
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(data, meta, "Daftar outlet")))
}

pub async fn suggest_outlet_code(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<SuggestOutletCodeQuery>,
) -> AppResult<Json<ApiEnvelope<SuggestedOutletCodeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::suggest_outlet_code(&state, &ctx, &q.name, q.exclude_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Saran kode outlet unik")))
}

pub async fn get_outlet_detail(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<OutletDetailDto>>> {
    let dto = outlet_service::get_outlet_detail(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail outlet")))
}

pub async fn create_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOutletRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<OutletDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::create_outlet(&state, &ctx, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Outlet dibuat")),
    ))
}

pub async fn update_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<UpdateOutletRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::update_outlet(&state, &ctx, outlet_id, req).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Outlet diperbarui")))
}

pub async fn update_outlet_status(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
    Json(req): Json<UpdateOutletStatusRequest>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::update_outlet_status(&state, &ctx, outlet_id, req).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status outlet diperbarui")))
}

pub async fn rotate_outlet_qr(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<OutletDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let dto = outlet_service::rotate_outlet_qr(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Token QR outlet diperbarui")))
}

pub async fn delete_outlet(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(outlet_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    outlet_service::delete_outlet(&state, &ctx, outlet_id).await?;
    Ok(Json(ApiEnvelope::ok((), "Outlet dihapus")))
}
