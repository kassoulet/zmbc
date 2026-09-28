//! `POST /api/process` handler — R2 → validate → extract → shard → encode →
//! R2 sheets → D1 catalog, one local transaction.

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{D1Type, Data, HttpMetadata, Request, Response, Result, RouteContext};

use zmbc_worker_sheet::{
    extract_keyframe_cells, generate_sheets, validate_zmbc, ExtractOptions, SheetFormat,
    SheetOptions, SheetValidateOutcome,
};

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
/// WebP lossy quality — the benchmark operating point (q75).
const DEFAULT_QUALITY: u8 = 75;

#[derive(Debug, Deserialize)]
struct ProcessRequest {
    /// R2 object key of the uploaded `.zmbc`, e.g. `lowres-stream/andropolis.zmbc`.
    key: String,
    title: String,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    compo: Option<String>,
    #[serde(default)]
    cols: Option<u32>,
    #[serde(default)]
    max_gops: Option<u32>,
}

#[derive(Debug, Serialize)]
struct ProcessResponse {
    key: String,
    validated: bool,
    total_gops: usize,
    sheets: usize,
    width: u32,
    height: u32,
    frame_count: u32,
    duration_ms: u64,
    thumbnail: String,
}

pub async fn process_upload(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    // W2 (OPUS.md 2026-09-28): this route was completely unauthenticated —
    // an anonymous caller could make the Worker decode any object and write
    // to R2. The pipeline moved to upload-complete; the endpoint is now
    // admin-gated and refuses to run the old pipeline.
    match crate::auth::verify_jwt(&ctx.env, &bearer_token(&req).unwrap_or_default()).await {
        Some(payload) => {
            let sub = payload["sub"].as_str().unwrap_or_default().to_string();
            let is_admin = ctx
                .env
                .d1("ZMBC_D1")?
                .prepare("SELECT admin FROM users WHERE user_id = ?1")
                .bind(&[worker::wasm_bindgen::JsValue::from(sub)])
                .map_err(|e| worker::Error::from(e.to_string()))?
                .first::<serde_json::Value>(None)
                .await
                .ok()
                .flatten()
                .and_then(|v| v.get("admin").and_then(|a| a.as_i64()))
                .unwrap_or(0)
                == 1;
            if !is_admin {
                return super::json_response(403, json!({ "error": "admin required" }));
            }
        }
        None => return super::json_response(401, json!({ "error": "invalid or expired token" })),
    }

    return super::json_response(
        501,
        json!({ "error": "processing moved to /api/upload-complete" }),
    );

    #[allow(unreachable_code)]
    {
        let body: ProcessRequest = match req.json().await {
            Ok(b) => b,
            Err(e) => {
                return super::json_response(
                    400,
                    json!({ "error": "bad request body", "detail": e.to_string() }),
                )
            }
        };
        if body.key.is_empty() || body.title.is_empty() {
            return super::json_response(400, json!({ "error": "key and title are required" }));
        }

        let bucket = ctx.env.bucket("ZMBC_BUCKET")?;
        let db = ctx.env.d1("ZMBC_D1")?;

        // ── 1. Read the uploaded object from R2 ─────────────────────────
        let object = match bucket.get(&body.key).execute().await {
            Ok(Some(object)) => object,
            Ok(None) => {
                return super::json_response(
                    404,
                    json!({ "error": "object not found", "key": body.key }),
                )
            }
            Err(e) => {
                return super::json_response(
                    500,
                    json!({ "error": "r2 get failed", "detail": e.to_string() }),
                )
            }
        };
        if object.size() > MAX_UPLOAD_BYTES {
            return super::json_response(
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
                    return super::json_response(
                        500,
                        json!({ "error": "r2 body read failed", "detail": e.to_string() }),
                    )
                }
            },
            None => return super::json_response(400, json!({ "error": "object has no body" })),
        };

        // ── 2. Fast validation ───────────────────────────
        let outcome = match validate_zmbc(&bytes) {
            Ok(outcome) => outcome,
            Err(reason) => {
                return super::json_response(
                    422,
                    json!({ "error": "invalid .zmbc", "reason": reason }),
                )
            }
        };

        // ── 3. Keyframe early-stop extraction, one cell per GOP ─────────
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
                return super::json_response(
                    422,
                    json!({ "error": "keyframe extraction failed", "reason": reason }),
                )
            }
        };

        // ── 4. Sheet sharding + encode (WebP q75 / PNG8 min-wins) ───────
        let sheet_opts = SheetOptions::from_extract(&extract_opts, DEFAULT_QUALITY);
        let sheets = match generate_sheets(&extract, &sheet_opts) {
            Ok(sheets) => sheets,
            Err(reason) => {
                return super::json_response(
                    500,
                    json!({ "error": "sheet generation failed", "reason": reason }),
                )
            }
        };

        // ── 5. Write sheets + layout descriptors to R2 ──────────────────
        let mut thumbnail_key = String::new();
        for (i, sheet) in sheets.iter().enumerate() {
            let ext = match sheet.format {
                SheetFormat::Webp => "webp",
                SheetFormat::Png8 => "png",
            };
            let image_key = format!("{stem}-thumbgrid-{i}.{ext}");
            if i == 0 {
                thumbnail_key = image_key.clone();
            }
            let image_put = bucket
                .put(&image_key, Data::Bytes(sheet.bytes.clone()))
                .http_metadata(HttpMetadata {
                    content_type: Some(sheet.format.mime().to_string()),
                    ..Default::default()
                })
                .execute()
                .await;
            if let Err(e) = image_put {
                return super::json_response(
                    500,
                    json!({ "error": "r2 sheet put failed", "key": image_key, "detail": e.to_string() }),
                );
            }

            let layout_key = format!("{stem}-thumbgrid-{i}.layout.json");
            let layout = SheetValidateOutcome::new(i, sheets.len(), sheet, &extract, &sheet_opts);
            let layout_json = match serde_json::to_string(&layout) {
                Ok(json) => json,
                Err(e) => {
                    return super::json_response(
                        500,
                        json!({ "error": "layout serialize failed", "detail": e.to_string() }),
                    )
                }
            };
            let layout_put = bucket
                .put(&layout_key, Data::Text(layout_json))
                .http_metadata(HttpMetadata {
                    content_type: Some("application/json".to_string()),
                    ..Default::default()
                })
                .execute()
                .await;
            if let Err(e) = layout_put {
                return super::json_response(
                    500,
                    json!({ "error": "r2 layout put failed", "key": layout_key, "detail": e.to_string() }),
                );
            }
        }

        // ── 6. D1 catalog write-through (`moderated = 1`: server-verified) ──
        let duration_ms = duration_ms(outcome.header, outcome.frame_count);
        let platform = body.platform.as_deref().unwrap_or("");
        let compo = body.compo.as_deref().unwrap_or("");
        let now = now_secs();
        let insert = db
            .prepare(
                "INSERT INTO catalog
                (object_key, title, width, height, frame_count, duration_ms,
                 thumbnail, platform, compo, moderated, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)
             ON CONFLICT(object_key) DO UPDATE SET
                 title = excluded.title, width = excluded.width,
                 height = excluded.height, frame_count = excluded.frame_count,
                 duration_ms = excluded.duration_ms, thumbnail = excluded.thumbnail,
                 platform = excluded.platform, compo = excluded.compo,
                 moderated = 1",
            )
            .bind_refs(&[
                D1Type::Text(&body.key),
                D1Type::Text(&body.title),
                D1Type::Integer(extract.source_width as i32),
                D1Type::Integer(extract.source_height as i32),
                D1Type::Integer(outcome.frame_count as i32),
                D1Type::Integer(duration_ms.min(i32::MAX as u64) as i32),
                D1Type::Text(&thumbnail_key),
                D1Type::Text(platform),
                D1Type::Text(compo),
                D1Type::Integer(now),
            ])?;
        if let Err(e) = insert.run().await {
            return super::json_response(
                500,
                json!({ "error": "d1 catalog write failed", "detail": e.to_string() }),
            );
        }

        let response = ProcessResponse {
            key: body.key,
            validated: true,
            total_gops: extract.total_gops,
            sheets: sheets.len(),
            width: extract.source_width,
            height: extract.source_height,
            frame_count: outcome.frame_count,
            duration_ms,
            thumbnail: thumbnail_key,
        };
        super::json_response(
            200,
            serde_json::to_value(&response).unwrap_or(json!({ "ok": true })),
        )
    }
}

/// Extract the bearer token from an Authorization header.
fn bearer_token(req: &Request) -> Option<String> {
    let auth = req.headers().get("Authorization").ok().flatten()?;
    auth.strip_prefix("Bearer ").map(|t| t.to_string())
}

/// Strip the directory + extension from an object key for the sheet stem:
/// `lowres-stream/andropolis.zmbc` → `lowres-stream/andropolis`.
fn stem(key: &str) -> String {
    match key.rsplit_once('/') {
        Some((dir, file)) => format!("{}/{}", dir, file.trim_end_matches(".zmbc")),
        None => key.trim_end_matches(".zmbc").to_string(),
    }
}

/// `frame_count * 1000 * framerate.den / framerate.num` ms.
fn duration_ms(header: zmbc_core::ZmbcHeader, frame_count: u32) -> u64 {
    if header.framerate.num == 0 {
        return 0;
    }
    (u64::from(frame_count) * 1000 * u64::from(header.framerate.den))
        / u64::from(header.framerate.num)
}

/// Current unix seconds via `js_sys::Date` (wasm32 has no reliable epoch clock).
fn now_secs() -> i32 {
    (worker::js_sys::Date::now() / 1000.0) as i32
}
