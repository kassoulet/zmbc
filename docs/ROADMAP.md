# Roadmap — zmbv.tv

This is the single authoritative file for the project's forward-looking
work, reorganised by **priority** (impact × dependency). The single source
of truth for both open items and the historical audit trail (the
`## Recently Landed` section below).

**Priority tiers** (top = blocks everything below):

0. **CRITICAL** — Blocks other work or makes a feature unusable.
1. **High** — Correctness/seekability bug; affects real captures.
2. **Medium** — Spec/doc consistency; conformance; quality-of-life.
3. **Test gaps** — Code-review findings not yet exercised.
4. **Blocked on hardware** — needs physical playback + fixtures.
5. **Blocked on accounts** — needs Cloudflare / domain / R2 setup.
6. **Nice-to-have** — Ungated background work.

**Status legend**
`[ ]` open &nbsp;·&nbsp; `[~]` open but blocked (external) &nbsp;·&nbsp;
`[x]` done (kept here only as a tombstone for context) &nbsp;·&nbsp;
`[x] moot` (tombstone — ask no longer applies; canonical example: §6.4).

*§ IDs are stable across cleanup cycles; numeric gaps reflect completed work — see
[`Recently Landed`](#recently-landed-audit-trail). New contributors: do not renumber.*

---

## Recently Landed (Audit Trail)

*Kept here for historical context previously tracked in TASKS.md.*

- `7e7a41a`: **Historic-comment cleanup:** Removed historic ticket breadcrumbs from doc-comments + prose across 30 files, replaced `pre-O.9b` → `legacy per-frame` naming, and silenced `clippy::doc_lazy_continuation` crate-wide.
- `a321b94` / `5a77b1c`: **Docs & Workspace consolidation:** Dropped deprecated `web/` shell, consolidated the pipeline, deleted `TASKS.md` (making `ROADMAP.md` the sole tracker), and introduced `knowledge.md` for agent contexts.
- **T.8 / T.7:** Added dedicated Display Aspect Ratio (PAR 4:3) byte in the container header and auto-rescale logic for zoomed DOS captures.
- **O.9b:** **GOP-block consolidation:** Wire format collapsed to one `GopBlock` per GOP; audio consolidated into one continuous FLAC stream per GOP. Reader migrated to `read_container_block` dispatch.
- **[current]:** **Default GOP size changed to 500 frames:** Previously the default keyframe interval was `round(10 × fps)` (~600 at 60 fps, ~500 at 50 fps). Now a fixed 500 frames regardless of framerate. Users can still override via `--keyframe-interval N`. Added to `GOP_SIZES` benchmark array so the new default is benchmarked alongside existing values.
- `[current]`: **zlib_level plumbing + dead-encoder fix + batch-script parallelism + --kf50 GOP variants + Opus audio:**
  - Plumbed `--zlib-level` CLI flag through `run_encode_dispatch` to all three encode paths (streaming, flat mode 0, flat mode 1) — was previously hardcoded to `0` (ignored).
  - Fixed dead encoder in `encode_one_gop`: a shadowed first `ZmbzEncoder` (with `set_zlib_level`) was immediately overwritten by a second encoder (without it); now a single encoder with both `set_zstd_level` + `set_zlib_level`.
  - Added `enc.set_zlib_level(w_zlib)` to `write_zmbc_reencode` worker threads — previously only `set_zstd_level` was called.
  - Fixed `max_jobs=1` → `$(nproc)` in `scripts/zmbc-encode.sh` — 4 jobs (2 inputs × 2 modes) were serialized to 8 min wall-clock; now run in parallel.
  - Added `--kf50` opt-in flag for 50-frame GOP variants (`stem-m0-kf50.zmbc` / `stem-m1-kf50.zmbc`), with `kfi_override` arg on `encode_job` for per-job keyframe interval override.
  - Added `--opus` / `--opus-bitrate` / `--audio-codec` flags for Opus audio encoding (WAV intermediate → ffmpeg libopus @ configurable bitrate).
  - Added `--zstd-level` / `--zlib-level` flags to `scripts/zmbc-encode.sh` (pass-through to the encoder binary).
  - Added `GopStat::audio_compressed_bytes` field for per-GOP audio size in reports.
  - Fixed `info_row` stem parsing regex to handle `-m0-kf50` and `-m1-opus` naming patterns.
  - Fixed 2 pre-existing clippy warnings (`too_many_arguments` on `splice_gop_atomic_audio`, `saturating_sub` in report.rs).

- `[current]:` **Batch verify + e2e verify-all test:** Added `scripts/zmbc-encode.sh verify` with `--dir` flag, default `avi-zmbc/` scan, and aggregated summary. Created `e2e_verify_all_fixtures.rs` (`#[ignore]`-gated) — runs `verify` on every `.zmbc` in `avi-zmbc/` and panics if any fails. Removed `scratch_pal8/` (development detritus with corrupt headers from a pal8 encoder bug).
- `aeed460`: **§6.0 large-fixture pre-push guard:** Added `scripts/large-fixture-guard.sh` (50 MiB hard threshold via `git cat-file -e + cat-file -s`, scoped to `origin/main` with `--diff-filter=d`) + `zmbc-encoder/tests/large_fixture_guard.rs` (6-case integration suite covering pure-deletion, oversize-add, rename, exactly-at-threshold, one-byte-over-threshold, and empty-diff). Wired into `.pre-commit-config.yaml` as a `pre-push` hook.
- `4aa3f80`: **§6.0 large-fixture guard test-suite expansion:** Renamed and split the deletion test for test-name honesty + added 3 edge-case tests (`rename_of_oversize_file_is_rejected`, `exactly_at_threshold_passes`, `one_byte_over_threshold_rejected`) + fixed a regression where `empty_diff_passes_cleanly` had lost its `#[test]` attribute (latent dead code).
- `4af90c9`: **§3.3 audio PCM bit-exact-per-frame verification:** Extended `e2e_lossless_round_trip.rs` so the audio PCM comparator now extracts source PCM at the source's native bit depth (s16le/s24le/s32le via ffmpeg `pcm_s{depth}le`), decode-side claxon `i32` samples are serialised at the matching depth, and the per-frame byte slice is computed via `cumulative_samples(n+1) - cumulative_samples(n)` lockstep. Closes §3.3's audio row.
- `a1e4839`: **§3.3 RGB888 24-bit codec coverage:** Added a `bgr24_testsrc_long_fixture.mkv` FixtureSpec row (`pix_fmt: "bgr24"`, `PixelFormat::Rgb888`, modes 0/1) to `e2e_lossless_round_trip.rs` + a `rgba_to_bgr24` inverse-map helper (byte-symmetric with `planarize_pixels` / `deplanarize_pixels`) + made `inverse_map_rgba` exhaustive over the closed `PixelFormat` enum. `scripts/zmbv-gen-fixtures.sh` gained a `pix_fmt == "bgr24"` branch (rawvideo in matroska with `-allow_raw_vfw 1`, 0.6 s duration to stay under the §6.0 50 MiB pre-push guard; the libavcodec zmbv encoder only supports 8/15/16/32 bpp and silently pads 24-bit to 32-bit). The test's `clip_first_n_frames` also gained `-allow_raw_vfw 1` so the rawvideo-in-mkv stream-copy of the fixture into the test's intermediate `clipped_…mkv` succeeds. Closes §3.3's RGB888 row.
- `[current]`: **§3.3 per-pixel VFR coverage + xtal_004 fixture-extend (closes §3.3):** Added 3 new `E2E_FIXTURES` rows (`pal8_vfr_testsrc` / `rgb555_vfr_testsrc` / `rgb888_vfr_testsrc` at 5012/100 fps) plus an `xtal_004_long_fixture.mkv` row (XRGB8888 / bgr0). `scripts/zmbv-gen-fixtures.sh` gained a 6th `mode_flag` field on `CUSTOM_SOURCES` (`""` = standard 60+60 s zmbv pass-through, `"short"` = 0.6 s flat ~30-frame SHORT-mode for per-pixel VFR fixtures) with a `generate_short_vfr_fixture` branch pattern that routes bgr24 → `rawvideo + -allow_raw_vfw 1` and pal8 / rgb555le → intra-only zmbv SHORT; the script also auto-extends xtal_004 in-place via `tpad=stop_mode=clone:stop_duration=0.1` re-encode whenever the fixture has fewer than 30 frames (zmbv is intra-only so cloned tail frames are valid I-frames). Doc-matrix table in `e2e_lossless_round_trip.rs` updated so the prose strictly matches the literal `E2E_FIXTURES` rows (the prior `EU 17369/249, 23549/336` aspirational mentions are removed); ROADMAP §3.3 status moved from `[ ] partial` → `[x] done`.
- `[current]`: **Audit 2026-07-14 (volume pass 2) — closes §4.2, §6.12, §6.14; §6.13 deferred:** §4.2 was originally grouped under "hardware-blocked" pre-§3.3 — lifted to `[x] done` (software-verified via the existing `e2e_lossless_round_trip.rs` byte-for-byte fixture-matrix — 13 scenarios across 5 pixel formats, 2 modes, K=1 + K=600, per-frame audio PCM lockstep). §6.12 doc-drift fixed: `AudioEngine` ring-buffer cap noted as `~10 s` in the struct and `buffer_cap` field doc-comments (matches `buffer_cap = final_rate × channels × 10` from `init_audio_output`, bumped in `4319a66`). §6.14 landed end-to-end: `Ctrl+↑/↓` (±10%, auto-enables audio) wired through a new `PlayerApp::adjust_volume(delta)` helper; OSD `audio=` line now reads `audio={codec} vol={NN}% {suffix} {sample_rate}Hz` with `(M)` / `(zero)` / empty suffix; audio toolbar button promoted to a 3-state icon (🔇 muted / 🔈 on-but-silent in dim grey / 🔊 normal) via `egui::RichText` color, replacing the prior binary mute-only state. §6.13 reviewed and explicitly deferred (211 `eprintln!` sites × 5 crates — scope-of-migration decision deferred until the player gains a proper release workflow).

---

- `d930d37` / `f7d2532`: **§6.18 detect_zoom audit closure:** The `detect_zoom(width, height)` helper in `zmbc-encoder/src/main.rs` was previously rescaling 640×400 → 320×200 because it matched (640, 400) as a 2× zoom of (320, 200) before checking that (640, 400) is itself a native DOS resolution — silently corrupting the XRGB8888 (xtal_004) e2e fixture on every frame. The fix landed in `cecea33`; the audit gap is now closed by a dedicated `#[cfg(test)] mod detect_zoom_tests` block with 7 named cases (5 audit-spec + 2 added for the (320, 240) / (360, 240) DOS_RES gaps), each pinning the exact-match-first ordering so the regression can't return. ROADMAP §6.18 status flipped `[ ] open` → `[x] closed` with a one-line footnote citing `d930d37` so future greps for the older "§6.16 detect_zoom" label land there; the bullet renumbering landed in `1afe8fd` (encode-report V2 + wasm-encoder additions inserted above it). The `docs:` commit was force-amended through `f1e06ae` → `d5f6543` → `4ad5390` — prek `check-doc-drift` ✓ on every amend.

- `[current]:` **§6.35 Optimisation V1 (`SETTINGS_INHERIT_PREV` carry-forward) — removed entirely (2026-07-16):**
  User-directed removal of the `SETTINGS_INHERIT_PREV` carry-forward
  optimisation from `docs/ROADMAP.md` §6.35. Rationale: reader-side
  carry-forward forces tracking `last_resolved_per_gop` across prior
  GOPs, requiring a linear walk GOP 0 → i before any S_I_P-emitting
  GOP can be decoded — which breaks random-access seek. Bit-flag
  rejected wholesale: no flag on the GOP lead-in flags byte, no
  encoder mode that emits S_I_P, no reader carry-forward state. The
  32-byte GOP lead-in keeps `gop_width(2) + gop_height(2) +
  gop_par(1)` inline always. Bit 1 (`0x02`) of the GOP lead-in flags
  byte remains FREE. No code change today (the prior draft
  reader-side implementation had already been reverted to HEAD in
  the previous audit pass).
- `[current]:` **§6.11 web-player dedup landed:** Extracted `AudioPlayer` class → zmbc-web-player-shared/src/audio.ts, `escapeHtml` → zmbc-web-player-shared/src/dom.ts, `gopAudioOffset` (free function taking explicit `HeaderInfo`) → zmbc-web-player-shared/src/audio-sync.ts. Updated shared `package.json` exports map. Dropped inline copies from zmbc-web-player-simple/src/player.ts, zmbc-web-player/src/watch.ts, and zmbc-web-player/src/browse.ts. Confirmed renderer.ts / shaders.ts / decoder.ts were already the single source of truth (no action needed on those). Post-dedup, every previously-duplicated symbol lives in exactly one location. tsc --noEmit clean across all three packages; vitest passes (zmbc-web-player-simple's decoder.test.ts).
- `[current]:` **Format audit — header reorder (2026-07-16, `563ef95` / `4eace21`):**
  Moved `AudioBitsPerSample` from `0x1F` to `0x0E` (right after `AudioChannels`),
  grouping all four audio fields contiguously at `0x0C`–`0x0F`. `AudioSampleRate`
  shifted to `0x0F`, framerate fields to `0x13`/`0x17`, `FrameCount` to `0x1B`,
  `Flags` to `0x1F`. `DisplayAspectRatio` and `MetadataSize` unchanged at
  `0x20`/`0x21`; header still 40 bytes. Hardcoded offsets updated in
  `footer_tracker.rs` (`0x1A`→`0x1B`, `0x1E`→`0x1F`), `streaming.rs`,
  `zmbc-server/src/lib.rs`. Stale "27-byte"/"29-byte" lead-in comments corrected
  to "32-byte" across `footer.rs`, `reader.rs`, `seekable.rs`, `frame.rs`.
  `FORMAT.md` Mermaid diagram + field table updated; reserved bytes corrected
  7→3. Conformance vectors regenerated. 24 test suites pass, clippy clean.

## 3. Test gaps — Code-review findings not yet exercised

## 4. Blocked on hardware — Validation (Phase 1.5)

**§4.2** moved to [x] done — software-verified via §3.3's
`e2e_lossless_round_trip.rs` (13 fixtures × 2 modes × 5+ pixel formats
× per-frame pixel-exact diff against ffmpeg reference dumps). The
original prose grouped §4.1 + §4.2 under "hardware blocked"
pre-§3.3; lifted in audit 2026-07-14 once the round-trip coverage was
confirmed to satisfy the byte-for-byte check in software without
needing manual human-eye inspection.

### 4.1 Zero screen tearing, no interleaving artifacts, no timing drift over 5+ minute playback

**Status:** [~] blocked on physical playback hardware + reference
captures on local disk. R.1, R.8 (lockstep audio math via
`cumulative_samples()`), and R.9 are resolved — re-encode pipeline +
clock math + audio fix remain installed. Only this human-eye +
capture-card visual check remains outstanding.

---

## 5. Blocked on accounts — Cloudflare deployment (Phase 3.3)

**Status:** [~] blocked on Cloudflare accounts + domain + R2 bucket

### 5.1 Configure Cloudflare Pages for static site hosting
### 5.2 Set up Cloudflare R2 bucket for `.zmbc` assets
### 5.3 Wire range-request support (CORS, `Range` headers) on R2
### 5.4 Deploy and validate end-to-end — load `.zmbc` from R2 → Wasm decode → WebGL render

The web-player pipeline is shipped but the live deployment
(`zmbc-web-player-simple/` → Cloudflare Pages) is gated on accounts.
Cross-referenced in [`ARCHITECTURE.md` §8.6](../ARCHITECTURE.md#86-cloudflare-deployment-phase-33).

---

## 6. Nice-to-have

**Status:** [ ] open
Gated on no external resources; pick up as time permits.

### 6.11 Web player code deduplication

**Status:** [x] — Priority: Medium

`zmbc-web-player-simple/src/decoder.ts` and
`zmbc-web-player/src/decoder.ts` are near-identical copies (~600 lines
each).  The browse player was scaffolded to reuse the simple player's
decoder but ended up forking it.  The two should share a single
`decoder.ts` via a workspace package or a symlink so fixes (e.g.,
`lastAudio` plumbing in the audio-sync changeset) don't need to be
applied twice.  Also affects `renderer.ts` and `shaders.ts`.


**Resolution (2026-07-16):** Audit confirmed `renderer.ts` / `shaders.ts` / `decoder.ts` are NOT duplicated outside `zmbc-web-player-shared/` — they have been the single source of truth since the monolith split. The actual remaining duplication was a smaller set: the `AudioPlayer` class (defined byte-near-identically in both `zmbc-web-player-simple/src/player.ts` and `zmbc-web-player/src/watch.ts`), the `escapeHtml` helper (in `zmbc-web-player/src/{watch,browse}.ts`), and the `gopAudioOffset` private method (on `Player` and `WatchApp`). Surgical extraction landed in:
- `zmbc-web-player-shared/src/audio.ts` — `export class AudioPlayer` (verbatim from `player.ts`, with §6.11 dedup rustdoc).
- `zmbc-web-player-shared/src/dom.ts` — `export function escapeHtml`.
- `zmbc-web-player-shared/src/audio-sync.ts` — `export function gopAudioOffset(frame, gopStart, header)` as a free function (was previously an instance method using `this.header!`).
- `zmbc-web-player-shared/package.json` `exports` map gained `./audio`, `./dom`, `./audio-sync`.
- `zmbc-web-player-simple/src/player.ts` lost its inline `AudioPlayer` class + `gopAudioOffset` method.
- `zmbc-web-player/src/watch.ts` lost its inline `AudioPlayer` + `gopAudioOffset` + `escapeHtml`.
- `zmbc-web-player/src/browse.ts` lost its inline `escapeHtml`.

Post-dedup, every duplicated symbol lives in exactly one location in `zmbc-web-player-shared/src/`. `tsc --noEmit` clean across all three packages; vitest passes (`zmbc-web-player-simple`'s `decoder.test.ts`). `Player.playLoop()` vs `WatchApp.loop()` are NOT byte-identical (different surrounding UI, different error handling), so the playback loop itself was deliberately left out of scope; a future cleanup could extract a `PlaybackLoop` helper.

### 6.13 Structured logging

**Status:** [ ] open — Priority: Low — reviewed in audit 2026-07-14,
explicitly deferred per user direction. The migration scope (211
`eprintln!` sites across `zmbc-player`, `zmbc-encoder`,
`zmbc-encoder/tests`, `zmbc-core/tests`, `zmbc-inspect`,
`zmbc-server`, plus conformance / pal8 round-trip tests) was
flagged as too wide for the current release; the call remains in the
ROADMAP until the player gains a proper release workflow.

The project uses raw `eprintln!` for all diagnostics.  This is fine
for a CLI tool but makes it hard to filter by severity or redirect
to a file.  When this lands, add a lightweight logging facade
(`log` + `env_logger` or `tracing`).

### 6.17 In-browser wasm encoder website

**Status:** [ ] open — Priority: Low — explicitly deferred per user
direction in 2026-07 audit. **Blocked on ffmpeg-in-wasm** — neither
the project's encoder nor any public `ffmpeg.wasm` fork can ingest the
legacy DOSBox `zmbv` codec in `wasm32-unknown-unknown` today.

Today the encoder (`zmbc-encoder/src/streaming.rs`,
`run_encode_from_video`) shells out to a host-installed `ffmpeg`
binary for the `libavcodec` `zmbv` codec. Without an in-process
ffmpeg-with-`zmbv`, a wasm-browser encoder cannot be more than a
UI shell wrapping a service-side ffmpeg worker — which we already
have via the CLI (`scripts/zmbc-encode.sh pack`), so the incremental
value is small.

**Two paths to unblock:**

1. **A wasm build of ffmpeg with `zmbv` compiled in** — no existing
   fork (`ffmpeg.wasm`, `@ffmpeg/ffmpeg`) ships the legacy `zmbv`
   codec; they target the modern VVC/AV1/Opus surface. The
   `libavcodec` `zmbv` encoder depends on its decoder's state vector
   (stateful LZ77 + zlib, shared with the decoder), so the wasm
   build would need both. Not on a near-term horizon.
2. **A Rust-native re-implementation of `libavcodec/zmbv.c`** — the
   codec is intra-only with a small state vector (~100 bytes for a
   320×200 frame), so it is in principle tractable. `zmbc-core`'s
   `encode_gop_atomic_video` + `ZmbzEncoder` already implement the
   same adaptive LZ77 + block-grid layout that libavcodec emits
   (and are byte-divergent from it, which is documented in
   `zmbc-encoder/src/ffmpeg.rs`); what is MISSING from the
   Rust path is the per-frame opaque-bytes opcode stream that
   libavcodec emits (RLE-encoded block deltas vs. our flat
   byte-equality + INNER_FLAG_SKIP_FRAME §6.15 model — these
   are *not* byte-compatible wire formats). A standalone-Rust
   path would unlock the website without ffmpeg, but is also
   not prioritised.

While this entry stays open, `zmbc-web-player/` and
`zmbc-web-player-simple/` remain decoder-only — users supply
already-packed `.zmbc` files (or fetch them from R2 once §5
ships). The deploy surface (§5 — Cloudflare Pages) is the same
regardless.

**Scope when this eventually un-deferrs:**
- **UI** — file-picker for the source video, progress bar,
  download-deliverable for the resulting `.zmbc` (modelled on
  `zmbc-web-player/`'s existing manifest-driven browse grid).
- **wasm binary** — re-target `zmbc-encoder` for
  `wasm32-unknown-unknown`. Currently host-only:
  `zmbc-encoder/Cargo.toml` lacks the `wasm` feature gating
  and `src/ffmpeg.rs` shells out to a host `ffmpeg` process.
- **Audio path** — per-GOP FLAC byte stream is already
  wasm-portable (`flac = "1.x"` is `wasm-bindgen`-compatible;
  see `zmbc-core`'s existing `wasm` feature gate on `zstd` for
  the same pattern).
- **Container layout** — output `.zmbc` is byte-identical to
  CLI's output, so existing decoder + player paths work
  unchanged for browser-encoded files.

**Cross-references:** §5 (Cloudflare deploy surfaces in
parallel) · §6.9 (`zmbc-web-player` scaffold — decoder-only
companion to this entry) · §6.15 (the
`INNER_FLAG_SKIP_FRAME` bit, which the Rust-native re-encoder
candidate could emit natively; irrelevant if the entry stays on
the ffmpeg-shellout path) · `zmbc-encoder/src/ffmpeg.rs`
(documented byte-level divergence between the Rust encoder and
libavcodec/zmbv.c).

### 6.19 Desktop player: preserve minimal `.zmbc`-only player, build ffmpeg-backed general player

**Status:** [ ] open — Priority: Medium

**Two-phase plan:**

1. **Rename current `zmbc-player/` → `zmbc-player-minimal/`** — the
existing egui/eframe desktop player that only decodes `.zmbc` files via
the Rust-native codec (`zmbc-core`). This serves as a reference
implementation and a minimal testbed for the `.zmbc` format. Its
dependency surface is small: `eframe`/`egui` for UI, `cpal` for audio
output, `claxon` for FLAC decoding, and `zmbc-core` for container
parsing. The workspace `Cargo.toml` and CI scripts need updating to
reflect the rename.

2. **Create a new `zmbc-player/` (or `zmbv-player/`) that uses ffmpeg as
a decoding backend** to support playing any video format — not just
`.zmbc` files, but also MP4, MKV, AVI, MOV, etc. This would make the
desktop player a general-purpose retro-video viewer.

**Two architectural approaches for ffmpeg integration:**

- **Pipe-based (shells out to `ffmpeg` process):** Mirrors how
  `zmbc-encoder` already works (`zmbc-encoder/src/ffmpeg.rs`) — spawn
  `ffmpeg -f rawvideo -pix_fmt rgba ...` as a subprocess and read
  decoded frames from stdout. Simple, reliable, same ffmpeg-bin
  dependency the project already requires. Latency is higher per-frame
  but adequate for VOD playback. Seeking requires restarting the
  ffmpeg process at a new `-ss` position.

- **Library-based (Rust bindings to `libav*`):** Use a crate like
  `ffmpeg-next` (Rust-safe bindings to `libavformat`/`libavcodec`/`libswscale`)
  for in-process decoding without subprocess overhead. Supports frame-accurate
  seeking, direct buffer access, and is a more professional architecture.
  Increases build complexity (needs system `libav*` development headers)
  and may not compile in CI without extra dependencies.

The pipe-based approach is faster to ship and reuses existing
project patterns. The library-based approach is the eventual
desired state.

**What would be reused from the current player:**
- The egui/eframe `PlayerApp` UI shell (toolbar, scrubber, OSD,
  keyboard shortcuts, theme toggle, PNG export, A/B compare)
- The cpal audio output pipeline (replace `claxon` FLAC decode
  with ffmpeg-provided PCM audio)
- The `ui.rs` helpers (PNG writing, layout math)

**What needs new code:**
- An `ffmpeg_decoder.rs` module (or `ffmpeg_pipe.rs`) that wraps
  frame + audio extraction from a generic video file
- A format-agnostic clock/sync layer that works with any
  container's PTS/DTS instead of `.zmbc`'s fixed rational framerate
- Seek support via ffmpeg's `-ss` + `-noaccurate_seek` (pipe) or
  `av_seek_frame` (libav*)

**Interaction with other roadmap items:**
- §6.13 (structured logging) becomes more relevant once the player
  handles arbitrary input formats — diagnostic output from ffmpeg
  should go through a logging facade rather than raw `eprintln!`.
- This entry is independent of §6.17 (wasm encoder) — the decoder
  player targets desktop only, though a future wasm player could
  reuse the same ffmpeg-backed pattern via `ffmpeg.wasm`.
- §6.11 (web player code dedup) is orthogonal — both minimal and
  ffmpeg-backed desktop players share the egui codebase; the web
  players are separate.

**Scope note:** This is a substantial new crate, not a small refactor.
Estimated at 50-100 person-hours for a pipe-based first cut,
significantly more for libav* integration.

### 6.21 Add CONTRIBUTING.md and CODE_OF_CONDUCT.md

**Status:** [ ] open — Priority: Medium — strongly recommended for
public release. The project has no `CONTRIBUTING.md` or
`CODE_OF_CONDUCT.md`. These are standard for GitHub open source
projects and are expected by potential contributors.

**CONTRIBUTING.md should cover:**
- How to set up a development environment (Rust toolchain 1.97.0,
  ffmpeg dependency, Node.js for web players)
- How to run tests (`cargo test --workspace`, npm test)
- How to run lints (`cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --all -- --check`)
- How to build the WASM decoder (`wasm-pack build zmbc-server`)
- Pre-commit setup (`prek install`)
- Pull request workflow and review expectations
- The § ID convention used in ROADMAP.md (do not renumber)
- Link to [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md) and
  [`docs/FORMAT.md`](./FORMAT.md)

**CODE_OF_CONDUCT.md:**
- Adopt the [Contributor Covenant](https://www.contributor-covenant.org/)
  v2.1 (most widely used standard).

### 6.22 Add CHANGELOG.md and define versioning policy

**Status:** [ ] open — Priority: Medium

The project has no `CHANGELOG.md` and all crates are at version
`0.1.0`. Before public release:

**Action:**
- Create `CHANGELOG.md` documenting notable changes per version,
  following [Keep a Changelog](https://keepachangelog.com/) format.
- Define a versioning strategy (e.g., Semantic Versioning 2.0).
  Since the `.zmbc` container format is WIP (Version 1, redefined
  in place per SPEC.md), consider marking the initial crates as
  `0.2.0` or `1.0.0-dev` to signal pre-1.0 stability.
- Bump all workspace crate versions in lockstep for initial release.
- Add a `RELEASE.md` or release section in CONTRIBUTING.md explaining
  the release process.

### 6.26 Refactor zmbc-server/src/lib.rs (WASM bindings monolith)

**Status:** [ ] open — Priority: Medium

The `zmbc-server/src/lib.rs` file is 1,767 lines mixing wasm-bindgen
bindings, the stateful `ZmbcWasmDecoder` struct, streaming decode
logic, range-request handling, and extensive test modules. This
makes it hard to reason about the public API surface and harder to
add new features.

**Action:**
- Split into modules: `bindings.rs` (wasm exports),
  `decoder.rs` (ZmbcWasmDecoder state machine), `stream.rs`
  (range-request / GOP walking), and a `tests/` directory.
- Consider renaming the crate to `zmbc-wasm` for clarity now that
  it's consumed as a wasm-pack target (not a server).

### 6.6 Explore metadata tags

**Status:** [ ] open

Decide whether a small tags block (title, author, capture date) is worth 
the extra bytes. Storage is zstd json before footer.

### 6.7 Store the number of the keyframe to use as screenshot.

**Status:** [ ] open

### 6.30 Add giscus comments to web video gallery

**Status:** [ ] open — Priority: Medium — gated on §5 (Cloudflare
deployment) + §6.9 (browse-and-watch UI being live).

Integrate [giscus](https://giscus.app/) — a comments widget powered by
[GitHub Discussions](https://github.com/features/discussions) — into the
`zmbc-web-player/` watch view so visitors can leave comments on individual
captures without a dedicated backend or database.

**How giscus works:**
- Visitors sign in with GitHub to post comments; replies and reactions use
  the GitHub Discussions API.
- Each capture page maps to a GitHub Discussion via the page pathname (e.g.
  `/watch?url=demo.zmbc` → discussion titled with the capture filename).
- Comments are created automatically by the giscus bot on first interaction.
- No database, no moderation UI — everything lives in the repo's Discussions
  tab.

**Setup requirements:**
1. The GitHub repository must be **public** and have **Discussions enabled**.
2. Install the [giscus GitHub App](https://github.com/apps/giscus) and grant
   it access to the repository.
3. The site must be served over **HTTPS** — GitHub's OAuth flow requires it.
   Cloudflare Pages (§5) provides this out of the box. Local development on
   `localhost` works without HTTPS; remote dev servers may need a tunnel.
4. Configure via [giscus.app](https://giscus.app/) to get the `data-repo-id`,
   `data-category-id`, and mapping parameters.

**Integration steps (`zmbc-web-player/`):**
- Add a `<div id="giscus-comments">` container below the player in the watch
  view template.
- Insert the giscus `<script>` tag (with `data-repo`, `data-repo-id`,
  `data-category-id`, `data-mapping="pathname"`, `data-strict="1"`,
  `data-loading="lazy"`).
- Add CSS styling to match the site's theme (`.giscus`, `.giscus-frame`).
- For the browse-grid landing page, optionally add a per-card comment count
  via the GitHub Discussions search API (informative, not blocking).
- Document the giscus environment variables in a `.env.example` or similar
  so self-hosters can configure their own repo.

**Deliverables:**
- A rendered comment thread under each capture in the watch view.
- Reactions (👍 ❤️ 🎉 etc.) work without page reload.
- No server-side component — purely client-side JS.
- Documented setup in CONTRIBUTING.md for self-hosted deployments.

**Cross-references:** §5 (Cloudflare deploy — giscus is client-side and works
with any static host; no additional infra needed beyond what §5 already
provides) · §6.9 (browse-and-watch web player — the watch view is where the
comment section lives).

### 6.31 Add memory estimation to encoding report

**Status:** [ ] open — Priority: Low — Nice-to-have. **Depends on §6.34 (per-GOP dimensions) + §6.35 (per-GOP framerate + audio params)** for accurate per-GOP memory estimation — see the [REMOVED 2026-07-16] tombstone for the unrelated removed Optimisation V1 sub-section

**Re-engaged 2026-07-16** as the next ROADMAP item, tracked on `feature/section-6-31-per-gop-memory-estimation` (see sub-issues below).


The `pack --report` output currently shows file-space breakdown
(container/video/audio bytes + %) but does not estimate the memory
needed to decode and play the file. A user considering a file for
browser playback on a low-end device or embedded system needs to
know whether the decoder will fit in available RAM.

**Action:**
- Estimate the peak memory usage for decompression + playback based
  on the file's header parameters and GOP structure.
- For v1 files (no bits 2/3/4 set): single estimate from header.
- For v2+ files (any of bits 2/3/4 set): piecewise max-over-GOPs,
  consuming per-GOP fields emitted by §6.34 (`gop_width`,
  `gop_height`, `gop_par`) and §6.35 (`gop_framerate_*`,
  `gop_audio_*`).

**Sub-issues (branch: `feature/section-6-31-per-gop-memory-estimation`):**

- **§6.31.1 — Implement the piecewise-max-over-GOPs memory estimator.**
  Add `zmbc-encoder/src/estimate.rs` exposing
  `pub fn estimate_peak_memory(&Header, &[GopBlock]) -> MemoryReport`.
  Compute piecewise-max-over-GOPs of all §6.31 components per
  `ARCHITECTURE.md §4.1` formula. v1 files (no bits 2/3/4 in HeaderFlags):
  single estimate from header. v2+ files: piecewise-max. Pin
  `pub const ESTIMATOR_VERSION: u32 = 1;` so the report can carry a
  stable version field.

- **§6.31.2 — Wire into `pack --report` output.**
  Add a "**Peak decode memory:** NNNN KiB" line to `pack --report`’s
  post-encode summary block (adjacent to the existing
  container/video/audio breakdown). Tooltips `ⓘ` in the SVG report
  expand the full MemoryReport table. Wire `format_bytes()` to
  `zmbc-encoder/src/report.rs` so the report renderer remains the
  single-source-of-truth for HTML/SVG output.

- **§6.31.3 — e2e fixture for the per-GOP-flag path.**
  Add a new `E2E_FIXTURES` row in
  `zmbc-encoder/tests/e2e_lossless_round_trip.rs` exercising the
  per-GOP-flag path: encode a synthetic clip with
  `FLAG_PER_GOP_FRAMERATE = 0x08` AND `FLAG_PER_GOP_AUDIO = 0x10` set
  (forces per-GOP framerate + audio fields), vary the per-GOP fields
  between GOPs so the piecewise-max returns > header-only estimate,
  assert `estimate_peak_memory` returns the correct piecewise-max, and
  confirm the round-trip is byte-for-byte stable. Tag the row with the
  flag-bit indices for grep disambiguation.

**Components to account for:**

| Component | Formula | Notes |
|---|---|---|
| **Decoder state** | `ZmbzDecoder` struct size + internal scratch buffers | Small (~few KB); can derive from the pixel-format / dimensions. |
| **Keyframe decompress buffer** | `max(keyframe_decompressed)` across GOPs | Explicit field in the GOP lead-in. |
| **GOP video payload** | max `gop_video_compressed` across all GOPs | Compressed stream held in memory during decode. |
| **Decoded frame RGBA** | `max(gop_w × gop_h × 4)` across GOPs, OR `header.w × header.h × 4` for v1 | One full-resolution frame in the front buffer (always resident). |
| **GOP cache front** | `max(gop_w × gop_h × 4 × gop_frame_count)` across GOPs | The front buffer caches one GOP's worth of decoded RGBA frames for O(1) advance. K = `keyframe_interval` or actual max frame_count across GOPs. |
| **GOP cache back** | same as front | Back buffer for double-buffered background decode. Only allocated when a background decode is in flight. |
| **Audio ring buffer** | per-GOP `gop_audio_sample_rate × gop_audio_channels × gop_audio_bits_per_sample / 8 × 10` (10 s cap), max across GOPs | Bounded by `cpal`'s negotiated output rate. For v1: single value from header. |
| **Footer index** | `num_gops × 4` bytes | Small; loaded eagerly by the seekable reader. |

**Output format (add to the report's summary section):**

```
Estimated peak decode memory:
  Per GOP (max-over-GOPs):
    Frame RGBA:          N.N MiB  (gop_w × gop_h × 4)
    GOP cache front:     N.N MiB  (gop_w × gop_h × 4 × gop_frame_count)
    GOP cache back:      N.N MiB  (same, if double-buffer enabled)
    Audio ring buffer:   N.N MiB  (gop_sr × gop_ch × bps × 10s)
    Decoder scratch:     N.N MiB  (keyframe buffer + intermediate)
    ─────────────────────────────
    Worst-GOP total:     N.N MiB  (at gop_idx=N, driver={gop_w×h | gop_frame_count | gop_audio_sr})
  Footer index:          N.N MiB  (num_gops × 4)
  Wasm binary overhead:  ~1-2 MiB (note only, for web player)
  ─────────────────────────────
  Peak:                  N.N MiB
```

For v1 files, replace "Per GOP (max-over-GOPs):" with a single "(v1 uniform — header × keyframe_interval):" line so the format stays valid across both file kinds.

**Implementation notes:**
- The encoder already has access to `keyframe_interval`, GOP counts,
  and all header fields at report-generation time.
- The GOP cache front/back sizes depend on whether the player's
  double-buffer prefetch is enabled. The report should note both
  scenarios (with and without background decode).
- For the web player, the Wasm heap must hold the WASM binary itself
  (~1–2 MiB for `zmbc-core` compiled to wasm) plus the decoder
  state. This is harder to estimate statically and may warrant a
  separate note.- §3.3's existing e2e fixtures with VFR rows at 5012/100 fps
  exercise the read path's per-GOP framerate (i.e. validate that
  `gop_pcm_offsets` resolves to a closed-form under a uniform
  capture). An explicit unit test on `report::build_memory_estimate`
  pins the per-GOP max-over-GOPs selection (the worst-GOP choice
  is stable across `kfi_override` permutations and §3.3's 13
  fixture rows).

**Cross-references:** §6.34 (per-GOP dimensions required for accurate GOP-cache-front term) · §6.35 (per-GOP framerate + audio params required for accurate audio-ring + GOP-cache terms) · §6.33 (decoder-side memory formula in §4.1 ARCHITECTURE.md should agree with encoder-side report) · §4.1 (peak-decoding-memory formula in ARCHITECTURE.md updates piecewise-max).

### 6.32 Produce one-file videos from multi-file captures (`--concat`)

**Status:** [x] — Priority: Medium — **Project goal** (stated in
README, SPEC §1, ARCHITECTURE §1)

Some captures span multiple files (e.g., a multi-part demo recorded
across several `.avi` segments, or a CD-ROM era game split across
discs). The current pipeline treats each file as an independent
`.zmbc` archive — there's no concept of "these three files are
one logical video."

**Committed direction: approach A — encode-time concatenation.**
An earlier revision of this entry recommended approach B (playlist
manifest) because concatenation was blocked on all frames sharing
the header-global `width`/`height`. That blocker was removed by
**§6.34 per-GOP dimensions** (commit `9a772b2`): each GOPBlock now
carries its own `gop_width`/`gop_height`/`gop_par`, so N inputs of
differing resolution can legally coexist in one file. Encode-time
concat solves the problem at the root — one `.zmbc` per logical
video — for every player (desktop, wasm, web) with **zero playback
changes**: no cross-file gapless prefetch, no service-worker
preloading, no playlist chaining.

**Design:**

- CLI: `zmbc-encoder pack --concat a.avi b.avi c.avi -o out.zmbc`
  (or equivalently a repeatable `--from-video`). Inputs are decoded
  and fed sequentially into one GOP stream.
- Each input starts a **new GOP with a forced keyframe** — already
  mandatory at resolution-switch points per §6.34, and it makes
  segment joins seekable for free.
- The footer index and whole-stream CRC-32C are computed over the
  concatenated stream exactly as today; nothing in the wire format
  changes.
- Audio continuity is inherent: the per-GOP FLAC/Opus stream is
  self-contained, so a join at a GOP boundary is gapless, and the
  header's exact rational framerate keeps frame timing drift-free
  across segments.

**Hard validation (fail fast, no silent coercion):** framerate and
audio parameters remain **header-global**, so the encoder MUST probe
every input up front and reject the batch on any mismatch, naming
the offending file and parameter:

- Framerate: exact rational match on `num/den` — NOT float-equal
  (`5012/100` ≠ `50/1`).
- Audio: codec, sample rate, channel count, bit depth must all match.
- Pixel format must match (it is header-global too).

Resampling / format-normalizing mismatched inputs is an explicit
**non-goal for the first cut** — the ffmpeg ingest stage makes it a
possible follow-up if real captures need it.

**Documented alternatives — not planned unless concrete demand:**

- **B. Playlist manifest for the web player** — extend
  `manifest.json` with a `"sequence"` key of ordered `.zmbc` URLs.
  Now positioned as a curation/gallery feature (§6.9 territory),
  not a continuity mechanism.
- **C. Container-level chaining** — a footer pointer to the next
  file's path/URL. Rejected for now: embedded paths/URLs go stale,
  add a parser attack surface, and external playlists (B) cover the
  same need at the right layer.**Cross-references:** §6.34 (per-GOP dimensions — the format change
that unblocked this; landed `9a772b2`) · §5 (Cloudflare deployment
— playlist manifests, if ever needed, are static JSON served
alongside `.zmbc` files) · §6.9 (web player browse-and-watch —
where a sequence/playlist UI would live) · §6.11 (web player code
dedup — any playlist feature belongs in the shared decoder, not
duplicated).

**Resolution (2026-07-16):** CLI repeatable `--from-video`
(`cli.rs::Commands::Pack::from_video: Vec<String>` + repeatable
clap `Vec<String>` arg) plumbs N inputs through the streaming
encoder (`streaming.rs::run_encode_from_video(video_paths:
&[String], …)`). All N inputs are `ffprobe`'d upfront and passed
to `main.rs::pub(crate) fn validate_concat_inputs(
  probes: &[crate::ffmpeg::VideoProbe],
  input_paths: &[String],
) -> Result<(), String>` for exact-rational framerate + pixel
format + audio (codec/rate/channels, when present) hard
validation per the rules above — errors name the offending input
by 1-based index AND file path so the user fixes the right source.
The per-video streaming loop spawns one ffmpeg pipe per input and
the per-frame accumulator flows naturally across input boundaries;
each input boundary forces a new keyframe GOP (the first frame of
each GOP is always a keyframe in the ZMBZ codec), so the per-GOP
FLAC/Opus stream self-bounds at every input boundary and the
encoded `.zmbc` is gap-free. Test coverage landed in two layers:

- 12 unit tests in `zmbc-encoder/src/main.rs`'s
  `#[cfg(test)] mod validate_concat_tests` (table-driven; no
  ffmpeg dependency — synthetic `VideoProbe`s constructed
  directly in-Rust). Covers both the success axes (empty + 1- +
  2-element slices, identical probes) and every individual
  rejection axis (pixel format, framerate num + den as separate
  branches, ambiguous rational collapser `50/1` vs `5012/100`,
  has_audio, audio sample rate, audio channels, audio codec), plus
  a 3-input batch mismatch-at-second-input case (asserts the
  1-based 1/2/3 index naming) and an internal-invariant violation
  test (`probes.len() != input_paths.len()`).
- 3 e2e tests in `zmbc-encoder/tests/e2e_concat_multi_input.rs`
  gated on `ffmpeg` + `ffprobe` + `cargo` availability via the
  same pattern as the other `tests/e2e_*.rs` files: a happy path
  (`frame_count = a.frames + b.frames` for two compatible clips),
  a framerate-mismatch reject (`bin exits non-zero, stderr
  contains "framerate"`), and a pixel-format-mismatch reject
  (`bin exits non-zero, stderr contains "pixel format"`).

**Limitations vs. the bullet above:**

- **Audio bit depth is NOT validated.** `VideoProbe` doesn't carry
  an `audio_bits_per_sample` field today (audio bit depth is
  sourced from the FLAC/Opus STREAMINFO inside
  `extract_per_frame_flac`, not from ffprobe's stream listing),
  so a 16-bit ↔ 24-bit batch slips through this validator
  silently. `validate_concat_inputs`'s doc-comment calls this gap
  out. Follow-up: extend `VideoProbe` with
  `audio_bits_per_sample: Option<u8>`, populate it in
  `ffprobe_video`, and add a `audio_bits_per_sample` branch to
  `validate_concat_inputs`.
- **Resolution mismatch is also covered by `validate_concat_inputs`.**
  Width/height are V1-header-global (the 40-byte header stores one width/height which V1 readers treat as authoritative; §6.34's per-GOP `gop_width` / `gop_height` are emitted alongside every GOP but ignored by V1 decoders),
  so a 320×200 vs 640×400 batch is rejected with a `dimensions`
  stderr line. Two unit tests cover each axis
  (`width_mismatch_rejects`, `height_mismatch_rejects`).

`zmbc-encoder/src/streaming.rs`'s module-level docs collapsed the
duplicated `1. **Probe + palette**` numbered list into a clean
1-5 sequence while pointing new readers at `validate_concat_inputs`.
Wire format unchanged: concat is a runtime concern, not a parser
change — the header still stamps a single width/height/
framerate/audio block, the per-GOP index still serves one byte
per GOP, and the whole-stream CRC-32C covers `header ++ every
GopBlock` exactly as it does today.

### 6.33 Audit streaming decode path: verify frame-by-frame, not bulk-GOP decompress into memory

**Status:** [ ] open — Priority: High — Audio + video + cache audit complete; Wasm full-file clone is the remaining concern

**Audit completed 2026-07-16.** All four decode targets verified.

**Audit findings:**

| Area | File(s) | Finding |
|---|---|---|
| **Video decode** | `zmbc-core/src/decode.rs` (`decode_gop_atomic`) | ✅ **Verified.** The entire GOP video payload is decompressed once into a single `Vec<u8>` (bounded by `gop_video_uncompressed` from the lead-in), then walked frame-by-frame. Each frame's RGBA is produced from the shared `prev_frame` buffer via `raw_to_rgba()`. The output `Vec<DecodedFrame>` accumulates N frames of RGBA — this is intentional and bounded by GOP parameter choice (keyframe_interval). No duplicate per-frame allocations. |
| **Audio decode (FLAC)** | `zmbc-player/src/audio.rs` (`new_flac`) | ✅ **Fixed** (2026-07-16) — `split_off` instead of `to_vec`; peak ~1× GOP PCM. |
| **Audio decode (Opus)** | `zmbc-player/src/audio.rs` (`new_opus`) | ✅ **Fixed** (2026-07-16) — same `split_off` pattern. |
| **Audio decode (PCM)** | `zmbc-player/src/audio.rs` (`new_pcm`) | ✅ Already fine — walks payload slices directly. |
| **GOP cache** | `zmbc-player/src/cache.rs` | ✅ **Verified.** Double-buffered (front + back), at most 2 GOPs in memory simultaneously. `invalidate()` clears both on seek/retreat/loop-wrap. Background decode thread clones the compressed payload + creates a fresh decoder + calls `decode_gop_atomic()`; the compressed clone and decompressed body are dropped when the thread completes. Peak during GOP transition: front buffer RGBA + back buffer RGBA + back thread's temp allocations (compressed payload clone + decompressed GOP body). For 500-frame GOPs at 640×400×4 (RGBA) = ~512 MiB per buffer × 2 = ~1 GiB peak — bounded but large. |
| **Wasm decoder** | `zmbc-server/src/lib.rs` (`ZmbcWasmDecoder`) | ⚠️ **Identified concern.** The `new()` constructor clones the full `.zmbc` file into `buffer: Option<Vec<u8>>` — entire file held in wasm heap for the decoder's lifetime. For typical demoscene captures (few MB to tens of MB) this is fine. For larger captures on constrained devices (mobile browser with 128–256 MiB wasm heap), the streaming path exists: `newStreaming()` stores only header + footer index (no file buffer), and each `decodeFrameBlock()` call processes one block at a time. The seek-and-replay path walks GOPs sequentially, only holding the current block's data. **The web player should default to the streaming path** for robustness on constrained devices. |
| **Seekable reader** | `zmbc-core/src/seekable.rs` | ✅ **Verified.** No data retained between calls. `next_frame()` reads one block from disk and returns it — the caller owns the data. `seek_to_frame()` seeks, reads one GOP, decodes it, and returns the target frame — temporaries dropped after return. `gop_stats()` reads only 32-byte lead-ins per GOP (not full blocks) — cheap and stateless. The `new()` constructor's CRC walk reads every block sequentially but only computes running CRC — it does not retain block data. |

**Remaining concerns:**

1. **Wasm `new()` full-file clone** — The non-streaming Wasm decoder holds the entire `.zmbc` file in wasm memory. For captures exceeding the browser's wasm heap limit, this will OOM. **Mitigation:** The streaming `newStreaming()` + `decodeFrameBlock()` API already exists and should be the default for the web player. The desktop player (`zmbc-player/`) is unaffected — it uses `SeekableZmbcReader` which reads from disk on demand.

2. **GOP cache sizing for ultra-long GOPs** — `K=500` at 640×400×4 (RGBA) = ~512 MiB for the front buffer alone, ~1 GiB peak with back buffer during transitions. This is bounded by GOP parameter choice (keyframe_interval) and only applies to the desktop player (the wasm streaming path doesn't use the double-buffer cache). For very large GOPs on memory-constrained desktops, consider reducing `--keyframe-interval`.

**Acceptance criteria:**
- [x] ~~Verify no full-GOP + per-frame simultaneous allocation~~ — Audio fixed (`split_off`); video (`decode_gop_atomic`) was always frame-by-frame within the single decompressed buffer.
- [x] Document peak memory formula in `docs/ARCHITECTURE.md` §4.1.
- [x] Audit video decode, GOP cache, seekable reader, and Wasm decoder — all verified, findings above.
- [ ] Default the web player to streaming path (`newStreaming` + `decodeFrameBlock`) to avoid full-file clone on constrained devices.
- [ ] Test with a deliberately large GOP (e.g. K=1000 at 640×400) on a 2 GiB RAM machine — confirm no OOM, and that the memory-budget assertion (below) fires cleanly.
- [ ] Add a memory-budget assertion (optional, gated behind a feature flag) that warns when a GOP's decoded size exceeds a configurable threshold.

**Cross-references:** §6.31 (memory estimation for encoding reports — complementary: the report estimates from the encoder side; this audit verifies the decoder side) · §6.19 (ffmpeg-backed general player — would need the same audit for its decode path) · §6.26 (wasm decoder refactor — the wasm path is the most memory-constrained target).

---

---

## 7. Cross-references — How this file relates to the rest

| Doc | What it covers | Where to look for open items |
|---|---|---|
| **This file (`ROADMAP.md`)** | Forward-looking work and point-in-time task history — priority-ordered for triage. | You are here. |
| [`README.md`](../README.md) | Newcomer-facing overview + install + run. | No mirrored issue list — the README's Status section links here for open/blocked items and to `CHANGELOG.md` for landed work. |
| [`ARCHITECTURE.md`](../ARCHITECTURE.md) | Engineer-onboarding design doc. | §8 "Open architectural issues" — see [`Recently Landed`](#recently-landed-audit-trail) for the resolved-and-removed §0/§1 entries. |
| [`SPEC.md`](../SPEC.md) | The rules + the requirements. | §3 / §4.1 wording fix landed in commit `223b17c`. |
| [`docs/FORMAT.md`](./FORMAT.md) | Byte-by-byte container spec. | §6 (max-dim rule, commit `2111bc5`) + the "pass-through" wording fix (commit `223b17c`; git log 223b17c --oneline). |

## Format Constants Reference

The `.zmbc` container (Version 1) uses: 40-byte header with ZMBC magic,
max dimension 8192 pixels, 32-byte GOP lead-in (47-byte with §6.35 `GopTimeAudio`),
16-byte trailer.
