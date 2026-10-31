/**
 * @vitest-environment node
 *
 * The Matroska demuxer against the real fixtures the upload paths validate:
 * `testdata/av1/*.mkv`, produced by ffmpeg + SVT-AV1 (see AV1.md §2.1/§3).
 *
 * Ground truth comes from `ffprobe`, not from our own parse — the point of
 * these tests is that the demuxer agrees with the muxer that wrote the file:
 *
 *     av1-opus.mkv   320×240 AV1 Main, 10 fps, 1.008 s → 10 video packets,
 *                    51 mono Opus packets, 1 video keyframe at 0.000
 *     av1-opus-indexed.mkv  the same idea at 3 s with a keyframe every second,
 *                    four clusters and a real `Cues` index at the end
 *     av1-noaudio.mkv  the same without the audio track
 *     h264-opus.mkv   H.264 video: the demuxer must refuse it
 *     truncated.mkv   a cut-off head: a structural error, not a wrong answer
 */
import { describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  CLUSTER_ID,
  CUES_ID,
  MkvError,
  MkvHeader,
  MkvSample,
  parseCluster,
  parseCues,
  parseMkvHeader,
  parseOpusHead,
  scanElement,
} from "./mkv-demux";

/** `zmbc/testdata/av1/<name>`, resolved from this file's own location. */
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

/** Walk every Cluster and collect its samples — what the player does. */
function demuxAll(bytes: Uint8Array, header: MkvHeader): MkvSample[] {
  const out: MkvSample[] = [];
  let pos = header.clustersStart;
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      out.push(
        ...parseCluster(
          bytes.subarray(element.dataStart, element.end),
          element.dataStart,
          header.timestampScaleNs,
        ),
      );
    }
    pos = element.end;
  }
  return out;
}

const MS = 1e6;

describe("parseMkvHeader", () => {
  it("reads the tracks, the scale and the duration of an AV1 + Opus file", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);

    expect(header.docType).toBe("matroska");
    expect(header.timestampScaleNs).toBe(1_000_000);
    // ffprobe: duration=1.008
    expect(header.durationNs! / 1e9).toBeCloseTo(1.008, 3);

    expect(header.video).not.toBeNull();
    expect(header.video!.codecId).toBe("V_AV1");
    expect(header.video!.width).toBe(320);
    expect(header.video!.height).toBe(240);
    expect(header.video!.trackNumber).toBe(1);
    // ffmpeg writes an `av1C` record here — the authoritative source for the
    // codec string — and a DefaultDuration of one frame at 10 fps.
    expect(header.video!.codecPrivate).not.toBeNull();
    expect(header.video!.defaultDurationNs).toBe(100_000_000);

    expect(header.audio).not.toBeNull();
    expect(header.audio!.codecId).toBe("A_OPUS");
    expect(header.audio!.trackNumber).toBe(2);
    expect(header.audio!.channels).toBe(1);
    expect(header.audio!.sampleRateHz).toBe(48000);
    expect(header.audio!.codecDelayNs).toBe(6_500_000);
    expect(header.audio!.codecPrivate).not.toBeNull();

    // The head is left behind only once the first Cluster has been found.
    expect(header.clustersStart).toBeGreaterThan(0);
    expect(header.clustersStart).toBeLessThan(bytes.length);
    const atCluster = scanElement(bytes, header.clustersStart);
    expect(atCluster?.id).toBe(CLUSTER_ID);
  });

  it("reads the OpusHead out of the audio track's CodecPrivate", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const opus = parseOpusHead(header.audio!.codecPrivate);

    expect(opus).not.toBeNull();
    // libopus writes 312 samples of lookahead at 48 kHz (6.5 ms) — dropping it
    // is what keeps the audio from starting early, and it agrees with the
    // Matroska CodecDelay above.
    expect(opus!.preSkip).toBe(312);
    expect(opus!.channels).toBe(header.audio!.channels);
    expect(opus!.inputSampleRate).toBe(48000);
    expect(opus!.mappingFamily).toBe(0);
  });

  it("returns null rather than guessing when CodecPrivate is not an OpusHead", () => {
    expect(parseOpusHead(null)).toBeNull();
    expect(parseOpusHead(new Uint8Array([1, 2, 3]))).toBeNull();
    expect(parseOpusHead(new Uint8Array(19))).toBeNull();
  });

  it("reports no audio track for a video-only rendition", () => {
    const bytes = fixture("av1-noaudio.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    expect(header.video?.codecId).toBe("V_AV1");
    expect(header.audio).toBeNull();
  });

  it("refuses an H.264 rendition rather than demuxing it", () => {
    const bytes = fixture("h264-opus.mkv");
    expect(() => parseMkvHeader(bytes, bytes.length)).toThrow(MkvError);
    expect(() => parseMkvHeader(bytes, bytes.length)).toThrow(/V_AV1/);
  });

  it("reports a truncated head as a structural error", () => {
    const bytes = fixture("truncated.mkv");
    expect(() => parseMkvHeader(bytes, bytes.length)).toThrow(MkvError);
  });

  it("rejects an oversized Segment declaration before trusting the payload", () => {
    const bytes = fixture("av1-opus.mkv");
    // Claim the file is smaller than the Segment it declares.
    expect(() => parseMkvHeader(bytes, 64)).toThrow(/exceeds the file size/);
  });

  it("refuses a non-EBML file by its first bytes, not its extension", () => {
    const zmbc = new Uint8Array([0x5a, 0x4d, 0x42, 0x43, 0, 0, 0, 0]);
    expect(() => parseMkvHeader(zmbc, zmbc.length)).toThrow(/not a Matroska file/);
  });
});

describe("cluster demuxing", () => {
  it("yields every video frame with the timestamps and keyframe flags ffprobe reports", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);
    const video = samples.filter((s) => s.trackNumber === header.video!.trackNumber);

    // ffprobe: nb_read_packets=10, pts 0.000 … 0.900 at 10 fps.
    expect(video.length).toBe(10);
    expect(video.filter((s) => s.keyframe).length).toBe(1);
    expect(video[0].keyframe).toBe(true);
    expect(video[0].timestampNs).toBe(0);
    for (let i = 1; i < video.length; i++) {
      expect(video[i].timestampNs).toBeCloseTo(i * 100 * MS, 3);
      expect(video[i].keyframe).toBe(false);
    }
    // Every AV1 frame carries its own bitstream (the sequence header is in-band
    // and the frame OBU follows it), so no frame may come back empty.
    for (const sample of video) expect(sample.data.length).toBeGreaterThan(0);
  });

  it("yields the Opus packets in order, one block each", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);
    const audio = samples.filter((s) => s.trackNumber === header.audio!.trackNumber);

    // ffprobe: nb_read_packets=51. The timestamps are the container's own —
    // ffprobe's negative first pts is the same block minus the 6.5 ms codec
    // delay, which the audio layer applies from OpusHead, not the demuxer.
    expect(audio.length).toBe(51);
    expect(audio[0].timestampNs).toBe(0);
    for (let i = 1; i < audio.length; i++) {
      const step = audio[i].timestampNs - audio[i - 1].timestampNs;
      // One Opus packet at 48 kHz on the muxer's millisecond timescale.
      expect(step).toBeGreaterThanOrEqual(19 * MS);
      expect(step).toBeLessThanOrEqual(21 * MS);
    }
    for (const sample of audio) expect(sample.data.length).toBeGreaterThan(0);
  });

  it("splits the blocks exactly where ffprobe does", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);
    const sizes = (track: number) =>
      samples.filter((s) => s.trackNumber === track).map((s) => s.data.length);

    // ffprobe -show_entries packet=size, select_streams v / a. Matching the
    // muxer's own packet boundaries (not just the count) is what says the block
    // walk and the lacing are right rather than merely self-consistent — and
    // the single-byte frames here are AV1 `show_existing_frame` OBUs, so a
    // demuxer that dropped or merged them would show up immediately.
    expect(sizes(header.video!.trackNumber)).toEqual([
      2815, 3329, 3, 268, 3, 585, 3, 267, 3, 353,
    ]);
    expect(sizes(header.audio!.trackNumber).slice(0, 8)).toEqual([
      115, 73, 77, 79, 81, 78, 76, 70,
    ]);
  });

  it("keeps every sample's reported offset pointing at its own bytes", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    for (const sample of demuxAll(bytes, header)) {
      const atOffset = bytes.subarray(sample.offset, sample.offset + sample.data.length);
      expect(Array.from(atOffset)).toEqual(Array.from(sample.data));
    }
  });

  it("covers the whole file: the last Cluster ends at the last byte", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    let pos = header.clustersStart;
    let clusters = 0;
    while (pos < bytes.length) {
      const element = scanElement(bytes, pos);
      expect(element).not.toBeNull();
      if (element!.id === CLUSTER_ID) clusters++;
      pos = element!.end;
    }
    expect(clusters).toBeGreaterThan(0);
    expect(pos).toBe(bytes.length);
  });
});

describe("the container's seek index (Cues)", () => {
  it("finds the Cues element through the SeekHead", () => {
    const bytes = fixture("av1-opus-indexed.mkv");
    const header = parseMkvHeader(bytes, bytes.length);

    // SeekPosition is relative to the Segment payload, not to the file: a
    // parser that forgot that would be 52 bytes off and land in frame data.
    expect(header.segmentDataStart).toBeGreaterThan(0);
    expect(header.cuesOffset).not.toBeNull();
    const at = scanElement(bytes, header.cuesOffset!);
    expect(at?.id).toBe(CUES_ID);
  });

  it("indexes every keyframe of the rendition, in time order", () => {
    const bytes = fixture("av1-opus-indexed.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const cues = parseCues(
      bytes.subarray(header.cuesOffset!),
      header.segmentDataStart,
      header.timestampScaleNs,
      header.video!.trackNumber,
    );

    // ffprobe: keyframes at 0.000, 1.000 and 2.000 s, one per second.
    expect(cues.map((c) => c.timeMs)).toEqual([0, 1000, 2000]);
    for (const cue of cues) {
      // Each cue has to land on a Cluster's first byte — that is what the
      // player hands back to its element reader when it seeks.
      const element = scanElement(bytes, cue.offset);
      expect(element?.id).toBe(CLUSTER_ID);
      const first = parseCluster(
        bytes.subarray(element!.dataStart, element!.end),
        element!.dataStart,
        header.timestampScaleNs,
      ).find((s) => s.trackNumber === header.video!.trackNumber);
      expect(first?.keyframe).toBe(true);
      expect(Math.round(first!.timestampNs / MS)).toBe(cue.timeMs);
    }
  });

  it("skips the CRC-32 element the muxer writes inside Cues", () => {
    // Every fixture's Cues starts with a `CRC-32` child (id 0xBF, four bytes)
    // before the first CuePoint. A parser that insisted Cues begin with a
    // CuePoint would find no index in a perfectly indexed file.
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    expect(header.cuesOffset).not.toBeNull();
    const cues = parseCues(
      bytes.subarray(header.cuesOffset!),
      header.segmentDataStart,
      header.timestampScaleNs,
      header.video!.trackNumber,
    );
    expect(cues).toEqual([{ timeMs: 0, offset: header.clustersStart }]);
  });

  it("yields nothing rather than throwing for bytes that are not Cues", () => {
    const bytes = fixture("av1-opus.mkv");
    const header = parseMkvHeader(bytes, bytes.length);
    const notCues = bytes.subarray(header.clustersStart);
    expect(
      parseCues(notCues, header.segmentDataStart, header.timestampScaleNs, 1),
    ).toEqual([]);
  });
});
