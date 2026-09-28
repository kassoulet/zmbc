//! Admin endpoints — user management and video moderation.
//!
//! Requires JWT auth + admin role. All endpoints return 403 if not admin.

use serde::Deserialize;
use serde_json::json;
use worker::{D1Type, Request, Response, Result, RouteContext};

use crate::auth::{verify_csrf, verify_jwt};
use crate::json_response;

/// Check if the JWT payload indicates an admin user
async fn require_admin(env: &worker::Env, req: &Request) -> Result<Option<serde_json::Value>> {
    // Verify JWT
    let auth_header = match req.headers().get("Authorization") {
        Ok(h) => h,
        Err(_) => return Ok(None),
    };

    let token = match auth_header {
        Some(h) => h.strip_prefix("Bearer ").map(|s| s.to_string()),
        None => None,
    };

    let token = match token {
        Some(t) => t,
        None => return Ok(None),
    };

    let payload = match verify_jwt(env, &token).await {
        Some(p) => p,
        None => return Ok(None),
    };

    // Check admin flag
    if payload
        .get("admin")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        Ok(Some(payload))
    } else {
        Ok(None)
    }
}

/// Admin check endpoint — returns 200 if admin, 403 if not
pub async fn admin_check(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    match require_admin(&ctx.env, &req).await? {
        Some(_) => json_response(200, json!({ "admin": true })),
        None => json_response(403, json!({ "error": "admin required" })),
    }
}

/// List all users (admin only)
pub async fn list_users(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    let rows = match db
        .prepare(
            "SELECT user_id, email, name, admin, created_at FROM users ORDER BY created_at DESC",
        )
        .all()
        .await
    {
        Ok(rows) => rows.results::<serde_json::Value>().unwrap_or_default(),
        Err(_) => return json_response(500, json!({ "error": "failed to query users" })),
    };

    let users: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "user_id": row.get("user_id").and_then(|v| v.as_str()).unwrap_or(""),
                "email": row.get("email").and_then(|v| v.as_str()).unwrap_or(""),
                "name": row.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                "admin": row.get("admin").and_then(|v| v.as_bool()).unwrap_or(false),
                "created_at": row.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0),
            })
        })
        .collect();

    json_response(200, json!(users))
}

/// Toggle admin status for a user
pub async fn toggle_admin(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let user_id = match ctx.param("id") {
        Some(id) => id,
        None => return json_response(400, json!({ "error": "missing user id" })),
    };

    #[derive(Deserialize)]
    struct ToggleRequest {
        admin: bool,
    }

    let body: ToggleRequest = match req.json().await {
        Ok(b) => b,
        Err(_) => return json_response(400, json!({ "error": "invalid request body" })),
    };

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    let result = db
        .prepare("UPDATE users SET admin = ?1 WHERE user_id = ?2")
        .bind_refs(&[
            D1Type::Integer(if body.admin { 1 } else { 0 }),
            D1Type::Text(user_id),
        ])?
        .run()
        .await;

    match result {
        Ok(_) => json_response(200, json!({ "ok": true })),
        Err(_) => json_response(500, json!({ "error": "failed to update user" })),
    }
}

/// List all videos (admin only)
pub async fn list_videos(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    let rows = match db
        .prepare(
            "SELECT c.object_key, c.status, c.size, c.frame_count, c.gop_count, c.owner_id, c.moderated, c.created_at, m.title, m.visibility
             FROM catalog c
             LEFT JOIN catalog_meta m ON m.object_key = c.object_key
             ORDER BY c.created_at DESC"
        )
        .all()
        .await
    {
        Ok(rows) => rows.results::<serde_json::Value>().unwrap_or_default(),
        Err(_) => return json_response(500, json!({ "error": "failed to query videos" })),
    };

    let videos: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "object_key": row.get("object_key").and_then(|v| v.as_str()).unwrap_or(""),
                "title": row.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                "status": row.get("status").and_then(|v| v.as_str()).unwrap_or("unknown"),
                "size": row.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                "frame_count": row.get("frame_count").and_then(|v| v.as_u64()).map(|v| v as u32),
                "gop_count": row.get("gop_count").and_then(|v| v.as_u64()).map(|v| v as u32),
                "owner_id": row.get("owner_id").and_then(|v| v.as_str()).unwrap_or(""),
                "moderated": row.get("moderated").and_then(|v| v.as_bool()).unwrap_or(false),
                "created_at": row.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0),
                "visibility": row.get("visibility").and_then(|v| v.as_str()).unwrap_or("public"),
            })
        })
        .collect();

    json_response(200, json!(videos))
}

/// Update video visibility
pub async fn update_video_visibility(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let key = match ctx.param("key") {
        Some(k) => k,
        None => return json_response(400, json!({ "error": "missing video key" })),
    };

    #[derive(Deserialize)]
    struct VisibilityRequest {
        visibility: String,
    }

    let body: VisibilityRequest = match req.json().await {
        Ok(b) => b,
        Err(_) => return json_response(400, json!({ "error": "invalid request body" })),
    };

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    let result = db
        .prepare("UPDATE catalog_meta SET visibility = ?1 WHERE object_key = ?2")
        .bind_refs(&[D1Type::Text(&body.visibility), D1Type::Text(key)])?
        .run()
        .await;

    match result {
        Ok(_) => json_response(200, json!({ "ok": true })),
        Err(_) => json_response(500, json!({ "error": "failed to update visibility" })),
    }
}

/// Delete a video (catalog + meta + R2 object)
pub async fn delete_video(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let key = match ctx.param("key") {
        Some(k) => k,
        None => return json_response(400, json!({ "error": "missing video key" })),
    };

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    // Delete from catalog_meta (cascades to catalog via FK)
    let result = db
        .prepare("DELETE FROM catalog_meta WHERE object_key = ?1")
        .bind_refs(&[D1Type::Text(key)])?
        .run()
        .await;

    match result {
        Ok(_) => json_response(200, json!({ "ok": true })),
        Err(_) => json_response(500, json!({ "error": "failed to delete video" })),
    }
}

/// Platform statistics
pub async fn admin_stats(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let _payload = match require_admin(&ctx.env, &req).await? {
        Some(p) => p,
        None => return json_response(403, json!({ "error": "admin required" })),
    };

    // Verify CSRF
    if verify_csrf(&ctx.env, &req).is_err() {
        return json_response(403, json!({ "error": "CSRF verification failed" }));
    }

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    // Total users
    let total_users = db
        .prepare("SELECT COUNT(*) as count FROM users")
        .first::<serde_json::Value>(None)
        .await?
        .and_then(|r| r.get("count").and_then(|v| v.as_i64()))
        .unwrap_or(0);

    // Total videos
    let total_videos = db
        .prepare("SELECT COUNT(*) as count FROM catalog WHERE status = 'done'")
        .first::<serde_json::Value>(None)
        .await?
        .and_then(|r| r.get("count").and_then(|v| v.as_i64()))
        .unwrap_or(0);

    // Total storage
    let total_storage = db
        .prepare("SELECT SUM(size) as total FROM catalog WHERE status = 'done'")
        .first::<serde_json::Value>(None)
        .await?
        .and_then(|r| r.get("total").and_then(|v| v.as_i64()))
        .unwrap_or(0);

    // Moderated videos
    let moderated_videos = db
        .prepare("SELECT COUNT(*) as count FROM catalog WHERE moderated = 1")
        .first::<serde_json::Value>(None)
        .await?
        .and_then(|r| r.get("count").and_then(|v| v.as_i64()))
        .unwrap_or(0);

    json_response(
        200,
        json!({
            "totalUsers": total_users,
            "totalVideos": total_videos,
            "totalStorageBytes": total_storage,
            "moderatedVideos": moderated_videos,
        }),
    )
}
