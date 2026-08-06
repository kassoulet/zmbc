#!/usr/bin/env python3
"""Cut the first N video frames of a ZMBV AVI into a small, video-only AVI.

Why this exists: ffmpeg cannot *mux* ZMBV pal8 into AVI — its AVI muxer
rejects it with "PAL8 with 24 bps is not allowed" — so neither
`ffmpeg -c copy` nor the e2e suite's `clip_first_n_frames` can produce a
short pal8 AVI fixture. Without one, `zmbc-encoder`'s native ZMBV+PCM AVI
path (`crates/zmbc-encoder/src/native_avi.rs`, the default for DOSBox
captures) has no end-to-end losslessness coverage. This script copies the
ZMBV chunks through byte-for-byte, so the cut keeps the source's real
delta frames, motion vectors and delta palettes.

The audio stream is dropped: the fixture exists to cover video decode,
and dropping it keeps the committed file small.

`start` must name a ZMBV keyframe (delta frames reference the previous
frame, so a cut can only begin on one). Pick a *high-motion* window: where
the source barely changes, a decoder that mishandles delta frames still
produces the right pixels by copying blocks through unchanged, so a static
window cannot catch that class of bug.

Usage:
    scripts/zmbv-cut-avi.py <src.avi> <dst.avi> [frames] [start]
"""

import struct
import sys

# avih field offsets within the chunk's data (see AVIMAINHEADER).
AVIH_TOTAL_FRAMES = 16
AVIH_STREAMS = 24
AVIH_FLAGS = 12
AVIF_HASINDEX = 0x10

# strh field offsets within the chunk's data (see AVISTREAMHEADER).
STRH_LENGTH = 32

AVIIF_KEYFRAME = 0x10


def chunks(buf, off, end):
    """Yield (chunk_id, payload_start, payload_len, next_off) over a RIFF span."""
    while off + 8 <= end:
        cid = buf[off : off + 4]
        size = struct.unpack_from("<I", buf, off + 4)[0]
        body = off + 8
        nxt = body + size + (size & 1)
        yield cid, body, size, nxt
        off = nxt


def find_list(buf, off, end, want):
    """Locate a LIST of type `want`, returning (data_start, data_end)."""
    for cid, body, size, nxt in chunks(buf, off, end):
        if cid == b"LIST" and buf[body : body + 4] == want:
            return body + 4, body + size
    raise SystemExit(f"no LIST {want!r} found")


def main():
    if len(sys.argv) < 3:
        raise SystemExit(__doc__)
    src, dst = sys.argv[1], sys.argv[2]
    want = int(sys.argv[3]) if len(sys.argv) > 3 else 30
    start = int(sys.argv[4]) if len(sys.argv) > 4 else 0

    buf = open(src, "rb").read()
    if buf[0:4] != b"RIFF" or buf[8:12] != b"AVI ":
        raise SystemExit(f"{src}: not a RIFF AVI")
    riff_end = 8 + struct.unpack_from("<I", buf, 4)[0]

    hdrl_beg, hdrl_end = find_list(buf, 12, riff_end, b"hdrl")
    movi_beg, movi_end = find_list(buf, 12, riff_end, b"movi")

    # Rebuild hdrl with exactly one stream: the video strl, headers patched
    # to the new frame count.
    avih = None
    video_strl = None
    for cid, body, size, _ in chunks(buf, hdrl_beg, hdrl_end):
        if cid == b"avih":
            avih = bytearray(buf[body : body + size])
        elif cid == b"LIST" and buf[body : body + 4] == b"strl":
            strl = bytearray(buf[body + 4 : body + size])
            fcc_type = None
            for scid, sbody, ssize, _ in chunks(strl, 0, len(strl)):
                if scid == b"strh":
                    fcc_type = bytes(strl[sbody : sbody + 4])
                    break
            if fcc_type == b"vids" and video_strl is None:
                video_strl = strl
    if avih is None or video_strl is None:
        raise SystemExit(f"{src}: missing avih or video strl")

    # Collect the first `want` non-empty video chunks. Empty chunks are
    # DOSBox's "screen unchanged" markers, which both ffmpeg and the native
    # decoder drop — excluding them here keeps the fixture's packet count
    # equal to its decoded frame count, which the e2e suite asserts.
    frames = []
    seen = 0
    for cid, body, size, _ in chunks(buf, movi_beg, movi_end):
        if cid not in (b"00dc", b"00db"):
            continue
        if size == 0:
            continue
        if seen >= start:
            frames.append(buf[body : body + size])
            if len(frames) == want:
                break
        seen += 1
    if len(frames) < want:
        raise SystemExit(f"{src}: only {len(frames)} video frames from {start}, wanted {want}")
    if not (frames[0][0] & 0x01):
        raise SystemExit(f"{src}: frame {start} is not a ZMBV keyframe — cut must start on one")

    struct.pack_into("<I", avih, AVIH_TOTAL_FRAMES, len(frames))
    struct.pack_into("<I", avih, AVIH_STREAMS, 1)
    flags = struct.unpack_from("<I", avih, AVIH_FLAGS)[0] | AVIF_HASINDEX
    struct.pack_into("<I", avih, AVIH_FLAGS, flags)
    for scid, sbody, _ssize, _ in chunks(video_strl, 0, len(video_strl)):
        if scid == b"strh":
            struct.pack_into("<I", video_strl, sbody + STRH_LENGTH, len(frames))
            break

    def chunk(cid, payload):
        out = cid + struct.pack("<I", len(payload)) + payload
        return out + b"\x00" * (len(payload) & 1)

    def lst(typ, payload):
        return b"LIST" + struct.pack("<I", 4 + len(payload)) + typ + payload

    hdrl = lst(b"hdrl", chunk(b"avih", bytes(avih)) + lst(b"strl", bytes(video_strl)))

    # movi, plus an idx1 whose offsets are relative to the start of the
    # movi LIST's data (the conventional AVI reading).
    movi_payload = bytearray()
    idx = bytearray()
    for payload in frames:
        idx += b"00dc"
        idx += struct.pack("<I", AVIIF_KEYFRAME if payload[0] & 0x01 else 0)
        idx += struct.pack("<I", len(movi_payload) + 4)
        idx += struct.pack("<I", len(payload))
        movi_payload += chunk(b"00dc", payload)
    movi = lst(b"movi", bytes(movi_payload))

    body = hdrl + movi + chunk(b"idx1", bytes(idx))
    with open(dst, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 4 + len(body)) + b"AVI " + body)
    print(f"{dst}: {len(frames)} frames, {8 + 4 + len(body)} bytes")


if __name__ == "__main__":
    main()
