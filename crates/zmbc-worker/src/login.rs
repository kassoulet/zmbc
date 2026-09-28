//! POST /api/auth/register — register new user with email/password.
//! POST /api/auth/login — email/password login, returns JWT + sets CSRF cookie.
//! POST /api/auth/logout — clears session (client-side token removal).

use argon2::password_hash::{rand_core::OsRng, SaltString};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Request, Response, Result, RouteContext};

use crate::auth::{generate_jwt, issue_csrf_token};
use crate::json_response;

/// Register request body
#[derive(Debug, Deserialize)]
struct RegisterRequest {
    email: String,
    password: String,
    name: String,
}

/// Login request body
#[derive(Debug, Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

/// Auth response body
#[derive(Debug, Serialize)]
struct AuthResponse {
    token: String,
    user: UserInfo,
}

#[derive(Debug, Serialize)]
struct UserInfo {
    id: String,
    email: String,
    name: String,
}

const MAX_LOGIN_ATTEMPTS_PER_HOUR: u32 = 10;
const MIN_PASSWORD_LENGTH: usize = 8;

/// Check login rate limit for an IP/email
async fn check_login_rate_limit(identifier: &str, env: &worker::Env) -> Result<bool> {
    let db = env.d1("ZMBC_D1")?;
    let now = (worker::js_sys::Date::now() / 1000.0) as i64;
    let hour_start = now - (now % 3600);

    let action = format!("login:{}", identifier);

    let result = db
        .prepare(
            "INSERT INTO rate_limits (user_id, action, window_start, count)
             VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
             RETURNING count",
        )
        .bind_refs(&[
            worker::D1Type::Text(identifier),
            worker::D1Type::Text(&action),
            worker::D1Type::Integer(hour_start as i32),
        ])?
        .first::<serde_json::Value>(None)
        .await?;

    if let Some(row) = result {
        let count = row.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        return Ok(count <= MAX_LOGIN_ATTEMPTS_PER_HOUR as i64);
    }
    Ok(true)
}

/// Hash password using Argon2id
fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.as_bytes(), &salt)
        .unwrap()
        .to_string()
}

/// Verify password against Argon2id hash
fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|ph| {
        Argon2::default()
            .verify_password(password.as_bytes(), &ph)
            .is_ok()
    })
}

/// Register new user with password hash
pub async fn register(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let body: RegisterRequest = match req.json().await {
        Ok(b) => b,
        Err(_) => return json_response(400, json!({ "error": "Invalid request body" })),
    };

    let email = body.email.to_lowercase().trim().to_string();
    let password = body.password;
    let name = body.name.trim().to_string();

    if email.is_empty() || password.is_empty() || name.is_empty() {
        return json_response(
            400,
            json!({ "error": "Email, password, and name required" }),
        );
    }

    if password.len() < MIN_PASSWORD_LENGTH {
        return json_response(400, json!({ "error": "Password too short" }));
    }

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    // Check if user already exists
    let existing = db
        .prepare("SELECT user_id FROM users WHERE email = ?1")
        .bind_refs(&[worker::D1Type::Text(&email)])?
        .first::<serde_json::Value>(None)
        .await?;

    if existing.is_some() {
        return json_response(409, json!({ "error": "Email already registered" }));
    }

    // Hash password
    let password_hash = hash_password(&password);
    let user_id = format!("user_{}", uuid::Uuid::new_v4().simple());
    let now = (worker::js_sys::Date::now() / 1000.0) as i32;

    // Create user with password hash
    db.prepare(
        "INSERT INTO users (user_id, email, name, password_hash, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)"
    )
    .bind_refs(&[
        worker::D1Type::Text(&user_id),
        worker::D1Type::Text(&email),
        worker::D1Type::Text(&name),
        worker::D1Type::Text(&password_hash),
        worker::D1Type::Integer(now),
    ])?
    .run().await?;

    // Generate JWT
    let token = match generate_jwt(&ctx.env, &user_id, &email, &name).await {
        Ok(t) => t,
        Err(_) => return json_response(500, json!({ "error": "Token generation failed" })),
    };

    // Issue CSRF token
    let csrf_cookie = issue_csrf_token();

    let mut response = Response::from_json(&AuthResponse {
        token,
        user: UserInfo {
            id: user_id,
            email,
            name,
        },
    })?;
    response.headers_mut().set("Set-Cookie", &csrf_cookie)?;
    response
        .headers_mut()
        .set("Content-Type", "application/json")?;
    Ok(response.with_status(201))
}

pub async fn login(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let body: LoginRequest = match req.json().await {
        Ok(b) => b,
        Err(_) => return json_response(400, json!({ "error": "Invalid request body" })),
    };

    let email = body.email.to_lowercase().trim().to_string();
    let password = body.password;

    if email.is_empty() || password.is_empty() {
        return json_response(400, json!({ "error": "Email and password required" }));
    }

    if password.len() < MIN_PASSWORD_LENGTH {
        return json_response(400, json!({ "error": "Invalid credentials" }));
    }

    // Rate limit by email
    if !check_login_rate_limit(&email, &ctx.env)
        .await
        .unwrap_or(false)
    {
        return json_response(
            429,
            json!({ "error": "Too many login attempts. Try again later." }),
        );
    }

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    // Get user with password hash
    let user = db
        .prepare("SELECT user_id, email, name, password_hash FROM users WHERE email = ?1")
        .bind_refs(&[worker::D1Type::Text(&email)])?
        .first::<serde_json::Value>(None)
        .await?;

    let user = match user {
        Some(u) => u,
        None => return json_response(401, json!({ "error": "Invalid credentials" })),
    };

    let password_hash = user
        .get("password_hash")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if password_hash.is_empty() || !verify_password(&password, password_hash) {
        return json_response(401, json!({ "error": "Invalid credentials" }));
    }

    let user_id = user
        .get("user_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let user_email = user
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let user_name = user
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Generate JWT
    let token = match generate_jwt(&ctx.env, &user_id, &user_email, &user_name).await {
        Ok(t) => t,
        Err(_) => return json_response(500, json!({ "error": "Token generation failed" })),
    };

    // Issue CSRF token
    let csrf_cookie = issue_csrf_token();

    let mut response = Response::from_json(&AuthResponse {
        token,
        user: UserInfo {
            id: user_id,
            email: user_email,
            name: user_name,
        },
    })?;
    response.headers_mut().set("Set-Cookie", &csrf_cookie)?;
    response
        .headers_mut()
        .set("Content-Type", "application/json")?;
    Ok(response.with_status(200))
}

pub async fn logout(_req: Request, _ctx: RouteContext<()>) -> Result<Response> {
    json_response(200, json!({ "ok": true }))
}
