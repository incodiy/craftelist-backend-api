use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::{with_customer_user_tx, with_public_tx};
use crate::error::{AppError, AppResult};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

const ALLOWED_SAVED_VIA: &[&str] = &["QR_SCAN", "LINK", "DIRECTORY", "MANUAL"];

#[derive(Debug, Deserialize)]
pub struct DirectoryQuery {
    pub lat: Option<String>,
    pub lng: Option<String>,
    pub city: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DirectoryOutletDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub tenant_slug: String,
    pub tenant_name: String,
    pub outlet_name: String,
    pub city: String,
    pub district: Option<String>,
    pub latitude: Option<String>,
    pub longitude: Option<String>,
    pub is_open: bool,
    pub qr_token: String,
    pub distance_km: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveCustomerTenantRequest {
    pub tenant_id: Uuid,
    pub preferred_outlet_id: Option<Uuid>,
    pub saved_via: Option<String>,
    pub notify_when_open: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CustomerSavedTenantDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub tenant_slug: String,
    pub business_name: String,
    pub preferred_outlet_id: Option<Uuid>,
    pub saved_via: String,
    pub notify_when_open: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CustomerOrderSummaryDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub order_no: String,
    pub outlet_id: Uuid,
    pub channel: String,
    pub order_type: String,
    pub fulfillment_type: String,
    pub status: String,
    pub pickup_date: Option<NaiveDate>,
    pub total_amount: String,
    pub paid_amount: String,
    pub created_at: DateTime<Utc>,
}

fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6371.0_f64;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

fn parse_opt_coord(raw: Option<&str>) -> Option<f64> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

/// Public opt-in directory (`directory_opt_in = true`) with city fallback when GPS is denied (`AC #6`).
pub async fn list_directory_outlets(
    st: &AppState,
    q: &DirectoryQuery,
) -> AppResult<(Vec<DirectoryOutletDto>, u32, u32, i64)> {
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let city = q
        .city
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let user_lat = parse_opt_coord(q.lat.as_deref());
    let user_lng = parse_opt_coord(q.lng.as_deref());

    type DirRow = (
        Uuid,
        Uuid,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<Decimal>,
        Option<Decimal>,
        bool,
        String,
    );
    let (rows, total) = with_public_tx(&st.pg, None, move |mut tx| async move {
        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM public_directory_outlets_view \
             WHERE is_open = TRUE \
               AND ($1::text IS NULL OR LOWER(city) = LOWER($1))",
        )
        .bind(&city)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let rows: Vec<DirRow> = sqlx::query_as(
            "SELECT id, tenant_id, tenant_slug, tenant_name, outlet_name, city, district, \
                    latitude, longitude, is_open, qr_token \
             FROM public_directory_outlets_view \
             WHERE is_open = TRUE \
               AND ($1::text IS NULL OR LOWER(city) = LOWER($1)) \
             ORDER BY city ASC, outlet_name ASC \
             LIMIT $2 OFFSET $3",
        )
        .bind(&city)
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        Ok(((rows, total.0), tx))
    })
    .await?;

    let mut items: Vec<(Option<f64>, DirectoryOutletDto)> = rows
        .into_iter()
        .map(|r| {
            let dist = match (user_lat, user_lng, r.7, r.8) {
                (Some(la1), Some(ln1), Some(la2), Some(ln2)) => {
                    let la2f = la2.to_string().parse::<f64>().ok();
                    let ln2f = ln2.to_string().parse::<f64>().ok();
                    match (la2f, ln2f) {
                        (Some(a), Some(b)) => Some(haversine_km(la1, ln1, a, b)),
                        _ => None,
                    }
                }
                _ => None,
            };
            (
                dist,
                DirectoryOutletDto {
                    id: r.0,
                    tenant_id: r.1,
                    tenant_slug: r.2,
                    tenant_name: r.3,
                    outlet_name: r.4,
                    city: r.5,
                    district: r.6,
                    latitude: r.7.map(|v| v.to_string()),
                    longitude: r.8.map(|v| v.to_string()),
                    is_open: r.9,
                    qr_token: r.10,
                    distance_km: dist.map(|d| format!("{d:.2}")),
                },
            )
        })
        .collect();

    if user_lat.is_some() && user_lng.is_some() {
        items.sort_by(|a, b| match (a.0, b.0) {
            (Some(da), Some(db)) => da.total_cmp(&db),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.1.outlet_name.cmp(&b.1.outlet_name),
        });
    }

    Ok((
        items.into_iter().map(|(_, dto)| dto).collect(),
        page,
        per_page,
        total,
    ))
}

pub async fn list_saved_tenants(
    st: &AppState,
    user_id: Uuid,
    q: &MasterPaginationQuery,
) -> AppResult<(Vec<CustomerSavedTenantDto>, u32, u32, i64)> {
    let (page, per_page, offset) = normalize_pagination(q);
    type SavedRow = (Uuid, Uuid, String, String, Option<Uuid>, String, bool);
    let (rows, total) = with_customer_user_tx(&st.pg, user_id, move |mut tx| async move {
        let total: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM customer_saved_tenants WHERE customer_user_id=$1")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

        let rows: Vec<SavedRow> = sqlx::query_as(
            "SELECT cst.id, cst.tenant_id, COALESCE(v.slug, ''), COALESCE(v.business_name, ''), \
                    cst.preferred_outlet_id, cst.saved_via::text, cst.notify_when_open \
             FROM customer_saved_tenants cst \
             LEFT JOIN public_tenant_storefront_view v ON v.id = cst.tenant_id \
             WHERE cst.customer_user_id=$1 \
             ORDER BY cst.created_at DESC \
             LIMIT $2 OFFSET $3",
        )
        .bind(user_id)
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok(((rows, total.0), tx))
    })
    .await?;

    let list = rows
        .into_iter()
        .map(|r| CustomerSavedTenantDto {
            id: r.0,
            tenant_id: r.1,
            tenant_slug: r.2,
            business_name: r.3,
            preferred_outlet_id: r.4,
            saved_via: r.5,
            notify_when_open: r.6,
        })
        .collect();
    Ok((list, page, per_page, total))
}

pub async fn save_customer_tenant(
    st: &AppState,
    user_id: Uuid,
    req: &SaveCustomerTenantRequest,
) -> AppResult<CustomerSavedTenantDto> {
    let saved_via = req
        .saved_via
        .as_deref()
        .unwrap_or("MANUAL")
        .trim()
        .to_ascii_uppercase();
    if !ALLOWED_SAVED_VIA.contains(&saved_via.as_str()) {
        return Err(AppError::validation(
            "saved_via",
            "saved_via wajib QR_SCAN, LINK, DIRECTORY, atau MANUAL",
        ));
    }
    let tenant_id = req.tenant_id;
    let pref_outlet = req.preferred_outlet_id;
    let notify = req.notify_when_open.unwrap_or(false);

    type SavedRow = (Uuid, Uuid, String, String, Option<Uuid>, String, bool);
    let r: SavedRow = with_customer_user_tx(&st.pg, user_id, move |mut tx| async move {
        let tenant_meta: Option<(String, String)> = sqlx::query_as(
            "SELECT slug, business_name FROM public_tenant_storefront_view WHERE id=$1",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((slug, bname)) = tenant_meta else {
            return Err(AppError::NotFound("Toko tidak ditemukan".to_owned()));
        };

        let row: (Uuid, Option<Uuid>, String, bool) = sqlx::query_as(
            "INSERT INTO customer_saved_tenants \
                (id, customer_user_id, tenant_id, preferred_outlet_id, saved_via, notify_when_open) \
             VALUES ($1,$2,$3,$4,$5::customer_saved_via,$6) \
             ON CONFLICT (customer_user_id, tenant_id) DO UPDATE SET \
                preferred_outlet_id = COALESCE(EXCLUDED.preferred_outlet_id, customer_saved_tenants.preferred_outlet_id), \
                notify_when_open = EXCLUDED.notify_when_open, \
                updated_at = NOW() \
             RETURNING id, preferred_outlet_id, saved_via::text, notify_when_open",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(tenant_id)
        .bind(pref_outlet)
        .bind(&saved_via)
        .bind(notify)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        Ok(((row.0, tenant_id, slug, bname, row.1, row.2, row.3), tx))
    })
    .await?;

    Ok(CustomerSavedTenantDto {
        id: r.0,
        tenant_id: r.1,
        tenant_slug: r.2,
        business_name: r.3,
        preferred_outlet_id: r.4,
        saved_via: r.5,
        notify_when_open: r.6,
    })
}

pub async fn list_customer_orders(
    st: &AppState,
    user_id: Uuid,
    q: &MasterPaginationQuery,
) -> AppResult<(Vec<CustomerOrderSummaryDto>, u32, u32, i64)> {
    let (page, per_page, offset) = normalize_pagination(q);
    type OrdRow = (
        Uuid,
        Uuid,
        String,
        Uuid,
        String,
        String,
        String,
        String,
        Option<NaiveDate>,
        Decimal,
        Decimal,
        DateTime<Utc>,
    );
    let (rows, total) = with_customer_user_tx(&st.pg, user_id, move |mut tx| async move {
        let total: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders")
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let rows: Vec<OrdRow> = sqlx::query_as(
            "SELECT id, tenant_id, order_no, outlet_id, channel::text, order_type::text, \
                    fulfillment_type::text, status::text, pickup_date, total_amount, \
                    paid_amount, created_at \
             FROM orders \
             ORDER BY created_at DESC \
             LIMIT $1 OFFSET $2",
        )
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok(((rows, total.0), tx))
    })
    .await?;

    let list = rows
        .into_iter()
        .map(|r| CustomerOrderSummaryDto {
            id: r.0,
            tenant_id: r.1,
            order_no: r.2,
            outlet_id: r.3,
            channel: r.4,
            order_type: r.5,
            fulfillment_type: r.6,
            status: r.7,
            pickup_date: r.8,
            total_amount: round_scale4(r.9).to_string(),
            paid_amount: round_scale4(r.10).to_string(),
            created_at: r.11,
        })
        .collect();
    Ok((list, page, per_page, total))
}
