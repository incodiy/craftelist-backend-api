use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use craftelist_api::error::{AppError, AppResult};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct SeedS3Config {
    pub endpoint: String,
    pub public_endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    pub public_bucket: String,
}

impl SeedS3Config {
    pub fn from_env() -> AppResult<Self> {
        let req = |k: &str| -> AppResult<String> {
            let v = std::env::var(k).unwrap_or_default().trim().to_owned();
            if v.is_empty() {
                return Err(AppError::validation(
                    k,
                    format!("Environment variable wajib belum diisi untuk upload seed media: {k}"),
                ));
            }
            Ok(v)
        };
        Ok(Self {
            endpoint: req("S3_ENDPOINT")?.trim_end_matches('/').to_owned(),
            public_endpoint: req("S3_PUBLIC_ENDPOINT")?.trim_end_matches('/').to_owned(),
            region: std::env::var("S3_REGION")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "us-east-1".to_owned()),
            access_key: req("S3_ACCESS_KEY")?,
            secret_key: req("S3_SECRET_KEY")?,
            public_bucket: req("S3_PUBLIC_MEDIA_BUCKET")?,
        })
    }

    pub fn public_url(&self, object_key: &str) -> String {
        format!(
            "{}/{}/{}",
            self.public_endpoint,
            self.public_bucket,
            object_key.trim_start_matches('/')
        )
    }

    /// Uploads raw bytes via HTTP/1.1 PUT signed with AWS Signature V4 against `S3_ENDPOINT`.
    pub async fn put_public_object(
        &self,
        object_key: &str,
        content_type: &str,
        body: &[u8],
    ) -> AppResult<()> {
        let stripped = self
            .endpoint
            .strip_prefix("http://")
            .ok_or_else(|| AppError::Internal("Seed S3 upload requires http:// S3_ENDPOINT".to_owned()))?;
        let host_header = stripped.split('/').next().unwrap_or(stripped);
        let addr = if host_header.contains(':') {
            host_header.to_owned()
        } else {
            format!("{host_header}:80")
        };

        let uri = format!("/{}/{}", self.public_bucket, object_key.trim_start_matches('/'));
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let payload_hash = hex::encode(Sha256::digest(body));

        let canonical_headers = format!(
            "content-type:{content_type}\nhost:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
        );
        let signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date";
        let canonical_req = format!(
            "PUT\n{uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical_req.as_bytes()))
        );
        let k_date = hmac_sha256(format!("AWS4{}", self.secret_key).as_bytes(), date_stamp.as_bytes())?;
        let k_region = hmac_sha256(&k_date, self.region.as_bytes())?;
        let k_service = hmac_sha256(&k_region, b"s3")?;
        let k_sign = hmac_sha256(&k_service, b"aws4_request")?;
        let sig = hex::encode(hmac_sha256(&k_sign, string_to_sign.as_bytes())?);
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={sig}",
            self.access_key
        );

        let req_head = format!(
            "PUT {uri} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nx-amz-content-sha256: {payload_hash}\r\nx-amz-date: {amz_date}\r\nAuthorization: {auth}\r\nConnection: close\r\n\r\n",
            body.len()
        );

        let mut stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| AppError::Internal(format!("seed S3 connect {addr}: {e}")))?;
        stream
            .write_all(req_head.as_bytes())
            .await
            .map_err(|e| AppError::Internal(format!("seed S3 write header: {e}")))?;
        stream
            .write_all(body)
            .await
            .map_err(|e| AppError::Internal(format!("seed S3 write body: {e}")))?;

        let mut resp = Vec::new();
        stream
            .read_to_end(&mut resp)
            .await
            .map_err(|e| AppError::Internal(format!("seed S3 read resp: {e}")))?;
        let status_line = String::from_utf8_lossy(&resp)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
        if !status_line.contains(" 200 ") && !status_line.contains(" 201 ") && !status_line.contains(" 204 ") {
            return Err(AppError::Internal(format!(
                "seed S3 PUT {uri} failed: {status_line}"
            )));
        }
        Ok(())
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> AppResult<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| AppError::Internal(format!("hmac init: {e}")))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut crc_buf = Vec::with_capacity(4 + payload.len());
    crc_buf.extend_from_slice(kind);
    crc_buf.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
}

fn encode_rgb_png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(((width * 3 + 1) * height) as usize);
    for y in 0..height {
        raw.push(0u8);
        for x in 0..width {
            raw.extend_from_slice(&pixel(x, y));
        }
    }
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (idx, part) in chunks.iter().enumerate() {
        zlib.push(if idx + 1 == chunks.len() { 0x01 } else { 0x00 });
        let len = part.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(part);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 128);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

/// Generates a crisp 250x250 QR-style PNG placeholder for demo static QRIS display.
pub fn build_demo_qris_png() -> Vec<u8> {
    let finder = |mx: i32, my: i32, ox: i32, oy: i32| -> Option<bool> {
        let (dx, dy) = (mx - ox, my - oy);
        if !(0..7).contains(&dx) || !(0..7).contains(&dy) {
            return None;
        }
        let border = dx == 0 || dx == 6 || dy == 0 || dy == 6;
        let center = (2..=4).contains(&dx) && (2..=4).contains(&dy);
        Some(border || center)
    };
    encode_rgb_png(250, 250, |x, y| {
        let mx = (x as i32) / 10 - 2;
        let my = (y as i32) / 10 - 2;
        if !(0..21).contains(&mx) || !(0..21).contains(&my) {
            return [255, 255, 255];
        }
        let dark = finder(mx, my, 0, 0)
            .or_else(|| finder(mx, my, 14, 0))
            .or_else(|| finder(mx, my, 0, 14))
            .unwrap_or_else(|| {
                if mx == 6 || my == 6 {
                    (mx + my) % 2 == 0
                } else {
                    ((mx * 7 + my * 13 + (mx ^ my) * 5) & 1) == 0
                }
            });
        if dark { [28, 21, 16] } else { [255, 255, 255] }
    })
}

/// Generates a crisp 128x128 Warm Artisanal Bakery emblem PNG for demo tenant logo.
pub fn build_demo_logo_png() -> Vec<u8> {
    encode_rgb_png(128, 128, |x, y| {
        let dx = (x as i32) - 64;
        let dy = (y as i32) - 64;
        let r2 = dx * dx + dy * dy;
        if (34 * 34..=52 * 52).contains(&r2) {
            [200, 120, 72]
        } else if r2 < 34 * 34 {
            [250, 244, 236]
        } else {
            [36, 26, 20]
        }
    })
}
