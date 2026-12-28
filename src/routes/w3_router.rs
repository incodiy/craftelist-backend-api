use axum::routing::get;
use axum::Router;

use crate::routes::{customer_hybrid_routes, public_po_slots_route};
use crate::AppState;

/// Wave 3 (*Customer Hybrid App*) sub-router (`Phase 8`, Task `8a-api`).
pub fn build_w3_router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/public/directory/outlets",
            get(customer_hybrid_routes::get_public_directory_outlets),
        )
        .route(
            "/api/v1/public/tenants/{slug}/po-slots",
            get(public_po_slots_route::get_public_po_slots),
        )
        .route(
            "/api/v1/customer/saved-tenants",
            get(customer_hybrid_routes::get_customer_saved_tenants)
                .post(customer_hybrid_routes::post_customer_saved_tenant),
        )
        .route(
            "/api/v1/customer/orders",
            get(customer_hybrid_routes::get_customer_orders),
        )
}
