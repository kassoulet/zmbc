# The ZMBC Container Format

> This document defines the `.zmbc` flat-binary container format —
> its layout, semantics, safety rules, and the inner video bitstream dialect.

---

## Why ZMBC? — Rationale

The `.zmbc` format was purpose-built because **no existing container meets all of
the project's requirements simultaneously**. Here's what each alternative falls
short on, and why a custom format was the right call.

### 1. Pixel-perfect preservation demands self-description

Captures arrive in non-standard dimensions (320×200, 384×272, arcade
layouts) and non-standard pixel formats (pal8, RGB555, RGB565, RGB888,
XRGB8888). Standard containers bury the pixel format in codec-private data or
don't carry it at all — decoders guess `bpp` from a CLI argument or a filename
heuristic like `_32bpp`. `.zmbc` puts the pixel format, dimensions, and **exact
rational framerate** (e.g. `30000/1001`, never `29.97`) directly in a 32-byte
header so no out-of-band knowledge is needed to decode correctly.

### 2. No existing container is simple enough for zero-dependency Wasm

The web player compiles the entire decoder to WebAssembly and range-requests the
file from S3-compatible object storage. Parsing EBML/Matroska or ISOBMFF/MP4 in Wasm requires
shipping a non-trivial parser (extra KiB, extra attack surface). AVI's RIFF
chunking is simpler but still requires walking LIST/movi trees with 8-byte
alignment padding. `.zmbc` is a **flat binary**: header → index → frame blocks → optional metadata.
A reader that only wants frame 42 can read the 12-byte `"ZIDX"` chunk header
right after the header chunk (§E.7 at-start layout), read the index in one
range request, then fetch exactly the frame blocks it needs.
Parsing is a few `read_u32_le` calls — no tree walking, no padding, no chunk
IDs.

### 3. Lockstep A/V eliminates sync drift by construction

Standard containers store audio and video in independent tracks with
presentation timestamps. Drift creeps in when a player's clock interpolates
between independent streams, or when the container's timebase doesn't divide the
framerate evenly. `.zmbc` places audio **inline in every frame block**: each
frame carries exactly its time-slice of FLAC audio. There is no separate audio
track, no timestamp interpolation, and therefore no possible A/V sync drift.

### 4. Per-chunk CRC-32C integrity is mandatory for archival

A bit-flipped byte in a decade-old capture is data loss. `.zmbc` wraps
every top-level block in a fourcc-chunked `[name / length / CRC-32C /
content]` envelope (see [Fourcc-Chunked Container](#fourcc-chunked-container-a17)
below). Each chunk carries its own CRC-32C over its content bytes,
verified independently at parse time as a hard error — no global stream
CRC to invalidate when metadata is updated independently of the
video/audio payloads. The polynomial is CRC-32C (Castagnoli), chosen
because it's a single instruction on x86-64 (SSE4.2) and ARMv8 — so
per-chunk verification is effectively free.

### 5. At-start index enables one-read bootstrap + efficient seeking

A player that wants frame 500 in a 1000-frame file shouldn't download the whole
thing. The `.zmbc` index is a single fourcc-wrapped `"ZIDX"` chunk placed
**immediately after the `"ZMBC"` header chunk** (§E.7) — so a reader can
download the header + index in one read and know every GOP's byte offset,
size, and frame count before fetching a single frame block. When encoding,
the encoder reserves the fixed-size ZIDX chunk right after the header and
rewrites it in place once all GOPs are written — at its **exact** size,
compacting the tail so no zero padding survives in or after the chunk (a
wrong CRC on the chunk means the index is bogus — mid-write or corrupted —
and readers fall back to sequential scanning). Readers compute the GOP
stream end from the Σ of the entry sizes, which lets appended chunks (e.g.
`"META"`) live after the GOPs without disturbing any offset. Matroska's Cues element serves a similar
purpose but requires parsing EBML to find it. The at-start placement is
unconditional — the `"ZIDX"` chunk always follows the `"ZMBC"` header chunk
(no header flag selects it).

### Summary

| Requirement | Matroska/EBML | AVI/RIFF | ISOBMFF/MP4 | `.zmbc` |
|---|---|---|---|---|
| Self-describing (pix fmt, exact rational fps) | Partial | No | Partial | ✓ |
| Flat-binary, zero-dependency Wasm parse | No | Partial | No | ✓ |
| Lockstep A/V (drift-proof) | No | No | No | ✓ |
| Per-chunk CRC-32C integrity | No | No | No | ✓ |
| Seek index, no full-file scan | Cues (EBML parse) | No | Moov (at start) | ✓ (§E.7 at start) |
| Web range-request friendly | Partial | No | Partial | ✓ |

---

## Fourcc-Chunked Container

Every top-level block in a `.zmbc` file is wrapped in a uniform
**fourcc-chunked envelope** — a 12-byte header followed by the block's
content:

```
[ 4B fourcc name ] [ 4B length u32 LE ] [ 4B CRC-32C ] [ content (length bytes) ]
```

This RIFF-inspired design serves three goals:
- **Self-describing:** a hex dump at any offset reveals the fourcc, size,
  and CRC of the surrounding chunk.
- **Metadata-updateable:** updating the metadata block only re-computes
  the `"META"` chunk's CRC — no other blocks are affected.
- **Forward-compatible:** unknown fourcc types can be skipped safely by
  reading the 12-byte header and seeking past `length` bytes.

### Chunk Header (12 bytes, fixed)

| Offset | Size | Field | Notes |
|--------|------|-------|-------|
| `0x00` | 4 | `name` | Four-character ASCII code. Three-letter codes are right-padded with `\0` (e.g. `b"GOP\0"`); four-letter codes use all four bytes (e.g. `b"ZMBC"`, `b"ZIDX"`). The first chunk's name `b"ZMBC"` serves as both chunk type and file magic. |
| `0x04` | 4 | `length` | u32 LE — byte length of `content` (NOT including this 12-byte header). |
| `0x08` | 4 | `crc32c` | u32 LE — CRC-32C (Castagnoli) of `content`. Verified at parse time as a hard error. |

**CRC domain:** `crc32c` covers only the `content` bytes — NOT the 12-byte
chunk header itself. This means the CRC can be pre-computed from the
content before the header is written.

**Implementation:** `zmbc-core/src/chunk.rs` — `ChunkHeader` type,
`write_chunk` / `read_chunk` / `verify_chunk_crc` helpers.

### Chunk Types

| Fourcc | Block | Content | CRC behaviour |
|---|---|---|---|
| `"ZMBC"` | Header | 32 bytes: `VERSION` through `reserved`. The 4-byte `"ZMBC"` fourcc itself serves as file magic. | One-time write |
| `"GOP\0"` | GOP block | 28-byte lead-in (`GOP_LEADIN_SIZE` in `zmbc-core/src/gop_block.rs`) + optional 15-byte §6.35 `GopTimeAudio` + `gop_video_payload` + `gop_audio_payload` | CRC-32C over the entire content (lead-in + time-audio + video + audio). |
| `"META"` | Metadata | Null-separated `name=value` pairs (e.g. `title=My Capture\0author=Alice\0`). No internal magic — the fourcc suffices. | **Re-computed** whenever metadata is updated |
| "ZIDX" | Index | §E.7: located **immediately after the `"ZMBC"` header chunk** (always — no header flag selects the placement); content is exactly `u32 LE entry_count` + per-GOP 5-byte entries (`u32 LE keyframe_block_size | u8 frame_count`) with **no sentinel** and **no zero padding** (the reservation is compacted at finalize). A CRC mismatch on this chunk means the index is bogus (readers fall back to sequential scanning). GOP count is capped at 255 frames/GOP (the `u8 frame_count`). | CRC-32C over the entire content |

### Metadata Format — null-separated `name=value`

The `"META"` chunk content is a flat byte string of null-separated
`name=value` pairs, designed for trivial parsing with zero dependencies:

```
name1=value1\0name2=value2\0...\0nameN=valueN
```

**Encoding:** UTF-8. All names and values are valid UTF-8 strings.

**Separator:** The null byte `\0` (ASCII NUL, `0x00`) separates each
`name=value` pair. The content ends after the last pair — empty entries
(adjacent `\0` bytes, or a leading/trailing `\0`) create a zero-length
string with no `=` sign and SHOULD be ignored by readers.

**No escaping:** `=` and `\0` are reserved delimiters and MUST NOT appear
inside names or values. There is no escape mechanism — writers select
keys and values that do not embed these bytes.

**Ordering:** Unspecified. Pairs may appear in any order. Readers MUST
NOT assume any particular ordering. Duplicate names are permitted;
the last occurrence wins (later pairs override earlier ones).

**Empty content:** A metadata chunk with `length = 0` means no
metadata — equivalent to the chunk being absent. Readers MUST handle
empty metadata content gracefully.

**Suggested keys** (not exhaustive — writers may add any key):

| Key | Value |
|---|---|
| `title` | Human-readable capture title |
| `author` | Creator / demogroup name |
| `tags` | Comma-separated tag list |
| `date` | Capture date in ISO 8601 (`YYYY-MM-DD`) |
| `thumbnail_frame` | Frame number to use as thumbnail (u32 decimal) |

### File Layout

```
["ZMBC" chunk] ["ZIDX" chunk] ["GOP\0" chunk₀] … ["GOP\0" chunkₙ] ["META" chunk?]
```

The first 4 bytes of the file are `b"ZMBC"` — serving as both the
fourcc chunk type and the file magic. A reader confirms the file is
a `.zmbc` by reading the first chunk header, then reads the header
content (VERSION onward).

**Why `"ZMBC"` as the first chunk name:** `b"ZMBC"` at byte 0 serves as
both the chunk type identifier AND the familiar file magic — tools that
check for the `"ZMBC"` signature at offset 0 work unchanged. The 4-byte
`"ZMBC"` is the chunk fourcc; the header content is 32
bytes.

**Net overhead:** 12 bytes per block. A 60-second 60-fps capture at the
default `K = 255` is ~3.6k frames ≈ 15 GOP chunks, plus the `"ZMBC"`, `"ZIDX"`
and (optional) `"META"` chunks — 18 chunks × 12 bytes ≈ **216 bytes** total.
Negligible.

---

## Layout

A `.zmbc` file is a sequence of fourcc-wrapped chunks (see [Fourcc-Chunked
Container](#fourcc-chunked-container-a17) above):
**`["ZMBC" chunk] → ["ZIDX" chunk] → ["GOP\0" chunks …] → ["META" chunk?]`**.

### Header — wrapped in a `"ZMBC"` chunk

The header chunk is always the first block in the file. Its fourcc
`b"ZMBC"` serves as both chunk type and file magic. The content is 32 bytes
of header fields (VERSION through reserved):

```mermaid
packet-beta
0-15:     "Version: 1"
16-31:    "Width"
32-47:    "Height"
48-55:    "Pixel Format"
56-63:    "Compression Type"
64-71:    "Audio Codec"
72-79:    "Audio Channels"
80-87:    "Audio Bits/Sample"
88-119:   "Audio Sample Rate"
120-151:  "Framerate Numerator"
152-183:  "Framerate Denominator"
184-215:  "Frame Count"
216-223:  "Flags"
224-231:  "Display Aspect Ratio"
232-255:  "GOP Count (u24 LE)"
```

**Offset convention.** Every offset in this document is **relative to the
start of the enclosing chunk's content** — for the header, byte `0x00` is the
`Version` field, *after* the 12-byte chunk wrapper whose fourcc is the `"ZMBC"`
magic. Rust source in `zmbc-core` sometimes quotes **magic-inclusive** offsets
instead (content offset + 4, the layout `ZmbcHeader::read` sees because
`read_auto` prepends `MAGIC` before parsing), so `header.rs` calls the flags
byte `0x1F` where the table below calls it `0x1B`. Both describe the same byte.
Earlier revisions of this document mixed the two conventions without saying so;
the content-relative numbers below are authoritative.

**Field reference** (32 bytes — the 4-byte `"ZMBC"` magic is the chunk
fourcc, not part of the header content):

| Offset (from chunk content start) | Size | Field | Notes |
|--------|------|-------|-------|
| `0x00` | 2 | Version | u16 LE = **1** |
| `0x02` | 2 | Width | u16 LE (arbitrary low-res targets) |
| `0x04` | 2 | Height | u16 LE (arbitrary low-res targets) |
| `0x06` | 1 | Pixel Format | `0x08` pal8 · `0x0F` RGB555 · `0x10` RGB565 · `0x18` RGB888 (24bpp, BGR) · `0x20` XRGB8888 |
| `0x07` | 1 | Compression Type | `0x00` Zlib (baseline re-encode) · `0x01` Zstd (deep-packed) |
| `0x08` | 1 | Audio Codec | `0x00` None · `0x01` FLAC (frame-locked slices) · `0x02` PCM · `0x03` Opus |
| `0x09` | 1 | Audio Channels | `0` if no audio |
| `0x0A` | 1 | Audio Bits/Sample | `0` if no audio |
| `0x0B` | 4 | Audio Sample Rate | u32 LE, Hz; `0` if no audio, otherwise `1000..=384000` (readers reject anything else). The rate the **stored** stream decodes to — **always `48000` for Opus**, whatever the source capture's rate, because every Opus writer resamples (see the Opus section's writer contract). R.8 sample math reads this field, so a writer that stored the *source* rate here would describe a timeline its own payload does not fill |
| `0x0F` | 4 | Framerate Numerator | u32 LE (e.g. `30000`) |
| `0x13` | 4 | Framerate Denominator | u32 LE (e.g. `1001`) — **exact rational, no drift** |
| `0x17` | 4 | Frame Count | u32 LE; `0` = unknown / still streaming |
| `0x1B` | 1 | Flags | bit6 (`FLAG_AUDIO_PAYLOAD_RAW`) = `gop_audio_payload` is stored **raw** (FLAC/Opus bytes with no zlib/zstd wrapper — set by all modern encoders). Other bits are reserved (see E6 below) |
| `0x1C` | 1 | **Display Aspect Ratio** | `0x00` `PAR_SQUARE` (1:1 pixels, default) · `0x01` `PAR_4_3` (non-square pixels — DOS 320×200 / 640×400; see [Display Aspect Ratio (PAR)](#display-aspect-ratio-par) below) |
| `0x1D` | 3 | **GOP Count** | u24 LE (low 24 bits of the header's GOP count); `0` = unknown / not yet back-patched. Cross-checked against the `"ZIDX"` entry count — a mismatch marks the index stale |

Total header content: 32 bytes. Wrapped in a 12-byte `"ZMBC"`
chunk, the total on-disk size is 44 bytes. The `"ZMBC"` fourcc at byte 0
serves as file magic — readers check for `b"ZMBC"` at the start of the
file.

The pixel format and audio parameters are **carried in the stream** — decoders
never guess `bpp` from a CLI argument or a filename heuristic. The framerate is
an exact numerator/denominator pair, so NTSC-derived rates (`30000/1001`,
`24000/1001`) are preserved bit-for-bit rather than quantized to a decimal.

### Display Aspect Ratio (PAR)

The header byte at offset `0x1C` (within the header content) is the **Pixel Aspect Ratio (PAR) hint**.
PAR describes the shape of an individual pixel relative to the displayed
output; the **Display Aspect Ratio (DAR)** is then derived as
`DAR = (width × PAR) / height` — equivalently `DAR = SAR × PAR` where
`SAR = width / height` is the storage aspect ratio. With `PAR_4_3`, the
PAR value applied is `5/6` (width:height = 5:6, i.e. the pixel is
6:5 = 1.2× taller than wide).

| Value | Constant | Meaning |
|-------|----------|---------|
| `0x00` | `PAR_SQUARE` | Square 1:1 pixels. **Default** when the field is absent. |
| `0x01` | `PAR_4_3` | Non-square pixels — each pixel is **taller than wide** (height:width = 6:5 = 1.2:1, equivalently width:height = 5:6 ≈ 0.833:1). The captured framebuffer is squashed vertically to 4/3 of native aspect and the player stretches it back. The classic DOS 320×200 / 640×400 case: stored 320×200 is **displayed** as 320×240 = 4:3, so `DAR = 4:3`. |

A writer sets `PAR_4_3` whenever the source has non-square pixels and the
intended display is 4:3. The encoder auto-detects this for common DOS
resolutions (320×200, 640×400 — see task T.7 in ``);
all other resolutions default to `PAR_SQUARE`. The field exists so the
**player doesn't have to guess** from `width/height` alone — a 320×240
framebuffer is genuinely 4:3 (square pixels) and would be displayed
incorrectly if the player assumed "320 → 4:3". A reader that ignores
`display_aspect_ratio` reverts to the "320/640 → 4:3 else square"
heuristic and may display the wrong aspect ratio for non-DOS captures.

The 3 reserved bytes at `0x21..0x23` (within the header content) are reserved for future header
extensions. See E6 below for the writer/reader contract on reserved bytes.

### GOP Block Layout — one `"GOP\0"` chunk per GOP

Each GOP is wrapped in a `"GOP\0"` chunk whose CRC-32C covers the entire
content (lead-in + optional §6.35 time-audio block + video payload + audio
payload). Integrity is provided by the `"GOP\0"` chunk wrapper's CRC-32C.

#### `"GOP\0"` chunk content

```mermaid
packet-beta
0-7:     "flags"
8-39:    "gop_video_compressed"
40-71:   "gop_video_uncompressed"
72-103:  "keyframe_decompressed"
104-119: "frame_count"
120-151: "gop_audio_compressed"
152-183: "gop_audio_uncompressed"
184-199: "gop_width"
200-215: "gop_height"
216-223: "gop_par"
```

| Size | Field | Notes |
|------|--------------------------|-------|
| 1 | `flags` | u8 bit 0 = keyframe (set on **every** GOPBlock — each GOP opens with a keyframe); bit 2 = GOPBlock layout marker (`FRAME_FLAG_GOP_BLOCK = 0x04` in `zmbc-core/src/gop_block.rs`, **must** be set on every GOPBlock); bits 1, 3–7 reserved (see E2) |
| 4 | `gop_video_compressed` | u32 LE — bytes of the zlib/zstd-compressed GOP video stream |
| 4 | `gop_video_uncompressed` | u32 LE — pre-compression video size; required by Zstd, also caps the 8192 max pixel dimension; decompressed output for the §3.2 bomb check |
| 4 | `keyframe_decompressed` | u32 LE — within the decompressed `gop_video_uncompressed` bytes, the prefix consumed by the keyframe body. Tells the decoder where delta 1's opcode stream starts. |
| 2 | `frame_count` | u16 LE — number of video frames in this GOP. Typically `K` (= `--keyframe-interval`), but the **last** GOP in the file may carry `frame_count <= K` for a non-multiple-of-`K` total frame count. u16 caps at 65,535 — far above the §E.7 GOP cap of 255 frames. |
| 4 | `gop_audio_compressed` | u32 LE — bytes of the GOP audio payload. When `HeaderFlags::AUDIO_PAYLOAD_RAW` (bit6) is set this is the **raw** FLAC/Opus byte count; legacy files store a zlib/zstd-compressed stream here. **`0` if `AudioCodec = None`.** |
| 4 | `gop_audio_uncompressed` | u32 LE — PCM bytes of the decoded GOP audio stream. **`0` if `AudioCodec = None`.** Caps the post-decompression PCM size for the bomb check. |
| 2 | `gop_width` | u16 LE — actual width of this GOP's frames. MUST be ≤ header `width`. |
| 2 | `gop_height` | u16 LE — actual height of this GOP's frames. MUST be ≤ header `height`. |
| 1 | `gop_par` | u8 — pixel aspect ratio for this GOP (same encoding as header's `display_aspect_ratio` byte). `0xFF` = inherit from header. |

`gop_width` and `gop_height` MUST each be ≥ 1 and ≤ the header's `width` /
`height` (the header stores `max(widths)` / `max(heights)` for a `--multi-res`
file, so this holds by construction). Readers **MUST** reject a lead-in that
violates it before sizing any allocation from these fields — they are what
every decode path passes to `ZmbzDecoder::new_with_pixel_format`, and the
chunk CRC-32C is no defence because whoever crafts the lead-in computes the
matching CRC. Enforced in `zmbc-core/src/gop_block.rs::read_gop_block`
(absolute `MAX_DIMENSION` bound) and, where the caller has the header, against
the header's own dims via `GopBlock::validate_against_header`.

#### extension — optional per-GOP pixel format (1 byte)

When the header's `HeaderFlags` bit 5 (`FLAG_PER_GOP_PIXEL_FORMAT`, `0x20`) is
set, a **1-byte `gop_pixel_format` field follows `gop_par`** at lead-in offset
`0x1C`, extending the lead-in to 29 bytes. The byte holds this GOP's
`PixelFormat` value (same encoding as the header's byte at content offset
`0x06` — e.g. `0x08` pal8, `0x10` RGB565), and an unknown value is
hard-rejected with `UnknownPixelFormat` exactly like the header's byte
(`read_gop_block`) — readers never fall back to the header format. When the
flag is clear the field is absent and every GOP uses the header's global
`pixel_format`.

This is what the encoder's per-GOP pal8 auto-detection emits: a capture whose
header is RGB565 but whose low-colour GOPs are cheaper as pal8. A decoder that
ignores the flag and skips this byte misparses the rest of the GOP by one byte;
the mismatch surfaces as a `ChunkCrcMismatch`, not as silent corruption.
Implementation: `zmbc-core/src/gop_block.rs` (write path `GopBlock::write`,
read path `read_gop_block` step 2b), resolved for decode at
`zmbc-core/src/seekable.rs`.

After the lead-in (and the byte and §6.35 block when present), in
declared order:

| Size | Field | Notes |
|-------------------------------|----------------------|-------|
| `gop_video_compressed` | `gop_video_payload` | One zlib or zstd stream spanning `keyframe ++ delta_1 ++... ++ delta_{frame_count - 1}` concatenated uncompressed-byte-for-byte. |
| `gop_audio_compressed` | `gop_audio_payload` | When `HeaderFlags::AUDIO_PAYLOAD_RAW` (bit6) is set: the **raw payload** — one continuous FLAC stream spanning the GOP's audio (for `AudioCodec = Flac`) or one stream of raw §6.35 Opus packets (for `AudioCodec = Opus`, see the Opus section below). Legacy files (bit6 clear) wrap the same bytes in one zlib or zstd stream; readers sniff the magic (`28 B5 2F FD` zstd / `78 xx` zlib) and decompress only when needed. The total uncompressed PCM is exactly the sum of `floor((n+1) * R) - floor(n * R)` samples for `n in 0..frame_count - 1` (with `R = audio_sample_rate * denominator / numerator` from the header rational framerate — see R.8 / ). Per-frame audio boundaries are recovered at decode time from that math; **they are not stored on disk.** |**CRC domain — the `"GOP\0"` chunk's CRC-32C covers the entire chunk content:**
lead-in + optional §6.35 `GopTimeAudio` block + `gop_video_payload` +
`gop_audio_payload`. The chunk wrapper's CRC is verified at parse time as
a hard error — see [`ChunkCrcMismatch`][./zmbc-core/src/error.rs].

**Inner decompressed video layout.** Decompressing `gop_video_payload`
yields exactly `gop_video_uncompressed` bytes. The decoder splits them at
the `keyframe_decompressed` boundary:

* Bytes `[0.. keyframe_decompressed]` — keyframe body: flags byte
 (`KEYFRAME` always set here), optionally a 768-byte pal8 palette, then
 raw planar pixel layout. Decoded as a full snapshot (sets
 `prev_frame`).
* Bytes `[keyframe_decompressed.. gop_video_uncompressed]` — the
 `frame_count - 1` concatenated delta opcode streams for this GOP, one
 per intra-GOP frame. Boundaries between deltas are inferred by walking
 opcodes — SKIP (1 byte) / MV (3 bytes) / XOR (`2 + entries`) / RAW
 (`1 + bw * bh * bppb`) — per
 [Delta Opcode Stream](#delta-opcode-stream). The walk is bounded by
 `gop_video_uncompressed`: after that many bytes consumed, exactly
 `frame_count - 1` deltas have been parsed.

**GOP size decoder-side.** Each GOPBlock's `frame_count` is the
authoritative count of frames in this GOP. The decoder reads it directly
from the lead-in — there is no need to count DeltaFrameBlocks (they don't
exist on disk). For varying-K files (rare — e.g. last-GOP padding for a
non-multiple-of-`K` total frame count), the reader honors each GOPBlock's
own `frame_count`; the reader's `N / K`-based GOP lookup is replaced
by an O(N/K) cumulative scan when `K` varies (matching the O.9a fallback
path for seek-to-frame).

**Encoder buffering (writer-side).** The encoder buffers at least one
full GOP's frames (keyframe + `frame_count - 1` deltas) plus the GOP's
full PCM audio block before writing the GOPBlock. Memory cost is bounded
by GOP size times `(w * h * bppb)` for the keyframe, the per-delta motion
/ XOR bounds, the per-delta FLAC-decoded PCM (
`frame_count * samples_per_frame * channels * bytes_per_sample`), and the
GOP FLAC encoder's working set — same order of magnitude as the prior O.9
in-RAM model but with the FLAC overhead now paid once per GOP instead of
`frame_count` times.

Exposing `flags & 0x01 = 1` on every GOPBlock still lets the reader and
the at-start seek index classify a GOP's beginning **without
decompressing its payload** — the basis for fast seeking — even though
`DeltaFrameBlock`s are gone.

#### §6.34 per-GOP dimensions — historical note on flag-gating

Per-GOP `gop_width` / `gop_height` / `gop_par` (documented in the main
`GOPBlock` table above) shipped in commit `9a772b2` as an
**unconditional** part of the 28-byte lead-in — every GOP carries these
three fields regardless of any flag; there is no `HeaderFlags` bit for
them. An earlier draft of this document proposed gating them behind a
`HeaderFlags::PER_GOP_DIMENSIONS` bit, with a conditional 27-vs-32-byte
lead-in — **that gating was never implemented**, and is not planned. No
shipped reader has ever supported parsing a 27-byte GOP-atomic lead-in; do
not reintroduce one.

Bit 2 (`0x04`) was later allocated for a different purpose:
`FLAG_HAS_PER_GOP_VARIANTS` is a **meta-bit**, not a layout gate. It
says "the per-GOP values in this file may differ from the header's", so a
decoder can decide in O(1) whether it needs to track them, and `verify` can
tell an intentional multi-res file from a writer bug. The dimension fields
are present either way.

#### §6.35 extension — per-GOP framerate + audio parameters

**Status:** Landed (milestone 1 — wire format + reader/writer/verify;
the writer emits uniform per-GOP values, see below). Tracked in
[`ROADMAP.md` §6.35](./ROADMAP.md#635-per-gop-framerate--audio-params-support-vfr--writer-side-uniformity-auditing).

Two new `HeaderFlags` bits gate an **optional 15-byte block** appended
immediately after the (always-present) 28-byte lead-in:

| Bit | Constant | Meaning |
|---|---|---|
| 3 (`0x08`) | `FLAG_PER_GOP_FRAMERATE` | Writer capability: per-GOP framerate values are meaningful / audited by `verify`. |
| 4 (`0x10`) | `FLAG_PER_GOP_AUDIO` | Writer capability: per-GOP audio params are meaningful / audited by `verify`. |

**Interpretation (A) — full block or nothing.** When **either** bit 3 or
bit 4 is set, the **full** 15-byte block is emitted on every GOP — the
two bits are advisory metadata about writer capability (audited by
`verify`), not independent sub-block gates. When **neither** bit is
set, the block is entirely absent and the lead-in stays 28 bytes.

**Block layout (15 bytes, immediately after the 28-byte lead-in):**

```mermaid
packet-beta
0-31:  "gop_framerate_num"
32-63: "gop_framerate_den"
64-71: "gop_audio_codec"
72-79: "gop_audio_channels"
80-111: "gop_audio_sample_rate"
112-119: "gop_audio_bits_per_sample"
```

| Offset (from block start) | Size | Field | Notes |
|---|---|---|---|
| `0x00` | 4 | `gop_framerate_num` | u32 LE — per-GOP framerate numerator. Uniform writer: verbatim copy of `header.framerate.num`. |
| `0x04` | 4 | `gop_framerate_den` | u32 LE — per-GOP framerate denominator. |
| `0x08` | 1 | `gop_audio_codec` | u8 — per-GOP `AudioCodec` enum value. |
| `0x09` | 1 | `gop_audio_channels` | u8 — per-GOP channel count. |
| `0x0A` | 4 | `gop_audio_sample_rate` | u32 LE — per-GOP sample rate (Hz). |
| `0x0E` | 1 | `gop_audio_bits_per_sample` | u8 — per-GOP bit depth (8/16/24/32). |

**No sentinel values** — every field always carries a real value. This
block does NOT reuse §6.34's `gop_par = 0xFF` "inherit from header"
convention.

**Reachable lead-in sizes.** §6.34's dims are unconditional (see the
historical note above), so the lead-in's length is decided by two independent
header flags — bit 5 and the bit-3/bit-4
disjunction (§6.35 `GopTimeAudio`) — giving four reachable sizes:

| (bit 5) | §6.35 (bit 3 or 4) | Lead-in bytes |
|---|---|---|
| clear | clear | **28** |
| **set** | clear | **29** (28 + 1) |
| clear | **set** | **43-byte** (28 + 15) |
| **set** | **set** | **44** (28 + 1 + 15) |

The order on the wire is fixed: 28-byte lead-in, then the byte, then the
§6.35 block. Neither a lead-in of 27 bytes nor one of 42 bytes is producible by
any shipped writer or expected by any shipped reader — an earlier draft of this
section described a 4-row size table (27/32/42/47) that assumed §6.34 was also
flag-gated; it wasn't. An earlier revision of *this* paragraph then listed only
28 and 43, omitting entirely. The table above is authoritative and
matches `zmbc-core/src/gop_block.rs`.

**Writer contract (milestone 1).** The encoder is CFR / single-audio-
rate only today (no per-segment resampling exists). When
`--per-gop-time-audio` is passed, every GOP's 15-byte block is a
**verbatim copy** of the header's own `framerate` / `audio_*` fields.
Producing genuinely varying per-GOP values (e.g. from a future
per-segment VFR encode or a multi-input `--concat`) is not yet
implemented for the §6.35 framerate/audio block — the format and the
`verify` audit are ready for it; the encoder is not yet a source of it.

> **§6.32 `--multi-res` note:** Per-GOP **dimensions** (`gop_width` /
> `gop_height` / `gop_par`) DO vary across GOPs when `--multi-res` is
> passed — each input's native resolution is preserved in its own GOP(s),
> and the header stores `max(widths)/max(heights)`. This is the §6.34
> per-GOP-dimensions feature in its first production use. The §6.35
> per-GOP **framerate/audio** block is orthogonal and still emits
> uniform values; a future `--per-gop-time-audio` + multi-rate source
> would be the first to vary it.

**`verify` audit invariant.** For every GOP whose block is present,
`verify` compares its fields against the header's; a mismatch found
when the corresponding flag bit is unset on the header is reported as a
WARN (one batched summary line always; per-GOP detail under
`--verbose`) and fails the exit code. This catches a writer bug that
would otherwise let a non-conforming GOP slip through silently.

**Backward compatibility.** A reader that doesn't know about this block
and is handed a §6.35-active file would treat the block's 15 bytes as
the start of `gop_video_payload`, shifting every subsequent read by 15
bytes — the resulting CRC-32C mismatch (the domain no longer aligns
with the actual payload bytes) surfaces as a hard `ChunkCrcMismatch`
rather than silent corruption. This is the same unconditional-format-
change precedent §6.34 already established (`Version` stays `1`; the
format is unreleased WIP with no production data at risk).

**Cross-references:** [`ROADMAP.md` §6.35](./ROADMAP.md#635-per-gop-framerate--audio-params-support-vfr--writer-side-uniformity-auditing)
(full design discussion) · §6.32 (`--concat` — the audit invariant
applies across stitched inputs) · §6.33 (streaming-memory audit) ·
[`ARCHITECTURE.md` §B.1](./ARCHITECTURE.md#41-peak-decode-memory-formula)
(peak memory formula, audio-ring term).

### Audio-Slice Semantics (FLAC — Per-GOP)

`gop_audio_payload` is a **complete, standalone FLAC stream** spanning
the GOP's full audio segment — `fLaC` magic bytes, STREAMINFO metadata
block, and all compressed audio frames for the GOP's frames, decoded into
one continuous PCM stream when the FLAC decoder finishes the GOP. There
is exactly **one such stream per GOP** (current GOP-atomic) — no per-frame
mini-FLAC streams, no per-frame STREAMINFO repeats.

**Per-GOP overhead.** A standalone FLAC stream carries a ~42-byte fixed
header (`fLaC` + STREAMINFO block). At the default GOP interval — `K =
min(round(10 × fps), 255)`, i.e. ~10 seconds of video capped by the §E.7
255-frame limit — that is ~42 bytes per GOP, a negligible overhead compared to
the ~2.0–2.5 KiB/s the prior per-frame layout paid (`E3` below). The savings
are exactly `42 × (K − 1)` bytes per GOP not spent on repeated `fLaC` magic +
STREAMINFO headers.

**Per-frame PCM slicing (decoder-side).** A reader slices the decoded
GOP PCM into per-frame audio chunks using the header's exact rational
framerate `num/den` and the `audio_sample_rate` field, via the
deterministic floor math `floor((n+1) * R) - floor(n * R)` where
`R = audio_sample_rate * denominator / numerator` is the exact
samples-per-frame ratio (locked at. The math gives:

* **Per-frame PCM sample count** for the `n`-th GOP-relative frame —
 returned to the caller on `next_frame()`. With one minor exception:
 the **last frame in the file** may carry any residual samples (the
 R.8 surplus-tail attachment rule).
* **Boundary consistency** — the sum of decoded PCM samples for the GOP
 must match `gop_audio_uncompressed` exactly. If a reader computes
 `sum_{n=0..frame_count-1} floor((n+1)*R) - floor(n*R)
 < gop_audio_uncompressed / bytes_per_sample`,
 the residual is attached to the last GOP frame by the R.8
 surplus-tail rule.

**STREAMINFO vs header.** The GOP's FLAC stream's STREAMINFO block may
disagree with the container header's `AudioSampleRate` /
`AudioChannels` / `AudioBitsPerSample`. The STREAMINFO inside the GOP's
FLAC stream is **normative** — the container header's audio fields are
metadata hints for quick inspection. Decoders MUST use the STREAMINFO
from the GOP's decoded audio for sample-rate / channels / bits (and not
invent a third truth from the header field if the FLAC stream
disagrees).

**Seeking inside a GOP.** The GOP-atomic layout does not store per-frame
audio boundaries on disk. A reader seeking to the `n`-th frame of a GOP
must **decode the GOP audio from sample 0 up to frame `n`** (linear seek
within the GOP). This matches the existing O.9 video seek behavior
(decoding forward from the GOP's keyframe) — audio rides along. For
seeks to a new GOP entirely, the new GOPBlock is fetched and decoded
from its start.

**Audio codec absent.** When the header's `AudioCodec = None`
(`0x00`), **every** GOPBlock writes `gop_audio_compressed = 0`,
`gop_audio_uncompressed = 0`, and `gop_audio_payload` is empty.
`frame_count` is still meaningful — the GOP carries `frame_count`
keyframes-only video frames. The header enforces audio_channels /
audio_sample_rate / audio_bits_per_sample = 0 — readers treat empty
audio fields uniformly via `InvalidAudioParams` rejection at open time
(`zmbc-core/src/header.rs::ZmbcHeader::read`).

### Audio-Slice Semantics (Opus — Fixed-Duration §6.35 Packets, Per-GOP)

When the header's `AudioCodec = Opus` (`0x03`), `gop_audio_payload` is the
GOP's raw Opus packets back-to-back — no Ogg container, no OpusHead /
OpusTags pages, and (with `FLAG_AUDIO_PAYLOAD_RAW` set) no zlib/zstd
wrapper. Legacy files with the flag clear wrap the packet stream in one
zlib/zstd stream; readers sniff the magic and decompress only when needed.
A **packet table** (`GopOpusPackets` on the `GopBlock`, §6.35) carries the
sync metadata. **Position on the wire:** the table sits immediately after the
§6.35 `GopTimeAudio` block, and is present exactly when that block's
`gop_audio_codec` field is `Opus` (`0x03`) — it is *not* gated by the header's
`AudioCodec`, and it does not exist without the §6.35 block. This is why the
encoder always emits the §6.35 block (and sets `FLAG_PER_GOP_AUDIO`) for Opus
files even though the values are uniform: without it a decoder has nowhere to
find the table. Read path: `zmbc-core/src/gop_block.rs::read_gop_block` step
2d; write path: `GopBlock::write`.

So an Opus GOP chunk's content is, in order: 28-byte lead-in · optional 
`gop_pixel_format` byte · 15-byte `GopTimeAudio` · this packet table
(`8 + 2 × packet_count` bytes) · `gop_video_payload` · `gop_audio_payload`.

Table layout:

| Field | Type | Notes |
|---|---|---|
| `pre_skip` | `u16` LE | Opus encoder lookahead / delay in samples at the audio sample rate (canonical 48000 Hz). |
| `gop_audio_samples` | `u32` LE | Samples **per channel** this GOP carries. Authoritative for the decoded length. |
| `packet_count` | `u16` LE | Number of packets, `N` = `ceil((gop_audio_samples + pre_skip) / 960)`. Readers also accept the legacy `ceil(gop_audio_samples / 960)` (see below) and reject anything else. |
| `packet_lens[i]` | `u16` LE × `N` | Byte length of packet `i`; the decompressed payload is exactly `Σ packet_lens[i]` bytes. |

**Packets are a fixed 960 samples (20 ms at 48 kHz) and are NOT aligned to
video frames.** Only the GOP's trailing packets are zero-padded, to round the
tail up to a whole packet and to flush the encoder. `packet_count` is therefore
independent of `frame_count`.

**Writer contract.** The encoder concatenates the GOP's PCM, resamples it to
48 kHz seeded from the GOP's absolute position (so a GOP encoded on any
worker matches a single file-spanning pass), pads or truncates it to the
GOP's exact R.8 frame span, then encodes `ceil((span + pre_skip) / 960)`
packets with **one persistent `opus::Encoder` per GOP**. Padding to the frame
span is mandatory: a source whose audio is shorter than its video (trailing
video-only frames are common) must still fill its slot on the playback
timeline, or the next GOP starts late. `pre_skip` is the encoder's
`get_lookahead()` (312 samples at 48 kHz with default settings).

The `pre_skip` term in the packet count is **not** slack. libopus delays its
output by `pre_skip`, and the decoder drops that many samples from the *head*,
so a GOP's own last sample only reaches the decoder if `span + pre_skip`
samples have been pushed through the encoder. Sizing the table from the span
alone leaves the final `pre_skip − (N × 960 − span)` samples inside the
encoder when it is dropped — positive whenever the last packet has under
`pre_skip` samples of room, which is roughly a third of all spans. Decoders
then zero-pad the hole, putting up to 6.5 ms of silence at the GOP boundary:
an audible click. Files written before this was corrected carry the legacy
count and have that gap baked in; readers accept them (rejecting would make
every existing file unplayable) but the samples are unrecoverable — only
re-encoding restores them.

**Decoder contract — sample-accurate A/V sync.** Opus is
**stream-delayed**: the concatenated decoded output starts with the
`pre_skip` encoder delay and content bleeds across packet boundaries.
Decoders MUST:

1. Decode **all** packets of the GOP with one persistent decoder into a
   single interleaved stream.
2. Drop `pre_skip` samples **once** from the stream head — NOT per packet.
   Per-packet trimming misaligns everything after the first packet.
3. Truncate (or zero-pad) to the GOP's **R.8 span** — the slot the playback
   timeline schedules for it — not to `gop_audio_samples`.

`gop_audio_samples` stays authoritative for *splitting*: with `pre_skip` it
determines the packet count, so the table cannot be read without it. It is
the output **length** that comes from the timeline, which makes "the boundary
residual is zero" a structural property rather than a checked hope.

**Tolerance for a divergent count.** A writer that sized a GOP relative to its
own first frame instead of absolutely is off by at most one sample — for any
reals `x, y`, `floor(x + y) − floor(x) ∈ {floor(y), floor(y) + 1}`, so the whole
defect class is `±1`. Decoders MUST absorb a divergence of up to one 20 ms
packet (960 samples) by fitting to the span, and MUST reject anything wider: past
that the table does not describe the GOP, and fitting would pad seconds of
silence or discard real audio. Fitting is lossless in practice — after the
`pre_skip` drop the decoded stream is `packet_count × 960 − pre_skip` samples,
past either count, so the recovered samples are real audio, not padding. (That
holds for the current packet count; on a legacy-count file the stream can fall
short of its own span, and the shortfall is padded — see the writer contract.)

`zmbc-encoder verify` reports a divergence as a `[WARN]` (never a `[FAIL]`):
such a file plays correctly, it is merely stale.

Per-frame audio boundaries are **not** recovered by the decoder. They are
R.8 floor math (`floor((n+1)·R) − floor(n·R)` at the GOP's absolute start
frame, `R = audio_sample_rate × denominator / numerator`) applied to the
GOP's continuous PCM — exactly the treatment FLAC gets. Packet framing
carries no frame-boundary information.

`R` uses the **header** framerate. A per-GOP §6.35 `gop_framerate_*` that
disagrees is rejected: the playback timeline is header-defined, so sizing a
GOP from a different rate would leave a hole or overlap at its boundary.
Both encoder paths write `gop_framerate_* = header.framerate.*` verbatim, so
a disagreement cannot be produced by this encoder.

This decode model is implemented in `zmbc-player` (`decode_raw_opus`, i16)
and, on the web, by the browser's WebCodecs `AudioDecoder` fed from the
wasm decoder's raw-packet passthrough (the pure-Rust wasm decode path
`decode_opus_gop_pcm` was removed in ), with a deliberately
independent mirror in `zmbc-encoder`'s `e2e_opus_audio_pipeline.rs`.

**Retired: one packet per video frame.** Earlier files padded *each video
frame's* PCM up to a libopus-legal duration and emitted one packet per
frame. Only exact divisors of 48000 escaped padding, so at real capture
framerates 17–50 % of every packet was zeros (28.6 % at 70.086 fps, 49.8 %
at 49.851 fps). That layout and the older per-GOP Ogg Opus layout
are both **no longer readable** — `.zmbc` files carrying Opus from before
this change must be re-encoded. The padding was measured as acoustically
transparent, so this change is purely about bitrate (see the ROADMAP
2026-08-05 sample-accurate-Opus entry).

**Decode dependency.** The wasm decoder does **not** decode Opus itself — it
hands raw §6.35 packets to the browser's WebCodecs `AudioDecoder` (the only
Opus path; a pure-Rust `opus-decoder` fallback was vendored here once, and
removed in after measuring 0.76× real-time). The desktop player
decodes with `opus` 0.3 (libopus).

### Seek index — `"ZIDX"` chunk (§E.7, at start)

The index is written once every GOP's size is known. Every encoder places
it **immediately after the `"ZMBC"` header chunk** (§E.7) — the placement
is unconditional and selected by no header flag.

#### Layout

The encoder reserves a fixed-size `"ZIDX"` chunk right after the header
chunk and rewrites it in place at the end of encoding — so the first GOP
chunk never moves, and the file can be read with one read (header + index).

**`"ZIDX"` chunk content:** exactly `4 + M × 5` bytes — a `u32 LE
entry_count` prefix followed by `M` per-GOP 5-byte entries:
`u32 LE keyframe_block_size | u8 frame_count`. **No sentinel.** The chunk's
CRC-32C covers the entire content. The reservation is an upper bound, so
when the actual index is smaller the encoder rewrites the chunk at its
exact size and compacts the GOP stream forward (truncating the file) —
there is **no zero padding in or after the ZIDX chunk**, and the first GOP
chunk always starts immediately at the ZIDX chunk's end. Readers derive
the entry count from the prefix; the chunk header length is exact.

**GOP frame-count cap:** `u8 frame_count` limits GOPs to 255 frames. The
encoder's `--keyframe-interval` defaults to `0`, meaning "about 10 seconds" —
`round(10 × fps)`, clamped to 255 with a warning (`zmbc-encoder/src/cli.rs`).
So `K` is 255 for sources above ~25.5 fps and `round(10 × fps)` below it (240
for a 24 fps capture); longer runs produce multiple GOPs. Readers must treat a
0 frame count as "use the GOP lead-in's count".

**Bogus index detection:** because the chunk is reserved up front and
rewritten at finalize, a CRC mismatch on the at-start `"ZIDX"` chunk means
the index is bogus — mid-write or corrupted. Readers fall back to
sequential scanning from the first GOP (still skipping the ZIDX chunk via
its header length, which is outside the CRC-covered content).

**GOP stream end:** readers compute it as `gop_base + Σ keyframe_block_size`
where `gop_base = header_chunk_size + ZIDX chunk total length`. Appended
chunks (e.g. `"META"`) live beyond this point, so the GOP walk never
stumbles into them and the index needs no trailer.

**Seek to absolute frame N.** Walk cumulative frame counts to find the
containing GOP in O(M) — exact even for varying GOP sizes (e.g. a shorter
trailing GOP) — then fetch that GOP and decode forward within it.

**Authority:** the `"ZIDX"` chunk is authoritative for the actual number
of GOPs in the file. The header's `frame_count` is an informational hint
and may disagree with `M × typical_gop_size`; the header's u24 `gop_count`
should equal `M` — readers reject a mismatch as a stale index.

---

## Parser Safety

`.zmbc` files may arrive from untrusted sources (R2 range requests, user
uploads), so readers **must not trust size fields blindly**:

* Reject any Video/Audio Block Size that exceeds the remaining file bytes, and
 cap the video size to a sane multiple of `width × height × bytes_per_pixel`.
* Reject a GOP lead-in whose `gop_width` / `gop_height` is `0`, exceeds
 `MAX_DIMENSION`, or exceeds the header's own dimensions — these size every
 framebuffer allocation on the decode path.

**Not a parser rule:** this repository also refuses to *commit* a fixture
larger than **50 MiB** (`scripts/large-fixture-guard.sh`, run at pre-push).
That is a repo-hygiene limit on test data, not a bound on what a reader must
accept — earlier revisions listed it among the parser-safety rules, where it
did not belong.
* Cap 8192 max pixel dimension; decompressed output (per-GOP, current GOP-atomic): a single GOP's decompressed
 video stream is bounded by `gop_video_uncompressed` (declared by the
 GOPBlock lead-in and verified against the byte count Zlib/Zstd actually
 inflated to); a single keyframe's body is bounded by
 `keyframe_decompressed ≤ framebuffer_size` (the keyframe body + optional
 768-byte pal8 palette + 1-byte flags prefix); the GOP's full set of delta
 opcode streams combined is bounded by
 `gop_video_uncompressed − keyframe_decompressed ≤ (frame_count − 1) × framebuffer_size × 4`
 — the worst-case delta at 8 bpp using 0x02 (per-pixel XOR) records costs
 `2 + bppb` bytes per changed pixel, which at `bppb = 1` with every pixel
 changed reaches `framebuffer_size × (1 + 2) = framebuffer_size × 3`. The
 ×4 multiplier adds headroom for the flags byte, palette, motion vectors,
 and raw-block fallbacks. **Audio cap (current GOP-atomic):** the GOP's decoded
 PCM stream is bounded by `gop_audio_uncompressed` (declared by the
 GOPBlock lead-in and verified against the byte count the FLAC decoder
 actually produces). The decoded PCM size is bounded above by
 `gop_audio_compressed × 64` (a generous but finite headroom for
 compressed-vs-uncompressed ratios) and below by the lockstep math
 `Σ floor((n+1)·R) − floor(n·R)` cumulative-minimum the header's rational
 framerate derives (the sum MUST equal `gop_audio_uncompressed / bytes_per_sample`
 for a non-codec-None file — the R.8 surplus-tail rule applies to the
 last frame of the file if a single-sample residual remains). **Frame-count
 sanity:** the GOPBlock's `frame_count` MUST be > 0 (an empty GOP is
 malformed) and is bounded above by the encoder's reported `--keyframe-interval`
 (or, for the trailing GOP, by the remainder when the total frame count
 isn't a multiple of `K`). **Audio codec = None:** when `AudioCodec` is
 `0x00` in the header, `gop_audio_compressed` and `gop_audio_uncompressed`
 MUST both be `0` in every GOPBlock, and `gop_audio_payload` is absent.
 Never `read_to_end` into an unbounded buffer (guards against decompression
 bombs).* Validate seek-index (ZIDX) offsets are in-bounds and monotonically increasing before
trusting them.* A per-chunk CRC-32C mismatch is a hard read error (corruption / bitrot
  detected), not a warning. Each chunk wrapper carries its own CRC-32C
  over its content bytes — see [`ChunkCrcMismatch`][./zmbc-core/src/error.rs].
  The polynomial is **CRC-32C (Castagnoli)** — same 4-byte footprint as
  IEEE CRC-32 but with stronger error detection and a single-instruction
  hardware path on x86-64 (SSE4.2) and ARMv8, so verifying every chunk is
  effectively free in the native decode loop.

---

## Inner Video Bitstream

Each GOP block's `gop_video_payload` is **one** compressed inner-ZMBV
stream covering the GOP's keyframe plus every nested delta — the inner
streams are concatenated uncompressed-byte-for-byte in delta order inside the
GOP's compressed payload. The compressed stream is a private dialect
produced by `zmbc-core`'s encoder and consumed by its decoder. It is NOT the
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
`LittleEndian` writes in `zmbc-core/src/{decode,encode}.rs`). Every format
uses **row-major, top-to-bottom, left-to-right** scan order — pixel index
`i = y * width + x`, regardless of pixel format.

**Per-format layout.**

| `PixelFormat` | Format byte (`0x06`) | `bpp` | bytes / pixel | Keyframe body shape (post-decompression, post-flags byte, post-palette if any) |
|---|---|---|---|---|
| `Pal8` | `0x08` | 8 | 1 | `[n index bytes]` — single plane (planar step is the identity); conditional PNG-Sub filter (see below). |
| `Rgb555` | `0x0F` | 15 | 2 | `[n × 2 bytes]` — packed; never planar, never Sub. |
| `Rgb565` | `0x10` | 16 | 2 | `[n × 2 bytes]` — packed; never planar, never Sub. |
| `Rgb888` | `0x18` | 24 | 3 | `[R plane][G plane][B plane]` — each plane `width × height` bytes, row-major; conditional PNG-Sub per plane. |
| `Xrgb8888` | `0x20` | 32 | 4 | `[R plane][G plane][B plane]` — **X channel dropped**: body is `3n` bytes, **not** `4n`. |

The `Rgb888` / `Xrgb8888` planar layout and the conditional `Sub` pre-filter
apply to **keyframes only** and are governed by the inner keyframe flags byte
bit 2 (`SUB_FILTER_FLAG = 0x04`, defined in `zmbc-core/src/decode.rs`).
Delta frames keep their block / motion-vector / XOR structure unchanged; see
[the Delta Opcode Stream section](#delta-opcode-stream) below for byte layout.
The `Rgb555` / `Rgb565` packed formats are never pre-filtered because their
R/G/B channels share the same 2-byte pixel word and cannot be Sub-filtered
byte-wise.

**Bit layouts for the packed formats.** Both `Rgb555` and `Rgb565` are 16-bit
little-endian words. Bits are numbered from the **LSB** (the first byte on
disk), not from the MSB — so on disk `[byte0, byte1] = [LSB, MSB]`.

**RGB555** (`PixelFormat::Rgb555 = 0x0F`, 15 bits used, bit 15 ignored):

```mermaid
packet-beta
0-4:   "Blue (5 bits, 32 levels)"
5-9:   "Green (5 bits, 32 levels)"
10-14: "Red (5 bits, 32 levels)"
15:    "Unused"
```

| Bits | Channel | Levels |
|--------|---------|--------|
| 0..4 | Blue | 32 |
| 5..9 | Green | 32 |
| 10..14 | Red | 32 |
| 15 | unused | n/a |

Channel extraction reads `u16 = u16::from_le_bytes([chunk[0], chunk[1]])`
then computes `((p >> 10) & 0x1F)` for red, `((p >> 5) & 0x1F)` for green,
and `(p & 0x1F)` for blue (see `zmbc-core/src/decode.rs::raw_to_rgba`, the
`15 =>` arm). Bit 15 sits at mask `0x8000` and is silently dropped on read —
an encoder SHOULD emit `0` on writes so the field's ignored-bit contract
stays deterministic across decoders (`header.rs::PixelFormat::Rgb555` doc
comment calls it `bit 15 ignored`).

**RGB565** (`PixelFormat::Rgb565 = 0x10`, all 16 bits used):

```mermaid
packet-beta
0-4:   "Blue (5 bits, 32 levels)"
5-10:  "Green (6 bits, 64 levels)"
11-15: "Red (5 bits, 32 levels)"
```

| Bits | Channel | Levels |
|--------|---------|--------|
| 0..4 | Blue | 32 |
| 5..10 | Green | 64 |
| 11..15 | Red | 32 |

Channel extraction: `((p >> 11) & 0x1F)` for red, `((p >> 5) & 0x3F)` for
green, `(p & 0x1F)` for blue (`zmbc-core/src/decode.rs::raw_to_rgba`, the
`16 =>` arm). Green occupies 6 bits because the human visual system is most
sensitive to luminance, which green-channel fidelity dominates — this is
why `header.rs::PixelFormat::Rgb565` calls itself `R=5, G=6, B=5`.

**Channel upscaling on RGBA output (`raw_to_rgba`).** Native and Wasm decoders
both export frames as **RGBA8888 row-major, 4 bytes / pixel**. Channel
upscaling preserves MSB-anchor fidelity via bit replication
(`zmbc-core/src/decode.rs::raw_to_rgba`):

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

After decompression, the inner byte stream starts with a **Frame Flags byte**
(followed by optional palette, then pixel body or delta opcode stream):

```mermaid
packet-beta
0:     "KEYFRAME"
1:     "HAS_PALETTE"
2:     "SUB_FILTER"
3:     "SKIP_FRAME"
4-7:   "Reserved"
```

| Bit | Flag | Meaning |
|-----|------|---------|
| 0 | `KEYFRAME` | `1` = full framebuffer snapshot, `0` = delta |
| 1 | `HAS_PALETTE` | `1` = next 768 bytes are a 256×RGB palette (pal8 keyframes only) |
| 2 | `SUB_FILTER` | `1` = pixel body is planar+Sub-filtered (see Keyframe Pixel Pre-Filter below) |
| 3 | `SKIP_FRAME` | `1` = delta whose pixel buffer is byte-identical to the prior frame; the chunk's opcode stream after this flags byte is **empty**; mutually exclusive with KEYFRAME |
| 4–7 | Reserved | MUST be `0`; future feature flags go here |

After the flags byte:

- **If `HAS_PALETTE`** (pal8 keyframes only): 768 bytes of palette (256 entries × 3 = R, G, B).
- **If `KEYFRAME`**: `width × height × bytes_per_pixel` bytes of raw pixel data.
  For pre-filtered formats (see **Keyframe Pixel Pre-Filter** below), this is the
  planar (± Sub-filtered) body.
- **Else (DELTA)**: Block-by-block opcode stream — see [Delta Opcode Stream](#delta-opcode-stream) below.

### Delta Opcode Stream

The delta body is processed block-by-block in **row-major** order — left to
right across a row of blocks, then top to bottom, the same scan order the pixel
layout uses (`zmbc-core/src/decode.rs`: `bx += bw` until `bx >= width`, then
`by += bh`) — in blocks of `bw × bh` pixels:

| BPP | bw | bh | Block Pixels | Bytes/Block |
|---------|-----|-----|-------------|--------------------|
| 8 | 8 | 8 | 64 | 64 × bppb |
| 15,16 | 4 | 4 | 16 | 32 (bppb = 2) |
| 24 | 4 | 4 | 16 | 48 (bppb = 3) |
| 32 | 4 | 4 | 16 | 64 (bppb = 4) |

Each block starts with a **1-byte opcode**, followed by opcode-specific payload:

```mermaid
packet-beta
0-7:    "Opcode (0x00-0x04)"
```

| Opcode | Name | Payload |
|--------|----------------|---------|
| `0x00` | SKIP | None — destination block left unchanged from previous frame. |
| `0x01` | MOTION_VECTOR | 2 signed bytes `(dx+128, dy+128)` — read a bw×bh block from the **previous** frame at offset `(bx+dx, by+dy)` and write it to `(bx, by)`. Source must be entirely within [0,width)×[0,height); out-of-bounds sources are silently skipped. |
| `0x02` | XOR_DELTA | `u16 LE record_count`, then `record_count × [u16 LE pixel_index, bppb bytes of new pixel value]`. Each record replaces one pixel within the block: `pixel_index` is block-local (0..bw×bh-1), the pixel bytes are the **absolute** new value (not an XOR mask). Records may appear in any order. |
| `0x03` | RAW | `bw × bh × bppb` bytes of raw pixel data — destination block replaced in full, clipped at right and bottom edges for non-block-aligned dimensions. |
| `0x04` | RESERVED | LZ-compressed raw (DOSBox/FFmpeg rare path). Rejected as a hard error by the decoder. |

**Edge blocks.** Frames whose dimensions are not a multiple of the block size
have partial blocks at the right and bottom edges. The decoder clips writes on
the right and bottom boundaries so a partial block never overflows the row or
framebuffer.

**Motion vector search (normative).** The encoder scans
`[-8, +8] × [-8, +8]` (`SEARCH_WINDOW_RADIUS = 8` in
`zmbc-core/src/encode.rs`) for a displacement whose source block is
**byte-identical** to the destination block in the previous frame, and emits
`MOTION_VECTOR` only for such an exact match. It does **not** emit a motion
vector for a merely-similar block.

This is not a tuning choice, it is what makes the format lossless. A motion
vector with a non-zero residual would carry that residual into `prev_frame` and
compound across the GOP; `.zmbc` guarantees every pixel is bit-identical to the
source, so any inexact MV is forbidden. An encoder that scores candidates by
SAD and accepts the lowest one produces files that decode cleanly and pass
`zmbc-encoder verify` — `verify` decodes and checks CRCs, it has no source to
compare against — while being silently lossy. Implementations MUST use an
exact-match test (`zmbc-core/src/encode.rs::best_motion` returns
`use_mv: false` when no displacement matches exactly).

When no exact displacement exists, the encoder chooses between XOR records and
RAW by comparing the *encoded size* of the XOR record list against the block's
raw byte size: RAW wins once
`xor_record_bytes ≥ block_bytes / 2` (`XOR_RAW_RATIO` = 1/2 in
`zmbc-core/src/encode.rs`), since each record costs `2 + bppb` bytes and the
per-record overhead dominates once enough pixels differ.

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

```mermaid
block
    block["RGB888 planar layout"]
        columns 3
        R["R plane
byte 0 of each pixel"]
        G["G plane
byte 1 of each pixel"]
        B["B plane
byte 2 of each pixel"]
    end

    block["XRGB8888 planar layout — X dropped, 3 planes"]
        columns 3
        R2["R plane
byte 2 of each pixel"]
        G2["G plane
byte 1"]
        B2["B plane
byte 0"]
    end
end
```

Each plane is `width × height` bytes in row-major order, so the body is `3n`
bytes for **both** RGB888 and XRGB8888 — an XRGB8888 keyframe emits **three**
planes, not four. The X byte is dropped on encode
(`zmbc-core/src/encode.rs::planarize_pixels` allocates `n * 3` for every
`bppb`) and written back as `0` on decode
(`zmbc-core/src/decode.rs::deplanarize_pixels_into`, `bppb == 4` arm), so it
never reaches the wire and carries no information. An earlier revision of the
diagram above showed a fourth `X plane`, contradicting the normative
per-format table; there is no X plane.

Planar is mandatory and fixed for these formats, so it carries **no flag** —
the decoder infers it from the header Pixel Format and always de-planarizes
after decompression, before rendering.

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
flags **bit 2** if the sub-filtered form was chosen. Keyframes occur only at the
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
| 3 | **SKIP_FRAME** — deltas only. `1` ⇒ the chunk's opcode stream after this flags byte is empty and the decoder keeps the prior `prev_frame` unchanged (pixel-exact carry-through). Mutually exclusive with bit 0 KEYFRAME: a "skip keyframe" is malformed and the encoder MUST NOT emit `0x01 | 0x08`. Forward-readable: an old decoder that does not know bit 3 silently treats a skip-delta chunk as an empty delta (`flags = 0x08`, no opcodes) and produces a byte-identical carry-through result. See [§6.15](./ROADMAP.md#615-inner-zmbv-chunk-header-skip-bit-on-redundant-deltas) (ROADMAP) for the format-policy rationale and §E8 below for the forward-readability contract. |
| 4–7 | Reserved (`0`); future feature flags go here. |

---

## Spec Notes (contract-level)

A small set of contract-level notes that complement the byte-layout and
wire-format sections above. Each note is anchored against the actual code;
each is small enough to re-read on first encounter then look up again later.

**E2 — Reserved flag bits are not forward-compatible.** Reserved bits in any
flag byte (`Header.Flags` at content offset `0x1B`; Inner Frame Flags at
offset 0 of every decompressed video payload, bits 4–7) carry no semantic
meaning under Format Version 1 (`zmbc-core/src/header.rs::VERSION = 1`).
Adding a meaning to one in a future format is a breaking change, because
readers strictly require `Header.Version == 1` and do not validate reserved
bits to `0` — existing readers would silently misinterpret the new feature.
**Decoders:** treat any nonzero reserved bit as "unknown extension under a
later format version"; do not assume bit positions are forward-compatible.
**Writers:** MUST emit `0` for the bits the table below marks reserved — and
MUST NOT zero the bits it marks taken, which are load-bearing (see bit 2).

**Current implementation status.** The `PixelFormat` (content offset `0x06`),
`CompressionType` (`0x07`), and `AudioCodec` (`0x08`) enum bytes are
hard-rejected via `UnknownPixelFormat` / `UnknownCompressionType` /
`UnknownAudioCodec` in `zmbc-core/src/header.rs::ZmbcHeader::read`, and
`display_aspect_ratio` (`0x1C`) via `UnknownDisplayAspectRatio` (see E6).
Reserved bits in `HeaderFlags` are still silently allowed; tightening that is
a follow-up hardening task. Inner Frame Flags bit 3 is **not** reserved — it
is `SKIP_FRAME` (see E8), and the decoder rejects the two illegal
combinations `KEYFRAME|SKIP` and `HAS_PALETTE|SKIP` as malformed
(`zmbc-core/src/decode.rs`); bits 4–7 are reserved and unvalidated.

**Current `HeaderFlags` bit assignments (content offset `0x1B`):**

| Bit | Constant | Status |
|---|---|---|
| 0 (`0x01`) | — | reserved / unallocated (previously `FLAG_FOOTER_INDEX_PRESENT`; the index is always at-start §E.7, so no presence flag exists) |
| 1 (`0x02`) | — | reserved / unallocated (previously `FLAG_INDEX_FRAME_COUNTS`; the at-start 5-byte entries always carry the per-GOP count) |
| 2 (`0x04`) | `FLAG_HAS_PER_GOP_VARIANTS` | taken — meta-bit: this file carries per-GOP variant data (multi-resolution via `--multi-res`, per-GOP framerate/audio via §6.35). Lets a decoder learn in O(1) at header-read time that per-GOP values may differ from the header's, without walking every GOP. **Not** the per-GOP-dimensions *gate* an earlier draft proposed — the dims themselves are unconditional (see the §6.34 historical note above); this bit only advertises that they vary. `verify` branches on it (`zmbc-encoder/src/verify.rs`), so a writer that leaves it clear on a multi-res file is reported as non-conforming |
| 3 (`0x08`) | `FLAG_PER_GOP_FRAMERATE` | §6.35 |
| 4 (`0x10`) | `FLAG_PER_GOP_AUDIO` | §6.35 |
| 5 (`0x20`) | `FLAG_PER_GOP_PIXEL_FORMAT` | taken |
| 6 (`0x40`) | `FLAG_AUDIO_PAYLOAD_RAW` | taken — `gop_audio_payload` is stored **raw** (no zlib/zstd wrapper); legacy files clear it |
| 7 (`0x80`) | — | reserved / unallocated (previously `FLAG_ZIDX_AT_START`; the `"ZIDX"` index chunk **always** sits right after the `"ZMBC"` header chunk — §E.7, no flag selects it) |

**E3 — FLAC per-GOP framing overhead (current GOP-atomic).** Each GOPBlock's
`gop_audio_payload` carries exactly one FLAC stream (see the Audio-Slice
Semantics section above) with a single `fLaC` magic (4 bytes) + mandatory
STREAMINFO metadata block (~38 bytes payload) + its own per-stream frame
headers. The fixed per-GOP cost is **~42 bytes** — down from
~`42 × frame_count` bytes under the per-frame layout. At the default GOP
interval (`K = min(round(10 × fps), 255)` — see the §E.7 frame-count cap),
that is ~42 bytes per GOP rather than the **~2.0–2.5 KiB/s** the per-frame
layout paid at the same GOP size. This per-GOP
overhead is accepted by design because (a) the FLAC stream is
self-contained per GOP, so a reader can decode any GOP's audio in
isolation after loading that GOP, and (b) per-frame PCM boundaries are
mathematically derivable from the header's rational framerate (task R.8
/ `floor((n+1)*R) - floor(n*R)`), so no audio-offset table needs to be
stored on disk. **Trade-off kept by design:** the savings compound
directly with `K` — a 10-second GOP amortises the FLAC header across up to
255 frames, while a 1-second GOP amortises across ~50–60 frames.
Per-GOP STREAMINFO blocks encode total_samples / total_frames which
are not used by the on-disk lockstep; the rational framerate math
remains the single source of truth.
**E8 — Inner Frame Flags bit 3 (`INNER_FLAG_SKIP_FRAME`) is forward-readable.**
Adding a new feature bit at bit 3 of the inner chunk header byte
changes the wire in a way that an old decoder silences to a
byte-identical degeneracy: a `0x08`-flagged delta without a following
opcode stream produces an empty delta, which the old `apply_delta` walker
attempts to read as opcodes and consumes only the 1-byte flags byte
before encountering the trailing-byte count check. After landing
§6.15, the new walker checks bit 3 first and short-circuits exactly
this carry-through path, eliminating the walker's residual opcodes.
The old `inner-chunk flags byte & 0x01` (KEYFRAME) classification used
by `FrameType::peek_frame_type` and the GopBlock-keyframe-bit threader
in the seekable reader is unaffected by bit 3 — `peek_frame_type` reads
only bit 0, so a SKIP-frame delta (`flags = 0x08`) is still classified
as `Delta`, not as a keyframe. The encoder opts into the bit by
byte-comparing the post-encode RGBA against `prev_frame` before each
delta dispatch inside `encode_gop_atomic()`; the chapter in
§6.15's Wire Format Table enumerates the exact 1-byte chunk shape.
**Backward compat:** Adding more bits after bit 3 in a future format
would re-enter the strict reserved-bit semantics (treat-noisy-bits-as-error)
because by then the old-on-new-bit path would be unobservable. Bit 3
is the last forward-compat-friendly slot available.

**E4 — Audio-only / per-stream-disable is a non-goal.** The format
always couples audio and video at the GOPBlock level (see the
[GOP Block Layout](#gop-block-layout--exactly-one-gopblock-per-gop)
section above). There is no per-stream-disable flag, no audio-less GOP
block, no separate `audio_track = none` header field beyond
`AudioCodec = None` (header content byte `0x08`). When `AudioCodec = None`, the
GOPBlock's audio fields are zeroed uniformly and `gop_audio_payload` is
absent; `frame_count` still describes the GOP's video frames.
Per `zmbc-core/src/header.rs::ZmbcHeader::read`, `audio_channels` /
`audio_sample_rate` / `audio_bits_per_sample` MUST be `0` when
`AudioCodec` is `None`, or the header is rejected via
`InvalidAudioParams`. The lockstep invariant is preserved intra-GOP:
per-frame PCM boundaries are the deterministic
`floor((n+1)*R) - floor(n*R)` math from the header's rational framerate
(current GOP-atomic; per-frame audio slices are no longer on disk, so no need for
per-frame A/V coupling). The exact rational framerate carried at
`Header.Framerate.num/den` (content offsets `0x0F`–`0x16`, u32 + u32 LE) is what
makes the lockstep model viable: with the header math, A/V sync is
drift-proof by construction (see § 1.1 in
the format specification).
**E5 — `frame_count` u32 overflow + `0` streaming sentinel.** The
`Header.FrameCount` field (content offsets `0x17`–`0x1A`, u32 LE) maxes out at
4,294,967,295 frames (~4.29G). At 50 fps that is ~85M seconds (~2.4 years) of
continuous capture — far beyond any practical archive, but the u32 boundary is
real: a writer bug that exceeds it produces undefined-looking parsing
downstream. Two interpretations of the field:

* **`0`** — still-streaming. The writer does not yet know the final count.
 Readers prefer the index-derived count over the header field when they
 disagree.
* **`> 0`** — an explicit finite frame count, informational only.

**What actually cross-checks the index** is the header's u24 `gop_count`
(content offsets `0x1D`–`0x1F`) against the `"ZIDX"` entry count, in
`zmbc-core/src/footer.rs::parse_from_start` — a mismatch is
`FooterIndexWrongCount` and marks the index stale. `frame_count` is **not**
comparable to the entry count: the §E.7 index holds one entry per **GOP**, not
per frame. `parse_from_start` still carries a `declared_count` parameter that
would compare the two, a leftover from the retired per-frame index; every
production caller passes `0` to disable it. Do not pass a real frame count
there — it would reject every multi-frame file.

**Authority rule:** the seek-index (ZIDX) count is authoritative; the header
field is informational (covers the case where the writer back-patched
the header after dropping frames). **Writer guidance:** if your actual
frame count is at or near `u32::MAX`, use the streaming sentinel `0`
instead of overflowing — the parser's non-zero branch makes no attempt
to recover from a near-max declared count, while the `0` branch
degrades gracefully regardless of file size.

**E6 — HEADER_SIZE is the 36-byte parse unit, and the header has no
reserved bytes.** The fourcc-chunked container (see
[Fourcc-Chunked Container](#fourcc-chunked-container-a17)) moves the 4-byte
`"ZMBC"` magic from the header content into the chunk wrapper name.
`zmbc-core/src/header.rs::ZmbcHeader::read` always expects
`HEADER_SIZE = 36` bytes (4-byte MAGIC prepended internally by `read_auto` +
32 bytes of field content). The on-disk ZMBC chunk is 44 bytes (12-byte chunk
wrapper + 32-byte field content).

**All 32 content bytes are allocated.** The field content is VERSION through
`display_aspect_ratio` (29 bytes) followed by the 3-byte u24 LE `gop_count` at
content offsets `0x1D`–`0x1F`. Earlier revisions of this note — and the header
diagram above it — described those 3 bytes as reserved padding that writers
MUST zero and readers MUST ignore. **That is wrong and was never what the code
did.** `gop_count` is read at `header.rs::ZmbcHeader::read` and cross-checked
against the `"ZIDX"` entry count in `footer.rs::parse_from_start`, which is how
a stale index is detected. A writer that zeroes those bytes emits the
`0 = unknown` sentinel and loses that check; a reader that ignores them loses
it too. There is no reserved space in the header — future feature flags go in
`Header.Flags` (content offset `0x1B`), and a new *field* is a format-version
change.

**`display_aspect_ratio` is a closed enum.** It is validated on read:
`header.rs::ZmbcHeader::read` rejects anything but `PAR_SQUARE` (`0x00`) or
`PAR_4_3` (`0x01`) with `UnknownDisplayAspectRatio`. An earlier revision of
this note described the range check as an unimplemented follow-up and told
implementers that out-of-range values "will be persisted" and fall back to
`PAR_SQUARE`; that has not been true since the check landed, and a writer that
emits e.g. `0xFF` now produces a file every current reader rejects outright.
