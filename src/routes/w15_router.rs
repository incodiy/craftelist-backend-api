use axum::routing::{get, patch, post};
use axum::Router;

use crate::routes::{
    capex_routes, cockpit_routes, device_token_routes, master_courier_routes, notification_routes,
    opname_routes, payable_routes, po_quota_ops_routes, po_quota_routes, promotion_routes,
    public_order_routes, rbac_settings_routes, shift_routes, tenant_customer_routes, transfer_routes,
};
use crate::services::{catalog_availability_service, order_delivery_service, order_query_service};
use crate::AppState;

/// Wave 1.5 (*Should Have*) sub-router (`Phase 6`, Tasks `6a` & `6b`).
/// Kept separate from `src/lib.rs` to stay strictly under the 500-line file cap (Invariant #13)
/// while preserving full `/api/v1/...` paths for `verify_gate.py` `G7B` route auditing.
pub fn build_w15_router() -> Router<AppState> {
    Router::new()
        // Task 6a: PRD-F-17 Opnames & Waste, PRD-F-20 Transfers, PRD-F-31 Payables
        .route(
            "/api/v1/inventory/opnames",
            get(opname_routes::list_opnames).post(opname_routes::create_opname),
        )
        .route(
            "/api/v1/inventory/opnames/{opname_id}/post",
            post(opname_routes::post_opname),
        )
        .route(
            "/api/v1/inventory/waste-analytics",
            get(opname_routes::get_waste_analytics),
        )
        .route(
            "/api/v1/inventory/transfers",
            get(transfer_routes::list_transfers).post(transfer_routes::create_transfer),
        )
        .route(
            "/api/v1/inventory/transfers/{transfer_id}/ship",
            post(transfer_routes::ship_transfer),
        )
        .route(
            "/api/v1/inventory/transfers/{transfer_id}/receive",
            post(transfer_routes::receive_transfer),
        )
        .route(
            "/api/v1/purchases/payables",
            get(payable_routes::list_payables),
        )
        .route(
            "/api/v1/purchases/{purchase_id}/payments",
            get(payable_routes::list_purchase_payments)
                .post(payable_routes::record_purchase_payment),
        )
        // Task 6b: PRD-F-18 CapEx & ROI, PRD-F-21 Owner Cockpit, PRD-F-22 Promotions
        .route(
            "/api/v1/finance/capex",
            get(capex_routes::list_capex_assets).post(capex_routes::create_capex_asset),
        )
        .route(
            "/api/v1/finance/capex/{capex_id}",
            patch(capex_routes::update_capex_asset).delete(capex_routes::delete_capex_asset),
        )
        .route(
            "/api/v1/finance/owner-cockpit",
            get(cockpit_routes::get_owner_cockpit),
        )
        .route(
            "/api/v1/finance/owner-cockpit/drilldown",
            get(cockpit_routes::get_owner_cockpit_drilldown),
        )
        .route(
            "/api/v1/workspace/operational-pulse",
            get(cockpit_routes::get_operational_pulse),
        )
        .route(
            "/api/v1/promotions",
            get(promotion_routes::list_promotions).post(promotion_routes::create_promotion),
        )
        .route(
            "/api/v1/promotions/summary",
            get(promotion_routes::get_promotion_summary),
        )
        .route(
            "/api/v1/promotions/check-code",
            get(promotion_routes::check_promo_code),
        )
        .route(
            "/api/v1/promotions/reconcile",
            post(promotion_routes::reconcile_promotions),
        )
        .route(
            "/api/v1/promotions/preview-margin",
            post(promotion_routes::preview_promotion_margin),
        )
        .route(
            "/api/v1/promotions/{promotion_id}",
            get(promotion_routes::get_promotion)
                .patch(promotion_routes::update_promotion)
                .delete(promotion_routes::delete_promotion),
        )
        .route(
            "/api/v1/promotions/{promotion_id}/redemptions",
            get(promotion_routes::list_promotion_redemptions),
        )
        .route(
            "/api/v1/public/tenants/{slug}/promotions",
            get(promotion_routes::list_public_promotions),
        )
        .route(
            "/api/v1/settings/rbac",
            get(rbac_settings_routes::get_rbac_matrix).put(rbac_settings_routes::update_rbac_matrix),
        )
        .route(
            "/api/v1/settings/rbac/me",
            get(rbac_settings_routes::get_my_rbac_permissions),
        )
        // Task 6c: PRD-F-15 Multi-Channel Notifications & PRD-F-16 Digital Receipt / PO Status
        .route(
            "/api/v1/auth/me/device-tokens",
            post(device_token_routes::register_device_token),
        )
        .route(
            "/api/v1/auth/me/device-tokens/{token_id}",
            axum::routing::delete(device_token_routes::delete_device_token),
        )
        .route(
            "/api/v1/notifications/logs",
            get(notification_routes::list_notification_logs),
        )
        .route(
            "/api/v1/orders/{order_id}/notifications/send",
            post(notification_routes::send_order_notification),
        )
        // POS Audit & Live Queue Board (PRD-F-08, PRD-F-09, PRD-F-10)
        .route(
            "/api/v1/shifts/{shift_id}/summary",
            get(shift_routes::get_shift_summary),
        )
        .route(
            "/api/v1/public/tenants/{slug}/queue",
            get(public_order_routes::get_public_queue),
        )
        // Dynamic Master #11: Couriers & Order PO Schedule / Delivery Tracking (PRD-F-08, PRD-F-25)
        .route(
            "/api/v1/masters/couriers",
            get(master_courier_routes::list_couriers).post(master_courier_routes::create_courier),
        )
        .route(
            "/api/v1/masters/couriers/{courier_id}",
            patch(master_courier_routes::update_courier)
                .delete(master_courier_routes::delete_courier),
        )
        .route(
            "/api/v1/orders/{order_id}/delivery",
            patch(order_delivery_service::update_order_delivery),
        )
        .route(
            "/api/v1/products/check-availability",
            post(catalog_availability_service::check_variants_availability),
        )
        .route(
            "/api/v1/customers",
            get(tenant_customer_routes::list_tenant_customers),
        )
        .route(
            "/api/v1/orders/summary",
            get(order_query_service::get_orders_summary),
        )
        .route(
            "/api/v1/po-quotas/bulk",
            post(po_quota_routes::bulk_upsert_po_quotas),
        )
        .route(
            "/api/v1/po-quotas/calendar",
            get(po_quota_ops_routes::get_po_quota_calendar),
        )
        .route(
            "/api/v1/po-quotas/orders",
            get(po_quota_ops_routes::list_po_quota_orders),
        )
        .route(
            "/api/v1/po-quotas/reconcile",
            post(po_quota_ops_routes::reconcile_po_quotas),
        )
        .route(
            "/api/v1/po-quotas/holidays/status",
            get(po_quota_ops_routes::get_holidays_year_status),
        )
        .route(
            "/api/v1/po-quotas/holidays/sync",
            post(po_quota_ops_routes::sync_holidays_from_env_feed),
        )
        .route(
            "/api/v1/po-quotas/holidays/import",
            post(po_quota_ops_routes::import_tenant_holidays),
        )
        .route(
            "/api/v1/po-quotas/{quota_id}",
            patch(po_quota_routes::update_po_quota).delete(po_quota_routes::delete_po_quota),
        )
}
