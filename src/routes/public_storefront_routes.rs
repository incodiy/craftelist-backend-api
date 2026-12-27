use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::NaiveTime;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_public_tx;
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

    let (logo_url, outlets, pms, zones) = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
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

        type OutletRow = (
            Uuid,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<Decimal>,
            Option<Decimal>,
            bool,
            i32,
            Option<NaiveTime>,
            i32,
        );
        let outlet_rows: Vec<OutletRow> = sqlx::query_as(
            "SELECT id, name, city, district, address, latitude, longitude, is_open, \
                    daily_po_quota, po_cutoff_time, po_reservation_ttl_minutes \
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

        Ok(((logo.map(|l| l.0), outlet_rows, pm_rows, zone_rows), tx))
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
        outlets: outlets
            .into_iter()
            .map(|o| PublicOutletDto {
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
                daily_po_quota: o.8,
                po_cutoff_time: o.9,
                po_reservation_ttl_minutes: o.10,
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

    let (items, total) = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        let remaining_po_quota: Option<i32> = if let (Some(oid), Some(pd)) = (outlet_id, pickup_date) {
            let quota_row: Option<(i32, i32, i32)> = sqlx::query_as(
                "SELECT quota_limit, quota_reserved, quota_confirmed \
                 FROM po_daily_quotas WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3",
            )
            .bind(tid)
            .bind(oid)
            .bind(pd)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if let Some((lim, res, conf)) = quota_row {
                Some((lim - res - conf).max(0))
            } else {
                let def: Option<(i32,)> = sqlx::query_as(
                    "SELECT daily_po_quota FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(oid)
                .bind(tid)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                def.map(|d| d.0.max(0))
            }
        } else {
            None
        };

        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM products \
             WHERE tenant_id=$1 AND is_published_storefront=TRUE AND deleted_at IS NULL",
        )
        .bind(tid)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        type ProdRow = (Uuid, String, String, Option<String>, Option<String>, bool, bool);
        let prods: Vec<ProdRow> = sqlx::query_as(
            "SELECT p.id, p.name, p.slug, p.description, m.public_url, \
                    p.is_preorder_enabled, p.is_ready_stock_enabled \
             FROM products p \
             LEFT JOIN public_media_assets m ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id \
             WHERE p.tenant_id=$1 AND p.is_published_storefront=TRUE AND p.deleted_at IS NULL \
             ORDER BY p.created_at DESC LIMIT $2 OFFSET $3",
        )
        .bind(tid)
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
                 JOIN public_media_assets m ON m.id = pi.media_asset_id AND m.tenant_id = pi.tenant_id \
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
                if let Some(ref primary) = p.4 {
                    gallery_images.push(primary.clone());
                }
            }

            out.push(PublicProductDto {
                id: p.0,
                name: p.1,
                slug: p.2,
                description: p.3,
                image_public_url: p.4,
                gallery_images,
                is_preorder_enabled: p.5,
                is_ready_stock_enabled: p.6,
                remaining_po_quota: if p.5 { remaining_po_quota } else { None },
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

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Katalog produk publik",
    )))
}
