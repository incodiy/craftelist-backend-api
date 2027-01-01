use std::collections::HashSet;

use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::NaiveTime;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::db::rls_tx::{with_public_tx, with_worker_tx};
use crate::error::AppResult;
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::public_storefront_dto::{
    PublicDeliveryZoneDto, PublicModifierDto, PublicModifierGroupDto, PublicOutletDto,
    PublicPaymentMethodDto, PublicProductDto, PublicProductsQuery, PublicStorefrontDto,
    PublicVariantDto,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

fn parse_dec_cmp(raw: &str) -> Decimal {
    raw.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

/// `GET /api/v1/public/tenants/{slug}/storefront` — Sterile Space A profile (zero competitors, zero PII/HPP).
pub async fn get_public_storefront(
    State(st): State<AppState>,
    Path(slug): Path<String>,
) -> AppResult<Json<ApiEnvelope<PublicStorefrontDto>>> {
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let tid = tenant.id;
    let tslug = tenant.slug.clone();
    let bname = tenant.business_name.clone();
    let logo_asset_id = tenant.logo_asset_id;
    let hero_banner_asset_id = tenant.hero_banner_asset_id;

    let (logo_url, banner_url, outlets, pms, zones) = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        let logo: Option<(String,)> = if let Some(lid) = logo_asset_id {
            sqlx::query_as(
                "SELECT public_url FROM public_media_assets \
                 WHERE id=$1 AND tenant_id=$2 AND media_kind='TENANT_LOGO'",
            )
            .bind(lid)
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        } else {
            None
        };
        let banner: Option<(String,)> = if let Some(bid) = hero_banner_asset_id {
            sqlx::query_as(
                "SELECT public_url FROM public_media_assets \
                 WHERE id=$1 AND tenant_id=$2 AND media_kind='STOREFRONT_BANNER'",
            )
            .bind(bid)
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        } else {
            None
        };

        type OutletRow = (
            Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<Decimal>,
            Option<Decimal>,
            bool,
            Option<JsonValue>,
            Option<String>,
            i32,
            Option<NaiveTime>,
            i32,
        );
        let outlet_rows: Vec<OutletRow> = sqlx::query_as(
            "SELECT id, name, city, district, address, latitude, longitude, is_open, \
                    operating_hours_json, whatsapp_number, daily_po_quota, po_cutoff_time, \
                    po_reservation_ttl_minutes \
             FROM outlets WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC",
        )
        .bind(tid)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        type PmRow = (
            Uuid,
            String,
            String,
            String,
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let pm_rows: Vec<PmRow> = sqlx::query_as(
            "SELECT pm.id, pm.code, pm.name, pm.channel_type::text, \
                    pm.requires_manual_verification, pm.account_number, pm.account_holder, \
                    m.public_url \
             FROM payment_methods pm \
             LEFT JOIN public_media_assets m ON m.id = pm.static_qris_asset_id AND m.tenant_id = pm.tenant_id \
             WHERE pm.tenant_id=$1 AND pm.is_active=TRUE AND pm.deleted_at IS NULL \
             ORDER BY pm.created_at ASC",
        )
        .bind(tid)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        type ZoneRow = (Uuid, Uuid, String, Option<Decimal>, Decimal);
        let zone_rows: Vec<ZoneRow> = sqlx::query_as(
            "SELECT id, outlet_id, name, max_distance_km, flat_fee \
             FROM delivery_zones WHERE tenant_id=$1 AND is_active=TRUE AND deleted_at IS NULL \
             ORDER BY flat_fee ASC",
        )
        .bind(tid)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        Ok(((logo.map(|l| l.0), banner.map(|b| b.0), outlet_rows, pm_rows, zone_rows), tx))
    })
    .await?;

    let dto = PublicStorefrontDto {
        slug: tslug.clone(),
        business_name: bname.clone(),
        timezone: tenant.timezone,
        white_label_enabled: tenant.white_label_enabled,
        tax_enabled: tenant.tax_enabled,
        tax_rate_pct: round_scale4(tenant.tax_rate_pct).to_string(),
        service_charge_pct: round_scale4(tenant.service_charge_pct).to_string(),
        logo_public_url: logo_url,
        hero_banner_public_url: banner_url,
        tagline: tenant.tagline,
        story_html: tenant.story_html,
        brand_primary_color: tenant.brand_primary_color,
        display_font_key: tenant.display_font_key,
        whatsapp_number: tenant.whatsapp_number,
        instagram_handle: tenant.instagram_handle,
        outlets: outlets
            .into_iter()
            .map(|o| {
                let availability_status = if o.7 {
                    "OPEN"
                } else if o.10 > 0 {
                    "PO_ONLY"
                } else {
                    "CLOSED"
                };
                PublicOutletDto {
                    outlet_id: o.0,
                    tenant_slug: tslug.clone(),
                    business_name: bname.clone(),
                    outlet_name: o.1,
                    city: o.2.unwrap_or_default(),
                    district: o.3,
                    address: o.4,
                    latitude: o.5.map(|v| v.to_string()),
                    longitude: o.6.map(|v| v.to_string()),
                    is_open: o.7,
                    availability_status: availability_status.to_owned(),
                    operating_hours_json: o.8,
                    whatsapp_number: o.9,
                    daily_po_quota: o.10,
                    po_cutoff_time: o.11,
                    po_reservation_ttl_minutes: o.12,
                }
            })
            .collect(),
        payment_methods: pms
            .into_iter()
            .map(|p| PublicPaymentMethodDto {
                id: p.0,
                code: p.1,
                name: p.2,
                channel_type: p.3,
                requires_manual_verification: p.4,
                account_number: p.5,
                account_holder: p.6,
                static_qris_public_url: p.7,
            })
            .collect(),
        delivery_zones: zones
            .into_iter()
            .map(|z| PublicDeliveryZoneDto {
                id: z.0,
                outlet_id: z.1,
                name: z.2,
                max_distance_km: z.3.map(|v| v.to_string()),
                flat_fee: round_scale4(z.4).to_string(),
            })
            .collect(),
    };

    Ok(Json(ApiEnvelope::ok(dto, "Profil storefront publik")))
}

/// `GET /api/v1/public/tenants/{slug}/products` — Sterile published catalog (zero HPP/COGS/recipes).
pub async fn list_public_products(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<PublicProductsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PublicProductDto>>>> {
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let tid = tenant.id;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let outlet_id = q.outlet_id;
    let pickup_date = q.pickup_date;
    let category_filter = q.category_id;
    let fulfillment = q
        .fulfillment
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| s == "READY" || s == "PO");
    let search = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let sort_key = q.sort.as_deref().map(|s| s.trim().to_ascii_lowercase());

    // Non-PII aggregate from orders/order_items using worker role (public role stays locked out of orders).
    let best_variant_ids: HashSet<Uuid> = with_worker_tx(&st.pg, Some(tid), move |mut tx| async move {
        let rows: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT oi.product_variant_id \
             FROM order_items oi \
             JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
             WHERE oi.tenant_id = $1 AND o.status = 'COMPLETED'::order_status \
               AND o.created_at >= NOW() - INTERVAL '30 days' \
             GROUP BY oi.product_variant_id \
             ORDER BY SUM(oi.qty) DESC \
             LIMIT 3",
        )
        .bind(tid)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok((rows.into_iter().map(|r| r.0).collect(), tx))
    })
    .await?;

    let (mut items, total) = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        let remaining_po_quota: Option<i32> = if let (Some(oid), Some(pd)) = (outlet_id, pickup_date) {
            let outlet_rule: Option<(i32, bool, Vec<i16>, bool)> = sqlx::query_as(
                "SELECT daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays \
                 FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(oid)
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if let Some((def_q, unlim, closed_wd, auto_hol)) = outlet_rule {
                let rule = crate::services::po_quota_service::OutletPoRule {
                    daily_po_quota: def_q,
                    po_quota_unlimited: unlim,
                    closed_weekdays: closed_wd,
                    auto_close_national_holidays: auto_hol,
                };
                let quota_row: Option<(i32, i32, i32, bool, bool)> = sqlx::query_as(
                    "SELECT quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
                     FROM po_daily_quotas WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3",
                )
                .bind(tid)
                .bind(oid)
                .bind(pd)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                let day = quota_row.map(|(lim, res, conf, closed, is_u)| {
                    crate::services::po_quota_service::QuotaDayRow {
                        quota_limit: lim,
                        quota_reserved: res,
                        quota_confirmed: conf,
                        is_closed: closed,
                        is_unlimited: is_u,
                    }
                });
                let hols = crate::services::po_quota_service::load_holidays_map_in_tx(&mut tx, tid, pd, pd).await?;
                let ev = crate::services::po_quota_service::evaluate_po_slot(pd, &rule, day, hols.get(&pd).map(|h| h.1), false);
                if ev.is_unlimited && !ev.is_closed { None } else { Some(ev.quota_remaining) }
            } else {
                None
            }
        } else {
            None
        };

        let only_ready = fulfillment.as_deref() == Some("READY");
        let only_po = fulfillment.as_deref() == Some("PO");

        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM products p \
             WHERE p.tenant_id=$1 AND p.is_published_storefront=TRUE AND p.deleted_at IS NULL \
               AND ($2::uuid IS NULL OR p.category_id=$2) \
               AND (NOT $3::boolean OR p.is_ready_stock_enabled=TRUE) \
               AND (NOT $4::boolean OR p.is_preorder_enabled=TRUE) \
               AND ($5::text IS NULL OR p.name ILIKE $5 ESCAPE '\\' OR COALESCE(p.description, '') ILIKE $5 ESCAPE '\\')",
        )
        .bind(tid)
        .bind(category_filter)
        .bind(only_ready)
        .bind(only_po)
        .bind(&search)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        type ProdRow = (
            Uuid,
            Option<Uuid>,
            Option<String>,
            String,
            String,
            Option<String>,
            Option<String>,
            bool,
            bool,
        );
        let prods: Vec<ProdRow> = sqlx::query_as(
            "SELECT p.id, p.category_id, c.name, p.name, p.slug, p.description, m.public_url, \
                    p.is_preorder_enabled, p.is_ready_stock_enabled \
             FROM products p \
             LEFT JOIN categories c ON c.id = p.category_id AND c.tenant_id = p.tenant_id AND c.deleted_at IS NULL \
             LEFT JOIN public_media_assets m ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id AND m.deleted_at IS NULL \
             WHERE p.tenant_id=$1 AND p.is_published_storefront=TRUE AND p.deleted_at IS NULL \
               AND ($2::uuid IS NULL OR p.category_id=$2) \
               AND (NOT $3::boolean OR p.is_ready_stock_enabled=TRUE) \
               AND (NOT $4::boolean OR p.is_preorder_enabled=TRUE) \
               AND ($5::text IS NULL OR p.name ILIKE $5 ESCAPE '\\' OR COALESCE(p.description, '') ILIKE $5 ESCAPE '\\') \
             ORDER BY p.created_at DESC LIMIT $6 OFFSET $7",
        )
        .bind(tid)
        .bind(category_filter)
        .bind(only_ready)
        .bind(only_po)
        .bind(&search)
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut out = Vec::with_capacity(prods.len());
        for p in prods {
            type VarRow = (Uuid, String, String, Decimal, i32, i32, i32, bool);
            let vars: Vec<VarRow> = sqlx::query_as(
                "SELECT id, name, sku_code, selling_price, po_quota_weight, prep_time_minutes, po_lead_time_hours, is_active \
                 FROM product_variants \
                 WHERE tenant_id=$1 AND product_id=$2 AND is_active=TRUE AND deleted_at IS NULL \
                 ORDER BY created_at ASC",
            )
            .bind(tid)
            .bind(p.0)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            type GrpRow = (Uuid, String, String, bool, i32, i32);
            let grps: Vec<GrpRow> = sqlx::query_as(
                "SELECT mg.id, mg.name, mg.selection_mode::text, mg.is_required, mg.min_select, mg.max_select \
                 FROM product_modifier_group_links l \
                 JOIN modifier_groups mg ON mg.id = l.modifier_group_id AND mg.tenant_id = l.tenant_id \
                 WHERE l.tenant_id=$1 AND l.product_id=$2 AND l.deleted_at IS NULL AND mg.deleted_at IS NULL \
                 ORDER BY l.sort_order ASC, mg.created_at ASC",
            )
            .bind(tid)
            .bind(p.0)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let mut mod_groups = Vec::with_capacity(grps.len());
            for g in grps {
                type ModRow = (Uuid, String, Decimal);
                let mods: Vec<ModRow> = sqlx::query_as(
                    "SELECT id, name, price_delta FROM product_modifiers \
                     WHERE tenant_id=$1 AND modifier_group_id=$2 AND deleted_at IS NULL \
                     ORDER BY created_at ASC",
                )
                .bind(tid)
                .bind(g.0)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
                mod_groups.push(PublicModifierGroupDto {
                    id: g.0,
                    name: g.1,
                    selection_mode: g.2,
                    is_required: g.3,
                    min_select: g.4,
                    max_select: g.5,
                    modifiers: mods
                        .into_iter()
                        .map(|m| PublicModifierDto {
                            id: m.0,
                            name: m.1,
                            price_delta: round_scale4(m.2).to_string(),
                        })
                        .collect(),
                });
            }

            let gallery_rows: Vec<(String,)> = sqlx::query_as(
                "SELECT m.public_url FROM product_images pi \
                 JOIN public_media_assets m ON m.id = pi.media_asset_id AND m.tenant_id = pi.tenant_id AND m.deleted_at IS NULL \
                 WHERE pi.tenant_id=$1 AND pi.product_id=$2 \
                 ORDER BY pi.is_primary DESC, pi.sort_order ASC, pi.created_at ASC",
            )
            .bind(tid)
            .bind(p.0)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let mut gallery_images: Vec<String> = gallery_rows.into_iter().map(|r| r.0).collect();
            if gallery_images.is_empty() {
                if let Some(ref primary) = p.6 {
                    gallery_images.push(primary.clone());
                }
            }

            let is_best_seller = vars.iter().any(|v| best_variant_ids.contains(&v.0));

            out.push(PublicProductDto {
                id: p.0,
                category_id: p.1,
                category_name: p.2,
                name: p.3,
                slug: p.4,
                description: p.5,
                image_public_url: p.6,
                gallery_images,
                is_preorder_enabled: p.7,
                is_ready_stock_enabled: p.8,
                is_best_seller,
                remaining_po_quota: if p.7 { remaining_po_quota } else { None },
                modifier_groups: mod_groups,
                variants: vars
                    .into_iter()
                    .map(|v| PublicVariantDto {
                        id: v.0,
                        name: v.1,
                        sku_code: v.2,
                        selling_price: round_scale4(v.3).to_string(),
                        po_quota_weight: v.4,
                        prep_time_minutes: v.5,
                        po_lead_time_hours: v.6,
                        available: v.7,
                    })
                    .collect(),
            });
        }

        Ok(((out, total.0), tx))
    })
    .await?;

    match sort_key.as_deref() {
        Some("price_asc") => items.sort_by(|a, b| {
            let pa = a.variants.iter().map(|v| parse_dec_cmp(&v.selling_price)).min().unwrap_or(Decimal::MAX);
            let pb = b.variants.iter().map(|v| parse_dec_cmp(&v.selling_price)).min().unwrap_or(Decimal::MAX);
            pa.cmp(&pb)
        }),
        Some("price_desc") => items.sort_by(|a, b| {
            let pa = a.variants.iter().map(|v| parse_dec_cmp(&v.selling_price)).min().unwrap_or(Decimal::ZERO);
            let pb = b.variants.iter().map(|v| parse_dec_cmp(&v.selling_price)).min().unwrap_or(Decimal::ZERO);
            pb.cmp(&pa)
        }),
        Some("prep_asc") => items.sort_by(|a, b| {
            let pa = a.variants.iter().map(|v| v.prep_time_minutes).min().unwrap_or(i32::MAX);
            let pb = b.variants.iter().map(|v| v.prep_time_minutes).min().unwrap_or(i32::MAX);
            pa.cmp(&pb)
        }),
        Some("name_asc") => items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        _ => {}
    }

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Katalog produk publik",
    )))
}
