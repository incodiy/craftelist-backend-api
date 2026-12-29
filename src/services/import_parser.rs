use std::collections::HashMap;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::error::{AppError, AppResult};

pub const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_IMPORT_ROWS: usize = 2_000;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ImportColumnSpec {
    pub name: String,
    pub required: bool,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct ParsedCsvTable {
    pub headers: Vec<String>,
    pub delimiter: char,
    pub rows: Vec<(usize, HashMap<String, String>)>,
}

pub fn required_headers_for(import_type: &str) -> &'static [&'static str] {
    match import_type {
        "INVENTORY_ITEMS" => &[
            "sku_code",
            "name",
            "item_type",
            "category_name",
            "base_unit_code",
        ],
        "PRODUCTS" => &[
            "product_name",
            "category_name",
            "variant_sku",
            "variant_name",
            "linked_inventory_sku",
            "selling_price",
        ],
        "RECIPES" => &[
            "recipe_name",
            "output_inventory_sku",
            "expected_yield_qty",
            "ingredient_sku",
            "qty_per_base_recipe",
        ],
        "OPENING_LOTS" => &[
            "outlet_code",
            "storage_location_code",
            "inventory_sku",
            "lot_code",
            "qty_initial",
            "unit_cost",
        ],
        _ => &[],
    }
}

/// Prevents spreadsheet formula injection (CWE-1236) when exporting CSV templates.
pub fn sanitize_csv_cell(raw: &str) -> String {
    let trimmed = raw.trim_start();
    let needs_prefix = trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let safe = if needs_prefix {
        format!("'{raw}")
    } else {
        raw.to_owned()
    };
    if safe.contains([',', ';', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Canonical column headers shared by both CSV templates and round-trip exports (DRY SSOT).
pub fn headers_for(import_type: &str) -> AppResult<&'static [&'static str]> {
    match import_type {
        "INVENTORY_ITEMS" => Ok(&[
            "sku_code",
            "name",
            "item_type",
            "category_name",
            "base_unit_code",
            "purchase_unit_code",
            "pack_size_base_qty",
            "reference_unit_cost",
            "min_stock_alert",
            "default_shelf_life_days",
            "default_storage_location_code",
            "substitution_group",
            "grams_per_base_unit",
            "preferred_supplier_code",
        ]),
        "PRODUCTS" => Ok(&[
            "product_name",
            "category_name",
            "description",
            "variant_sku",
            "variant_name",
            "linked_inventory_sku",
            "selling_price",
            "product_fulfillment_mode",
            "po_quota_weight",
            "weight_gram",
            "is_preorder_enabled",
            "is_ready_stock_enabled",
            "is_published_storefront",
        ]),
        "RECIPES" => Ok(&[
            "recipe_name",
            "output_inventory_sku",
            "expected_yield_qty",
            "base_recipe_multiplier",
            "ingredient_sku",
            "qty_per_base_recipe",
            "scales_with_yield",
            "is_packaging",
            "substitution_group",
            "bake_loss_pct",
        ]),
        "OPENING_LOTS" => Ok(&[
            "outlet_code",
            "storage_location_code",
            "inventory_sku",
            "lot_code",
            "qty_initial",
            "unit_cost",
            "expiry_date",
        ]),
        _ => Err(AppError::validation(
            "import_type",
            "Jenis templat/ekspor impor tidak didukung",
        )),
    }
}

/// Encodes a single CSV row applying CWE-1236 formula-injection sanitization per cell.
pub fn encode_csv_row(values: &[String]) -> String {
    values
        .iter()
        .map(|v| sanitize_csv_cell(v))
        .collect::<Vec<_>>()
        .join(",")
}

/// Formats a complete Excel-ready UTF-8 (with BOM) CSV document using CRLF line endings.
pub fn format_csv_document(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = String::from("\u{feff}");
    out.push_str(&headers.join(","));
    out.push_str("\r\n");
    for row in rows {
        out.push_str(&encode_csv_row(row));
        out.push_str("\r\n");
    }
    out
}

/// Generates an Excel-ready UTF-8 (with BOM) CSV template with an illustrative row.
pub fn build_template_csv(import_type: &str) -> AppResult<(&'static str, String)> {
    let headers = headers_for(import_type)?;
    let (filename, sample): (&str, &[&str]) = match import_type {
        "INVENTORY_ITEMS" => (
            "template_bahan_kemasan.csv",
            &[
                "BHN-CONTOH-01",
                "Tepung Terigu Protein Tinggi",
                "RAW_MATERIAL",
                "Bahan Kering",
                "gr",
                "kg",
                "1000",
                "14",
                "2000",
                "180",
                "RAK-A1",
                "",
                "",
                "",
            ],
        ),
        "PRODUCTS" => (
            "template_produk_katalog.csv",
            &[
                "Roti Sobek Cokelat",
                "Produk Jadi",
                "Roti lembut isi cokelat lumer",
                "RS-CKL-01",
                "Box Isi 6",
                "BCG-REG",
                "45000",
                "HYBRID",
                "1",
                "350",
                "true",
                "true",
                "true",
            ],
        ),
        "RECIPES" => (
            "template_resep_bom.csv",
            &[
                "Resep Brownies Contoh",
                "BCG-REG",
                "1",
                "1",
                "BHN-CONTOH-01",
                "150",
                "true",
                "false",
                "",
                "0",
            ],
        ),
        "OPENING_LOTS" => (
            "template_saldo_awal_lot.csv",
            &[
                "OUT-BDG-01",
                "RAK-A1",
                "BHN-CONTOH-01",
                "LOT-AWAL-2026-01",
                "5000",
                "14",
                "2027-06-30",
            ],
        ),
        _ => {
            return Err(AppError::validation(
                "import_type",
                "Jenis templat impor tidak didukung",
            ))
        }
    };
    let sample_owned: Vec<String> = sample.iter().map(|v| (*v).to_owned()).collect();
    Ok((filename, format_csv_document(headers, &[sample_owned])))
}

/// Detects `,` vs `;` on the first non-empty line outside quoted strings.
fn detect_delimiter(line: &str) -> char {
    let mut in_quotes = false;
    let mut commas = 0usize;
    let mut semis = 0usize;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    let _ = chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => commas += 1,
            ';' if !in_quotes => semis += 1,
            _ => {}
        }
    }
    if semis > commas {
        ';'
    } else {
        ','
    }
}

/// Full RFC-4180 record parser supporting quoted fields, escaped quotes, CRLF/LF/CR, and `;` or `,`.
fn parse_rfc4180_records(content: &str, delimiter: char) -> AppResult<Vec<(usize, Vec<String>)>> {
    let mut records: Vec<(usize, Vec<String>)> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;
    let mut line_no = 1usize;
    let mut row_start_line = 1usize;
    let mut chars = content.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                if ch == '\n' {
                    line_no += 1;
                }
                current_field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if current_field.trim().is_empty() => {
                current_field.clear();
                in_quotes = true;
            }
            c if c == delimiter => {
                current_row.push(current_field.trim().to_owned());
                current_field.clear();
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                current_row.push(current_field.trim().to_owned());
                current_field.clear();
                if current_row.iter().any(|v| !v.is_empty()) {
                    records.push((row_start_line, std::mem::take(&mut current_row)));
                } else {
                    current_row.clear();
                }
                line_no += 1;
                row_start_line = line_no;
            }
            '\n' => {
                current_row.push(current_field.trim().to_owned());
                current_field.clear();
                if current_row.iter().any(|v| !v.is_empty()) {
                    records.push((row_start_line, std::mem::take(&mut current_row)));
                } else {
                    current_row.clear();
                }
                line_no += 1;
                row_start_line = line_no;
            }
            _ => current_field.push(ch),
        }
    }
    if in_quotes {
        return Err(AppError::validation(
            "file",
            format!("Tanda kutip ganda tidak ditutup mulai baris {row_start_line}"),
        ));
    }
    if !current_field.is_empty() || !current_row.is_empty() {
        current_row.push(current_field.trim().to_owned());
        if current_row.iter().any(|v| !v.is_empty()) {
            records.push((row_start_line, current_row));
        }
    }
    Ok(records)
}

pub fn parse_csv_table(bytes: &[u8]) -> AppResult<ParsedCsvTable> {
    if bytes.is_empty() {
        return Err(AppError::validation("file", "File CSV kosong"));
    }
    if bytes.len() > MAX_IMPORT_BYTES {
        return Err(AppError::validation(
            "file",
            "Ukuran file CSV melebihi batas maksimal 2 MB",
        ));
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| AppError::validation("file", "File CSV wajib menggunakan encoding UTF-8"))?;
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let first_line = content
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| AppError::validation("file", "File CSV kosong"))?;
    let delimiter = detect_delimiter(first_line);
    let mut records = parse_rfc4180_records(content, delimiter)?;
    if records.is_empty() {
        return Err(AppError::validation("file", "File CSV kosong"));
    }
    let (_, raw_headers) = records.remove(0);
    let headers: Vec<String> = raw_headers
        .into_iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    if headers.iter().any(String::is_empty) {
        return Err(AppError::validation(
            "file",
            "Terdapat nama kolom header kosong pada baris pertama",
        ));
    }
    if records.len() > MAX_IMPORT_ROWS {
        return Err(AppError::validation(
            "file",
            format!("Jumlah baris ({}) melebihi batas maksimal {MAX_IMPORT_ROWS}", records.len()),
        ));
    }
    let rows = records
        .into_iter()
        .map(|(line_no, vals)| {
            let mut map = HashMap::with_capacity(headers.len());
            for (idx, h) in headers.iter().enumerate() {
                map.insert(h.clone(), vals.get(idx).cloned().unwrap_or_default());
            }
            (line_no, map)
        })
        .collect();
    Ok(ParsedCsvTable {
        headers,
        delimiter,
        rows,
    })
}

pub fn parse_decimal_opt(raw: &str, field: &str, allow_negative: bool) -> AppResult<Decimal> {
    let norm = raw.trim().replace(' ', "");
    if norm.is_empty() {
        return Err(AppError::validation(field, format!("Nilai '{field}' wajib diisi")));
    }
    let d: Decimal = norm
        .parse()
        .map_err(|_| AppError::validation(field, format!("Nilai '{raw}' bukan angka valid")))?;
    if !allow_negative && d < Decimal::ZERO {
        return Err(AppError::validation(
            field,
            format!("Nilai '{field}' tidak boleh negatif"),
        ));
    }
    Ok(d)
}

pub fn parse_bool_field(raw: &str, default_val: bool) -> AppResult<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => Ok(default_val),
        "true" | "1" | "ya" | "yes" | "y" => Ok(true),
        "false" | "0" | "tidak" | "no" | "n" => Ok(false),
        other => Err(AppError::validation(
            "boolean",
            format!("Nilai boolean '{other}' tidak valid (gunakan true/false atau ya/tidak)"),
        )),
    }
}

pub fn parse_date_opt(raw: &str) -> AppResult<Option<NaiveDate>> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let parsed = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%d/%m/%Y"))
        .map_err(|_| {
            AppError::validation(
                "expiry_date",
                format!("Format tanggal '{s}' tidak valid (gunakan YYYY-MM-DD)"),
            )
        })?;
    Ok(Some(parsed))
}

pub fn slugify_ascii(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_owned()
}
