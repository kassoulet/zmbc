//! Cloudflare Worker (`workers-rs`) — the production superseder for
//! the presign relay's validate + thumbgrid-at-upload path.
//!
//! One Worker, one runtime: it is the **sole** data API
//! and the upload-processing path. `POST /api/process` performs the whole
//! pipeline on an already-uploaded R2 object:
//!
//! 1. `zmbc_worker_sheet::validate_zmbc` — fast accept/reject.
//! 2. `extract_keyframe_cells` — keyframe early-stop, one cell per GOP.
//! 3. `generate_sheets` — fixed-64-cell sharding, WebP q75 / PNG8 min-wins.
//! 4. Sheets + per-sheet layout descriptors written to R2
//!    (`<stem>-thumbgrid-<i>.<webp|png>` + `<...>.layout.json`).
//! 5. Catalog row upserted into D1 (`moderated = 1`: server-verified).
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

use worker::*;

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    Router::new()
        .get("/", |_, _| Response::ok("zmbc-worker up"))
        .get("/health", |_, _| Response::ok("ok"))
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
