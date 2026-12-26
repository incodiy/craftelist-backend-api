use chrono::NaiveDate;

use craftelist_api::error::AppError;
use craftelist_api::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use craftelist_api::services::report_export_service::{
    guard_report_rbac, is_owner_only_report, validate_date_range, validate_export_format,
    validate_report_type, VALID_REPORT_TYPES,
};

#[test]
fn report_export_validators_and_rbac_guards() {
    assert_eq!(VALID_REPORT_TYPES.len(), 5);
    for rt in VALID_REPORT_TYPES {
        assert_eq!(validate_report_type(rt).ok(), Some(*rt));
    }
    assert!(matches!(
        validate_report_type("UNKNOWN"),
        Err(AppError::Validation { .. })
    ));

    // Fase A honestly rejects XLSX/PDF with 422 instead of fake CSV bytes
    assert_eq!(validate_export_format("csv").ok(), Some("CSV"));
    assert!(matches!(
        validate_export_format("XLSX"),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_export_format("PDF"),
        Err(AppError::Validation { .. })
    ));

    // RBAC: OWNER exclusively accesses BATCH_HPP and PROFIT_AND_LOSS
    assert!(is_owner_only_report("BATCH_HPP"));
    assert!(is_owner_only_report("PROFIT_AND_LOSS"));
    assert!(!is_owner_only_report("SALES_SUMMARY"));
    assert!(guard_report_rbac(ROLE_OWNER, "PROFIT_AND_LOSS").is_ok());
    assert!(guard_report_rbac(ROLE_OWNER, "BATCH_HPP").is_ok());
    assert!(guard_report_rbac(ROLE_ADMIN, "SALES_SUMMARY").is_ok());
    assert!(matches!(
        guard_report_rbac(ROLE_ADMIN, "PROFIT_AND_LOSS"),
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        guard_report_rbac(ROLE_ADMIN, "BATCH_HPP"),
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        guard_report_rbac(ROLE_CASHIER, "SALES_SUMMARY"),
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        guard_report_rbac(ROLE_KITCHEN, "FEFO_MOVEMENTS"),
        Err(AppError::Forbidden(_))
    ));

    // Date range bounds (reversed and > 366 days rejected)
    let d1 = NaiveDate::from_ymd_opt(2026, 1, 1).expect("d1");
    let d2 = NaiveDate::from_ymd_opt(2026, 12, 31).expect("d2");
    let d_over = NaiveDate::from_ymd_opt(2027, 2, 1).expect("d_over");
    assert!(validate_date_range(d1, d2).is_ok());
    assert!(matches!(
        validate_date_range(d2, d1),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_date_range(d1, d_over),
        Err(AppError::Validation { .. })
    ));
}
