/**
 * @vitest-environment node
 *
 * The AV1 codec string, from both sources, against the committed
 * `testdata/av1/av1-opus.mkv` (320×240, AV1 Main, 8-bit — `ffprobe`: profile
 * Main, pix_fmt yuv420p).
 *
 * `av01.0.00M.08` is derived from `ffprobe`'s own report, not from our parser:
 * profile 0 (Main), `seq_level_idx` 0 (level 2.0 — SVT-AV1 does not raise it for
 * a 1-second 320×240 clip), tier M, 8-bit.
 *
 * Both sources are asserted, and against each other. ffmpeg writes the
 * parameters twice — once in the `av1C` CodecPrivate and once in the in-band
 * sequence header of the first keyframe — so a parser that reads only one of
 * them would otherwise never be caught when the other is what a file carries.
 */
import { describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  av1CodecString,
  av1CodecStringFor,
  parseAv1CodecPrivate,
  parseAv1Obus,
  parseAv1SequenceHeader,
} from "./av1-codec";
import { CLUSTER_ID, MkvSample, parseCluster, parseMkvHeader, scanElement } from "./mkv-demux";

function fixture(name: string): Uint8Array {
  const dir = join(
    fileURLToPath(new URL(".", import.meta.url)),
    "..",
    "..",
    "..",
    "testdata",
    "av1",
  );
  const path = join(dir, name);
  if (!existsSync(path)) {
    throw new Error(`missing fixture ${path} — run from a full zmbc checkout`);
  }
  return new Uint8Array(readFileSync(path));
}

/** The first video keyframe of the fixture: its bytes are the in-band OBUs. */
function firstKeyframe(bytes: Uint8Array): Uint8Array {
  const header = parseMkvHeader(bytes, bytes.length);
  let pos = header.clustersStart;
  const samples: MkvSample[] = [];
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      samples.push(
        ...parseCluster(
          bytes.subarray(element.dataStart, element.end),
          element.dataStart,
          header.timestampScaleNs,
        ),
      );
    }
    pos = element.end;
  }
  const key = samples.find((s) => s.trackNumber === header.video!.trackNumber && s.keyframe);
  if (!key) throw new Error("fixture has no video keyframe");
  return key.data;
}

const MAIN_8BIT_STRING = "av01.0.00M.08";

describe("av1CodecString", () => {
  /** The codec string does not depend on the coded size. */
  const at = (profile: number, level: number, tier: "M" | "H", bitDepth: number) =>
    av1CodecString({ profile, level, tier, bitDepth, width: 0, height: 0 });

  it("encodes profile, level+tier and bit depth the way the format specifies", () => {
    expect(at(0, 0, "M", 8)).toBe("av01.0.00M.08");
    // seq_level_idx 5 is AV1 level 3.1 — the familiar 1080p Main string.
    expect(at(0, 5, "M", 8)).toBe("av01.0.05M.08");
    expect(at(1, 13, "H", 10)).toBe("av01.1.13H.10");
    expect(at(2, 23, "H", 12)).toBe("av01.2.23H.12");
  });
});

describe("parseAv1CodecPrivate", () => {
  const record = (bytes: number[]) => new Uint8Array(bytes);

  /** The record carries no coded size, so `width`/`height` come back 0. */
  const params = (info: ReturnType<typeof parseAv1CodecPrivate>) => ({
    profile: info!.profile,
    level: info!.level,
    tier: info!.tier,
    bitDepth: info!.bitDepth,
  });

  it("reads profile, level, tier and bit depth out of an av1C record", () => {
    // marker+version 1, profile 0 / level 0, tier M / 8-bit 4:2:0.
    const info = parseAv1CodecPrivate(record([0x81, 0x00, 0x0c, 0x00, 0x0a, 0x0b]));
    expect(params(info)).toEqual({ profile: 0, level: 0, tier: "M", bitDepth: 8 });
  });

  it("reads a High-profile 10-bit record", () => {
    // profile 1 (0x20), level 5 (0x05), tier H + high_bitdepth (0xc0 | 0x40),
    // twelve_bit 0 → 10-bit.
    const info = parseAv1CodecPrivate(record([0x81, 0x25, 0xc0, 0x00]));
    expect(params(info)).toEqual({ profile: 1, level: 5, tier: "H", bitDepth: 10 });
  });

  it("reads a Professional-profile 12-bit record", () => {
    // profile 2 (0x40), level 8 (0x08), tier M + high_bitdepth + twelve_bit.
    const info = parseAv1CodecPrivate(record([0x81, 0x48, 0x60, 0x00]));
    expect(params(info)).toEqual({ profile: 2, level: 8, tier: "M", bitDepth: 12 });
  });

  it("refuses anything that is not a version-1 record", () => {
    expect(parseAv1CodecPrivate(null)).toBeNull();
    expect(parseAv1CodecPrivate(new Uint8Array([0x81, 0x00, 0x0c]))).toBeNull(); // too short
    expect(parseAv1CodecPrivate(record([0x01, 0x00, 0x0c, 0x00]))).toBeNull(); // marker bit clear
    expect(parseAv1CodecPrivate(record([0x82, 0x00, 0x0c, 0x00]))).toBeNull(); // version 2
  });
});

describe("parseAv1SequenceHeader / parseAv1Obus", () => {
  it("reads the same parameters from the fixture's in-band sequence header", () => {
    const bytes = fixture("av1-opus.mkv");
    const info = parseAv1Obus(firstKeyframe(bytes));

    expect(info).not.toBeNull();
    expect(av1CodecString(info!)).toBe(MAIN_8BIT_STRING);
  });

  it("walks the header far enough to recover the coded size", () => {
    // The strongest check that the bit walk is right rather than merely
    // self-consistent: it must land on exactly the geometry ffprobe reports for
    // the fixture (320×240). A parse that reads the wrong number of bits for a
    // preceding flag desynchronises and gets this wrong, while still producing
    // a plausible-looking bit depth. The field order is pinned to ffmpeg's
    // `trace_headers` output for this file, which prints each field with its
    // bit offset.
    const bytes = fixture("av1-opus.mkv");
    const info = parseAv1Obus(firstKeyframe(bytes));
    expect(info!.width).toBe(320);
    expect(info!.height).toBe(240);
  });

  it("agrees with the av1C record the muxer wrote", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const fromPrivate = parseAv1CodecPrivate(header.video!.codecPrivate);
    const fromStream = parseAv1Obus(firstKeyframe(bytes));

    expect(fromPrivate).not.toBeNull();
    expect(fromStream).not.toBeNull();
    // Same parameters from two independent encodings of them; the record has no
    // coded size, so only the codec-string inputs are compared.
    expect(av1CodecString(fromStream!)).toBe(av1CodecString(fromPrivate!));
    expect(fromStream!.width).toBe(header.video!.width);
    expect(fromStream!.height).toBe(header.video!.height);
  });

  it("returns null for a stream with no sequence header rather than guessing", () => {
    // A temporal-delimiter OBU (type 2) then EOF.
    expect(parseAv1Obus(new Uint8Array([0x12, 0x00]))).toBeNull();
    expect(parseAv1Obus(new Uint8Array(0))).toBeNull();
    // A sequence header OBU whose size runs past the end of the buffer.
    expect(parseAv1Obus(new Uint8Array([0x0a, 0x40, 0x01]))).toBeNull();
  });

  it("returns null instead of throwing on a truncated sequence header", () => {
    expect(parseAv1SequenceHeader(new Uint8Array([0x00]))).toBeNull();
    expect(parseAv1SequenceHeader(new Uint8Array(0))).toBeNull();
  });
});

describe("av1CodecStringFor", () => {
  it("uses the CodecPrivate when the muxer wrote one", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    expect(av1CodecStringFor(header, null)).toBe(MAIN_8BIT_STRING);
  });

  it("falls back to the first keyframe when there is no CodecPrivate", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    header.video!.codecPrivate = null;
    expect(av1CodecStringFor(header, firstKeyframe(bytes))).toBe(MAIN_8BIT_STRING);
  });

  it("reports null when neither source describes the stream", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    header.video!.codecPrivate = null;
    expect(av1CodecStringFor(header, null)).toBeNull();
  });
});
