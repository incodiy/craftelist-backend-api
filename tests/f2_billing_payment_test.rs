use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use sha2::Sha256;
use uuid::Uuid;

use craftelist_api::error::AppError;
use craftelist_api::services::billing_service::{
    compute_renewal_days, require_superadmin, resolve_checkout_amount,
    validate_checkout_amount_positive, validate_idempotency_key, validate_plan_creation,
    validate_subscription_override, verify_webhook_amount, SubscriptionOverrideRequest,
};
use craftelist_api::services::payment_gateway_service::{
    build_webhook_path, generate_webhook_token_pair, hash_webhook_token, validate_gateway_provider,
    validate_gateway_secret, verify_webhook_signature,
};
use craftelist_api::services::quota_guard::{
    assert_member_quota, assert_outlet_quota, assert_subscription_active, PlanQuotaSnapshot,
    BILLING_MODE_INTERNAL_COMPED,
};

#[test]
fn f2_plan_quota_guard_enforces_limits_and_suspension() {
    let under_limit = PlanQuotaSnapshot {
        status: "ACTIVE".to_owned(),
        billing_mode: "PAID".to_owned(),
        max_outlets: 2,
        max_users: 5,
        active_outlets: 1,
        active_users: 3,
    };
    assert!(assert_subscription_active(&under_limit).is_ok());
    assert!(assert_outlet_quota(&under_limit).is_ok());
    assert!(assert_member_quota(&under_limit).is_ok());

    let at_outlet_limit = PlanQuotaSnapshot {
        active_outlets: 2,
        ..under_limit.clone()
    };
    assert!(matches!(
        assert_outlet_quota(&at_outlet_limit),
        Err(AppError::Forbidden(_))
    ));

    let at_member_limit = PlanQuotaSnapshot {
        active_users: 5,
        ..under_limit.clone()
    };
    assert!(matches!(
        assert_member_quota(&at_member_limit),
        Err(AppError::Forbidden(_))
    ));

    let suspended = PlanQuotaSnapshot {
        status: "SUSPENDED".to_owned(),
        ..under_limit.clone()
    };
    assert!(matches!(
        assert_outlet_quota(&suspended),
        Err(AppError::Forbidden(_))
    ));
    let expired = PlanQuotaSnapshot {
        status: "EXPIRED".to_owned(),
        ..under_limit.clone()
    };
    assert!(matches!(
        assert_outlet_quota(&expired),
        Err(AppError::Forbidden(_))
    ));
    let cancelled = PlanQuotaSnapshot {
        status: "CANCELLED".to_owned(),
        ..under_limit.clone()
    };
    assert!(matches!(
        assert_member_quota(&cancelled),
        Err(AppError::Forbidden(_))
    ));

    let unlimited_comped = PlanQuotaSnapshot {
        status: "ACTIVE".to_owned(),
        billing_mode: BILLING_MODE_INTERNAL_COMPED.to_owned(),
        max_outlets: 0,
        max_users: 0,
        active_outlets: 99,
        active_users: 99,
    };
    assert!(assert_outlet_quota(&unlimited_comped).is_ok());
    assert!(assert_member_quota(&unlimited_comped).is_ok());
}

#[test]
fn f2_superadmin_and_server_authoritative_billing() {
    assert!(require_superadmin(Some("SUPERADMIN")).is_ok());
    assert!(matches!(
        require_superadmin(Some("USER")),
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        require_superadmin(None),
        Err(AppError::Forbidden(_))
    ));

    let ok_req = SubscriptionOverrideRequest {
        plan_id: Uuid::new_v4(),
        billing_mode: "INTERNAL_COMPED".to_owned(),
        status: "ACTIVE".to_owned(),
        override_reason: "Akun uji coba internal bakery".to_owned(),
    };
    assert!(validate_subscription_override(&ok_req).is_ok());

    let short_reason = SubscriptionOverrideRequest {
        override_reason: "ok".to_owned(),
        ..ok_req
    };
    assert!(matches!(
        validate_subscription_override(&short_reason),
        Err(AppError::Validation { .. })
    ));

    assert_eq!(
        resolve_checkout_amount("MONTHLY", Decimal::from(99_000), Decimal::from(990_000)).ok(),
        Some(Decimal::from(99_000))
    );
    assert_eq!(
        resolve_checkout_amount("ANNUAL", Decimal::from(99_000), Decimal::from(990_000)).ok(),
        Some(Decimal::from(990_000))
    );
    assert!(matches!(
        resolve_checkout_amount("WEEKLY", Decimal::from(1), Decimal::from(2)),
        Err(AppError::Validation { .. })
    ));

    assert!(validate_idempotency_key("inv-2026-0001").is_ok());
    assert!(matches!(
        validate_idempotency_key("short"),
        Err(AppError::Validation { .. })
    ));

    // Zero-amount checkout blocked, renewal duration accurate, webhook amount verified, plan creation validated
    assert!(matches!(
        validate_checkout_amount_positive(Decimal::ZERO),
        Err(AppError::Validation { .. })
    ));
    assert!(validate_checkout_amount_positive(Decimal::from(149_000)).is_ok());
    assert_eq!(compute_renewal_days("MONTHLY"), 30);
    assert_eq!(compute_renewal_days("ANNUAL"), 365);
    assert!(verify_webhook_amount(Decimal::from(149_000), None).is_ok());
    assert!(verify_webhook_amount(Decimal::from(149_000), Some(Decimal::from(149_000))).is_ok());
    assert!(matches!(
        verify_webhook_amount(Decimal::from(149_000), Some(Decimal::from(100))),
        Err(AppError::Validation { .. })
    ));
    assert!(validate_plan_creation("PRO", "Pro", 10, 30, 20_000, Decimal::from(699_000), Decimal::from(6_990_000)).is_ok());
    assert!(matches!(
        validate_plan_creation("BAD", "Bad", -1, 5, 100, Decimal::ZERO, Decimal::ZERO),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_plan_creation("BAD", "Bad", 1, 5, 100, Decimal::from(-10), Decimal::ZERO),
        Err(AppError::Validation { .. })
    ));
}

#[test]
fn f2_webhook_token_rotation_and_hmac_verification() {
    assert_eq!(
        validate_gateway_provider("xendit").ok().as_deref(),
        Some("XENDIT")
    );
    assert!(matches!(
        validate_gateway_provider("unknown_pg"),
        Err(AppError::Validation { .. })
    ));
    assert_eq!(
        validate_gateway_secret("api_key", "  xnd_test_1234  ").ok().as_deref(),
        Some("xnd_test_1234")
    );
    assert!(matches!(
        validate_gateway_secret("api_key", "ab"),
        Err(AppError::Validation { .. })
    ));
    assert_eq!(
        build_webhook_path("tok123", "XENDIT"),
        "/api/v1/webhooks/tenants/tok123/xendit"
    );

    let (token_old, hash_old) = generate_webhook_token_pair();
    let (token_new, hash_new) = generate_webhook_token_pair();
    assert_ne!(token_old, token_new);
    assert_ne!(hash_old, hash_new);
    assert_eq!(hash_webhook_token(&token_old), hash_old);
    assert_ne!(hash_webhook_token(&token_old), hash_new);

    let secret = "whsec_test_secret_123";
    let payload = br#"{"event":"invoice.paid","amount":99000}"#;
    let mac_res = Hmac::<Sha256>::new_from_slice(secret.as_bytes());
    assert!(mac_res.is_ok());
    if let Ok(mut mac) = mac_res {
        mac.update(payload);
        let sig_hex = hex::encode(mac.finalize().into_bytes());
        assert!(verify_webhook_signature(secret, payload, &sig_hex).is_ok());
        assert!(matches!(
            verify_webhook_signature(secret, b"tampered", &sig_hex),
            Err(AppError::Unauthorized(_))
        ));
        assert!(matches!(
            verify_webhook_signature(secret, payload, "not-hex"),
            Err(AppError::Unauthorized(_))
        ));
    }
}
