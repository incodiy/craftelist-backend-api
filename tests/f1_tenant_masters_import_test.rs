use rust_decimal::Decimal;

use craftelist_api::error::AppError;
use craftelist_api::middleware::rbac::{
    require_roles, ALL_TENANT_ROLES, ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER,
};
use craftelist_api::services::import_service::{
    guard_import_commit, validate_csv_payload, validate_import_type, IMPORT_STATUS_COMMITTED,
    IMPORT_STATUS_PREVIEW_READY,
};
use craftelist_api::services::master_service::{
    normalize_pagination, MasterEntity, MasterPaginationQuery,
};
use craftelist_api::services::member_service::{
    validate_member_creation, validate_member_mutation,
};
use craftelist_api::services::tenant_service::{validate_coordinates, validate_tax_rate};

#[test]
fn f1_rbac_and_last_owner_guards() {
    assert_eq!(ALL_TENANT_ROLES.len(), 4);
    assert!(require_roles(ROLE_OWNER, &[ROLE_OWNER, ROLE_ADMIN]).is_ok());
    assert!(matches!(
        require_roles(ROLE_CASHIER, &[ROLE_OWNER, ROLE_ADMIN]),
        Err(AppError::Forbidden(_))
    ));

    // Non-OWNER cannot create or mutate OWNER
    assert!(matches!(
        validate_member_creation(ROLE_ADMIN, ROLE_OWNER),
        Err(AppError::Forbidden(_))
    ));
    assert!(validate_member_creation(ROLE_OWNER, ROLE_OWNER).is_ok());
    assert!(matches!(
        validate_member_creation(ROLE_OWNER, "SUPER_GHOST"),
        Err(AppError::Validation { .. })
    ));

    // Cannot deactivate or demote last active OWNER (409 Conflict)
    assert!(matches!(
        validate_member_mutation(ROLE_OWNER, ROLE_OWNER, true, None, Some(false), 1),
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        validate_member_mutation(ROLE_OWNER, ROLE_OWNER, true, Some(ROLE_ADMIN), None, 1),
        Err(AppError::Conflict(_))
    ));
    // Safe when at least 2 active OWNERs remain
    assert!(validate_member_mutation(ROLE_OWNER, ROLE_OWNER, true, None, Some(false), 2).is_ok());
}

#[test]
fn f1_tenant_gps_and_tax_validation() {
    assert!(validate_coordinates(Some(Decimal::from(-6)), Some(Decimal::from(106))).is_ok());
    assert!(matches!(
        validate_coordinates(Some(Decimal::from(91)), Some(Decimal::from(106))),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_coordinates(Some(Decimal::from(-6)), Some(Decimal::from(181))),
        Err(AppError::Validation { .. })
    ));
    assert!(validate_tax_rate(Decimal::ZERO, "tax_rate_pct").is_ok());
    assert!(validate_tax_rate(Decimal::from(11), "tax_rate_pct").is_ok());
    assert!(matches!(
        validate_tax_rate(Decimal::from(-1), "tax_rate_pct"),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_tax_rate(Decimal::from(101), "tax_rate_pct"),
        Err(AppError::Validation { .. })
    ));
}

#[test]
fn f1_dynamic_masters_registry_and_pagination() {
    assert_eq!(MasterEntity::ALL.len(), 10);
    for slug in [
        "warehouses",
        "storage-locations",
        "categories",
        "units",
        "unit-conversions",
        "suppliers",
        "waste-reasons",
        "payment-methods",
        "expense-categories",
        "delivery-zones",
    ] {
        let entity = MasterEntity::from_slug(slug);
        assert!(entity.is_ok(), "slug {slug} must resolve");
    }
    assert!(matches!(
        MasterEntity::from_slug("unknown-master"),
        Err(AppError::NotFound(_))
    ));

    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: Some(0),
        per_page: Some(500),
    });
    assert_eq!((page, per_page, offset), (1, 100, 0));

    let (p2, pp2, off2) = normalize_pagination(&MasterPaginationQuery {
        page: Some(3),
        per_page: Some(25),
    });
    assert_eq!((p2, pp2, off2), (3, 25, 50));
}

#[test]
fn f1_import_csv_preview_and_commit_state_machine() {
    assert_eq!(
        validate_import_type("materials").ok().as_deref(),
        Some("INVENTORY_ITEMS")
    );
    assert!(matches!(
        validate_import_type("INVALID_TYPE"),
        Err(AppError::Validation { .. })
    ));

    let valid_csv = b"code,name,unit\nRM-01,DCC Colatta,gr\nRM-02,Gula Pasir,gr\n";
    let report = validate_csv_payload(valid_csv, &["code", "name", "unit"]);
    assert!(report.is_ok());
    if let Ok(r) = report {
        assert_eq!(r.total_rows, 2);
        assert_eq!(r.valid_rows, 2);
        assert_eq!(r.error_rows, 0);
    }

    let missing_col = b"code,name\nRM-01,DCC\n";
    assert!(matches!(
        validate_csv_payload(missing_col, &["code", "name", "unit"]),
        Err(AppError::Validation { .. })
    ));

    let bad_row = b"code,name\nRM-01,\nRM-02,Gula\n";
    let bad_report = validate_csv_payload(bad_row, &["code", "name"]);
    assert!(bad_report.is_ok());
    if let Ok(r) = bad_report {
        assert_eq!(r.total_rows, 2);
        assert_eq!(r.valid_rows, 1);
        assert_eq!(r.error_rows, 1);
    }

    // State-machine guard: only PREVIEW_READY with 0 errors may commit
    assert!(guard_import_commit(IMPORT_STATUS_PREVIEW_READY, 0).is_ok());
    assert!(matches!(
        guard_import_commit(IMPORT_STATUS_COMMITTED, 0),
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        guard_import_commit(IMPORT_STATUS_PREVIEW_READY, 1),
        Err(AppError::Conflict(_))
    ));
}
