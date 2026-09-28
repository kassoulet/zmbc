//! PATCH /api/catalog/:key — update catalog metadata for a video.
//!
//! This endpoint allows updating the catalog_meta fields for a video.
//! Used by the studio page for metadata editing.

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{D1Type, Request, Response, Result, RouteContext};

use crate::auth::{verify_csrf, verify_jwt};
use crate::json_response;

#[derive(Debug, Deserialize, Serialize)]
struct UpdateMetadataRequest {
    title: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    group: Option<String>,
    groups: Option<Vec<String>>,
    pouet_id: Option<u64>,
    platform: Option<String>,
    platforms: Option<Vec<String>>,
    type_: Option<String>,
    release_date: Option<String>,
    release_party: Option<String>,
    compo: Option<String>,
    ranked: Option<u32>,
    rank_status: Option<String>,
    popularity: Option<f64>,
    featured: Option<bool>,
    visibility: Option<String>,
    uploader: Option<String>,
    thumbnail_gop: Option<u32>,
    thumbnail_keyframe: Option<u32>,
    thumbnail: Option<String>,
}

pub async fn update_metadata(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    // Extract key from path
    let key = match ctx.param("key") {
        Some(k) => k,
        None => return json_response(400, json!({ "error": "missing key parameter" })),
    };

    // Verify JWT (same as presign)
    let auth_header = match req.headers().get("Authorization") {
        Ok(h) => h,
        Err(_) => return json_response(401, json!({ "error": "header error" })),
    };

    let token = match auth_header {
        Some(h) => {
            let stripped = h.strip_prefix("Bearer ");
            stripped.map(|s| s.to_string())
        }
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

    let user_id = payload
        .get("sub")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    // ── Verify CSRF ───────────────────────────────────────────────────
    if let Err(e) = verify_csrf(&ctx.env, &req) {
        return json_response(
            403,
            json!({ "error": "CSRF verification failed", "detail": e }),
        );
    }

    let body: UpdateMetadataRequest = match req.json().await {
        Ok(b) => b,
        Err(e) => {
            return json_response(
                400,
                json!({ "error": "bad request body", "detail": e.to_string() }),
            )
        }
    };

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(e) => {
            return json_response(
                500,
                json!({ "error": "d1 binding missing", "detail": e.to_string() }),
            )
        }
    };

    // Check if entry exists
    let existing = db
        .prepare("SELECT object_key FROM catalog_meta WHERE object_key = ?1")
        .bind_refs(&[D1Type::Text(key.as_str())])?
        .first::<serde_json::Value>(None)
        .await?;

    if existing.is_none() {
        return json_response(404, json!({ "error": "video not found" }));
    }

    // Check ownership
    let owner_check = db
        .prepare("SELECT owner_id FROM catalog WHERE object_key = ?1")
        .bind_refs(&[D1Type::Text(key.as_str())])?
        .first::<serde_json::Value>(None)
        .await?;

    if let Some(row) = owner_check {
        let owner_id = row.get("owner_id").and_then(|v| v.as_str()).unwrap_or("");
        if owner_id != user_id {
            return json_response(
                403,
                json!({ "error": "not authorized to modify this video" }),
            );
        }
    }

    // Build update query - collect values first, then convert to D1Type
    let mut updates: Vec<String> = Vec::new();
    let mut text_values: Vec<String> = Vec::new(); // Owned strings
    let mut int_values: Vec<i32> = Vec::new(); // Owned integers

    // Helper macros are tricky with lifetimes, so just do explicit code

    if let Some(v) = body.title {
        updates.push("title = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.description {
        updates.push("description = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.tags {
        updates.push("tags = ?".to_string());
        text_values.push(serde_json::to_string(&v).unwrap_or_default());
    }

    if let Some(v) = body.group {
        updates.push("group_name = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.groups {
        updates.push("groups = ?".to_string());
        text_values.push(serde_json::to_string(&v).unwrap_or_default());
    }

    if let Some(v) = body.pouet_id {
        updates.push("pouet_id = ?".to_string());
        text_values.push(v.to_string());
    }

    if let Some(v) = body.platform {
        updates.push("platform = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.platforms {
        updates.push("platforms = ?".to_string());
        text_values.push(serde_json::to_string(&v).unwrap_or_default());
    }

    if let Some(v) = body.type_ {
        updates.push("type = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.release_date {
        updates.push("release_date = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.release_party {
        updates.push("release_party = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.compo {
        updates.push("compo = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.ranked {
        updates.push("ranked = ?".to_string());
        text_values.push(v.to_string());
    }

    if let Some(v) = body.rank_status {
        updates.push("rank_status = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.popularity {
        updates.push("popularity = ?".to_string());
        text_values.push(v.to_string());
    }

    if let Some(v) = body.featured {
        updates.push("featured = ?".to_string());
        int_values.push(if v { 1 } else { 0 });
    }

    if let Some(v) = body.visibility {
        updates.push("visibility = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.uploader {
        updates.push("uploader = ?".to_string());
        text_values.push(v);
    }

    if let Some(v) = body.thumbnail_gop {
        updates.push("thumbnail_gop = ?".to_string());
        text_values.push(v.to_string());
    }

    if let Some(v) = body.thumbnail_keyframe {
        updates.push("thumbnail_keyframe = ?".to_string());
        text_values.push(v.to_string());
    }

    if let Some(v) = body.thumbnail {
        updates.push("thumbnail = ?".to_string());
        text_values.push(v);
    }

    // Always bump catalog_version
    updates.push("catalog_version = catalog_version + 1".to_string());

    if updates.is_empty() {
        return json_response(200, json!({ "ok": true, "message": "no changes" }));
    }

    let sql = format!(
        "UPDATE catalog_meta SET {} WHERE object_key = ?",
        updates.join(", ")
    );

    // Build bind values - text values first, then int values, then key
    let mut bind_values: Vec<D1Type> = Vec::new();
    for v in &text_values {
        bind_values.push(D1Type::Text(v.as_str()));
    }
    for v in &int_values {
        bind_values.push(D1Type::Integer(*v));
    }
    bind_values.push(D1Type::Text(key.as_str()));

    let stmt = db.prepare(&sql);
    let stmt = stmt.bind_refs(&bind_values).unwrap();

    match stmt.run().await {
        Ok(_) => json_response(200, json!({ "ok": true })),
        Err(_) => json_response(500, json!({ "error": "metadata update failed" })),
    }
}
