# zmbc-s3-presign — Presigned POST upload relay

Lightweight FastAPI service that receives presigned-POST-style requests from
the web player's upload portal and relays each upload to an S3-compatible
object store via `put_object` with SigV4.

## Routes

| Method | Path      | Auth | Purpose                                                                 |
|--------|-----------|------|-------------------------------------------------------------------------|
| `POST` | `/`       | Bearer token | Return `{ url, fields, bucket, objectKey }` — the upload portal calls this to "negotiate" upload credentials |
| `POST` | `/upload` | Bearer token | Receive the actual multipart file upload, validate it, relay to S3, and stamp `.meta.json` metadata into the sibling `.zmbc` |
| `GET`  | `/health` | —    | Health-check / liveness probe                                          |

> ⚠️ **Auth (required).** Both POST routes write into `UPLOAD_BUCKET`, so
> they require `Authorization: Bearer <token>` where the token is
> `PRESIGN_API_TOKEN`. Fail-closed: when `PRESIGN_API_TOKEN` is unset the
> write routes return `503 PRESIGN_API_TOKEN is not configured` — the relay
> never silently accepts unauthenticated writes.
>
> The upload portal sends it as `Authorization: Bearer <window.ZMBC_S3_UPLOAD_TOKEN>`,
> and **only to the relay's own origin** (`src/upload.ts` → `relayAuthHeaders`),
> so a deployment whose relay hands out a real presigned S3 POST leaves that
> request's signature untouched. The value is **runtime-only**: there is no
> build-time counterpart, because a token baked into a published bundle is a
> public secret (see `s3UploadToken` in `frontend/zmbc-web-platform/src/media-base.ts`).
> The local dev stack injects it from the dev server's environment
> (`up.sh` exports `ZMBC_S3_UPLOAD_TOKEN=$PRESIGN_API_TOKEN`, Vite's
> `devWindowInjection` puts it on `window`); a self-hosted studio deployment
> adds the same line to its own `zmbc-config.js`. Without it every upload is
> `401 missing bearer token`.

## Environment variables

| Env var                | Default                 | Description                                            |
|------------------------|-------------------------|--------------------------------------------------------|
| `S3_ACCESS_KEY`        | `rustfsadmin`           | S3 access key                                          |
| `S3_SECRET_KEY`        | `rustfsadmin`           | S3 secret key                                          |
| `S3_REGION`            | `us-east-1`             | AWS region                                             |
| `S3_ENDPOINT_URL`      | —                       | Custom endpoint (RustFS, MinIO, etc.)                  |
| `UPLOAD_BUCKET`        | `upload.example.invalid` | Bucket that receives uploads (placeholder — must be set) |
| `OBJECT_KEY_PREFIX`    | `media.example.invalid/` | Prefix prepended to every object key (placeholder — must be set) |
| `PORT`                 | `8001`                  | HTTP listen port                                       |
| `PRESIGN_API_TOKEN`    | — (required)            | Bearer token required on both POST routes; unset = write routes 503 |
| `CORS_ALLOW_ORIGINS`   | `http://localhost:5173` | Comma-separated origins allowed to call the relay       |
| `MAX_UPLOAD_BYTES`     | `8589934592` (8 GiB)    | Max video payload (`.zmbc` / `.mkv`); checked from `Content-Length` before the body is read (411 / 413) |
| `RELAY_PUBLIC_URL`     | derived from `Host`     | Public URL of `POST /upload` returned by `POST /` — set it in production |
| `MAX_CONCURRENT_ZMBC`  | `2`                     | Video uploads validated / thumbnailed at once          |
| `MANIFEST_KEY`         | `{OBJECT_KEY_PREFIX}manifest.json` | S3 key of the global catalog manifest (see below) |
| `UPLOAD_MANIFEST`      | `1`                     | `0` disables the post-upload manifest update           |
| `ZMBC_INSPECT_BIN`     | `zmbc-inspect`          | Path to the `zmbc-inspect` binary used for validation  |
| `VALIDATE_UPLOADS`     | `1`                     | `0` disables server-side validation (dev escape hatch): `.zmbc` → `zmbc-inspect validate`, `.mkv` → `zmbc-inspect container` |
| `ZMBC_ENCODER_BIN`     | `zmbc-encoder`          | Path to the `zmbc-encoder` binary used to stamp META chunks (`tags set`) |
| `STAMP_META`           | `1`                     | `0` disables stamping `.meta.json` metadata into the sibling `.zmbc` |
| `STAMP_TIMEOUT_S`      | `60`                    | Per-file META-stamp timeout (seconds)                 |
| `GENERATE_THUMBGRID`   | `1`                     | `0` skips thumbnail grid generation                    |
| `THUMBGRID_TIMEOUT_S` | 120 | Per-file thumbgrid timeout (grid is always 8 cols × N rows of 160×120 cells, at most 64 — every GOP up to 64, else every Nth keyframe) |

## Object policy

Whoever holds the upload token can write, and the token is handed to an
anonymous upload page — so the relay itself limits what a token holder can
write (a *published* bundle carries no token at all; deployments that use
the relay inject it at serve time, per the Auth note above):

| Object | Content-Type (set by the relay) | Size cap | Overwrite |
|---|---|---|---|
| `<name>.zmbc` | `application/octet-stream` | `MAX_UPLOAD_BYTES` | never — an existing key is `409` |
| `<name>.mkv` | `video/x-matroska` | `MAX_UPLOAD_BYTES` | never — an existing key is `409` |
| `<name>-thumbgrid.avif` | `image/avif` | 32 MiB | only with the `grant` returned by the `<name>.zmbc` / `<name>.mkv` upload (`403` otherwise) |
| `<name>.thumb.avif` | `image/avif` | 32 MiB | only with the same `grant` (browse-card poster) |
| `<name>.meta.json` | `application/json` | 256 KiB, must be a JSON object | allowed (studio edits) |

- Any other name — `manifest.json`, `.html`, … — is `400`. File names are
  `[A-Za-z0-9._-]`, starting with a letter or digit, ≤ 160 characters.
- The client's `Content-Type` / `Cache-Control` form fields are ignored.
- A successful `.zmbc` or `.mkv` upload returns
  `{"grant": "<expiry>.<hmac>"}` (HMAC-SHA256 keyed on `PRESIGN_API_TOKEN`,
  valid 1 h); the upload page sends it as the `grant` form field with the
  client-rendered thumbgrid/poster.
- Sidecar values merged into the manifest are type-checked (strings ≤ 2000
  chars, lists ≤ 64 strings, numeric `pouet_id` / `ranked` / `popularity`,
  `visibility` ∈ public / unlisted / private).

### AV1 renditions (`.mkv`)

An `.mkv` is a Matroska file carrying **AV1 video + Opus audio** — the
rendition for a capture whose lossless `.zmbc` runs past the upload budget.
Before it is relayed, `zmbc-inspect container` checks it (EBML magic +
`DocType`, the Segment size rule, `Info` duration, `Tracks`: AV1 video with
real geometry, an Opus audio track) and a rejection is `422` with the
validator's own reason; the bytes never reach the bucket. The check reads a
few hundred bytes off the front, so a multi-gigabyte rendition is not read
into memory and no `ffprobe`/ffmpeg is needed in the relay image.

The upload gets the same sidecar `grant` as a `.zmbc`, so a browser-produced
rendition can stage its in-pass `<name>-thumbgrid.avif` and
`<name>.thumb.avif`. When no grid is staged the relay renders one
(`zmbc-inspect thumbgrid`, which handles both containers); a catalog poller
then lists the `.mkv` as `av1_mkv` and the watch page plays it. A `.mkv`
therefore enters the catalogue the same way a `.zmbc` does.

Residual risk, pending per-user auth: anyone who obtains the token can
upload new videos and edit any video's `.meta.json`. On the Cloudflare
deployment the upload path is the Worker's presign + upload-complete API
(session-authenticated), so no token exists in the browser at all.

## Catalog manifest location

After a `.zmbc` upload succeeds, the relay updates the bucket's `manifest.json`
so the web player's browse grid reflects the new video without a manual
catalog rebuild.

**The manifest lives at `{OBJECT_KEY_PREFIX}manifest.json`** — the **same key
nginx proxies `/manifest.json` to** in `examples/self-host/prod/nginx.conf` and
`examples/self-host/staging/nginx.conf` (i.e. `lowres-stream/manifest.json` by
default). This is also the key documented as the global catalog in
`examples/self-host/staging/README.md`'s bucket layout.

> ⚠️ **Why this matters:** if the manifest is written anywhere else — e.g. at
> the bucket root as plain `manifest.json` — the web player fetches a key
> nothing ever writes, gets a 404, and the catalog appears empty even though
> videos exist in the bucket. Keep `MANIFEST_KEY` aligned with what nginx
> proxies.

### `MANIFEST_KEY` override

`MANIFEST_KEY` defaults to `{OBJECT_KEY_PREFIX}manifest.json`, so in the
common case you don't set it at all. It can be overridden via the environment
for exotic layouts, but **it must remain the key nginx serves**.

On startup the relay runs a self-check and logs:

- `[INFO] Manifest key aligned with nginx proxy target: <key>` — when
  `MANIFEST_KEY` matches `{OBJECT_KEY_PREFIX}manifest.json`; or
- `[WARNING] MANIFEST_KEY=<key> does not match the key nginx proxies for
  /manifest.json (<expected>) — the web player would not see the catalog.` —
  when it does not. Heed this warning at deploy time; the symptom (empty
  catalog) only shows up later in the browser.

## Metadata stamping into `.zmbc`

Metadata edits (studio save, upload-portal meta editor) land as
`<stem>.meta.json` sidecar uploads. When the relay receives one, it rewrites
the sibling `<stem>.zmbc`'s META chunk via `zmbc-encoder tags set` so the
metadata (title, author, type, platform, pouet_id, release_date,
release_party, compo, ranked, popularity) lives **inside the .zmbc file
itself** — not only in the sidecar — and travels with every copy of the
file. This mirrors what the encode farm does at encode time.

- The sibling `.zmbc` is fetched from the bucket, stamped on a temp file,
  and re-uploaded to the **same key** (best-effort: a stamp failure logs an
error and never fails the sidecar upload — the sidecar stays the
authoritative source for display).
- Set `STAMP_META=0` to disable stamping; `ZMBC_ENCODER_BIN` points at the
  `zmbc-encoder` binary (dev `scripts/dev/up.sh` builds/resolves it automatically).

### Manifest metadata merge (sidecar → catalog entry)

The `.zmbc` upsert only carries the file header + a filename-derived title.
When a `<stem>.meta.json` sidecar arrives, the relay ALSO merges its metadata
(title, groups, platforms, type, releaseDate, releaseParty, compo, ranked,
popularity, uploader, …) into the matching manifest entry. The browse page
builds its filter categories (platform / type / group / uploader / party /
year) from manifest entries only, so without this merge relay-written
catalogs render every filter menu empty even though the watch page shows the
tags (it reads the sidecar directly). Best-effort like the META stamp: a
merge failure logs an error and never fails the sidecar upload.

## Usage

```bash
PRESIGN_API_TOKEN=my-secret python app.py
# or
PRESIGN_API_TOKEN=my-secret uvicorn app:app --host 0.0.0.0 --port 8001
```

The local stack (`scripts/dev/up.sh`) starts this service on port 8001,
pointed at the local RustFS instance on port 9000, and sets a fixed
`PRESIGN_API_TOKEN=dev-presign-token` (override via env).
