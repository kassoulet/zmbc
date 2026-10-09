# Roadmap — ZMBC Video Platform

Forward-looking work for the project, organised by **tier**. The single source
of truth for both open items and the historical audit trail (the
`## Recently Landed` section below).

**Tier legend** (top = blocks everything below):

| Tier | Meaning | Status markers |
|---|---|---|
| **§A** | Active in-repo work — pick up any time, no external blockers | `[ ]` open |
| **§B** | Blocked on external resources (hardware / accounts / upstream) | `[~]` blocked |
| **§C** | Cosmetic / nice-to-have — last-priority parking lot | `[ ]` open, `low` |
| **Moved** | Relocated to the infra docs (`lowres-platform/`) 2026-08-01 | `[→]` moved |

**Note on tombstoned § IDs (§3.X, §4.X older, §6.X).** Items that already
landed (currently in the `Recently Landed` audit trail below) keep their
**old § IDs verbatim** so commit-message archaeology remains grep-able.
Future contributors: do **not** renumber §A/§B/§C slots; new items append at
``, `§B.M+1`, `§C.K+1` within the appropriate tier.

**Tombstoning override (2026-07-20).** This convention was partially
overridden on 2026-07-20: closed `[x]` §A-tier entries may now be
stripped from the active tracker on explicit direction (rather than
tombstoned verbatim). The corresponding `[current]:` Recently Landed
audit-trail entries remain canonical archaeology; recover the stripped
text via `git log --all -- docs/ROADMAP.md` + `git show <commit>:docs/ROADMAP.md`.
§3.X / §4.X / §6.X tombstoning is unchanged. The / / 
strip event is recorded inline in the §A tier Status: header below.

**Infra split (2026-08-01).** Infra/platform work — (remaining prod
delivery), , , , , , , , , ,
, §B.2, §C.4 — **moved** to a private companion repo
(`lowres-platform`; milestones 0.1.0 / 0.2.0 / 0.3.0). § IDs kept verbatim;
stubs remain here for archaeology. This file now tracks **codec/tooling + web-player/studio/
upload-portal frontend** work only. The `Recently Landed` audit trail below
is unchanged (historical record).

---

## Recently Landed (Audit Trail)

| Date | ID | Summary |
|---|---|---|
| 2026-10-09 | — | **Security rescan R1/R2/R5/R6/R7/R8.** Catalog handler reads the same (first) value of a repeated query param as the edge-cache key (cache poisoning); login/register bodies size-capped, email ≤254, register's D1 limiter row after the captcha; `/api/auth/me` 401 no longer clears the cookie (cross-site logout); CI third-party actions pinned to commit SHAs, wasm-pack from a checksummed release, `ci.yml` `contents: read`; `.env`/`.dev.vars` ignored; upload stem ≤200 chars. |
| 2026-10-08 | — | **F-D/F-I/F-E/D7/P8/P10/P11.** HttpOnly `__Host-zmbc_session` cookie + `/api/auth/me` (no token in JS; Origin-gated cookie on mutations; credentialed CORS), escaped `formatMeta`/avatar/pouët fields, CSP stays strict (Bot Fight Mode JS detections documented as off), streaming `--from-zmbc` (2556 → 308 MB, byte-identical), one target-level compress per GOP (25–40% faster), player per-GOP pixel format, encoder-wasm LTO, cached HMAC key + concurrent admin stats. |
| 2026-10-08 | — | **OPUS D7 streaming + parser residuals; Worker S8/S9/S15/S17/S20 + media hardening.** verify / pack / seek_to_frame / player decode frame by frame (verify 385 → 81 MB, pack 5.44 → 2.47 GB peak RSS, byte-identical); player Opus 30 s ceiling; D6, D11, D15, D16. Worker: capped report (S8), cron-only digest watermark (S9), mixed-script username rule (S15), atomic last-admin demote + 404 (S17), D1 pruning + dead code (S20); `scripts/cf-media-hardening.sh` (nosniff, forced download, staged-upload expiry). |
| 2026-10-08 | — | **browse-card posters instead of whole thumbgrid sheets.** Each video gets `<stem>.thumb.avif`, the 320×240 4:3 keyframe of the card's GOP (the name and size the encoder's `--thumbgrid` card already used; 15–55 KB measured vs 0.28–0.76 MB sheets). Producers: the encoder wasm `render_zmbc_poster(bytes, gop)` (upload page, GOP 0, uploaded through the Worker presign flow with `kind: "poster"`, capped at 256 KiB, published by upload-complete with `Cache-Control: public, max-age=86400`); `zmbc-inspect thumbgrid --poster <path> --poster-gop N` (same pass as the grid); catalog-sync renders it in `process_video` and backfills catalogued videos lacking one or whose `thumbnail_gop` changed (studio), `process.poster_backfill_per_poll` (4) per poll. Browse cards show the poster as `<img loading=lazy decoding=async width=320 height=240>`, start the sheet on `pointerenter`/`focus` (decoded before swap, poster kept until ready), idle-prefetch in-viewport sheets (≤ 2 in flight, `fetchpriority=low`, off on Save-Data / ≤ 3g, stopped by `__browseCleanup`), one fetch per sheet; the per-card HEAD probe is gone (`loadServerThumbgrid({probe: false})`), `onerror` falls back poster → sheet → placeholder, no inline `url()` (F-F). 96-card page: ~35 MB / 410 MB decoded → ~2–3 MB / ~30 MB decoded before prefetch. Admin Stats shows the report's uncapped `orphan_count` / `missing_count`. Tests: worker +3, browse +8 (replacing the HEAD-probe ones), shared +1, admin +2, catalog-sync +1, zmbc-inspect +1, encoder-wasm +1. |
| 2026-10-08 | — | **+ S4 + decode fuzzing.** S18: the Worker deploy applies `worker-ts/migrations/` (`wrangler d1 migrations apply --remote`) instead of `schema.sql`, new `0000_baseline.sql`, `migrations.test.ts` keeps baseline + migrations == `docs/schema.sql`; one-time `scripts/d1-migrations-bootstrap.sh` records hand-applied migrations. S4: Turnstile on register (`TURNSTILE_SECRET` + `ZMBC_TURNSTILE_SITE_KEY`), one generic 409 for username/email conflicts. Fuzzing: `fuzz_decode_file`, `fuzz_avi`, `fuzz_zmbv` + generated seeds; CI `fuzz` job, 60 s/target, 2 GiB RSS cap; 6 targets clean locally. |
| 2026-10-07 | — | **+ P5 (Worker side): catalog reads and media cache headers.** Browse loads the catalog with ONE `GET /api/catalog?all=1` (no COUNT, cap 5000, paged continuation past it) instead of COUNT+SELECT+MAX per 200 rows: measured on local D1 with 3000 rows, 157k → 7.7k rows read per uncached load. The response is edge-cached (`caches.default`, key = the read params only, sorted) with `Cache-Control: public, max-age=30, stale-while-revalidate=30` and a body-digest ETag answering `If-None-Match` with 304 (MAX(catalog_version) is per-row and misses most edits, so it cannot be the ETag). `?id=` resolves `#/watch?id=` in one indexed lookup (`idx_catalog_meta_id`, migration 0005: 5.4k → 4 rows read), falling back to the catalog for legacy derived ids; upload-complete now persists `catalog_meta.id` (catalog-sync's `make_media_id`, kept on re-upload). Published `.zmbc` + thumbgrid carry `Cache-Control: public, max-age=86400` (not immutable: recompress rewrites in place); `worker-ts/scripts/cf-media-cache-rule.sh` creates the media-host Cache Rule (operator runs it). |
| 2026-10-07 | — | **OPUS.md 2026-10-06 fix pass, verified and repaired.** A re-check of the 10-06 "fixed" statuses found many were not: S3 (dummy hash still undecodable → login timing oracle intact), F2, D13, P-bug, wasm `--no-opt`, and a **D8 regression** (a 1 MiB keyframe ceiling rejected every 640×480 32bpp keyframe), plus a D2 cap that assumed 48 kHz and a red clippy gate. Fixed: **worker** S1 (cron deletes stale staging), S2 (sidecars deleted with the video), S3, S11 (`catalog.hidden` = admin visibility ceiling, migration `0004`), D13 (64 MiB per-GOP cap), F2 (mock secret refused); **parsers** D2 (native decoders use `gop_audio_cap`), D3 (lazy batch buffer), D7 (exact worst-case `gop_video_uncompressed` bound), D8 (physical bound only; 4K 32bpp parses), D9 (30 s span, Opus ≤ 2 ch), D10 (sample rate 1000–384000 Hz); **web** lazy-route race + chunk-load error from `051899db`, F2 tree-shaken, `type` mapping, wasm-opt back + release LTO (decoder 916 → 812 kB), `_headers` outDir, auth listener leak, catalog loop, D9/D13 client caps. **Uploads:** a finished upload can't be re-sent, upload-complete 409s an identical file already published by the same user, and the success card offers "Upload another" (auto-redirect removed). **Operator:** apply `worker-ts/migrations/0004_moderation_ceiling.sql` (and check `0003` is applied — CI still runs `schema.sql`, S18). Commits `d27565fd`, `db4834f4`, `80909297`, `2fa39133`, `1eff82bf`. |
| 2026-10-06 | — | **Daily operator report — Worker Cron Trigger (`worker-ts/src/report.ts`, `0 6 * * *`).** Two parts, one run. **Bucket sweep:** every R2 object must be registered — a catalogued `.zmbc`, one of its sidecars (`-thumbgrid.avif` / `.meta.json` / `.thumb.avif`), its `catalog_meta` thumbnail, the manifest, or an in-flight upload (unexpired pending grant); anything else is an **orphan** (e.g. a `PUT` whose upload-complete failed), and a catalogued video whose object is gone is **missing**. Report only — it never deletes. **Digest:** new users, new videos and moderation removals since the previous run. The latest report is stored in D1 `operator_reports` (migration `0002`) and shown on the admin Stats tab (`GET /api/admin/report`; `POST` = run now). Mail goes through a Cloudflare Email Routing `send_email` binding `DIGEST_EMAIL` (+ `DIGEST_TO` / `DIGEST_FROM` vars) — the digest whenever something changed, sweep findings weekly (Mondays); no binding, no mail, the stored report still updates. The binding is **commented out** in `wrangler.toml` until Email Routing is enabled on the zone. **Schema changes now ship as numbered files in `worker-ts/migrations/`**, applied with `wrangler d1 migrations apply`. New `report.test.ts` (5: `registeredKeys`, `buildReport` orphans/missing/digest across a paginated listing, `digestText` weekly gating). Commit `ae059cf3`. |
| 2026-10-06 | — | **Unique usernames, short user ids, short upload keys.** Users are identified by their username, unique case-insensitively (`idx_users_name`, `COLLATE NOCASE`); registration answers **409** "username already taken", a racing duplicate caught by the unique index included. `user_id` is now an opaque `u` + 8 hex (was `user_` + 32 hex), retried on collision; upload keys are `{prefix}u/<user>/<6 hex>-<name>.zmbc` (was a UUID). A drawn key that was **ever** granted or catalogued is redrawn, never reused — the grant upsert would reopen it and the upload would overwrite that video; five misses answer 503. Migration `worker-ts/migrations/0001_short_user_ids.sql` shortens existing ids in every table (applied to prod; outstanding JWTs carry the old `sub`, so users log in again; keys already issued under `u/user_…/` are not moved). Also fixed: in Worker mode the register form created a browser-local mock account the Worker never saw — it now calls `/api/auth/register`. New `login.test.ts` (6); `presign.test.ts` +2 (redraw a taken key, 503 on exhaustion). Commit `18fa4961`. |
| 2026-10-05 | — | **"No seek index found" on Worker-catalog entries.** `fetchWorkerCatalog` (`manifest.ts`) used bare object keys as entry URLs, so the player fetched them same-origin and got the Pages SPA fallback (200 `text/html`). Entry `url` / `thumbnail` are now resolved against the media base with `join()`, as the static-manifest path already did. New `manifest.test.ts` case. Commit `742ed8bc`. |
| 2026-10-05 | — | **Auth buttons unstyled on normal screens.** The whole Auth UI block of `style.css` sat inside an unclosed `@media (max-width: 400px)`, so auth buttons fell back to white UA buttons above 400 px; block closed, and bare links now take `var(--accent)`. Commit `adf7e327`. |
| 2026-10-05 | — | **Studio catalog lookup: exact-key filter, per-user key path kept.** `/api/catalog?q=<full key>` built a ~120-byte LIKE pattern, past D1's 50-byte cap ("LIKE or GLOB pattern too complex"), and studio rebuilt the key from the basename, dropping `u/<user>/`. The Worker's `/api/catalog` gained an exact `key=` filter and returns 400 for an over-long `q`; studio derives the key from the URL path (`objectKeyFromUrl` in `media-base.ts`, 3 new `media-base.test.ts` cases). Commit `af91bff8`. |
| 2026-10-05 | — | **upload-complete 500 "catalog write failed".** The Worker inserts `catalog.created_at` (and the admin list sorts on it), but the column was missing from `docs/schema.sql` and therefore from prod D1. Column declared in the schema (and `ALTER`ed in prod); the catch now logs the D1 error so `wrangler tail` shows it instead of an opaque 500. Commit `db9e5152`. |
| 2026-10-05 | §W18 | **Upload portal goes through the Worker; presign targets `zmbc-media`.** With `ZMBC_API_BASE_URL` set, `#/upload` now uses the Worker contract — `POST /api/presign-upload` → presigned R2 `PUT` → thumbgrid presign + `PUT` (while the grant is still pending) → `POST /api/upload-complete` (server-side validation + catalog row from the form metadata) — instead of the presigned-POST relay, which stays the local-dev path. The Worker's presign signed for the non-existent `zmbc-media` bucket against a bucket-named endpoint; `wrangler.toml` now sets `R2_BUCKET_NAME = "zmbc-media"` and the account-id `R2_ENDPOINT`. Studio save read the JWT from `sessionStorage` (always empty) — now `localStorage`. New `tests/upload-worker.spec.ts`; `upload-direct-thumbgrid.spec.ts` repaired (it broke when upload became auth-gated, and its mock hosts were blocked by the F3 CSP). CSP (`scripts/csp.mjs`) now allows the origins of the configured `ZMBC_*_BASE_URL`/`ZMBC_S3_UPLOAD_URL` automatically, and the Pages deploy adds the R2 S3 endpoint, so neither depends on `ZMBC_CSP_EXTRA_SOURCES`. **Operator:** the `zmbc-media` CORS rule must allow `PUT`. |
| 2026-10-01 | §W18 | **The Rust `zmbc-worker` is DELETED — `worker-ts` is the sole production API.** Two Workers were bound to the same D1 + R2 with different rules (OPUS.md W18): Argon2id vs PBKDF2 on the same `users` table, the `admin` role read from a client-supplied JWT claim in Rust vs the DB in TS, broken SET/bind ordering in Rust `update_metadata` (always 500), different validation and delete semantics — and neither set `workers_dev = false`, so behaviour depended on which hostname a request hit. **Decision: TS wins.** Every security finding (W1–W4, W6, W7, W9, W10, W12–W15, W19) had already been fixed there; the Rust worker kept the residuals. Its one unique capability — server-side WebP/PNG8 sheets via `zmbc-worker-sheet` — lived on `POST /api/process`, which returns 501 in both workers, so nothing deploys it; grids now come from `catalog-sync` (`zmbc-inspect thumbgrid` → AVIF) and the browser. **Code:** the `deploy-worker` CI job is removed, `crates/zmbc-worker/` is **deleted from the repo** (with its `Cargo.lock`, `wrangler.toml(.example)` and the workspace `exclude` entry — `cargo metadata` now lists 9 members) and every reference updated across `Cargo.toml`/`Cargo.lock`, `.gitignore`, `README.md`, `VERSIONING.md`, `CHANGELOG.md`, `knowledge.md`, `docs/DEPS.md`, `docs/RELEASE-0.2.0.md`; `zmbc-worker-sheet` survives as a tested workspace member with no deployed consumer. `worker-ts/wrangler.toml` keeps `workers_dev = true` for now: no custom domain/route is declared, so `false` would leave the Worker with no ingress at all — flipping it is the intended W18 hardening but must land with a matching `routes`/`custom_domain` entry. **Bug found on the way:** `worker-ts` pinned `wrangler ^3.80.0`, but the `[[ratelimits]]` binding implementing the W15 edge rate limiting needs ≥ 4.36.0 and is **silently dropped** by older versions — a local deploy would have taken the limiter offline with no error. Bumped to `wrangler ^4.36.0` (resolves 4.145.0) with `@cloudflare/workers-types ^5` (ERESOLVE against wrangler's peer range), verified by dry-run that `env.RATE_LIMITER (60 requests/60s)` still binds. **CI gap closed:** `worker-ts` had no job at all — no typecheck, no tests — which is how the drift survived three commits; a new `worker-ts` job runs `npm ci`, `npm run typecheck`, vitest and `wrangler deploy --dry-run` (the dry-run is the canary for a silently-dropped binding). **Left for the operator:** delete the `zmbc` script in the Cloudflare dashboard (it is no longer built or deployed, but stays reachable until removed), then run the OPUS.md deploy checklist. |
| 2026-10-01 | §W18 | **CI auto-deploy for the production Worker (`worker-ts`, script `lowres-stream`), plus a correction to the ingress claim.** New `.github/workflows/deploy-worker.yml` — push-to-`main` (paths-filtered to `worker-ts/**`, `docs/schema.sql` and the workflow itself) plus `workflow_dispatch`, `concurrency: deploy-worker` with `cancel-in-progress: false` so two deploys can never race, and `environment: Cloudflare Prod` so credentials resolve and approval gates can be attached later. The job re-runs the same gates as the `worker-ts` CI job (tsc, the 72 vitest upload-security tests, `wrangler deploy --dry-run`) **before** publishing, so a push that skipped CI still cannot ship broken code, and it fails loudly with a real explanation when the Cloudflare variables are unset so forks cannot deploy by accident. **Schema before code:** the job applies `docs/schema.sql` with `d1 execute --remote` *before* publishing, because `upload-complete` returns 500 without `pending_uploads` and `moderation_tombstones` (W3/W8). The file was audited for idempotency first — zero `ALTER`, zero `DROP`, every `CREATE` is `IF NOT EXISTS` — so re-running it each deploy is a no-op on an up-to-date database. **The ratelimits assertion is a real gate, not decoration:** the dry-run output is captured and the job exits 1 unless `RATE_LIMITER` is among the resolved bindings, because wrangler < 4.36.0 drops `[[ratelimits]]` silently and would deploy the W15 edge rate limiting disabled. Verified by deleting the `[[ratelimits]]` block locally and confirming the guard fires (exit 1), then restoring it. **Correction — `workers_dev` is `true`, not `false`.** The retirement commit set `workers_dev = false` on the strength of "the custom domain is the only ingress", but `wrangler.toml` declares **no route or custom domain**: deploying that config would have left the Worker with no ingress whatsoever and 404'd the whole API on the first deploy. Flipped back to `true` (workers.dev remains the ingress) with the file documenting that `false` is the intended W18 hardening but must land together with a matching `routes`/`custom_domain` entry in the same commit. ROADMAP/KANBAN corrected to match. **Operator prerequisites (not automated):** `wrangler secret put JWT_SECRET` (≥ 32 chars — a deploy does not create it and the Worker fails closed without it, W13); a token with Workers Scripts:Edit + D1:Edit, which the Pages-only token from `deploy-web-platform.yml` does **not** have; and deleting the retired `zmbc` script in the dashboard. |
| 2026-10-01 | §W18 | **First real test suite for the deploy target: the `worker-ts` upload-security path (72 tests).** `worker-ts` shipped with zero tests; these cover the four properties an attacker would attack — **presign key policy** (W5/W6: keys are namespaced `{prefix}u/{user}/` and derived server-side, a client-supplied `key`/`object_key` is ignored, traversal in a filename cannot escape the namespace, the SigV4 URL is an exact-key `PUT` with no `starts-with` prefix policy and a signature that differs per key, the content-type allowlist is exact-match so prefix/suffix variants are refused, the size cap is shared with upload-complete, missing R2 credentials fail closed), the **`pending_uploads` grant lifecycle** (W3: a key outside the caller's namespace, with no row, owned by another user, already consumed, or expired each get their own distinct refusal; the grant is consumed in the same atomic batch as the catalog and meta writes), **ownership takeover** (W3: a row owned by another user is rejected with no write at all, while same-owner and null-owner rows re-upload normally; the upsert's `ON CONFLICT` branch is asserted never to mention `owner_id`, and the bound value is the token subject, not the request), and **moderation tombstones** (W8: a tombstoned key is refused before the object is read and before any grant is consumed). Also W4 — the `.zmbc` bytes are real containers built by a test helper, so the parser and its CRC-32C checks run for real; a tampered header CRC, a tampered ZIDX CRC, an index/header count disagreement, a bad version, zero dimensions, truncation and non-`.zmbc` bytes are each rejected, and client-supplied `total_gops`/`frame_count`/`width`/`height` are proven to be ignored in favour of the file's. **The doubles are held to the same bar:** the CRC oracle is an independent bitwise implementation (the handler's is table-driven) pinned to the published `0xE3069283` check value, and the fake D1 *throws* on any unrouted query so a 403 assertion can never pass because of a silently-empty result set. **Mutation-verified** — reverting each guard (tombstone check, takeover rejection, namespace check, consumed-grant check, key namespacing, content-type allowlist, size cap, thumbgrid target check, grant INSERT, and the dot-collapse fix below) fails the suite. **Bug found and fixed:** `sanitizeFilename` stripped `/` but kept interior dots, so a filename like `a..b.avi` produced a key containing `..` — which `upload-complete` rejects outright. Presign would sign a key its own completion endpoint refused, so such an upload could never finish; dot runs are now collapsed to one. 72 tests green, `tsc --noEmit` clean (`skipLibCheck` added — vitest's bundled types reference NodeJS globals this project deliberately does not install, and `@types/node` collides with workers-types). |
| 2026-09-29 | — | **Version 0.3.0 release prep: CRT shaders milestone + auth/UI polish.** (1) **Better CRT shaders shipped** — the CRT tier was rewritten to one source-space shader (`CRT_LITE_FRAGMENT`) with linear-light, sharp-bilinear columns, luminance-dependent Gaussian beam per source row, brightness-neutral masks, boost fading with effects, optional curvature+vignette. CRT Deluxe (`crt-deluxe.ts`) ports the desktop `crt.rs` pipeline: nine platform presets, Details/Wear/Curvature sliders, warp, chromatic aberration, additive bloom, C64 composite artifacts, drift, noise, flicker, vignette, ghosting accumulator (burn-in not ported); lazy compilation with CRT-tier fallback. Shared `display-controls.ts` drives both players (grouped CRT select, Deluxe panel, `C`/`A`/`S` shortcuts). (2) **Auth/UI polish**: settings gear inline in every view header; nav links (Player/Encode/Studio/Upload/About) moved into settings popup (fixed-position, anchored under gear). Auth button/dropdown use theme-aware `color-mix(var(--accent))` instead of hardcoded gold. Studio editor enabled on public site (auth-gated, requires login); upload portal enabled (auth-gated). Admin panel: non-admins redirected to browse, admin link in settings popup only for admins. CSP: `api.pouet.net` allowed in `connect-src` for search API. (3) **Version bump**: all workspace crates 0.2.0 → 0.3.0; web platform 0.1.0 → 0.3.0; version displayed in settings popup footer. |
| 2026-09-28 | — | **OPUS.md remediation batch 4: encoder/decoder performance (P1, P2) + the Content-Security-Policy (F3).** P1: `ZmbzEncoder` now holds one `zstd::bulk::Compressor<'static>` per encode run and reuses it across all GOP chunks (each `bulk` call built a fresh context in WebSys — ~72 ms per 2 KB input vs ~4 µs reused, ~50× slowdown that dominated encode time), and the SUB trial compresses at fast level with only the winner re-compressed at full level. P2: the wasm decoder keeps a held-open `GopStream` after a batch and steps it frame-by-frame in `decode_frame` (subsequent-frame fast path) instead of replaying the container from GOP 0 on every frame — full-buffer playback drops from O(n²) per session to O(n) per frame; the stream is invalidated on seek/block-decode paths and re-armed from the batch the seek landed in. F3: one origin-agnostic CSP (`scripts/csp.mjs`) ships three ways — build-injected `<meta http-equiv>` in index.html (vite plugin), a literal in `public/_headers`, an `add_header` in `backend/deploy/prod/nginx.conf`; every inline script is pinned by SHA-256 hash (unhashed inline scripts fail the build), `wasm-unsafe-eval` only (never `unsafe-eval`), Google Fonts + `blob:` pinned, and `ZMBC_CSP_EXTRA_SOURCES` widens img/media/connect only; a vitest guard suite (`tests/csp.test.ts`) asserts the three literals stay in sync; the deploy workflow passes the variable through. Gates: zmbc-core 223 tests, wasm32 clippy clean (decoder + encoder), platform vitest 330/3 (+5 CSP tests), `tsc --noEmit` clean, prod build emits the meta CSP, doc checks green.

| Date | ID | Summary |
|---|---|---|
| 2026-09-28 | — | **OPUS.md remediation batch 4: encoder/decoder performance (P1, P2) + the Content-Security-Policy (F3).** P1: `ZmbzEncoder` now holds one `zstd::bulk::Compressor<'static>` per encode run and reuses it across all GOP chunks (each `bulk` call built a fresh context in WebSys — ~72 ms per 2 KB input vs ~4 µs reused, ~50× slowdown that dominated encode time), and the SUB trial compresses at fast level with only the winner re-compressed at full level. P2: the wasm decoder keeps a held-open `GopStream` after a batch and steps it frame-by-frame in `decode_frame` (subsequent-frame fast path) instead of replaying the container from GOP 0 on every frame — full-buffer playback drops from O(n²) per session to O(n) per frame; the stream is invalidated on seek/block-decode paths and re-armed from the batch the seek landed in. F3: one origin-agnostic CSP (`scripts/csp.mjs`) ships three ways — build-injected `<meta http-equiv>` in index.html (vite plugin), a literal in `public/_headers`, an `add_header` in `backend/deploy/prod/nginx.conf`; every inline script is pinned by SHA-256 hash (unhashed inline scripts fail the build), `wasm-unsafe-eval` only (never `unsafe-eval`), Google Fonts + `blob:` pinned, and `ZMBC_CSP_EXTRA_SOURCES` widens img/media/connect only; a vitest guard suite (`tests/csp.test.ts`) asserts the three literals stay in sync; the deploy workflow passes the variable through. Gates: zmbc-core 223 tests, wasm32 clippy clean (decoder + encoder), platform vitest 330/3 (+5 CSP tests), `tsc --noEmit` clean, prod build emits the meta CSP, doc checks green. |
| 2026-09-28 | — | **OPUS.md remediation batch 3: W12 password-hashing cost + W15 non-D1 rate limiting.** PBKDF2 iterations raised 100k → 600k (OWASP 2023 SHA-256 guidance); the count lives in the hash string and `verifyPassword` honours it, so existing 100k hashes verify unchanged; the verification iteration count is now bounded (10k..2M) so a malicious stored hash cannot turn login into a CPU-amplification self-DoS; the login.ts dummy hash tracks the current default so anti-enumeration cost stays ≥ real cost. The hot-path limiters moved OFF D1 onto the Workers Rate Limiting binding (`[[ratelimits]]` in wrangler.toml, counters at the edge, zero D1 writes): public catalog GET 60/min (previously one D1 WRITE per GET — the Free-plan 100k-rows/day exhaustion + fail-closed 429 vector), login burst 10/min per IP/email, upload burst 6/min; hourly/daily upload quotas and the failure-counter lock stay in D1 (auth-gated, low-volume, >60s windows). Edge-limiter errors fail open (auth still gates mutations); an in-isolate fixed-window fallback keeps `wrangler dev` behaviour identical without the binding. `node_compat` dropped (no node built-ins used). worker-ts tsc clean. |
| 2026-09-28 | — | **OPUS.md remediation batch 2: decompression-bomb caps (D1, D2), index/AVI bounds (D4, D5), mock-auth gating (F2).** D1: `zlib_decompress`/`zstd_decompress` no longer treat `max_output == 0` as "uncapped" (a 16 KB payload was reproduced inflating to 512 MiB) — 0 is refused, and `decode_gop_atomic` rejects a GOP whose `gop_video_uncompressed == 0` outright; new regression test. D2: audio decompression caps derive from the GOP's §R.8 sample span (`ZmbcHeader::max_gop_audio_payload_bytes(start, frames)` = span × channels × bytes/sample × 2 + 64 KiB FLAC allowance) `.min()`ed with the declared u32 at all three wasm audio sites — the declared value alone allowed a 4 GiB inflate. D4: the wasm encoder clamps `gop_size` to 1..=255 and `IndexEntry::write` now ERRORS above 255 instead of silently saturating the §E.7 u8 (wrong seeks + misplaced audio); the upload UI max drops 4096 → 255. D5: AVI `next_chunk` bounds the declared size by `movi_remaining` and grows the buffer by read instead of pre-zeroing up to 1 GiB from a 100-byte file. F2: the frontend mock-auth machinery (bundled JWT_SECRET, sign/verify, localStorage user DB, mock login button) compiles only under `import.meta.env.DEV` **and** an explicit `VITE_MOCK_AUTH=true` — the production bundle ships neither. zmbc-core 223 tests, zmbc-avi 33, platform vitest 325/3, tsc clean. |
| 2026-09-28 | — | **OPUS.md remediation batch: worker upload/auth hardening (W3, W4, W5, W6, W7, W9, W10, W13, W14, W19) and the featured-carousel XSS (F1).** TS Worker: upload-complete now requires an unconsumed `pending_uploads` grant issued to the caller's own key namespace (`{prefix}u/{user}/…`), rejects keys owned by another user (no `owner_id` takeover), validates the container with the real FORMAT.md offsets (32-byte header content, at-start ZIDX, u32-count + 5-byte entries) including both chunk CRC-32Cs and index/header cross-checks — all counts come from the file, none from the request — and writes catalog+meta+grant-consumption in one `db.batch` with `moderated = 0` and a server-derived uploader; descriptive fields only (visibility enum, no featured/popularity/ranked/thumbnail). Presign issues a presigned **PUT** (R2 has no S3 POST) with a corrected SigV4 query signature, exact-key coverage, `MAX_UPLOAD_BYTES` size bound, per-user keys, and the pending-grant row. Admin role is read from the `users` table on every request; delete removes the catalog row (meta cascades) + R2 objects and writes a `moderation_tombstones` row checked by upload-complete; `/api/admin/users/:id/admin` matches the frontend; route params percent-decoded. JWT: `exp` required, `iss`/`aud` pinned, secret ≥ 32 chars; the impossible double-submit CSRF dropped in favour of exact Origin/Referer checks with dev-only localhost and a real CORS allowlist + preflight; login rate limits keyed per-IP and per-email counting only failures, register/login anti-enumeration with dummy-hash verification and generic errors, password cap 256. update_metadata: bind values pushed in SET order and chained `.bind(...).run()` (the discarded-bind always-500 fixed). Schema: `pending_uploads` + `moderation_tombstones` tables (apply via D1 migrations). Rust Worker: W1 fixed (base64url decoded without alphabet rewrite; HMAC key imported with `verify` usage) so JWT routes actually work; `/api/process` admin-gated and returns 501 (was an unauthenticated R2-writing decode oracle). Frontend: F1 stored XSS in the featured carousel fixed — the thumbnail is assigned via the CSSOM (`setProperty`) after mount instead of an interpolable `style="…"` attribute. Platform vitest 325/3, shared 651, worker-ts tsc clean, wasm32 clippy `-D warnings` clean. |
| 2026-09-28 | — | **Settings gear inline in every view header; nav links (Player/Encode/Studio/Upload/About) moved into the settings popup.** The gear was a `position:absolute` body child pinned top-right, colliding with header content and disconnected from the other header buttons; it is now created once in `main.ts` and re-parented into a per-view `#settings-slot` after every route render (short retry loop since encode/studio/watch render asynchronously), styled like the auth/back buttons. The popup gains a Navigate section with the links the headers dropped, is `position:fixed` anchored under the gear at open time (no more clipping by header overflow or fullscreen stacking), and the `58px` right-padding reservations in `.watch-header` are gone. Headerless views (feature-disabled, errors, `#/player`) fall back to a fixed top-right `.settings-btn-float` so the gear stays reachable everywhere. `settings-popup-about` replaced by the shared `.settings-popup-link` row style. Platform vitest 325/3, tsc clean, element-ids green. |
| 2026-09-28 | — | **Frontend batch re-landed (auth button on all views + `#/admin`) and the Worker API base defauled to empty.** The 2026-09-14 security-batch frontend work was silently lost from the tree (a pre-commit stash/restore dropped the tracked-file edits after the worker commits landed) and is recovered from the hook's stash patch: `renderAuthButton` in every routed view's nav (browse/watch/encode/upload/studio/about), the nav "About lowres" link renamed "About" (both occurrences — including the offline-page header), the new `#/admin` operator route with `__adminCleanup`, and the bundled demo assets. Found because the vitest run failed 9 `manifest.test.ts` cases: the batch also hardcoded `https://lowres-stream.example.workers.dev` as the `__ZMBC_API_BASE_URL__` fallback, so `loadManifest()` tried the Worker catalog API first in every test (the stubbed fetch got consumed by an unexpected prod call) and dev builds would ping prod before falling back. The base now defaults to `""` like the sibling `__ZMBC_*__` vars; prod opts in via the new `ZMBC_API_BASE_URL` repo variable in `deploy-web-platform.yml` (the read-only public site stays static-manifest-only). Validation: platform vitest 325 passed/3 skipped, player-shared 651 passed, `tsc --noEmit` clean. Repo hygiene in the same landing: `.gitignore` gains wrangler dev state, built worker wasm, farm data outputs and conflict-file patterns; the stray unreferenced `public/test-fixtures/` fixture is ignored (kept on disk).
| 2026-09-27 | — | **Critical/high security fixes for production Worker API.** (1) **Auth hardening:** JWT secret now required via `wrangler secret put JWT_SECRET` (no dev fallback); exact-match Origin/Referer validation for CSRF (no prefix matching); CSRF tokens issued on login with `Secure; HttpOnly; SameSite=Strict` cookies. (2) **Presigned URLs:** full AWS SigV4 signing implemented using Worker Web Crypto API (replaced placeholder). (3) **Authorization:** `owner_id` added to catalog; ownership checks on `/api/upload-complete` and `/api/catalog/:key` (403 if not owner). (4) **Rate limiting:** catalog endpoint 60 req/min/IP; login 10/hr/email; all via D1 atomic upsert with RETURNING. (5) **Error sanitization:** all internal error details removed from responses. (6) **Register/login endpoints:** `POST /api/auth/register` + `POST /api/auth/login` with Argon2id password hashing; `POST /api/auth/logout`. (7) **Frontend auth:** mock auth only on localhost; production uses Worker `/api/auth/login`. (8) **Schema:** `users` table + `owner_id` FK on `catalog`. All clippy/workspace tests pass; 322 frontend tests pass.

| Date | ID | Summary |
|---|---|---|
| 2026-09-24 | — | **Security hardening: presign relay object policy, crafted-input decoder crashes, studio save target, per-frame allocation** (review: workspace `OPUS.md`, 2026-09-24). (1) **Presign relay:** the upload token ships in the public bundle, and the relay accepted any bare filename (incl. `manifest.json`) with a client-chosen `Content-Type`, overwriting freely. Now it writes only `<name>.zmbc` / `<name>-thumbgrid.avif` / `<name>.meta.json` (charset `[A-Za-z0-9._-]`), sets headers itself, never overwrites a `.zmbc` (409), requires the HMAC grant returned by a video's own upload to replace its thumbgrid (403), refuses oversized bodies from `Content-Length` before spooling (411/413), caps sidecars (`.meta.json` 256 KiB JSON object, grid 32 MiB), type-checks sidecar → manifest fields, serialises the manifest read-modify-write, bounds concurrent `.zmbc` validation, stops echoing S3 errors, and takes an optional `RELAY_PUBLIC_URL`. Residual: a token holder can still add new videos and edit any `.meta.json` — needs per-user auth. (2) **Decoder:** `read_chunk_payload` no longer allocates the file-declared length up front (≤ 1 MiB, grows with real bytes); the wasm player verifies the header chunk CRC and requires exact length + CRC on `GOP\0` chunks; all wasm decompress sites go through `decompress_gop_video` (physical bound via the new shared `max_gop_video_uncompressed`, ≤ 1 GiB) and RGBA reservation is capped; AVI header sub-chunks capped at 64 KiB with 1..=8192 dimensions (no `as u16` truncation); ZMBV inflate output capped. (3) **Studio:** opens/saves only a `.zmbc` from the site or configured media origins, save name derived from that URL (`studioMetaFilename`); relay token only sent to the relay's origin (studio + upload); route error messages escaped. Upload page maps names to the relay charset and derives all three keys from one sanitised name. (4) **Player:** `decodeFrameAt` copies into one reused buffer instead of `new Uint8Array` per frame. catalog-sync / catalog-admin / encode farm findings deprioritised (local, temporary tools). Tests: chunk 4 GiB length; 8 wasm `hardening_tests`; 2 AVI; 1 ZMBV; 9 relay policy tests; decoder buffer reuse; `aspect.spec.ts` now recomputes the header CRC. Known gap: the studio saves `<stem>.meta.json` at the prefix root for foldered videos. |
| 2026-09-23 | — | **Web player: pixel-aspect scaling + two-tier CRT emulation.** (1) **PAR applied:** the header's `display_aspect_ratio` byte was parsed but never used, so 320×200 played at 16:10; `Renderer.setPixelAspect` now stretches rows by 1.2 for `PAR_4_3` (320×200 → 4:3), with a persisted **4:3 / 1:1** toggle (`A`). `padding` keeps a whole-multiple width and a `round(H·1.2·n)` height (exact at n = 5, 10). (2) **Scaling:** sharp bilinear prescales **per axis** (`scaling.ts` CPU mirror updated), so the one-tap NEAREST fast path now covers any per-axis integer multiple; `padding` falls back to the shader instead of a skewed nearest when the canvas is not an exact multiple (mitigates the latent multi-res stretch); new **Smooth** (plain bilinear) mode. (3) **CRT tier rewritten:** the four fixed output-space presets (a ~4 px `sin(gl_FragCoord.y)` unrelated to the picture) became one source-space shader `CRT_LITE_FRAGMENT` — linear-light, sharp-bilinear columns, one luminance-dependent Gaussian beam per SOURCE row, brightness-neutral aperture-grille / shadow / slot masks faded out below 3 px per source px, boost that fades with the effects, optional curvature + vignette. Presets (Scanlines, Shadow Mask, Aperture Grille, Slot Mask, Arcade) are uniform sets over one program: one draw, no FBO (the old CRT path needed a scale pre-pass). (4) **CRT Deluxe:** new `crt-deluxe.ts` ports the desktop `crt.rs` pipeline — the nine platform presets, Details / Wear (destruction) / Curvature sliders, warp, chromatic aberration, additive bloom, C64-only composite artifacts, drift, noise, flicker, vignette and the ghosting accumulator (burn-in not ported) — as a post pass over the CRT-tier image, compiled lazily; if its framebuffers cannot be created it falls back to the CRT tier and notifies. (5) **Controls:** new shared `display-controls.ts` drives both `#/watch` and `#/player` (grouped CRT select, ⚙ Deluxe panel, `C`/`A`/`S` shortcuts ignored in form fields); scaling, aspect, CRT choice and Deluxe sliders are all persisted (the CRT choice used to reset on every load). Programs compiled at startup went 7 → 3. Tests: renderer (PAR fit, per-axis fast path, one-pass CRT, lazy Deluxe + fallback + dispose), scaling mirror, shader pairings/presets, preferences, `display-controls.test.ts`; Playwright `crt-brightness.spec.ts` rewritten (brightness, one gap per source row at 36/45 rows, fade-out at 1.1 px/row, mask tint; compile group tagged `@matrix` for Firefox/WebKit) and new `aspect.spec.ts`. |
| 2026-09-16 | | **`--from-zmbc --audio-codec opus` silently skipped the resampler — any non-48 kHz source played ~8.8% fast.** `effective_audio_sample_rate` returns a hardcoded 48000 for Opus, which is right for the header field it is documented to serve (on the ffmpeg path libopus really has resampled). The `--from-zmbc` path has no ffmpeg: it slices the decoded source PCM at `src_sample_rate`, but called `effective_audio_sample_rate` at the `write_zmbc_reencode` call site and handed that header-intended 48000 down as the *source* rate — so `encode_gop_opus_raw`'s gate (`source_rate == OPUS_SAMPLE_RATE`) skipped the resampler and 44.1 kHz PCM reached a 48 kHz encoder relabelled, not converted. Because each GOP's slot is still sized from the video framerate, the short stream was silence-padded to fit: ~8.1% of every GOP was a periodic gap, on top of the speed-up. **Fix:** the two quantities no longer share a call — `write_zmbc_reencode` takes `source_audio_sample_rate` (the rate the PCM slices are actually at, feeding both the encode and the `source_frames_before` phase seed) and applies `effective_audio_sample_rate` itself for the header alone. Plumbing only; the phase-correct `Resampler` already existed. `run_encode_from_flat` (FLAC/None, where the transform is the identity), the ffmpeg path and the wasm encoder already kept the rates apart and were never wrong. **Test:** `e2e_from_zmbc_opus_resamples_non_48k_source` — a 44.1 kHz 440 Hz-sine fixture at `--keyframe-interval 4`, decoded through an independent §6.35 oracle; each GOP's 2940 source samples must fill its 3200-sample R.8 slot, so the assertion is that the **last 5 ms carries signal**. Sample count alone cannot catch this — the silence pad keeps the slot full, which is why `verify` stayed green and why the originally-sketched assertion would not have worked. Mutation-verified: tail RMS 71 vs 5428 with the fix reverted. Also corrected two docs that encoded the ambiguity the bug lived in — `FORMAT.md`'s `Audio Sample Rate` row (it is the **stored** stream's rate, always 48000 for Opus) and `e2e_opus_audio_pipeline.rs`'s note claiming it held the source rate. |
| 2026-09-15 | — | **Web-player render path: measured, repaired and optimized for low-end GPUs (Raspberry Pi 4).** Prompted by a Pi 4 report of slow rendering. **(1) Repaired `details-overlay.ts`**, which was a half-finished incremental-DOM rewrite in the working tree that did not parse (`tsc` TS1005 ×2 — the frontend did not build). Three live defects came with it: `setActiveTab`'s `forEach` callback parameter shadowed the method argument, so every comparison was `Element === string` and no tab ever switched; the `_visible` / `_editorInputFocused` guards were dropped when `_render()` was inlined into `render()`, so the overlay rebuilt ~700 lines of markup *every frame even while closed*; and `buildDetailsOverlayHTML` was stubbed to a literal string, silently gutting the ~70-case test file built on it (the template is now extracted back into that pure function, which `DetailsOverlayRenderer` calls for the initial build — one definition, tests keep their subject). Also fixed: three ids the incremental path writes to (`dov-gop-boundary`, `dov-audio-timeline`, `dov-audio-decode`) did not exist in the template, so those rows would have frozen at first-render values; `fpsEstimate` divided by a zero mean (`Infinity fps`); and the fetch-policy editor stopped reflecting clamped values after Apply (new `DetailsOverlayRenderer.invalidate()` forces a full rebuild, since INPUT `value=` attributes are static structure the fast path never touches). The overlay-id rename `stat-blocks-decoded` → `dov-blocks-decoded` was followed in `far-backward-seek.spec.ts` rather than reverted — `cacheElements()` keys on `[id^='dov-']`, so reverting would have silently dropped that counter from per-frame updates. **(2) Added render/presentation instrumentation.** `Renderer.timing` records `uploadMs` (`texImage2D`) and `drawMs` per frame; both players measure presentation latency as upload-start → next `requestAnimationFrame` (the compositor tick), sampled one-at-a-time so the measurement cannot congest the frame. The overlay's Performance tab gained **Render**, **Present** (each `last · mean · p95` — p95 because the failure mode is a run that averages fine and spikes every GOP) and **Frame budget** (`mean(decode)+mean(render)` as a share of the frame interval; uncoloured when healthy, amber ≥75 %, red ≥100 %). **(3) Console reporting** (`perf-console.ts`, on by default, `?perf=0` to silence): a one-time collapsed session profile (GPU strings via `WEBGL_debug_renderer_info` — reported as masked, not null, on Firefox/Safari — plus cores/RAM, video geometry and codec, decoder path, output geometry and scale) and a rolling one-line summary every 5 s while playing. The overlay competes for the very budget it measures on a Pi, and a number on screen cannot be pasted into a bug report. **(4) Five render-path optimizations, none of which changes what is drawn:** an integer-scale fast path binds the one-tap `NEAREST` program instead of the four-tap sharp-bilinear shader when the canvas is an exact equal integer multiple of the texture (proved in the doc comment: `f` is zero, `b0 == b1`, all four taps read `floor((i,j)/s)` — the nearest-neighbour texel); the GL context now requests `alpha: false, depth: false, stencil: false` (an opaque blit instead of per-frame compositor blending, and no depth buffer written/resolved per frame on a tiler); `uploadFrame` calls `texSubImage2D` when dimensions are unchanged instead of respecifying GPU storage every frame — the optimization `_texW`/`_texH` were introduced for and never actually performed; the per-frame `getComputedStyle(parent)` + `clientWidth` layout flush in `draw()` is memoized behind a `ResizeObserver` + DPR check, falling back to measure-every-frame where no `ResizeObserver` exists (slower but never stale); and `showFrame`'s per-frame `getElementById` calls are cached with the timecode compared before writing (~29 of 30 `textContent` writes dropped at 30 fps). `desynchronized` deliberately not taken — it can tear. Decoupling the render cadence from the decode cadence is written up but deliberately NOT done: it is the only change here that can affect A/V sync and it needs Pi measurements first. **No Pi 4 was available** — every rationale is read off the source or the hardware's published characteristics, which is why the instrumentation landed alongside. Full analysis, rankings and the open items in `RPI.md`. Validation: shared vitest 604, platform vitest 322, both packages `tsc --noEmit` clean, Playwright 43 green (incl. a new `perf-console` spec asserting the profile, the rolling summary and `?perf=0`), doc-drift 136/0, mermaid 13/0, element-ids 75/0. |
| 2026-09-14 | — | **Anchor-as-button audit: the last `javascript:void(0)`/`href="#"` placeholders are gone.** Audited all 36 anchor sites across both frontend packages. The studio "Watch now" control — an `<a href="javascript:void(0)">` placeholder link — is now a real `<button type="button">`: navigation moved into a `bindEvents` click listener using the router's `navigate()` helper (`#/watch?url=…` built at click time from `state.url`), and `updateWatchButton()` only toggles visibility (the href juggling and `HTMLAnchorElement` cast are gone; CSS needed no change — `.studio-btn-watch` styles both elements identically). `#watch-pouet` in the watch view, a genuine external link, dropped its `href="#"` placeholder: it is `hidden` until a pouet.net href is assigned, and an anchor without `href` is not clickable or focusable (assigning `.href` later still works), so a logic bug can no longer produce a silent scroll-to-top. Everything else checked out as genuine links — hash-nav, external `target="_blank"` links, the conditional-href `watch-tag-link` pills, commit links, and the `createElement("a") + download` blob-save idiom (never rendered); button-like divs (`featured-slide`, watch canvas) already carry `role="button" tabindex="0"`. Platform `tsc --noEmit` clean, 322 vitest green. |
| 2026-09-14 | — | **F1 overlay tab switching actually works now — the inline `<script>` tab switcher was dead code.** The `7fa32da1` tab rework shipped a `<script>` INSIDE the overlay HTML, but the overlay is injected via `innerHTML` and scripts inserted that way never execute per spec, so no tab was ever clickable in the app (only the hardcoded `active` Video panel ever showed; the vitest suite didn't catch it because `buildDetailsOverlayHTML` is a pure string function). Fix: the controller owns tab state — `DetailsOverlayController._activeTab` survives the per-frame innerHTML rebuild, is passed into `buildDetailsOverlayHTML` via the new optional `activeTab` field (defaults `"video"`; tab-bar buttons AND every panel's `active` class are now data-driven), and clicks are handled by the delegated container listener that already survives rebuilds (the `_wire` handler now dispatches `.details-tab` clicks before the fetch-policy `[data-fetch-action]` check). A stale `gop` tab falls back to `video` when `totalGopBlocks <= 1`. Discovered by the `far-backward-seek` e2e, which needs the Cache panel visible to read `#stat-blocks-decoded`: the click had no effect. Playwright suite fully green (46 passed incl. that spec now selecting the Cache tab), platform `tsc --noEmit` clean, shared vitest 568 green. Also this date: `scripts/dev/up.sh` + `lowres-platform/up.sh` export `ZMBC_FARM_FORCE_INTEGER_ZOOM="auto"` (the old `"true"` matched no `avi-to-zmbc.sh` case, silently disabling detection in dev). |
| 2026-09-14 | — | **`zmbc-decoder-wasm` fixture generators wrote to the frontend's pre-move path.** The `#[ignore]`d `generate_gop_fixture` / `generate_multi_res_fixture` tests still wrote to `../zmbc-web-platform/tests/fixtures/` (the `crates/`-era layout), so my e2e-driven `cargo test -- --ignored` run silently recreated the stale `crates/zmbc-web-platform/` directory instead of refreshing the real fixtures. Repointed to `frontend/zmbc-web-platform/tests/fixtures/` and regenerated both — the tracked bytes had drifted from the current builders (`multi_res_2gops` especially, after the /§E.7 format work), and the platform suite (322 vitest) stays green on the regenerated fixtures. Found via an untracked directory appearing mid-session, not a test failure. |
| 2026-09-14 | — | **Stale details-overlay tests updated for the tabbed overlay.** `7fa32da1` reworked the overlay sections into tabs but left 6 `details-overlay.test.ts` tests asserting the old always-visible section layout (5 `details-section-title` count, `Performance Plot` title, boundary section outside the GOP gate). They now assert the tab bar (`data-tab` buttons, 6 tabs when `totalGopBlocks > 1`, 5 otherwise) and the boundary section's new gating (inside the GOP panel, which requires `totalGopBlocks > 1`). Plus 2 workspace-level fixes landed the same day: clippy `-D warnings` cleanup in `zmbc-integer-zoom` (unused imports, `is_multiple_of`, redundant cast, collapsible `if`) and `ZMBC_FARM_*` env forwarding for the three concat worker loops in the encode farm. |
| 2026-09-10 | — | **Upload page's 50–90% progress band now reflects what is actually running.** During a direct `.zmbc` upload the client already renders the per-GOP AVIF thumbgrid in a one-off worker in parallel with the POST (2026-09-07 work), yet the band always ramped "Generating thumbnails (AVIF)…" as if the relay still had that to do. `uploadToS3` now branches the band on the `clientThumbgrid` promise when the body-sent event fires: grid pending → ease-out ramp labelled "Rendering thumbnails…"; grid resolved WITH bytes → rest at 90% "Finishing upload…" (the client grid will overwrite the relay's `<stem>-thumbgrid.avif` right after the POST — no server-side render remains); grid resolved WITHOUT bytes (file > 1 GiB / no AVIF support / worker failure) → the legacy server-side ramp. The promise is consumed without ever delaying the XHR (a 500 ms safety timer falls back to the server-side label), the response path is unchanged, and the pre-rendered transcode-path grid keeps its short-circuit. Debug `[upload]` log lines added at each decision point (skip reason, one-off worker start, render size, which band branch fired, sidecar overwrite). Platform tsc clean, 322 vitest green. |
| 2026-09-10 | — | **New `scripts/zmbv-to-av1.sh` — lossy ZMBV+PCM `.avi` → AV1+Opus Matroska for publishing/sharing.** Complements the lossless `zmbv-repack.sh` (which the `.zmbc` pipeline still wants): libaom-av1 yuv444p full-range bt709 CRF 20 with `tune-content=screen` (palette prediction + intra block copy suit pixel art / text modes), cpu-used 6 (measured: cpu-used 4 both slower and larger on 720×400@70fps), Opus 128k VBR compression_level 10 at 48 kHz, keyframe interval derived from the real rational framerate (`-g` from ffprobe `r_frame_rate`; libaom's ~9999-frame default makes seeking crawl). `AV1_ENCODER=libsvtav1` override for a ~4× faster 4:2:0 result (auto-downgraded pix-fmt guard); `AV1_HALF_RES=1` halving via nearest-neighbour keeps pixel art pixel-perfect. Colour pipeline labelled via `setparams` (with `-color_*` options alongside for container elements — with a filtergraph those options are otherwise silently negotiated away to `unknown`). Pre-flight: encoder-presence grep against `ffmpeg -encoders`, requires libopus (native `opus` encoder is experimental), stream #0:0 ZMBV warning, sign-aware savings line. Records the one "Error parsing Opus packet header" on read-back as an ffmpeg 8.0.1 Matroska→Opus quirk reproducing with zero options — harmless, audio decodes fully. README table row added. bash -n clean. || 2026-09-07 | — | **`#/encode` result card previews and downloads the per-GOP AVIF thumbgrid.** The encode worker already rendered the grid (`render_zmbc_thumbgrid`) before posting the result; `encode.ts` now keeps it, shows the upload page's real-AVIF preview (caption mirrors the server geometry from the AVI probe + GOP size), and adds a "Download thumbgrid .avif" button saving `<stem>-thumbgrid.avif` — so a download-only encode carries its thumbnails too. New `encode-thumbgrid-preview` e2e asserts the preview decodes as real AVIF (ftyp `avif` brand) and the downloaded file is AVIF. Full Playwright suite green (45 passed incl. the earlier upload thumbgrid work + the fixed stale encode-forced-settings assertion). |
| 2026-09-07 | — | **Upload page generates the per-GOP AVIF thumbgrid during the encode (AVI transcode AND direct .zmbc uploads), and AVIF thumbnail quality is raised everywhere.** New Rust `render_zmbc_thumbgrid` in `zmbc-encoder-wasm` (ravif, mirroring `zmbc-inspect thumbgrid`: keyframe early-stop per GOP, bilinear 160×120 cells, fixed 8-col × ≤64-cell geometry, stride sampling ending on the final GOP's keyframe — but decoding only the sampled keyframes, never one per GOP). The transcode flow renders the grid INSIDE the encode worker before posting the result (real AVIF in every browser — Chromium/Firefox can't canvas-encode AVIF, so the earlier TS canvas generator was a PNG no-op there and was removed with its tests); direct `.zmbc` uploads render it in a one-off worker (`{type:"thumbgrid"}` message) in parallel with the `.zmbc` POST, files ≤ 1 GiB (larger keep the relay's grid — the upload page still never materialises multi-GB files). The grid rides up as `<stem>-thumbgrid.avif` (new `uploadSidecarPresigned` helper, shared with the .meta.json sidecar) after the `.zmbc` POST, overwriting the relay's lower-quality grid — so the studio thumbnail picker / watch scrubber / browse cards have thumbnails the moment the post-upload redirect lands, no server-side wait. The transcode result card shows an on-page preview of the exact grid uploaded (blob URL of the real AVIF). Download-only mode is unaffected (grid generated, not uploaded). **Quality:** both Rust encoders (`zmbc-inspect` `render.rs`, `zmbc-encoder` `report/png.rs`) and the new wasm encoder ravif quality 85 → 95; `AVIF_QUALITY`/`GRID_QUALITY` 0.85 → 0.95 in `image-format.ts`/`thumbnail-grid.ts` for the legacy in-browser generator — thumbnails stay artefact-free at 2× DPI while remaining a fraction of PNG size. Tests: 6 new Rust unit tests in `zmbc-encoder-wasm/src/thumbgrid.rs` (stride math, 2- and 66-GOP grids at exact AVIF dims, empty/garbage rejection); 2 new browser e2es (`upload-thumbgrid-preview` asserts the preview is a real decoded AVIF; `upload-direct-thumbgrid` asserts the direct path uploads the client grid) — both green, `upload-transcode-progress` e2e still green; 568 shared + 322 platform vitest green, platform `tsc --noEmit` clean, clippy clean on wasm32. |
| 2026-08-13 | — | **Browse grid pages the catalog — only a window of cards is rendered, and the full filter/page state lives in the URL.** Rendering every card up front grew DOM nodes (~16/card) and decoded-thumbgrid memory linearly with the catalog (16.2k nodes / ~1.1 GB renderer RSS at 1,000 entries; JS heap stayed flat at ~6–9 MB — the new `scripts/dev/stress-catalog.py --measure` sweep, see docs/MEMORY.md "Catalog Scale Stress Test"). The grid now materialises one `BROWSE_PAGE_SIZE` (96) card page at a time (prev/next + elided page numbers, bar hidden on a single page); filters apply across the WHOLE catalog and reset to page 1. `#/browse?page=N&q=…&platform=…&type=…&group=…` persists the view — `history.pushState` for page changes (each page a back/forward entry), `replaceState` for filter changes — so shared links and back/forward restore both. Re-measured: DOM nodes ~2.45k and renderer RSS ~720 MB, FLAT from 250 → 1,000 entries. Also fixed en route: a URL/saved search now populates the search input (it filtered silently with an empty box before). 272 vitest passing. |
| 2026-08-11 | | **Player viewport scaling artefacts fixed — two independent canvas-SIZING defects, neither in the shaders: the canvas was sized from `clientWidth` (which includes padding) and `devicePixelRatio` was ignored repo-wide, so a textbook integer 2× canvas reached the screen as 2.5× nearest.** (1) `3a227ae`: `.viewport` has `padding: 16px` but `_fitSize` used `parent.clientWidth`/`clientHeight`, overstating the room by 32 px per axis; the canvas (default `flex-shrink: 1`) was then shrunk to fit, leaving a fractional CSS box over an integer backing store, resampled nearest under `image-rendering: pixelated` — uneven pixel columns + moiré. Fix: `_availableSpace` subtracts padding; `.viewport canvas` gained `flex-shrink: 0` so any future oversizing crops visibly (parent is `overflow: hidden`) instead of silently resampling. (2) `2f91915`: CSS pixels are one step short of the glass — at 125% zoom/display scaling the compositor NEAREST-upscales the canvas by 1.25, so `padding` mode's integer 768×544 landed as 960×680 (2.5×, source rows 3/2/3/2 device rows tall). Fix: `_fitSize` returns DEVICE pixels (available box × DPR, `padding` floors its integer scale there) and `_reconcileCanvasSize` divides back out for the CSS box. Diagnosed purely from screenshot pixel measurements before reading code: content box trimmed to exactly 960×680 = 384×272 × 2.5; the whole frame held exactly 4 colours (zero blends), which ruled out the sharp-bilinear path since at 960×680 the two-pass shader computes `s = floor(2.5) = 2` and blends on ~half the rows; VLC's 768×544 (exact 2×, 0.75/0.25 blends) confirmed no detail was lost; `zmbc-inspect` confirmed single-res 384×272. Trade: at fractional DPR `padding` now renders SMALLER (true 2×, not stretched 2.5×) — and can reclaim resolution elsewhere (320×200 took 2× in CSS px, takes 3× in device px). Tests: content-box + CSS/backing identity + 3 DPR cases asserting `(CSS box × DPR) / source`, each verified failing pre-fix (`backing / source` alone does NOT catch it — the pre-fix backing store was already a clean 384 × 2). Paths 2 (thumbgrid) and 3 remain open; a latent multi-res `padding` stretch is recorded unfixed. |
| 2026-08-11 | — | **Backward-scrub jitter investigated — the gop128 489 ms outlier rep is an intermittent main-thread transient, NOT warmup and NOT a reopen-path defect.** A throwaway probe re-ran the exact 384→383 full-GOP case 15× in fresh page loads, twice (30 reps): flat 184–220 ms both runs (median 196–200), zero outliers, no warmup curve, JS heap flat. Every rep: exactly one `open blk#2` (3–22 ms) + one `boundary →` pull (~176–191 ms, the STALL-flagged re-decode) + async audio-prefetch MISS lines — no re-fetches/evictions/double-opens. The original 489 ms rep had a normal 4.7 ms open, so the extra time was entirely inside the 128-frame re-decode (main-thread work — host contention/GC/wasm-memory-grow), not fetch/decompress. The within-GOP [112→82→55 ms] decline is the per-page JIT warmup of the decode path (self-corrects; ceilings absorb). Reopen path is deterministic ~200 ms ±10 % at 128 frames; spec ceilings (1 s/2 s) keep ~10× headroom — no hardening needed. Probe removed. See PERF.md §7. |
| 2026-08-11 | — | **Hybrid GOP layout investigated — forced keyframes at the loop boundaries are FREE on this fixture (the §E.7 interval restarts after every GOP, so sparser-than-interval forced keyframes just re-align the grid: SAME 12 keyframes, file −1.8 % not +43 %) and buy a 10× scene-boundary scrub win (307 → 29–33 ms); worst-case full-GOP scrub (255 frames) and cold start are unchanged.** New repeatable `--force-keyframe <FRAME>` flag on the re-encode paths (`--from-zmbc`/`--input`; `--from-video` rejected with a clear error), threading into `pal8_aware_gop_bounds` as a third cut condition with sort/dedupe + out-of-range-drop normalization and unit tests (free vs paid placements: denser-than-interval forced keyframes DO add GOPs and pay their ~448 KB keyframe cost — verified). Encoded `astral_blur_004_hybrid.zmbc` (interval 255 + forced 715/1430/2145, the 4×-loop boundaries; 12 GOPs, 10.09 MB vs g255's 10.27 MB). The scrub spec gained a third per-fixture scene-boundary case (740→720) plus the hybrid fixture: boundary re-decode 210 frames (307 ms) at gop255 → 5 frames (29–33 ms, open 6–8 ms) at hybrid; within-GOP and full-GOP unchanged (45–53 ms / 346–348 ms). So: uniform shrink (g128) pays +43 % for halved cold start AND halved full-GOP scrub; alignment pays ~0 % for the boundary-adjacent scrubs only. 3/3 fixtures pass; encoder tests 160. See PERF.md §7. |
| 2026-08-11 | — | **Full-GOP backward scrub halves at 128-frame GOPs — the backward-scrub-latency e2e is now parameterised over both GOP sizes and measures 376–389 ms (255 frames) vs 190–212 ms (128 frames) end-to-end.** The scrub trade-off re-decodes the containing GOP from its keyframe, so the cost scales with GOP length. `backward-scrub-latency.spec.ts` now loops over two fixtures with GOP-appropriate scrub pairs (gop255: within 750→520 / full 770→764; gop128: within 380→268 / full 384→383 — the latter re-decodes all 128 frames of GOP 2) and asserts the same ceilings + fresh `[zm-gop] open blk#` per scrub for both. Measured in the same in-page `performance.now()` harness (3 reps each): within-GOP unchanged (44–58 ms, open 4–9 ms — the ~13-frame re-decode dominates, same as gop255's 44–56 ms); **full-GOP 376–389 ms → 190–212 ms (−45 %)**, tracking the re-decoded frame count almost exactly (212/389 ≈ 0.54 vs the 128/255 = 0.50 ratio; residual = fixed open cost + fewer batch round trips). So the §7 GOP-size trade is now three-way: +43 % file size buys halved cold start AND halved full-GOP scrub. Both fixtures pass (2/2); spec runtime ~9 s. See PERF.md §7. |
| 2026-08-11 | — | **Implemented the §7 initial-read fix: the initial read is now sized from the fetch policy (max(floor, GOP depth)) — the `?gops=4` cold-start regression is gone at both GOP sizes, verified on the throttled harness (0.3 MiB/s, RTT 25 ms): cold start 2566→33 / 8497→31 / 1281→36 / 5168→31 ms.** `ZmbcRemoteFile.open()` now takes the full policy (not just the floor) and, after parsing the §E.7 at-start index, extends the initial read to the file position where the `minUndecodedGops`-th GOP ends — the exact per-GOP version of `max(floor, depth × mean-GOP-bytes)`, clamped to `[floor, cap]` and never past EOF (whole-file-already-fetched guard). The floor-sized first request is followed by ONE exact tail request when the policy span exceeds it, spliced into `_initialChunk` before `open()` resolves — playback starts with `minUndecodedGops` GOPs resident and blk#0 opens in ~wasm time (~30 ms) instead of waiting for a multi-GOP transfer after playback starts. The GOP-span walk was extracted to a shared `planGopBatchEnd()` (fetch-policy.ts) used by both the initial-read sizing and `_planBlockBatch`, so the two can never disagree. Small-GOP files and fully-read files keep the single-request open. Tests: `decoder-remote.test.ts` updated for the policy signature + new cases (large-GOP extension = 2 exact requests; cap clamp; floor-covers case = still 1 request). Validation: shared vitest 558/558, platform tsc clean (only pre-existing meta-stamp noise), streaming e2es still green (decoded-residency peak 29.3 MiB, backward-scrub, audio-boundary 3/3), throttled probe re-measurement: all four combos cross 7–14 boundaries with 0 stalls, `[zm-fetch]` traces show each byte range downloaded exactly once (the old GOP 255 + gops=4 over-fetch is gone). Trade: loading grows by the extension bytes (covered by the Loading spinner) — the same total wait shifted before playback; `_initialChunk` grows to at most the cap. See PERF.md §7. |
| 2026-08-11 | — | **PERF.md §7 GOP-size × initial-read interaction — re-encoding the 800×600 fixture at 128-frame GOPs halves the starved-link cold start in both policies (2566→1281 ms default, 8497→5168 ms `?gops=4`), but the deep-batching cold-start regression survives at 4× (1281→5168 ms).** The 255-frame batching experiment measured a deep-batch cold-start regression (blk#0 open 2.6 s → 8.5 s at 0.3 MiB/s) and suspected the fixed 1 MiB initial read interacts badly with GOP size. Since the `videos/` source mkv is gone, re-encoded the existing file via `zmbc-encoder encode --from-zmbc astral_blur_004.zmbc --keyframe-interval 128` → `astral_blur_004_g128.zmbc` (23 GOPs, ~592–806 KiB blocks vs ~759–1006 KiB). Size caveat: the file GREW 10.3 → 14.7 MB (+43%) — this capture is keyframe-dominated (mean KF ≈ 448 KB, deltas near-zero), so the 11 extra GOPs cost 11 extra ~450 KB keyframes; g128's average bitrate (0.36 MiB/s) therefore EXCEEDED the 0.3 MiB/s throttle, making its cold-start wins conservative and its 0-stall steady state a lead-drawdown result (not sustainable). Replayed all four combos under the same 0.3 MiB/s + RTT 25 ms throttle (throttle implemented in the Range server via per-request bandwidth delay through a shared token bucket, because `page.route` fulfill bypasses CDP network emulation): GOP 255 default 2566 ms / `?gops=4` 8497 ms (7 reqs, 14.6 MiB > file size — the initial-read straddle is downloaded twice by the overlapping 4-GOP batch); GOP 128 default 1281 ms / `?gops=4` 5168 ms. Mechanism: the fixed 1 MiB initial read fully covers blk#0 at 128 frames (806 KiB) where it barely covers the 1006 KiB blk#0 at 255, so the first post-initial fetch is only the next block's edge; but `?gops=4` still plans a 4-GOP first batch from the initial-read edge (~2.4 MiB at 128 vs ~4 MiB at 255) — smaller GOPs shrink that span, they don't remove it. Steady state: 0 stalls in all four combos (13–14 boundaries crossed at 128 frames in 28 s vs 7 at 255) — but g255 had comfortable link headroom (0.25 MiB/s file on 0.3) while g128 ran below its bitrate and would stall on a longer run. Implication recorded: size the initial read from the batch policy (`max(floor, depth × mean-GOP-bytes)`) if deep batching is ever wanted — removes the first-batch penalty without touching steady state. Docs only (PERF.md §7); probe spec removed after measurement; the gitignored `astral_blur_004_g128.zmbc` fixture kept for re-runs. |
| 2026-08-11 | — | **PERF.md §7 open-path breakdown — the 4.4–13.7 ms `open blk#` cost is ~75–85% whole-GOP zstd decompress, not allocations; a persistent stream handle barely helps, pre-opening (batching) is the only real lever and is deliberately not taken.** Instrumented the boundary open end-to-end on the 800×600 fixture (11 opens over 41 s): the `closeGopStream` round trip is 0.13 ms (noise), the postMessage RTT sub-ms, and the worker's `open_gop_stream` wasm call is 3.7–6.2 ms steady state (18.3 ms cold). Temporary `diag::now_ms` phases inside `open_gop_stream_impl` (reverted after) split the wasm call: parse 0.1 ms; decoder alloc (`prev_frame`+`rgba_scratch`, 3.84 MiB zeroed) 0.1–0.2 ms; **whole-GOP zstd decompress 2.9–5.7 ms** (≈0.35–0.5 ms per 100 KiB compressed — the only term that scales with block size); stream scratch alloc (14.65 MiB zeroed) + FLAC extract 0.4–1.9 ms. Key finding: V8's `memory.fill` makes the ~18.5 MiB of per-open zeroing cost only ~0.5–2 ms combined, so a **persistent stream handle would save at most ~1–2 ms** of the ~6 ms open (residual value is GC-churn reduction, not latency). **Pre-opening the next GOP in the worker while the current one plays is the only way off the critical path** (would cut the boundary open to ~1 ms), but costs a second resident stream (decompressed buffer + 14.65 MiB scratch + decoder buffers ≈ 20–25 MiB at 800×600 — ~2–6 MiB if scratch/decoder were shared) and wasm restructuring around the single `open_gop`/`decoder` fields plus `skipAudio`-prefetch race handling. Non-change: the open is ~6.5 ms of a ~21 ms average boundary (the first-batch pull is the rest), 8/9 boundaries already stay under the 40 ms stall threshold, and both options trade the residency direction for single-digit-ms latency. Docs only (PERF.md §7); instrumentation reverted, wasm rebuilt clean, probe removed. |
| 2026-08-11 | — | **PERF.md §7 boundary-stall investigation — forward-play GOP boundaries are NOT the 350+ ms problem; measured open cost is 4.4–13.7 ms steady state with zero non-cache fetches, and deeper GOP-batching/decode-ahead do not help.** Playing the 800×600 fixture (`astral_blur_004.zmbc`, 70 fps, 255-frame GOPs, ~1 MiB blocks, FLAC) for 38 s (~9 boundaries) and reading the `[zm-gop]` traces: `open blk#` cost (fetch-wait + worker `openGopStream` + wasm open + audio resolve) is **4.4–13.7 ms steady state** (blk#0 cold start 64 ms) — the fetch component is ~0 because the prefetch pipeline issued **zero non-cache requests in the whole 38 s run**; the cost is the worker round trip + wasm stream open, not bytes. `boundary →` pull-to-target is 15–41 ms (one of nine at 41.3 ms, just over the 40 ms `STALL_WARN_MS`) — one `nextFrameBatch` round trip, not decode CPU and not network. Replayed under a throttled transport (RTT 25 ms; both 0.8 MiB/s and a starved 0.3 MiB/s ≈ the fixture's average bitrate), default policy (2 GOPs / 1 MiB floor) and `?gops=4` both showed **0 steady-state boundary stalls** — the 2-GOP lead (≈7.2 s of playback) already covers even a 6.7 s batch transfer, so the network never lands on the critical path. Deeper batching only cut request count (6→4 over 25 s) while making the cold start dramatically worse (blk#0 open 2.6 s → 8.5 s at 0.3 MiB/s); batching depth saves RTT overhead, not throughput. Decode-ahead is likewise not worth it: the residual 15–41 ms boundary cost is worker round trips, and pre-decoding the next GOP would require holding two GOP streams open, which the single-stream `openGopStream` design forbids (the retired whole-GOP decode-ahead was removed for residency reasons). Conclusion recorded in PERF.md §7: the 350+ ms "open" figures attributed to this fixture are the **backward full-GOP scrub**, not forward play. Docs only (PERF.md §7); no production code touched; probe spec removed after measurement. |
| 2026-08-11 | — | **Playwright webServer health check hardened — `reuseExistingServer` can no longer mask a wedged Vite.** The readiness URL was the bare root (`/`), which Vite serves with HTTP 200 even when its module-transform pipeline has wedged — so a stale reused server (seen 2026-08-11: app shell stopped mounting while `/` answered 200) was reused blindly and every spec ran against a dead page until a manual restart. The probe is now the app entry `/src/main.ts`, which only answers 200 when Vite's transform pipeline actually works; a wedged-but-alive server fails the check (500/hang), Playwright starts its own vite, `--strictPort` exits with "port in use", and the run aborts loudly (`Process from config.webServer was not able to start`) instead of testing a dead page. Verified empirically with a dual-stack stub (root 200 / probe 500): new config aborts at webServer with zero tests run; the old config silently reuses and hangs in per-test assertions. Recovery documented in the config comment (`pkill -f 'node_modules/.bin/vite'` — the vite argv carries no port, so a `vite.*5173` pattern misses it — or `fuser -k 5173/tcp`). Config-only change. |
| 2026-08-11 | — | **Legacy FLAC audio restored in the streaming web player — it was completely silent since the `e9c72d2f` audio-prefetch rewrite.** `_openStream` published the opened block's audio ONLY through `_notifyAudioReady`, which forwards exclusively direct PCM (Opus) and silently drops compressed legacy FLAC — so `decoder.lastAudio` stayed null for FLAC files, the players' compressed-audio branch (`audio.play()` → browser `decodeAudioData`) never fired, and the AudioContext was never created (the `audit-fixes` pause/resume e2e regressed to "Audio ctx —"). The startup gate also treated compressed audio as unavailable, holding playback for the 4 s `AUDIO_START_GATE_MS` timeout before running silent. Fix: `_openStream` now publishes `_lastAudio` from the `openGopStream` response (Opus unchanged — its PCM still reaches the timeline via the callback); `AudioTimeline.currentGopAudioAvailable()` counts non-empty compressed audio as available (a failed/silent Opus GOP still holds the gate — its `lastAudio` is empty). Verified: `audit-fixes` audio pause/resume e2e green again (ctx running/suspended cycle), plus a live probe showed `Audio ctx: running`, `Audio src: active`, `decodeAudioData` on the FLAC bytes. Also aligned `upload-transcode-progress.spec.ts` with the current encoder contract — the ~5/6-stream probe pass was removed (`63a2be8`), so progress is now an immediate pre-work tick (`cb(0.01)` → 1%) plus one tick per sealed GOP spanning the whole bar; the spec now drives a 2048-frame AVI (8 GOPs at the 256 default), asserts ≥ 9 ticks (1 + per-GOP) with first ≤ 10%, monotonic, ending at 100%, and the frame-count check uses `toLocaleString()` (the detail shows "2,048"); stale probe-phase/5%-floor comments in `upload.ts` updated. |
| 2026-08-11 | — | **PERF.md §7 scrub-latency TODO closed — backward-scrub-within-a-GOP latency measured in a real browser; the design doc's "~quarter second" estimate is essentially right.** New live e2e `tests/backward-scrub-latency.spec.ts` (800×600 fixture) times paused scrubber moves IN-PAGE (`performance.now()` from the `input` dispatch to the `#info` update — the harness's `Date.now()`+`getByText` polling added ~0.4 s of infrastructure overhead to the first figures, so in-page timing is the canonical user-perceived number), cross-checked against the `[zm-gop] open blk#…` reopen line      (asserted fresh per scrub, so a cache-hit fast path can't be mistaken for the reopen): **within-GOP** (750→520, re-decodes 11 frames past the keyframe) **47-60 ms** end-to-end across runs (open ~8-10 ms + decoder-internal 33 ms to target); **full-GOP** (770→764, re-decodes all 255 frames of GOP 2 from its keyframe) **~360-400 ms** end-to-end across runs (open ~7-16 ms + decoder-internal 352-357 ms to target; the remaining ~50 ms is ~32 BATCH_FRAMES batch round trips back to the target). Assertions: < 1 s (within-GOP) / < 2 s (full-GOP). So a deep backward scrub into the previously-played GOP costs ~0.4 s perceived latency at 800×600 vs the design estimate's ~0.25 s; typical within-GOP scrubs ~50 ms. All three PERF.md §7 browser-measurement TODOs are now closed. Spec + docs only. |
| 2026-08-11 | — | **PERF.md §7 decoded-residency TODO closed — measured in a real browser: 29.3 MiB peak at genuine 800×600, not the 466.9 MiB whole-GOP figure.** New live e2e `tests/decoded-residency.spec.ts` plays a fresh encode of the 800×600 capture (`videos/avi-repack/astral_blur_004.mkv` 4×-looped to ~41 s → encoded to `astral_blur_004.zmbc` in the gitignored media dir; regeneration commands in the spec header + PERF.md §7) and samples the F1 overlay's "Decoded buf." row — the exact surface §7 names — while playing: **peak 29.3 MiB** across 23 samples over 45 s (structural max `WINDOW_FRAMES × frame size` = 16 × 1.83 MiB, a ~15.9× reduction; spec asserts < 60 MiB with a ≥1-boundary guard so a never-refilled window cannot pass vacuously). The overlay row measures only the main-thread window; §7's ~75 MiB structural estimate also counts the worker response in flight, wasm scratch and evicted-buffer hand-back (no single getter covers them — noted in §7). Discovery en route: the pre-existing `astral_blur.zmbc` in the media dir decodes at 320×200 despite its 800×600 header (per-GOP block dims disagree with the header), which would have understated the measurement — the spec uses the fresh encode instead. Spec + docs only; no production code touched. |
| 2026-08-11 | — | **Audio/video gaps at GOP boundaries are fixed — two root causes, both in the boundary's audio path, proven in a live browser run (0 stalls / 0 prefetch misses over 30 s on a real Opus capture; ~1,100 prefetch misses before the fix).** Cause 1: `decode_gop_audio_only` (the F6 audio-only prefetch) read the block bytes WITHOUT stripping the fourcc `GOP\0` chunk envelope, while `open_gop_stream` / `decode_frame_block` do (via `block_payload_from_bytes`). On every modern chunked file the 12-byte chunk header was handed to `read_container_block` as a block lead-in — the length field read as `video_compressed`, the size check fired with garbage ("frame block size 1952403535 exceeds max allowed payload"), the prefetch missed and retried ~1,100 times over 30 s, so every boundary decoded the GOP's Opus inline. Cause 2 (latent, masked by cause 1): even when the prefetch delivered, the boundary `openGopStream` still decoded the same GOP's audio inline — the worker awaited `readAudio` BEFORE replying `gopStreamOpened`, blocking the video stream open behind a duplicate whole-GOP Opus decode (27–120 ms). Fix: `decode_gop_audio_only` now strips the chunk envelope before parsing; `open_gop_stream` gains a `skip_audio` param (skips `resolve_block_audio`); the worker's `openGopStream` message gains `skipAudio` (skips `readAudio`, passes the flag through); `decoder.ts` `_openStream` captures whether the prefetch delivered this block's PCM (`_audioOnlyCompletedBlock === blockIndex`) before the reset and passes `skipAudio` — when the prefetch hit, the boundary opens with NO audio decode at all; when it missed, behaviour is unchanged (inline decode, safe). Tests: Rust (extended `open_gop_stream_invalidates_the_memo_even_when_audio_resolution_fails` with the skip path — the same unparseable-audio block that errors with `skip_audio=false` opens fine with `true` — plus the chunked-envelope regression: `decode_gop_audio_only` on a `write_chunk`-wrapped block parses instead of failing the size check), TS (`decoder-streaming.test.ts`: "passes skipAudio to openGopStream when the prefetch delivered this block's PCM" / "leaves skipAudio false when the prefetch has not delivered this block"), and a new live e2e `tests/audio-boundary-glitch.spec.ts` that plays a real Opus capture (andropolis, ~19.3k frames, 50 fps) for 30 s and asserts ≥1 boundary crossed with **0 prefetch misses and 0 stalls** (pre-fix: ~1,100 misses). This closes the first PERF.md §7 browser-measurement TODO (GOP-boundary stall). Validation: 550 shared vitest green, platform tsc clean, cargo test 28/28 on zmbc-decoder-wasm, clippy no new warnings, e2e far-backward-seek + multi-res-viewport still green. |
| 2026-08-11 | — | **Fetch-policy editor in the F1 details overlay — the tunable knobs from the entry below are now editable in-UI, not just via URL params.** The overlay's read-only "Fetch policy" row becomes a small editor: number inputs for GOP depth, floor (KB) and cap (MB), prefilled with the active policy, plus Apply/Reset buttons. Apply reads the inputs, persists via `saveFetchPolicy()` and applies live via the new `Decoder.setFetchPolicy()` (normalizes, replaces the instance knobs, refires `refreshPrefetch()` so the next batch is planned under the new depth/floor/cap — no reload; the initial read from `open()` keeps its size, only future batch spans are re-planned); Reset restores `DEFAULT_FETCH_POLICY` the same way. Re-rendering after either action shows the NORMALIZED values (a cap below the floor is displayed raised to it). Two structural changes were needed because the overlay rebuilds its innerHTML on every rendered frame: (1) `_editorInputFocused()` — while an editor INPUT has focus, the per-frame rebuild is skipped so a mid-keystroke value is never clobbered (buttons are exempt, so Apply/Reset clicks still re-render; stats freeze for the typing moment only); (2) the Apply/Reset listeners are one delegated click handler on the container (attached once via `_wire`), since direct listeners would be dropped by the next innerHTML rebuild. Empty fields are OMITTED from the applied policy so they fall back to that field's default rather than clamping to the minimum (`Number("") === 0` would have produced a 1 KB floor). Tests: `details-overlay.test.ts` (editor markup prefilled/omitted), `details-overlay-controller.test.ts` (prefill, Apply persists+applies, raise-the-cap re-render, empty-field default fallback, Reset defaults, focus-guard keeps the typed value + focus), `decoder-streaming.test.ts` (`setFetchPolicy` mid-session: default batches `[1,2]`, tightened depth 1 + 64 KB floor → next batch `[3,3]`). Shared suite 547 green; platform tsc clean (only the 2 pre-existing `meta-stamp.ts` errors). |
| 2026-08-11 | — | **Streaming fetch policy is now user-tunable — the 1 MiB request floor, the ≥2-GOP cache depth and the 8 MiB request cap are settable via URL params or a persisted preference, so power users can trade bandwidth for latency.** New shared `frontend/zmbc-web-player-shared/src/fetch-policy.ts` owns `DecoderFetchPolicy { minBatchFetchSize, minUndecodedGops, maxBatchFetchBytes }` with defaults identical to the old constants (1 MiB / 2 / 8 MiB) so the stock behaviour is unchanged; `normalizeFetchPolicy` clamps every field (floor/cap ≥ 1 KiB and floor ≤ cap — a cap below the floor RAISES the cap to the floor rather than dropping the floor, preserving the user's floor intent; depth ≥ 1) and `fetchPolicyFromUrlParams` parses `?fetchFloor=…&fetchGops=…&fetchCap=…` (any subset, garbage values fall back per-field). `Decoder`'s constructor takes an optional policy and the pipeline reads it from instance fields instead of the old statics (`MIN_BATCH_FETCH_SIZE`, `MIN_UNDECODED_GOPS`, `MAX_BATCH_FETCH_BYTES` — kept as the defaults); `ZmbcRemoteFile.open(url, initialReadBytes?)` sizes the single initial header+index+GOP read from the floor (the old fixed-1 MiB initial read), and `_ensurePrefetchPipeline` / `_planBlockBatch` / `_getBlockBytes` use the instance depth/floor/cap. `Decoder` exposes a `fetchPolicy` getter for diagnostics. Persistence: `user-preferences.ts` gains `getFetchPolicy` / `saveFetchPolicy` (clamped through `normalizeFetchPolicy` on load, so a stale/garbage pref can't produce absurd spans). Platform wiring: `watch.ts` + `simple-player.ts` resolve the policy as URL params first, then the saved preference, then defaults — `main.ts` threads the current query string into `renderWatch` and the player (URL wins over the stored pref, so a shareable `?fetchGops=1` link works without touching the user's saved settings); the details overlay renders a "Fetch policy" row (`floor · depth · cap`, human-readable units) fed by `Decoder.fetchPolicy`. Tests: new `fetch-policy.test.ts` (defaults, per-field clamping incl. the cap-below-floor raise, URL parsing with garbage fallback, depth/floor/cap edge values), decoder-streaming custom-policy cases (a small floor + depth 1 yields single-GOP batches; a tiny cap limits one request; both asserted as exact fetchFrameRange spans), a decoder-remote test pinning the custom floor on the initial read (`bytes=0-<floor>`), and user-preferences fetch-policy persistence + clamp-on-load. Shared suite 538 green; platform tsc has only the 2 pre-existing `meta-stamp.ts` errors. |
| 2026-08-11 | — | **Web-player streaming fetches are now GOP-batched, not fixed 1 MiB-aligned chunks: 1 MiB is the floor, and at least 2 undecoded GOPs are always cached ahead.** The prefetch pipeline used to issue one `fetchFrameBlock` per block, each rounded up to a whole 1 MiB-aligned chunk through the LRU chunk cache — for small GOPs that over-fetched ~10× and issued a new request the moment coverage thinned. The decoder now sizes every request by GOP content: `_planBlockBatch` scans the §E.7 index from the first uncovered block and batches at least `MIN_UNDECODED_GOPS` (2) GOPs, extending the batch with more GOPs when two total less than the 1 MiB `MIN_BATCH_FETCH_SIZE` floor, and hard-capped at `MAX_BATCH_FETCH_BYTES` (8 MiB) so large GOPs cannot balloon one request. `ZmbcRemoteFile.fetchFrameRange` fetches that span as ONE exact GOP-aligned request (no grid alignment), serving the overlap with the initial read retained at `open()` so the first GOP batch never re-downloads the initial chunk (this single slot replaced the old LRU chunk cache; `fetchFrameBlock` + `_readBatched` were retired with it — nothing on the streaming path used them). `_ensurePrefetchPipeline` keeps ≥2 undecoded GOPs cached or in flight at all times (a single batch request per refill, pruned on resolution so LRU eviction can't leave a stale-coverage entry suppressing the next refill); `_getBlockBytes` gained a covering-batch check so a boundary into a block inside an in-flight batch joins it instead of duplicating. Net effect for the default ~1 MiB GOP: one ~2 MiB request instead of two 1 MiB-aligned ones, and for 64-frame (~140 KB) GOPs one ~1 MiB request spanning ~8 GOPs instead of a per-block stream. Tests: `decoder-remote.test.ts` pins the exact-span request + cached-prefix/suffix split; `decoder-streaming.test.ts` pins the single-batch fill, the refire-only-when-coverage-drops rule, and no-overlap-while-in-flight. Shared suite 518 green (2 pre-existing `meta-stamp.ts` tsc errors unchanged). |
| 2026-08-11 | | **Streaming web playback now decodes a bounded sliding window, not a whole GOP — the incremental-delivery API change deferred on 2026-07-31.** An 8-task implementation: `zmbc-core::GopStreamDecoder` gained a resumable `resume()` that survives a batch boundary; `zmbc-decoder-wasm` exposes it as `open_gop_stream` / `stream_next_batch` / `close_gop_stream` (the `Uint8Array::view` the last call returns aliases the wasm heap and is copied out in the same tick — never held past it); `decode-worker.ts` speaks a matching `openGopStream` / `nextFrameBatch` / `closeGopStream` protocol, recycling evicted window buffers back into the worker instead of allocating fresh ones every batch; and `Decoder` replaced the two whole-GOP queues (`_frameQueue` plus the decode-ahead `_nextQueue`) with one `WINDOW_FRAMES = 16` sliding window refilled in `BATCH_FRAMES = 8`-frame batches once it drops to half. The whole-GOP decode-ahead pipeline and its 192 MB `DECODED_LOOKAHEAD_MAX_BYTES` pixel ceiling (2026-08-02) are deleted outright — there is no second queue left to bound. Resident decoded RGBA is now **structurally** independent of GOP length (`WINDOW_FRAMES` frames at the current GOP's frame size — ~29 MiB at 800×600 against the 466.9 MiB one whole GOP measured at that resolution before this work); the boundary-cost and post-fix residency figures are recorded in `docs/PERF.md` §7, with the "after" empirical numbers marked as an explicit TODO for a browser measurement pass this environment could not run (no browser, and not the specific 800×600 fixture the original trace used) — the structural bound above is not a substitute for that measurement. **Trade-off:** a backward scrub to a frame behind the window re-opens the containing GOP and re-decodes forward from its keyframe rather than resuming mid-stream (design estimate: roughly a quarter-second at the default GOP size, not independently measured here); forward playback and forward seeks within the open GOP are unaffected. `decode_frame_block` / `decode_frame` / `decode_gop_audio_only` / `seek_and_replay` are untouched — the full-file and thumbnail paths stay on the whole-GOP API by design. Task 8 (this entry) closed out the dead diagnostics the refactor left behind: the overlay's `nextQueueLength` / `backgroundDecodesLaunched` / `backgroundDecodesSkipped` getters compiled but had returned a constant 0 since Task 7 deleted the pipeline they measured — removed, along with the perf-plot series and overlay rows reading them; `decodedQueueBytes` now documents that it reports the window directly; a new `batchesPulled` counter is the sliding window's real-activity replacement. The decode worker's `"decodeFrameBlock"` message case (and its `"blockDecoded"` response) were deleted — nothing sends that message once `decodeFrameStreaming` moved onto the stream protocol, confirmed by exhaustive grep; the underlying wasm `decode_frame_block` binding is untouched, since the full-file/thumbnail paths still call it directly. `gop-trace.ts`'s `predecode` trace kind (and its `PredecodeReason` type) had zero live callers post-Task-7 — removed rather than left as an always-empty code path; the `stream-error` counter Task 6 added is now wired into `GopTraceStats.streamErrors` and rendered as a "Stream errors" overlay row and a summary-line clause, both only when non-zero. 512 shared + 259 platform vitest passing, 0 new `tsc` errors (the 2 pre-existing `meta-stamp.ts` errors are unchanged), cargo test/fmt/clippy clean (72 warnings, the pre-plan baseline, no new ones). |
| 2026-08-09 | — | **Scaling shaders: the leftmost column is correct, and "Subpixel Grid AA" is retired.** Two defects in `zmbc-web-player-shared/src/shaders.ts`, both found by simulating the GLSL exactly (NEAREST sampler ⇒ each tap is an exact texel) against a step edge at the canvas sizes `renderer.test.ts` pins. **(1) Edge — fixed.** Both scaling shaders clamped `base` to the image while taking `f = fract(ipos)` from the **unclamped** position, decoupling the two: `ipos` is negative at the first output pixel whenever the canvas exceeds the intermediate image, so the wrapped fraction outlived the clamp and the leftmost column rendered **0.9 instead of 0.0** on a `[black, white, …]` source at 1.25× fill. It bit only when the fill scale landed in [1,2) (e.g. a 640×480 capture in a ~800×600 viewport) — at s≥2 `b0 == b1` collapsed the blend and hid it. Fixed by clamping the **position** before splitting it, which corrects both axes. **(2) Subpixel fringe — fixed, then the mode was removed.** `SCALING_SUBPIXEL_FRAGMENT` computed `third = s / 3.0` — ⅓ of a **source** texel — so the R/B halo was ⅔ of a source pixel and therefore grew with the zoom factor: measured **3 px at 4×, 5 px at 8×, 7 px at 10×, peak |R−B| = 1.00**. That is a saturated red/blue edge halo, not the "faint colour fringing that the eye averages out at a distance / LCD-subpixel, ClearType-style" the shader's own doc claimed; a physical LCD subpixel is ⅓ of a **display** pixel, a fixed size. Making the shift display-relative (`intermediate.x / u_canvasSize.x / 3.0`) gave **2 px at peak 0.33, invariant from 2× to 10×** — but that also removed the mode's reason to exist: measured against *Integer + Smooth* it then differed on only **1.4–3 % of pixels of realistic content, by ~0.23** (worst case, a fully-dithered source: exactly `1/s` of pixels, since only block seams move). It was dropped rather than kept because magnified pixel art has no sub-texel detail for subpixel AA to resolve — the edge position is exactly known, it IS the block boundary — and because it silently assumed horizontal RGB subpixel order, which a browser cannot detect (BGR panels invert the fringe; OLED/pentile and rotated displays have no RGB stripe). So the player now offers **two** modes: `padding` (integer, letterboxed, zero interpolation) and `two-pass`, which carries the "Sharp Bilinear" label because it is the mode that implements the algorithm. Renderer drops 9 GL programs / 18 shaders → 7 / 14. **Preference migration:** `getPlayerScaling` MAPS a persisted `subpixel` to `two-pass` via `RETIRED_SCALING_MODES` rather than letting it fall through — the plain fallback is `padding`, which would have bounced those users from a fill-the-viewport mode to a letterboxed one. **Coverage:** the pixel math had NONE — `renderer.test.ts` runs on a mock GL context that cannot evaluate GLSL, which is why both defects shipped (see the corrected 2026-08-05 entry below). New `scaling.ts` is a line-for-line CPU mirror of the GLSL and `scaling.test.ts` pins flat blocks, the ~1-output-pixel seam, exact edge columns/rows swept over fill scales in [1,2), 1:1 identity, and `s ≥ 1` when the canvas is smaller than the source. Mutation-verified: restoring the clamp-order bug fails exactly the edge tests (the retired fringe tests likewise caught the source-relative shift). 474 shared + 259 platform tests green; 0 new tsc errors (17 pre-existing in untouched files) and 0 new build errors — note `npm run build` is ALREADY broken on 2 pre-existing `meta-stamp.ts` SharedArrayBuffer typing errors, verified identical with and without this change. |
| 2026-08-09 | — | **Opus GOPs are now sized from the R.8 span, not from `gop_audio_samples` — the "disagrees with the R.8 expectation" abort is gone.** Supersedes the 2026-08-08 entry below, which correctly identified the *file* as stale but left the *reaction* disproportionate: `decode_frame_block` (`zmbc-decoder-wasm/src/decoder.rs:828`) propagated the mismatch with `?`, discarding every **pixel** of a GOP that decoded perfectly over a one-sample (~21 µs) audio discrepancy — while the sibling `seek_and_replay` path already degraded to silence ("the video is still good") and the desktop player did not run the check at all, so the same file played on desktop and was fatal on web. New `zmbc_core::fit_gop_span` → `GopSpanFit { expected, declared, delta, verdict }` classifies the divergence (`Exact` / `Rounding` ≤1 / `Divergent` ≤960 / `Gross`), and `GopSpanFit::trim` sizes the output from the **timeline** (`want = expected`), so a GOP fills its scheduled slot **by construction** — `gop_audio_samples` stays authoritative for *splitting* only (the packet count derives from it). The fit is lossless: after the `pre_skip` drop the decoded stream is `packet_count × 960 − pre_skip` samples, past either count, so the recovered sample is real audio — a legacy off-by-one file now decodes **byte-identically** to a correct one (asserted). Both tolerance bounds are derived, not picked: `±1` because `floor(x+y) − floor(x) ∈ {floor(y), floor(y)+1}` bounds the entire relative-vs-absolute defect class at one sample (pinned over 3 framerates × 3 GOP lengths × 2000 start positions), and `960` = one 20 ms packet, which both keeps the seam under the A/V perceptibility floor and structurally bounds the silence padding (packet count is bounded by payload bytes, so a corrupt `frame_count`/framerate pair cannot demand an unbounded wasm buffer). Desktop parity matters *more* than web: `zmbc-player` concatenates GOPs into one sequential buffer (`frame_audio.extend`), so a per-GOP error **accumulated** (~21 ms per 1000 GOPs), whereas the browser re-anchors each GOP at an absolute `audioTimelineSeconds` position and cannot drift. Call site B now degrades to silence like C. `verify` gains a **diagnostic-only** §6.35 span audit — `[WARN]`, never `[FAIL]`, never folded into `audit_failed`, so exit status and the `bit-rot-free` line are unchanged (these files play correctly; re-encoding only clears the warning) — closing the gap where the invariant lived solely inside the wasm decoder with no CLI way to find affected files. Tests: 4 new `zmbc-core` unit tests incl. the tolerance-justification sweep; wasm `checked_decode_fits_an_off_by_one_table_to_the_r8_span` (byte-identical + non-silent tail) and `..._rejects_a_grossly_wrong_sample_count`; player `decode_raw_opus_fits_…`, `..._rejects_a_gross_span_mismatch` and `sequential_gop_concatenation_does_not_accumulate_span_error` (50 off-by-one GOPs tile the timeline exactly); 3 `verify` tests locking warn-without-failing + verbose-only detail. All suites green, fmt/clippy clean. **Still outstanding (ops, no code):** `backend/zmbc-encode-farm/config.yaml` points `zmbc_command` / `mkv_command` / `data_dir` / `incoming_dir` at `/mnt/data/…/zmbv/…`, a path that **no longer exists** — the 2026-08-08 remediation was never applied. |
| 2026-08-09 | | **Thumbgrid resampling switched from nearest-neighbour to a shared bilinear filter.** A single `zmbc-core/src/resample.rs::resample_bilinear` (separable two-pass bilinear, per-pixel normalized weights so solid colours stay byte-exact and clamped edge taps don't darken borders) replaces the four duplicated `downscale_nn` / `stretch_to_cell` copies: `zmbc-inspect/src/render.rs`, `zmbc-encoder/src/thumbgrid.rs` (cells + 320×240 card poster), `zmbc-encoder/src/report/build.rs` (report thumbgrid), and `zmbc-worker-sheet/src/extract.rs` (Cloudflare Worker — the filter is pure Rust, wasm-safe). The browser generator (`thumbnail-grid.ts` in `zmbc-web-player-shared`) now bilinear-resamples each frame into its 160×120 cell with `putImageData` instead of NN canvas `drawImage`, via a TS port at `resample.ts` — so in-browser grids still pixel-match the server AVIF grids. NN dropped 3 of every 4 source pixels on a 4× shrink (moire, dropped scanline rows on fine detail); bilinear blends the two nearest pixels instead. **Kernel note:** Lanczos3 was the initial pick but its negative sinc lobes ring on hard demoscene pixel edges (halos on sprites/text at 160×120) at ~3× the compute; the monotone 2-tap tent avoids the ringing and still fixes the NN artefacts — switched same-day, pre-release. **Gamma:** the blend is gamma-correct (linear-light, IEC 61966-2-1) — pixels are decoded sRGB→linear before the passes and re-encoded after (alpha stays linear), so high-contrast fine detail averages to the physically correct light value instead of under-shooting (a 50% checkerboard averages 188 in linear vs 128 in gamma space; on a real capture the switch shifts ~5 LSB mean / 73 LSB worst-case). Solid colours stay byte-exact (the sRGB round-trip is exact for all 256 inputs), so the `cell_stretch_*` / `card_poster_*` tests are untouched. **Parity enforcement:** permanent cross-language Rust/TS byte-parity fixtures (`zmbc-core/tests/resample_parity.rs` + `zmbc-web-player-shared/src/resample-parity.test.ts`; goldens in `tests/golden/resample-parity/`) — both suites build identical deterministic LCG inputs and compare against Rust-derived goldens, so a future `powf`/`Math.pow` (libm/V8) divergence can't silently break the bit-identical claim (Rust side CI-enforced via `cargo test --workspace`; regenerate goldens with `RESAMPLE_PARITY_WRITE=1`). Preserved: full-bleed 4:3 stretch geometry (step edges land at the same row NN put them; the boundary tests were made filter-aware rather than asserting the hard cut) and the 64-cell cap / grid dims (e2es green). Tests: 6 `zmbc-core` resample unit tests (solid down/up byte-exact, identity, zero-guards, 2px-stripe linear-light average ~188 no-aliasing, boundary position, alpha), updated `cell_stretch_*` / `card_poster_*` boundary assertions, worker-sheet + inspect + encoder suites green, 6 new TS `resample.test.ts` + updated grid tests (455 shared tests green), clippy/fmt clean. |
| 2026-08-08 | §E.7 | **ffprobe `-count_frames` is now a first-class fallback for sources without a stored frame count — estimate-only ZIDX reservations become rare.** `VideoProbe::frame_count` was `None` for any input whose `stream=nb_frames` is absent or `N/A` (MPEG-TS, NUT, cues-less live captures), falling back to the duration×fps estimate with its +1-GOP margin — the one residual path that could still run the finalize tail compaction. `ffprobe_video` now fires a second ffprobe pass with `-count_frames` when `nb_frames` is missing: it decodes the video stream and reports the exact count as `stream=nb_read_frames` (a shared `parse_count_field` helper reads both keys; a stderr note `no stored frame count; counting via ffprobe -count_frames (decode pass)` marks when the fallback fires). Only sources where even that fails stay estimate-only. Verified empirically: MPEG-TS and NUT+FFV1(bgra) both probe `nb_frames=N/A` and recover the exact count via `-count_frames`. Tests: 2 unit tests on `parse_count_field` (positive / N/A / zero / absent) + e2e `count_frames_fallback_keeps_zidx_exact_for_sources_without_nb_frames` — a NUT+FFV1(bgra) fixture (a SUPPORTED pix_fmt whose container stores no frame count; `-count_frames` recovers exactly 50) encodes with the fallback note on stderr and NO "compacted" (4 GOPs, exact reservation). **Why only this path needs the fallback:** the desktop native path (ZMBV AVIs) and the WASM encoder derive the frame count from a structural scan of the exact bytes they encode — the header-only AVI chunk count / the pass-1 chunk scan, using the same skip rules as the encode pass — so the reservation is exact *by construction* for every input they accept (no metadata layer to go stale, no estimate state). Only the desktop ffmpeg path trusts a container/metadata signal (`stream=nb_frames`) because its decode is a streamed ffmpeg pipe with no up-front byte scan; containers that don't store a count (MPEG-TS, NUT, cues-less MKV/WebM) are the single trust boundary, which the `-count_frames` decode pass closes.
| 2026-08-08 | §E.7 | **ZIDX reservation sized exactly from the known GOP layout — padding never mandatory, the tail compaction is now the rare fallback.** The encoder previously reserved the at-start ZIDX chunk at a per-FRAME worst case (one 5-byte entry per estimated frame, `Σ ceil(duration×fps) + 2`), so the reservation was ~interval× larger than the actual GOP count and `finalize` had to compact the whole file tail (an O(file-size) rewrite) on EVERY encode just to shed the padding gap. Since the GOP count is knowable in advance — each input contributes `ceil(frames_i / interval)` GOPs (interval-full seals + the per-input boundary flush + the trailing GOP) — the reservation is now exact: `VideoProbe` gains `frame_count: Option<u64>` (native ZMBV: the header-only chunk count, exact; ffprobe: `stream=nb_frames` when the container reports it), and `streaming::reserved_zidx_entries` sums `ceil(frames/interval)` per input with a +1-GOP margin only when the count is an estimate (no exact count). Exact counts reserve exactly, so the common path (native AVIs, AVI/MKV with `nb_frames`) writes the ZIDX in place with zero padding and no tail move; the `footer_tracker` compaction + the `index reservation exceeded` Err guard remain as the fallback for estimate-only inputs. Tests: 6 unit tests on `reserved_zidx_entries` (exact layout, concat sum, estimate margin, exact-wins-over-estimate, floor-at-1) + e2e `exact_frame_counts_never_trigger_zidx_tail_compaction` (40-frame AVI @ interval 15 → 3 GOPs, stderr contains no "compacted" when the fixture carries `nb_frames`). The WASM encoder (`zmbc-encoder-wasm`) was ALREADY exact — it counts `total_frames` in its first pass, so its reservation was always `4 + ceil(total/gop_size)×5` with no per-frame worst case; its ZIDX test now pins the exact-size/no-padding property (`chunk_len == 4 + 5×entry_count` + first GOP at the chunk end); a follow-up adds a DEFENSIVE INVARIANT at finalize — `check_gop_count_invariant` (`crates/zmbc-encoder-wasm`) fails the encode loudly if the sealed GOP count ever diverges from the reservation's entry count, derived from the reserved chunk bytes themselves (`(zidx_content_len − 4) / 5`, self-consistent even if the reservation formula changes), so a future drift between the pass-1 count and the GOP seal sites can't silently write a wrong-sized (zero-padded or truncated) index. Tests: 3 unit tests (match incl. gop_size 1; under-write and over-write fail loudly — the over-write case would otherwise panic the in-place index write). The DESKTOP encoder got the equivalent guard: `FooterIndexTracker` gains a `reservation_exact` flag (set by `reserve_index_at_start`, `true` when every input reported an exact frame count — `streaming.rs` derives it as `all(frame_count.is_some())`; `pack.rs` from-zmbc always passes `true`) and `finalize` errors with `index reservation invariant violated: wrote N GOP entries but reserved M for exact frame counts` when an exact reservation under-writes, placed after the pre-existing overflow guard so estimate-only inputs keep the legitimate compaction path and exact over-writes keep the actionable "re-encode with a smaller interval" hint. Tests: under-write fails loudly (reserve 3 exact, write 2) + a test pinning that exact over-write still hits the legacy overflow guard. The `--report` HTML now surfaces the residual estimate-only case: `footer_tracker::finalize` returns the compacted padding-byte count (0 = exact reservation), injected into `ReportContext::zidx_compaction_bytes`, and the report renders a legend note ("ZIDX seek index: reservation compacted by N padding byte(s)…") only when a tail move actually happened — exact-count inputs render nothing. Tests: report note renders only for `Some(n>0)` (None/Some(0) render nothing) + finalize gap assertion (35 bytes: 10 reserved entries vs 3 actual).
| 2026-08-08 | — | **Opus decode "GOP audio sample count disagrees with the R.8 expectation" — diagnosed as stale-encoder ceiling math, not a current-code bug.** `check_gop_sample_count` (`zmbc-core/src/opus.rs`) rejects files whose §6.35 Opus packet table declares a `gop_audio_samples` that is not the R.8 floor-math span of the GOP's frames (the exact slot the player's Web Audio timeline schedules — a mismatch would misplace the audio at the GOP boundary). The web player's `245530 vs 245529 for frames 0..255` on a 49.8515-fps file is exactly the ceiling-vs-floor signature of a pre-`01572ba` (2026-08-06) encoder — the current encoder writes floor (`cumulative_samples`) on both sides of the timing closure, and that commit's breaking note already declared older Opus files unreadable. Verified: the formula provably yields 245,529; ~75 on-disk Opus files all delta=0 (zmbc19 re-encodes, farm outputs, catalog-sync media mirror); a live re-encode of `xtal_004.avi` with the current release binary is consistent across all 44 GOPs. The offending file (fr=49851488/1000000, frames 0..255 — matches the error exactly) was farm-encoded by a stale binary: the farm `config.yaml` still pointed at the pre-rename `zmbv` checkout (deleted since). The catalog-sync mirror is already re-encoded (`xtal_004.re.zmbc` / `hplus_003.re.zmbc`). Action if the error persists: re-encode the stale bucket (e.g. prod R2) with a current build + fix the farm config's dead `zmbv` path. No code changed. See knowledge.md audit-trail entry. |
| 2026-08-07 | | **Per-GOP integer-zoom detection from ALL frames — probe-time content sampling removed.** An ambiguous DOS resolution (640×400 — native, or a 2× capture of 320×200?) can no longer be decided at probe time from a sample: a capture may open with a solid intro and only later reveal scaled content, and the answer can differ per GOP ("you have to check all frames from all gops; we cannot know before"). Candidate inputs (exact DOS res that is also an integer multiple ≥ 2 of a smaller DOS base — 640×400, 640×480) are therefore NOT pre-scaled: the ffmpeg pipe / native ZMBV reader emits source resolution, and at GOP seal time `seal_gop_zoom` (streaming.rs) votes over EVERY frame of the GOP via the new `validation::gop_integer_zoom_factor` (raw-solid pre-check on 32 samples, then RGBA block-uniformity votes, resolved exactly like the batch sampler — strict majority, ties toward the smaller factor, gated to DOS bases). Solid-intro GOPs abstain and keep source dims; scaled-content GOPs are downscaled nearest-neighbour to the base. The per-GOP `gop_width`/`gop_height` lead-in (§6.34, unconditional) carries each GOP's own dims, the header keeps the source/max dims, and `FLAG_HAS_PER_GOP_VARIANTS` is set so `verify`'s audit and decoders accept varying dims. `--force-integer-zoom` keeps its deterministic global semantics (disables per-GOP); new `--no-per-gop-zoom` (default on) opts out entirely — the lossless e2e passes it so byte-exact fixtures (xtal_004.mkv) stay at source dims. Superseded probe-time machinery removed: `native_rgba_sample` (+ 3 tests), `detect_zoom_content_video`, `sample_video_frames_rgba`. The zoom detector was consolidated into `zmbc-avi/src/zoom.rs` as the single source of truth for BOTH encoders (the WASM encoder's own zmbc-avi copy was removed in the parity follow-up below). Tests: 7 `gop_zoom` unit tests (all-solid → None, native → None, 2× → 2, xtal solid-intro+content profile, native minority, pal8-through-palette, raw-solid skip) + new e2e `tests/e2e_per_gop_zoom.rs` with deterministic rawvideo bgra fixtures: native noise stays 640×400 per GOP, 2×-upscaled content drops to 320×200 per GOP, and a solid-intro+content concat yields a mixed file `[(640,400), (320,200)]` whose `verify --input` passes. |
| 2026-08-07 | | **WASM parity: `zmbc-encoder-wasm` now does per-GOP zoom from ALL frames — the ~5/6-stream probe pass is gone.** The web encoder previously ran `detect_zoom_from_avi` (5 spread samples, decoding most of the stream) and applied ONE global zoom to every GOP — a frozen progress bar on large files, and a solid intro could starve the sample. It now mirrors the desktop exactly: candidate sources (exact DOS res that is also an integer multiple ≥ 2 of a smaller DOS base) are left at source resolution, and at each GOP-seal site (main flush + trailing flush) `seal_gop_zoom` votes over EVERY raw frame of the GOP via the SHARED detector — the whole detector (`DOS_RESOLUTIONS`, `is_dos_resolution`, `detect_zoom`, `gop_integer_zoom_factor`, `detect_zoom_content_from_rgba_frames` + 25 tests) moved from `zmbc-encoder/src/validation.rs` into `crates/zmbc-avi/src/zoom.rs` (zmbc-core promoted to a regular dep for `raw_to_rgba`); `validation.rs` re-exports them so `streaming.rs` imports are unchanged. Downscaled GOPs stamp per-GOP `gop_width`/`gop_height` in the unconditional lead-in, the header keeps the source/max dims, and `FLAG_HAS_PER_GOP_VARIANTS` is back-patched into the header flags byte at the end (the header is written before the GOPs, like the gop_count u24). Progress simplifies to ONE phase: initial ~0.01 tick + per-GOP fractions → exactly 1.0 (probe windows `PROGRESS_PROBE_START/END` removed; frontend progress tests updated to direct fractions). Tests: 3 new in-process wasm tests with deterministic 640×400 pal8 keyframe fixtures (`build_pal8_multi_keyframe_avi`): scaled content → GOP dims `[(320,200)]` + flag set, native gradient → `[(640,400)]` + flag clear, solid-intro+scaled in one GOP → `[(320,200)]`. Wasm suite 14 green; desktop encoder + zmbc-avi suites green. |
| 2026-08-07 | | **`--report` Per-GOP table surfaces the per-GOP zoom decisions.** The HTML report's Per-GOP detail table (and the terminal per-GOP summary) now carries a **Zoom** column: per GOP, the ENCODE-TIME integer-zoom decision — "2× (640×400 → 320×200)" when `seal_gop_zoom` downscaled that GOP to the DOS base, "—" when it kept its source resolution (or no notes exist). The notes are recorded at the 3 GOP-seal sites in `streaming.rs` (boundary flush / interval-full / trailing GOP) in file order and injected into the report context — the on-disk per-GOP dims alone can't distinguish a zoomed GOP from a natively-smaller one (e.g. a 320×200 input in a multi-res concat), so the decision is captured where it's made. New `ReportContext::per_gop_zoom: Vec<Option<(u16,u16,u16,u16)>>` (src → base); reports built purely from a file show "—". Tests: report unit tests (HTML Zoom column with zoomed/native/notes-absent rows, terminal summary mirror) + a new e2e in `e2e_per_gop_zoom.rs` asserting `encode --report` writes the note for every downscaled GOP. |
| 2026-08-06 | | **Native DOSBox AVI (ZMBV + PCM) decode — no ffmpeg for these inputs (commits `87e5917` + `26771fd`).** `encode --from-video` on a ZMBV AVI now demuxes with the new shared `crates/zmbc-avi` RIFF/AVI reader (hdrl stream info + movi chunk streaming + WAVEFORMATEX audio info) and decodes with the existing `zmbv-decoder` entirely in-process — no ffmpeg/ffprobe subprocess, no lossy rawvideo round trip. `native_avi.rs` (encoder) supplies `probe_native` (VideoProbe parity + the REAL stream pixel format decoded from the first keyframe — DOSBox's BITMAPINFO often says 32 bpp regardless — plus the pal8 palette), `read_frames_native` (raw frames in the stream's own bpp layout, nearest-neighbour resized to the scale target like ffmpeg's neighbor scale), `native_audio_slices` (per-frame FLAC or raw s16le PCM slices from `01wb`/`01bd` chunks, codec-aware since `26771fd`) and `native_rgba_sample` (content zoom detection). `streaming.rs` probes natively first and falls back to ffmpeg unchanged for anything non-ZMBV (h264/mkv/mp4…), non-16-bit-PCM audio, or non-AVI. Content-zoom detection, per-GOP variants and the footer tracker are shared with the ffmpeg path. Coverage: 6 `zmbc-avi` + 6 `native_avi` unit tests (probe, fallbacks, resize, audio slicing, empty-chunk skipping) and a real-world pal8 ZMBV-in-AVI fixture (`pal8_zmbv_native_fixture.avi`, cut by `scripts/zmbv-cut-avi.py` from a deliberately high-motion window whose 29 delta frames all carry DELTAPAL) in the lossless round-trip e2e — the only fixture that reaches the native path, closing the previous coverage hole where a delta-palette misparse would corrupt every delta frame while all `.mkv` cases stayed green. |
| 2026-08-07 | — | **Web-player streaming reads batched into ≥1 MiB aligned chunks with an LRU chunk cache (commit `513f875`).** `ZmbcRemoteFile.open()` now issues ONE initial Range request that covers the header, the §E.7 at-start index and the first GOP blocks (previously four small reads: 44-byte header, 1-byte probe, 12-byte chunk header, index content) — the same response doubles as the Range-support probe and reports the total file size via Content-Range. Every block read (`fetchFrameBlock`/`fetchFrameRange`) goes through whole aligned chunks of at least `MIN_BATCH_FETCH_SIZE` (1 MiB, up from 256 KB) served by a byte-bounded LRU chunk cache (6 MiB), so reads inside an already-fetched chunk cost no request; concurrent readers of the same chunk share one in-flight fetch (`_chunkInflight`), and the cold-start/seek-miss coalescing (`_fetchBlockBatch`) still batches runs of small blocks. A whole-file 200 (server ignored Range) is still refused so block slices stay aligned. New `decoder-remote.test.ts` (8 tests against a mock range server): one-request open, cache-hit reads, ≥1 MiB aligned fetches, chunk-boundary assembly, shared in-flight, whole-file-200 refusal, sub-1 MiB files. Shared suite 430 green, platform tsc clean. |
| 2026-08-07 | — | **Watch header metadata line leads with a separator (commit `46003f6`).** The subtitle cluster (group · platform · party · year) now starts with a leading “·” so it visually separates from the bold title span rendered above it — the header reads `name · group · platform · …`. |
| 2026-08-06 | — | **Thumbgrid capped at 64 cells.** Both generators (`zmbc-encoder encode --thumbgrid`, `zmbc-inspect thumbgrid`) keep at most **64 cells** in the AVIF contact sheet: every GOP up to 64, else every Nth keyframe — stride = ceil(gop_count/64), so 65–128 GOPs hold exactly "one of every two pictures" — always ending on the final GOP's keyframe (the actual walked GOP count drives the stride, not the header field, which can be bogus on legacy flat files). The web player derives the same stride from the manifest `gopCount` (`loadServerThumbgrid` in `zmbc-web-player-shared` exposes `gopStride`, aggregates per-cell frame counts so `getGridCell` containing-cell mapping stays exact, and the nearest-thumbnail fallback samples by stride); browse cards map `thumbnail_gop` → cell via `floor(gop/stride)` and the studio GOP picker maps both directions, so cells are never conflated with GOPs on >64-GOP files. Tests: stride/cell-count unit tests + 66-GOP → 33-cell → 1280×600 grid integration tests in both `thumbgrid.rs` files; 7 new TS grid tests (100/128/129 GOP caps, bucket aggregation, stride fallback). Docs updated (CLI, KANBAN, CHANGELOG, knowledge, ARCHITECTURE, DOWNSTREAM, TESTS, presign README). |
| 2026-08-06 | — | **`--force-rgb888` encode flag (commit `da8dd29`).** Force 24-bit RGB888 for the whole encode regardless of the source's native format: the ffmpeg pipe converts every input to bgr24 (native ZMBV sources fall back to the pipe since the in-process reader can only emit the stream's own format; native audio extraction still runs in-process), the header declares RGB888, and per-GOP PAL8 auto-detection is disabled so no GOP is re-palettised. Size impact measured on real captures (report in `FORCE_RGB888.md`): rgb565→rgb888 costs ~4–7 %, pal8→rgb888 ~4–55 % depending on content density. Implementation: `cli.rs` (flag, conflicts with `--force-pal8`/`--pixel-format`, implies `--from-video`), `pack.rs`/`streaming.rs` (uniform `target_pf`, pipe output format follows the target, native-video gate off), `main.rs`. Encoder 156 tests green. |
| 2026-08-06 | — | **Encoder audio pipeline: skip the FLAC intermediate for Opus targets (commit `26771fd`).** Extraction slices the source PCM once per video frame and keeps raw interleaved s16le PCM slices when the target codec is Opus (per-frame FLAC streams for FLAC targets, unchanged) — the old path encoded per-frame FLAC only to decode it back during the GOP splice. `audio.rs` `extract_per_frame_audio`/`slices_from_pcm`/`pcm_slices_from_pcm` dispatch on `audio_codec`; `native_avi.rs` and the `--from-zmbc` path pass the target codec through. |
| 2026-08-06 | — | **Batch progress bar for multi-output runs (commit `5c5617d`).** `[1/N] name` bar above each file spinner when a run produces several independent outputs (`--no-concat` N inputs or auto mode N units); hidden when not a tty. `pack.rs` clears the bar on unit abort (`b.finish()`), drops the now-used `#[allow(dead_code)]` on `BatchProgress`; `scripts/zmbc-encode.sh` mirrors it (`--no-progress` disables). `docs/CLI.md` updated. |
| 2026-08-06 | — | **Opus packet-table arithmetic single-sourced into `zmbc-core` (commits `52e95a5` + `109de8f`, OPUS-REVIEW R3/C1).** The two decoders duplicated §6.35 table validation + `pre_skip` trim — where this format's bugs have actually lived (the `1c4e80b` defect was per-packet `pre_skip` trimming; OPUS.md F5 was the two sides disagreeing about which framerate sizes a GOP). New `zmbc-core/src/opus.rs` owns `split_opus_packets` (count vs sample count, payload overrun, under-read, zero-length packet), `opus_trim`, `gop_sample_span` (R.8 span at the GOP's **absolute** start frame) and `check_gop_sample_count`; both decoders keep only their codec loop + output layout (planar f32 browser / interleaved i16 desktop). `seekable.rs` drops the now-unused `gop_pcm_offsets`. The encoder e2e oracle deliberately keeps its own independent copy — shared code cannot disagree with itself. 10 `zmbc-core` unit tests; core + wasm-decoder suites green. |
| 2026-08-06 | — | **Web-player audio: planar PCM off the main thread + prefetch above the pixel ceiling (commit `8b0046c`, ).** The wasm decoder emits planar f32 (channel-contiguous) so `AudioBuffer.copyToChannel` is a memcpy — `scheduleGop` no longer de-interleaves ~1.9M samples in a JS loop on the main thread right when audio must start (a direct `lateBy` contributor). Audio decode-ahead is bounded independently of the decoded-RGBA pixel ceiling (`DECODED_LOOKAHEAD_MAX_BYTES`), so long GOPs keep audio prefetch even when their RGBA is over budget. Retires the dead `pcm` option on `AudioPlayer.play()` and the unreachable `dec.audioPcm` arm (OPUS-REVIEW C2). |
| 2026-08-06 | — | **Decoder audio state consolidated into one `GopAudio` value (commit `3904b6c`, OPUS-REVIEW R2a).** The audio tuple (bytes, isPcm, sampleRate, channels, startFrame) previously lived as loose fields in three parallel families + the worker mirror, hand-copied at 14 sites — a partial copy was silent and not expressible as a type error, and both OPUS.md audio-gap bugs (F1, F3) were exactly that shape. `GopAudio` is one immutable exported value; 15 tuple fields → 3, 14 clustered-assignment sites → 2. |
| 2026-08-06 | — | **Shared `AudioTimeline` extracted from both player views (commit `8a6fdec`, OPUS-REVIEW R1).** watch.ts + simple-player.ts duplicated the audio-playback layer (8 byte-identical methods, 335 lines) so every audio fix landed twice. `zmbc-web-player-shared/src/audio-timeline.ts` now owns the Web Audio timeline, pending-PCM queue, startup audio gate and hidden-tab keep-alive. |
| 2026-08-06 | §E.7 | **ZIDX index moved to the start of the file + 1-byte per-GOP frame counts.** The `"ZIDX"` chunk now sits immediately after the `"ZMBC"` header chunk, so a reader fetches header + index in one read (§E.7; the at-start placement is unconditional — no header flag). Content: `u32 LE entry_count` + `M × 5` bytes (`u32 size | u8 frame_count`), **no sentinel**; GOPs cap at 255 frames and the default keyframe interval is now 255. Encoders reserve the fixed-size chunk at encode time and rewrite it in place at finalize — the first GOP never moves, and a ZIDX CRC mismatch means the index is bogus (readers fall back to sequential scanning, skipping the chunk by header length). Readers derive the GOP stream end as `gop_base + Σ sizes`, so `"META"` is now **appended after the GOPs** (both `encode` paths + `tags set`; the header gains a u24 `gop_count` cross-checked against the index entry count). Touched: `zmbc-core` (footer `parse_from_start`/`stream_end`/`zidx_gop_base_from_buffer`, seekable, reader), desktop + wasm encoders, wasm decoder (`gop_base` field, flag-aware parse + metadata walk), TS `decoder.ts` (start-located ZIDX fetch) + `gop-stats.ts` (5-byte entries), `verify`/`validate`/`tags`. Tests: new at-start fixture unit tests in `footer.rs`, concat e2e + wasm ZIDX test updated; core 192 + encoder suite + wasm + 346 shared + 239 platform vitest green; end-to-end wasm smoke (encode → parse → decode → META) verified. |
| 2026-08-05 | — | **GOP audio payloads stored raw — no zlib/zstd wrapper.** `gop_audio_payload` drops its second compression container (FLAC/Opus are already entropy-coded; the wrapper bought ≤1% at the cost of a decompress pass per GOP). Modern encoders (wasm + desktop + `--from-zmbc`) write raw FLAC / raw §6.35 Opus packets and set new header flag bit6 (`FLAG_AUDIO_PAYLOAD_RAW`, `0x40`); readers sniff the payload magic (`28 B5 2F FD` zstd / `78 xx` zlib) and only decompress legacy files (flag clear), so old files play unchanged. `zmbc_core::decompress_audio` centralizes flag-aware decode across wasm decoder, desktop player, `pack.rs`, `verify.rs`. FORMAT.md updated. All crates green: core 188, encoder e2e, player, wasm+inspect+worker-sheet; wasm32 check clean; doc-drift ok. |
| 2026-08-05 | — | **Stable video id in the URL (commit `3c55768`).** Catalog manifest entries gain a persisted `id` (title-slug + 4-hex FNV-1a hash, e.g. `astral-blur-d6fe`) so links survive file renames and re-encodes — routing is no longer URL-as-identity. Watch/studio routes accept `?id=` (resolved through the memoized manifest, `?url=` fallback); browse cards, featured slides and the studio edit button navigate by id. The slug+hash algorithm is byte-identical across the TS frontend and the three Python manifest writers (`zmbc-s3-presign`, `zmbc-encode-farm`, `catalog-sync`), so legacy manifests resolve to the same ids the backends assign — old links keep working. Implementation: `manifest.ts` (`id`, `titleSlug`, `fnv1a16`, `entryId`, `loadEntryById`), `main.ts` routing, `browse.ts` links, `manifest.schema.json`, backend `app.py` writers; tests in `manifest.test.ts`, `browse.test.ts`, `test_sync.py`. Platform 239 + shared 336 + catalog-sync tests green, tsc clean. |
| 2026-08-05 | — | **WebGL renderer fixes (commit `288b857`).** Two fixes that made the scaling modes crash or overflow. **(1) Shader varying mismatch:** the `direct` scaling variant paired `NEAREST_VERTEX` (varying `v_tex`) with the scaling fragment shaders (reading `v_uv`) — every scaling program failed GLSL interface matching and `new Renderer()` threw `"FRAGMENT varying v_uv does not match any VERTEX varying"`, crashing the watch and simple players on load in every browser. `v_tex` renamed `v_uv` (unifying all vertex shaders); new `shaders.test.ts` statically checks every VS/FS pairing the renderer compiles declares matching varyings (fails on the old naming). **(2) Viewport overflow feedback loop:** the fill scaling modes (`two-pass`/`subpixel`) sized the canvas to `parent.clientHeight`, but the flex parent's height was content-driven by the canvas itself — a loop that grew the canvas past the window, pushed the transport controls off-screen, and made the two fill modes end up at different sizes (identical fit math). `_fitSize` caps `maxW`/`maxH` at the window size; the player pages get a definite `100vh` column (`style.css` `.watch`, `simple-player.css` `#app.simple-player`) with `min-height: 0` viewports, so the fit converges and controls stay visible. Verified in real Chrome (SwiftShader): all three modes stable, `two-pass`/`subpixel` identical, controls visible, zero console errors. Tests: renderer window-cap + test `innerWidth` stub, shader pairing guard. Shared 346 + platform 239 green, tsc clean. |
| 2026-08-05 | — | **Sample-accurate Opus decode — `pre_skip` + per-frame carve (commit `1c4e80b`, branch `feat/wasm-direct-opus`).** The raw §6.35 Opus-packet decoders (wasm `decode_raw_opus_pcm`, desktop `decode_raw_opus`, e2e mirror) now **accumulate** all decoded packets into one stream, drop the encoder lookahead (`pre_skip`) **once**, then **carve** each frame's exact R.8 sample count advancing by each packet's decoded (padded) length. The old per-packet trim was misaligned by Opus's stream delay — content bleeds across packet boundaries — leaving 152-sample silent holes at every frame boundary (the long-standing audible "gaps in audio"). Empirically confirmed via an impulse-alignment probe (impulse at input 0 lands at decoded ~312 = `pre_skip`). **Vendored `opus-decoder` 0.1.1** at `vendor/opus-decoder` (`[patch.crates-io]`) with a one-line clamp of the CELT collapse-mask block count to 8 (`b.min(8)`, libopus `IMIN(b, 8)`) — upstream overflow-panics (`1u8 << i` for i ≥ 8) in debug builds on transient-heavy packets; realistic-content + impulse regression test added. Legacy per-GOP Ogg Opus files keep the historical decode path (documented as legacy-only). Tests: bit-exact round-trip (accumulate reference), no-padding-hole tail-RMS alignment assertion, trailing-short-packet carve, decoder no-panic regression; e2e Opus pipeline decodes with the same model, **RMS ratio 0.9992** vs source; 11 wasm + 37 desktop tests, dev+release wasm builds, fmt/clippy clean. |
| 2026-08-05 | — | **Web-player viewport scaling modes (commit `1c4e80b`).** Three fill-the-viewport scaling modes, persisted in preferences: **Padding (crisp)** (integer-scaled, letterboxed — previous behaviour), **Integer + Smooth** (integer nearest pass then bilinear blend to fill the viewport; single-pass shader mapping output pixels into the integer grid), and **Subpixel Grid AA (Sharp Bilinear)** (same grid, R/B channels sample ⅓ texel either side of green for ClearType-style horizontal resolution). Selectable on the watch page and the simple player; both selectors share `SCALING_MODES` / `scalingModeLabel` (simple player no longer hardcodes option strings). CRT presets combined with a fill mode render through an FBO so scanlines/masks land on output pixels. Implementation: `zmbc-web-player-shared/src/{shaders,renderer,user-preferences}.ts`, `watch.ts`, `simple-player.ts`, `main.ts`. Tests: 19 renderer tests, 228 platform tests, tsc clean. **Correction (2026-08-09):** these were originally described as covering "integer-grid fidelity, subpixel shifts" — they do not. `renderer.test.ts` runs against a mock GL context, so it can only assert canvas sizing, program/shader counts and uniform uploads; no test evaluated the GLSL. Two shader defects shipped as a result (see the 2026-08-09 entry above), and the pixel math is now covered by the `scaling.ts` CPU mirror + `scaling.test.ts`. The third mode described here, **Subpixel Grid AA, was retired on 2026-08-09** — correcting its fringe to be display-relative left it ~2 % different from Integer + Smooth, and it assumed an RGB subpixel order browsers cannot detect. Two modes remain. |
| 2026-08-04 | | **GOP slider thumbnails shipped + the 4:3 thumbnail rule.** `zmbc-encoder encode --thumbgrid` writes `<stem>-thumbgrid.avif` (per-GOP keyframe AVIF contact sheet via the keyframe early-stop) + `<stem>-thumbgrid.avif.layout.json` (grid shape, per-cell GOP index / frame count / dims, source dims + `aspect_ratio` + framerate) + `<stem>.thumb.avif` card poster, and stamps `thumbnail_frame=<N>` META; `zmbc-inspect thumbgrid` mirrors it for upload moderation. **4:3 cell rule:** all three grid generators (encoder, inspect, browser `generateThumbnailGrid` scrubber sprite) now stretch each keyframe to fill the fixed 4:3 cell (160×120) — never letterboxed — and the card poster is a fixed 4:3 320×240 stretch, so browse cards, the scrubber, and the studio slider agree on what a GOP looks like. Browse cards show the single configured `thumbnail_keyframe` cell in a 4:3 `aspect-ratio` box (hover cycles cells by horizontal position). Catalog thumbgrids regenerated (`astral` heterogeneous concat now full-bleed; homogeneous files byte-identical). Implementation: `crates/zmbc-encoder/src/thumbgrid.rs` (new), `crates/zmbc-inspect/src/{render,thumbgrid}.rs`, `zmbc-web-player-shared/src/thumbnail-grid.ts` (+ `ImageData` polyfill in tests), `browse.ts`, `style.css`. Tests: 16 encoder-bin (incl. stretch/full-bleed), 2 e2e_thumbgrid, 26 TS grid; clippy clean. |
| 2026-08-04 | | **Web-player audio repaired — browsers reject Opus streams missing the OpusTags page.** 's per-GOP OpusTags stripping (commit `0ae29b8`) broke `decodeAudioData`: browser demuxers (FFmpeg-based) refuse stripped Opus and the player was silent. `audio.ts` now runs `ensureOggOpusTags()` immediately before `decodeAudioData` — it parses the leading Ogg pages and, when page 2 isn't `OpusTags`, splices a minimal valid OpusTags page (empty vendor, 0 comments) with a correct Ogg CRC-32 and the OpusHead serial (restoring the contiguous 0,1,2,… page sequence) between OpusHead and the first audio page. FLAC / PCM / non-Ogg / already-tagged streams pass through unchanged; the sequential-playback decode cache is keyed on the original bytes so per-frame repair costs nothing. Proven byte-identical against an independent Python reference and browser-verified in real Chrome. Tests: `audio-ogg.test.ts` (8) using a real stripped-Opus fixture (`test-fixtures/stripped-opus.bin`) + golden CRCs; full shared suite 303 green. |
| 2026-08-04 | | **Feature flags + platform rename + studio-enabled deploy.** New `zmbc-web-platform/src/features.ts` — opt-OUT deployment flags (`ZMBC_DISABLE_CRT` / `_UPLOAD` / `_STUDIO`) mirroring `media-base.ts`, so one bundle can ship read-only or studio-enabled builds. `frontend/zmbc-web-player/` renamed to `frontend/zmbc-web-platform/` (workflow `deploy-web-player.yml` → `deploy-web-platform.yml`); dev media bucket switched to `lowres-media-dev`. New `backend/deploy/studio/` (nginx + `Containerfile.web`) for the studio-enabled image; prod/staging `Containerfile.web` moved to the npm-based build (removed pnpm lockfiles). The `lowres-platform/deploy/studio` docker-compose + `deploy/static/build.sh` (builds dist-public + dist-studio) are tracked in the lowres-platform repo. |
| 2026-08-03 | — | **Explicit `--concat` now supports mixed pixel formats via per-GOP variants.** Previously only auto-detected `prefix_NNN` sequences could concat heterogeneous inputs; explicit `--concat` hard-rejected resolution/pixel-format/framerate mismatches ("pixel format must match across all inputs"). Both concat entry points now use per-GOP variants: each GOP keeps its native resolution + pixel format (per-GOP `gop_width`/`gop_height` + `gop_pixel_format` byte under FLAG_PER_GOP_PIXEL_FORMAT), mismatched framerates keep each GOP's own cadence (header states the first input's rate — removed the old `-r` coercion), and the header pixel format becomes the greedy max. Audio stays strict (one audio stream per file). `--loose-concat` still wins (re-encodes every input to the first input's spec; header keeps the first input's dims — fixed a latent auto+loose header-dims inconsistency where the header used max dims instead). Implementation: `pack.rs` (`per_gop_variants = matches!(mode, Auto | Concat)`; Concat branch passes `effective_multi_res` + `per_gop_variants`, with `effective_multi_res = multi_res || (per_gop_variants && !loose_concat)`), `validation.rs` (docstring + warning text), `cli.rs` help, `docs/{CLI,ARCHITECTURE}.md`. Tests: `e2e_concat_pixel_format_mismatch_is_rejected` rewritten as `e2e_concat_pixel_format_mismatch_uses_per_gop_variants` (64×48 rgb24 + 64×48 rgb555le → greedy-max Rgb888 header, FLAG_PER_GOP_PIXEL_FORMAT, input-2 GOP stamps Rgb555, verify clean) and `e2e_concat_framerate_mismatch_is_rejected` rewritten as `e2e_concat_framerate_mismatch_keeps_per_gop_cadence` (30/1 + 60/1 → 90 frames, header 30/1); loose-concat header-dims test still green. Full workspace: 484 tests, clippy clean. |
| 2026-08-02 | — | **Encode report shows per-GOP resolution + pixel format — HTML Per-GOP detail columns and a terminal mirror.** The report's Per-GOP detail section (previously frames + bytes only) now displays each GOP's own **resolution** and **pixel format** alongside its frame count, so heterogeneous per-GOP variants concat is verifiable at a glance. `zmbc-core` `GopStat` gains `gop_width`/`gop_height`/`gop_pixel_format` (with a full `new_with_variants` constructor; `new`/`new_with_time_audio` delegate to it), populated by `SeekableZmbcReader::gop_stats` from each GOP's own lead-in — per-GOP dims when the per-GOP variants flag is set, header fallback otherwise, `0`/em-dash for synthetic/legacy stats. The HTML detail table (`render_per_gop_section`) adds Resolution + Pix fmt columns; the terminal now mirrors it via `render_per_gop_terminal_summary` (plain-text `GOP # / Frames / Resolution / Pix fmt` block printed after the `Wrote … (HTML report …)` line — empty when the file has no footer index, so no spurious output for footer-less files). Implementation: `zmbc-core/src/{footer,seekable}.rs`, `zmbc-encoder/src/report/{mod,html,tests}.rs`, `streaming.rs`. Tests: `gop_stats_reports_per_gop_dims_and_pixel_format` (seekable), `per_gop_table_renders_resolution_and_pixel_format` + `render_per_gop_terminal_summary_lists_resolution_and_pixel_format` (report); verified end-to-end on a 64×48 rgb24 + 96×72 rgb555le variants concat (terminal prints `GOP 0 … 64×48 RGB888 / GOP 1 … 96×72 RGB555`). `docs/TESTS.md` report-test table updated. |
| 2026-08-02 | — | **`encode` UX redesign — `pack` renamed to `encode`, automatic `prefix_NNN` sequence detection, `--concat`/`--no-concat` replace `--batch`.** The `pack` subcommand is renamed `encode` (removed entirely, no hidden alias — `pack` now errors). `--from-video` keeps its bare-list form (`num_args 1..`). The default **auto** mode detects numbered sequences: files sharing a `prefix_NNN.ext` pattern (numerically sorted, e.g. `astral_001..006.avi`) are concatenated into `<dir>/<prefix>.zmbc` per detected group, and every unrelated file encodes independently into `<dir>/<stem>.zmbc` — so a bare glob `encode --from-video *.avi -o dir/` does exactly what the demoscene capture workflow wants. `--concat` forces all inputs into one output (named after the first input); `--no-concat` forces one output per input (folded from the previous `--batch`, with the same directory-output requirement, per-input error context and bare-`--report` per-input derivation). Concat-only flags (`--loose-concat`/`--multi-res`) with `--no-concat` print an ignore note; `--concat` with a detected-sequence name derives `<prefix>.zmbc`. Implementation: `cli.rs` (`Encode` subcommand, `concat`/`no_concat` conflict flags), `pack.rs` (`ConcatMode` enum, `detect_sequences`/`split_sequence_name`/`unit_output_stem`, dispatch rework), `main.rs` wiring. Tests: sequence-detection + mode-resolution unit tests, and the `--batch` e2e rewritten as `e2e_no_concat_bare_list_one_output_per_input`; all concat e2es now pass explicit `--concat`; a regression-fence e2e (`e2e_encode_rename_pack_is_rejected_and_help_lists_encode`) spawns the real binary to assert `pack` is hard-rejected (`unrecognized subcommand 'pack'`) and `--help` lists `encode` in the Commands block but not `pack` there, guarding against a future accidental alias or re-registration of the removed subcommand. `scripts/zmbc-concat.sh`/`zmbc-encode.sh` invoke `encode --concat` for multi-input buckets; `docs/CLI.md` rewritten for the new surface. |
| 2026-08-02 | — | **`pack` gains `--batch` — one `.zmbc` per input in the output directory, plus bare-list `--from-video a b c`.** A shell-expanded glob (`pack --from-video '*.avi' -o dir/ --batch`) previously failed with clap's "unexpected argument" error because `--from-video` only accepted repeated flags (the §6.32 concat form); now a single flag accepts multiple values (`num_args = 1..`) and a new `--batch` flag encodes each input **independently** into `<dir>/<input-stem>.zmbc` (each input its own single-input encode — no concat uniformity checks, so mixed resolutions/framerates/pixel formats are fine). Concat semantics are unchanged when `--batch` is absent. Bare `--report` derives one `<dir>/<input-stem>.html` per input; explicit `--report PATH` with `--batch` is rejected (one path cannot hold N reports). Implementation: `cli.rs` (`num_args 1..` + `batch` flag), `pack.rs` (`run_encode_batch_from_video` branch in `run_encode_dispatch`, created before the single-output resolution), `main.rs` wiring. Review fixes: `--batch` errors when no `--from-video` inputs are given (a `--batch --from-zmbc x` combo would otherwise silently encode nothing), per-input errors are wrapped with the failing input's path, and `--loose-concat`/`--multi-res` with `--batch` print an ignore note. Tests: 3 unit tests (batch requires a directory output; batch without `--from-video` errors; explicit report path rejected) + ffmpeg-gated e2e `e2e_batch_mode_bare_list_one_output_per_input` (mismatched 64×48@30 + 96×72@60 inputs → `alpha.zmbc` 30 fr + `beta.zmbc` 60 fr, no concat). `docs/CLI.md` documents both forms; TESTS.md table row added. |
| 2026-08-02 | — | **Workspace clippy runs clean — 5 pre-existing warnings from the frame-counts commit fixed.** `cargo clippy --workspace --all-targets` now passes with **zero warnings**, clearing the pre-push gate (`.pre-commit-config.yaml` runs `clippy --workspace --all-targets -- -D warnings` at pre-push, so this was needed before the next push). The warnings came from the frame-counts commit (`846cd68`): `zmbc-core/src/footer.rs` `ZmbcIndex::has_frame_counts` `map_or(false, …)` → `is_some_and(|e| e.frame_count > 0)`; `zmbc-core/src/seekable.rs` dropped two redundant `kf_idx as usize` casts (chunked + flat branches of `seek_to_frame`, where `kf_idx` is already `usize`) and the `global_fi as u16` cast in the `write_zmbc_gop_chunked_frame_counts` test helper; `zmbc-encoder/src/footer_tracker.rs` dropped a no-op `.min(u16::MAX)` after `saturating_add(1)` on a `u16` (can never exceed `u16::MAX`). All mechanical and behavior-preserving; 184 zmbc-core lib + 100 encoder bin tests pass. The same commit also added the ffmpeg-gated e2e `e2e_pack_bare_report_into_folder_output` (see the bare-`--report` entry above) and a `docs/TESTS.md` row. |
| 2026-08-02 | — | **Bare `--report` derives its path from the output — one report per input in folder mode.** `pack --report` now accepts a bare form (no path): the HTML report path is derived from the resolved output by swapping the extension, so `-o outdir/ --report` writes `<outdir>/<input-stem>.html` next to each encoded input's `.zmbc`, and `-o out.zmbc --report` writes `out.html`. Explicit `--report PATH` is unchanged (the user-supplied path wins). The CLI `--report` arg becomes `num_args 0..=1` with `default_missing_value ""`; `pack.rs` gains `derive_report_path` and resolves the bare form in `run_encode_dispatch` (the `--input` ignore-note skips the empty derived form). Unit test for the derivation plus an ffmpeg-gated e2e (`e2e_concat_multi_input::e2e_pack_bare_report_into_folder_output`) that runs `pack --from-video <clip> -o <dir>/ --mode zlib --no-audio --report` through the real release binary and asserts the folder-mode `<dir>/capture.zmbc` (with the source frame count) and the bare-report-derived `<dir>/capture.html` (complete, self-contained, > 4 KB); the clip's low colour count can trigger per-GOP PAL8 auto-detection, so the report capture also exercises the `seek_to_frame` per-GOP pixel-format fix below. `docs/CLI.md` documents the bare form. Along the way this surfaced a pre-existing `seek_to_frame` bug (present before the frame-counts commit — reproduced at `848b9fa`): the reader decoded every GOP with the **header's** pixel format, so files written by the per-GOP PAL8 auto-detection failed with "truncated frame: expected N bytes, got N − w×h", which broke all `--report` generation for such inputs. `zmbc-core/src/seekable.rs` `seek_to_frame` now decodes with the GOP's own `gop_pixel_format` (falling back to the header), the same rule `verify` applies; regression test `seek_to_frame_honors_per_gop_pixel_format` added in `zmbc-core/src/seekable.rs::tests`. |
| 2026-08-02 | — | **`pack --output` accepts a directory — folder output for batch encodes.** `zmbc-encoder pack -o <dir>/` now treats `--output` as a directory when the path is an existing directory or ends in a path separator; the directory is auto-created and the real output file is derived from the input stem: `<dir>/<input-stem>.zmbc` (works for `--from-video`, `--from-zmbc`, and `--input`). With multiple `--from-video` inputs the existing concat semantics are preserved and the merged output takes the first input's stem (`clip1.avi clip2.avi -o dir/` → `dir/clip1.zmbc`). Plain file `--output` paths behave exactly as before. Implementation in `pack.rs` (`output_is_directory` / `resolve_output_path` + dispatch wiring), with unit tests for the folder detection and stem derivation, plus a no-ffmpeg e2e (`e2e_from_zmbc_recompress::e2e_from_zmbc_output_accepts_directory`) that re-encodes an in-process-built `.zmbc` into a trailing-slash folder and verifies the derived output's frame count and `verify` integrity. `docs/CLI.md` documents the folder form for both `--from-video` and `--from-zmbc`. |
| 2026-08-02 | — | **Deferred backward-seek optimization landed — per-GOP frame counts in the footer index.** Closes the OPUS-REVIEW deferred item (backward seeks previously reset streaming state and walked a full linear decode from block 0). The `"ZIDX"` footer entries grow from 4 to 8 bytes (`u32 keyframe_block_size | u16 frame_count | u16 reserved`), gated by new header flag bit 1 `FLAG_INDEX_FRAME_COUNTS`, so readers map any target frame to its containing GOP via cumulative frame-count prefix sums — exact even when GOP sizes vary (shorter trailing GOP). **Wire format:** `zmbc-core` `IndexEntry` gains `frame_count`; `ZmbcIndex::parse_from_end` selects the 8-byte vs legacy 4-byte stride from the header flag; new `frame_count_at` / `gop_start_frame` accessors and an exact cumulative-count `nearest_prior_keyframe`; legacy 4-byte files still parse via a uniform GOP-size fallback. **Encoders:** `zmbc-encoder` (`pack`/streaming) and `zmbc-encoder-wasm` set the flag and write 8-byte entries with each GOP's real frame count. **Decoders:** `zmbc-decoder-wasm` parses with the flag and exposes `frame_count` through `footer_index` / `parse_index_entries`; `zmbc-inspect` and `zmbc-worker-sheet` validate both strides. **Web player:** `ZmbcRemoteFile` parses 8-byte ZIDX/flat entries via the flags byte — also fixing a chunked-format flags-byte offset bug (the content strips the 4-byte magic, so the flags byte sits at content offset 0x1B, not 0x1F; the old code read the reserved region and relied on the tail-scan fallback) — and `Decoder.decodeFrameStreaming` jumps straight to the target's GOP on backward / far-forward seeks instead of re-decoding every GOP from block 0 (legacy indexes keep the full-reset behaviour). 9 new TS unit tests (frame-count mapping, prefix sums, variable-GOP exactness, seek-jump counts, legacy fallback) + dual-stride Rust footer tests; full cargo workspace, 291 shared + 167 player vitest, and 23 Playwright specs green (the studio spec's mock server now answers Range requests with 206 + Content-Range slices, which the OPUS-REVIEW 9e check requires). |
| 2026-08-02 | — | **Web player audit (`OPUS-REVIEW.md`) — all findings fixed (commit `870ed9a`).** A fresh read of the playback, rendering, auth, catalog and upload paths (`zmbc-web-player/src` + `zmbc-web-player-shared/src`, ~10 kLOC) surfaced nine findings, every actionable one fixed with the audit's own suggested remedies plus unit tests. **(1) Injection into HTML attributes:** pouët.net `type`/`release_date` and catalog `visibility` were interpolated into attributes unescaped (third-party data crossing a trust boundary) — pouët `type` now passes a CSS-safe `typeClass()` sanitizer (`[^a-z0-9]` collapses to `-`, so it can never break out of the `class` attribute; unknown types just lose their badge colour), `release_date` is escaped, and the card visibility badge only renders for the known `unlisted`/`private` vocabulary instead of a `!== "public"` check. **(2) WebGL context leak:** the `Renderer` allocated a context + 5 programs + 10 shaders + 2 buffers + a VAO + a texture and exposed no disposal; browsers cap ~16 live contexts, so every watch visit leaked one (plus GPU memory) until non-deterministic force-lose. Added `Renderer.dispose()` (deletes all GL resources, `WEBGL_lose_context().loseContext()`), called from both `WatchApp.destroy()` and `Player.destroy()` alongside `decoder.free()`; `compileProgram` also `deleteShader`s after linking. **(3) Pause didn't stop audio:** `pause()` only flipped a flag, so up to a full GOP (~10 s at the default 500-frame GOP) of audio kept playing, and frame-stepping while paused started a fresh source per step. `AudioPlayer` gained `pause()`/`resume()` via `ctx.suspend()`/`ctx.resume()` (the running source is left in place so mid-GOP pause/resume stays frame-synced); both players wire them through `togglePlay()`/`pause()` — including the Space/Play-button branch that the first pass missed — and `showFrame` skips `audio.play()` while paused, so scrubbing and stepping are silent. **(4) GOP info panel:** `upload.ts` overwrote `prevPf`/`prevW`/`prevH` three lines before building the "X → X" change notes, so every row printed `fmt: PAL8 → PAL8` and `640×480 → 640×480`; prev values are now captured into locals before the reassignment. **(5) `requireAuth()` no-op in prod** is a deliberate, commented Phase-0 state (auth not yet implemented client-side) — kept, but surfaced explicitly in the docstring so anything added behind it can't silently inherit a no-op; real authorisation must live server-side in the presign/metadata endpoints. **(6)** `browse.ts` HTML-escaped a value into a CSS selector — HTML escaping is not selector escaping, and because the checkbox is written via `innerHTML` the browser decodes the entities so the live attribute holds the raw value, meaning the query never matched and removing a filter chip desynced the dropdown; now `CSS.escape(value)`. **(7)** `draw()` resized the canvas *after* drawing, and assigning `canvas.width`/`height` clears the drawing buffer — wiping the frame just rendered (masked during playback, persistent while paused). Size reconciliation is hoisted before the GL calls and the duplicated scale math deduped into `_fitSize()`/`_reconcileCanvasSize()`. **(8)** the four `escapeHtml` implementations were reduced to the single shared quote-escaping one in `zmbc-web-player-shared/dom` (`about.ts`, `stress.ts` and `auth.ts` local copies deleted — the two weak copies were the footgun behind finding 1's `auth.ts:467`). **(9) smaller items:** `setAttribute` aria-label no longer HTML-escapes (was double-encoding `&` into "amp semicolon" for screen readers); the `renderAuthOnRoute` comment corrected (it renders once into a body-level container and is deliberately NOT wired to route changes — re-renders ride the `zmbc-auth-changed` event); `u_texture` uniform locations cached per program at construction instead of `getUniformLocation` per frame; `fetchRange` rejects a 200 full-body response (server ignored `Range`) for bounded requests so block slices can't silently misalign, with the length check scoped to bounded ranges (open-ended tail scans run only behind the `supportsRange` gate); `_bgDecodesLaunched`/`_bgDecodesSkipped` are reset by `loadStreaming` (latent today since each view builds its own decoder); `showMockLoginModal` queries within its own backdrop (no document-wide ID collisions), settles on Escape, settles via a MutationObserver when the container is torn down (no more never-resolving promise), and traps Tab focus. **Deferred:** backward seeks still reset streaming state and walk a full linear decode from block 0 — a real fix needs per-GOP frame counts in the footer index, an encoder-format change out of scope for this session. 167 player + 282 shared vitest passing; `tsc --noEmit` clean. |
| 2026-08-02 | — | **Web player served the wrong GOP during playback — the decode-ahead fanned out once per rendered frame.** Reported as "the first GOP works, then the second plays in a loop". `_ensurePrefetchPipeline` ended with an unconditional `_decodeNextBlockInBackground()`, and `watch.ts::showFrame` calls `refreshPrefetch()` on **every rendered frame** (the 2026-07-30 GOP-boundary hiccup fix). The decode worker is a single `onmessage` handler with a synchronous `decode_frame_block`, so at the default 500-frame GOP one GOP of playback posted ~500 whole-GOP decode jobs for the *same* block into a queue draining a few per second — each allocating `K × W × H × 4` (128 MB at 320×200, 614 MB at 640×480). The worker fell permanently behind and stale results kept installing themselves as `_nextQueue` labelled with the *current* `_cumulativeFrameCount`, so the swap path served already-played pixels as the upcoming GOP. Reproduced deterministically in a unit test driving `decodeFrameStreaming` frame-by-frame across 5 GOPs: the committed code played blocks **0, 1, 3, 5, 7** (GOP 2 skipped, 52 decodes for 40 frames); fixed code plays 0–4 in order. Same root cause made seeks appear frozen — `resetStreamingState`'s `resetState` message queued *behind* the backlog. Fix: `_maybeStartBackgroundDecode` allows one in-flight decode per block (block index + monotonic token, so a straggler settling after a seek cannot free its successor's slot), skips entirely when `_nextQueue` already holds the block, and the `_decodeNextBlockInBackground` fence is now re-checked after *each* await plus in the `catch` (an unfenced failure path was wiping the successor's prefetch pointer). Fetches were already deduped against `_prefetchQueue`/`_gopBuffer`; only the decode side was not. **partially addressed:** `pushBlockFrames` and the background install now hold `subarray` views into the decoded block instead of copying every frame out (peak was transiently *three* GOPs, not two), and a new `DECODED_LOOKAHEAD_MAX_BYTES` (192 MB) refuses the decode-ahead queue for GOPs too large to double-buffer, capping decoded residency at 2 × 192 MB — 640×480 at K=500 wanted 1.2 GB. New `decodedQueueBytes` / `backgroundDecodesLaunched` / `backgroundDecodesSkipped` getters surface all three in the details overlay; the launch counter tracking the *frame* count is the signature of this bug class. 278 shared + 159 player vitest passing. |
| 2026-07-31 | — | **Web player streaming & cache utilization audit — byte cache was never used during playback.** The player has two caches — the in-flight prefetch queue and the bounded raw-byte `_gopBuffer` — and in steady state the prefetch queue served everything while `_gopBuffer` stayed empty, so everything wired to `_gopBuffer` read zero exactly when playback was healthy. `bandwidthEstimate` read ~0 (`_recordFetch` lived only in `_getBlockBytes`, but playback consumes blocks via `_decodeNextBlockInBackground` → `_swapInNextQueue`, and the queue entry was then dropped by the prune filter); `gopCacheSize`/`gopCacheBytes`/`cachedBlockRanges` reported an empty cache, blanking the cached-scrubber bars and the perf plot's cache area. `_gopBuffer` also could not serve the seek-back its 20-entry size was chosen for — entries were deleted on read *and* the buffer was cleared on any backward seek. Now: bytes are recorded and retained where the request is created (accounting independent of the consuming path); `_gopBuffer` is a keep-on-read LRU bounded by **bytes** (24 MB, vs an entry count that meant ~1 MB/block at GOP 500 but ~140 KB at `--kfN` 64) and survives seeks, since compressed GOP bytes are position-independent. Two correctness fixes retention forced: `_decodeBlock` was *transferring* `blockBytes.buffer` to the worker (detaching it — retaining that array would have cached a zero-length buffer, which is why the cache was consume-on-read), so the worker now gets a copy; and because blocks now persist the prefetch fill loop's skip-resident branch left `_prefetchBlockIndex` stale, which `_decodeNextBlockInBackground` never validated — it would decode an already-played block and label its frames as the upcoming GOP, serving wrong pixels (pointer now advances for resident blocks, plus a fence refusing any block but `_currentBlockIndex + 1`; both regressions verified to fail against the unfixed code). Deploy side: media had `proxy_cache off` and no Cache-Control while static assets got `expires 1y`, so every re-fetched range hit the origin — `.zmbc` now `immutable`, `manifest.json` `no-cache`, rest 300s, via `map $uri` rather than `if { add_header }` (an `add_header` inside `if` starts a fresh header set and would silently drop the CORS headers range playback needs); mirrored in `public/_headers`. Also fixed both Containerfiles' `envsubst` allowlists, which omitted `${OBJECT_KEY_PREFIX}` (and staging listed `${S3_BUCKET}` while its template uses `${MEDIA_BUCKET}`) — either would have emitted a literal `${VAR}` into the generated config. Corrected the module doc claiming all chunks batch to ≥256 KB (only the cold-start/seek-miss path batches; benign at default GOP sizes, not for `--kfN`). 253 vitest passing; both nginx configs pass `nginx -t` and the map was checked against a live nginx. **Deferred: ** (two whole GOPs of RGBA held in memory), **** (empty prod `OBJECT_KEY_PREFIX`). |
| 2026-07-31 | | **Generic platform audit — shipped.** See `[current]:` entry in knowledge.md. |
| 2026-07-31 | | **Per-GOP PAL8 auto-detection — shipped.** Encoder counts unique colours per GOP; re-encodes ≤256-colour GOPs as PAL8 with a luma-sorted palette. Adds `FLAG_PER_GOP_PIXEL_FORMAT` (bit 5), `gop_pixel_format: Option<u8>` on `GopBlock`, header flags back-patch in `footer_tracker.rs`. Gated behind `--no-per-gop-pal8-detect` (default on). |
| 2026-07-31 | | **Write metadata into the .zmbc META chunk — shipped.** CLI `pack --meta KEY=VALUE` writes a META chunk after the header. WASM encoder: `metadata_json` param on `encode_avi` / `encode_avi_with_progress`. WASM decoder: `parse_metadata_json` exported for upload portal prefill. Farm: `_stamp_zmbc_meta_chunk()` stamps Pouët const fields via `tags set` after encode (non-blocking, `asyncio.to_thread`). |
| 2026-07-31 | /| **API consolidated onto one Cloudflare Worker (`workers-rs`); thumbnail sheets encode as WebP lossy q75, falling back to indexed PNG8 when smaller** — supersedes the two-API split recorded below, same day. The split assumed thumbnailing could not fit a Worker; benchmarked over 17 captures (13 sheets / 468 keyframe cells production-shaped, 70 sheets / 3,968 cells deep-sampled) and disproved. Chosen strategy is **0.42× / 0.39× the size of WebP-lossless-everywhere at 53-81 ms/sheet**; PNG8 wins 7/13 and 46/70 sheets, so it is the common case rather than an edge case. Quality was verified by eye on rendered samples across all three pixel formats: no visible difference between q75 and q90 at half the bytes. AVIF was rejected despite better truecolour compression (Xrgb8888 0.45×, Rgb565 0.31× vs lossless) because it costs ~1 s/sheet and lossy WebP q75 beats it on both axes (0.58× size, ~10× faster); AVIF quality is also free of charge on speed (q40 and q85 both ~0.97 s), so it cannot be tuned into range. Lossy on palettised content is counterproductive — VP8's YUV420 chroma subsampling floors the error regardless of quality (mean Δ 5.66 at q50 → 4.14 at q90 on `1337-m1`) and is bigger than lossless there — which the PNG8 branch covers. `gamut-webp` supplies both modes in one pure-Rust wasm32 crate at 0.04 MB gzip, vs `ravif` 0.26 MB. 64-cell sharding stays, justified by the 245 MB grid buffer at 500 MB uploads rather than the encoder. Pre-ship gate: `gamut-webp` is v0.3.0 — samples decoded clean under libwebp, but a full conformance + browser-decode run is required. |
| 2026-07-31 | /| **Data layer: Upstash Redis → Cloudflare D1 (planning change, nothing was implemented)** — the planned catalog + social store moves to serverless SQLite, consolidating the stack on Cloudflare alongside Pages and R2. Key consequence: **D1 has no browser-safe credential**, so the item 5 design that embedded a read-only Redis token in the SPA is gone — a Cloudflare Worker with a D1 binding becomes the sole database client and the only data API, while Cloud Run keeps presign and the decode-heavy validation. Catalog freshness switches from pub/sub + regeneration to **write-through**: the server-side check inserts the row transactionally on a valid verdict, so the catalog is never stale, is idempotent on `object_key`, and has no rewrite race. Redis' free TTL is replaced by explicit expiry columns on `watching`/`rate_limits` plus a housekeeping cron (correctness lives in the `WHERE` clause). Trending stops being a maintained sorted set and becomes a join. Static `manifest.json` remains fully supported for forks that run no Worker. |
| 2026-07-31 | | **Static-host deployment — configurable media base URL** — the SPA reached media only through same-origin paths that nginx `proxy_pass`ed, hard-wiring a reverse proxy into every deployment. New `frontend/zmbc-web-player/src/media-base.ts` resolves media against `ZMBC_MEDIA_BASE_URL` (runtime `window.*` first, build-time `define` fallback); empty = same-origin, so the proxy topology is byte-for-byte unchanged. `loadManifest()`, the upload portal and the studio go through it. Added `.github/workflows/deploy-web-player.yml` (opt-in on `PAGES_PROJECT`, fails when the media base is empty — otherwise the bundled `public/manifest.json` placeholder silently shadows the real catalog) and `public/_headers` mirroring the nginx security headers. Fixed two latent bugs: Vite's `define` was keyed on `window.ZMBC_*`, folding every read to the build-time literal and making the documented runtime-injection path (and the studio E2E's upload-URL stub) a no-op; and the documented CORS `ExposeHeaders` list omitted `Content-Length`/`Accept-Ranges`, which breaks cross-origin seeking with no console error. 21 unit tests added; docs updated across `DOWNSTREAM.md` §2.2/§4.2/§4.5/§5.3 and `ARCHITECTURE.md` §4. |
| 2026-07-31 | — | **Web encoder progress — probe-phase reporting + floor clamp** — WASM encoder's `encode_avi_with_progress` fired progress only per-GOP, but the pre-GOP content-zoom probe decodes ~5/6 of the stream, freezing the bar ~194 s on `the-wild-bunch.avi` (17,367 frames) with the dev build. `encoder.rs` now reports throttled probe-phase progress (initial tick at 1%, probe ticks mapped into [0.02, 0.42), park at 42%, GOP phase [0.42, 1.0)); `encode.ts` + `upload.ts` floor early ticks at `Math.max(5, …)`. Regression fences: `encode.test.ts` unit test (320-frame synthetic AVI — first tick 0.01, monotonic, >2×GOPs ticks, ends 1.0) + `upload-transcode-progress.spec.ts` E2E (real `#/upload` flow — first displayed tick in [5,10], monotonic, ends 100%, 320 frames). First tick 194 s → 0.3 s (dev) / 816 ms (release); release full encode 360.5 s, no externref bug in this Chrome environment. |
| 2026-07-30 | — | **Performance plot + cached scrubber + accurate bandwidth tracking** — Decoder-side sliding-window bandwidth estimator (`_recordFetch`, `BANDWIDTH_WINDOW_MS=2000`) replaces heuristic GOP-cache-delta estimation. Cache introspection getters (`gopCacheSize`, `gopCacheBytes`, `prefetchQueueLength`, `cachedBlockRanges`) on the Decoder. Performance plot canvas in details overlay showing cache/bandwidth/decode-time curves. Cached scrubber overlay shows accent-colored GOP cache bars on the timeline. GOP boundary hiccup fix: `refreshPrefetch()` called after each frame decode. 18 new unit tests for cache/bandwidth getters. Test fixes: `makeData()` defaults for new fields, stricter audio-FLAC assertion. |
| 2026-07-30 | §C.5 | Colour highlight selector — accent colour picker with 5 presets (gold, cyan, magenta, green, rainbow auto-cycle), `colour.ts` shared module exported from `zmbc-web-player-shared`, fixed-position swatch UI in page header, `prefers-reduced-motion`/`prefers-contrast` respect for rainbow animation. Shipped across frontend. |
| 2026-07-30 | — | S3 object key prefix rename: `zmbc-tv` → `lowres-stream` sweep across farm (`app.py`, `avi-to-zmbc.sh`, `specs.md`), deploy (`up.sh`, `nginx.conf`, `compose.yaml`), presign (`app.py`), docs (`DOWNSTREAM.md`, `ROADMAP.md` §C.4), and frontend (`vite.config.ts`, `upload.ts`). Consistent naming across all services. |
| 2026-07-30 | Presign | S3 presigned POST relay service — `backend/zmbc-s3-presign/` lightweight FastAPI endpoint using boto3 `put_object` with SigV4. Returns `{ url, fields, bucket, objectKey }` compatible with upload portal's presigned-POST contract, then relays the file to S3. Integrated into `up.sh` as a managed service on port 8001. Full E2E verified: health check, credential exchange, relay upload, file accessible at CDN URL. `cargo test --workspace` passes. |
| 2026-07-29 | — | Cargo.toml dependency path fix (`../../`→`../`) for `zmbc-encoder-wasm`; WASM encoder rebuilt (dev+release); E2E verification: `test_demo.avi` (320×240, 10 frames) and `minimal.avi` (4×1, pal8) encoded & play back in browser; vitest 131/131, cargo test ~380/380, clippy clean. |
| 2026-07-29 | §C.1 | Structured logging — `log` + `env_logger`/`wasm-logger` facade across 6 Rust crates (~120 `eprintln!` → `log::*!`); `RUST_LOG`-based filtering; WASM logger init; help/usage text and test diagnostics kept as `eprintln!`. |
| 2026-07-29 | Farm | Replaced local Pouët SQLite DB (PouetDB class) with direct HTTP API calls to api.pouet.net. Removed 120+ lines of SQLite code. |
| 2026-07-29 | §C.3 | Browse card thumbnail hover animation — 8-frame cycling at 150ms, mouseenter/mouseleave, full-file load() instead of loadStreaming() to avoid noisy range-request warning. |
| 2026-07-29 | — | IndexedDB storage removed — media lives in S3 only. Deleted storage.ts + 5 test files, removed save-to-collection from encode.ts, simplified upload.ts and browse.ts. |
| 2026-07-28 | §9.4 | Naming audit — ZmbzHeader/ZmbzIndex → ZmbcHeader/ZmbcIndex; ZMBV_KEEP_TMP → ZMBC_KEEP_TMP; zmbv_* prefixes → zmbc_*; doc sweep. |
| 2026-07-28 | §C.3 | AVIF for thumbnails/screenshots — browser canvas, desktop player, Rust reports, farm. All shipped. |
| 2026-07-28 | | Studio upload + AVI→ZMBC transcode-on-upload & browse AVI drop zone (formerly ). |
| 2026-07-27 | | Desktop player CRT shaders — ghosting/burn-in, 9 GLSL programs, keyboard shortcuts (C/X/Z/V/F1). |
| 2026-07-27 | Studio | `#/studio` route — metadata editing form, Pouët search, thumbnail selector, `.meta.json` save. |
| 2026-07-27 | Farm | Stripped metadata editing UI from farm (moved to studio). Farm now encode-pipeline only. |
| 2026-07-27 | Arch | Four-service model documented: farm, web-player, studio, media. |
| 2026-07-26 | | Concat frame-count drift fix — `-vsync 0` + unconditional input-boundary GOP flush. |
| 2026-07-25 | | Fourcc-chunked container — RIFF-inspired chunk wrapper, 36B header, ~4,370 ins/64 files. |
| 2026-07-23 | Farm | Pouët API metadata integration into farm pipeline (META-1 worker, confirmation gate). |
| 2026-07-22 | | Streaming GOP pipeline for web encoder — peak WASM heap 2.0GB→295MB (720×400, 30s). |
| 2026-07-22 | Repo | Reorg: renamed `zmbc-server`→`zmbc-decoder-wasm`, merged simple player, moved encoder. |
| 2026-07-22 | Farm | Test run verified — 18 AVIs detected, 2 MKV completed, 0 failures. |
| 2026-07-22 | CI | `cargo-audit` prek hook added (pre-push dependency vulnerability scan). |
| 2026-07-20 | F1 | Debug dashboard: GOP cache hit rate, decoder scratch, audio buffer fill, `bpp_bytes` helper. |
| 2026-07-19 | §6.32 | `--loose-concat`/`--multi-res` + per-GOP dimension plumbing (commit `4134ed2`). |
| 2026-07-19 | §6.32 | Multi-file `--concat` shipped + `zmbc-concat.sh` helper. |
| — | | Phase 1 + 2a: zlib deprecation warning + `--mode zlib|zstd` flag redesign. Phase 2b deferred. |
| 2026-07-19 | | Opus `verify` subcommand codec-aware fix (commit `f5307cba`). |
| 2026-07-19 | | Concat 2-frame drift audit closed (root cause: ffmpeg `-vsync` CFR). Fix deferred to . |
| 2026-07-19 | -11 | GLM.md audit promoted to ROADMAP entries (copy_motion_block, decoder allocs, server fetch, memory doc). |
| 2026-07-18 | | Streaming GOP video decoder — `GopStreamDecoder`, 18 regression fences. |
| 2026-07-18 | | Audit-followup closure — 6 commits (SKIP fence, multi-GOP parity, 22-fixture e2e sweep, error pins). |
| 2026-07-17 | §6.31 | Memory estimation — `estimate_peak_memory()` with 8-component breakdown, wired into `--report`. |
| 2026-07-17 | §6.33 | Streaming decode audit — `memory-budget-assert` feature flag. |
| 2026-07-17 | §6.34 | Per-GOP dimensions shipped — 28-byte lead-in with `gop_width`/`gop_height`/`gop_par`. |
| 2026-07-17 | §6.35 | Per-GOP framerate/audio — 15-byte `GopTimeAudio` block. |
| 2026-07-17 | §6.21 | CONTRIBUTING.md + CODE_OF_CONDUCT.md reviewed and gaps filled. |
| 2026-07-17 | §6.22 | CHANGELOG.md + VERSIONING.md confirmed done. |
| 2026-07-17 | §6.36 | QOI experiment removed (bad fit for the codec). |
| 2026-07-17 | Docs | `docs/DEPS.md` created (18 Rust deps, ffmpeg, NPM, CI tools). |
| 2026-07-17 | Tests | Concat e2e tests fixed (3 `--from-video` arg-order failures); clippy lint-clean (5 fixes). |
| 2026-07-16 | Format | Header reorder: `AudioBitsPerSample` moved to `0x0E`, grouping audio fields contiguously. |
| 2026-07-14 | §4.2 | Audio/video coverage landed (PCM bit-exact per frame, RGB888 24-bit, VFR fixtures, fixture guard). |
| — | §6.11 | Web-player dedup — `AudioPlayer`, `escapeHtml`, `gopAudioOffset` extracted to shared lib. |
| — | §6.15 | Inner-ZMBV SKIP bit — `INNER_FLAG_SKIP_FRAME = 0x08`, 1-byte skip-frame deltas. |
| — | §6.18 | `detect_zoom` audit closure — 7 named test cases pinning exact-match-first ordering. |
| — | §6.20-29 | License files, `.gitattributes`, SECURITY.md, cargo-audit/deny CI, crate splits, MSRV policy. |
| — | §6.37 | Benchmark archive + historical trend — `--archive` flag, per-run reports, trend.md. |
| — | O.9b | GOP-block consolidation: one `GopBlock` per GOP, continuous FLAC per GOP. |
| — | T.8/T.7 | Display Aspect Ratio (PAR 4:3) byte + auto-rescale for zoomed DOS captures. |
| — | — | Default GOP size changed to 255 frames (was `round(10 × fps)`). |
| — | — | `--zlib-level` plumbing, dead-encoder fix, batch-script parallelism, `--kf50` variants, Opus audio. |
| — | `7e7a41a` | Historic-comment cleanup: `pre-O.9b` → `per-frame`, clippy silence. |
| — | `a321b94` | Docs & Workspace consolidation: dropped `web/`, deleted `TASKS.md`, introduced `knowledge.md`. |

---

## §A — Active in-repo work

**Status:** 5 active open (, , , ,
) + 1 deferred
post-1.0. shipped 2026-07-31; closed
2026-07-31 (commit `4805dbd`); shipped 2026-08-04; shipped
2026-08-06; shipped 2026-08-09; shipped 2026-08-11;
shipped 2026-08-15; shipped 2026-09-16.
**Infra split (2026-08-01):** , , , , ,
, , , , , moved to
the private infra repo (lowres-platform) —
see stubs below. –`[x]` closed entries were stripped from
this tier body on 2026-07-25; their closure narratives remain in the
`[current]:` audit-trail entries above as canonical archaeology
record. Pick up any time.

### Desktop player: ffmpeg-backed general player (NOT FOR NOW)

**Status:** [ ] open — Priority: Medium

**Target milestone:** `0.4.0` (see [`VERSIONING.md`](../VERSIONING.md) §4).

**Two-phase plan:**

1. **Rename current `zmbc-player/` → `zmbc-player-minimal/`** — the
existing egui/eframe desktop player that decodes only `.zmbc` files via
`zmbc-core`. Serves as a reference implementation. Workspace `Cargo.toml`
and CI scripts need updating to reflect the rename.

2. **Create a new `crates/zmbc-player/` that also uses ffmpeg as a decoding
backend** to support playing any video format — MP4, MKV, AVI, MOV, etc.

**Two architectural approaches:**
- **Pipe-based** (`ffmpeg` subprocess): Mirrors how `zmbc-encoder` already
  works. Latency is higher per-frame but adequate for VOD playback. Seeking
  restarts the ffmpeg process at a new `-ss` position.
- **Library-based** (Rust bindings to `libav*`): Use `ffmpeg-next`. Frame-
  accurate seeking, direct buffer access. Increases build complexity.

Reuses the existing `PlayerApp` UI shell, cpal pipeline, and `ui.rs`
helpers from the current minimal player. New: `ffmpeg_decoder.rs` module +
format-agnostic clock/sync layer.

**Scope note:** ~50-100 person-hours for pipe-based first cut, more for
libav*.

**Gating:** §C.1 (structured logging) becomes more relevant here — ffmpeg
diagnostics should go through a logging facade.

### Deprecate zlib — zstd is better in every way

**Status:** Phase 1 done / Phase 2a done / Phase 2b deferred.

The `-m 0|1` / `--mode 0|1` numeric flag was replaced with `--mode zlib|zstd`
(opt-in zlib; default is `zstd` when no flag is given). Phase 1 (the warn-
only step) shipped originally with a stderr notice on `--mode 0` /
`--zlib-level`; after the `--mode` flag redesign, `warn_zlib_opts()`
now fires when `--mode zlib` or `--zlib-level` is passed explicitly. The
deprecation warning for `--mode zlib` remains active. `docs/DEPS.md` notes
that `flate2` is encoder-deprecated but decoder-side permanent for legacy
archives.

Zlib (`CompressionType::Zlib`, backed by `flate2`) is strictly inferior
to Zstd (`CompressionType::Zstd`):

| Metric | Zlib | Zstd |
|---|---|---|
| Compression ratio | Baseline | ~20-40% smaller at default level 19 |
| Wasm support | No (`flate2` native only) | Yes (`zstd` has `wasm` feature) |
| Rust ecosystem | Stable | Active, maintained by Facebook |
Zstd is the default compression. Use `--mode zlib` to opt into zlib for
compatibility with tools.

**Why keep zlib in the decoder:** Archives encoded with zlib already exist
in the wild (the `avi-zmbc/` test fixtures). The decoder MUST keep
`CompressionType::Zlib` for the foreseeable future. Deprecation is
encoder-only; decoder side stays forever.

**Phase 1 -- Warn (done):** Emit deprecation warning on stderr when
`--mode zlib` or `--zlib-level` is passed. Update `zmbc-encoder --help`,
benchmark scripts to zstd-only. Update `docs/DEPS.md`.

**Phase 2a -- Redesign `--mode` flag (done):** Replaced `-m 0|1` / `--mode
0|1` with `--mode zlib|zstd` (default `zstd`). Updated all shell scripts,
tests, and docs.

**Phase 2b -- Remove zlib encode path (future, post-1.0):** Remove
`CompressionType::Zlib` from `ZmbzEncoder::new()`. Remove `--mode zlib`,
`--zlib-level` CLI flags. Remove the encoder's zlib write path.
Decoder side stays for files.

### Studio upload portal + S3 CDN — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### SceneID authentication — pouët.net SSO for studio + upload — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Catalog update after upload — Cloudflare D1 write-through — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### D1-powered social & analytics features — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Upload security — presigned URL hardening + JWT gate — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Per-GOP pixel format — auto-detect PAL8 when colors ≤ 256, or encode & pick smaller

**Status:** [x] closed — Priority: Medium — Format changes + encoder auto-detection shipped 2026-07-31 (commit `9405f10`). See Recently Landed.

**Re-encode path (2026-08-05):** `zmbc-encoder encode --from-zmbc` now
honors per-GOP pixel formats + dimensions and decodes Opus audio (raw §6.35
packets + legacy per-GOP Ogg fallback), so files re-encode correctly
and `.zmbc → .zmbc` re-compression works for Opus/PAL8 sources (used by
lowres-platform's catalog-sync). See CHANGELOG.

When encoding a GOP, automatically choose the optimal pixel format per GOP
based on color complexity. Two approaches, implementable independently:

**Format change (done):** `FLAG_PER_GOP_PIXEL_FORMAT` (bit 5, 0x20) added
with `HeaderFlags::has_per_gop_pixel_format()` / `with_per_gop_pixel_format()`.
GOP lead-in carries optional 1-byte `gop_pixel_format` after `gop_par` gated
by the flag. `GopBlock::gop_pixel_format: Option<u8>`. `read_gop_block` /
`read_container_block` threaded with `expect_per_gop_pixel_format`. All
callers updated. `gop_stats()` handles the byte correctly.

**Approach A — threshold-based (simpler, not yet implemented):**
Count unique colors in each GOP's frame data. If ≤ 256, encode the GOP as
PAL8 (8-bit paletted, 1 Bpp + 768-byte palette). Otherwise use the original
RGB format (RGB555/RGB565/RGB888/XRGB8888).

**Approach B — encode-and-compare (more thorough):**
Encode the GOP in both the original pixel format AND PAL8, then pick
whichever produces a smaller compressed payload.

**Implementation sketch:**

1. **Format:** add `gop_pixel_format` byte (gated by `HeaderFlags` bit 5)
   to the GOP lead-in, after `gop_par` at offset `0x1C`. New lead-in size:
   28 bytes without, 29 bytes with.
2. **Encoder (`streaming.rs`):**
   - After assembling a GOP's decoded frames in RGBA, count unique colors
     via a `FxHashSet<u32>` or similar.
   - If ≤ 256: quantize to PAL8 (`quantize_rgba_to_pal8`), sort palette
     by luma, encode keyframe + deltas in PAL8 via `ZmbzEncoder`.
   - If > 256: encode in the original pixel format as today.
   - (Approach B) Try both, compare compressed sizes, pick winner.
3. **Decoder (`decode.rs` / `gop_block.rs`):**
   - Read `gop_pixel_format` from lead-in when HeaderFlags bit 5 is set.
   - Size the decoder and palette (if PAL8) per GOP's format.
4. **Header factory:** ensure header `pixel_format` is set to the greedy
   maximum (e.g., if any GOP uses XRGB8888, header says XRGB8888) or to
   a sentinel that means "per-GOP format is in effect."

**Caveats:**
- PAL8 quantization is lossy for sources with > 256 colors (must never be
  used for those). Approach A is safe (threshold gate). Approach B is also
  safe (compares, won't pick PAL8 if quantized output is garbage).
- Color counting at 60 fps is CPU work. For Approach A, short-circuit:
  count until we exceed 256 and bail out early.
- The ffmpeg `palettegen`/`paletteuse` pipeline is currently used for
  PAL8 source files. This feature would need to invoke it for RGB sources
  too — or use an in-process quantizer to avoid the ffmpeg round-trip.

**Related prior art:**
- §6.34: Per-GOP dimensions (`gop_width`/`gop_height`/`gop_par`) —
  precedent for per-GOP metadata in the lead-in.
- §6.35: Per-GOP framerate/audio — precedent for optional lead-in blocks
  gated by `HeaderFlags` bits.
- PAL8 palette luma-sort (already in `zmbc-core/src/encode.rs`).

**Gating:** None — purely in-repo encoder work.

**Scope note:** ~8-12 person-hours for Approach A (threshold), +4-8h for
Approach B (encode-and-compare). Plus format spec update, tests, and
documentation.

### Generic platform audit — decouple repo from lowres.stream

**Status:** [x] closed — Priority: Medium — Items 1-4 ✅, Item 5 ✅. Completed 2026-07-31.

This repo should be a **generic ZMBC video platform** — a reusable toolkit
that any project can fork or vendor to build their own `.zmbc` streaming
site. `lowres.stream` is one downstream deployment, not the identity of the
repo.

**Progress:**

1. **Doc audit — remove `lowres.stream`-specific framing from platform docs.** ✅ **Done**

   1a. Root `README.md` — rewritten as generic platform intro (`b298e7e`).
   1b. `docs/ARCHITECTURE.md` — ecosystem diagram reframed as example (`9c72c02`).
   1c. `docs/ROADMAP.md` — title changed to "Roadmap — ZMBC Video Platform" (`f11e77e`).
   1d. `docs/KANBAN.md` — same title treatment (`acb3c28`).
   1e. `knowledge.md` — intro rewritten as generic platform (`b298e7e`).

2. **Configurability audit — identify hardcoded `lowres.stream` references
   in source code.** ✅ **Done.**
   - Searched all `.ts`, `.rs`, `.py`, `.sh`, `.html`, `.yaml` files for
     hardcoded `lowres.stream` strings.
   - Cleaned up hardcoded source references.

3. **Env-var reference doc.** ✅ **Done (`docs/DOWNSTREAM.md` §2).**

4. **Downstream onboarding guide.** ✅ **Done (`docs/DOWNSTREAM.md`).**

5. **Code structure audit — isolate deployment-specific code.** ✅ **Done.**
   - Repo reorg committed.
   - `OBJECT_KEY_PREFIX` env var now gates the S3 key prefix in nginx
     (prod + staging), Vite dev proxy, and compose files — fully
     configurable per deployment with `lowres-stream/` as the default.

**Non-goals (what this item is NOT):**

- This is NOT a refactor of the Rust codec or container format — those
  are already generic.
- This is NOT about removing `lowres.stream` references entirely — the
  example deployment docs for `lowres.stream` should remain, but clearly
  labeled as an example.
- This is NOT about building a plugin system or package registry — just
  documentation and configuration hygiene.

**Gating:** None — fully in-repo work.

**Scope note:** ~12-16 person-hours total.

### Multi-AVI drop in upload portal — encode multiple .avi files into one .zmbc

**Status:** [ ] open — Priority: Medium

The upload portal (`#/upload`) currently accepts only a single AVI file at a
time. Dropping multiple `.avi` files should be allowed, and they should be
concatenated into a single `.zmbc` output (one file per dropped AVI → one
multi-GOP `.zmbc`).

**Motivation:** Demoscene captures often span multiple AVI files (e.g.,
separate captures for each part of a demo competition entry at a party). The
user should be able to drop them all at once, transcode them as a group, and
get one `.zmbc` file back.

**Design:**

1. **Drop zone — accept multiple files:**
   - `handleFile()` currently takes `files?.[0]` — change to iterate over
     all dropped files
   - Filter to only `.avi` (ZMBV) files; show a warning if any non-AVI files
     are in the batch
   - Display a file list widget showing each file's name, size, and probe
     summary (resolution, frame count, duration)
   - Allow reordering the file list (drag-to-reorder within the list widget)
     so the user controls the concat order

2. **Multi-AVI transcode flow:**
   - The encode worker (`encode-worker.ts`) currently accepts a single
     `aviBytes` — it needs a new code path for multi-AVI input
   - Option A (simpler): Transcode each AVI independently in sequence,
     concatenating the resulting `.zmbc` byte streams on the JS side.
     The WASM encoder's `encode_avi()` is called N times; the JS side
     concatenates the GOP blocks and rebuilds the header/ZIDX index.
   - Option B (cleaner): Add a new WASM encoder entry point
     `encode_avis(aviBytesArray, ...)` that handles multi-input internally.
     Shares the same streaming GOP pipeline, flushing a GOP at each input
     boundary. Produces a properly-constructed single `.zmbc` output.
   - Option A is simpler to implement but fragile (header rebuild on JS
     side). Option B is more robust and mirrors how the CLI encoder's
     `encode --from-video a b …` already works.

3. **Progress tracking:**
   - Show per-file progress ("Transcoding file 2/4…") plus overall progress
   - Each file's GOPs contribute proportionally to the overall progress bar
   - Display aggregate stats (total frames, total duration, combined size)

4. **UI:**
   - Drop zone text updated: "Drop .zmbc or .avi files here" (plural)
   - Multi-file list widget below the drop zone, shown when >1 AVI is
     dropped
   - Per-file remove button (×) to exclude individual files from the batch
   - "Transcode all" button replaces the single-file "Transcode" button
   - Settings (compression mode, zstd level, GOP size) apply to all files

5. **Edge cases:**
   - Mixed resolutions: use the CLI encoder's `--loose-concat` logic —
     coerce all inputs to the first file's resolution via nearest-neighbour
     scaling. Or use `--multi-res` per-GOP dimensions if the user wants to
     preserve native resolutions.
   - Mixed framerates: coerce to the first file's framerate (like the CLI
     encoder's per-input `-r num/den` coercion).
   - Mixed audio: resample to the first file's sample rate. Files without
     audio get silent PCM padding for their frame slots.
   - Large batches: the WASM encoder's streaming pipeline already
     handles memory well (one GOP at a time). Multi-file does not increase
     peak memory — each file is decoded+encoded sequentially.

**Related prior art:**
- CLI encoder multi-input concat: `encode --from-video a b …` + `--loose-concat`
  / `--multi-res` (§6.32, commit `4134ed2`)
- WASM encoder streaming GOP pipeline — the per-GOP memory model
  naturally supports multi-input
- `zmbc-concat.sh` script — CLI-side multi-file concat helper

**Gating:** None — purely frontend + WASM encoder work. The CLI concat
infrastructure is already shipped.

**Scope note:** ~8-12 person-hours for Option A (JS-side concat), ~16-24h
for Option B (new WASM multi-input API). Plus UI work for the file list
widget (~4-6h) and tests (~4-6h).

### Write metadata into the .zmbc META chunk — file-level traceability, read-on-upload

**Status:** [x] closed — Priority: Medium — Shipped 2026-07-31 (commit `9405f10`). See Recently Landed.

Write constant (immutable) metadata into the `.zmbc` file's own `"META"`
chunk at transcode/import time so each video file carries its provenance
with it — and, on upload, read that metadata back out of the file first to
prefill the portal/studio forms.

**Motivation:** Today the `.meta.json` sidecar is the only home for
descriptive metadata (title, group, platform, release info, …). The
sidecar can be lost, renamed, or divorced from the file it describes, and
a `.zmbc` file shared directly (downloaded, emailed, re-hosted) carries no
traceability. The container already has a `"META"` fourcc chunk
(, null-separated `name=value` pairs, updateable without
invalidating payload CRCs) and a CLI `tags set` subcommand — but neither
the WASM encoder nor the web upload flow writes or reads it.

**Design:**

1. **Write META chunk at transcode/import time (all three paths):**
   - **CLI encoder (`encode`):** accept `--meta key=value` flags (repeatable)
     or a `--meta-json file.json`; emit the `"META"` chunk after the
     `ZMBC` header chunk, before the first `GOP\0` chunk (same position the
     `tags set` subcommand already uses).
   - **WASM encoder (`encode_avi` / `encode_avis`):** add an optional
     `metadata` argument to the JS API; when present, `encoder.rs` embeds
     the META chunk in the output buffer (mirror the CLI's
     `write_metadata` + `write_chunk` flow).
   - **Farm pipeline:** after Pouët metadata is confirmed (META-1 worker),
     stamp the produced `.zmbc` with the confirmed const fields before
     writing to the output directory — reuse the `tags set` code path.

2. **Const fields only** — embed exactly the immutable provenance fields
   the user has identified, nothing volatile:
   - `title`, `author` / `group`, `category`/`type`, `platform`,
     `release_date`, `release_party`, `compo`, `rank`/`popularity`,
     `pouet_id`, `tags`, `capture_date`
   - `rank`/`popularity` are **quasi-const**: immutable by hand, but
     refreshed on a slow scheduled cadence by the monthly job —
     the META chunk is re-writable without invalidating payload CRCs,
     so a monthly in-place update is safe and doesn't violate the
     const-fields rule.
   - Add new well-known `TAG_*` constants for these keys in
     `zmbc-core/src/metadata.rs` (currently only `title`, `author`,
     `capture_date`, `description`, `tags`, `thumbnail_frame` exist) so
     the CLI `tags` subcommand and the web forms share one vocabulary
     instead of ad-hoc strings.
   - **Never** embed runtime state: view counts, greets, watchers,
     progress, upload timestamps, storage keys. Those stay in the D1
     data layer or the manifest catalog, where they belong.

3. **Read on upload — metadata first:**
   - `upload.ts`: when a `.zmbc` file is dropped, parse its `"META"` chunk
     first (the WASM decoder already has `parse_metadata_json()` in
     `zmbc-decoder-wasm/src/decoder.rs` — expose it via the JS surface)
     and prefill the portal metadata form from the file's own tags before
     falling back to the filename-derived title (`prefillMetaTitle`).
   - After AVI→ZMBC transcode in the browser, write the (const) fields the
     user has already filled in the portal into the produced file's META
     chunk, so the downloaded result is self-describing.

4. **Studio / player display (optional follow-on):**
   - `studio.ts` could read the META chunk as a fallback source when no
     `.meta.json` sidecar exists.
   - `simple-player` / watch page could show the file's own title/group in
     the info overlay.

**Related prior art:**
- `"META"` chunk format: `docs/FORMAT.md` (fourcc-chunked
  container), `crates/zmbc-core/src/metadata.rs` (`Metadata`,
  `write_metadata`/`read_metadata`, well-known `TAG_*` constants)
- CLI `tags show` / `tags set` subcommand: `crates/zmbc-encoder/src/tags.rs`,
  `docs/CLI.md`
- WASM decoder metadata read: `parse_metadata_json()` in
  `zmbc-decoder-wasm/src/decoder.rs` (currently `pub(crate)`, needs JS
  export)
- Upload portal metadata editing + `.meta.json` sidecar: , 
- §C.2 (Metadata UX tags) also touches title/author/capture-date tag
  handling — extends that vocabulary into the file's META chunk

**Gating:** None — purely in-repo encoder + frontend work. The container
format, CLI tooling, and WASM decoder read path already exist.

**Scope note:** ~6-10 person-hours for encoder-side META write (CLI +
WASM), ~4-6h for farm stamping, ~4-6h for upload read-prefill + tests.

### Scheduled Pouët popularity refresh — monthly job to update stored ratings — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### GOP slider thumbnails — one AVIF grid per file for easy thumbnail picking

**Status:** [x] closed (2026-08-04) — Priority: Medium

After import/transcoding, generate **one slider thumbnail per GOP** and
compose them into a **single AVIF grid image** (contact sheet / sprite
sheet) stored alongside the `.zmbc`. The studio's thumbnail picker and
the watch page then slide over the grid instantly instead of decoding
frames on demand, making "pick the main thumbnail" fast and visual.

**Motivation:** The studio thumbnail selector (`studio.ts`) currently
shows a single live preview driven by a frame scrubber + `decodeFrameAt`
— every scrub position decodes a full frame in WASM. For a 3,800-frame
capture (e.g. `stuff-concat-opus160.zmbc`) that's slow and jumpy, and
nothing visual tells the user what each GOP region contains. A pre-
generated grid of GOP thumbnails gives a filmstrip overview — one cell
per GOP, i.e. one cell per fixed-size time slice (default 255 frames,
gop_size configurable), not per detected scene — that slides smoothly.

**Design:**

1. **Per-GOP thumbnail extraction:**
   - After transcode, grab one representative frame per GOP — the GOP's
     first frame / keyframe (cheap: the ZIDX per-GOP seek index
     gives exact GOP boundaries, so each thumbnail is one seek + one
     decode instead of a full scan).
   - Downscale to a small uniform cell size (e.g. 160×120 or 16:10
     variant matching the source PAR).

2. **AVIF grid composition:**
   - Compose all GOP thumbnails into a single AVIF **grid image**
     (fixed column count, e.g. 8 or 10 cols, rows filled in order;
     store the exact layout so the slider can map grid cells → GOP
     indices).
   - **CLI / farm:** reuse the existing AVIF encoder in
     `crates/zmbc-inspect/src/render.rs` (`render_snapshot_avif`,
     `encode_avif_base64` via `ravif`) — add a grid variant that returns
     one AVIF instead of base64.
   - **WASM / browser:** use `canvas.toBlob("image/avif")` with a PNG
     fallback (same pattern §C.3 already established) after the browser
     transcode completes.
   - Grid file name convention (e.g. `{name}-gopgrid.avif`) and layout
     descriptor (`{cols, rows, cellW, cellH, count}`) stored either as a
     small JSON sidecar or as META-chunk entries / `thumbnail_*
     ` metadata.
   - **Slider mapping metadata — REQUIRED for the slider to work.** To
     map a slider position → cell → GOP → absolute frame → timestamp,
     the consumer needs per-GOP frame counts **and** the framerate.
     Both already exist on disk: the §E.7 at-start `"ZIDX"` index carries
     per-GOP frame counts (5-byte entries — landed 2026-08-06) and the
     header carries `framerate_num`/`framerate_den`.
     Sources for the counts (the `layout.json` sidecar was removed
     2026-08-06 — grid geometry is fixed: 8 columns × N rows of
     160×120 cells, cell count = the header's `gop_count`):
     - **From the `.zmbc` itself**: the §E.7 at-start ZIDX index's
       per-GOP frame counts + header framerate; the slider derives the
       per-cell cumulative frame start in the same cumulative-sum walk
       `ZmbcIndex::gop_start_frame` already does.
     - **From the catalog manifest** (cheap, no file parse): the probed
       `gopCount` + `frameCount` on the manifest entry, with
       `frameCount` distributed evenly across GOPs.
     This matters because the slider shows a *time* position; without
     framerate the grid is just a filmstrip with no time axis.

3. **Slider integration:**
   - `studio.ts`: replace the scrubber-only flow with a **grid slider**
     showing the AVIF grid scaled to a filmstrip; sliding maps position
     → cell → GOP index → live preview via the existing
     `showPreviewFrame()`/`decodeFrameAt()` path for the selected frame.
   - The existing `thumbnail_keyframe` / `selectedThumbnailFrame`
     metadata contract stays unchanged — the grid just makes the picking
     UX instant.
   - `watch.ts` / browse cards can reuse the same grid for hover filmstrip
     previews (the §C.3 browse-card hover already does a small cycling
     animation — a grid enables a smoother per-GOP strip).

4. **Generation points (mirror 's three write paths):**
   - CLI encoder `pack` post-step / `zmbc-inspect` snapshot command
   - Farm pipeline (already has `_find_thumbnail` / `extract_thumbnails`
     wiring — extend it to also emit the GOP grid)
   - Browser transcode (WASM encoder + canvas AVIF)

**Related prior art:**
- AVIF pipeline already shipped (§C.3): browser `toBlob("image/avif")`,
  desktop player, Rust reports, farm thumbnails; `ravif`-based
  `render_snapshot_avif` in `crates/zmbc-inspect/src/render.rs`
- Studio thumbnail selector + `thumbnail_keyframe`: `studio.ts`
  (`showPreviewFrame`, `setupLivePreview`, `updateSelectedThumbnailDisplay`)
- ZIDX per-GOP seek index — enables cheap one-seek-per-GOP
  extraction
- META chunk — a natural home for the grid layout descriptor
- Farm `_find_thumbnail` / `extract_thumbnails` config
  (`backend/zmbc-encode-farm/app.py:514`)

**Gating:** None — AVIF machinery and the per-GOP seek index already
ship. The WASM-side grid generation depends on browser AVIF support
(fallback PNG acceptable).

**Scope note:** ~8-12 person-hours for CLI/farm grid generation (extract +
compose + layout descriptor), ~6-10h for the WASM/browser generation
path, ~6-8h for the studio grid slider UX, ~4-6h for tests.

### Server-side thumbnail generation + fast .zmbc validation (upload moderation) — **moved to infra (2026-08-01)**

**Status:** [→] moved — CLI + Worker path shipped 2026-07-31; only the
remaining deployment moved. Infra work tracked in the private infra repo
(lowres-platform, ).


### Moderation email notifications — notify moderators on every upload — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Server-side upload check also updates the catalog — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### CSAM screening via perceptual hashing (PDQ) + duplicate-upload detection — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Static-host deployment — configurable media base URL

**Status:** [x] shipped (frontend + CI + docs) — Priority: Medium — remaining
work is operator-side (§B.2, moved to lowres-platform 2026-08-01)

The SPA used to reach media only through same-origin paths
(`/manifest.json`, `/lowres-stream/*`), which resolve solely because nginx
`proxy_pass`es them. That hard-wired a reverse proxy into every deployment and
ruled out static hosts. Media can now be addressed against a configurable
absolute base URL instead, so the same bundle runs behind a proxy *or* on a
static host reading straight from the object store.

**Shipped:**
1. `frontend/zmbc-web-platform/src/media-base.ts` — single accessor for the four
   deployment globals. Runtime `window.ZMBC_*` wins; the build-time env var
   baked in by Vite's `define` is the fallback. Empty media base = same-origin,
   so the proxy topology is unchanged.
2. `loadManifest()` resolves its default URL against the media base; the upload
   portal and studio build links through the same helper.
3. `.github/workflows/deploy-web-platform.yml` — opt-in static-host deploy
   (skipped unless the repo sets `PAGES_PROJECT`), fails the build when
   `ZMBC_MEDIA_BASE_URL` is empty.
4. `frontend/zmbc-web-platform/public/_headers` — security headers for hosts that
   read that file, mirroring `backend/deploy/prod/nginx.conf`.
5. Docs: `DOWNSTREAM.md` §2.2, §4.2, §4.5, §5.3; `ARCHITECTURE.md` §4.

**Two bugs found and fixed on the way:**
- Vite's `define` was configured on `window.ZMBC_*` expressions. Because
  `define` is a text substitution, every read was folded to the build-time
  literal, so the runtime `<script>`-injection path documented in
  `DOWNSTREAM.md` §2.2 silently did nothing (and the studio E2E's
  `window.ZMBC_S3_UPLOAD_URL` stub was inert). Now defined as
  `__ZMBC_*__` and read through the accessors.
- The documented CORS `ExposeHeaders` list had only `Content-Range`.
  Cross-origin Range playback also needs `Content-Length` and `Accept-Ranges`,
  or seeking fails with no console error.

**Still operator-side:** bucket creation, CORS, public custom domain, and the
static-host project itself — all of §B.2.

**Cross-references:** §B.2 (media bucket), (upload portal), 
(presign backend — unchanged by this item).

---

### Streaming playback holds two whole GOPs of RGBA — undoes at the WASM→JS boundary

**Status:** [x] closed (2026-08-11) — Priority: Medium — deferred from the
2026-07-31 streaming/cache audit (see `Recently Landed`)

> **Shipped 2026-08-11.** The incremental-delivery API change this entry
> asked for landed across an 8-task implementation: `GopStreamDecoder`
> gained a resumable `resume()`/batch API in `zmbc-core`, `GopStream` /
> `open_gop_stream` / `stream_next_batch` / `close_gop_stream` expose it
> through `wasm-bindgen`, the decode worker speaks a matching
> `openGopStream` / `nextFrameBatch` / `closeGopStream` protocol, and
> `Decoder` (`zmbc-web-player-shared/src/decoder.ts`) replaced the two
> whole-GOP queues (`_frameQueue` + the decode-ahead `_nextQueue`) with a
> single bounded sliding window (`WINDOW_FRAMES = 16`, refilled in
> `BATCH_FRAMES = 8`-frame batches). The whole-GOP decode-ahead pipeline and
> its `DECODED_LOOKAHEAD_MAX_BYTES` (192 MB) pixel ceiling described below
> are deleted, not bounded further — there is no second queue left to
> ceiling. Resident decoded RGBA is now `WINDOW_FRAMES` frames at the
> current GOP's frame size, independent of GOP length: **structurally**
> ~29 MiB at 800×600 (16 × ~1.83 MiB) against the 466.9 MiB one whole GOP
> measured at the same resolution before this work — see `docs/PERF.md`
> §7 for the full before/after, including the boundary-cost figures
> **marked TODO pending a browser measurement pass** (this environment has
> no browser and not the specific test file the original 1228 ms/466.9 MiB
> trace was captured against, so the after-figures could not be measured
> here; do not treat the structural bound above as a substitute for that
> measurement).
>
> **Trade-off:** a backward scrub to a frame behind the window's start no
> longer resumes mid-GOP — it re-opens the containing GOP and re-decodes
> forward from that GOP's keyframe to the target frame ('s design doc
> estimates this at roughly a quarter-second at the default GOP size; not
> independently measured here). Forward playback and seeks forward within
> the open GOP are unaffected — the window refills from the same open
> stream. `decode_frame_block` / `decode_frame` / `decode_gop_audio_only` /
> `seek_and_replay` are untouched: the full-file and thumbnail paths stay on
> the whole-GOP API by design, since neither holds two GOPs resident at
> once. The overlay's retired `nextQueueLength` / `backgroundDecodesLaunched`
> / `backgroundDecodesSkipped` getters (dead since Task 7 deleted the
> decode-ahead queue they measured — they compiled but always returned 0)
> are gone; `decodedQueueBytes` now reports the window directly and a new
> `batchesPulled` counter replaces the launched/skipped pair as the
> sliding window's real-activity diagnostic.
>
> The rest of this entry (below) is kept verbatim as the original problem
> statement and design sketch — see `Recently Landed` and `docs/PERF.md`
> for what actually shipped.
>
> **Partially addressed 2026-08-02.** Two bounded measures landed with the
> GOP-loop fix, short of the API change below:
> 1. `pushBlockFrames` and the background-decode install now push `subarray`
>    views into the decoded block instead of copying every frame out of it.
>    Peak was transiently **three** GOPs (the block plus a full duplicate of
>    all its frames), not two; it is now the two queues themselves.
> 2. `Decoder.DECODED_LOOKAHEAD_MAX_BYTES` (192 MB) refuses the decode-ahead
>    queue when a GOP's decoded size exceeds it — admitting 320×200/320×240 at
>    K=500 (~128–154 MB) while refusing the 640×480 double buffer that wanted
>    1.2 GB. Over the ceiling, GOP boundaries fall back to a synchronous
>    decode; the fetch pipeline keeps running so the bytes are warm.
>
> The `decodedQueueBytes` getter (details overlay: "Decoded buf.") supplies
> the real-content sizing this entry asks for below. **Still open:** the
> incremental-delivery API change, which is what actually removes the
> whole-GOP buffer rather than bounding it.

introduced `GopStreamDecoder` specifically to stop buffering a whole GOP
of decoded frames, dropping peak decode memory from `K × framebuffer`
(quoted there as `256 × ~1 MB = ~256 MB at 640×480`) to a small per-call
peak. On the **streaming web-player path that win is given straight back** —
not in the decoder's working set, but in the output buffer.

**Where it goes wrong:**
1. `crates/zmbc-decoder-wasm/src/decoder.rs::decode_frame_block` drives
   `GopStreamDecoder` correctly, then accumulates every frame into a single
   `pixels: Vec<u8>` and returns the whole GOP to JS. Output is always RGBA
   (4 B/px) regardless of source pixel format.
2. `zmbc-web-player-shared/src/decoder.ts::pushBlockFrames` hands that out as
   per-frame `Uint8Array`s, and the player holds **two** such queues at once
   — `_frameQueue` plus the decode-ahead `_nextQueue`. (The frames are views
   into the decoded block as of 2026-08-02, so the queues no longer duplicate
   it — but a whole GOP is still resident, which is the point of this entry.)

So the resident cost is `2 × GOP × width × height × 4`. At the default
500-frame GOP (`scripts/zmbc-encode.sh`): ~128 MB/queue at 320×200,
~614 MB/queue at 640×480. The second figure is not survivable in a browser
tab; the first is heavy for what it buys.

**Shape of the fix:**
- Deliver frames out of `decode_frame_block` incrementally instead of as one
  whole-GOP buffer, and hold a bounded frame *window* rather than a full GOP
  in `_frameQueue` / `_nextQueue`.
- This is a real API change across `decoder.rs`, `decoder.ts` and
  `zmbc-web-platform/src/decode-worker.ts` (the worker transfers the pixel
  buffer across the postMessage boundary), so it wants its own design pass
  rather than an incremental patch — hence deferred rather than folded into
  the audit fixes.
- **Size the work against real content first.** The impact is ~5× smaller at
  320×200 than at 640×480, and lowres.stream content skews small; if nothing
  in the catalog approaches 640×480 this is a tuning exercise, not an
  architecture change.

**Note:** the raw-byte cache (`_gopBuffer`) is a separate, already-bounded
budget (24 MB of *compressed* bytes) and is not the concern here.

**Cross-references:** (`GopStreamDecoder`, the invariant this breaks),
(the analogous encoder-side streaming fix), §6.31
(`estimate_peak_memory()` — the accounting this should feed into).

---

### Prod deploy defaults `OBJECT_KEY_PREFIX` to empty, colliding with the SPA location — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, ).


### Strip redundant Ogg/Opus headers per GOP — reduce per-GOP audio overhead

**Status:** [x] closed (2026-07-31, commit `4805dbd`) — Priority: Medium

> **Superseded (2026-08-05, commit `1c4e80b`).** The encoder no longer
> produces Ogg at all: `encode_gop_opus_raw` emits **raw §6.35 Opus
> packets** (one per video frame, `pre_skip` + per-frame packet lengths
> in the `GopOpusPackets` table — no OpusHead / OpusTags, no Ogg page
> framing), and the wasm/desktop decoders decode packets directly with
> the accumulate → drop `pre_skip` → per-frame carve model (see
> [`FORMAT.md`](./FORMAT.md) "Audio-Slice Semantics (Opus)"). This
> section now applies to **legacy Ogg-era files only**; the
> `ensureOggOpusTags()` re-injection below remains the fix for those
> files' browser playback.

The Opus encoding path (`ffmpeg.rs:encode_pcm_to_opus()`) shells out to
`ffmpeg -c:a libopus -f ogg`, which wraps each GOP's audio in an Ogg
container. Every GOP gets a duplicate OpusTags page (vendor/comment string,
~50–200 bytes). For a 16-GOP file that's 16× the waste — the tags are
identical across all GOPs.

**Shipped approach: strip OpusTags, keep OpusHead + Ogg framing.**
`strip_opus_tags()` walks Ogg pages, removes only the page whose data
starts with `"OpusTags"`. The OpusHead page (codec config, ~19 bytes)
and all audio data pages are preserved. Native decoders play the
stripped stream fine, but **browsers' FFmpeg-based demuxers reject it**
— `decodeAudioData` fails without the OpusTags page. The web player now
re-injects a minimal valid OpusTags page before decoding
(`ensureOggOpusTags` in `zmbc-web-player-shared/src/audio.ts`, correct
Ogg CRC, contiguous page sequence; verified 2026-08-04 — see Recently
Landed).

- `ffmpeg.rs`: `strip_opus_tags()` (51 lines) + `encode_pcm_to_opus()`
  calls it, logging `N → M bytes (90 saved)`.
- `ffmpeg.rs` tests: 7 unit tests with hand-crafted 3-page Ogg Opus
  streams pinning the page boundary arithmetic.
- `e2e_opus_audio_pipeline.rs`: `decode_ogg_opus()` now checks
  OpusHead/OpusTags magic bytes instead of assuming fixed packet
  positions — works with both stripped and unstripped streams.
- **Real-world saving:** ~90 bytes per GOP (constant — the vendor
  string + empty comment list in ffmpeg's default output). For a
  200-GOP capture that's ~18 KB; more importantly, it eliminates
  the per-GOP duplication of metadata that should appear once.
- **Verify passes** (`cargo test --workspace` 0 failures), **desktop
  player plays back** (headless screenshot written), **E2E Opus audio
  round-trip test passes**.

**Deferred (Ogg era):** decode-time OpusHead injection for decoders that
require self-contained streams (current decoders were fine — OpusHead
was the first page of every GOP). The ffmpeg Raw-Opus (`-f opus`)
muxing approach was rejected because Ogg page framing provides
unambiguous packet boundaries that audiopus_sys / browser AudioDecoder
parse natively — but the §6.35 **raw-packet framing** landed anyway
(2026-08-05) because the ZMBC wasm decoder decodes Opus packets itself
with its own pure-Rust decoder, so no browser demuxer is involved.

**Cross-references:** §3.3 (per-GOP audio), `ffmpeg.rs:encode_pcm_to_opus()`
+ `strip_opus_tags()`, `audio.rs:GopAudioStream`.

---

### Native DOSBox AVI (ZMBV + PCM) transcode — no ffmpeg for DOSBox captures

**Status:** [x] shipped (2026-08-06, commits `87e5917` + `26771fd`) — Priority: High (primary capture path). Remaining hardening (not blocking): 8-bit PCM audio tracks still route to ffmpeg (the per-GOP audio splice is 16-bit s16le). DoD gap 1 closed (2026-08-07): the lossless e2e's `native_zmbv_avi_never_spawns_ffmpeg_or_ffprobe` runs the native fixture with fake `ffmpeg`/`ffprobe` shims prepended to PATH and asserts the encode succeeds with zero spawns recorded. DoD gap 2 closed (2026-08-07): `native_avi.rs` unit fixtures now cover rgb555/rgb565 — probe (including the DOSBox-realistic wrong 32-bpp BITMAPINFO override, learned from the first keyframe), the 2-byte/pixel frame reader, `native_rgba_sample` RGBA conversion and bpp-2 resize.

**Goal:** DOSBox emits AVI captures with the **ZMBV** video codec and
**PCM** audio — the primary source format for the demoscene workflow.
Transcoding those files should be fully coded locally: parse the AVI
container, decode ZMBV + PCM natively in-process, and feed the frames
straight into the streaming encode pipeline. **Do not use ffmpeg (or
ffprobe) for these inputs.** All other source formats (h264/mp4/mkv/…) keep
the existing ffmpeg path.

**Motivation:** today `encode --from-video` shells out to ffmpeg + ffprobe
for every input (demux → ZMBV decode → pix_fmt convert → rawvideo pipe).
For the exact codec the capture workflow produces, that is a heavyweight
dependency + a lossy intermediate round-trip (ffmpeg re-emits raw frames at
an arbitrary pix_fmt, then we re-encode to ZMBV's sibling formats). The
decode side already exists in this repo.

**Building blocks already shipped:**

- `crates/zmbv-decoder` — native ZMBV chunk decoder (`Decoder::new` /
  `decode` / `peek_is_keyframe` / `palette_ref` / `bpp` /
  `fmt_to_pixel_format` / `raw_to_rgba`). This is the decoder for the
  exact codec DOSBox writes; it is the natural foundation.
- Audio encode is already in-process (`flacenc`, `audiopus` for
  FLAC/Opus) — only the **PCM decode** step is missing.
- `zmbc-encoder-wasm` already *writes* ZMBV-in-AVI (its fixtures pin the
  ZMBV chunk + AVI container layouts), so the wire formats are known.

**Components to write:**

1. **AVI/RIFF demuxer in Rust** (riff parsing or a hand-rolled RIFF
   walker): `RIFF AVI ` → `hdrl` (`avih`, `strh`/`strf` for video +
   audio) + `LIST movi` (`00dc`/`00db` chunks) + `idx1` index; yield
   per-frame ZMBV chunks + PCM audio chunks + exact stream params.
2. **Native probe** replacing ffprobe for ZMBV AVIs: width/height,
   framerate (from `micro_sec_per_frame`), ZMBV fmt byte →
   `PixelFormat`, audio sample rate / channels / bit depth (from
   WAVEFORMATEX).
3. **PCM decoder** (8/16-bit, mono/stereo, DOSBox rates) → per-frame
   FLAC slices, reusing the existing per-frame audio slicing + FLAC/Opus
   splice path.
4. **Feed into the streaming pipeline:** keep the per-GOP worker pool
   (`encode_one_gop`), the per-GOP variants machinery (/wire
   contract — flag decided upfront, every GOP stamped), and the footer
   tracker; replace only the ffmpeg-pipe source
   (`spawn_ffmpeg_video_pipe` / `stream_read_frames` /
   `detect_raw_frame_layout`) with a native frame source for ZMBV
   inputs.
5. **Auto-route at probe time:** when the file is ZMBV + PCM, take the
   native path; otherwise fall back to ffmpeg unchanged.

**Definition of done / tests:**

- [x] `encode --from-video dosbox.avi -o out.zmbc` succeeds with **no
  `ffmpeg`/`ffprobe` on PATH** (e2e asserts no subprocess spawn for
  these files — `native_zmbv_avi_never_spawns_ffmpeg_or_ffprobe` in
  `tests/e2e_lossless_round_trip.rs`).
- e2e with a hand-built ZMBV AVI fixture (native AVI writer in the test
  or reused fixture) covering pal8/rgb555/rgb565 + 16-bit PCM.
- Parity check: native decode vs ffmpeg decode of the same capture are
  frame-identical after the same zoom/clip chain.
- ffmpeg e2es for non-ZMBV formats stay green (ffmpeg path untouched).

**Cross-references:** `crates/zmbv-decoder`, `ffmpeg.rs` (the path to
bypass), `streaming.rs::run_encode_from_video`, /(per-GOP
pixel format), `zmbc-encoder-wasm` (ZMBV-in-AVI writer), `docs/DEPS.md`
(ffmpeg currently a hard runtime dependency).

### Better resampling for thumbgrid generation

**Status:** [x] shipped 2026-08-09 — Priority: Medium. See Recently Landed.

**Goal:** replace the **nearest-neighbour** downscale used when stretching
each GOP keyframe into the fixed 4:3 thumbgrid cell (160×120) and card
poster (320×240) with a higher-quality resampler, so small thumbnails of
detailed / high-motion content stop aliasing (moire, dropped scanline
rows, shimmering) and look representative of the frame they sample.

**What shipped:** a single shared **bilinear** resampler
(`zmbc-core/src/resample.rs::resample_bilinear`, separable two-pass,
normalized weights) replaces all four duplicated `downscale_nn` copies —
`zmbc-inspect/src/render.rs`, `zmbc-encoder/src/thumbgrid.rs`,
`zmbc-encoder/src/report/build.rs`, `zmbc-worker-sheet/src/extract.rs` —
plus the browser generator (`thumbnail-grid.ts` now bilinear-resamples
into the cell via `putImageData` instead of NN canvas `drawImage`, via a
TS port at `zmbc-web-player-shared/src/resample.ts`). Solid / flat-colour
content stays byte-exact (normalized weights sum to 1), 2px-stripe
fixtures average to the linear-light mid-point (~188) instead of
dropping rows, and the 
full-bleed 4:3 geometry is unchanged (step edges land at the same row NN
put them). The kernel is a 2-tap tent — deliberately not Lanczos3, whose
negative sinc lobes ring on the hard pixel edges typical of demoscene
content at 160×120 (and cost ~3× the compute). The blend is gamma-correct
(linear-light): sRGB→linear decode before the passes, re-encode after, so
dithered / high-contrast fine detail averages to the true light value
rather than under-shooting (~5 LSB mean / 73 LSB worst-case vs the old
gamma-space blend; a 50% checkerboard gives 188 vs 128). Solid colours
stay byte-exact — the sRGB transfer round-trips exactly for all 256
inputs — and the 2px-stripe fixture now pins the ~188 linear average.

**Tests:** `zmbc-core` resample unit tests (solid colour down/up,
identity, zero-guards, no-aliasing-on-2px-stripes, boundary position,
alpha); `cell_stretch_*` / `card_poster_*` updated to filter-aware
boundary assertions; TS `resample.test.ts` mirrors them; thumbgrid
e2es green (grid dims + 64-cell cap unchanged).

**Cross-references:** /(thumbgrid feature), (4:3 cell
rule), `zmbc-core/src/resample.rs`, `zmbc-web-player-shared/src/resample.ts`,
`zmbc-inspect/src/render.rs`, `zmbc-encoder/src/thumbgrid.rs`,
`zmbc-worker-sheet/src/extract.rs`, `zmbc-web-player-shared/src/thumbnail-grid.ts`.

---

### Remove the pure-Rust Opus decoder — below real-time in wasm

**Status:** [x] shipped — Priority: Medium (2026-08-15)

**Done (2026-08-15):**
- Vendored `opus-decoder` 0.1.1 removed — `vendor/opus-decoder/`, the
  `[patch.crates-io]` entry in the root `Cargo.toml`, and the dep in
  `crates/zmbc-decoder-wasm/Cargo.toml` are gone (the `opus` crate stays as
  a test-only encoder).
- The wasm Opus decode path in `crates/zmbc-decoder-wasm/src/decoder.rs` is
  removed (`decode_opus_gop_checked` / `decode_opus_gop_pcm`, the
  `OpusDecoder` init, and their unit tests — the fit-acceptance tests were
  kept, rewritten against `fit_opus_gop`) and `opus_decode_bench.rs` was
  deleted.
- The passthrough contract was resolved as **default-on**: the wasm decoder
  always hands raw §6.35 packets to JS (`RawOpusInfo` sidecar) and
  `set_opus_passthrough` is gone; a browser without WebCodecs
  `AudioDecoder` gets silent Opus (the existing degrade-to-silence policy).

**Why:** `docs/PERF.md` §6 (2026-08-09) measured `vendor/opus-decoder` at
~26 ms per 20 ms packet — **0.76× real-time**, structurally unable to hide
behind decode-ahead (every Opus GOP boundary stalled 4–7 s until WebCodecs
took over; a native probe puts the same crate at 2.9× real-time vs
libopus's ~200×).

**What stays:** the desktop player's libopus bindings (`opus` crate,
`zmbc-player/src/audio.rs` — native C decoder, ~200× real-time) and the
codec-agnostic §6.35 packet-table logic in `zmbc-core/src/opus.rs` (shared
with the TS `opus-webcodecs.ts` trim/pad arithmetic, which must remain
bit-identical).

**Cross-references:** `docs/PERF.md` §6, `docs/DEPS.md` (opus-decoder
row), `crates/zmbc-decoder-wasm/`,
`zmbc-web-player-shared/src/opus-webcodecs.ts`, `zmbc-player/src/audio.rs`,
`zmbc-core/src/opus.rs`.

### `--from-zmbc --audio-codec opus` skips the resampler — audio plays ~8.8% fast

**Status:** [x] shipped 2026-09-16 — Priority: Medium.

**What was wrong:** `effective_audio_sample_rate` is documented as *"the
effective audio sample rate **to store in the header**"* and returns a
hardcoded 48000 for Opus — correct for its stated purpose, because on the
ffmpeg path libopus really has resampled the audio. The `--from-zmbc` path
has no ffmpeg: it decodes the source FLAC to PCM and slices it at
`src_sample_rate`, pushing raw s16le at the ORIGINAL rate. But it called
`effective_audio_sample_rate` at the `write_zmbc_reencode` call site and
passed that header-intended 48000 down as the *source* rate, so the
resampler gate in `encode_gop_opus_raw` (`source_rate == OPUS_SAMPLE_RATE`)
concluded no resampling was needed. 44.1 kHz PCM reached a 48 kHz Opus
encoder as if it were already 48 kHz — the audio plays **~8.8% fast**
(48000/44100) and, because each GOP's timeline slot is still sized from the
video framerate, the short stream is silence-padded to fit: a periodic
~8.1%-per-GOP gap rather than one continuous drift.

**The fix:** the header value and the source rate are two different
quantities and no longer share one call. `write_zmbc_reencode`'s parameter
is now `source_audio_sample_rate` — the rate the PCM slices are actually at
— and the function applies `effective_audio_sample_rate` itself, for the
header field alone. `--from-zmbc` passes `src_sample_rate` through
untouched, so both the `splice_gop_atomic_audio` source rate and the
`source_frames_before` resampler phase seed are now at the source rate and
`encode_gop_opus_raw` resamples. Pure plumbing — the resampler already
existed and is phase-correct across GOP boundaries
(`Resampler::at_input_offset`). `run_encode_from_flat` is FLAC/None only,
where `effective_audio_sample_rate` is the identity, so it is unaffected;
the ffmpeg path (`streaming.rs`) and the wasm encoder already kept the two
rates apart and were never wrong.

**Test:** `e2e_from_zmbc_opus_resamples_non_48k_source` — a 44.1 kHz /
60 fps / 440 Hz-sine `.zmbc` re-encoded to Opus with
`--keyframe-interval 4`, decoded back through an independent §6.35 oracle.
Each 4-frame GOP holds 2940 source samples and owns a 3200-sample slot;
resampled it fills the slot, unresampled the last 260 samples are the pad.
The test asserts the header's 48 kHz, the per-GOP R.8 sample count, and
that the **last 5 ms carries signal** — the sample count alone cannot catch
this (the pad keeps the slot full, which is exactly why `verify` stayed
green and why the original sketch's proposed assertion would not have
worked). Mutation-verified: with the fix reverted the tail RMS is 71 against
5428 over the whole GOP.

**Also corrected:** `docs/FORMAT.md`'s header table now states that
`Audio Sample Rate` is the rate of the **stored** stream — always 48000 for
Opus — since the bare "u32 LE, Hz" was the ambiguity the bug lived in; and
`e2e_opus_audio_pipeline.rs`'s sample-rate note, which claimed the header
field held the *source* rate.

**Cross-references:** `crates/zmbc-encoder/src/pack.rs`
(`effective_audio_sample_rate`, `write_zmbc_reencode`),
`crates/zmbc-encoder/src/audio.rs` (`encode_gop_opus_raw`, `Resampler`),
`docs/FORMAT.md` (§6.35 writer contract, R.8 span arithmetic).

---

### Scaling bug/artefact — investigate (viewport / thumbgrid / per-GOP zoom)

**Status:** [ ] open — Priority: Medium — path 1 (player viewport) closed
2026-08-11 with two landed fixes (`3a227ae`, `2f91915`); paths 2 and 3
still unaudited.

**Goal:** find and fix visible scaling artefacts. Audit the three scaling
paths below, in this order.

**Candidate paths:**
1. **Player viewport scaling** — ✅ **closed (2026-08-11).** Two
   independent defects, both in canvas *sizing*, neither in the sampling
   maths. The shaders were never at fault: `SCALING_TWOPASS_FRAGMENT` is
   faithfully mirrored by `scaling.ts`, pixel-tested, and correctly fed the
   real texture size. None of the suspects originally listed here
   (block-seam rows, halos at fractional fill scales in [1,2), CRT-pass
   interaction on the FBO path) were involved; the 2026-08-09 leftmost-column
   clamp-order fix and Subpixel Grid AA retirement (`c01b390`) were real but
   unrelated.
   - **`3a227ae` — the canvas was sized from `parent.clientWidth`, which
     includes padding.** `.viewport` carries `padding: 16px`, so `_fitSize`
     overstated the available room by 32 px per axis. As a flex item with
     the default `flex-shrink: 1` the canvas was then shrunk to fit,
     leaving a fractional CSS box over an integer backing store — resampled
     nearest under `image-rendering: pixelated`. Fix: `_availableSpace`
     subtracts the parent's padding; `.viewport canvas` gained
     `flex-shrink: 0` so a future layout change crops visibly (`.viewport`
     is `overflow: hidden`) instead of silently resampling the picture.
   - **`2f91915` — `devicePixelRatio` was ignored repo-wide in the player.**
     CSS pixels are one step short of the glass: at 125% browser zoom or
     display scaling the compositor scales the canvas by 1.25 on its way to
     the screen, and `image-rendering: pixelated` makes that NEAREST, so a
     textbook integer 2× canvas (768×544) reached the eye as 2.5×. Fix:
     `_fitSize` returns device pixels — the available box is multiplied by
     DPR and `padding` floors its integer scale there — and
     `_reconcileCanvasSize` divides back out for the CSS box (768 device px
     at DPR 1.25 is 614.4 CSS px, which lands on 768 device px exactly).

   **Repro and evidence** (384×272 capture, `padding` mode, DPR 1.25): the
   canvas content box trimmed to exactly 960×680 = 384×272 × 2.5, and
   source rows landed 3, 2, 3, 2 device rows tall. The whole frame held
   exactly 4 colours — zero blended pixels anywhere — which ruled out the
   sharp-bilinear path, since at canvas 960×680 the two-pass shader
   computes `s = floor(2.5) = 2` and blends on every odd `base`, roughly
   half the rows. The same capture in VLC measured 768×544 (exact 2×, its
   extra tones being exact 0.75/0.25 blends of the two source colours),
   confirming the source hatch is 1 px and that no detail was lost.
   `zmbc-inspect` confirmed the file is single-res 384×272, ruling out the
   multi-res stretch noted below.

   **Trade recorded:** at fractional DPR `padding` can no longer be both
   integer-crisp and fill the same area, so it now renders *smaller* — a
   true 2× rather than a stretched 2.5×. That is what "crisp" promises. It
   can also go the other way and reclaim resolution: 320×200 in the same
   box took 2× in CSS pixels and takes 3× in device pixels.

   **Tests:** `renderer.test.ts` — content-box fit, CSS-box/backing-store
   identity, and three DPR cases that assert the on-screen magnification as
   `(CSS box × DPR) / source`. Every one was verified to FAIL on the
   pre-fix renderer. `backing / source` alone does NOT catch the DPR
   defect: the pre-fix backing store was already a clean 768 = 384 × 2, and
   the 2.5 appeared only after the compositor.

   **Mitigated 2026-09-23:** `padding` now draws through the per-axis
   sharp-bilinear shader whenever the canvas is not an exact multiple of the
   GOP texture, so a non-dividing GOP gets ~1 px blended seams instead of
   uneven nearest columns; the canvas still does not resize (by design).
   Original note:

   **Latent, unfixed, not yet reproduced:** in `padding` mode the canvas is
   sized from the header's max dims (`setViewport`) while the texture holds
   each GOP's own size, so the effective magnification is
   `(videoW × scale) / _texW` — integer only when `_texW` divides it
   evenly. Single-res files (`_texW == videoW`) and integer-zoom
   multi-res (`_texW = videoW / z`) are both safe; it would bite a
   `--concat --multi-res` file whose per-GOP dims are not clean divisors of
   the header max (e.g. a 384×272 GOP under an 800×600 header = 2.083×).
   Fixing it means letting the canvas resize at a resolution switch, which
   is precisely what `setViewport` exists to prevent
   (`multi-res-viewport.spec.ts` guards it) — a design decision, not a bug
   fix. Confirm with a real multi-res file before changing anything.
2. **Thumbgrid / card resampling** — ▢ open (`zmbc-core/src/resample.rs`,
   `zmbc-web-player-shared/src/resample.ts`, `thumbnail-grid.ts`): bilinear
   linear-light 160×120 cells + 320×240 card posters. Lanczos already
   retired (negative lobes ring on hard pixel-art edges). Remaining suspects:
   moiré on fine repeating patterns, clamp edge-tap darkening, poster
   upscale blur from tiny sources.
3. **Per-GOP integer-zoom downscale** — ▢ open (`zmbc-avi/src/zoom.rs`,
   `seal_gop_zoom` in `zmbc-encoder/src/streaming.rs`): still
   nearest-neighbour when halving 2× captures to the DOS base — aliasing /
   dropped rows on scaled content, inconsistent with the shared bilinear
   kernel.

**Approach:** pin the repro (capture + sizes + mode), simulate exactly (the
`scaling.ts` CPU mirror and `resample_parity` harness are the precedent),
fix minimally, add pixel-level tests before/after. Path 1 is the worked
example: the artefact was diagnosed entirely from screenshot pixel
measurements (colour count, run lengths, trimmed content box) before any
code was read, and each fix shipped with a test verified to fail first.

**Cross-references:** /landing notes; `shaders.ts` / `scaling.ts`
/ `renderer.ts`; `zmbc-core/src/resample.rs`; `zmbc-avi/src/zoom.rs`.

---

### Auto scene-change keyframe detection — experiment

**Status:** [ ] open — Priority: Low (experiment)

**Goal:** replace the manual `--force-keyframe` frame list with cheap
automatic detection, making the free hybrid-GOP alignment a single flag
instead of an archaeology task. The 2026-08-11 landing showed the payoff:
keyframes re-aligned to the loop boundaries cost −1.8 % file size (not the
+43 % uniform-shrink bill) and make scene-boundary backward scrubs 10×
faster (307 → 29–33 ms, PERF.md §7).

**Experiment design** (scope: the re-encode paths, matching
`--force-keyframe`'s current support):
1. **Signal:** per-frame sum-of-absolute-differences (SAD) over the raw
   frames already resident in `write_zmbc_reencode` — one cheap pass, no
   re-decode. Hard cuts spike (the 714→715 loop restart is a full content
   jump) while static runs sit near zero.
2. **Threshold:** adaptive — a multiple of the running mean, with a floor
   to avoid keyframe-storming on noisy content; skip frames the interval
   grid already covers so only genuinely-new keyframes are added.
3. **Test:** `--auto-keyframes` on `astral_blur_004.zmbc` must place
   keyframes at/near 715/1430/2145 with no manual list, and the scrub
   spec's hybrid boundary case (740→720, ≤5 frames re-decoded) must pass
   against the auto-generated file.
4. **Exit criteria:** if detection needs lookahead the streaming path
   can't provide, or misfires on captures without hard cuts, record the
   measurements in PERF.md §7 and keep the manual flag as the supported
   interface.

**Cross-references:** the 2026-08-11 hybrid landing (`--force-keyframe`,
`pal8_aware_gop_bounds` grid-restart semantics, PERF.md §7 hybrid table);
`write_zmbc_reencode` (raw frames in memory);
`frontend/zmbc-web-platform/tests/backward-scrub-latency.spec.ts`.

### Alternate browse page — Netflix/kiosk UX experiment

**Status:** [ ] open — Priority: Low (experiment)

**Goal:** prototype a second browse view alongside the card grid — a
Netflix-style kiosk UX (full-bleed hero rows, auto-advancing carousels,
large covers, remote/keyboard-friendly) — and compare it against the paged
grid (2026-08-13) on discoverability AND memory at catalog scale, so the
shipped browse view is a measured choice, not a default.

**Experiment design:**
1. **Route/entry:** a second route (`#/kiosk`) reusing the same manifest +
   filter/URL-state machinery as the grid, so the two views share one
   source of truth and filter links from the watch page keep working
   (page/filter params stay interchangeable).
2. **Layout:** a featured hero row (largest card, auto-advance on idle,
   pause on hover/focus) with grouped rows (platform / group / type /
   owner) below; arrow-key navigation between rows and items;
   fullscreen-friendly for kiosk displays.
3. **Memory:** rows materialise only the visible window — reuse the
   paged-card + server-thumbgrid patterns so decoded thumbgrids stay
   bounded; re-run `stress-catalog.py --measure` against `#/kiosk` and
   compare DOM nodes / renderer RSS with the grid's flat ~2.45k nodes /
   ~720 MB (250 → 1,000 entries).
4. **Test:** both views render from the same manifest, watch navigation and
   filter links work identically, and the stress sweep covers the kiosk
   route.
5. **Exit criteria:** if the kiosk UX does not beat the grid on
   discoverability or memory after the sweep, record the measurements and
   keep the grid as the shipped browse view.

**Cross-references:** the 2026-08-13 paged-grid landing (`BROWSE_PAGE_SIZE`
96, `#/browse?page=N&q=…&platform=…&type=…&group=…` URL state, docs/MEMORY.md
"Catalog Scale Stress Test"); `scripts/dev/stress-catalog.py --measure`;
`frontend/zmbc-web-platform/src/browse.ts`.

---

##    §C — Cosmetic / nice-to-have

**Status:** 3 open (§C.2, §C.6, §C.7). §C.5 shipped. §C.4 moved to infra
(2026-08-01, see stub below). Last-priority parking lot. Pick up when there's
time; safe to scope down or drop if too-low-value.

### §C.6 Settings popup — unify colour picker + theme toggle behind a gear icon

**Status:** [ ] open — Priority: Low

Replace the two always-visible fixed-position UI elements (theme toggle and
colour swatch picker) with a single **gear icon** button (⚙) that opens a
compact popup overlay containing both controls. The popup features a clean
card-style layout with labelled sections and a close button. Clicking outside
the popup or pressing Escape dismisses it. Reduces visual clutter in the
page header and establishes a pattern for future app-wide settings (e.g.
auth account info, playback prefs).

**Design:**
- **Gear button** — fixed top-right (same position as current theme toggle),
  subtle monochrome icon, transitions to accent colour on hover
- **Popup panel** — pinned below the gear button (top-right of viewport),
  ~260px wide card with elevated background, border, shadow. Split into
  two labelled sections:
  1. **Theme** — single row with icon + "Light" / "Dark" toggle buttons
  2. **Accent** — colour swatch row (5 presets, same as current) with
     "Accent" label above
- **Close** — ✕ button in popup header; Escape key; click-outside-to-dismiss
- **Animations** — popup fades + slides in from the gear button anchor

**Implementation sketch:**
1. `index.html` — replace `<button id="theme-toggle">` with
   `<button id="settings-btn">⚙</button>`
2. `main.ts` — add `renderSettingsPopup()` that:
   - Creates the gear button with click handler
   - On click, creates/removes a popup element from `document.body`
   - Popup contains theme section (reuses `toggleTheme()`/
     `getCurrentTheme()` imports) and accent section (reuses `setColour()`/
     `VALID_PRESETS`/`PRESET_SWATCH` imports)
   - Handles Escape and click-outside-to-dismiss
3. `style.css` — add `.settings-btn`, `.settings-popup`, `.settings-popup-content`,
   `.settings-popup-section` styles; remove `.theme-toggle-btn` and the fixed
   `.colour-picker` styles

**Gating:** None — purely in-repo frontend work.

**Scope note:** ~3-5 person-hours for the popup logic + CSS + cleanup of old styles.

### §C.2 Metadata UX — title/author/date tags + default-screenshot keyframe

**Status:** [ ] open — Priority: Low

**Status:** [ ] open — Priority: Low

Two small per-captain UX additions, grouped together since the store
format is shared (`DocumentMetadata` null-separated name=value block appended after the GOP stream, §E.7):

1. **Metadata tags:** Decide whether to add a small tags block (title,
   author, capture date). Storage as null-separated name=value appended after the GOPs. Trade-off:
   extra bytes per file vs discoverability.
2. **Store keyframe number to use as screenshot:** So that downstream
   tools (`zmbc-web-platform` thumbnails, `zmbc-inspect`'s default
   snapshot) agree on which frame represents the capture without
   scanning.

Re-evaluate once a sentence is taken on whether the UX gain is worth the
schema cost; if not, both items drop together.

### §C.4 S3 media key prefix + duplicate-name handling — `{pouet}/{platform}/{type}/{group}/{title}` | `{user}/{title}` — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, §C.4).


### §C.3 Browse card thumbnail animation on hover [closed]

**Status:** [x] closed — Priority: Low (shipped 2026-07-29)

Implementation in `frontend/zmbc-web-platform/src/browse.ts`:
- `ANIM_PREVIEW_FRAMES = 8` frames decoded per card
- `__animFrames` array stored on card element
- `mouseenter` starts `setInterval` cycling at `ANIM_FRAME_MS = 150ms`
- `mouseleave` stops timer and restores static thumbnail
- Decodes from WASM decoder during `loadThumbnail()` — no Web Worker
- Simple `setInterval` cycling, no crossfade, no IndexedDB cache

**Design note:** Switched from `loadStreaming()` to `load()` for thumbnail
loading to avoid wasted HEAD/Range probes and the associated warning.
Thumbnails decode multiple frames anyway, so the full file is always needed.

### §C.5 Colour highlight selector — user-customisable accent hue

**Status:** [x] shipped — Priority: Low (2026-07-30)

Add a settings control that lets the user pick a highlight/accent colour
for the web player UI. Currently the accent is a fixed gold/amber
(`#d4943a`) defined as `--accent` in the CSS root — a colour picker or
preset palette would let users personalise the look.

**Scope items:**
- Add a colour picker or preset swatch selector to the theme/settings UI
- Store preference in localStorage (same pattern as `zmbc-theme`)
- Apply the chosen hue as a CSS custom property override on `:root`,
  propagating to all `--accent`-dependent styles (logo glow, buttons,
  cards, progress bars, filter pills, etc.)
- Preset palette: gold (default), cyan, magenta, green, and a
  "rainbow" auto-cycling mode
- Respect `prefers-reduced-motion` for the rainbow auto-cycle

**Scope note:** ~4-6 person-hours. Pure frontend, no backend changes.

### §C.7 Parallelize the web encoder — feasibility

**Status:** [ ] open — Priority: Low

**Target milestone:** `0.5.0` (see [`VERSIONING.md`](../VERSIONING.md) §4).

Can the in-browser AVI→ZMBC encoder (`encode_avi` in `zmbc-encoder-wasm`)
be parallelized to speed up large transcodes?

**Current state (single-threaded):**
- `encode-worker.ts` runs one Web Worker per encode; the WASM module is
  single-threaded (no `rayon`, no `wasm_threads`; flacenc's
  `multithread` is explicitly disabled because
  `available_parallelism()` panics on wasm32).
- The streaming GOP pipeline holds one GOP's worth of frames in
  memory — peak RSS is already bounded to `K × frame_bytes`.
- The zoom-probe phase decodes ~5/6 of the stream serially before the
  first GOP is emitted (progress now reported, but still serial work).

**Why it's feasible:** each GOP opens with a keyframe (flags bit 0 on
every GOPBlock, §3.3), and the ZIDX seek index gives exact GOP
boundaries. GOPs are therefore **independently decodable+encodable** —
the classic GOP-level parallelism the container was designed for.

**Option A — N Web Workers (recommended, simplest):**
- Split the AVI frame stream into GOP-aligned ranges (frame ranges of
  `gop_size` each), assign each range to its own Worker (each loads its
  own WASM instance), and have the main thread concatenate the produced
  GOP chunks in order, rebuilding header + ZIDX.
- Each worker seeds its ZMBV decoder at its range's keyframe — no
  cross-range decoder state needed (palettes ride in each keyframe).
- Memory multiplier: N × (GOP buffer + WASM instance overhead). For 2-4
  workers on typical captures this stays well within browser budgets.
- Progress: aggregate each worker's fractional progress, weighted by
  frames per range.

**Option B — WASM threads (SharedArrayBuffer + pthreads):**
- Compile with `wasm_threads`/`rayon`, requires COOP/COEP
  cross-origin-isolation headers on the serving host. Heavier build,
  more moving parts, and the wasm32 thread-pool + flacenc interactions
  are risky. Probably not worth it vs Option A.

**Option C — parallel across files (tie-in with ):**
- When the upload portal transcodes a batch of AVIs, encode
  each file in its own Worker concurrently. Simplest win — no intra-file
  splitting needed.

**Caveats to resolve during design:**
- The zoom probe is global (samples across the whole stream) — decide
  whether each worker re-probes its own slice or the main thread probes
  once and broadcasts the result.
- Audio: per-GOP FLAC slices are derived from pre-computed PCM offsets;
  each worker needs its range's slice (no shared mutable state).
- Output assembly must preserve GOP order (header `frame_count` and
  ZIDX are order-sensitive).

**Related prior art:**
- Streaming GOP pipeline — per-worker memory model already
  bounded; multi-GOP output is chunk-atomic
- Multi-AVI drop — natural Option C pairing
- Encode progress fix (probe-phase reporting) — progress plumbing to
  aggregate across workers
- `encode-worker.ts` single-worker protocol — extend, don't replace

**Gating:** None — purely frontend + WASM build work. Best paired with
(multi-AVI batch) for the Option C quick win.

**Scope note:** ~8-16 person-hours for Option C (batch parallelism),
~16-24h for Option A (intra-file GOP splitting + assembly), 20-40h for
Option B (wasm threads — least recommended).

---

### §C.8 Streaming browser AVI transcode — remove the 2 GiB cap (OPUS-MEMORY 3b)

**Status:** [ ] open — Priority: Low (product decision pending)

**Target milestone:** TBD (see [`VERSIONING.md`](../VERSIONING.md) §4).

Browser-side transcoding of multi-GB `.avi` files is capped at 2 GiB
(`AVI_MAX_BYTES` in `upload.ts`): wasm32's 4 GiB address space is a hard
ceiling, because `encode_avi(&[u8]) -> Vec<u8>` needs the whole AVI resident
in wasm linear memory plus the accumulated audio-chunk list and the output
`.zmbc`. The cap refuses before reading and points at the CLI; `.zmbc`
uploads are size-independent — the browser-crash symptom is fully fixed.
This ticket preserves the one deliberately-unimplemented stage (3b) of the
OPUS-MEMORY diagnosis.

**The real fix (OPUS-MEMORY M4):** a push-based wasm encoder — JS reads the
`File` via `ReadableStream`/successive `slice()`s and pushes chunks; the
encoder consumes `movi` chunks incrementally and emits finished GOPs back to
JS so output does not accumulate in wasm either. Architecturally open:
`AviReader` parses only RIFF + `hdrl` at the front and walks `movi` forward
(no `idx1`), and `gop_frames` is already allocated at GOP size.

**Decision needed first:** is multi-GB browser transcode a product goal, or
is the CLI the intended tool at that size? 3a answered "no" for now. If it
becomes a goal: new wasm API + chunk-boundary handling + streaming output
(File System Access API or chunked upload) — treat as its own project.

---

### §C.9 Web-player decoder backend interface + `pack.rs` refactor (OPUS-REVIEW R2c/R4)

**Status:** [x] closed (2026-08-07) — not worth the churn; reopen only if a
second decode backend is ever planned.

**Priority was:** Low (structural cost, no active defects).

Two structural items were left open when `OPUS-REVIEW.md` was removed
(commit `b174cfb`, 2026-08-06 — every actionable finding R1/R2a/R2b/R3/C1/C2
had landed before deletion; this ticket preserves the two that were
consciously not done):

- **R2c (second half):** the accessor mode-forks are normalised (commit
  `a743276`), but the eight operation forks remain — `Decoder` still runs
  worker-backed or in-process with mode branches inside the decode
  operations. The audit's proposed `DecodeBackend` interface (one object
  implementing the operations per mode) was never built.
- **R4:** `zmbc-encoder/src/pack.rs` is ~3000 lines carrying multiple
  responsibilities; the audit proposed moving codec logic out of it.

Both were measured as Medium–High structural cost but no active defects.

**Closure rationale (2026-08-07):** R4's actionable part already landed
*during* the audit itself — `decode_opus_gop_frames` /
`decode_ogg_opus_gop_frames` now route through `zmbc_core`'s
`split_opus_packets` / `opus_trim` / `gop_frame_spans`, so the carve copy
that hid the N1 tail-drop bug is gone; what remains is a large but cohesive
CLI dispatch module, and `write_zmbc_reencode`'s re-inline is a documented
worker-pool constraint that has been actively maintained since (`5e8f008`
per-GOP pal8, `d947e74` Opus re-encode carve). R2c's accessor half landed in
`a743276` (93→54 mode references, zero accessor forks); the remaining eight
operation forks are bounded (28 `_worker` references), defect-free and
heavily tested — extracting a `DecodeBackend` interface would be pure churn
with regression risk on the most user-visible component during 0.2.0
release prep. **Reopen if a second decode backend (hardware decoder,
SharedArrayBuffer path, etc.) is ever planned.**

---

### §C.10 Investigate WebGL scaling shaders — WebGL2-based scaling pipeline

**Status:** [ ] open — investigation / feasibility study

**Priority:** Low (cosmetic/quality)

**Background:** The current WebGL scaling uses two vertex/fragment shader pairs
(`padding` and `two-pass`). The `two-pass` mode (labeled "Sharp Bilinear")
implements a bilinear upscale in the first pass and nearest-neighbour in the
second, but has two known defects fixed in 2026-08-09:
1. **Edge column bug** — both shaders clamped `base` to the image while
   taking `fract(ipos)` from the unclamped position, causing the leftmost
   column to render 0.9 instead of 0.0 at certain fill scales (1×–2×).
2. **Subpixel fringe mode** — a third retired mode computed `third = s / 3.0`
   from source texels, producing a saturated R/B fringe that grew with zoom
   (3 px at 4×, 5 px at 8×, 7 px at 10×, peak |R−B| = 1.00).

**Investigation items:**
- Investigate whether a single-pass WebGL2 bilinear shader with explicit
  border handling can replace the two-pass approach, reducing shader
  complexity and eliminating the edge-column defect at its root.
- Evaluate WebGL2's `texelFetch` with explicit LOD for true nearest-neighbour
  vs the current `nearest` sampler which is clamped by `CLAMP_TO_EDGE`.
- Investigate whether `GL_NEAREST` with `texelFetchOffset` can provide
  true integer-zoom without the edge-column artifact.
- Assess whether a single-pass shader with explicit integer-zoom detection
  in GLSL (porting `validation::gop_integer_zoom_factor` logic to GLSL)
  can eliminate the need for CPU-side `--force-integer-zoom` detection.
- Benchmark shader compile time, uniform updates, and frame time on
  integrated vs discrete GPUs (Intel UHD 630, AMD Radeon 680M, NVIDIA RTX 3080).
- Evaluate whether WebGPU compute shaders could provide a better path for
  high-quality integer-zoom scaling with per-GOP parameterization.

**Acceptance criteria:**
- A clear recommendation doc in `docs/` with benchmark numbers, shader
  code comparisons, and a migration path.
- If a single-pass WebGL2 shader is viable, a prototype branch with
  regression tests (`renderer.test.ts` + visual diffs).
- If WebGPU is the path forward, a spike branch demonstrating the compute
  shader approach.

---

## §B — Blocked (external resources)

**Status:** 1 blocked item. Cannot make progress without external input.
(§B.2 moved to infra 2026-08-01, see stub below.)

### §B.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk.

R.1, R.8 (lockstep audio math via `cumulative_samples()`), and R.9 are
resolved — re-encode pipeline + clock math + audio fix remain installed.
Only the human-eye + capture-card visual check remains outstanding.

### §B.2 S3-compatible object storage — media bucket — **moved to infra (2026-08-01)**

**Status:** [→] moved — infra work, tracked in the private infra repo (lowres-platform, §B.2).


## Format Constants Reference

The `.zmbc` container (Version 1) uses: **36-byte** header with `ZMBC`
magic, max dimension 8192 pixels, **28-byte** GOP lead-in (43-byte when
per-GOP time/audio is active), **16-byte** trailer, max fixture size
**50 MiB**.

## Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open / blocked items |
|---|---|---|
| **This file (`docs/ROADMAP.md`)** | Forward-looking work, tier-organised. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | Status section links here for open / blocked items. |
| [`CHANGELOG.md`](../CHANGELOG.md) | Notable changes per release. | Released / tombstoned work, by date. |
| [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues." |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, `2111bc5`); §E2 (reserved-bit contract); §E8 (forward_readable SKIP). |
| [`docs/DEPS.md`](./DEPS.md) | External dependency reference. | Runtime + dev + CI tools. |
| [`knowledge.md`](../knowledge.md) | Agent-context mirror of this file | Same §A/§B/§C scheme + per-commit archaeology. |
| [`docs/KANBAN.md`](./KANBAN.md) | Kanban board for §A/§B/§C items + frontend view-teardown conventions. | §A open items board; "Frontend conventions — view teardown" (every view registers `__<view>Cleanup` / `destroy()`, detaches window/document listeners, frees wasm-bindgen objects). |
| *(private)* `lowres-platform` | **Infra/platform roadmap + kanban** (milestones 0.1.0/0.2.0/0.3.0): S3, SSO, moderation, Worker/D1, operator Docker. | Private companion repo — not part of this tree. |

## S3 Configuration Reference — **moved to infra (2026-08-01)**

See the private infra repo (lowres-platform) — Environment / config reference.
