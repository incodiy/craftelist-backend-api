use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ListCustomersQuery {
    pub q: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

/// Safe public-safe projection for POS customer lookup (excludes `tax_id_npwp_encrypted`).
#[derive(Debug, Serialize, ToSchema)]
pub struct TenantCustomerRefDto {
    pub id: Uuid,
    pub display_name: String,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub total_orders_count: i32,
    pub is_b2b: bool,
}

pub async fn list_tenant_customers(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<ListCustomersQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<TenantCustomerRefDto>>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER])?;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page.or(Some(20)),
    });
    let like_q = q
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.replace('%', "\\%").replace('_', "\\_")));
    let tid = t.tenant_id;

    let (rows, total) = with_tenant_tx(&st.pg, tid, t.user.user_id, move |mut tx| async move {
        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM tenant_customers \
             WHERE tenant_id=$1 AND deleted_at IS NULL \
               AND ($2::text IS NULL OR display_name ILIKE $2 ESCAPE '\\' \
                    OR COALESCE(phone, '') ILIKE $2 ESCAPE '\\' \
                    OR COALESCE(email, '') ILIKE $2 ESCAPE '\\')",
        )
        .bind(tid)
        .bind(&like_q)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        type Row = (Uuid, String, Option<String>, Option<String>, i32, bool);
        let list: Vec<Row> = sqlx::query_as(
            "SELECT id, display_name, phone, email, total_orders_count, is_b2b \
             FROM tenant_customers \
             WHERE tenant_id=$1 AND deleted_at IS NULL \
               AND ($2::text IS NULL OR display_name ILIKE $2 ESCAPE '\\' \
                    OR COALESCE(phone, '') ILIKE $2 ESCAPE '\\' \
                    OR COALESCE(email, '') ILIKE $2 ESCAPE '\\') \
             ORDER BY total_orders_count DESC, display_name ASC \
             LIMIT $3 OFFSET $4",
        )
        .bind(tid)
        .bind(&like_q)
        .bind(i64::from(per_page))
        .bind(i64::from(offset))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok(((list, total.0), tx))
    })
    .await?;

    let dtos = rows
        .into_iter()
        .map(|r| TenantCustomerRefDto {
            id: r.0,
            display_name: r.1,
            phone: r.2,
            email: r.3,
            total_orders_count: r.4,
            is_b2b: r.5,
        })
        .collect();
    Ok(Json(ApiEnvelope::ok_paginated(
        dtos,
        page_meta(page, per_page, total),
        "Daftar pelanggan tenant",
    )))
}
