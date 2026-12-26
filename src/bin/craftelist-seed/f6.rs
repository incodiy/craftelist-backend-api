use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;

use crate::f1_f2::SeedTenantContext;
use crate::s3_seed_upload::{build_demo_logo_png, build_demo_qris_png, SeedS3Config};

pub const DEMO_GUEST_ORDER_NO: &str = "SEED-WEB-PO-001";

/// Seeds Task 5f (PRD-F-11 / PRD-F-12) Space A storefront demo data idempotently,
/// uploading real PNG demo media into MinIO (`S3_ENDPOINT`) so URLs return HTTP 200.
pub async fn run_f6(pool: &PgPool, tctx: &SeedTenantContext, demo_password: &str) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let uid = tctx.owner_id;
    let outlet_id = tctx.out_pusat_id;
    let seed_pw = demo_password.to_owned();

    let s3 = SeedS3Config::from_env()?;
    let logo_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f601").unwrap();
    let qris_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f602").unwrap();
    let logo_key = format!("public/{tid}/{logo_id}.png");
    let qris_key = format!("public/{tid}/{qris_id}.png");

    s3.put_public_object(&logo_key, "image/png", &build_demo_logo_png()).await?;
    s3.put_public_object(&qris_key, "image/png", &build_demo_qris_png()).await?;
    let logo_url = s3.public_url(&logo_key);
    let qris_url = s3.public_url(&qris_key);
    let bucket_name = s3.public_bucket.clone();

    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        // 1. Public logo & static QRIS media records (heal any stale placeholder URL idempotently)
        sqlx::query(
            "INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type) \
             VALUES ($1,$2,'TENANT_LOGO'::public_media_kind,$3,$4,$5,'image/png') \
             ON CONFLICT (id) DO UPDATE SET storage_bucket=EXCLUDED.storage_bucket, public_url=EXCLUDED.public_url",
        )
        .bind(logo_id)
        .bind(tid)
        .bind(&bucket_name)
        .bind(&logo_key)
        .bind(&logo_url)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type) \
             VALUES ($1,$2,'STATIC_QRIS'::public_media_kind,$3,$4,$5,'image/png') \
             ON CONFLICT (id) DO UPDATE SET storage_bucket=EXCLUDED.storage_bucket, public_url=EXCLUDED.public_url",
        )
        .bind(qris_id)
        .bind(tid)
        .bind(&bucket_name)
        .bind(&qris_key)
        .bind(&qris_url)
        .execute(&mut *tx)
        .await?;

        // 2. Link static QRIS & demo bank account details for Day-1 instant checkout
        sqlx::query(
            "UPDATE payment_methods SET static_qris_asset_id=$2, requires_manual_verification=TRUE, updated_at=NOW() \
             WHERE tenant_id=$1 AND code='QRIS' AND deleted_at IS NULL",
        )
        .bind(tid)
        .bind(qris_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE payment_methods SET account_number='1234567890', account_holder='Oven Ibu Bakery Demo', \
                    requires_manual_verification=TRUE, updated_at=NOW() \
             WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL",
        )
        .bind(tid)
        .execute(&mut *tx)
        .await?;

        // 3. Ensure 2 active delivery zones exist
        let zone_rows = [
            ("01960000-0000-7000-8000-00000000f611", "Bandung Kota", "10.00", "15000.0000"),
            ("01960000-0000-7000-8000-00000000f612", "Bandung Raya / Cimahi", "25.00", "25000.0000"),
        ];
        for (zid_s, name, dist, fee) in zone_rows {
            let zid = Uuid::parse_str(zid_s).unwrap();
            let dist_d: rust_decimal::Decimal = dist.parse().unwrap();
            let fee_d: rust_decimal::Decimal = fee.parse().unwrap();
            sqlx::query(
                "INSERT INTO delivery_zones (id, tenant_id, outlet_id, name, max_distance_km, flat_fee, is_active) \
                 VALUES ($1,$2,$3,$4,$5,$6,TRUE) ON CONFLICT (id) DO NOTHING",
            )
            .bind(zid)
            .bind(tid)
            .bind(outlet_id)
            .bind(name)
            .bind(dist_d)
            .bind(fee_d)
            .execute(&mut *tx)
            .await?;
        }

        // 4. Publish all active demo products on storefront Space A
        sqlx::query(
            "UPDATE products SET is_published_storefront=TRUE, updated_at=NOW() \
             WHERE tenant_id=$1 AND deleted_at IS NULL",
        )
        .bind(tid)
        .execute(&mut *tx)
        .await?;

        // 5. Seed 1 guest tracking order with deterministic SHA-256 hash derived from SEED_DEMO_PASSWORD
        let raw_seed_tok = format!(
            "seed-guest-{}",
            hex::encode(Sha256::digest(format!("craftelist:{DEMO_GUEST_ORDER_NO}:{seed_pw}").as_bytes()))
        );
        let token_hash = hex::encode(Sha256::digest(raw_seed_tok.as_bytes()));
        let cust_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f621").unwrap();
        let ord_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f622").unwrap();
        let item_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f623").unwrap();
        let zone_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f611").unwrap();

        sqlx::query(
            "INSERT INTO tenant_customers (id, tenant_id, display_name, phone, total_orders_count) \
             VALUES ($1,$2,'Rina Pelanggan Demo','081234567890',1) ON CONFLICT (id) DO NOTHING",
        )
        .bind(cust_id)
        .bind(tid)
        .execute(&mut *tx)
        .await?;

        let variant: Option<(Uuid, String, String, rust_decimal::Decimal)> = sqlx::query_as(
            "SELECT id, sku_code, name, selling_price FROM product_variants \
             WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
        )
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((vid, sku, vname, price)) = variant {
            let subtotal = price * rust_decimal::Decimal::from(2);
            let delivery_fee = rust_decimal::Decimal::from(15000);
            let total = subtotal + delivery_fee;
            let pickup_date = Utc::now().date_naive() + Duration::days(2);
            let expires_at = Utc::now() + Duration::hours(24);

            sqlx::query(
                "INSERT INTO orders \
                    (id, tenant_id, outlet_id, customer_id, delivery_zone_id, delivery_address, \
                     order_no, tracking_token_hash, channel, order_type, fulfillment_type, status, \
                     pickup_date, reservation_expires_at, subtotal_amount, delivery_fee_amount, \
                     total_amount, idempotency_key) \
                 VALUES ($1,$2,$3,$4,$5,'Jl. Braga No. 12, Bandung',$6,$7,\
                         'STOREFRONT_WEB'::order_channel,'PRE_ORDER'::order_type,\
                         'DELIVERY'::order_fulfillment_type,'PENDING_PAYMENT'::order_status,\
                         $8,$9,$10,$11,$12,'seed-f6-web-po-001') \
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(ord_id)
            .bind(tid)
            .bind(outlet_id)
            .bind(cust_id)
            .bind(zone_id)
            .bind(DEMO_GUEST_ORDER_NO)
            .bind(&token_hash)
            .bind(pickup_date)
            .bind(expires_at)
            .bind(subtotal)
            .bind(delivery_fee)
            .bind(total)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO order_items \
                    (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
                     qty, po_quota_weight_snapshot, unit_price_snapshot, line_total) \
                 VALUES ($1,$2,$3,$4,$5,$6,2,1,$7,$8) ON CONFLICT (id) DO NOTHING",
            )
            .bind(item_id)
            .bind(tid)
            .bind(ord_id)
            .bind(vid)
            .bind(&sku)
            .bind(&vname)
            .bind(price)
            .bind(subtotal)
            .execute(&mut *tx)
            .await?;
        }

        Ok(((), tx))
    })
    .await
}
