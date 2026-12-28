use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::error::AppResult;

use crate::f1_f2::SeedTenantContext;
use crate::s3_seed_upload::{build_demo_logo_png, build_demo_qris_png, SeedS3Config};

pub const DEMO_GUEST_ORDER_NO: &str = "SEED-WEB-PO-001";

const HERO_BANNER_JPG: &[u8] = include_bytes!("assets/hero_banner.jpg");
const BROWNIES_JPG: &[u8] = include_bytes!("assets/brownies_citra.jpg");
const ROTI_SOBEK_JPG: &[u8] = include_bytes!("assets/roti_sobek_keju.jpg");
const CROISSANT_JPG: &[u8] = include_bytes!("assets/croissant_butter.jpg");
const CHIFFON_JPG: &[u8] = include_bytes!("assets/chiffon_pandan.jpg");
const ROTI_TAWAR_JPG: &[u8] = include_bytes!("assets/roti_tawar_gandum.jpg");

fn default_bakery_hours() -> serde_json::Value {
    serde_json::json!({
        "mon": { "enabled": true, "open": "08:00", "close": "20:00" },
        "tue": { "enabled": true, "open": "08:00", "close": "20:00" },
        "wed": { "enabled": true, "open": "08:00", "close": "20:00" },
        "thu": { "enabled": true, "open": "08:00", "close": "20:00" },
        "fri": { "enabled": true, "open": "08:00", "close": "20:00" },
        "sat": { "enabled": true, "open": "08:00", "close": "21:00" },
        "sun": { "enabled": true, "open": "09:00", "close": "18:00" }
    })
}

struct SeedMediaAsset<'a> {
    asset_id: Uuid,
    media_kind: &'a str,
    ext: &'a str,
    mime: &'a str,
    title: &'a str,
    bytes: &'a [u8],
}

async fn upload_and_upsert_media(
    s3: &SeedS3Config,
    tid: Uuid,
    asset: SeedMediaAsset<'_>,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> AppResult<String> {
    let key = format!("public/{tid}/{}.{}", asset.asset_id, asset.ext);
    s3.put_public_object(&key, asset.mime, asset.bytes).await?;
    let url = s3.public_url(&key);
    sqlx::query(
        "INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type, size_bytes, title) \
         VALUES ($1,$2,$3::public_media_kind,$4,$5,$6,$7,$8,$9) \
         ON CONFLICT (id) DO UPDATE SET storage_bucket=EXCLUDED.storage_bucket, object_key=EXCLUDED.object_key, \
           public_url=EXCLUDED.public_url, mime_type=EXCLUDED.mime_type, size_bytes=EXCLUDED.size_bytes, title=EXCLUDED.title",
    )
    .bind(asset.asset_id)
    .bind(tid)
    .bind(asset.media_kind)
    .bind(&s3.public_bucket)
    .bind(&key)
    .bind(&url)
    .bind(asset.mime)
    .bind(asset.bytes.len() as i64)
    .bind(asset.title)
    .execute(&mut **tx)
    .await?;
    Ok(url)
}

/// Seeds Task 5f (PRD-F-11 / PRD-F-12) Space A storefront demo data idempotently,
/// uploading real bakery photography + branding + operating hours + opt-in directory.
pub async fn run_f6(pool: &PgPool, tctx: &SeedTenantContext, demo_password: &str) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let uid = tctx.owner_id;
    let outlet_id = tctx.out_pusat_id;
    let seed_pw = demo_password.to_owned();
    let s3 = SeedS3Config::from_env()?;

    let logo_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f601").unwrap();
    let qris_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f602").unwrap();
    let banner_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f603").unwrap();
    let img_brownies = Uuid::parse_str("01960000-0000-7000-8000-00000000f631").unwrap();
    let img_roti_sobek = Uuid::parse_str("01960000-0000-7000-8000-00000000f632").unwrap();
    let img_croissant = Uuid::parse_str("01960000-0000-7000-8000-00000000f633").unwrap();
    let img_chiffon = Uuid::parse_str("01960000-0000-7000-8000-00000000f634").unwrap();
    let logo_bytes = build_demo_logo_png();
    let qris_bytes = build_demo_qris_png();
    let s3_oven = s3.clone();
    let hours_json = default_bakery_hours();

    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        upload_and_upsert_media(&s3_oven, tid, SeedMediaAsset { asset_id: logo_id, media_kind: "TENANT_LOGO", ext: "png", mime: "image/png", title: "Logo Oven Ibu Bakery", bytes: &logo_bytes }, &mut tx).await?;
        upload_and_upsert_media(&s3_oven, tid, SeedMediaAsset { asset_id: qris_id, media_kind: "STATIC_QRIS", ext: "png", mime: "image/png", title: "QRIS Statis Oven Ibu", bytes: &qris_bytes }, &mut tx).await?;
        upload_and_upsert_media(&s3_oven, tid, SeedMediaAsset { asset_id: banner_id, media_kind: "STOREFRONT_BANNER", ext: "jpg", mime: "image/jpeg", title: "Hero Banner Oven Ibu Bakery", bytes: HERO_BANNER_JPG }, &mut tx).await?;

        // Attach photorealistic product images for oven-ibu catalog
        let prod_imgs = [
            ("bcg-reg", img_brownies, "Foto Brownies Citra Reguler", BROWNIES_JPG),
            ("roti-sobek-keju", img_roti_sobek, "Foto Roti Sobek Keju Lumer", ROTI_SOBEK_JPG),
            ("croissant-butter", img_croissant, "Foto Croissant Butter Artisanal", CROISSANT_JPG),
            ("chiffon-pandan", img_chiffon, "Foto Chiffon Cake Pandan", CHIFFON_JPG),
        ];
        for (pslug, aid, title, bytes) in prod_imgs {
            upload_and_upsert_media(&s3_oven, tid, SeedMediaAsset { asset_id: aid, media_kind: "PRODUCT_IMAGE", ext: "jpg", mime: "image/jpeg", title, bytes }, &mut tx).await?;
            sqlx::query(
                "UPDATE products SET image_asset_id=$3, is_published_storefront=TRUE, updated_at=NOW() \
                 WHERE tenant_id=$1 AND slug=$2 AND deleted_at IS NULL",
            )
            .bind(tid)
            .bind(pslug)
            .bind(aid)
            .execute(&mut *tx)
            .await?;
        }

        // Update Oven Ibu editorial branding & contact info
        sqlx::query(
            "UPDATE tenants SET \
               logo_asset_id=$2, hero_banner_asset_id=$3, \
               tagline='Dipanggang hangat setiap pagi dengan mentega asli & bahan pilihan tanpa pengawet.', \
               story_html='<p>Berawal dari dapur rumahan di Bandung, <strong>Oven Ibu Bakery</strong> meracik roti sobek, croissant berlapis, dan brownies fudgy dalam batch kecil setiap hari agar tiba hangat di meja Anda.</p><p>Pesan langsung melalui katalog resmi ini untuk pengambilan di cabang atau kurir lokal terjadwal tanpa biaya platform tambahan.</p>', \
               brand_primary_color='#9A4B26', display_font_key='FRAUNCES', \
               whatsapp_number='6281220001122', instagram_handle='ovenibubakery', \
               updated_at=NOW() \
             WHERE id=$1",
        )
        .bind(tid)
        .bind(logo_id)
        .bind(banner_id)
        .execute(&mut *tx)
        .await?;

        // Enable directory opt-in, realistic operating hours & outlet WhatsApp
        sqlx::query(
            "UPDATE outlets SET directory_opt_in=TRUE, operating_hours_json=$2, \
               whatsapp_number='6281220001122', po_cutoff_time=COALESCE(po_cutoff_time, '15:00'::time), \
               updated_at=NOW() \
             WHERE tenant_id=$1 AND deleted_at IS NULL",
        )
        .bind(tid)
        .bind(&hours_json)
        .execute(&mut *tx)
        .await?;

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
            .bind(zid).bind(tid).bind(outlet_id).bind(name).bind(dist_d).bind(fee_d)
            .execute(&mut *tx).await?;
        }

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
        .bind(cust_id).bind(tid).execute(&mut *tx).await?;

        let variant: Option<(Uuid, String, String, rust_decimal::Decimal)> = sqlx::query_as(
            "SELECT id, sku_code, name, selling_price FROM product_variants \
             WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
        )
        .bind(tid).fetch_optional(&mut *tx).await?;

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
            .bind(ord_id).bind(tid).bind(outlet_id).bind(cust_id).bind(zone_id)
            .bind(DEMO_GUEST_ORDER_NO).bind(&token_hash).bind(pickup_date).bind(expires_at)
            .bind(subtotal).bind(delivery_fee).bind(total)
            .execute(&mut *tx).await?;

            sqlx::query(
                "INSERT INTO order_items \
                    (id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot, \
                     qty, po_quota_weight_snapshot, unit_price_snapshot, line_total) \
                 VALUES ($1,$2,$3,$4,$5,$6,2,1,$7,$8) ON CONFLICT (id) DO NOTHING",
            )
            .bind(item_id).bind(tid).bind(ord_id).bind(vid).bind(&sku).bind(&vname)
            .bind(price).bind(subtotal)
            .execute(&mut *tx).await?;
        }
        Ok(((), tx))
    })
    .await?;

    // Seed Roti Nusantara storefront branding, hours, opt-in & product photo
    let roti_row: Option<(Uuid, Uuid)> = with_auth_tx(pool, |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT id, owner_user_id FROM tenants WHERE slug='roti-nusantara' AND deleted_at IS NULL LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        Ok((r, tx))
    })
    .await?;
    if let Some((rtid, rowner)) = roti_row {
        let r_img_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f641").unwrap();
        let r_banner_id = Uuid::parse_str("01960000-0000-7000-8000-00000000f642").unwrap();
        let r_hours = default_bakery_hours();
        with_tenant_tx(pool, rtid, rowner, move |mut tx| async move {
            upload_and_upsert_media(&s3, rtid, SeedMediaAsset { asset_id: r_img_id, media_kind: "PRODUCT_IMAGE", ext: "jpg", mime: "image/jpeg", title: "Foto Roti Tawar Gandum", bytes: ROTI_TAWAR_JPG }, &mut tx).await?;
            upload_and_upsert_media(&s3, rtid, SeedMediaAsset { asset_id: r_banner_id, media_kind: "STOREFRONT_BANNER", ext: "jpg", mime: "image/jpeg", title: "Hero Banner Roti Nusantara", bytes: ROTI_TAWAR_JPG }, &mut tx).await?;
            sqlx::query(
                "UPDATE products SET image_asset_id=$2, is_published_storefront=TRUE, updated_at=NOW() \
                 WHERE tenant_id=$1 AND slug='roti-tawar-gandum' AND deleted_at IS NULL",
            )
            .bind(rtid).bind(r_img_id).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE tenants SET hero_banner_asset_id=$2, \
                   tagline='Roti gandum utuh & artisan sourdough dari jantung Kemang.', \
                   brand_primary_color='#6B4423', display_font_key='LORA', whatsapp_number='6281299990088', \
                   instagram_handle='rotinusantara.id', updated_at=NOW() WHERE id=$1",
            )
            .bind(rtid).bind(r_banner_id).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE outlets SET directory_opt_in=TRUE, operating_hours_json=$2, \
                   whatsapp_number='6281299990088', po_cutoff_time=COALESCE(po_cutoff_time, '14:00'::time), \
                   updated_at=NOW() WHERE tenant_id=$1 AND deleted_at IS NULL",
            )
            .bind(rtid).bind(&r_hours).execute(&mut *tx).await?;
            Ok(((), tx))
        })
        .await?;
    }

    Ok(())
}
