//! POST /api/upload-complete — validate uploaded .zmbc + write catalog row with metadata.
//!
//! This endpoint is called after the browser completes a direct-to-R2 upload via
//! the presigned URL. The client (upload page) generates the thumbgrid client-side
//! and uploads it to `{stem}-thumbgrid.avif` using the presigned URL from
//! /api/presign-upload. All metadata is sent in this request (no .meta.json sidecar).
//!
//! This endpoint:
//! 1. Fast validation of the uploaded .zmbc (header + ZIDX + first GOP CRC)
//! 2. Keyframe early-stop extraction (one cell per GOP) — for validation metadata
//! 3. D1 catalog write-through (upsert, moderated = 1) with all metadata
//! 4. Return catalog entry + thumbnail URLs
//!
//! Request body:
//! ```json
//! {
//!   "key": "lowres-stream/demo.zmbc",  // R2 object key that was uploaded
//!   "title": "Demo Title",
//!   "description": "Optional description",
//!   "tags": ["demo", "dos"],
//!   "group": "Fairlight",
//!   "groups": ["Fairlight", "TRSI"],
//!   "platform": "MS-DOS",
//!   "platforms": ["MS-DOS", "Amiga"],
//!   "type": "demo",
//!   "releaseDate": "1993-01-01",
//!   "releaseParty": "The Party",
//!   "compo": "Demo Compo",
//!   "ranked": 1,
//!   "rankStatus": "disqualified",
//!   "popularity": 9.5,
//!   "featured": true,
//!   "visibility": "public",
//!   "uploader": "SceneID User",
//!   "pouet_id": 12345,
//!   "thumbnail_gop": 5,
//!   "thumbnail_keyframe": 1280,
//!   "cols": 8,                         // optional: thumbgrid columns (for metadata)
//!   "max_gops": 64                     // optional: max GOPs to sample (for metadata)
//! }
//! ```
//!
//! The client uploads these alongside the .zmbc using presigned URLs:
//! - `{key}` — the .zmbc file
//! - `{key[:-5]}-thumbgrid.avif` — client-generated thumbgrid (AVIF)
//!
//! Response:
//! ```json
//! {
//!   "key": "lowres-stream/demo.zmbc",
//!   "validated": true,
//!   "total_gops": 32,
//!   "width": 320,
//!   "height": 200,
//!   "frame_count": 8192,
//!   "duration_ms": 163840,
//!   "thumbnail": "lowres-stream/demo-thumbgrid.avif"
//! }
//! ```

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{D1Type, Request, Response, Result, RouteContext};

use zmbc_worker_sheet::{extract_keyframe_cells, validate_zmbc, ExtractOptions};

use crate::auth::{verify_csrf, verify_jwt};
use crate::json_response;

/// Whole-object in-memory envelope. A `bucket.get().execute()` loads the
/// object body fully into the Worker's memory, so this guards the 128 MB
/// limit. The 500 MB cap needs ZIDX range-read streaming (follow-up);
/// larger objects are rejected here with 413 and must use the relay/farm.
const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// Grid columns; matches the CLI default (`zmbc-inspect thumbgrid`).
const DEFAULT_COLS: u32 = 8;
/// Cell size; matches the corpus (160×120).
const DEFAULT_CELL_W: u32 = 160;
const DEFAULT_CELL_H: u32 = 120;

#[derive(Debug, Deserialize)]
struct UploadCompleteRequest {
    /// R2 object key of the uploaded `.zmbc`, e.g. `lowres-stream/andropolis.zmbc`.
    key: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    groups: Option<Vec<String>>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    platforms: Option<Vec<String>>,
    #[serde(default, rename = "type")]
    type_: Option<String>,
    #[serde(default, rename = "releaseDate")]
    release_date: Option<String>,
    #[serde(default, rename = "releaseParty")]
    release_party: Option<String>,
    #[serde(default)]
    compo: Option<String>,
    #[serde(default)]
    ranked: Option<u32>,
    #[serde(default, rename = "rankStatus")]
    rank_status: Option<String>,
    #[serde(default)]
    popularity: Option<f64>,
    #[serde(default)]
    featured: Option<bool>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    pouet_id: Option<u64>,
    #[serde(default, rename = "thumbnail_gop")]
    thumbnail_gop: Option<u32>,
    #[serde(default, rename = "thumbnail_keyframe")]
    thumbnail_keyframe: Option<u32>,
    #[serde(default)]
    cols: Option<u32>,
    #[serde(default)]
    max_gops: Option<u32>,
}

#[derive(Debug, Serialize)]
struct UploadCompleteResponse {
    key: String,
    validated: bool,
    total_gops: usize,
    width: u32,
    height: u32,
    frame_count: u32,
    duration_ms: u64,
    thumbnail: String,
}

fn stem(key: &str) -> String {
    match key.rsplit_once('/') {
        Some((dir, file)) => format!("{}/{}", dir, file.trim_end_matches(".zmbc")),
        None => key.trim_end_matches(".zmbc").to_string(),
    }
}

fn duration_ms(header: zmbc_core::ZmbcHeader, frame_count: u32) -> u64 {
    if header.framerate.num == 0 {
        return 0;
    }
    (u64::from(frame_count) * 1000 * u64::from(header.framerate.den))
        / u64::from(header.framerate.num)
}

fn now_secs() -> i32 {
    (worker::js_sys::Date::now() / 1000.0) as i32
}

pub async fn upload_complete(mut req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let body: UploadCompleteRequest = match req.json().await {
        Ok(b) => b,
        Err(e) => {
            return json_response(
                400,
                json!({ "error": "bad request body", "detail": e.to_string() }),
            )
        }
    };
    if body.key.is_empty() || body.title.is_empty() {
        return json_response(400, json!({ "error": "key and title are required" }));
    }

    // ── Verify JWT ──────────────────────────────────────────────────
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

    let bucket = match ctx.env.bucket("ZMBC_BUCKET") {
        Ok(b) => b,
        Err(e) => {
            return json_response(
                500,
                json!({ "error": "r2 binding missing", "detail": e.to_string() }),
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

    // ── 1. Read the uploaded object from R2 ─────────────────────────
    let object = match bucket.get(&body.key).execute().await {
        Ok(Some(object)) => object,
        Ok(None) => {
            return json_response(404, json!({ "error": "object not found", "key": body.key }))
        }
        Err(e) => {
            return json_response(
                500,
                json!({ "error": "r2 get failed", "detail": e.to_string() }),
            )
        }
    };
    if object.size() > MAX_UPLOAD_BYTES {
        return json_response(
            413,
            json!({
                "error": "object exceeds the Worker in-memory envelope",
                "size": object.size(),
                "max": MAX_UPLOAD_BYTES
            }),
        );
    }
    let bytes = match object.body() {
        Some(body) => match body.bytes().await {
            Ok(bytes) => bytes,
            Err(e) => {
                return json_response(
                    500,
                    json!({ "error": "r2 body read failed", "detail": e.to_string() }),
                )
            }
        },
        None => return json_response(400, json!({ "error": "object has no body" })),
    };

    // ── 2. Fast validation ───────────────────────────
    let outcome = match validate_zmbc(&bytes) {
        Ok(outcome) => outcome,
        Err(reason) => {
            return json_response(422, json!({ "error": "invalid .zmbc", "reason": reason }))
        }
    };

    // ── 3. Keyframe early-stop extraction, one cell per GOP ─────────
    // Used for validation metadata (total_gops, frame_count, dimensions)
    let stem = stem(&body.key);
    let extract_opts = ExtractOptions {
        cols: body.cols.unwrap_or(DEFAULT_COLS),
        cell_w: DEFAULT_CELL_W,
        cell_h: DEFAULT_CELL_H,
        max_gops: body.max_gops.unwrap_or(0),
    };
    let extract = match extract_keyframe_cells(&bytes, &extract_opts, &stem) {
        Ok(extract) => extract,
        Err(reason) => {
            return json_response(
                422,
                json!({ "error": "keyframe extraction failed", "reason": reason }),
            )
        }
    };

    // ── 4. Check for client-uploaded thumbgrid ──────────────────────
    // Client uploads thumbgrid as `{stem}-thumbgrid.avif` using presigned URL
    let thumbgrid_key = format!("{stem}-thumbgrid.avif");
    let thumbnail = thumbgrid_key.clone(); // client uses AVIF, not WebP

    // ── 5. D1 catalog write-through (`moderated = 1`: server-verified) ──
    let duration_ms_val = duration_ms(outcome.header, outcome.frame_count);
    let _platform = body.platform.as_deref().unwrap_or("");
    let _compo = body.compo.as_deref().unwrap_or("");
    let now = now_secs();

    // Upsert catalog row
    let insert = db
        .prepare(
            "INSERT INTO catalog
                (object_key, status, size, etag, last_modified, first_seen,
                 frame_count, gop_count, moderated, created_at, updated_at, catalog_version, owner_id)
             VALUES (?1, 'done', ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8, 1, ?9)
             ON CONFLICT(object_key) DO UPDATE SET
                 status = 'done', size = excluded.size, etag = excluded.etag,
                 last_modified = excluded.last_modified,
                 frame_count = excluded.frame_count, gop_count = excluded.gop_count,
                 moderated = 1, updated_at = excluded.updated_at,
                 catalog_version = catalog_version + 1,
                 owner_id = excluded.owner_id",
        )
        .bind_refs(&[
            D1Type::Text(&body.key),
            D1Type::Integer(object.size() as i32),
            D1Type::Text(&object.etag()),
            D1Type::Text(""), // last_modified - not available on worker Object
            D1Type::Text(&chrono::Utc::now().to_rfc3339()),
            D1Type::Integer(outcome.frame_count as i32),
            D1Type::Integer(extract.total_gops as i32),
            D1Type::Integer(now),
            D1Type::Text(user_id),
        ])?;
    if insert.run().await.is_err() {
        return json_response(500, json!({ "error": "catalog write failed" }));
    }

    // Upsert catalog_meta row (all metadata from request)
    // Pre-compute owned strings for optional numeric fields to satisfy lifetime requirements
    let pouet_id_str = body.pouet_id.map(|v| v.to_string()).unwrap_or_default();
    let ranked_str = body.ranked.map(|v| v.to_string()).unwrap_or_default();
    let popularity_str = body.popularity.map(|v| v.to_string()).unwrap_or_default();
    let thumbnail_gop_str = body
        .thumbnail_gop
        .map(|v| v.to_string())
        .unwrap_or_default();
    let thumbnail_keyframe_str = body
        .thumbnail_keyframe
        .map(|v| v.to_string())
        .unwrap_or_default();
    let tags_json = serde_json::to_string(&body.tags).unwrap_or_default();
    let groups_json = serde_json::to_string(&body.groups).unwrap_or_default();
    let platforms_json = serde_json::to_string(&body.platforms).unwrap_or_default();

    let meta_insert = db
        .prepare(
            "INSERT INTO catalog_meta
                (object_key, title, description, tags, group_name, groups, pouet_id,
                 platform, platforms, type, release_date, release_party, compo,
                 ranked, rank_status, popularity, featured, visibility, uploader,
                 thumbnail_gop, thumbnail_keyframe, thumbnail, catalog_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                     ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, 1)
             ON CONFLICT(object_key) DO UPDATE SET
                 title = excluded.title,
                 description = excluded.description,
                 tags = excluded.tags,
                 group_name = excluded.group_name,
                 groups = excluded.groups,
                 pouet_id = excluded.pouet_id,
                 platform = excluded.platform,
                 platforms = excluded.platforms,
                 type = excluded.type,
                 release_date = excluded.release_date,
                 release_party = excluded.release_party,
                 compo = excluded.compo,
                 ranked = excluded.ranked,
                 rank_status = excluded.rank_status,
                 popularity = excluded.popularity,
                 featured = excluded.featured,
                 visibility = excluded.visibility,
                 uploader = excluded.uploader,
                 thumbnail_gop = excluded.thumbnail_gop,
                 thumbnail_keyframe = excluded.thumbnail_keyframe,
                 thumbnail = excluded.thumbnail,
                 catalog_version = catalog_version + 1",
        )
        .bind_refs(&[
            D1Type::Text(&body.key),
            D1Type::Text(&body.title),
            D1Type::Text(body.description.as_deref().unwrap_or("")),
            D1Type::Text(&tags_json),
            D1Type::Text(body.group.as_deref().unwrap_or("")),
            D1Type::Text(&groups_json),
            D1Type::Text(&pouet_id_str),
            D1Type::Text(body.platform.as_deref().unwrap_or("")),
            D1Type::Text(&platforms_json),
            D1Type::Text(body.type_.as_deref().unwrap_or("")),
            D1Type::Text(body.release_date.as_deref().unwrap_or("")),
            D1Type::Text(body.release_party.as_deref().unwrap_or("")),
            D1Type::Text(body.compo.as_deref().unwrap_or("")),
            D1Type::Text(&ranked_str),
            D1Type::Text(body.rank_status.as_deref().unwrap_or("")),
            D1Type::Text(&popularity_str),
            D1Type::Integer(if body.featured.unwrap_or(false) { 1 } else { 0 }),
            D1Type::Text(body.visibility.as_deref().unwrap_or("public")),
            D1Type::Text(body.uploader.as_deref().unwrap_or("")),
            D1Type::Text(&thumbnail_gop_str),
            D1Type::Text(&thumbnail_keyframe_str),
            D1Type::Text(&thumbnail),
        ])?;
    if meta_insert.run().await.is_err() {
        return json_response(500, json!({ "error": "metadata write failed" }));
    }

    let response = UploadCompleteResponse {
        key: body.key,
        validated: true,
        total_gops: extract.total_gops,
        width: extract.source_width,
        height: extract.source_height,
        frame_count: outcome.frame_count,
        duration_ms: duration_ms_val,
        thumbnail,
    };
    json_response(
        200,
        serde_json::to_value(&response).unwrap_or(json!({ "ok": true })),
    )
}
