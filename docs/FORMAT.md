# The ZMBC Container Format

> Extracted from [`SPEC.md`](../SPEC.md) §3.
> This document defines the `.zmbc` flat-binary container format —
> its layout, semantics, safety rules, and the inner video bitstream dialect.

---

## Why ZMBC? — Rationale

The `.zmbc` format was purpose-built because **no existing container meets all of
the project's requirements simultaneously**. Here's what each alternative falls
short on, and why a custom format was the right call.

### 1. Pixel-perfect preservation demands self-description

Legacy captures arrive in non-standard dimensions (320×200, 384×272, arcade
layouts) and non-standard pixel formats (pal8, RGB555, RGB565, RGB888,
XRGB8888). Standard containers bury the pixel format in codec-private data or
don't carry it at all — decoders guess `bpp` from a CLI argument or a filename
heuristic like `_32bpp`. `.zmbc` puts the pixel format, dimensions, and **exact
rational framerate** (e.g. `30000/1001`, never `29.97`) directly in a 32-byte
header so no out-of-band knowledge is needed to decode correctly.

### 2. No existing container is simple enough for zero-dependency Wasm

The web player compiles the entire decoder to WebAssembly and range-requests the
file from Cloudflare R2. Parsing EBML/Matroska or ISOBMFF/MP4 in Wasm requires
shipping a non-trivial parser (extra KiB, extra attack surface). AVI's RIFF
chunking is simpler but still requires walking LIST/movi trees with 8-byte
alignment padding. `.zmbc` is a **flat binary**: header → frame blocks → footer.
A reader that only wants frame 42 can fetch the 16-byte trailer, read the footer
index in one range request, then fetch exactly the frame blocks it needs.
Parsing is a few `read_u32_le` calls — no tree walking, no padding, no chunk
IDs.

### 3. Lockstep A/V eliminates sync drift by construction

Standard containers store audio and video in independent tracks with
presentation timestamps. Drift creeps in when a player's clock interpolates
between independent streams, or when the container's timebase doesn't divide the
framerate evenly. `.zmbc` places audio **inline in every frame block**: each
frame carries exactly its time-slice of FLAC audio. There is no separate audio
track, no timestamp interpolation, and therefore no possible A/V sync drift.

### 4. Per-GOP + whole-stream integrity is mandatory for archival

A bit-flipped byte in a decade-old capture is data loss. `.zmbc` carries a
**CRC-32C over every GOP's video compressed stream + every per-frame audio
slice of that GOP** (verified at GOP boundary as a hard error) plus a
**whole-stream CRC-32C** in the footer trailer (verified at open time by the
seekable reader). The polynomial is CRC-32C (Castagnoli), chosen because it's
a single instruction on x86-64 (SSE4.2) and ARMv8 — so per-GOP verification is
effectively free. Existing containers leave integrity to the transport layer
(TCP, TLS) or to external checksum files.

### 5. Footer index enables efficient range-request seeking

A player that wants frame 500 in a 1000-frame file shouldn't download the whole
thing. The `.zmbc` footer sits at EOF: 16 bytes that point to an index array
mapping every frame number to its byte offset and keyframe flag. The web player
fetches the last 16 bytes, then the index, then jumps to the nearest keyframe
before the target and decodes forward. Matroska's Cues element serves a similar
purpose but requires parsing EBML to find it. `.zmbc`'s index is at a fixed
position relative to EOF — no parsing needed to locate it.

### Summary

| Requirement | Matroska/EBML | AVI/RIFF | ISOBMFF/MP4 | `.zmbc` |
|---|---|---|---|---|
| Self-describing (pix fmt, exact rational fps) | Partial | No | Partial | ✓ |
| Flat-binary, zero-dependency Wasm parse | No | Partial | No | ✓ |
| Lockstep A/V (drift-proof) | No | No | No | ✓ |
| Per-GOP + stream CRC-32C integrity | No | No | No | ✓ |
| Footer index at fixed EOF offset | Cues (EBML parse) | No | Moov (at start) | ✓ |
| Web range-request friendly | Partial | No | Partial | ✓ |

---

## Layout

A `.zmbc` file is: **`[Header]` → `[Frame Blocks …]` → `[Footer Index]`** (optional).

### Header — 32 bytes, fixed, at file start

| Offset | Size | Field | Notes |
|--------|------|-------|-------|
| `0x00` | 4 | Magic | ASCII `"ZMBZ"` |
| `0x04` | 2 | Version | u16 LE = **1** |
| `0x06` | 2 | Width | u16 LE (arbitrary low-res targets) |
| `0x08` | 2 | Height | u16 LE (arbitrary low-res targets) |
| `0x0A` | 1 | Pixel Format | `0x08` pal8 · `0x0F` RGB555 · `0x10` RGB565 · `0x18` RGB888 (24bpp, BGR) · `0x20` XRGB8888 |
| `0x0B` | 1 | Compression Type | `0x00` Zlib (pass-through) · `0x01` Zstd (deep-packed) |
| `0x0C` | 1 | Audio Codec | `0x00` None · `0x01` FLAC (frame-locked slices) · `0x02` PCM · `0x03` Opus |
| `0x0D` | 1 | Audio Channels | `0` if no audio |
| `0x0E` | 4 | Audio Sample Rate | u32 LE, Hz; `0` if no audio |
| `0x12` | 4 | Framerate Numerator | u32 LE (e.g. `30000`) |
| `0x16` | 4 | Framerate Denominator | u32 LE (e.g. `1001`) — **exact rational, no drift** |
| `0x1A` | 4 | Frame Count | u32 LE; `0` = unknown / still streaming |
| `0x1E` | 1 | Flags | bit0 = footer index present |
| `0x1F` | 1 | Audio Bits/Sample | `0` if no audio |

The pixel format and audio parameters are **carried in the stream** — decoders
never guess `bpp` from a CLI argument or a filename heuristic. The framerate is
an exact numerator/denominator pair, so NTSC-derived rates (`30000/1001`,
`24000/1001`) are preserved bit-for-bit rather than quantized to a decimal.

### GOP Block Layout — `1 KeyframeFrameBlock + N DeltaFrameBlock` per GOP

The `.zmbc` v1 container groups frame blocks into **GOPs** of one
`KeyframeFrameBlock` followed by `N − 1` `DeltaFrameBlock`s. A single
compressed **video stream** spans the GOP's keyframe + every nested delta
(one zlib/zstd stream per GOP), and a single **CRC-32C** covers that video
stream plus all of the GOP's per-frame audio slices.

**Atomicity was per-frame in earlier WIP. The v1 layout is per-GOP, by
user demand — the user explicitly accepts**

- one larger CRC field (one per GOP instead of one per frame);
- intra-GOP video compression that is one stream per GOP (instead of one
  per frame) so the compressor dictionary amortises across many similar
  frames — typically 12–25 % tighter on screencast content;
- the encoder buffering one full GOP in RAM before writing (encoder memory
  cost is bounded by GOP size × `(w · h · bppb)` plus motion / XOR deltas,
  same order of magnitude as the prior per-frame model but covering longer
  temporal context).

This change is **breaking** — the per-Frame-Block layout described in this
section supersedes any earlier per-frame CRC / per-frame compressor-reset
description in older revisions. `Version` stays `1` (`zmbv-core/src/header.rs::VERSION = 1`)
because the format is unreleased WIP and no production data is at risk
(see [task O.9](./TASKS.md#o9)).

#### KeyframeFrameBlock — start of a GOP

| Size | Field | Notes |
|------|-------|-------|
| 1   | `flags`                              | u8 bit 0 = keyframe (1); bits 1–7 reserved (see E2) |
| 4   | `gop_crc32c`                         | u32 LE — CRC-32C over `(gop_video_payload ‖ keyframe_audio_payload ‖ delta₁_audio_payload ‖…‖ deltaₙ_audio_payload)`. Verified at GOP boundary as a hard error. |
| 4   | `gop_video_compressed`               | u32 LE — bytes of the zlib/zstd-compressed GOP video stream |
| 4   | `gop_video_uncompressed`             | u32 LE — pre-compression video size; required by Zstd, also caps the decompressed output for the § 3.2 bomb check |
| 4   | `keyframe_decompressed`              | u32 LE — within the decompressed `gop_video_uncompressed` bytes, the prefix consumed by the keyframe body. Tells the decoder where delta ₁'s opcode stream starts. |
| 4   | `keyframe_audio`                     | u32 LE — bytes of FLAC slice for this GOP's K audio |
| `gop_video_compressed` | `gop_video_payload`   | One zlib or zstd stream spanning `keyframe ++ delta₁ ++ … ++ deltaₙ₋₁` concatenated uncompressed-byte-for-byte |
| `keyframe_audio` | `keyframe_audio_payload` | FLAC stream (this frame's K-audio slice) |

**Total lead-in** before the two payloads: `1 + 4 + 4 + 4 + 4 + 4 = 21` bytes.
The net `+8` bytes over the prior per-frame layout's 13-byte lead-in
breaks down as: **+16 added** (the four new GOP-level fields
`gop_crc32c`, `gop_video_compressed`, `gop_video_uncompressed`,
`keyframe_decompressed` — 4 × 4 = 16 bytes) **− 8 dropped** (`audio_size`,
moved to per-DeltaFrameBlock — 4 bytes; per-frame `crc32c`, moved to GOP
scope as `gop_crc32c` — 4 bytes).

**Inner decompressed video layout.** Decompressing `gop_video_payload`
yields exactly `gop_video_uncompressed` bytes. The decoder splits them at
the `keyframe_decompressed` boundary:

- Bytes `[0 .. keyframe_decompressed]` — keyframe body: flags byte (`KEYFRAME`
  always set here), optionally a 768-byte pal8 palette, then raw planar
  pixel layout. Decoded as a full snapshot (sets `prev_frame`).
- Bytes `[keyframe_decompressed .. gop_video_uncompressed]` — the `N − 1`
  concatenated delta opcode streams for this GOP, one per
  `DeltaFrameBlock`. Boundaries between deltas are inferred by walking
  opcodes — SKIP (1 byte) / MV (3 bytes) / XOR (`2 + entries`) / RAW
  (`1 + bw·bh·bppb`) — per [Delta Opcode Stream](#delta-opcode-stream).

#### DeltaFrameBlock — `N − 1` of these follow the KeyframeFrameBlock

| Size | Field | Notes |
|------|-------|-------|
| 1   | `flags`                              | u8 bit 0 = keyframe (0); bits 1–7 reserved (see E2) |
| 4   | `audio_size`                         | u32 LE — bytes of the FLAC slice for this delta's audio |
| `audio_size` | `audio_payload`                | FLAC stream slice for this delta's audio tick |

**Total lead-in:** 5 bytes per delta block. There is **no** video payload
in a DeltaFrameBlock — the delta's compressed video bytes live entirely
inside the previous KeyframeFrameBlock's `gop_video_payload` (the
decompressed GOP stream).

**Why split audio.** Lockstep requires each video frame to carry its own
audio slice for drift-proof A/V sync (see [Rationale § 3](#3-lockstep-av-eliminates-sync-drift-by-construction)
and [E4](#e4--audio-only--per-stream-disable-is-a-non-goal)). Audio stays
per-frame on disk; only video coalesces per-GOP. A decoder reads the
keyframe's video once, then walks `N − 1` deltas through the GOP stream
concurrently with `N − 1` DeltaFrameBlocks — audio for delta `i` is the
`i`-th audio bytes consumed after the K-flac slice. The CRC update order
is `gop_video_payload ++ keyframe_audio ++ delta₁_audio ++ … ++ deltaₙ_audio`;
the final value is compared to `gop_crc32c` after the last delta's audio
is consumed.

**GOP size decoder-side.** The writer commits `K` frames per GOP. The
decoder learns `K` implicitly by counting `DeltaFrameBlock`s until the
next `IndexEntry` with `is_keyframe = 1` (or EOF for the last GOP).

**Encoder buffering (writer-side).** The encoder buffers one full GOP
before writing the keyframe block. Memory cost is bounded by GOP size ×
`(w · h · bppb)` for the keyframe plus motion / XOR deltas for the rest.
At the default `round(10 × fps)` frames-per-GOP and 60 fps, that's 600
frames × 320 × 200 × 2 ≈ 75 MiB — same order of magnitude as the prior
per-frame in-RAM model but with longer temporal context for the
compressor dictionary.

Exposing the keyframe bit at the container layer still lets the reader
and the footer index classify a GOP's start **without decompressing its
payload** — the basis for fast seeking.

### Audio-Slice Semantics (FLAC)

Each audio payload is a **complete, standalone FLAC stream** — `fLaC` magic
bytes, STREAMINFO metadata block, and all compressed audio frames — not a bare
FLAC frame. This makes every slice independently decodable: a seek to frame N
can decode the audio for that frame without knowledge of any prior frame.

**Per-slice overhead.** A standalone FLAC stream carries a ~42-byte fixed header
(`fLaC` + STREAMINFO block). At 50-60 fps this adds ~2.0-2.5 KiB/s of overhead —
tiny relative to the audio payload itself (~2-4 KiB/frame at 44.1 kHz stereo).

**STREAMINFO vs header.** A FLAC slice's STREAMINFO block may disagree with the
container header's `AudioSampleRate` / `AudioChannels` / `AudioBitsPerSample`.
The STREAMINFO inside each slice is **normative** — the container header's audio
fields are metadata hints for quick inspection. Decoders MUST use the STREAMINFO
from the first decoded slice (or, for seeking, the STREAMINFO of the seek-target
slice) and treat the header's audio fields as informational only.

### Footer Index — optional, at EOF, present iff header Flags bit0

Written after encoding, once every GOP's keyframe-block size is known.

The post-O.9 spec uses **per-GOP keyframe-block sizes** (4 bytes/entry,
one entry per GOP) instead of the pre-O.9 per-frame offset+flag pairs
(9 bytes/entry, one entry per frame). Total index footprint is now
`4 × M` bytes (M = number of GOPs) instead of `9 × N` bytes (N = number
of frames) — roughly **a `9·K/4` reduction** at GOP size `K`. At the
encoder's default GOP interval `round(10 × fps)` (i.e. `K = 600` at 60 fps,
`K = 500` at 50 fps), the index shrinks by ~1125×–1350× for typical
captures (exact ratio `9·K/4`, where `K` is the GOP size). Rationale,
savings calculation, and the rewritten discovery
narration live at [task O.9a](./TASKS.md#o9a).

```text
[Index Array: Number-of-GOPs entries × 4 bytes]
  u32 LE  Size of this GOP's keyframe block (in bytes, including the
          21-byte keyframe lead-in + gop_video_compressed + keyframe_audio
          payload + sum over Δ=1..N-1 of (5-byte delta lead-in + Δ_audio))

[Trailer: 16 bytes, at the very end of the file]
  u64 LE  index_start  (absolute offset where the Index Array begins)
  u32 LE  Stream CRC-32C (over the header + every GOP unit, in declared order)
  u32     Footer Magic  (ASCII "ZIDX")
```

**Number of GOPs:** `M = (file_size - TRAILER_SIZE - index_start) / 4`.
This is the authoritative count of GOPs in the file. The header's
`frame_count` is interpreted as `M × typical_gop_size` only as a hint;
the footer index is authoritative for the GOP count.

**Discovery.** A reader seeks to `EOF - TRAILER_SIZE`, reads the trailer's
`index_start` field, and reads the `M` size entries into a small in-memory
array (`4 × M` bytes — about 720 bytes per hour at 60 fps with 10-second
GOPs). To fetch any GOP in a single HTTP range request, the reader
computes the offset by summing preceding sizes: the start of GOP `K` is
`HEADER_SIZE + Σ size[i] for i in 0..K-1`. End of GOP `K` = `HEADER_SIZE
+ Σ size[i] for i in 0..K` (the next GOP's keyframe block begins there).

**Seek to GOP K.** Linear-scan the cumulative sum (`K` iterations worst
case) until reaching GOP `K`'s offset and size, then issue a single range
request for `[offset_K, offset_K + size_K)`. The GOP's `N − 1` audio-only
`DeltaFrameBlock`s come right after the keyframe payload and are
encompassed by the same range.

**Seek to absolute frame N.** Two practical paths:

* *Constant GOP size `K`* (the typical case — the user
  `--keyframe-interval N` flag, or the default `round(10 × fps)` derived
  from the header's framerate pair): the GOP containing frame `N` is
  `N / K`. The reader fetches GOP `N / K`, walks its deltas via block
  count, and decodes up to the target.
* *Varying GOP size* (rare — encoder override on specific frame ranges):
  the reader iterates GOPs starting from GOP 0, fetching each one until
  the cumulative frame count covers `N`. O(N/K) HTTP requests — slow
  but correct.

Both paths work without per-GOP Δ-count metadata in the index. The
simpler `N / K` path is what the web player uses by default because the
encoder's default `K` is a function of the framerate stored in the
header.

**Streaming files** (`frame_count = 0`): the reader reads the 16-byte
trailer to obtain `index_start` and then determines `M` from the
available bytes: `M = (file_size - TRAILER_SIZE - index_start) / 4`. The
reader then computes GOP offsets by summing size entries without
trusting the header.

**Authority:** the footer index is authoritative for the actual number
of GOPs in the file. The header's `frame_count` is an informational hint
and may disagree with `M × typical_gop_size` (e.g. after a writer
back-patch). Decoders that need the exact count should read the index.

---

## Parser Safety

`.zmbc` files may arrive from untrusted sources (R2 range requests, user
uploads), so readers **must not trust size fields blindly**:

* Reject any Video/Audio Block Size that exceeds the remaining file bytes, and
  cap the video size to a sane multiple of `width × height × bytes_per_pixel`.
* Cap decompressed output (per-GOP, post-O.9): a single GOP's decompressed
  video stream is bounded by `gop_video_uncompressed` (declared by the
  keyframe block and verified against the byte count Zlib/Zstd actually
  inflated to); a single keyframe's body is bounded by
  `keyframe_decompressed ≤ framebuffer_size` (the keyframe body + optional
  768-byte pal8 palette + 1-byte flags prefix); each delta's decompressed
  opcode-stream is bounded by **`framebuffer_size × 4`** — the worst-case
  delta at 8 bpp using 0x02 (per-pixel XOR) records costs `2 + bppb` bytes
  per changed pixel, which at `bppb = 1` with every pixel changed reaches
  `framebuffer_size × (1 + 2) = framebuffer_size × 3`. The ×4 multiplier
  adds headroom for the flags byte, palette, motion vectors, and raw-block
  fallbacks. Audio caps: `keyframe_audio` and each `audio_size` are each
  capped by the header's `max_audio_payload_bytes()` (one constant per
  format — see O.4 follow-up in [TASKS.md](./TASKS.md)). Never
  `read_to_end` into an unbounded buffer (guards against decompression
  bombs).
* Validate footer index offsets are in-bounds and monotonically increasing before
  trusting them.
* A per-frame or whole-stream CRC mismatch is a hard read error (corruption /
  bitrot detected), not a warning. The checksum is **CRC-32C (Castagnoli
  polynomial)** — same 4-byte footprint as IEEE CRC-32 but with stronger error
  detection and a single-instruction hardware path on x86-64 (SSE4.2) and ARMv8,
  so verifying every frame is effectively free in the native decode loop.

---

## Inner Video Bitstream

Each `KeyframeFrameBlock`'s `gop_video_payload` is **one** compressed inner-ZMBV
stream covering the GOP's keyframe plus every nested delta — the inner
streams are concatenated uncompressed-byte-for-byte in delta order inside the
GOP's compressed payload. The compressed stream is a private dialect
produced by `zmbv-core`'s encoder and consumed by its decoder. It is NOT the
real FFmpeg/DOSBox ZMBV codec (which uses a continuous zlib stream with
`Z_SYNC_FLUSH`); the `.zmbc` v1 layout is **per-GOP-atomic** (one zlib/zstd
dictionary amortised across `K + (N − 1)` frames per GOP) so the user can
compress the whole keyframe + its deltas in one dictionary instead of
resetting it every frame. The header's `CompressionType` selects Zlib
(`0x00`) or Zstd (`0x01`) for the GOP stream.

### Pixel Sample Layout (normative)

A pixel sample — the unit of in-memory pixel storage — has a fully defined
byte and bit layout for every supported `PixelFormat`. This section is the
byte-level definition an independent decoder needs to reproduce pixels
exactly; nothing here is implied by the `PixelFormat` byte alone. The
succeeding sections below — `### Decompressed Wire Format`, `### Delta
Opcode Stream`, and the `## Keyframe Pixel Pre-Filter` group — build on this
byte-level foundation; an independent decoder author reading in order should
hit this section first.

**Endianness and scan order.** Multi-byte packed samples are **little-endian**:
byte 0 is the LSB, byte 1 is the MSB (per `u16::from_le_bytes` and the
`LittleEndian` writes in `zmbv-core/src/{decode,encode}.rs`). Every format
uses **row-major, top-to-bottom, left-to-right** scan order — pixel index
`i = y * width + x`, regardless of pixel format.

**Per-format layout.**

| `PixelFormat` | Format byte (`0x0A`) | `bpp` | bytes / pixel | Keyframe body shape (post-decompression, post-flags byte, post-palette if any) |
|---|---|---|---|---|
| `Pal8`        | `0x08` | 8  | 1 | `[n index bytes]` — single plane (planar step is the identity); conditional PNG-Sub filter (see below). |
| `Rgb555`      | `0x0F` | 15 | 2 | `[n × 2 bytes]` — packed; never planar, never Sub. |
| `Rgb565`      | `0x10` | 16 | 2 | `[n × 2 bytes]` — packed; never planar, never Sub. |
| `Rgb888`      | `0x18` | 24 | 3 | `[R plane][G plane][B plane]` — each plane `width × height` bytes, row-major; conditional PNG-Sub per plane. |
| `Xrgb8888`    | `0x20` | 32 | 4 | `[R plane][G plane][B plane]` — **X channel dropped**: body is `3n` bytes, **not** `4n`. |

The `Rgb888` / `Xrgb8888` planar layout and the conditional `Sub` pre-filter
apply to **keyframes only** and are governed by the inner keyframe flags byte
bit 2 (`SUB_FILTER_FLAG = 0x04`, defined in `zmbv-core/src/decode.rs`).
Delta frames keep their block / motion-vector / XOR structure unchanged; see
[the Delta Opcode Stream section](#delta-opcode-stream) below for byte layout.
The `Rgb555` / `Rgb565` packed formats are never pre-filtered because their
R/G/B channels share the same 2-byte pixel word and cannot be Sub-filtered
byte-wise.

**Bit layouts for the packed formats.** Both `Rgb555` and `Rgb565` are 16-bit
little-endian words. Bits are numbered from the **LSB** (the first byte on
disk), not from the MSB — so on disk `[byte0, byte1] = [LSB, MSB]`.

**RGB555** (`PixelFormat::Rgb555 = 0x0F`, 15 bits used, bit 15 ignored):

| Bits   | Channel | Levels |
|--------|---------|--------|
| 0..4   | Blue    | 32     |
| 5..9   | Green   | 32     |
| 10..14 | Red     | 32     |
| 15     | unused  | n/a    |

Channel extraction reads `u16 = u16::from_le_bytes([chunk[0], chunk[1]])`
then computes `((p >> 10) & 0x1F)` for red, `((p >> 5) & 0x1F)` for green,
and `(p & 0x1F)` for blue (see `zmbv-core/src/decode.rs::raw_to_rgba`, the
`15 =>` arm). Bit 15 sits at mask `0x8000` and is silently dropped on read —
an encoder SHOULD emit `0` on writes so the field's ignored-bit contract
stays deterministic across decoders (`header.rs::PixelFormat::Rgb555` doc
comment calls it `bit 15 ignored`).

**RGB565** (`PixelFormat::Rgb565 = 0x10`, all 16 bits used):

| Bits   | Channel | Levels |
|--------|---------|--------|
| 0..4   | Blue    | 32     |
| 5..10  | Green   | 64     |
| 11..15 | Red     | 32     |

Channel extraction: `((p >> 11) & 0x1F)` for red, `((p >> 5) & 0x3F)` for
green, `(p & 0x1F)` for blue (`zmbv-core/src/decode.rs::raw_to_rgba`, the
`16 =>` arm). Green occupies 6 bits because the human visual system is most
sensitive to luminance, which green-channel fidelity dominates — this is
why `header.rs::PixelFormat::Rgb565` calls itself `R=5, G=6, B=5`.

**Channel upscaling on RGBA output (`raw_to_rgba`).** Native and Wasm decoders
both export frames as **RGBA8888 row-major, 4 bytes / pixel**. Channel
upscaling preserves MSB-anchor fidelity via bit replication
(`zmbv-core/src/decode.rs::raw_to_rgba`):

* `Pal8`: R/G/B come from `palette[idx * 3]`, `palette[idx * 3 + 1]`,
  `palette[idx * 3 + 2]`. Alpha = `0xFF`.
* `RGB555`: each 5-bit channel `c` expands to `(c << 3) | (c >> 2)`.
  Replicates the top 3 bits onto the bottom 3, so the 32 levels spread
  across all 256 with stride 8 — 5→8 expansion is bit-perfect.
* `RGB565`: red and blue use the same `(c << 3) | (c >> 2)` (5→8); green
  uses `(c << 2) | (c >> 4)` (6→8).
* `RGB888`: keyframe body is planar-RGB; `deplanarize_pixels` writes BGR
  output to `prev_frame`, and `raw_to_rgba` swaps to RGBA on export.
  Alpha = `0xFF`.
* `XRGB8888`: same as RGB888, except `prev_frame` byte 3 (the X slot) is
  always `0` on write and is dropped — alpha on output is `0xFF`, X is
  discarded. `raw_to_rgba`'s 32-bit arm's `// A (discard X)` comment
  documents the contract.

**Why "5 → 6 → 8" (informative only).** The naming progression
`RGB555 → RGB565 → RGB888` represents direct-colour **depth**: RGB555 stores
three channels at 5-bit precision in 2 bytes (15 + 1 unused bit), RGB565
gives green one extra bit at no extra bytes (16), and RGB888 dedicates one
full byte per channel (24). It is **NOT** chroma subsampling: each step is
a strict superset of the previous luminance depth, all sharing the same
blue-LSB byte order. Independent-decoder authors should not conflate
5→6→8 with the 4:2:2 / 4:2:0 patterns from other codecs — those refer to
chroma plane decimation, not per-channel bit depth.

### Decompressed Wire Format

After decompression, the inner byte stream is:

```text
Offset 0:    Frame Flags byte
             bit 0 — KEYFRAME     (1 = full framebuffer snapshot, 0 = delta)
             bit 1 — HAS_PALETTE  (1 = next 768 bytes are a 256×RGB palette)
             bit 2 — SUB_FILTER   (1 = pixel body is planar+Sub-filtered — see §3.4)
             bits 3-7 — reserved

If HAS_PALETTE (pal8 keyframes only):
  768 bytes of palette (256 entries × 3 bytes = R, G, B).

If KEYFRAME:
  width × height × bytes_per_pixel bytes of raw pixel data.
  For pre-filtered formats (see **Keyframe Pixel Pre-Filter** below), this is the planar (± Sub-filtered) body.

Else (DELTA):
  Block-by-block opcode stream — see §3.3.2 below.
```

### Delta Opcode Stream

The delta body is processed block-by-block, top-to-bottom then left-to-right, in
blocks of `bw × bh` pixels:

| BPP     | bw  | bh  | Block Pixels | Bytes/Block       |
|---------|-----|-----|-------------|--------------------|
| 8       | 8   | 8   | 64          | 64 × bppb         |
| 15,16   | 4   | 4   | 16          | 32 (bppb = 2)     |
| 24      | 4   | 4   | 16          | 48 (bppb = 3)     |
| 32      | 4   | 4   | 16          | 64 (bppb = 4)     |

Each block is one byte of **opcode**, followed by opcode-specific payload:

| Opcode | Name           | Payload |
|--------|----------------|---------|
| `0x00` | SKIP           | None — destination block left unchanged from previous frame. |
| `0x01` | MOTION_VECTOR  | 2 signed bytes `(dx+128, dy+128)` — read a bw×bh block from the **previous** frame at offset `(bx+dx, by+dy)` and write it to `(bx, by)`. Source must be entirely within [0,width)×[0,height); out-of-bounds sources are silently skipped. |
| `0x02` | XOR_DELTA      | `u16 LE record_count`, then `record_count × [u16 LE pixel_index, bppb bytes of new pixel value]`. Each record replaces one pixel within the block: `pixel_index` is block-local (0..bw×bh-1), the pixel bytes are the **absolute** new value (not an XOR mask). Records may appear in any order. |
| `0x03` | RAW            | `bw × bh × bppb` bytes of raw pixel data — destination block replaced in full, clipped at right and bottom edges for non-block-aligned dimensions. |
| `0x04` | RESERVED       | LZ-compressed raw (DOSBox/FFmpeg rare path). Rejected as a hard error by the decoder. |

**Edge blocks.** Frames whose dimensions are not a multiple of the block size
have partial blocks at the right and bottom edges. The decoder clips writes on
the right and bottom boundaries so a partial block never overflows the row or
framebuffer.

**Motion vector search.** The encoder scans `[-8, +8] × [-8, +8]` for the best
motion vector (lowest SAD against the previous frame). MV wins over XOR only
when SAD ≤ `block_bytes / 2`. Otherwise, the encoder chooses between XOR records
(few differing pixels) and RAW (many differing pixels) based on a `block_bytes /
2` threshold.

---

## Keyframe Pixel Pre-Filter (Planar + Conditional Sub)

The pre-filtered formats — RGB888 (3 bytes/pixel), XRGB8888 (4 bytes/pixel), and
**pal8** (1 index byte/pixel) — store their keyframe pixel body in a **planar,
optionally sub-filtered** form to improve compression. This pre-filter applies to
**keyframe pixel data only**: delta frames keep their block / motion-vector / XOR
structure unchanged. The **packed** formats RGB555 and RGB565 are never
pre-filtered — their channels are bit-packed within a 2-byte pixel and cannot be
separated or Sub-filtered byte-wise.

**Planar layout — mandatory for RGB888 / XRGB8888.** The interleaved pixel buffer
(`P0.b0 P0.b1 … P1.b0 P1.b1 …`) is deinterleaved into one contiguous plane per
byte position — for these formats, one plane per colour channel:

```text
RGB888    : [plane 0: every pixel's byte 0][plane 1: byte 1][plane 2: byte 2]
XRGB8888  : [plane 0][plane 1][plane 2][plane 3]
```

Each plane is `width × height` bytes in row-major order. Planar is mandatory and
fixed for these formats, so it carries **no flag** — the decoder infers it from
the header Pixel Format and always de-planarizes after decompression, before
rendering.

For **pal8**, a pixel is a single index byte, so there is exactly one plane (the
index plane) and the planar step is the identity — only the Sub filter below
applies.

**Sub filter — conditional, keyframe flags bit 2.** Optionally, each plane is
then Sub-filtered PNG-style: every byte is replaced by its difference (mod 256)
from the previous byte in the **same row of the same plane**; the first byte of
each row uses a left-neighbour of `0` (per-row reset). This surfaces long runs
of small / zero values for the entropy coder.

The encoder **MUST** compress the keyframe body **both** ways — planar-only and
planar+sub — and emit whichever *compressed* result is smaller, setting keyframe
flags **bit 2** iff the sub-filtered form was chosen. Keyframes occur only at the
keyframe interval, so the double-compression cost is infrequent. The decoder
reverses Sub (`raw[x] = filtered[x] + raw[x-1]` mod 256, per row within each
plane) **only when bit 2 is set**, then de-planarizes.

**Palette ordering (pal8, encoder-side).** Sub only compresses well when
spatially-adjacent pixels carry numerically-close indices, but palette indices
are otherwise arbitrary. Before Sub-filtering a pal8 keyframe, an encoder
**SHOULD** reorder the 256 palette entries (e.g. by luma) and remap every pixel
index through the same permutation, so image regions of similar brightness map to
neighbouring index values. This is a **lossless relabelling**: the reordered
palette is written into the keyframe verbatim and the decoder needs no knowledge
of it — a sorted-palette keyframe is an ordinary pal8 keyframe. It **MAY** be
folded into the keep-smaller trial (sorted vs. unsorted). Two constraints: the
ordering is fixed for the keyframe's whole GOP (the index space must not change
until the next keyframe, so intra-GOP motion/XOR deltas stay consistent), and
luma order is a heuristic — it helps shaded/photographic content most and flat
hard-edged art least, which is exactly what the keep-smaller trial guards
against.

**Keyframe flags byte** — the first byte of the *inner* video payload (before
compression), distinct from the container Frame Block's Frame Flags:

| Bit | Meaning |
|-----|---------|
| 0 | Keyframe (`1`) vs delta (`0`) |
| 1 | Palette present (pal8 keyframes only) |
| 2 | Sub filter applied to the pixel body (pre-filtered keyframes — RGB888 / XRGB8888 / pal8; `0` otherwise) |

---

## Spec Notes (contract-level)

A small set of contract-level notes that complement the byte-layout and
wire-format sections above. Each note is anchored against the actual code;
each is small enough to re-read on first encounter then look up again later.

**E2 — Reserved flag bits are not forward-compatible.** Reserved bits in
any flag byte (Header.Flags at offset `0x1E`; Inner Frame Flags at
offset 0 of every decompressed video payload, bits 3–7) carry no
semantic meaning under Format Version 1 (`zmbv-core/src/header.rs::VERSION = 1`).
Adding a new flag bit's meaning in a future format is a breaking change
because readers strictly require `Header.Version == 1` and do not
validate reserved bits to `0`; otherwise existing readers will silently
misinterpret the new feature. **Decoders:** treat any nonzero reserved bit
as "unknown extension under a later format version" — do not assume bit
positions are forward-compatible. **Writers:** MUST emit `0` for
currently reserved bits so a re-encoded file uses exactly the documented
shape. **Current implementation gap:** the project's readers do NOT
validate every reserved bit to `0`. The `PixelFormat` (offset `0x0A`),
`CompressionType` (offset `0x0B`), and `AudioCodec` (offset `0x0C`) enum
bytes ARE hard-rejected via the `UnknownPixelFormat`,
`UnknownCompressionType`, and `UnknownAudioCodec` errors in
`zmbv-core/src/header.rs::ZmbcHeader::read`; but reserved bits in
`HeaderFlags` (offset `0x1E`) and Inner Frame Flags (bits 3–7) are
silently allowed. The spec contract stated here is the intent;
tightening the validation is a follow-up hardening task.

**E3 — FLAC per-slice framing overhead.** Each Frame Block's audio
payload is a complete, standalone FLAC stream (see the Audio-Slice
Semantics (FLAC) section above) carrying the `fLaC` magic (4 bytes) +
the mandatory STREAMINFO metadata block (4-byte block header + 34 bytes
of payload = 38 bytes) + its own per-stream frame headers. The fixed
cost is **42 bytes per audio slice minimum**, producing ~2.0–2.5 KiB/s
of constant-rate overhead at 50–60 fps. This overhead is accepted by
design because standalone FLAC slices are independently decodable —
the trade-off keeps seek-to-frame-N simple at the cost of ~2 KiB/s of
constant bitrate. **Methodology to reproduce the number:** sum every
audio payload size in a captured `.zmbc` file's Frame Blocks and subtract
an estimate of the actual compressed audio bytes; the residual is
per-frame overhead. Measured variance comes from any optional Vorbis
comment block in the FLAC stream, the per-frame CRC-16 (2 bytes/frame),
and the FLAC fixed-header STREAMINFO's total_samples/total_frames fields.

**E4 — Audio-only / per-stream-disable is a non-goal.** The format
always couples audio and video at the Frame Block level (see the
[GOP Block Layout](#gop-block-layout--1-keyframeframeblock--n-deltaframeblock-per-gop)
section above). There is no per-stream-disable flag, no audio-less frame
block, no separate "audio_track = none" header field. Audio-codec-
absent is signalled solely at the header byte `0x0C`: `AudioCodec = None`
(`0x00`) means no audio. Per `zmbv-core/src/header.rs::ZmbcHeader::read`,
audio_channels / audio_sample_rate / audio_bits_per_sample MUST be `0`
when `AudioCodec` is None, or the header is rejected via
`InvalidAudioParams`. Once the header is parsed, every Frame Block MUST
carry its audio slice — readers do not have a per-frame audio-disable
path. The exact rational framerate carried at `Header.Framerate.num/den`
(offset `0x12`–`0x1A`, u32 + u32 LE) is what makes the lockstep model
viable: with one audio slice per video frame at a known framerate, A/V
sync is drift-proof by construction (see § 1.1 in
[`SPEC.md`](../SPEC.md)).

**E5 — `frame_count` u32 overflow + `0` streaming sentinel.** The
`Header.FrameCount` field (offset `0x1A`–`0x1E`, u32 LE) maxes out at
4,294,967,295 frames (~4.29G). At 50 fps that's ~85M seconds (~2.4
years) of continuous capture — far beyond any practical archive, but the
u32 boundary is real: a writer bug that exceeds u32 produces
undefined-looking parsing downstream. Two interpretations of the field,
both verified in `zmbv-core/src/footer.rs::parse_from_end`:

* **`0`** — still-streaming. The writer does not yet know the final
  count; the parser reads every entry actually on disk via its
  `if declared_count == 0 { max_entries as u32 }` branch
  (`zmbv-core/src/footer.rs:117`). Readers prefer the
  footer-index-derived count over the header field when they disagree.
* **`> 0`** — an explicit finite frame count. The parser uses
  `(declared_count as usize).min(max_entries)` to clamp to what's on
  disk and surfaces `FooterIndexWrongCount` if `declared ≠ entries-read`
  (`zmbv-core/src/footer.rs:143`).

**Authority rule:** the footer-index count is authoritative; the header
field is informational (covers the case where the writer back-patched
the header after dropping frames). **Writer guidance:** if your actual
frame count is at or near `u32::MAX`, use the streaming sentinel `0`
instead of overflowing — the parser's non-zero branch makes no attempt
to recover from a near-max declared count, while the `0` branch
degrades gracefully regardless of file size.
