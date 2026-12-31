use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{Duration, NaiveTime, Utc};
use craftelist_core::{round_scale4, OrderPricingInput};
use uuid::Uuid;

use crate::db::rls_tx::{with_public_tracking_tx, with_public_tx};
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::public_storefront_dto::{
    CreatePublicOrderRequest, GuestPaymentProofRequest, GuestPaymentProofUploadUrlRequest,
    GuestProofUploadUrlDto, PublicOrderCreatedDto, PublicOrderStatusDto, PublicQueueQuery,
    TrackOrderQuery,
};
use crate::services::queue_service::{
    allocate_order_queue_in_tx, get_public_queue_board, max_prep_minutes_for_variants_in_tx,
    PublicQueueBoardDto,
};
use crate::services::inventory_fefo_service::require_idempotency_key;
use crate::services::order_lines_service::{insert_order_items_in_tx, LineInsertCtx};
use crate::services::order_service::{
    generate_order_no, reserve_po_quota_in_tx, resolve_delivery_fee_in_tx, tenant_local_now_in_tx,
};
use crate::services::promotion_service::redeem_promo_and_price_order_in_tx;
use crate::services::public_storefront_service::{
    check_guest_proof_rate_limit, extract_optional_user_id, generate_tracking_token,
    load_public_order_status_in_tx, proof_mime_to_ext, resolve_public_tenant,
    upsert_public_customer_in_tx, validate_tracking_token_input, MAX_GUEST_PROOF_BYTES,
    SAFE_PO_UNAVAILABLE_MSG,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};
use crate::storage::s3::S3Signer;
use crate::AppState;

/// `POST /api/v1/public/tenants/{slug}/orders` — Guest or Optional BearerAuth online order creation.
pub async fn create_public_order(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Json(req): Json<CreatePublicOrderRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PublicOrderCreatedDto>>)> {
    let idem_key = require_idempotency_key(&headers)?;
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let opt_user_id = extract_optional_user_id(&headers, &st.config.jwt_secret);
    let order_type = req.order_type.trim().to_ascii_uppercase();
    if order_type != "WALK_IN" && order_type != "PRE_ORDER" {
        return Err(AppError::validation(
            "order_type",
            "order_type wajib WALK_IN atau PRE_ORDER",
        ));
    }
    let fulfillment = req.fulfillment_type.trim().to_ascii_uppercase();
    if fulfillment != "PICKUP" && fulfillment != "DELIVERY" {
        return Err(AppError::validation(
            "fulfillment_type",
            "fulfillment_type wajib PICKUP atau DELIVERY",
        ));
    }
    if req.items.is_empty() {
        return Err(AppError::validation(
            "items",
            "Pesanan wajib memiliki minimal 1 item",
        ));
    }
    if req.privacy_consent_accepted == Some(false) {
        return Err(AppError::validation(
            "privacy_consent_accepted",
            "Persetujuan pemrosesan data pesanan diperlukan untuk melanjutkan",
        ));
    }
    if req.customer_name.trim().is_empty() || req.customer_phone.trim().is_empty() {
        return Err(AppError::validation(
            "customer_name",
            "Nama dan nomor telepon pelanggan wajib diisi",
        ));
    }
    if order_type == "PRE_ORDER" && req.pickup_date.is_none() {
        return Err(AppError::validation(
            "pickup_date",
            "pickup_date wajib diisi untuk PRE_ORDER",
        ));
    }

    let order_id = Uuid::now_v7();
    let order_no = generate_order_no("WEB", order_id);
    let (raw_token, token_hash) = generate_tracking_token();
    let channel = if opt_user_id.is_some() {
        "CUSTOMER_APP"
    } else {
        "STOREFRONT_WEB"
    };
    let clean_notes = req.notes.as_deref().map(|s| ammonia::clean(s.trim()));
    let clean_addr = req
        .delivery_address
        .as_deref()
        .map(|s| ammonia::clean(s.trim()));
    let tid = tenant.id;
    let tax_enabled = tenant.tax_enabled;
    let tax_pct = tenant.tax_rate_pct;
    let svc_pct = tenant.service_charge_pct;
    let raw_token_ret = raw_token.clone();

    let created = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        type PubOutletRule = (bool, i32, bool, Vec<i16>, bool, Option<NaiveTime>, i32);
        let outlet: Option<PubOutletRule> = sqlx::query_as(
            "SELECT is_open, daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays, po_cutoff_time, po_reservation_ttl_minutes \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(req.outlet_id)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((is_open, default_quota, po_unlim, closed_wd, auto_hol, cutoff_time, ttl_minutes)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };
        let po_rule = crate::services::po_quota_service::OutletPoRule {
            daily_po_quota: default_quota,
            po_quota_unlimited: po_unlim,
            closed_weekdays: closed_wd,
            auto_close_national_holidays: auto_hol,
        };
        if order_type == "WALK_IN" && !is_open {
            return Err(AppError::Conflict(
                "Outlet sedang tutup dan tidak menerima pesanan siap saji saat ini".to_owned(),
            ));
        }

        let (today, local_now_time) = tenant_local_now_in_tx(&mut tx, tid).await?;
        if order_type == "PRE_ORDER" {
            if let Some(pd) = req.pickup_date {
                if pd < today {
                    return Err(AppError::Conflict(SAFE_PO_UNAVAILABLE_MSG.to_owned()));
                }
                if pd == today {
                    if let Some(cut) = cutoff_time {
                        if local_now_time > cut {
                            return Err(AppError::Conflict(SAFE_PO_UNAVAILABLE_MSG.to_owned()));
                        }
                    }
                }
            }
        }

        let delivery_fee = resolve_delivery_fee_in_tx(
            &mut tx,
            tid,
            req.outlet_id,
            &fulfillment,
            req.delivery_zone_id,
        )
        .await?;

        let customer_id = upsert_public_customer_in_tx(
            &mut tx,
            tid,
            opt_user_id,
            &req.customer_name,
            &req.customer_phone,
        )
        .await?;

        let expires_at = if order_type == "PRE_ORDER" {
            Some(Utc::now() + Duration::minutes(i64::from(ttl_minutes.max(15))))
        } else {
            None
        };

        // Insert order header first (public role has INSERT-only without SELECT pre-tracking)
        sqlx::query(
            "INSERT INTO orders \
                (id, tenant_id, outlet_id, customer_id, delivery_zone_id, delivery_address, \
                 notes, order_no, tracking_token_hash, channel, order_type, fulfillment_type, \
                 status, pickup_date, reservation_expires_at, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::order_channel,$11::order_type,\
                     $12::order_fulfillment_type,'PENDING_PAYMENT'::order_status,$13,$14,$15)",
        )
        .bind(order_id)
        .bind(tid)
        .bind(req.outlet_id)
        .bind(customer_id)
        .bind(req.delivery_zone_id)
        .bind(&clean_addr)
        .bind(&clean_notes)
        .bind(&order_no)
        .bind(&token_hash)
        .bind(channel)
        .bind(&order_type)
        .bind(&fulfillment)
        .bind(req.pickup_date)
        .bind(expires_at)
        .bind(&idem_key)
        .execute(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
                AppError::Conflict("Pesanan dengan Idempotency-Key ini sudah diproses".to_owned())
            }
            _ => map_db_err(e),
        })?;

        // Set tracking GUC inside same tx so subsequent UPDATE/SELECT stays token-scoped
        sqlx::query("SELECT set_config('app.public_tracking_token_hash', $1, true)")
            .bind(&token_hash)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

        let summary = insert_order_items_in_tx(
            &mut tx,
            LineInsertCtx {
                tenant_id: tid,
                outlet_id: req.outlet_id,
                user_id: opt_user_id,
                order_id,
                order_type: &order_type,
                idem_key: &idem_key,
                today,
            },
            &req.items,
        )
        .await
        .map_err(|e| match e {
            AppError::Conflict(_) if order_type == "PRE_ORDER" => {
                AppError::Conflict(SAFE_PO_UNAVAILABLE_MSG.to_owned())
            }
            other => other,
        })?;

        if order_type == "PRE_ORDER" {
            if let Some(pd) = req.pickup_date {
                reserve_po_quota_in_tx(
                    &mut tx,
                    tid,
                    req.outlet_id,
                    pd,
                    &po_rule,
                    summary.total_quota_weight,
                    Some(SAFE_PO_UNAVAILABLE_MSG),
                )
                .await?;
            }
        }

        let item_qtys: Vec<(Uuid, rust_decimal::Decimal)> = req.items.iter()
            .filter_map(|i| i.qty.trim().parse::<rust_decimal::Decimal>().ok().map(|q| (i.product_variant_id, q))).collect();
        let redeemed = redeem_promo_and_price_order_in_tx(&mut tx, crate::services::promotion_service::PromoRedeemCtx {
            tenant_id: tid, order_id, order_outlet_id: req.outlet_id, customer_id: Some(customer_id),
            channel: "STOREFRONT", promo_code: req.promo_code.as_deref(),
            total_item_qty: summary.total_item_qty, item_qtys: &item_qtys, cogs_snapshot: summary.total_direct_cogs,
            pricing_input: OrderPricingInput { subtotal: summary.subtotal, delivery_fee, tax_enabled, tax_rate_pct: tax_pct, service_charge_pct: svc_pct },
        }).await?;
        let pricing = redeemed.pricing;

        let v_ids: Vec<Uuid> = req.items.iter().map(|i| i.product_variant_id).collect();
        let max_prep = max_prep_minutes_for_variants_in_tx(&mut tx, tid, &v_ids).await?;
        let qalloc = allocate_order_queue_in_tx(&mut tx, tid, req.outlet_id, req.pickup_date.unwrap_or(today), &order_type, max_prep, 0).await?;

        sqlx::query(
            "UPDATE orders \
             SET subtotal_amount=$3, discount_amount=$4, tax_amount=$5, service_charge_amount=$6, \
                 delivery_fee_amount=$7, total_amount=$8, total_direct_cogs_snapshot=$9, \
                 queue_prefix=$10, queue_no=$11, estimated_ready_at=$12, \
                 promotion_id=$13, promo_code_snapshot=$14, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(order_id).bind(tid).bind(pricing.subtotal_amount).bind(pricing.discount_amount)
        .bind(pricing.tax_amount).bind(pricing.service_charge_amount).bind(pricing.delivery_fee_amount)
        .bind(pricing.total_amount).bind(summary.total_direct_cogs)
        .bind(&qalloc.prefix).bind(qalloc.queue_no).bind(qalloc.estimated_ready_at)
        .bind(redeemed.promotion_id).bind(&redeemed.promo_code_snapshot)
        .execute(&mut *tx).await.map_err(map_db_err)?;

        let dto = PublicOrderCreatedDto {
            order_no, tracking_token: raw_token_ret, status: "PENDING_PAYMENT".to_owned(),
            subtotal_amount: pricing.subtotal_amount.to_string(),
            discount_amount: pricing.discount_amount.to_string(),
            delivery_fee_amount: pricing.delivery_fee_amount.to_string(),
            tax_amount: pricing.tax_amount.to_string(),
            service_charge_amount: pricing.service_charge_amount.to_string(),
            total_amount: pricing.total_amount.to_string(),
            pickup_date: req.pickup_date, reservation_expires_at: expires_at,
            queue_label: Some(qalloc.label), estimated_ready_at: qalloc.estimated_ready_at,
        };
        Ok((dto, tx))
    })
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(created, "Pesanan online berhasil dibuat")),
    ))
}

/// `GET /api/v1/public/tenants/{slug}/orders/{order_no}?token=...`
pub async fn track_public_order(
    State(st): State<AppState>,
    Path((slug, order_no)): Path<(String, String)>,
    Query(q): Query<TrackOrderQuery>,
) -> AppResult<Json<ApiEnvelope<PublicOrderStatusDto>>> {
    let token_hash = validate_tracking_token_input(&q.token)?;
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let dto = with_public_tracking_tx(&st.pg, tenant.id, &token_hash, move |mut tx| async move {
        let status = load_public_order_status_in_tx(&mut tx, tenant.id, &order_no).await?;
        Ok((status, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status pesanan")))
}

/// `POST /api/v1/public/tenants/{slug}/orders/{order_no}/payment-proof/upload-url`
pub async fn request_guest_payment_proof_upload_url(
    State(st): State<AppState>,
    Path((slug, order_no)): Path<(String, String)>,
    Json(req): Json<GuestPaymentProofUploadUrlRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<GuestProofUploadUrlDto>>)> {
    let token_hash = validate_tracking_token_input(&req.tracking_token)?;
    let ext = proof_mime_to_ext(&req.mime_type)?;
    if req.size_bytes <= 0 || req.size_bytes > MAX_GUEST_PROOF_BYTES {
        return Err(AppError::validation(
            "size_bytes",
            "Ukuran file wajib antara 1 byte hingga 5 MB",
        ));
    }
    let tenant = resolve_public_tenant(&st, &slug).await?;
    check_guest_proof_rate_limit(&st.redis, tenant.id, &order_no).await?;

    let asset_id = Uuid::now_v7();
    let object_key = S3Signer::build_private_asset_key(tenant.id, "PAYMENT_PROOF", asset_id, ext)?;
    let ttl = st.s3.signed_url_ttl_seconds;
    let upload_url = st
        .s3
        .presign_put(&st.s3.private_bucket, &object_key, ttl, Utc::now())?;
    let bucket = st.s3.private_bucket.clone();
    let key_clone = object_key.clone();
    let mime = req.mime_type.trim().to_ascii_lowercase();
    let size = req.size_bytes;

    with_public_tracking_tx(&st.pg, tenant.id, &token_hash, move |mut tx| async move {
        let ord: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM orders WHERE tenant_id=$1 AND order_no=$2")
                .bind(tenant.id)
                .bind(&order_no)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
        if ord.is_none() {
            return Err(AppError::Unauthorized(
                "Token atau nomor pesanan tidak cocok".to_owned(),
            ));
        }

        sqlx::query(
            "INSERT INTO private_assets \
                (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes) \
             VALUES ($1,$2,NULL,'PAYMENT_PROOF'::private_asset_kind,$3,$4,$5,$6)",
        )
        .bind(asset_id)
        .bind(tenant.id)
        .bind(&bucket)
        .bind(&key_clone)
        .bind(&mime)
        .bind(size)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok(((), tx))
    })
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(
            GuestProofUploadUrlDto {
                asset_id,
                object_key,
                upload_url,
                expires_in_seconds: ttl,
            },
            "URL upload bukti pembayaran guest berhasil dibuat",
        )),
    ))
}

/// `POST /api/v1/public/tenants/{slug}/orders/{order_no}/payment-proof`
pub async fn upload_guest_payment_proof(
    State(st): State<AppState>,
    Path((slug, order_no)): Path<(String, String)>,
    Json(req): Json<GuestPaymentProofRequest>,
) -> AppResult<Json<ApiEnvelope<PublicOrderStatusDto>>> {
    let token_hash = validate_tracking_token_input(&req.tracking_token)?;
    let amount = round_scale4(parse_pos_dec("amount", &req.amount)?);
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let order_no_ret = order_no.clone();

    let dto = with_public_tracking_tx(&st.pg, tenant.id, &token_hash, move |mut tx| async move {
        let ord: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, status::text FROM orders WHERE tenant_id=$1 AND order_no=$2 FOR UPDATE",
        )
        .bind(tenant.id)
        .bind(&order_no)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((order_id, status)) = ord else {
            return Err(AppError::Unauthorized(
                "Token atau nomor pesanan tidak cocok".to_owned(),
            ));
        };
        if matches!(status.as_str(), "VOIDED" | "REFUNDED" | "EXPIRED") {
            return Err(AppError::Conflict(
                "Pesanan tidak lagi menerima bukti pembayaran".to_owned(),
            ));
        }

        let asset_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM private_assets \
             WHERE id=$1 AND tenant_id=$2 AND asset_kind='PAYMENT_PROOF' AND deleted_at IS NULL",
        )
        .bind(req.proof_asset_id)
        .bind(tenant.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if asset_ok.is_none() {
            return Err(AppError::NotFound(
                "Aset bukti pembayaran tidak ditemukan".to_owned(),
            ));
        }

        crate::services::order_payment_guards::ensure_payment_method_allowed(
            &mut tx,
            tenant.id,
            req.payment_method_id,
            false,
        )
        .await?;

        let idem_key = format!("guest-proof:{order_id}:{}", req.proof_asset_id);
        sqlx::query(
            "INSERT INTO order_payments \
                (id, tenant_id, order_id, payment_method_id, payment_kind, \
                 verification_status, amount, proof_asset_id, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,'DEPOSIT_DP'::order_payment_kind,\
                     'PENDING_MANUAL'::payment_verification_status,$5,$6,$7,NOW()) \
             ON CONFLICT DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.id)
        .bind(order_id)
        .bind(req.payment_method_id)
        .bind(amount)
        .bind(req.proof_asset_id)
        .bind(&idem_key)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;

        if status == "PENDING_PAYMENT" {
            sqlx::query(
                "UPDATE orders SET status='AWAITING_VERIFICATION'::order_status, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(order_id)
            .bind(tenant.id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        }

        let status_dto = load_public_order_status_in_tx(&mut tx, tenant.id, &order_no_ret).await?;
        Ok((status_dto, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Bukti pembayaran diterima dan menunggu verifikasi",
    )))
}

/// `GET /api/v1/public/tenants/{slug}/queue?outlet_id=...` — Zero-PII live queue board.
pub async fn get_public_queue(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<PublicQueueQuery>,
) -> AppResult<Json<ApiEnvelope<PublicQueueBoardDto>>> {
    let board = get_public_queue_board(&st, &slug, q.outlet_id).await?;
    Ok(Json(ApiEnvelope::ok(board, "Papan antrian publik")))
}
