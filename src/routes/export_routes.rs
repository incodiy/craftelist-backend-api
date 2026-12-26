use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::services::import_export::export_roundtrip_csv_in_tx;
use crate::services::import_service::validate_import_type;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ExportRoundtripQuery {
    pub outlet_id: Option<Uuid>,
    #[serde(default)]
    pub include_zero_stock: bool,
}

/// Streams a server-authoritative UTF-8 BOM CSV strictly symmetric with import templates.
/// Read-only safe during `SP-04` (`EXPIRED` subscriptions remain allowed to export data).
pub async fn export_roundtrip_csv(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(import_type): Path<String>,
    Query(q): Query<ExportRoundtripQuery>,
) -> AppResult<impl IntoResponse> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let kind = validate_import_type(&import_type)?;
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;
    let outlet_id = q.outlet_id;
    let include_zero = q.include_zero_stock;

    let result = with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
        let res = export_roundtrip_csv_in_tx(
            &mut tx,
            tenant_id,
            user_id,
            &kind,
            outlet_id,
            include_zero,
        )
        .await?;
        Ok((res, tx))
    })
    .await?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    let disp = format!("attachment; filename=\"{}\"", result.filename);
    if let Ok(val) = HeaderValue::from_str(&disp) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    if let Ok(cnt) = HeaderValue::from_str(&result.row_count.to_string()) {
        headers.insert("X-Export-Row-Count", cnt);
    }
    Ok((StatusCode::OK, headers, result.csv))
}
