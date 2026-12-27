use chrono::NaiveDate;

use craftelist_api::error::AppError;
use craftelist_api::middleware::rbac::{
    ROLE_ADMIN, ROLE_CASHIER, ROLE_FINANCE_ADMIN, ROLE_HR_ADMIN, ROLE_KITCHEN, ROLE_OWNER,
};
use craftelist_api::services::report_export_service::{
    guard_report_rbac, is_owner_only_report, validate_date_range_for_tier, validate_export_format,
    validate_report_type, VALID_REPORT_TYPES,
};

#[test]
fn report_export_validators_and_rbac_guards() {
    assert_eq!(VALID_REPORT_TYPES.len(), 8);
    for rt in VALID_REPORT_TYPES {
        assert_eq!(validate_report_type(rt).ok(), Some(*rt));
    }
    assert!(matches!(
        validate_report_type("UNKNOWN"),
        Err(AppError::Validation { .. })
    ));

    // Wave E supports CSV, XLSX, and async PDF formats
    assert_eq!(validate_export_format("csv").ok(), Some("CSV"));
    assert_eq!(validate_export_format("xlsx").ok(), Some("XLSX"));
    assert_eq!(validate_export_format("pdf").ok(), Some("PDF"));
    assert!(matches!(
        validate_export_format("DOCX"),
        Err(AppError::Validation { .. })
    ));

    // RBAC matrix across OWNER, FINANCE_ADMIN, HR_ADMIN, ADMIN_OUTLET, CASHIER, KITCHEN
    assert!(is_owner_only_report("BATCH_HPP"));
    assert!(is_owner_only_report("PROFIT_AND_LOSS"));
    assert!(!is_owner_only_report("SALES_SUMMARY"));
    assert!(guard_report_rbac(ROLE_OWNER, "PROFIT_AND_LOSS").is_ok());
    assert!(guard_report_rbac(ROLE_OWNER, "BATCH_HPP").is_ok());
    assert!(guard_report_rbac(ROLE_FINANCE_ADMIN, "PROFIT_AND_LOSS").is_ok());
    assert!(guard_report_rbac(ROLE_FINANCE_ADMIN, "GL_TRIAL_BALANCE").is_ok());
    assert!(matches!(
        guard_report_rbac(ROLE_FINANCE_ADMIN, "HR_ATTENDANCE_PAYROLL"),
        Err(AppError::Forbidden(_))
    ));
    assert!(guard_report_rbac(ROLE_HR_ADMIN, "HR_ATTENDANCE_PAYROLL").is_ok());
    assert!(matches!(
        guard_report_rbac(ROLE_HR_ADMIN, "GL_TRIAL_BALANCE"),
        Err(AppError::Forbidden(_))
    ));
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

    // Date range bounds: LITE max 90 days, FULL max 366 days
    let d1 = NaiveDate::from_ymd_opt(2026, 1, 1).expect("d1");
    let d90 = NaiveDate::from_ymd_opt(2026, 3, 31).expect("d90");
    let d120 = NaiveDate::from_ymd_opt(2026, 5, 1).expect("d120");
    let d2 = NaiveDate::from_ymd_opt(2026, 12, 31).expect("d2");
    let d_over = NaiveDate::from_ymd_opt(2027, 2, 1).expect("d_over");
    assert!(validate_date_range_for_tier(d1, d90, false).is_ok());
    assert!(matches!(
        validate_date_range_for_tier(d1, d120, false),
        Err(AppError::Validation { .. })
    ));
    assert!(validate_date_range_for_tier(d1, d2, true).is_ok());
    assert!(matches!(
        validate_date_range_for_tier(d2, d1, true),
        Err(AppError::Validation { .. })
    ));
    assert!(matches!(
        validate_date_range_for_tier(d1, d_over, true),
        Err(AppError::Validation { .. })
    ));
}
