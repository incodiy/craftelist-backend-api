//! Read-only DB-verified unique code suggestion & availability check for Product Studio.
//! Checks `product_plans.code`, `inventory_items.sku_code`, and `product_variants.sku_code`
//! inside the active tenant RLS transaction.

use serde::Serialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CodeSuggestionDto {
    pub suggested_code: String,
    pub candidate_code: String,
    pub is_available: bool,
    /// `null` when available, otherwise `PRODUCT_PLAN` | `INVENTORY_ITEM` | `PRODUCT_VARIANT`.
    pub conflict_source: Option<String>,
    pub conflict_label: Option<String>,
}

const STOP_WORDS: &[&str] = &[
    "dan", "atau", "the", "of", "di", "ke", "dari", "yang", "untuk", "dengan", "test", "produk",
    "rencana", "draft", "baru", "new",
];

fn extract_initials(raw_name: &str) -> String {
    let words: Vec<String> = raw_name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return "PRD".to_owned();
    }
    let meaningful: Vec<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|w| !STOP_WORDS.contains(w))
        .collect();
    let src = if meaningful.is_empty() {
        words.iter().map(String::as_str).collect()
    } else {
        meaningful
    };
    if src.len() == 1 {
        let up = src[0].to_ascii_uppercase();
        return up.chars().take(3).collect();
    }
    let mut out = String::new();
    for w in src.iter().take(4) {
        if let Some(ch) = w.chars().next() {
            out.push(ch.to_ascii_uppercase());
        }
    }
    if out.len() < 3 {
        for ch in src[0].chars().skip(1) {
            out.push(ch.to_ascii_uppercase());
            if out.len() >= 3 {
                break;
            }
        }
    }
    out.chars().take(4).collect()
}

fn sanitize_code(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect::<String>()
        .to_ascii_uppercase()
        .chars()
        .take(40)
        .collect()
}

async fn find_code_conflict(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    code_upper: &str,
    exclude_plan_id: Option<Uuid>,
) -> AppResult<Option<(String, String)>> {
    if code_upper.is_empty() {
        return Ok(None);
    }
    let plan: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM product_plans \
         WHERE tenant_id = $1 AND UPPER(code) = $2 AND deleted_at IS NULL \
           AND ($3::uuid IS NULL OR id <> $3) LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code_upper)
    .bind(exclude_plan_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((name,)) = plan {
        return Ok(Some(("PRODUCT_PLAN".to_owned(), format!("Rencana Produk: {name}"))));
    }
    let inv: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM inventory_items \
         WHERE tenant_id = $1 AND UPPER(sku_code) = $2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code_upper)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((name,)) = inv {
        return Ok(Some(("INVENTORY_ITEM".to_owned(), format!("Bahan/Katalog: {name}"))));
    }
    let var: Option<(String,)> = sqlx::query_as(
        "SELECT pv.name FROM product_variants pv \
         WHERE pv.tenant_id = $1 AND UPPER(pv.sku_code) = $2 AND pv.deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code_upper)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((name,)) = var {
        return Ok(Some(("PRODUCT_VARIANT".to_owned(), format!("Varian Aktif: {name}"))));
    }
    Ok(None)
}

/// Generates a unique `RND-<INITIALS>-NN` suggestion and checks optional candidate code uniqueness.
pub async fn suggest_and_check_code_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    name: Option<&str>,
    candidate: Option<&str>,
    exclude_plan_id: Option<Uuid>,
) -> AppResult<CodeSuggestionDto> {
    let initials = extract_initials(name.unwrap_or("Produk"));
    let prefix = format!("RND-{initials}-");
    let mut suggested = format!("{prefix}01");
    for seq in 1..=999u32 {
        let trial = format!("{prefix}{seq:02}");
        if find_code_conflict(tx, tenant_id, &trial, exclude_plan_id)
            .await?
            .is_none()
        {
            suggested = trial;
            break;
        }
    }
    let cand = candidate
        .map(sanitize_code)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| suggested.clone());
    let conflict = find_code_conflict(tx, tenant_id, &cand, exclude_plan_id).await?;
    Ok(CodeSuggestionDto {
        suggested_code: suggested,
        candidate_code: cand,
        is_available: conflict.is_none(),
        conflict_source: conflict.as_ref().map(|c| c.0.clone()),
        conflict_label: conflict.map(|c| c.1),
    })
}

#[cfg(test)]
mod tests {
    use super::extract_initials;

    #[test]
    fn initials_skip_filler_words_and_keep_bakery_code_clean() {
        assert_eq!(extract_initials("Test Produk Brownies"), "BRO");
        assert_eq!(extract_initials("Brownies Fudge Premium"), "BFP");
        assert_eq!(extract_initials("Croissant"), "CRO");
        assert_eq!(extract_initials("Roti Sobek Keju Cokelat"), "RSKC");
        assert_eq!(extract_initials(""), "PRD");
    }
}
