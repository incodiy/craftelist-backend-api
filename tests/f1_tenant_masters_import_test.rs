use rust_decimal::Decimal;

use craftelist_api::error::AppError;
use craftelist_api::middleware::rbac::{
    require_roles, ALL_TENANT_ROLES, ROLE_ADMIN, ROLE_CASHIER, ROLE_OWNER,
};
use craftelist_api::services::import_parser::{
    build_template_csv, encode_csv_row, format_csv_document, headers_for, parse_csv_table,
    sanitize_csv_cell, slugify_ascii,
};
use craftelist_api::services::import_service::{
    guard_import_commit, guard_import_delete, validate_csv_payload, validate_import_type,
    IMPORT_STATUS_COMMITTED, IMPORT_STATUS_FAILED, IMPORT_STATUS_PREVIEW_READY,
};
use craftelist_api::services::master_service::{
    normalize_pagination, MasterEntity, MasterPaginationQuery,
};
use craftelist_api::services::member_service::{
    dedup_uuids, validate_email_identifier, validate_member_creation, validate_member_mutation,
    validate_staff_full_name,
};
use uuid::Uuid;
use craftelist_api::services::privacy_service::{
    can_cancel_privacy_request, validate_privacy_reason, validate_source_channel,
};
use craftelist_api::services::tenant_service::{
    validate_business_name, validate_coordinates, validate_tax_rate, validate_timezone_iana,
};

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

    // Email, full_name, and UUID deduplication helpers
    assert_eq!(
        validate_email_identifier("  Kasir.Baru@Bakery.ID ").ok().as_deref(),
        Some("kasir.baru@bakery.id")
    );
    assert!(matches!(
        validate_email_identifier("bukan-email"),
        Err(AppError::Validation { .. })
    ));
    assert_eq!(
        validate_staff_full_name("  Siti Aminah  ").ok().as_deref(),
        Some("Siti Aminah")
    );
    assert!(matches!(
        validate_staff_full_name("   "),
        Err(AppError::Validation { .. })
    ));
    let u1 = Uuid::now_v7();
    let u2 = Uuid::now_v7();
    assert_eq!(dedup_uuids(&[u1, u2, u1, u2]), vec![u1, u2]);

    // UU PDP privacy helpers
    assert_eq!(validate_source_channel(None).ok().as_deref(), Some("WEB"));
    assert_eq!(
        validate_source_channel(Some("mobile_app")).ok().as_deref(),
        Some("MOBILE_APP")
    );
    assert!(matches!(
        validate_source_channel(Some("CARRIER_PIGEON")),
        Err(AppError::Validation { .. })
    ));
    assert_eq!(validate_privacy_reason(Some("  ")).ok().flatten(), None);
    assert!(matches!(
        validate_privacy_reason(Some(&"a".repeat(501))),
        Err(AppError::Validation { .. })
    ));
    assert!(can_cancel_privacy_request("PENDING"));
    assert!(!can_cancel_privacy_request("COMPLETED"));
    assert!(!can_cancel_privacy_request("REJECTED"));

    // Catalog modifier link dedup preserves order
    let g1 = Uuid::now_v7();
    let g2 = Uuid::now_v7();
    assert_eq!(
        craftelist_api::routes::catalog_links_routes::dedup_group_ids(&[g1, g2, g1]),
        vec![g1, g2]
    );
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
    assert_eq!(validate_business_name("  Oven Ibu Bakery  ").ok().as_deref(), Some("Oven Ibu Bakery"));
    assert!(matches!(
        validate_business_name("   "),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_business_name(&"a".repeat(161)),
        Err(AppError::Validation { .. })
    ));
    assert_eq!(validate_timezone_iana("Asia/Jakarta").ok().as_deref(), Some("Asia/Jakarta"));
    assert_eq!(validate_timezone_iana("Asia/Makassar").ok().as_deref(), Some("Asia/Makassar"));
    assert!(matches!(
        validate_timezone_iana("Mars/Olympus"),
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
    assert!(guard_import_delete(IMPORT_STATUS_PREVIEW_READY).is_ok());
    assert!(guard_import_delete(IMPORT_STATUS_FAILED).is_ok());
    assert!(matches!(
        guard_import_delete(IMPORT_STATUS_COMMITTED),
        Err(AppError::Conflict(_))
    ));

    // RFC-4180: UTF-8 BOM, Indonesian Excel semicolon delimiter, quoted comma/quotes
    let excel_csv = "\u{feff}code;name\r\nRM-01;\"Brownies; \"\"Citra\"\"\"\r\n".as_bytes();
    let tbl = parse_csv_table(excel_csv).expect("parse excel csv");
    assert_eq!(tbl.delimiter, ';');
    assert_eq!(tbl.rows.len(), 1);
    assert_eq!(
        tbl.rows[0].1.get("name").map(String::as_str),
        Some("Brownies; \"Citra\"")
    );

    // Formula injection sanitization (CWE-1236) & slugify
    assert_eq!(sanitize_csv_cell("=SUM(A1:A2)"), "'=SUM(A1:A2)");
    assert_eq!(sanitize_csv_cell("Tepung, Halus"), "\"Tepung, Halus\"");
    assert_eq!(slugify_ascii("Roti Sobek Cokelat!"), "roti-sobek-cokelat");

    // Templates & round-trip export headers stay 100% symmetric with BOM for all 4 types
    for kind in ["INVENTORY_ITEMS", "PRODUCTS", "RECIPES", "OPENING_LOTS"] {
        let (fname, csv) = build_template_csv(kind).expect("template csv");
        assert!(fname.ends_with(".csv"));
        assert!(csv.starts_with('\u{feff}'));
        let expected_headers = headers_for(kind).expect("headers");
        let parsed = parse_csv_table(csv.as_bytes()).expect("parse template");
        assert_eq!(parsed.headers, expected_headers.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    }

    // Round-trip CSV formatting preserves CWE-1236 formula escaping & parses cleanly
    let row = vec!["=cmd|'/C calc'!A0".to_owned(), "Brownies; \"Citra\"".to_owned()];
    assert!(encode_csv_row(&row).starts_with("'=cmd"));
    let doc = format_csv_document(&["code", "name"], &[row]);
    let reparsed = parse_csv_table(doc.as_bytes()).expect("parse exported doc");
    assert_eq!(reparsed.rows.len(), 1);
    assert_eq!(reparsed.rows[0].1.get("code").map(String::as_str), Some("'=cmd|'/C calc'!A0"));
    assert_eq!(reparsed.rows[0].1.get("name").map(String::as_str), Some("Brownies; \"Citra\""));
}
