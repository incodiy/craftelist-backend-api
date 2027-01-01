pub mod config;
pub mod db;
#[path = "api_error.rs"]
pub mod error;
pub mod middleware;
pub mod response;
pub mod routes;
pub mod security;
pub mod services;
pub mod storage;
pub mod worker;

use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::error::AppResult;
use crate::middleware::cors::build_cors_layer;
use crate::routes::{
    admin_routes, auth, billing_routes, catalog_links_routes, catalog_ops_routes, catalog_routes,
    catalog_variant_routes, entitlement_routes, export_routes, finance_gl_routes, finance_routes, gateway_recon_routes, health, hr_full_routes, hr_kiosk_routes, hr_mutation_routes, hr_routes, import_routes,
    inventory_item_routes, inventory_lot_detail, inventory_lot_routes, master_extra_routes,
    master_misc_routes, master_payment_routes, master_routes, media, media_ingest_routes,
    media_library_routes,
    media_version_routes, member_routes, modifier_routes, openapi, order_payment_routes,
    order_routes, order_void_routes, payment_gateway_routes, po_quota_routes, privacy_routes,
    product_image_routes, product_studio_routes, production_routes,
    production_shortage_routes, public_order_routes, public_storefront_routes,
    purchase_detail_routes, purchase_routes, recipe_ops_routes, recipe_routes, report_export_routes, report_hub_routes, shift_routes,
    tenant_routes, w15_router, w2_router, w3_router, webhook_routes,
};
use crate::storage::s3::S3Signer;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub pg: PgPool,
    pub redis: ConnectionManager,
    pub s3: S3Signer,
}

pub fn build_router(state: AppState) -> AppResult<Router> {
    let cors = build_cors_layer(&state.config.cors_allowed_origins)?;

    let router = Router::new()
        // Health & OpenAPI
        .route("/health/live", get(health::live))
        .route("/health/ready", get(health::ready))
        .route("/api/v1/openapi.json", get(openapi::openapi_json))
        // Auth & UU PDP privacy
        .route("/api/v1/auth/register", post(auth::register))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/refresh", post(auth::refresh))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route("/api/v1/auth/me/export", post(privacy_routes::request_export))
        .route("/api/v1/auth/me/delete-request", post(privacy_routes::request_delete))
        .route("/api/v1/auth/me/privacy-requests", get(privacy_routes::list_privacy_requests))
        .route("/api/v1/auth/me/privacy-requests/{request_id}", delete(privacy_routes::cancel_privacy_request))
        .route("/api/v1/auth/me/privacy-requests/{request_id}/download", get(privacy_routes::download_privacy_export))
        .route("/api/v1/auth/me/privacy-consents", get(privacy_routes::list_privacy_consents))
        // Media & Private Assets
        .route(
            "/api/v1/media",
            get(media_library_routes::list_public_media),
        )
        .route(
            "/api/v1/media/check-duplicate",
            get(media_library_routes::check_duplicate_media),
        )
        .route(
            "/api/v1/media/{asset_id}",
            patch(media_library_routes::update_public_media)
                .delete(media_library_routes::delete_public_media),
        )
        .route(
            "/api/v1/media/{asset_id}/usage",
            get(media_library_routes::get_public_media_usage),
        )
        .route(
            "/api/v1/media/{asset_id}/restore",
            post(media_library_routes::restore_public_media),
        )
        .route(
            "/api/v1/media/upload-url",
            post(media::public_media_upload_url),
        )
        .route(
            "/api/v1/assets/upload-url",
            post(media::private_asset_upload_url),
        )
        .route(
            "/api/v1/assets/{asset_id}/signed-url",
            get(media::private_asset_signed_url),
        )
        // PRD-F-01: Tenant Profile & Multi-Outlet GPS
        .route(
            "/api/v1/tenant/profile",
            get(tenant_routes::get_profile).patch(tenant_routes::update_profile),
        )
        .route(
            "/api/v1/outlets",
            get(tenant_routes::list_outlets).post(tenant_routes::create_outlet),
        )
        .route(
            "/api/v1/outlets/suggest-code",
            get(tenant_routes::suggest_outlet_code),
        )
        .route(
            "/api/v1/outlets/{outlet_id}",
            get(tenant_routes::get_outlet_detail)
                .patch(tenant_routes::update_outlet)
                .delete(tenant_routes::delete_outlet),
        )
        .route(
            "/api/v1/outlets/{outlet_id}/status",
            patch(tenant_routes::update_outlet_status),
        )
        .route(
            "/api/v1/outlets/{outlet_id}/rotate-qr",
            post(tenant_routes::rotate_outlet_qr),
        )
        // PRD-F-02: Tenant Members & Outlet Assignments
        .route(
            "/api/v1/tenant/members",
            get(member_routes::list_members).post(member_routes::create_member),
        )
        .route(
            "/api/v1/tenant/members/{membership_id}",
            get(member_routes::get_member)
                .patch(member_routes::update_member)
                .delete(member_routes::delete_member),
        )
        .route(
            "/api/v1/tenant/members/{membership_id}/outlets",
            put(member_routes::assign_member_outlets),
        )
        // PRD-F-04: 10 Explicit Dynamic Masters CRUD
        .route(
            "/api/v1/masters/warehouses",
            get(master_routes::list_warehouses).post(master_routes::create_warehouse),
        )
        .route(
            "/api/v1/masters/warehouses/{id}",
            patch(master_routes::update_warehouse).delete(master_routes::delete_warehouse),
        )
        .route(
            "/api/v1/masters/storage-locations",
            get(master_routes::list_storage_locations).post(master_routes::create_storage_location),
        )
        .route(
            "/api/v1/masters/storage-locations/{id}",
            patch(master_routes::update_storage_location)
                .delete(master_routes::delete_storage_location),
        )
        .route(
            "/api/v1/masters/categories",
            get(master_routes::list_categories).post(master_routes::create_category),
        )
        .route(
            "/api/v1/masters/categories/{id}",
            patch(master_routes::update_category).delete(master_routes::delete_category),
        )
        .route(
            "/api/v1/masters/units",
            get(master_routes::list_units).post(master_routes::create_unit),
        )
        .route(
            "/api/v1/masters/units/{id}",
            patch(master_routes::update_unit).delete(master_routes::delete_unit),
        )
        .route(
            "/api/v1/masters/unit-conversions",
            get(master_misc_routes::list_unit_conversions)
                .post(master_misc_routes::create_unit_conversion),
        )
        .route(
            "/api/v1/masters/unit-conversions/{id}",
            patch(master_misc_routes::update_unit_conversion)
                .delete(master_misc_routes::delete_unit_conversion),
        )
        .route(
            "/api/v1/masters/suppliers",
            get(master_extra_routes::list_suppliers).post(master_extra_routes::create_supplier),
        )
        .route(
            "/api/v1/masters/suppliers/{id}",
            get(master_extra_routes::get_supplier)
                .patch(master_extra_routes::update_supplier)
                .delete(master_extra_routes::delete_supplier),
        )
        .route(
            "/api/v1/masters/waste-reasons",
            get(master_extra_routes::list_waste_reasons)
                .post(master_extra_routes::create_waste_reason),
        )
        .route(
            "/api/v1/masters/waste-reasons/{id}",
            patch(master_extra_routes::update_waste_reason)
                .delete(master_extra_routes::delete_waste_reason),
        )
        .route(
            "/api/v1/masters/payment-methods",
            get(master_payment_routes::list_payment_methods)
                .post(master_payment_routes::create_payment_method),
        )
        .route(
            "/api/v1/masters/payment-methods/{id}",
            get(master_payment_routes::get_payment_method)
                .patch(master_payment_routes::update_payment_method)
                .delete(master_payment_routes::delete_payment_method),
        )
        .route(
            "/api/v1/masters/expense-categories",
            get(master_extra_routes::list_expense_categories)
                .post(master_extra_routes::create_expense_category),
        )
        .route(
            "/api/v1/masters/expense-categories/{id}",
            patch(master_extra_routes::update_expense_category)
                .delete(master_extra_routes::delete_expense_category),
        )
        .route(
            "/api/v1/masters/delivery-zones",
            get(master_misc_routes::list_delivery_zones)
                .post(master_misc_routes::create_delivery_zone),
        )
        .route(
            "/api/v1/masters/delivery-zones/{id}",
            patch(master_misc_routes::update_delivery_zone)
                .delete(master_misc_routes::delete_delivery_zone),
        )
        // PRD-F-23: CSV Import & Round-Trip Export (static routes first, combined wildcard for Axum 0.8 matchit)
        .route("/api/v1/imports", get(import_routes::list_import_jobs))
        .route(
            "/api/v1/imports/templates/{import_type}",
            get(import_routes::download_import_template),
        )
        .route(
            "/api/v1/imports/exports/{import_type}",
            get(export_routes::export_roundtrip_csv),
        )
        .route(
            "/api/v1/imports/{job_id}",
            get(import_routes::get_import_job)
                .post(import_routes::create_import_preview)
                .delete(import_routes::delete_import_job),
        )
        .route(
            "/api/v1/imports/{job_id}/commit",
            post(import_routes::commit_import_job),
        )
        // PRD-F-26: Operational & Financial Report Exports
        .route(
            "/api/v1/exports",
            get(report_export_routes::list_report_exports)
                .post(report_export_routes::create_report_export),
        )
        .route(
            "/api/v1/exports/{job_id}",
            get(report_export_routes::get_report_export)
                .delete(report_export_routes::delete_report_export),
        )
        .route(
            "/api/v1/exports/{job_id}/download",
            get(report_export_routes::download_report_export),
        )
        // PRD-F-03: Superadmin SaaS & Tenant Billing
        .route(
            "/api/v1/admin/plans",
            get(admin_routes::list_plans).post(admin_routes::create_plan),
        )
        .route(
            "/api/v1/admin/plans/{plan_id}",
            patch(admin_routes::update_plan),
        )
        .route("/api/v1/admin/tenants", get(admin_routes::list_tenants))
        .route(
            "/api/v1/admin/tenants/{tenant_id}/subscription-override",
            patch(admin_routes::override_subscription),
        )
        .route(
            "/api/v1/billing/subscription",
            get(billing_routes::get_subscription),
        )
        .route(
            "/api/v1/billing/plans",
            get(billing_routes::list_plans),
        )
        .route(
            "/api/v1/billing/invoices",
            get(billing_routes::list_invoices),
        )
        .route(
            "/api/v1/billing/checkout",
            post(billing_routes::checkout_subscription),
        )
        // PRD-F-12: BYO Payment Gateway & Webhook Split (modular sub-routers)
        .merge(payment_gateway_routes::router())
        .merge(webhook_routes::router())
        // PRD-F-04 & PRD-F-05: Inventory Items, Products, Variants, Modifiers, Recipes & HPP
        .route(
            "/api/v1/inventory-items",
            get(inventory_item_routes::list_inventory_items)
                .post(inventory_item_routes::create_inventory_item),
        )
        .route("/api/v1/inventory-items/summary", get(catalog_ops_routes::get_inventory_items_summary))
        .route("/api/v1/inventory-items/check-sku", get(catalog_ops_routes::check_inventory_item_sku))
        .route("/api/v1/inventory-items/{item_id}", get(inventory_item_routes::get_inventory_item).patch(inventory_item_routes::update_inventory_item).delete(inventory_item_routes::delete_inventory_item))
        .route("/api/v1/products", get(catalog_routes::list_products).post(catalog_routes::create_product))
        .route("/api/v1/products/summary", get(catalog_ops_routes::get_products_summary))
        .route("/api/v1/products/check-slug", get(catalog_ops_routes::check_product_slug))
        .route("/api/v1/products/with-recipe", post(catalog_routes::create_product_with_recipe))
        .route("/api/v1/products/{product_id}", get(catalog_links_routes::get_product).patch(catalog_routes::update_product).delete(catalog_routes::delete_product))
        .route("/api/v1/products/{product_id}/modifier-groups", get(catalog_links_routes::get_product_modifier_groups).put(catalog_links_routes::set_product_modifier_groups))
        .route("/api/v1/products/{product_id}/variants", get(catalog_variant_routes::list_variants).post(catalog_variant_routes::create_variant))
        .route("/api/v1/products/{product_id}/variants/{variant_id}", patch(catalog_variant_routes::update_variant).delete(catalog_variant_routes::delete_variant))
        .route(
            "/api/v1/modifiers/groups",
            get(modifier_routes::list_modifier_groups).post(modifier_routes::create_modifier_group),
        )
        .route(
            "/api/v1/modifiers/groups/{group_id}",
            get(catalog_ops_routes::get_modifier_group)
                .patch(modifier_routes::update_modifier_group)
                .delete(modifier_routes::delete_modifier_group),
        )
        .route(
            "/api/v1/modifiers",
            get(modifier_routes::list_modifiers).post(modifier_routes::create_modifier),
        )
        .route(
            "/api/v1/modifiers/summary",
            get(catalog_ops_routes::get_modifiers_summary),
        )
        .route(
            "/api/v1/modifiers/{modifier_id}",
            get(catalog_ops_routes::get_modifier)
                .patch(modifier_routes::update_modifier)
                .delete(modifier_routes::delete_modifier),
        )
        .route("/api/v1/recipes", get(recipe_routes::list_recipes).post(recipe_routes::create_recipe))
        .route("/api/v1/recipes/summary", get(recipe_ops_routes::get_recipes_summary))
        .route("/api/v1/recipes/{recipe_id}", get(recipe_ops_routes::get_recipe).patch(recipe_routes::update_recipe).delete(recipe_routes::delete_recipe))
        .route("/api/v1/recipes/{recipe_id}/revisions", post(recipe_ops_routes::create_recipe_revision))
        .route("/api/v1/recipes/{recipe_id}/activate", post(recipe_ops_routes::activate_recipe_version))
        .route("/api/v1/recipes/{recipe_id}/toggle-active", patch(recipe_ops_routes::toggle_recipe_active))
        .route("/api/v1/recipes/{recipe_id}/history", get(recipe_ops_routes::get_recipe_history))
        .route("/api/v1/recipes/{recipe_id}/hpp-context", get(recipe_ops_routes::get_recipe_hpp_context))
        .route("/api/v1/recipes/{recipe_id}/clone", post(recipe_routes::clone_recipe))
        .route("/api/v1/recipes/{recipe_id}/simulate-hpp", post(recipe_routes::simulate_recipe_hpp))
        // PRD-F-06, PRD-F-07 & PRD-F-15 (Wave 1): Purchasing, FEFO Lots, Production & Alerts
        .route("/api/v1/purchases", get(purchase_routes::list_purchases).post(purchase_routes::create_purchase))
        .route("/api/v1/purchases/summary", get(purchase_routes::get_purchases_summary))
        .route("/api/v1/purchases/{purchase_id}", get(purchase_detail_routes::get_purchase_detail))
        .route("/api/v1/inventory/lots", get(inventory_lot_routes::list_inventory_lots))
        .route("/api/v1/inventory/lots/summary", get(inventory_lot_routes::get_inventory_lots_summary))
        .route(
            "/api/v1/inventory/lots/{lot_id}/movements",
            get(inventory_lot_detail::get_inventory_lot_detail),
        )
        .route(
            "/api/v1/inventory/lots/write-off",
            post(inventory_lot_routes::write_off_inventory_lot),
        )
        .route(
            "/api/v1/inventory/alerts",
            get(inventory_lot_routes::get_inventory_alerts),
        )
        .route(
            "/api/v1/production/material-shortages",
            get(production_shortage_routes::get_material_shortages),
        )
        .route(
            "/api/v1/production/batches/summary",
            get(production_routes::get_batch_summary),
        )
        .route(
            "/api/v1/production/recipes/{recipe_id}/context",
            get(production_routes::get_recipe_production_context),
        )
        .route(
            "/api/v1/production/batches",
            get(production_routes::list_batches).post(production_routes::create_batch),
        )
        .route(
            "/api/v1/production/batches/{batch_id}",
            get(production_routes::get_batch_detail)
                .patch(production_routes::update_batch)
                .delete(production_routes::delete_batch),
        )
        .route(
            "/api/v1/production/batches/{batch_id}/check-stock",
            get(production_routes::check_batch_stock),
        )
        .route(
            "/api/v1/production/batches/{batch_id}/start",
            post(production_routes::start_batch),
        )
        .route(
            "/api/v1/production/batches/{batch_id}/cancel",
            post(production_routes::cancel_batch),
        )
        .route(
            "/api/v1/production/batches/{batch_id}/complete",
            post(production_routes::complete_batch),
        )
        // Task 5e (F5): Cashier Shifts, Weighted PO Quotas, Web POS & Orders
        .route("/api/v1/shifts", get(shift_routes::list_shifts))
        .route("/api/v1/shifts/open", post(shift_routes::open_shift))
        .route(
            "/api/v1/shifts/{shift_id}/close",
            post(shift_routes::close_shift),
        )
        .route(
            "/api/v1/po-quotas",
            get(po_quota_routes::list_po_quotas).put(po_quota_routes::upsert_po_quota),
        )
        .route(
            "/api/v1/orders",
            get(order_routes::list_orders).post(order_routes::create_order),
        )
        .route("/api/v1/orders/{order_id}", get(order_routes::get_order))
        .route(
            "/api/v1/orders/{order_id}/payments",
            post(order_payment_routes::add_order_payment),
        )
        .route(
            "/api/v1/orders/{order_id}/payments/{payment_id}/verify",
            post(order_payment_routes::verify_order_payment),
        )
        .route(
            "/api/v1/orders/{order_id}/status",
            patch(order_routes::transition_order_status),
        )
        .route(
            "/api/v1/orders/{order_id}/void-or-refund",
            post(order_void_routes::void_or_refund_order),
        )
        // Task 5f (F6): PRD-F-11 Public Storefront Ruang A & PRD-F-12 Guest Proof Upload
        .route(
            "/api/v1/public/tenants/{slug}/storefront",
            get(public_storefront_routes::get_public_storefront),
        )
        .route(
            "/api/v1/public/tenants/{slug}/products",
            get(public_storefront_routes::list_public_products),
        )
        .route(
            "/api/v1/public/tenants/{slug}/orders",
            post(public_order_routes::create_public_order),
        )
        .route(
            "/api/v1/public/tenants/{slug}/orders/{order_no}",
            get(public_order_routes::track_public_order),
        )
        .route(
            "/api/v1/public/tenants/{slug}/orders/{order_no}/payment-proof/upload-url",
            post(public_order_routes::request_guest_payment_proof_upload_url),
        )
        .route(
            "/api/v1/public/tenants/{slug}/orders/{order_no}/payment-proof",
            post(public_order_routes::upload_guest_payment_proof),
        )
        // Task 5g (F7) & Enh-26: PRD-F-13 Cash Ledger & Dual-Costing P&L
        .route("/api/v1/finance/cash-ledger", get(finance_routes::list_cash_ledger).post(finance_routes::create_cash_ledger_entry))
        .route("/api/v1/finance/cash-ledger/summary", get(finance_routes::get_cash_ledger_summary))
        .route("/api/v1/finance/cash-ledger/{id}", get(finance_routes::get_cash_ledger_detail))
        .route("/api/v1/finance/cash-ledger/{id}/reverse", post(finance_routes::reverse_cash_ledger_entry))
        .route("/api/v1/finance/cash-ledger/{id}/proof-url", get(finance_routes::get_cash_ledger_proof_url))
        .route("/api/v1/finance/pnl", get(finance_routes::get_pnl))
        .merge(w15_router::build_w15_router())
        .merge(w2_router::build_w2_router())
        .merge(w3_router::build_w3_router())
        .merge(product_image_routes::router())
        .merge(media_version_routes::router())
        .merge(media_ingest_routes::router())
        .merge(entitlement_routes::router())
        .merge(hr_routes::router())
        .merge(hr_full_routes::router())
        .merge(hr_mutation_routes::router())
        .merge(hr_kiosk_routes::router())
        .merge(finance_gl_routes::router())
        .merge(gateway_recon_routes::router())
        .merge(report_hub_routes::router())
        .merge(product_studio_routes::router())
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state);

    Ok(router)
}
