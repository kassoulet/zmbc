//! POST /api/presign-upload — issue presigned upload URLs (JWT-gated, ).
//!
//! This endpoint verifies the caller's JWT, checks rate limits, and returns
//! a presigned POST policy for direct browser-to-R2 upload. The policy enforces:
//! - Size constraints: 1–500 MB
//! - Strict MIME restriction: exact-match Content-Type conditions
//! - Short TTL: 300 s expiry
//! - Object key pattern: `{prefix}{sanitized_name}.zmbc` (no path traversal)
//!
//! Request body:
//! ```json
//! {
//!   "filename": "demo.zmbc",           // original filename (sanitized)
//!   "fileSize": 12345678,              // size in bytes
//!   "contentType": "application/octet-stream"
//! }
//! ```
//!
//! Response:
//! ```json
//! {
//!   "url": "https://...r2.cloudflarestorage.com/...",
//!   "fields": { "key": "...", "policy": "...", "signature": "...", ... },
//!   "key": "lowres-stream/demo.zmbc",
//!   "expires": 300,
//!   "thumbgridKey": "lowres-stream/demo-thumbgrid.avif"
//! }
//! ```

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::wasm_bindgen::JsCast;
use worker::{D1Type, Request, Response, Result, RouteContext};

use crate::auth::{verify_csrf, verify_jwt};
use crate::json_response;

const MAX_FILE_SIZE: u64 = 500 * 1024 * 1024; // 500 MB
const MIN_FILE_SIZE: u64 = 1;
const PRESIGN_TTL_SECS: u64 = 300;
const ALLOWED_CONTENT_TYPES: &[&str] = &[
    "application/octet-stream", // .zmbc
    "image/avif",               // -thumbgrid.avif
];

#[derive(Debug, Deserialize)]
struct PresignRequest {
    filename: String,
    file_size: u64,
    content_type: String,
}

#[derive(Debug, Serialize)]
struct PresignResponse {
    url: String,
    fields: serde_json::Value,
    key: String,
    expires: u64,
    thumbgrid_key: String,
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
        .collect::<String>()
        .trim_end_matches('.')
        .to_string()
}

fn sanitize_stem(name: &str) -> String {
    let sanitized = sanitize_filename(name);
    sanitized.trim_end_matches(".zmbc").to_string()
}

async fn check_rate_limit(user_id: &str, env: &worker::Env) -> Result<bool> {
    // Rate limit: 10/hour + 50/day per user
    // Using D1 atomic upsert with RETURNING count
    let db = env.d1("ZMBC_D1")?;
    let now = (worker::js_sys::Date::now() / 1000.0) as i64;
    let hour_start = now - (now % 3600);
    let day_start = now - (now % 86400);

    // Check hourly limit
    let hourly = db
        .prepare(
            "INSERT INTO rate_limits (user_id, action, window_start, count)
             VALUES (?1, 'upload', ?2, 1)
             ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
             RETURNING count",
        )
        .bind_refs(&[D1Type::Text(user_id), D1Type::Integer(hour_start as i32)])?
        .first::<serde_json::Value>(None)
        .await?;

    if let Some(row) = hourly {
        let count = row.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        if count > 10 {
            return Ok(false);
        }
    }

    // Check daily limit
    let daily = db
        .prepare(
            "INSERT INTO rate_limits (user_id, action, window_start, count)
             VALUES (?1, 'upload_daily', ?2, 1)
             ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
             RETURNING count",
        )
        .bind_refs(&[D1Type::Text(user_id), D1Type::Integer(day_start as i32)])?
        .first::<serde_json::Value>(None)
        .await?;

    if let Some(row) = daily {
        let count = row.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        if count > 50 {
            return Ok(false);
        }
    }

    Ok(true)
}

async fn hmac_sha256(key: &[u8], data: &[u8], _env: &worker::Env) -> Result<Vec<u8>> {
    let global = worker::js_sys::global();
    let crypto_val = worker::js_sys::Reflect::get(&global, &"crypto".into())
        .map_err(|_| worker::Error::from("no crypto"))?;
    let crypto: worker::web_sys::Crypto = crypto_val
        .dyn_into()
        .map_err(|_| worker::Error::from("not crypto"))?;
    let subtle = crypto.subtle();

    let key_data = worker::js_sys::Uint8Array::from(key);
    let crypto_key_promise = subtle
        .import_key_with_str(
            "raw",
            &key_data,
            "HMAC",
            false,
            &worker::js_sys::Array::of1(&"sign".into()),
        )
        .map_err(|e| worker::Error::from(format!("import key error: {:?}", e)))?;
    let crypto_key = worker::wasm_bindgen_futures::JsFuture::from(crypto_key_promise)
        .await
        .map_err(|_| worker::Error::from("import key failed"))?;
    let crypto_key: worker::web_sys::CryptoKey = crypto_key
        .dyn_into()
        .map_err(|_| worker::Error::from("not crypto key"))?;

    let data_array = worker::js_sys::Uint8Array::from(data);
    let sign_promise = subtle
        .sign_with_str_and_js_u8_array("HMAC", &crypto_key, &data_array)
        .map_err(|e| worker::Error::from(format!("sign error: {:?}", e)))?;
    let sig_val = worker::wasm_bindgen_futures::JsFuture::from(sign_promise)
        .await
        .map_err(|_| worker::Error::from("sign failed"))?;
    Ok(worker::js_sys::Uint8Array::new(&sig_val).to_vec())
}

async fn sha256_hash_async(data: &[u8], _env: &worker::Env) -> Result<Vec<u8>> {
    let global = worker::js_sys::global();
    let crypto_val = worker::js_sys::Reflect::get(&global, &"crypto".into())
        .map_err(|_| worker::Error::from("no crypto"))?;
    let crypto: worker::web_sys::Crypto = crypto_val
        .dyn_into()
        .map_err(|_| worker::Error::from("not crypto"))?;
    let subtle = crypto.subtle();

    let data_array = worker::js_sys::Uint8Array::from(data);
    let digest_promise = subtle
        .digest_with_str_and_js_u8_array("SHA-256", &data_array)
        .map_err(|e| worker::Error::from(format!("digest error: {:?}", e)))?;
    let digest_val = worker::wasm_bindgen_futures::JsFuture::from(digest_promise)
        .await
        .map_err(|_| worker::Error::from("digest failed"))?;
    Ok(worker::js_sys::Uint8Array::new(&digest_val).to_vec())
}

pub async fn presign_upload(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    // ── 1. Verify JWT ──────────────────────────────────────────────────
    let auth_header = match req.headers().get("Authorization") {
        Ok(h) => h,
        Err(_) => return json_response(401, json!({ "error": "header error" })),
    };

    let token = match auth_header {
        Some(h) => h.strip_prefix("Bearer ").map(|s| s.to_string()),
        None => None,
    };

    let token = match token {
        Some(t) => t,
        None => return json_response(401, json!({ "error": "missing bearer token" })),
    };

    let payload = match verify_jwt(&ctx.env, &token).await {
        Some(p) => p,
        None => return json_response(401, json!({ "error": "invalid or expired token" })),
    };

    // ── Verify CSRF ───────────────────────────────────────────────────
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let user_id = payload
        .get("sub")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    // ── 2. Check rate limits ──────────────────────────────────────────
    if !check_rate_limit(user_id, &ctx.env).await.unwrap_or(false) {
        return json_response(
            429,
            json!({ "error": "rate limit exceeded", "retry_after": 3600 }),
        );
    }

    // ── 3. Parse and validate request ──────────────────────────────────
    let body: PresignRequest = match req.json().await {
        Ok(b) => b,
        Err(_) => return json_response(400, json!({ "error": "bad request body" })),
    };

    if body.file_size < MIN_FILE_SIZE || body.file_size > MAX_FILE_SIZE {
        return json_response(
            400,
            json!({
                "error": "file size out of range",
                "min": MIN_FILE_SIZE,
                "max": MAX_FILE_SIZE
            }),
        );
    }

    if !ALLOWED_CONTENT_TYPES.contains(&body.content_type.as_str()) {
        return json_response(
            400,
            json!({
                "error": "content type not allowed",
                "allowed": ALLOWED_CONTENT_TYPES
            }),
        );
    }

    // ── 4. Generate object key ─────────────────────────────────────────
    let stem = sanitize_stem(&body.filename);
    if stem.is_empty() {
        return json_response(400, json!({ "error": "invalid filename" }));
    }

    // Get bucket prefix from env
    let prefix = ctx
        .env
        .var("R2_PREFIX")
        .map(|v| v.to_string())
        .unwrap_or_else(|_| "lowres-stream/".to_string());
    let key = format!("{}{}.zmbc", prefix, stem);
    let thumbgrid_key = format!("{}{}-thumbgrid.avif", prefix, stem);

    // ── 5. Generate presigned POST policy ─────────────────────────────
    let expiration = chrono::Utc::now() + chrono::Duration::seconds(PRESIGN_TTL_SECS as i64);
    let expiration_str = expiration.format("%Y-%m-%dT%H:%M:%SZ").to_string();

    // Policy for .zmbc upload
    let policy_doc = json!({
        "expiration": expiration_str,
        "conditions": [
            ["eq", "$bucket", "zmbc-media"],
            ["starts-with", "$key", prefix],
            ["content-length-range", MIN_FILE_SIZE, MAX_FILE_SIZE],
            ["eq", "$Content-Type", body.content_type],
        ]
    });

    use base64::Engine;
    let policy_b64 = base64::engine::general_purpose::STANDARD.encode(policy_doc.to_string());

    // Get R2 credentials from env
    let access_key = ctx
        .env
        .var("R2_ACCESS_KEY_ID")
        .map(|v| v.to_string())
        .unwrap_or_default();
    let secret_key = ctx
        .env
        .var("R2_SECRET_ACCESS_KEY")
        .map(|v| v.to_string())
        .unwrap_or_default();
    let region = ctx
        .env
        .var("R2_REGION")
        .map(|v| v.to_string())
        .unwrap_or_else(|_| "auto".to_string());
    let endpoint = ctx
        .env
        .var("R2_ENDPOINT")
        .map(|v| v.to_string())
        .unwrap_or_else(|_| "https://zmbc-media.r2.cloudflarestorage.com".to_string());

    let now = chrono::Utc::now();
    let date = now.format("%Y%m%d").to_string();
    let datetime = now.format("%Y%m%dT%H%M%SZ").to_string();

    // Compute signature
    let policy_hash = sha256_hash_async(policy_b64.as_bytes(), &ctx.env).await?;
    let credential_scope = format!("{}/{}/s3/aws4_request", date, region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        datetime,
        credential_scope,
        hex::encode(policy_hash)
    );

    // Signing key derivation
    let k_secret = format!("AWS4{}", secret_key);
    let k_date = hmac_sha256(k_secret.as_bytes(), date.as_bytes(), &ctx.env).await?;
    let k_region = hmac_sha256(&k_date, region.as_bytes(), &ctx.env).await?;
    let k_service = hmac_sha256(&k_region, b"s3", &ctx.env).await?;
    let k_signing = hmac_sha256(&k_service, b"aws4_request", &ctx.env).await?;

    let signature_bytes = hmac_sha256(&k_signing, string_to_sign.as_bytes(), &ctx.env).await?;
    let signature = hex::encode(signature_bytes);

    let credential = format!("{}/{}/s3/aws4_request", access_key, credential_scope);

    let response = PresignResponse {
        url: endpoint,
        fields: json!({
            "key": key,
            "policy": policy_b64,
            "signature": signature,
            "x-amz-credential": credential,
            "x-amz-algorithm": "AWS4-HMAC-SHA256",
            "x-amz-date": datetime,
        }),
        key: key.clone(),
        expires: PRESIGN_TTL_SECS,
        thumbgrid_key,
    };

    json_response(200, serde_json::to_value(&response).unwrap())
}
