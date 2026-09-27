//! Cloudflare Worker (`workers-rs`) — the production superseder for
//! the presign relay's validate + thumbgrid-at-upload path.
//!
//! One Worker, one runtime: it is the **sole** data API
//! and the upload-processing path.
//!
//! Endpoints:
//! - GET  /api/catalog       — paginated catalog list (public)
//! - POST /api/presign-upload — issue presigned upload URLs (JWT-gated)
//! - POST /api/upload-complete — validate + write catalog row + generate thumbnails
//! - PATCH /api/catalog/:key — update catalog metadata
//! - POST /api/process       — legacy full processing pipeline (R2 → validate → sheets → D1)
//!
//! The heavy logic lives in `zmbc-worker-sheet` (workspace member, natively
//! unit-tested); this crate is thin glue over R2/D1.
//!
//! **Memory envelope:** `bucket.get(key).execute()` loads the whole object
//! into the Worker's memory, so `MAX_UPLOAD_BYTES` (64 MiB default) guards the
//! 128 MB limit. Files near the 500 MB cap need ZIDX range-read
//! streaming instead of a whole-body read — tracked as a follow-up.

#![forbid(unsafe_code)]

mod process;
mod catalog;
mod presign;
mod upload_complete;
mod update_metadata;
mod auth;
mod login;

use worker::*;

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    Router::new()
        .get("/", |_, _| Response::ok("zmbc-worker up"))
        .get("/health", |_, _| Response::ok("ok"))
        .get_async("/api/catalog", catalog::get_catalog)
        .post_async("/api/auth/register", login::register)
        .post_async("/api/auth/login", login::login)
        .post_async("/api/auth/logout", login::logout)
        .post_async("/api/presign-upload", presign::presign_upload)
        .post_async("/api/upload-complete", upload_complete::upload_complete)
        .patch_async("/api/catalog/:key", update_metadata::update_metadata)
        .post_async("/api/process", process::process_upload)
        .run(req, env)
        .await
}

/// JSON body + status code helper shared by the handler.
pub(crate) fn json_response(status: u16, value: serde_json::Value) -> Result<Response> {
    let mut response = Response::from_json(&value)?;
    response
        .headers_mut()
        .set("Content-Type", "application/json")?;
    Ok(response.with_status(status))
}
