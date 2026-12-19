use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const IMPORT_STATUS_PREVIEW_READY: &str = "PREVIEW_READY";
pub const IMPORT_STATUS_COMMITTED: &str = "COMMITTED";

pub const SUPPORTED_IMPORT_TYPES: &[&str] =
    &["INVENTORY_ITEMS", "PRODUCTS", "RECIPES", "OPENING_LOTS"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportRowError {
    pub row_number: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportPreviewReport {
    pub total_rows: usize,
    pub valid_rows: usize,
    pub error_rows: usize,
    pub errors: Vec<ImportRowError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportJobDto {
    pub id: Uuid,
    pub import_type: String,
    pub status: String,
    pub report: ImportPreviewReport,
}

pub fn validate_import_type(import_type: &str) -> AppResult<String> {
    let norm = import_type.trim().to_uppercase().replace('-', "_");
    let mapped = match norm.as_str() {
        "INVENTORY_ITEMS" | "MATERIALS" => "INVENTORY_ITEMS",
        "PRODUCTS" => "PRODUCTS",
        "RECIPES" => "RECIPES",
        "OPENING_LOTS" => "OPENING_LOTS",
        _ => {
            return Err(AppError::validation(
                "import_type",
                "Jenis impor tidak didukung",
            ))
        }
    };
    Ok(mapped.to_owned())
}

/// Parses raw CSV bytes and checks that required columns exist and rows are non-empty.
pub fn validate_csv_payload(
    bytes: &[u8],
    required_headers: &[&str],
) -> AppResult<ImportPreviewReport> {
    let content = std::str::from_utf8(bytes)
        .map_err(|_| AppError::validation("file", "File CSV harus menggunakan encoding UTF-8"))?;
    let mut lines = content.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines
        .next()
        .ok_or_else(|| AppError::validation("file", "File CSV kosong"))?;
    let headers: Vec<String> = header_line
        .split(',')
        .map(|h| h.trim().to_lowercase())
        .collect();
    for req in required_headers {
        if !headers.contains(&req.to_lowercase()) {
            return Err(AppError::validation(
                "file",
                format!("Kolom wajib '{req}' tidak ditemukan pada header CSV"),
            ));
        }
    }

    let mut total_rows = 0usize;
    let mut valid_rows = 0usize;
    let mut errors = Vec::new();
    for (idx, line) in lines.enumerate() {
        total_rows += 1;
        let row_num = idx + 2;
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() != headers.len() || cols.iter().any(|c| c.is_empty()) {
            errors.push(ImportRowError {
                row_number: row_num,
                message: "Jumlah kolom tidak sesuai atau terdapat nilai wajib kosong".to_owned(),
            });
        } else {
            valid_rows += 1;
        }
    }

    Ok(ImportPreviewReport {
        total_rows,
        valid_rows,
        error_rows: errors.len(),
        errors,
    })
}

/// Explicit state-machine guard for import commit (`PREVIEW_READY -> COMMITTED` only).
pub fn guard_import_commit(current_status: &str, error_rows: usize) -> AppResult<()> {
    if current_status != IMPORT_STATUS_PREVIEW_READY {
        return Err(AppError::Conflict(format!(
            "Import job berstatus '{current_status}' tidak dapat di-commit ulang"
        )));
    }
    if error_rows > 0 {
        return Err(AppError::Conflict(
            "Import job masih memiliki baris error; perbaiki file sebelum commit".to_owned(),
        ));
    }
    Ok(())
}
