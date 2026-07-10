# ARCHITECTURE — zmbv.tv

> The single picture of how the system hangs together. Aimed at engineers
> onboarding. For the wire-format byte-by-byte details see
> [`docs/FORMAT.md`](docs/FORMAT.md); for the rules / requirements see
> [`SPEC.md`](SPEC.md); for the live point-in-time task list see
> [`TASKS.md`](TASKS.md); for the project intro see [`README.md`](README.md).

---

## 1. What we're building, and what we're not

`zmbv.tv` is a **1:1-pixel preservation playback** pipeline for legacy
demoscene captures (MS-DOS, Amiga, arcade). The architecture decision tree
starts from one question: **"can this capture round-trip through a standard
container without losing information?"** When the answer is no (and for
50.12 Hz / `pal8` / `RGB555` it almost always is), we ship our own.

The architecture is intentionally narrow:

| We DO | We DO NOT |
|---|---|
| A workspace of small native Rust crates + one wasm crate | Churn media into a different format on the way through |
| A self-describing 32-byte container header | Make the consumer pass `bpp` / `framerate` as out-of-band args |
| An exact rational framerate (`num`/`den`, never decimal) | Quantize `5012/100` to `50.000` and cause cumulative drift |
| A per-GOP continuous FLAC audio stream inline in the GOPBlock | Store audio and video in independent tracks and rely on the consumer to interpolate |
| A CRC-32C per GOP + a whole-stream CRC-32C | Trust TCP / TLS / external `.sha256` sidecars for integrity |
| A seekable footer index for range-request streaming | Charge consumers a full-file download |
| Range-request streaming in the browser player | Run a server at point of decode |
| Native Rust + `wasm-bindgen` for the web player | Ship a Matroska / EBML parser to Wasm |

The non-goals list is part of the architecture — by rejecting chroma
subsampling, predicted-B frames, multi-track audio, real-time streaming,
and HW-accelerated decode, the binary stays small, the rule set stays
pedestrian, and the user's captures stay bit-identical every time.

---

## 2. The two codec stacks (intentional, not a bug)

The most important architectural fact about this project is that **two
different codecs live in it** and they are NEVER to be confused:

### 2.1 `zbmv` — the legacy DOSBox codec (decode-only here)

- Lives in **`zmbc-inspect/src/zmbv.rs`** — recovered from the pre-rename
  `zmbv-inspect` commit `f623abb~10`.
- Stateful across a stream: one **continuous zlib inflate window**,
  flushed at each frame boundary with `Z_SYNC_FLUSH`, reset only on a
  keyframe.
- Delta frame = motion-vector table (raster block order) + XOR diffs of
  the per-block bytes.
- Used as the DOSBox / FFmpeg ZMBV bitstream carried inside legacy `.avi`
  captures (mounted with the fourcc `ZMBV` inside the RIFF `movi` list).
- The codebase only consumes it: decode-only, for inspection + verification
  that a legacy capture still decodes.
- **We do not re-encode it** into the new container (see §2.2). It would
  violate state-isolation rules to put a stateful-zlib bitstream inside
  a stateless-frame container.### 2.2 `zmbz` — the new planar+zstd codec (encode + decode)

- Lives in **`zmbv-core/src/{decode.rs, encode.rs}`** as `ZmbvDecoder` / `ZmbvEncoder`. Externally visible as **`ZmbzDecoder` / `ZmbzEncoder`** via `pub use decode::ZmbvDecoder as ZmbzDecoder;` and `pub use encode::ZmbvEncoder as ZmbzEncoder;` (`zmbv-core/src/lib.rs:42-43`). The historical `Zmbv*` prefix on the new codec's underlying type is itself a naming-audit problem (the legacy-codec prefix ends up on the new codec's primary type); see §8.4 for the resolution path. **There is no `Zmbc*` alias for the codec types** — only the container types `ZmbzHeader` / `ZmbzReader` carry the symmetric re-export (`ZmbcHeader` / `ZmbcReader`).
- The "z" stands for "planar+zstd" but the codec spec is actually more
  general: each frame is **independently compressed** (no cross-frame
  zlib / zstd state), with optional zlib or zstd per frame as marked in
  the container header.
- Keyframe body for byte-per-channel pixel formats (RGB888 / XRGB8888 /
  pal8) is **planar** with optional PNG-Sub pre-filter; delta frames
  carry block-grid deltas (`SKIP` / `MOTION_VECTOR` / `XOR_DELTA` / `RAW`)
  — see `docs/FORMAT.md` §Inner Video Bitstream.
- This is the only codec that ever lives **inside** a `.zmbc` frame
  block's video payload.
- The encoder + decoder live in `zmbv-core` so the wasm build gets them
  for free.

### 2.3 The split's implications

- A decoder for the new codec **cannot** decode a DOSBox
  `b"ZMBV"` fourcc'd chunk; it will error on the very first byte.
- A decoder for the legacy codec **cannot** decode a `.zmbc` video
  payload; it will error on the very first byte.
- Any tool that claims "real ZMBV" / "DOSBox ZMBV" / "private dialect"
  must use the matching decoder, or it is by definition wrong.
- `zmbc-inspect`'s `avi` subcommand selects the legacy decoder
  automatically based on the AVI fourcc; its `zmbc` subcommand selects
  the new decoder based on the `.zmbc` magic. There is **no** code path
  that crosses them — the boundary is a hard switch.

---

## 3. Workspace + crate graph

```
                        (docs)
                docs/FORMAT.md  SPEC.md  TASKS.md
                        │         │        │
                        ▼         ▼        ▼
┌─────────────────────────────────────────────────────────────┐
│                       zmbv-core                              │
│   - Header / FrameBlock / Footer index                       │
│   - ZmbzDecoder  ZmbzEncoder   (new planar+zstd codec)       │
│   - SeekableZmbcReader (random access over footer index)     │
│   - Wasm-friendly: zstd crate pulled with the `wasm` feature │
└─────────────────────────────────────────────────────────────┘
                ┌────────────┬─────────────┬──────────────┐
                ▼            ▼             ▼              ▼
        zmbc-encoder   zmbc-player    zmbc-server     zmbc-inspect
        (native CLI)  (egui native)  (wasm-bindgen)  (native CLI)

└── zmbc-inspect/src/zmbv.rs   (submodule of zmbc-inspect — NOT a separate
                                crate; recovered from pre-rename commit
                                f623abb~10; used only by the `avi` and
                                `compare` subcommands; uses the legacy
                                stateful zlib inflate + MV+XOR surface)
```

Per-crate one-liner, in build-dependency order:

| Crate | Outputs | Purpose |
|---|---|---|
| `zmbv-core` | (library) | The only crate both web and native binaries depend on. Owns the `.zmbc` container header / frame / footer / index types, the ZmbzDecoder + ZmbzEncoder (new planar+zstd codec), and a `SeekableZmbcReader` for index-based random access. The `zstd` dep gets the `wasm` feature on so this crate compiles unmodified for `wasm32-unknown-unknown`. |
| `zmbc-encoder` | native CLI binary | `pack` (source video → `.zmbc`) + `info` (header + frame count + footer dump + integrity check). Shells out to `ffmpeg` / `ffprobe` for source demux / probe / decode; does the new-codec re-encode + per-GOP FLAC encoding in-process (no `flac` binary required). |
| `zmbc-player` | native `egui` / `eframe` binary | Desktop viewer. 1:1 nearest-neighbor texture blitter, hot-keys M / O / B / T / P, ±10 page-step, `ZMBC_PLAYER_SCREENSHOT=1` headless backdoor. Drives `SeekableZmbcReader` for fast seek; cpal for PCM output; claxon for FLAC decode. |
| `zmbc-server` | `.wasm` (via `wasm-pack`) | `wasm-bindgen` bindings exposing a stateful `ZmbcWasmDecoder` (keeps `ZmbzDecoder` warm across calls). Consumers (the Vite + TypeScript web shell in `zmbc-web-player/`) range-request the trailer + index + per-frame blocks and feed them to the decoder. |
| `zmbc-inspect` | native CLI binary | Multiformat analyzer. Three subcommands: `zmbc` (modern) → `SeekableZmbcReader` + `ZmbzDecoder` + snapshot HTML; `avi` (legacy) → `avi::AviReader` + `zmbv::Decoder` + motion-overlay HTML; `compare` (both) → side-by-side HTML with a top-of-page diff table. The only crate that holds the legacy zmbv decoder, in `src/zmbv.rs`. |

---

## 4. The `.zmbc` container at the architecture level

A `.zmbc` file is a **flat-binary stream**: 32-byte header, then a
sequence of `GOPBlock`s (one per GOP, each carrying keyframe + N − 1
deltas inside a single 27-byte-lead-in container with one continuous
FLAC audio stream), then an optional per-GOP footer seek index. No
chunks, no boxes, no matryoshka layers. The full byte layout is in
[`docs/FORMAT.md`](docs/FORMAT.md) under **GOP Block Layout — exactly
one `GOPBlock` per GOP**; at the architecture level only the
**boundaries** matter:

```text
┌─────────────────────────┐
│ Header (32 bytes)       │ ← magic + version + width/height + PixelFormat
│                         │   + CompressionType + AudioCodec + channels
│                         │   + sample rate + (num,den) Framerate + count
│                         │   + flags (footer present?) + audio bits
├─────────────────────────┤
│ GOPBlock (one per GOP)  ┌── 27-byte lead-in
│                         │    · flags(bit0=1) + gop_crc32c (u32 LE)
│                         │    · gop_video_compressed (u32 LE)
│                         │    · gop_video_uncompressed (u32 LE)
│                         │    · keyframe_decompressed (u32 LE)
│                         │    · frame_count (u16 LE)
│                         │    · gop_audio_compressed (u32 LE)
│                         │    · gop_audio_uncompressed (u32 LE)
│                         │   ── gop_video_payload (ONE zlib | zstd
│                         │       stream amortised across K frames)
│                         │   ── gop_audio_payload (ONE continuous
│                         │       FLAC stream spanning the GOP)
├─────────────────────────┤
│ ...more GOPBlocks (M total, each ~K frames; total frames ≈ Σ frame_count)
├─────────────────────────┤
│ Footer Index (optional, iff header.flags & 0x01)             ┌── M entries × 4 bytes
│  (per-GOP — O.9a)       ──► u32 LE keyframe-block size
├─────────────────────────┤
│ Trailer (16 bytes, EOF)     u64 LE index_start | u32 stream CRC | u32 trailer magic
└─────────────────────────┘
```

Two things are worth flagging that don't show in the diagram:

1. **No track IDs, no presentation timestamps.** Audio is locked to its
   video frame by the deterministic floor math `floor((n+1)·R) − floor(n·R)`
   from the header's exact rational framerate (task R.8). The GOP's audio
   is one continuous FLAC stream inside the same GOPBlock as its video;
   per-frame PCM boundaries are mathematically derived, not stored on disk.
   A/V sync is impossible to lose.
2. **One compression stream per GOP.** Each GOP's video + audio are each
   **one** zlib or zstd stream (selected by the header's `CompressionType`
   byte). Video spans the K-frame GOP so the compressor's dictionary
   amortises across the GOP; audio spans the GOP's full PCM. A seek to a
   GOP boundary is one decompression of each; intra-GOP seek walks bytes
   from the per-GOP stream rather than from frame 0. This is what lets
   the seekable reader jump to an arbitrary GOP without a session setup.

---

## 5. Data-flow paths (the four pipelines)

The architecture unfolds into four distinct end-to-end flows. Drawing
each is the fastest way to see where the boundaries are and where
bugs / cleanup work belong.

### 5.1 Encode: source → `.zmbc`

```
                             ffmpeg                             flacenc
   source video  ──────►  (deinterleave +  ──────►  ZmbzEncoder  ──────► ZmbcFrameBlock
   (.avi / .mp4 /         probe: width /                      │
    .mkv / ...)            height / fps /                  compression:
                          pixel fmt / audio)                  zlib | zstd
                                                                   │
                                                                   ▼
                                                          ZmbcWriter emits:
                                                            [Header] +
                                                            [Frame Blocks …] +
                                                            [Footer Index] iff flagged +
                                                            [Trailer + CRC]
                                                                   │
                                                                   ▼
                                                            demo.zmbc
```

Key facts:

- ffmpeg runs **outside** the Rust process; the encoder shells out.
- The ZMBC re-encode is mandatory — see `TASKS.md` R.1 — the codec on
  disk is always the project's own, never a verbatim DOSBox bitstream.
- Audio frames are sliced per VFR step exactly (`floor((n+1)·R) − floor(n·R)`
  per `TASKS.md` R.8) — never the header's sample rate.

### 5.2 Desktop playback: `.zmbc` → screen

```
   demo.zmbc  ─ZmbcReader─►  (optional SeekableZmbcReader::seek_to_frame)
                              ▼
                          FrameBlock stream
                              ▼
                          ZmbzDecoder::decode(video payload)
                              ▼
                          RGBA8888 framebuffer (per frame)
                              ▼
                          egui::ColorImage + TextureHandle (nearest-neighbor)
                              ▼
                          screen + cpal PCM output (claxon → FLAC → PCM)
```

Hot-keys (M / O / B / T / P / ±10 / Screenshot env) live in
`zmbc-player/src/main.rs`. The seekable path uses the footer index to
jump to the nearest prior keyframe, then decodes forward — never from
frame 0, never based on `frame_count` alone.

### 5.3 Web playback: `.zmbc` → browser canvas

```
   Range: trailer   ─►  parse 16-byte EOF trailer
                              ▼
   Range: index     ─►  parse IndexArray → nearest prior keyframe
                              ▼
   Range: keyframe  ─►  ZmbcWasmDecoder.decode_into_state
                              ▼
   Range: deltas    ─►  ZmbcWasmDecoder.decode_block per frame
                              ▼
                          RGBA8888 stuffed into Uint8Array
                              ▼
                          WebGL nearest-neighbor sampler → canvas
```

> **Honest scope note.** Currently the web shell *still* full-file-fetches
> the `.zmbc` and `bpp` is hardcoded to `16` in `bmbc-web-player/src/decoder.ts`
> — the seek flow above is the design target, tracked in `TASKS.md` FH.4.
> Until FH.4 lands, range-request streaming is a state capability that
> the wasm bindings expose but the web shell hasn't adopted.

### 5.4 Inspection: `.zmbc` and/or `.avi` → HTML report

```
   modern.zmbc ─► ZmbcReader + ZmbzDecoder   ─┐
                                              ├─►  scan_zmbc()   ─┐
   legacy.avi  ─► AviReader  + zmbv::Decoder ─┘                  ├─►  render_html  ─► demo.report.html
                                                                 │
                                                                 ├─►  render_diff_table (compare only)
                                                                 │
                                                  render_compare_html (compare: two stacked reports
                                                                        with diff table on top)
```

The `compare` subcommand runs both scans, then emits a side-by-side HTML
report with a top-of-page diff table (resolution / bpp / block size /
fps / frame count / total size / compression ratio) and the two
single-file reports stacked beneath. Useful for verifying that a round-trip
encode preserved every dimension / field that the legacy capture
carried.

---

## 6. Build pipeline

```
                        source
                            │
                  cargo build --release --workspace
                            │
            ┌───────────────┼───────────────┬──────────────┐
            ▼               ▼               ▼              ▼
      zmbc-encoder      zmbc-player    zmbc-inspect     zmbv-core (lib)
            │               │               │
            │ (CLI)         │ (egui native) │ (CLI)
            ▼               ▼               ▼
    $ZmbcEncode$      desktop UI     $ZmbcInspect$
                                              
                       wasm-pack build zmbc-server
                            │
                            ▼
                       zmbc_server_bg.wasm
                            │
                            ▼
                  zmbc-web-player/ (Vite + TS)
                            │
                            ▼
                    static browser build
```

CI gates (mirrored locally by prek) — deliberately cheap-first:

1. `cargo clippy --workspace --all-targets -- -D warnings` — every
   workspace target (lib + bin + tests) clippy-clean. Hard-fails a dead
   field or new public primitive with `too_many_arguments` before any
   compile-time spend.
2. `cargo fmt --all -- --check` — rustfmt-clean tree-wide.
3. `cargo build --workspace --all-targets` — every target must still
   build so a broken `#[cfg(test)]` helper fails fast.
4. `cargo test --workspace` — runs everything in step 3's output.

The prek pre-commit mirrors steps 1 + 2 locally; `cargo test` and
`cargo build` are too slow for a commit gate and stay CI-only.

---

## 7. Invariants the architecture enforces

The design intends — and the code paths intend — to keep these
**non-negotiable** invariants. Any code that violates one is by
definition a bug, not a style issue.

### 7.1 Container invariants

- **Magic.** Every `.zmbc` file starts with the 4-byte ASCII magic at
  offset 0. Wrong magic → `ZmbzError::BadMagic(magic: [u8; 4])`.
- **Version.** Always `1` (LE `0x01, 0x00`). New field meaning → bump /
  redefine; there is no-vintage-compat layer.
- **Self-description.** A decoder never takes `bpp` / `framerate` /
  `audio_sample_rate` as CLI args. It's all in the header.
- **Exact rational framerate.** `Framerate.num > 0 && den > 0`. The
  uint32 pair is the source of truth; never convert through floating
  point for cadence math.

### 7.2 Integrity invariants

- **Per-GOP CRC-32C** is mandatory (added in O.9, refined in O.9b).
  It is verified at the GOP boundary over the byte domain
  `gop_video_payload ‖ gop_audio_payload` — one uniform CRC per GOP
  (see [`docs/FORMAT.md`](docs/FORMAT.md) §Parser Safety). A mismatch
  is a hard read error, never a warning.
- **Whole-stream CRC-32C** is mandatory when the footer is present.
  `SeekableZmbcReader::new` recomputes and rejects on mismatch.
- **No unbounded decompress.** Per-GOP decompression is bounded by
  `gop_video_uncompressed` (declared by the keyframe block, hard
  error on mismatch). Per-keyframe body bytes are bounded by
  `keyframe_decompressed ≤ framebuffer_size + 769` — the 769 is
  the 1-byte inner flags prefix + the optional 768-byte pal8 palette
  picked up only when the inner keyframe's HAS_PALETTE bit is set
  (pal8 keyframes only). Per-delta opcode-stream bytes are bounded
  by **`framebuffer_size × 4`** — the worst-case ~3× bppb=1 per-pixel
  XOR plus 1× headroom for raw-block fallbacks (see
  [`docs/FORMAT.md`](docs/FORMAT.md) §Parser Safety for the formal
  derivation). Both the legacy `FrameBlock::read` path and the new
  `GopUnit`-via-`read_gop` path (removed in O.9b cleanup — superseded by `GopBlock`)
  reject sizes exceeding remaining file bytes.

### 7.3 Audio invariants

- **Lockstep by deterministic math.** Per-frame audio boundaries are
  derived from the header's exact rational framerate via
  `floor((n+1)·R) − floor(n·R)`. The GOP's audio is one continuous FLAC
  stream in the same GOPBlock. No separate audio track; A/V sync is
  impossible by construction.
- **Standalone FLAC stream per GOP.** Each GOPBlock's `gop_audio_payload`
  is a complete `fLaC` stream (with one `STREAMINFO` metadata block per
  GOP) spanning the GOP's full audio. A seek to a new GOP decodes its
  audio in isolation; intra-GOP seek decodes forward from the GOP's
  audio start.

### 7.4 Codec-stack invariants

- **Legacy vs new dispatch.** `zmbc-inspect`'s `avi` subcommand uses
  `zmbv::Decoder`; its `zmbc` subcommand uses `ZmbzDecoder`. There is
  no code path that calls them on the wrong input.
- **State isolation.** The new codec is stateless across frames; the
  legacy codec is stateful (continuous zlib stream). Putting either on
  the wrong stream will either error fast or decode garbage silently.- **Re-export aliasing is asymmetric across the type families:**
  - **Symmetric (container types).** `ZmbzHeader` re-exported as `ZmbcHeader`; `ZmbzReader` re-exported as `ZmbcReader` (`zmbv-core/src/lib.rs:44-45`).
  - **Asymmetric (codec types).** `ZmbvDecoder` re-exported as `ZmbzDecoder`; `ZmbvEncoder` re-exported as `ZmbzEncoder` — but **no `Zmbc*` alias for either codec type** (`zmbv-core/src/lib.rs:42-43`). Downstream consumers (`zmbc-player`, `zmbc-inspect`) import `ZmbzDecoder` directly, never `ZmbcDecoder`.
  - `ZmbcWasmDecoder` (in `zmbc-server/src/lib.rs`) holds a `ZmbzDecoder` as its `decoder` field — the wasm binding is the only consumer of the symmetric container-codec pair in production today.
  The asymmetry between container and codec aliasing is itself an architectural issue; it's rolled into the §8.4 naming-audit as finding Class B (#20-26).

---

## 8. Open architectural issues (must-fix before any release)

These are the **architectural** issues — not just bug fixes — that decide
whether the codebase is "an experimental project" vs "a shippable
preservation pipeline". Each blocks a non-cosmetic downstream capability.

### 8.1 Encode memory explosion (CRITICAL — `TASKS.md` top priority)

`zmbc-encoder pack --from-video` currently loads the entire decoded
video into RAM before writing a single frame. A 30-minute capture
needs ~30 GB RSS. The architecture's solution: a frame-at-a-time
streaming pipeline backed by mmap'd intermediate dumps (video + audio
dumps both). Until this lands, `pack --from-video` is unfit for any
real archival workload.

### 8.2 Web-player range-request seek (`TASKS.md` FH.4)

The `zmbc-server` wasm bindings expose a stateful `ZmbcWasmDecoder`
that's designed for the seek flow in §5.3, but the `zmbc-web-player/`
shell still full-file-fetches the `.zmbc` and hardcodes `bpp = 16`. The
wiring is the next deliverable; the bindings are ready.

### 8.3 `peek_frame_type` misclassification (`TASKS.md` O.1)

A long delta frame that inflates past a hard-coded 64 KiB cap in
`zmbv-core/src/decode.rs:99-115` returns `Err`. The encoder falls
through to "treat as keyframe", which then breaks
`SeekableZmbcReader`'s `NoKeyframeYet` recovery on subsequent seeks.
Until this is fixed, footer-index seeking on Mode-1 captures is
unreliable.

### 8.4 Naming consistency (audit in this conversation)

`zmbv` / `zmbz` / `zmbc` are used inconsistently across docs, type
names, and the on-disk magic. Until the rename-scope is decided and
applied, an in-the-loop reader has to track which prefix means what on
each line. See the audit (40+ findings) for the canonical mapping
suggestion and the per-class action list.

### 8.5 FORMAT.md sync (`TASKS.md` O.8)

`docs/FORMAT.md` is the stale pre-rename "ZMBZ" version; the in-progress
§-numbered rewrite exists only as the untracked
`docs/FORMAT_gautier-…-Conflict.md`. The rewrite cites identifiers
(`ZmbcHeader`, `MAX_AUDIO_SECONDS_PER_FRAME`, claimed "§7.5
resolved") that don't match the shipped code. Reconcile against the
tree before merging into the tracked `docs/FORMAT.md`.

### 8.6 Cloudflare deployment (Phase 3.3)

The web player pipeline is shipped but the live deployment
(`zmbc-web-player/ → Cloudflare Pages`) is gated on accounts.

---

## 9. Where to read next (engineer onboarding path)

If you just landed in the repo and want to understand it, read in this order:

1. **[README.md](README.md)** — what this project is, why it exists,
   quick install + run.
2. **[SPEC.md](SPEC.md)** — the rules + the requirements.
3. **[ARCHITECTURE.md](ARCHITECTURE.md)** (this file) — the system
   structure + data flows.
4. **[docs/FORMAT.md](docs/FORMAT.md)** — the byte-by-byte container
   spec.
5. **[zmbv-core/src/lib.rs](zmbv-core/src/lib.rs)** — the public
   surface area of the crate that everything depends on.
6. **[TASKS.md](TASKS.md)** — what still needs doing.

After those six the codebase should be navigable end-to-end. From there,
read the relevant crate's `src/main.rs` for CLI surface, then dive
into the `zmbv-core/src/{header,frame,footer,decode,encode,reader,
seekable,error}.rs` modules for the implementation.
