use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;

use crate::error::AppResult;
use crate::middleware::auth::AuthUser;
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::customer_hybrid_service::{
    list_customer_orders, list_directory_outlets, list_saved_tenants, save_customer_tenant,
    CustomerOrderSummaryDto, CustomerSavedTenantDto, DirectoryOutletDto, DirectoryQuery,
    SaveCustomerTenantRequest,
};
use crate::services::master_service::MasterPaginationQuery;
use crate::AppState;

/// `GET /api/v1/public/directory/outlets` — Opt-in Ruang B directory with city fallback (`AC #6`).
pub async fn get_public_directory_outlets(
    State(st): State<AppState>,
    Query(q): Query<DirectoryQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<DirectoryOutletDto>>>> {
    let (items, page, per_page, total) = list_directory_outlets(&st, &q).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Daftar direktori outlet opt-in",
    )))
}

/// `GET /api/v1/customer/saved-tenants` — Customer's saved bakeries (`craftelist_role_customer`).
pub async fn get_customer_saved_tenants(
    State(st): State<AppState>,
    user: AuthUser,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CustomerSavedTenantDto>>>> {
    let (items, page, per_page, total) = list_saved_tenants(&st, user.user_id, &q).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Daftar Toko Saya",
    )))
}

/// `POST /api/v1/customer/saved-tenants` — Save/follow a bakery via QR, link, or Directory.
pub async fn post_customer_saved_tenant(
    State(st): State<AppState>,
    user: AuthUser,
    Json(req): Json<SaveCustomerTenantRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<CustomerSavedTenantDto>>)> {
    let dto = save_customer_tenant(&st, user.user_id, &req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Toko ditambahkan ke Toko Saya")),
    ))
}

/// `GET /api/v1/customer/orders` — Cross-tenant customer order history via RLS.
pub async fn get_customer_orders(
    State(st): State<AppState>,
    user: AuthUser,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<CustomerOrderSummaryDto>>>> {
    let (items, page, per_page, total) = list_customer_orders(&st, user.user_id, &q).await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(page, per_page, total),
        "Riwayat pesanan pelanggan",
    )))
}
