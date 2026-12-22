use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::error::AppResult;

pub struct OutletSeed<'a> {
    pub code: &'a str,
    pub name: &'a str,
    pub address: &'a str,
    pub city: &'a str,
    pub district: &'a str,
    pub lat: &'a str,
    pub lng: &'a str,
    pub quota: i32,
    pub qr_token: &'a str,
}

pub async fn ensure_outlet(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    spec: OutletSeed<'_>,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM outlets WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(spec.code)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id,)) = existing {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    let lat = spec.lat.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    let lng = spec.lng.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    sqlx::query(
        "INSERT INTO outlets \
         (id, tenant_id, code, name, address, city, district, latitude, longitude, \
          is_open, directory_opt_in, daily_po_quota, qr_token) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, TRUE, FALSE, $10, $11)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(spec.code)
    .bind(spec.name)
    .bind(spec.address)
    .bind(spec.city)
    .bind(spec.district)
    .bind(lat)
    .bind(lng)
    .bind(spec.quota)
    .bind(spec.qr_token)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

pub async fn ensure_location(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    warehouse_id: Uuid,
    code: &str,
    name: &str,
    temp_zone: &str,
) -> AppResult<Uuid> {
    sqlx::query(
        "INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (tenant_id, warehouse_id, code) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(warehouse_id)
    .bind(code)
    .bind(name)
    .bind(temp_zone)
    .execute(&mut **tx)
    .await?;
    let (id,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM storage_locations \
         WHERE tenant_id = $1 AND warehouse_id = $2 AND code = $3 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(warehouse_id)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

pub async fn ensure_category(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &str,
    name: &str,
    sort_order: i32,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM categories \
         WHERE tenant_id = $1 AND category_scope = $2::category_scope \
           AND name = $3 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(scope)
    .bind(name)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id,)) = existing {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO categories (id, tenant_id, category_scope, name, sort_order) \
         VALUES ($1, $2, $3::category_scope, $4, $5)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(scope)
    .bind(name)
    .bind(sort_order)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}
