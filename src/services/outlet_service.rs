use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::outlet_types::{
    allocate_unique_outlet_code_in_tx, escape_like, fetch_outlet_dto_in_tx, map_row,
    parse_cutoff_time, validate_po_rules, validate_required_len, validate_warehouse_owned,
    CreateOutletRequest, ListOutletsQuery, OutletDbRow, OutletDetailDto, OutletDto,
    SuggestedOutletCodeDto, UpdateOutletRequest, UpdateOutletStatusRequest, OUTLET_SELECT_SQL,
};
use crate::services::quota_guard::{assert_outlet_quota, PlanQuotaSnapshot};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_service::{validate_coordinates, validate_whatsapp_number};
use crate::AppState;

pub async fn list_outlets(
    state: &AppState,
    ctx: &TenantContext,
    q: &ListOutletsQuery,
) -> AppResult<(Vec<OutletDto>, u32, u32, i64)> {
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let search = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", escape_like(s)));
    let city = q
        .city
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let is_open = q.is_open;
    let dir_opt_in = q.directory_opt_in;
    let tid = ctx.tenant_id;

    let (rows, total) = with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM outlets o \
             WHERE o.tenant_id = $1 AND o.deleted_at IS NULL \
               AND ($2::boolean IS NULL OR o.is_open = $2) \
               AND ($3::text IS NULL OR LOWER(COALESCE(o.city, '')) = LOWER($3)) \
               AND ($4::boolean IS NULL OR o.directory_opt_in = $4) \
               AND ($5::text IS NULL OR o.code ILIKE $5 ESCAPE '\\' OR o.name ILIKE $5 ESCAPE '\\' \
                    OR COALESCE(o.city, '') ILIKE $5 ESCAPE '\\' OR COALESCE(o.address, '') ILIKE $5 ESCAPE '\\')",
        )
        .bind(tid)
        .bind(is_open)
        .bind(&city)
        .bind(dir_opt_in)
        .bind(&search)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let sql = format!(
            "{OUTLET_SELECT_SQL} \
             WHERE o.tenant_id = $1 AND o.deleted_at IS NULL \
               AND ($2::boolean IS NULL OR o.is_open = $2) \
               AND ($3::text IS NULL OR LOWER(COALESCE(o.city, '')) = LOWER($3)) \
               AND ($4::boolean IS NULL OR o.directory_opt_in = $4) \
               AND ($5::text IS NULL OR o.code ILIKE $5 ESCAPE '\\' OR o.name ILIKE $5 ESCAPE '\\' \
                    OR COALESCE(o.city, '') ILIKE $5 ESCAPE '\\' OR COALESCE(o.address, '') ILIKE $5 ESCAPE '\\') \
             ORDER BY o.created_at DESC LIMIT $6 OFFSET $7"
        );
        let rows: Vec<OutletDbRow> = sqlx::query_as(&sql)
            .bind(tid)
            .bind(is_open)
            .bind(&city)
            .bind(dir_opt_in)
            .bind(&search)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
        Ok(((rows, total.0), tx))
    })
    .await?;

    Ok((rows.into_iter().map(map_row).collect(), page, per_page, total))
}

pub async fn get_outlet_detail(
    state: &AppState,
    ctx: &TenantContext,
    outlet_id: Uuid,
) -> AppResult<OutletDetailDto> {
    let tid = ctx.tenant_id;
    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let Some(outlet) = fetch_outlet_dto_in_tx(&mut tx, tid, outlet_id).await? else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT \
               (SELECT COUNT(*) FROM inventory_lots WHERE tenant_id = $1 AND outlet_id = $2 AND deleted_at IS NULL), \
               (SELECT COUNT(*) FROM orders WHERE tenant_id = $1 AND outlet_id = $2), \
               (SELECT COUNT(*) FROM production_batches WHERE tenant_id = $1 AND outlet_id = $2)",
        )
        .bind(tid)
        .bind(outlet_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok((
            OutletDetailDto {
                outlet,
                lot_count: counts.0,
                order_count: counts.1,
                batch_count: counts.2,
            },
            tx,
        ))
    })
    .await
}

pub async fn suggest_outlet_code(
    state: &AppState,
    ctx: &TenantContext,
    name: &str,
    exclude_id: Option<Uuid>,
) -> AppResult<SuggestedOutletCodeDto> {
    let tid = ctx.tenant_id;
    let name_owned = name.trim().to_owned();
    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let (code, base_code) =
            allocate_unique_outlet_code_in_tx(&mut tx, tid, &name_owned, exclude_id).await?;
        Ok((
            SuggestedOutletCodeDto {
                code,
                base_code,
                is_unique: true,
            },
            tx,
        ))
    })
    .await
}

pub async fn create_outlet(
    state: &AppState,
    ctx: &TenantContext,
    req: CreateOutletRequest,
) -> AppResult<OutletDto> {
    let explicit_code = match req.code.as_deref().map(str::trim) {
        Some(c) if !c.is_empty() => Some(validate_required_len("code", c, 40)?),
        _ => None,
    };
    let name = validate_required_len("name", &req.name, 160)?;
    validate_coordinates(req.latitude, req.longitude)?;
    validate_po_rules(req.daily_po_quota, req.po_reservation_ttl_minutes)?;
    crate::services::outlet_types::validate_closed_weekdays(req.closed_weekdays.as_deref())?;
    let cutoff = parse_cutoff_time(req.po_cutoff_time.as_deref())?;
    let address = req.address.unwrap_or_default().trim().to_owned();
    let city = req.city.unwrap_or_default().trim().to_owned();
    let district = req
        .district
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    let whatsapp_number = match req.whatsapp_number.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(validate_whatsapp_number(raw)?),
        _ => None,
    };
    let outlet_id = Uuid::now_v7();
    let qr_token = Uuid::new_v4().simple().to_string();
    let tid = ctx.tenant_id;

    let name_for_code = name.clone();
    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let code = match explicit_code {
            Some(c) => c,
            None => allocate_unique_outlet_code_in_tx(&mut tx, tid, &name_for_code, None).await?.0,
        };
        let qrow: Option<(String, String, i32, i32)> = sqlx::query_as(
            "SELECT ts.status::text, ts.billing_mode::text, sp.max_outlets, sp.max_users \
             FROM tenant_subscriptions ts JOIN subscription_plans sp ON sp.id = ts.plan_id \
             WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
             ORDER BY ts.created_at DESC LIMIT 1",
        )
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let cnt: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
        )
        .bind(tid)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if let Some((status, billing_mode, max_outlets, max_users)) = qrow {
            assert_outlet_quota(&PlanQuotaSnapshot {
                status,
                billing_mode,
                max_outlets,
                max_users,
                active_outlets: cnt.0,
                active_users: 0,
            })?;
        }
        validate_warehouse_owned(&mut tx, tid, req.production_source_warehouse_id).await?;
        let closed_days = req.closed_weekdays.clone().unwrap_or_default();
        sqlx::query(
            "INSERT INTO outlets (id, tenant_id, code, name, address, city, district, latitude, longitude, \
             operating_hours_json, directory_opt_in, whatsapp_number, production_source_warehouse_id, strict_po_material_check, auto_complete_walk_in_ready, \
             daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays, po_cutoff_time, po_reservation_ttl_minutes, qr_token) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)",
        )
        .bind(outlet_id).bind(tid).bind(&code).bind(&name).bind(&address).bind(&city)
        .bind(&district).bind(req.latitude).bind(req.longitude).bind(&req.operating_hours_json)
        .bind(req.directory_opt_in.unwrap_or(false)).bind(&whatsapp_number)
        .bind(req.production_source_warehouse_id).bind(req.strict_po_material_check.unwrap_or(false))
        .bind(req.auto_complete_walk_in_ready.unwrap_or(false)).bind(req.daily_po_quota.unwrap_or(0))
        .bind(req.po_quota_unlimited.unwrap_or(false)).bind(&closed_days)
        .bind(req.auto_close_national_holidays.unwrap_or(false))
        .bind(cutoff).bind(req.po_reservation_ttl_minutes.unwrap_or(45)).bind(&qr_token)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let created = fetch_outlet_dto_in_tx(&mut tx, tid, outlet_id)
            .await?
            .ok_or_else(|| AppError::Internal("Gagal memuat ulang outlet".to_owned()))?;
        Ok((created, tx))
    })
    .await
}

pub async fn update_outlet(
    state: &AppState,
    ctx: &TenantContext,
    outlet_id: Uuid,
    req: UpdateOutletRequest,
) -> AppResult<OutletDto> {
    let code = match req.code {
        Some(ref c) => Some(validate_required_len("code", c, 40)?),
        None => None,
    };
    let name = match req.name {
        Some(ref n) => Some(validate_required_len("name", n, 160)?),
        None => None,
    };
    validate_coordinates(req.latitude, req.longitude)?;
    validate_po_rules(req.daily_po_quota, req.po_reservation_ttl_minutes)?;
    crate::services::outlet_types::validate_closed_weekdays(req.closed_weekdays.as_deref())?;
    let cutoff = if req.po_cutoff_time.is_some() {
        Some(parse_cutoff_time(req.po_cutoff_time.as_deref())?)
    } else {
        None
    };
    let clear_coords = req.clear_coordinates.unwrap_or(false);
    let clear_wh = req.clear_warehouse.unwrap_or(false);
    let clear_cut = req.clear_cutoff_time.unwrap_or(false);
    let addr = req.address.map(|s| s.trim().to_owned());
    let city = req.city.map(|s| s.trim().to_owned());
    let district = req.district.map(|s| s.trim().to_owned());
    let whatsapp_number = match req.whatsapp_number.as_deref() {
        Some(raw) if raw.trim().is_empty() => Some(String::new()),
        Some(raw) => Some(validate_whatsapp_number(raw)?),
        None => None,
    };
    let tid = ctx.tenant_id;

    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        validate_warehouse_owned(&mut tx, tid, req.production_source_warehouse_id).await?;
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(outlet_id)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if exists.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
        sqlx::query(
            "UPDATE outlets SET \
               code = COALESCE($3, code), name = COALESCE($4, name), \
               address = COALESCE($5, address), city = COALESCE($6, city), \
               district = CASE WHEN $7::text IS NOT NULL THEN NULLIF($7, '') ELSE district END, \
               latitude = CASE WHEN $10 THEN NULL ELSE COALESCE($8, latitude) END, \
               longitude = CASE WHEN $10 THEN NULL ELSE COALESCE($9, longitude) END, \
               operating_hours_json = COALESCE($11, operating_hours_json), \
               directory_opt_in = COALESCE($12, directory_opt_in), \
               whatsapp_number = CASE WHEN $21::text IS NOT NULL THEN NULLIF($21, '') ELSE whatsapp_number END, \
               production_source_warehouse_id = CASE WHEN $14 THEN NULL ELSE COALESCE($13, production_source_warehouse_id) END, \
               strict_po_material_check = COALESCE($15, strict_po_material_check), \
               auto_complete_walk_in_ready = COALESCE($22, auto_complete_walk_in_ready), \
               daily_po_quota = COALESCE($16, daily_po_quota), \
               po_quota_unlimited = COALESCE($23, po_quota_unlimited), \
               closed_weekdays = COALESCE($24, closed_weekdays), \
               auto_close_national_holidays = COALESCE($25, auto_close_national_holidays), \
               po_cutoff_time = CASE WHEN $18 THEN NULL WHEN $19 THEN $17 ELSE po_cutoff_time END, \
               po_reservation_ttl_minutes = COALESCE($20, po_reservation_ttl_minutes), \
               updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(outlet_id).bind(tid).bind(&code).bind(&name).bind(&addr).bind(&city)
        .bind(&district).bind(req.latitude).bind(req.longitude).bind(clear_coords)
        .bind(&req.operating_hours_json).bind(req.directory_opt_in)
        .bind(req.production_source_warehouse_id).bind(clear_wh)
        .bind(req.strict_po_material_check).bind(req.daily_po_quota)
        .bind(cutoff.flatten()).bind(clear_cut).bind(cutoff.is_some())
        .bind(req.po_reservation_ttl_minutes).bind(&whatsapp_number)
        .bind(req.auto_complete_walk_in_ready).bind(req.po_quota_unlimited)
        .bind(&req.closed_weekdays).bind(req.auto_close_national_holidays)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let updated = fetch_outlet_dto_in_tx(&mut tx, tid, outlet_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Outlet tidak ditemukan".to_owned()))?;
        Ok((updated, tx))
    })
    .await
}

pub async fn update_outlet_status(
    state: &AppState,
    ctx: &TenantContext,
    outlet_id: Uuid,
    req: UpdateOutletStatusRequest,
) -> AppResult<OutletDto> {
    let clear_cut = req.clear_cutoff_time.unwrap_or(false);
    if req.is_open.is_none()
        && req.directory_opt_in.is_none()
        && req.strict_po_material_check.is_none()
        && req.auto_complete_walk_in_ready.is_none()
        && req.daily_po_quota.is_none()
        && req.po_quota_unlimited.is_none()
        && req.closed_weekdays.is_none()
        && req.auto_close_national_holidays.is_none()
        && req.po_cutoff_time.is_none()
        && !clear_cut
        && req.po_reservation_ttl_minutes.is_none()
    {
        return Err(AppError::validation(
            "status",
            "Minimal satu perubahan status wajib dikirim",
        ));
    }
    validate_po_rules(req.daily_po_quota, req.po_reservation_ttl_minutes)?;
    crate::services::outlet_types::validate_closed_weekdays(req.closed_weekdays.as_deref())?;
    let cutoff = if req.po_cutoff_time.is_some() {
        Some(parse_cutoff_time(req.po_cutoff_time.as_deref())?)
    } else {
        None
    };
    let tid = ctx.tenant_id;

    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query(
            "UPDATE outlets SET \
               is_open = COALESCE($3, is_open), \
               directory_opt_in = COALESCE($4, directory_opt_in), \
               strict_po_material_check = COALESCE($5, strict_po_material_check), \
               auto_complete_walk_in_ready = COALESCE($11, auto_complete_walk_in_ready), \
               daily_po_quota = COALESCE($6, daily_po_quota), \
               po_quota_unlimited = COALESCE($12, po_quota_unlimited), \
               closed_weekdays = COALESCE($13, closed_weekdays), \
               auto_close_national_holidays = COALESCE($14, auto_close_national_holidays), \
               po_cutoff_time = CASE WHEN $8 THEN NULL WHEN $9 THEN $7 ELSE po_cutoff_time END, \
               po_reservation_ttl_minutes = COALESCE($10, po_reservation_ttl_minutes), \
               updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(outlet_id).bind(tid).bind(req.is_open).bind(req.directory_opt_in)
        .bind(req.strict_po_material_check).bind(req.daily_po_quota)
        .bind(cutoff.flatten()).bind(clear_cut).bind(cutoff.is_some())
        .bind(req.po_reservation_ttl_minutes).bind(req.auto_complete_walk_in_ready)
        .bind(req.po_quota_unlimited).bind(&req.closed_weekdays).bind(req.auto_close_national_holidays)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if res.rows_affected() == 0 {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
        let updated = fetch_outlet_dto_in_tx(&mut tx, tid, outlet_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Outlet tidak ditemukan".to_owned()))?;
        Ok((updated, tx))
    })
    .await
}

pub async fn rotate_outlet_qr(
    state: &AppState,
    ctx: &TenantContext,
    outlet_id: Uuid,
) -> AppResult<OutletDto> {
    let tid = ctx.tenant_id;
    let new_token = Uuid::new_v4().simple().to_string();
    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let res = sqlx::query(
            "UPDATE outlets SET qr_token = $3, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(outlet_id)
        .bind(tid)
        .bind(&new_token)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if res.rows_affected() == 0 {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
        let updated = fetch_outlet_dto_in_tx(&mut tx, tid, outlet_id)
            .await?
            .ok_or_else(|| AppError::NotFound("Outlet tidak ditemukan".to_owned()))?;
        Ok((updated, tx))
    })
    .await
}

pub async fn delete_outlet(
    state: &AppState,
    ctx: &TenantContext,
    outlet_id: Uuid,
) -> AppResult<()> {
    let tid = ctx.tenant_id;
    with_tenant_tx(&state.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(outlet_id)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if exists.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
        let (open_shifts, active_orders): (i64, i64) = sqlx::query_as(
            "SELECT \
               (SELECT COUNT(*) FROM cashier_shifts WHERE tenant_id = $1 AND outlet_id = $2 AND status = 'OPEN'), \
               (SELECT COUNT(*) FROM orders WHERE tenant_id = $1 AND outlet_id = $2 \
                 AND status IN ('PENDING_PAYMENT','AWAITING_VERIFICATION','CONFIRMED','IN_PRODUCTION','READY'))",
        )
        .bind(tid)
        .bind(outlet_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if open_shifts > 0 {
            return Err(AppError::Conflict(format!(
                "Outlet tidak dapat dihapus karena masih memiliki {open_shifts} shift kasir aktif (OPEN)."
            )));
        }
        if active_orders > 0 {
            return Err(AppError::Conflict(format!(
                "Outlet tidak dapat dihapus karena masih memiliki {active_orders} pesanan/PO aktif."
            )));
        }
        sqlx::query(
            "UPDATE outlets SET deleted_at = NOW(), is_open = FALSE, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(outlet_id)
        .bind(tid)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok(((), tx))
    })
    .await
}
