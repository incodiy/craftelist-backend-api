use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{OrderDto, UpdateOrderDeliveryRequest};
use crate::services::master_validation::{validate_enum, validate_opt_text_len, DELIVERY_STATUSES};
use crate::services::order_service::{can_view_order_cost, load_order_detail_in_tx};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

pub struct ResolvedDelivery {
    pub fee: Decimal,
    pub courier_id: Option<Uuid>,
    pub driver_name: Option<String>,
    pub driver_phone: Option<String>,
    pub tracking_ref: Option<String>,
    pub status: &'static str,
}

pub struct DeliveryResolveInput<'a> {
    pub outlet_id: Uuid,
    pub fulfillment: &'a str,
    pub zone_id: Option<Uuid>,
    pub courier_id: Option<Uuid>,
    pub driver_name: Option<&'a str>,
    pub driver_phone: Option<&'a str>,
    pub tracking_ref: Option<&'a str>,
}

/// Validates optional `courier_id` scoped to tenant + outlet and resolves authoritative delivery fee:
/// zone flat_fee takes precedence; courier default_fee is used when no delivery zone is chosen.
pub async fn resolve_delivery_with_courier_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    input: DeliveryResolveInput<'_>,
) -> AppResult<ResolvedDelivery> {
    let DeliveryResolveInput {
        outlet_id,
        fulfillment,
        zone_id,
        courier_id,
        driver_name,
        driver_phone,
        tracking_ref,
    } = input;
    if fulfillment != "DELIVERY" {
        return Ok(ResolvedDelivery {
            fee: Decimal::ZERO,
            courier_id: None,
            driver_name: None,
            driver_phone: None,
            tracking_ref: None,
            status: "NOT_REQUIRED",
        });
    }

    let mut fee: Option<Decimal> = None;
    if let Some(zid) = zone_id {
        let zrow: Option<(Decimal,)> = sqlx::query_as(
            "SELECT flat_fee FROM delivery_zones \
             WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND is_active=TRUE AND deleted_at IS NULL",
        )
        .bind(zid)
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((zf,)) = zrow else {
            return Err(AppError::NotFound(
                "Zona pengiriman tidak ditemukan pada outlet ini".to_owned(),
            ));
        };
        fee = Some(round_scale4(zf));
    }

    let mut dname = clean_opt(driver_name, 120)?;
    let mut dphone = clean_opt(driver_phone, 40)?;
    let tref = clean_opt(tracking_ref, 120)?;

    if let Some(cid) = courier_id {
        let crow: Option<(Decimal, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT default_fee, contact_name, contact_phone FROM couriers \
             WHERE id=$1 AND tenant_id=$2 AND (outlet_id IS NULL OR outlet_id=$3) \
               AND is_active=TRUE AND deleted_at IS NULL",
        )
        .bind(cid)
        .bind(tenant_id)
        .bind(outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((cfee, cname, cphone)) = crow else {
            return Err(AppError::NotFound(
                "Kurir tidak ditemukan atau tidak aktif pada outlet ini".to_owned(),
            ));
        };
        if fee.is_none() {
            fee = Some(round_scale4(cfee));
        }
        if dname.is_none() {
            dname = cname;
        }
        if dphone.is_none() {
            dphone = cphone;
        }
    }

    Ok(ResolvedDelivery {
        fee: fee.unwrap_or(Decimal::ZERO),
        courier_id,
        driver_name: dname,
        driver_phone: dphone,
        tracking_ref: tref,
        status: "PENDING_DISPATCH",
    })
}

fn clean_opt(raw: Option<&str>, max_len: usize) -> AppResult<Option<String>> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let cleaned = ammonia::clean(trimmed);
    validate_opt_text_len("delivery_field", Some(cleaned), max_len)
}

pub fn validate_po_schedule(
    production_start_date: Option<NaiveDate>,
    serving_at: Option<DateTime<Utc>>,
    pickup_date: Option<NaiveDate>,
) -> AppResult<()> {
    let serving_date = serving_at.map(|dt| dt.date_naive()).or(pickup_date);
    if let (Some(start), Some(end)) = (production_start_date, serving_date) {
        if start > end {
            return Err(AppError::validation(
                "production_start_date",
                "Tanggal mulai produksi tidak boleh melewati tanggal saji / ambil",
            ));
        }
    }
    Ok(())
}

pub fn validate_delivery_transition(cur: &str, target: &str) -> AppResult<()> {
    if cur == target {
        return Ok(());
    }
    let allowed = matches!(
        (cur, target),
        ("NOT_REQUIRED", "PENDING_DISPATCH")
            | ("PENDING_DISPATCH", "OUT_FOR_DELIVERY")
            | ("PENDING_DISPATCH", "DELIVERED")
            | ("OUT_FOR_DELIVERY", "DELIVERED")
    );
    if !allowed {
        return Err(AppError::Conflict(format!(
            "Transisi status pengiriman tidak valid: {cur} -> {target}"
        )));
    }
    Ok(())
}

/// `PATCH /api/v1/orders/{order_id}/delivery` — Updates courier assignment, driver/tracking ref,
/// delivery status, and PO schedule dates with anti-silent-reset semantics.
pub async fn update_order_delivery(
    State(st): State<AppState>,
    t: TenantContext,
    Path(order_id): Path<Uuid>,
    Json(req): Json<UpdateOrderDeliveryRequest>,
) -> AppResult<Json<ApiEnvelope<OrderDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let next_status = match req.delivery_status.as_deref() {
        Some(s) => Some(validate_enum("delivery_status", s, DELIVERY_STATUSES)?),
        None => None,
    };
    let dname = clean_opt(req.delivery_driver_name.as_deref(), 120)?;
    let dphone = clean_opt(req.delivery_driver_phone.as_deref(), 40)?;
    let tref = clean_opt(req.delivery_tracking_ref.as_deref(), 120)?;

    let mut dto = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            type CurRow = (Uuid, String, Option<NaiveDate>, Option<DateTime<Utc>>, Option<NaiveDate>);
            let cur: Option<CurRow> = sqlx::query_as(
                "SELECT outlet_id, delivery_status::text, production_start_date, serving_at, pickup_date \
                 FROM orders WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, cur_status, cur_start, cur_serving, cur_pickup)) = cur else {
                return Err(AppError::NotFound("Pesanan tidak ditemukan".to_owned()));
            };

            if let Some(cid) = req.courier_id {
                let exists: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM couriers WHERE id=$1 AND tenant_id=$2 \
                     AND (outlet_id IS NULL OR outlet_id=$3) AND deleted_at IS NULL",
                )
                .bind(cid)
                .bind(t.tenant_id)
                .bind(outlet_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if exists.is_none() {
                    return Err(AppError::NotFound(
                        "Kurir tidak ditemukan pada outlet pesanan ini".to_owned(),
                    ));
                }
            }

            if let Some(ref target) = next_status {
                validate_delivery_transition(&cur_status, target)?;
            }

            let next_start = if req.clear_production_start_date.unwrap_or(false) {
                None
            } else {
                req.production_start_date.or(cur_start)
            };
            let next_serving = req.serving_at.or(cur_serving);
            validate_po_schedule(next_start, next_serving, cur_pickup)?;

            sqlx::query(
                "UPDATE orders SET \
                   courier_id = CASE WHEN $3 THEN NULL ELSE COALESCE($4, courier_id) END, \
                   delivery_driver_name = COALESCE($5, delivery_driver_name), \
                   delivery_driver_phone = COALESCE($6, delivery_driver_phone), \
                   delivery_tracking_ref = COALESCE($7, delivery_tracking_ref), \
                   delivery_status = COALESCE($8::delivery_status_enum, delivery_status), \
                   production_start_date = CASE WHEN $9 THEN NULL ELSE COALESCE($10, production_start_date) END, \
                   serving_at = COALESCE($11, serving_at), \
                   updated_at = NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(t.tenant_id)
            .bind(req.clear_courier.unwrap_or(false))
            .bind(req.courier_id)
            .bind(&dname)
            .bind(&dphone)
            .bind(&tref)
            .bind(&next_status)
            .bind(req.clear_production_start_date.unwrap_or(false))
            .bind(req.production_start_date)
            .bind(req.serving_at)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let detail = load_order_detail_in_tx(&mut tx, t.tenant_id, order_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;

    if !include_cost {
        dto.total_direct_cogs_snapshot = None;
    }
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Informasi jadwal & pengiriman diperbarui",
    )))
}
