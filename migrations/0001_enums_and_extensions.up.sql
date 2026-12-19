-- 0001_enums_and_extensions.up.sql
-- Craftelist PostgreSQL 16 — Extensions, Finite State Machine ENUMs & Helpers
-- Note: ENUMs are strictly reserved for finite state machines (Invariant #9).

-- Domain 1: Platform & SaaS Billing
CREATE TYPE tenant_status AS ENUM ('TRIAL', 'ACTIVE', 'GRACE_PERIOD', 'SUSPENDED');
CREATE TYPE subscription_billing_mode AS ENUM ('PAID', 'TRIAL', 'INTERNAL_COMPED');
CREATE TYPE subscription_billing_cycle AS ENUM ('MONTHLY', 'ANNUAL', 'NONE');
CREATE TYPE subscription_status AS ENUM ('TRIAL', 'ACTIVE', 'GRACE_PERIOD', 'EXPIRED', 'CANCELLED');
CREATE TYPE invoice_status AS ENUM ('PENDING', 'PAID', 'EXPIRED', 'VOID');

-- Domain 2: Identity, RBAC, Media, Assets & UU PDP
CREATE TYPE platform_role AS ENUM ('SUPERADMIN', 'USER');
CREATE TYPE device_platform AS ENUM ('ANDROID', 'IOS', 'WEB');
CREATE TYPE tenant_member_role AS ENUM ('OWNER', 'ADMIN_OUTLET', 'CASHIER', 'KITCHEN_WAREHOUSE');
CREATE TYPE privacy_controller_scope AS ENUM ('PLATFORM', 'TENANT');
CREATE TYPE privacy_request_type AS ENUM ('EXPORT', 'DELETION');
CREATE TYPE privacy_source_channel AS ENUM ('WEB', 'MOBILE_APP', 'API');
CREATE TYPE privacy_request_status AS ENUM ('PENDING', 'PROCESSING', 'COMPLETED', 'REJECTED');
CREATE TYPE public_media_kind AS ENUM ('PRODUCT_IMAGE', 'TENANT_LOGO', 'STATIC_QRIS');
CREATE TYPE private_asset_kind AS ENUM ('PAYMENT_PROOF', 'IMPORT_FILE', 'PRIVACY_EXPORT', 'INVOICE_PDF');
CREATE TYPE customer_saved_via AS ENUM ('QR_SCAN', 'LINK', 'DIRECTORY', 'MANUAL');

-- Domain 3: Dynamic Master Entities
CREATE TYPE category_scope AS ENUM ('INVENTORY', 'PRODUCT', 'BOTH');
CREATE TYPE unit_dimension AS ENUM ('MASS', 'VOLUME', 'COUNT');
CREATE TYPE payment_channel_type AS ENUM (
    'CASH',
    'STATIC_QRIS',
    'MANUAL_TRANSFER',
    'DYNAMIC_QRIS',
    'VIRTUAL_ACCOUNT',
    'EWALLET'
);
CREATE TYPE payment_gateway_provider AS ENUM ('XENDIT', 'MIDTRANS');
CREATE TYPE gateway_kyc_status AS ENUM ('NOT_STARTED', 'PENDING', 'VERIFIED', 'REJECTED');
CREATE TYPE expense_allocation AS ENUM ('BISNIS', 'PRIBADI');

-- Domain 4: Catalog, Modifiers & Recipes
CREATE TYPE inventory_item_type AS ENUM ('RAW_MATERIAL', 'PACKAGING', 'SUB_RECIPE', 'FINISHED_GOOD');
CREATE TYPE product_fulfillment_mode AS ENUM ('MADE_TO_STOCK', 'MADE_TO_ORDER_PO', 'HYBRID');
CREATE TYPE modifier_selection_mode AS ENUM ('SINGLE', 'MULTI');
CREATE TYPE modifier_deduction_trigger AS ENUM ('ON_PRODUCTION', 'ON_SALE_FULFILLMENT');

-- Domain 5: Purchasing, Inventory Lots, Production, Write-Offs, Opname & Transfers
CREATE TYPE purchase_payment_status AS ENUM ('LUNAS', 'PARTIAL', 'TEMPO');
CREATE TYPE purchase_order_status AS ENUM ('DRAFT', 'RECEIVED', 'CANCELLED');
CREATE TYPE inventory_lot_source_type AS ENUM ('PURCHASE', 'PRODUCTION', 'TRANSFER', 'ADJUSTMENT');
CREATE TYPE stock_movement_type AS ENUM (
    'PURCHASE_IN',
    'PRODUCTION_CONSUME',
    'PRODUCTION_OUT',
    'SALE_CONSUME',
    'MODIFIER_CONSUME',
    'WRITE_OFF',
    'OPNAME_ADJ',
    'TRANSFER_OUT',
    'TRANSFER_IN',
    'RETURN_INSPECTED',
    'VOID_RESTORE'
);
CREATE TYPE production_batch_status AS ENUM (
    'PLANNED',
    'IN_PROGRESS',
    'COMPLETED',
    'FAILED_WRITTEN_OFF',
    'CANCELLED'
);
CREATE TYPE write_off_source_context AS ENUM ('EXPIRED', 'DAMAGED_RETURN', 'SPOILAGE', 'MANUAL');
CREATE TYPE stock_opname_status AS ENUM ('DRAFT', 'COUNTING', 'POSTED', 'CANCELLED');
CREATE TYPE stock_transfer_status AS ENUM ('DRAFT', 'IN_TRANSIT', 'RECEIVED', 'CANCELLED');

-- Domain 6: Shifts, Orders, Payments & Sync
CREATE TYPE cashier_shift_status AS ENUM ('OPEN', 'CLOSED');
CREATE TYPE order_channel AS ENUM (
    'WEB_POS',
    'DESKTOP_POS',
    'MOBILE_POS',
    'STOREFRONT_WEB',
    'CUSTOMER_APP'
);
CREATE TYPE order_type AS ENUM ('WALK_IN', 'PRE_ORDER');
CREATE TYPE order_fulfillment_type AS ENUM ('PICKUP', 'DELIVERY');
CREATE TYPE order_status AS ENUM (
    'PENDING_PAYMENT',
    'AWAITING_VERIFICATION',
    'CONFIRMED',
    'IN_PRODUCTION',
    'READY',
    'COMPLETED',
    'EXPIRED',
    'VOIDED',
    'REFUNDED'
);
CREATE TYPE order_void_reason_kind AS ENUM (
    'INPUT_ERROR_UNHANDLED',
    'DAMAGED_FOOD_RETURN',
    'CUSTOMER_CANCEL_PO'
);
CREATE TYPE order_payment_kind AS ENUM (
    'FULL',
    'DEPOSIT_DP',
    'BALANCE_SETTLEMENT',
    'REFUND',
    'DP_FORFEIT'
);
CREATE TYPE payment_verification_status AS ENUM (
    'AUTO_VERIFIED',
    'PENDING_MANUAL',
    'VERIFIED',
    'REJECTED'
);
CREATE TYPE pos_sync_event_type AS ENUM (
    'ORDER_SALE',
    'ORDER_LOCAL_VOID',
    'SHIFT_OPEN',
    'SHIFT_CLOSE'
);
CREATE TYPE pos_sync_status AS ENUM (
    'APPLIED',
    'APPLIED_WITH_CONFLICT',
    'DUPLICATE_IGNORED'
);

-- Domain 7: Cash Ledger & Promotions
CREATE TYPE cash_direction AS ENUM ('IN', 'OUT');
CREATE TYPE cash_entry_kind AS ENUM (
    'OPERATIONAL_EXPENSE',
    'OWNER_DRAW',
    'PO_DEPOSIT_LIABILITY',
    'ORDER_REVENUE',
    'DP_FORFEIT_OTHER_INCOME',
    'SUPPLIER_PAYMENT',
    'REFUND_OUT',
    'CAPITAL_INJECTION',
    'CAPEX_OUT'
);
CREATE TYPE promo_type AS ENUM ('PERCENT', 'FIXED_AMOUNT', 'BUNDLE');

-- Domain 8: Notifications, Imports & Security Audit
CREATE TYPE notification_channel AS ENUM ('FCM_PUSH', 'EMAIL', 'WHATSAPP');
CREATE TYPE notification_status AS ENUM ('QUEUED', 'SENT', 'FAILED');
CREATE TYPE data_import_type AS ENUM ('INVENTORY_ITEMS', 'PRODUCTS', 'RECIPES', 'OPENING_LOTS');
CREATE TYPE data_import_status AS ENUM ('VALIDATING', 'PREVIEW_READY', 'COMMITTED', 'FAILED');
CREATE TYPE audit_result AS ENUM ('ALLOW', 'DENY', 'ERROR');

-- Reusable updated_at trigger helper
CREATE OR REPLACE FUNCTION trigger_set_updated_at()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$;
