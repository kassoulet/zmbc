//! Shared JWT authentication and CSRF protection for Worker endpoints.
//!
//! Reads JWT secret from environment variable `JWT_SECRET` (set via
//! `wrangler secret put JWT_SECRET`). In production this MUST be set.
//!
//! CSRF Protection:
//! - Double-submit cookie pattern: CSRF token in cookie + header
//! - Origin/Referer validation for same-origin requests
//! - CSRF token issued on login, validated on state-changing requests

use worker::wasm_bindgen::JsCast;
use worker::{Env, Request, Result};

/// Get the JWT signing secret from environment.
/// In production, this MUST be set via `wrangler secret put JWT_SECRET`.
/// Fails closed when missing or shorter than 32 chars (W13).
fn get_jwt_secret(env: &Env) -> Result<String> {
    let secret = env
        .secret("JWT_SECRET")
        .map(|s| s.to_string())
        .map_err(|e| worker::Error::from(format!("JWT_SECRET not configured: {}", e)))?;
    if secret.chars().count() < 32 {
        return Err(worker::Error::from("JWT_SECRET too short (min 32 chars)"));
    }
    Ok(secret)
}

/// Generate a cryptographically random CSRF token
fn generate_csrf_token() -> String {
    let mut arr = vec![0u8; 32];
    let crypto = worker::js_sys::global().unchecked_into::<worker::web_sys::Crypto>();
    crypto.get_random_values_with_u8_array(&mut arr).unwrap();
    base64url_encode(arr)
}

/// Base64URL encode (no padding)
fn base64url_encode(bytes: Vec<u8>) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    URL_SAFE_NO_PAD.encode(bytes)
}

/// CSRF token cookie name
const CSRF_COOKIE_NAME: &str = "zmbc-csrf-token";

/// Expected origins for CSRF validation (production + dev) — exact match only
fn get_allowed_origins(env: &Env) -> Vec<String> {
    let mut origins = vec![
        "https://lowres.stream".to_string(),
        "https://www.lowres.stream".to_string(),
    ];

    // Add dev origins only when ENVIRONMENT=development is explicitly
    // configured (W14: localhost must never be valid in production).
    if let Ok(environment) = env.var("ENVIRONMENT") {
        if environment.to_string() == "development" {
            if let Ok(dev_origin) = env.var("DEV_ORIGIN") {
                origins.push(dev_origin.to_string());
            }
            origins.push("http://localhost:5173".to_string());
            origins.push("http://127.0.0.1:5173".to_string());
        }
    }
    origins
}

/// Check if an origin is exactly allowed (no prefix matching)
fn is_origin_allowed(origin: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|a| a == origin)
}

/// Verify a JWT token using the secret from environment.
/// Returns the decoded payload if valid, None otherwise.
pub async fn verify_jwt(env: &Env, token: &str) -> Option<serde_json::Value> {
    // Try to verify with the configured secret
    if let Ok(payload) = verify_hmac(env, token).await {
        return Some(payload);
    }
    None
}

async fn verify_hmac(env: &Env, token: &str) -> Result<serde_json::Value, String> {
    let secret = get_jwt_secret(env).map_err(|e| e.to_string())?;

    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("invalid token format".to_string());
    }

    let header_b64 = parts[0];
    let payload_b64 = parts[1];
    let sig_b64 = parts[2];

    let global = worker::js_sys::global();
    let crypto_val = worker::js_sys::Reflect::get(&global, &"crypto".into())
        .map_err(|_| "no crypto".to_string())?;
    let crypto: worker::web_sys::Crypto = crypto_val
        .dyn_into()
        .map_err(|_| "not crypto".to_string())?;
    let subtle = crypto.subtle();

    let signing_input = format!("{}.{}", header_b64, payload_b64);
    let data = worker::js_sys::Uint8Array::from(signing_input.as_bytes());

    // W1: the verify path needs a key imported with the "verify" usage —
    // WebCrypto rejects verify() on a sign-only key (every JWT route
    // returned 401 because of this).
    let key_data = worker::js_sys::Uint8Array::from(secret.as_bytes());
    let crypto_key_promise = subtle
        .import_key_with_str(
            "raw",
            &key_data,
            "HMAC",
            false,
            &worker::js_sys::Array::of1(&"verify".into()),
        )
        .map_err(|e| format!("import key error: {:?}", e))?;
    let crypto_key = worker::wasm_bindgen_futures::JsFuture::from(crypto_key_promise)
        .await
        .map_err(|_| "import key failed".to_string())?;
    let crypto_key: worker::web_sys::CryptoKey = crypto_key
        .dyn_into()
        .map_err(|_| "not crypto key".to_string())?;

    let sig_bytes = base64url_decode(sig_b64)?;
    let sig_array = worker::js_sys::Uint8Array::from(sig_bytes.as_slice());

    let verify_promise = subtle
        .verify_with_str_and_js_u8_array_and_js_u8_array("HMAC", &crypto_key, &sig_array, &data)
        .map_err(|e| format!("verify error: {:?}", e))?;
    let valid_val = worker::wasm_bindgen_futures::JsFuture::from(verify_promise)
        .await
        .map_err(|_| "verify failed".to_string())?;
    let valid = valid_val.as_bool().unwrap_or(false);

    if !valid {
        return Err("invalid signature".to_string());
    }

    let payload_bytes = base64url_decode(payload_b64)?;
    let payload_str = String::from_utf8(payload_bytes).map_err(|_| "invalid utf8".to_string())?;
    let payload: serde_json::Value =
        serde_json::from_str(&payload_str).map_err(|_| "invalid json".to_string())?;

    // W13: `exp` is REQUIRED.
    let exp = payload
        .get("exp")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| "missing exp".to_string())?;
    let now = (worker::js_sys::Date::now() / 1000.0) as i64;
    if exp < now {
        return Err("token expired".to_string());
    }

    // W13: pin issuer/audience when present.
    if let Some(iss) = payload.get("iss").and_then(|v| v.as_str()) {
        if iss != JWT_ISSUER {
            return Err("unexpected issuer".to_string());
        }
    }
    if let Some(aud) = payload.get("aud").and_then(|v| v.as_str()) {
        if aud != JWT_AUDIENCE {
            return Err("unexpected audience".to_string());
        }
    }

    Ok(payload)
}

/// Issuer/audience pinned by this Worker (W13). Mirrors worker-ts.
const JWT_ISSUER: &str = "lowres-stream";
const JWT_AUDIENCE: &str = "lowres-stream-api";

/// W1: decode base64url WITHOUT rewriting the alphabet or padding —
/// `URL_SAFE_NO_PAD` accepts the standard `-`/`_` alphabet directly; the old
/// rewrite to `+`/`/` plus manual `=` padding made every decode fail.
fn base64url_decode(s: &str) -> Result<Vec<u8>, String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    URL_SAFE_NO_PAD
        .decode(s.as_bytes())
        .map_err(|e| e.to_string())
}

/// Verify CSRF token from request.
/// Checks both the cookie and header match, and validates Origin/Referer.
pub fn verify_csrf(env: &Env, req: &Request) -> Result<(), String> {
    // Get CSRF token from cookie
    let cookie_token = req
        .headers()
        .get("Cookie")
        .ok()
        .flatten()
        .and_then(|cookie| {
            cookie
                .split(';')
                .find(|c| c.trim().starts_with(&format!("{}=", CSRF_COOKIE_NAME)))
                .and_then(|c| c.split('=').nth(1))
                .map(|v| v.to_string())
        });

    // Get CSRF token from header
    let header_token = req.headers().get("X-CSRF-Token").ok().flatten();

    // Both must be present and match
    match (cookie_token, header_token) {
        (Some(cookie), Some(header)) if cookie == header => {}
        _ => return Err("CSRF token missing or mismatch".to_string()),
    }

    // Validate Origin/Referer headers
    verify_origin(env, req)?;

    Ok(())
}

/// Verify Origin/Referer headers against allowed origins (exact match)
fn verify_origin(env: &Env, req: &Request) -> Result<(), String> {
    let allowed = get_allowed_origins(env);

    // Check Origin header first
    if let Ok(Some(origin)) = req.headers().get("Origin") {
        if !is_origin_allowed(&origin, &allowed) {
            return Err("Invalid Origin".to_string());
        }
    }

    // Fallback to Referer
    if let Ok(Some(referer)) = req.headers().get("Referer") {
        // Referer can be a full URL, extract origin
        if let Ok(url) = worker::web_sys::Url::new(&referer) {
            let referer_origin = url.origin();
            if !is_origin_allowed(&referer_origin, &allowed) {
                return Err("Invalid Referer".to_string());
            }
        }
    }

    Ok(())
}

/// Build a Set-Cookie header for the CSRF token with secure flags
pub fn csrf_cookie_header(token: &str) -> String {
    // Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400 (24h)
    format!(
        "{}={}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400",
        CSRF_COOKIE_NAME, token
    )
}

/// Issue a new CSRF token and return the cookie header
pub fn issue_csrf_token() -> String {
    let token = generate_csrf_token();
    csrf_cookie_header(&token)
}

/// Generate a JWT token for a user
pub async fn generate_jwt(env: &Env, user_id: &str, email: &str, name: &str) -> Result<String> {
    let secret = get_jwt_secret(env).map_err(|e| e.to_string())?;

    let header = serde_json::json!({ "alg": "HS256", "typ": "JWT" });
    let now = (worker::js_sys::Date::now() / 1000.0) as i64;
    let payload = serde_json::json!({
        "sub": user_id,
        "email": email,
        "name": name,
        "iat": now,
        "exp": now + 30 * 86400, // 30 days
    });

    let header_b64 = base64url_encode(serde_json::to_vec(&header).unwrap());
    let payload_b64 = base64url_encode(serde_json::to_vec(&payload).unwrap());
    let signing_input = format!("{}.{}", header_b64, payload_b64);

    let global = worker::js_sys::global();
    let crypto_val = worker::js_sys::Reflect::get(&global, &"crypto".into())
        .map_err(|_| "no crypto".to_string())?;
    let crypto: worker::web_sys::Crypto = crypto_val
        .dyn_into()
        .map_err(|_| "not crypto".to_string())?;
    let subtle = crypto.subtle();

    let key_data = worker::js_sys::Uint8Array::from(secret.as_bytes());
    let crypto_key_promise = subtle
        .import_key_with_str(
            "raw",
            &key_data,
            "HMAC",
            false,
            &worker::js_sys::Array::of1(&"sign".into()),
        )
        .map_err(|e| format!("import key error: {:?}", e))?;
    let crypto_key = worker::wasm_bindgen_futures::JsFuture::from(crypto_key_promise)
        .await
        .map_err(|_| "import key failed".to_string())?;
    let crypto_key: worker::web_sys::CryptoKey = crypto_key
        .dyn_into()
        .map_err(|_| "not crypto key".to_string())?;

    let data = worker::js_sys::Uint8Array::from(signing_input.as_bytes());
    let sign_promise = subtle
        .sign_with_str_and_js_u8_array("HMAC", &crypto_key, &data)
        .map_err(|e| format!("sign error: {:?}", e))?;
    let sig_val = worker::wasm_bindgen_futures::JsFuture::from(sign_promise)
        .await
        .map_err(|_| "sign failed".to_string())?;
    let sig_bytes: Vec<u8> = worker::js_sys::Uint8Array::new(&sig_val).to_vec();
    let sig_b64 = base64url_encode(sig_bytes);

    Ok(format!("{}.{}.{}", header_b64, payload_b64, sig_b64))
}
