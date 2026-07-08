# The ZMBZ Container Format

> Extracted from [`SPEC.md`](../SPEC.md) §3.
> This document defines the `.zmbz` flat-binary container format —
> its layout, semantics, safety rules, and the inner video bitstream dialect.

---

## Why ZMBZ? — Rationale

The `.zmbz` format was purpose-built because **no existing container meets all of
the project's requirements simultaneously**. Here's what each alternative falls
short on, and why a custom format was the right call.

### 1. Pixel-perfect preservation demands self-description

Legacy captures arrive in non-standard dimensions (320×200, 384×272, arcade
layouts) and non-standard pixel formats (pal8, RGB555, RGB565, RGB888,
XRGB8888). Standard containers bury the pixel format in codec-private data or
don't carry it at all — decoders guess `bpp` from a CLI argument or a filename
heuristic like `_32bpp`. `.zmbz` puts the pixel format, dimensions, and **exact
rational framerate** (e.g. `30000/1001`, never `29.97`) directly in a 32-byte
header so no out-of-band knowledge is needed to decode correctly.

### 2. No existing container is simple enough for zero-dependency Wasm

The web player compiles the entire decoder to WebAssembly and range-requests the
file from Cloudflare R2. Parsing EBML/Matroska or ISOBMFF/MP4 in Wasm requires
shipping a non-trivial parser (extra KiB, extra attack surface). AVI's RIFF
chunking is simpler but still requires walking LIST/movi trees with 8-byte
alignment padding. `.zmbz` is a **flat binary**: header → frame blocks → footer.
A reader that only wants frame 42 can fetch the 16-byte trailer, read the footer
index in one range request, then fetch exactly the frame blocks it needs.
Parsing is a few `read_u32_le` calls — no tree walking, no padding, no chunk
IDs.

### 3. Lockstep A/V eliminates sync drift by construction

Standard containers store audio and video in independent tracks with
presentation timestamps. Drift creeps in when a player's clock interpolates
between independent streams, or when the container's timebase doesn't divide the
framerate evenly. `.zmbz` places audio **inline in every frame block**: each
frame carries exactly its time-slice of FLAC audio. There is no separate audio
track, no timestamp interpolation, and therefore no possible A/V sync drift.

### 4. Per-frame + whole-stream integrity is mandatory for archival

A bit-flipped byte in a decade-old capture is data loss. `.zmbz` carries a
**CRC-32C over every frame's video ‖ audio payloads** (verified on every read
as a hard error) plus a **whole-stream CRC-32C** in the footer trailer
(verified at open time by the seekable reader). The polynomial is CRC-32C
(Castagnoli), chosen because it's a single instruction on x86-64 (SSE4.2) and
ARMv8 — so per-frame verification is effectively free. Existing containers leave
integrity to the transport layer (TCP, TLS) or to external checksum files.

### 5. Footer index enables efficient range-request seeking

A player that wants frame 500 in a 1000-frame file shouldn't download the whole
thing. The `.zmbz` footer sits at EOF: 16 bytes that point to an index array
mapping every frame number to its byte offset and keyframe flag. The web player
fetches the last 16 bytes, then the index, then jumps to the nearest keyframe
before the target and decodes forward. Matroska's Cues element serves a similar
purpose but requires parsing EBML to find it. `.zmbz`'s index is at a fixed
position relative to EOF — no parsing needed to locate it.

### Summary

| Requirement | Matroska/EBML | AVI/RIFF | ISOBMFF/MP4 | `.zmbz` |
|---|---|---|---|---|
| Self-describing (pix fmt, exact rational fps) | Partial | No | Partial | ✓ |
| Flat-binary, zero-dependency Wasm parse | No | Partial | No | ✓ |
| Lockstep A/V (drift-proof) | No | No | No | ✓ |
| Per-frame + stream CRC-32C integrity | No | No | No | ✓ |
| Footer index at fixed EOF offset | Cues (EBML parse) | No | Moov (at start) | ✓ |
| Web range-request friendly | Partial | No | Partial | ✓ |

---

## Layout

A `.zmbz` file is: **`[Header]` → `[Frame Blocks …]` → `[Footer Index]`** (optional).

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

### Frame Block — repeated sequentially until the footer (or EOF)

| Size | Field | Notes |
|------|-------|-------|
| 1 | Frame Flags | u8 — bit0 = keyframe |
| 4 | Video Block Size | u32 LE — length of compressed video payload |
| 4 | Audio Block Size | u32 LE — length of compressed audio payload |
| 4 | CRC-32C | u32 LE over (video ‖ audio payload) — always present |
| N | Video Payload | Zlib/Zstd packet containing ZMBV keyframe or delta commands (§3) |
| M | Audio Payload | FLAC audio stream slice for exactly this frame |

Exposing the keyframe bit at the container layer lets the reader and the footer
index classify a frame **without decompressing its payload** — the basis for
fast seeking.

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

Written after encoding, once every frame's byte offset is known:

```text
[Index Array: Frame Count entries × 9 bytes]
  u64 LE  File-absolute offset to the frame block
  u8      Keyframe flag (1 = keyframe)

[Trailer: 16 bytes, at the very end of the file]
  u64 LE  index_start  (absolute offset where the Index Array begins)
  u32 LE  Stream CRC-32C (over the header + all frame blocks)
  u32     Footer Magic  (ASCII "ZIDX")
```

**Discovery & seeking:** a reader seeks to `EOF-16`, reads the trailer, follows
`index_start` to the Index Array, then walks it linearly backwards from the
target frame to find the nearest **prior keyframe** and decodes forward to the
target frame. The web player fetches only the last 16 bytes, then the index,
then the individual frame blocks it needs — no full-file download required.

**Streaming files** (`frame_count = 0`): when the header's frame count is
unknown, the reader reads the 16-byte trailer to obtain `index_start` and then
determines the number of index entries from the available bytes:
`(file_size - TRAILER_SIZE - index_start) / INDEX_ENTRY_SIZE`. The number of
entries inferred this way, not any header field, is authoritative for the index.

**Authority:** the footer index is authoritative for the actual number of frames
in the file. The header's `frame_count` is an informational hint for quick-scan /
streaming and may disagree with the index (e.g. when the writer back-patched it
after dropping frames). Decoders that need the exact count should read the index.

---

## Parser Safety

`.zmbz` files may arrive from untrusted sources (R2 range requests, user
uploads), so readers **must not trust size fields blindly**:

* Reject any Video/Audio Block Size that exceeds the remaining file bytes, and
  cap the video size to a sane multiple of `width × height × bytes_per_pixel`.
* Cap decompressed output: a keyframe payload is exactly `width × height ×
  bytes_per_pixel` (plus an optional 768-byte palette for pal8) plus the 1-byte
  flags prefix. A delta payload is bounded by **`framebuffer_size × 4`** — the
  worst-case delta at 8 bpp using 0x02 (per-pixel XOR) records costs `2 + bppb`
  bytes per changed pixel, which at `bppb = 1` with every pixel changed reaches
  `framebuffer_size × (1 + 2) = framebuffer_size × 3`. The ×4 multiplier adds
  headroom for the flags byte, palette, motion vectors, and raw-block fallbacks.
  Never `read_to_end` into an unbounded buffer (guards against decompression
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

Each `Video Payload` in a Frame Block is an independently compressed **inner ZMBV
frame** — a private dialect produced by `zmbv-core`'s encoder and consumed by its
decoder. It is NOT the real FFmpeg/DOSBox ZMBV codec (which uses a continuous
zlib stream with `Z_SYNC_FLUSH`). Every frame — keyframe or delta — is
independently compressed with Zlib or Zstd per the header's `CompressionType`.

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
