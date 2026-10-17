/**
 * @vitest-environment node
 *
 * The Matroska writer, round-tripped through our own demuxer.
 *
 * The point of these tests is not "the bytes look plausible" — it is that the
 * file the browser muxes is readable by the exact code that will play it:
 * `parseMkvHeader` must find both tracks and the duration, `parseCluster`
 * must return every frame with the timestamp and keyframe flag it was given,
 * and `parseCues` must find a cue per keyframe cluster pointing at a real
 * `Cluster` element (that offset is what makes a far seek cheap).
 */
import { describe, expect, it } from "vitest";
import { CLUSTER_ID, MkvHeader, MkvSample, parseCluster, parseCues, parseMkvHeader, parseOpusHead, scanElement } from "./mkv-demux";
import { buildAv1CodecPrivate, buildOpusHead, MkvWriter } from "./mkv-writer";
import type { Av1CodecInfo } from "./av1-codec";

const AV1_INFO: Av1CodecInfo = {
  profile: 0,
  level: 5,
  tier: "M",
  bitDepth: 8,
  width: 320,
  height: 240,
};

/** A sequence header OBU is not needed to lay out a file; `av1C` accepts none. */
function codecPrivate(): Uint8Array {
  return buildAv1CodecPrivate(AV1_INFO, null);
}

function writer(withAudio = true): MkvWriter {
  return new MkvWriter({
    video: {
      width: 320,
      height: 240,
      codecPrivate: codecPrivate(),
      frameRate: { num: 10, den: 1 },
    },
    audio: withAudio
      ? {
          sampleRate: 48_000,
          channels: 2,
          codecPrivate: buildOpusHead(2, 312, 48_000),
          preSkipSamples: 312,
        }
      : undefined,
  });
}

const MS = 1e6;

/** 3 s of 10 fps video, one keyframe per second, 20 ms audio packets. */
function buildFile(withAudio = true, finishSeconds = 3): { bytes: Uint8Array; frames: number } {
  const out = writer(withAudio);
  const frames = finishSeconds * 10;
  for (let i = 0; i < frames; i++) {
    const data = new Uint8Array([0x12, 0x00, i & 0xff, 0x34]); // dummy OBUs
    out.addVideoChunk(data, Math.round((i * MS) / 10), i % 10 === 0);
  }
  if (withAudio) {
    for (let i = 0; i < finishSeconds * 50; i++) {
      out.addAudioChunk(new Uint8Array([0xfc, 0x01, i & 0xff]), Math.round(i * 20_000));
    }
  }
  return { bytes: out.finish(finishSeconds * 1_000_000), frames };
}

function demuxAll(bytes: Uint8Array, header: MkvHeader): MkvSample[] {
  const out: MkvSample[] = [];
  let pos = header.clustersStart;
  while (pos < bytes.length) {
    const element = scanElement(bytes, pos);
    if (!element) break;
    if (element.id === CLUSTER_ID) {
      out.push(
        ...parseCluster(bytes.subarray(element.dataStart, element.end), element.dataStart, header.timestampScaleNs),
      );
    }
    pos = element.end;
  }
  return out;
}

describe("MkvWriter", () => {
  it("writes a file the demuxer reads: both tracks, duration, av1C", () => {
    const { bytes } = buildFile();
    const header = parseMkvHeader(bytes, bytes.length);

    expect(header.docType).toBe("matroska");
    expect(header.video?.codecId).toBe("V_AV1");
    expect(header.video?.width).toBe(320);
    expect(header.video?.height).toBe(240);
    expect(header.video?.defaultDurationNs).toBe(100_000_000); // 10 fps
    expect(header.audio?.codecId).toBe("A_OPUS");
    expect(header.audio?.channels).toBe(2);
    expect(header.audio?.sampleRateHz).toBe(48_000);
    expect(header.durationNs).toBe(3_000_000_000);

    // The av1C record parses back to the stream's own parameters.
    const privateBytes = header.video!.codecPrivate!;
    expect(privateBytes[0]).toBe(0x81); // marker + version 1
    expect((privateBytes[1] >> 5) & 0x07).toBe(0); // profile
    expect(privateBytes[1] & 0x1f).toBe(5); // level
    expect(privateBytes[2] & 0x40).toBe(0); // 8-bit

    // The OpusHead carries the encoder lookahead, which is what the decoder
    // trims — a muxer that drops it starts the audio a few ms early.
    const opus = parseOpusHead(header.audio!.codecPrivate);
    expect(opus?.preSkip).toBe(312);
    expect(header.audio?.codecDelayNs).toBe(Math.round((312 / 48_000) * 1e9));
  });

  it("keeps every frame's timestamp and keyframe flag", () => {
    const { bytes, frames } = buildFile();
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);
    const video = samples.filter((s) => s.trackNumber === 1);
    const audio = samples.filter((s) => s.trackNumber === 2);

    expect(video.length).toBe(frames);
    expect(video[0].timestampNs).toBe(0);
    expect(video[1].timestampNs).toBe(100 * MS);
    expect(video[29].timestampNs).toBe(2900 * MS);
    // One keyframe per second: frames 0, 10, 20 — and only those.
    expect(video.filter((s) => s.keyframe).map((s) => s.timestampNs / MS)).toEqual([0, 1000, 2000]);
    expect(video[0].data).toEqual(new Uint8Array([0x12, 0x00, 0x00, 0x34]));

    expect(audio.length).toBe(150);
    expect(audio[0].timestampNs).toBe(0);
    expect(audio[149].timestampNs).toBe(2980 * MS);
    expect(audio.every((s) => !s.keyframe)).toBe(true);
  });

  it("writes a Cues index whose offsets point at real clusters", () => {
    const { bytes } = buildFile();
    const header = parseMkvHeader(bytes, bytes.length);

    // The SeekHead is what tells the player where Cues is at all.
    expect(header.cuesOffset).not.toBeNull();
    // `parseCues` takes a window that starts exactly at the Cues element.
    const cues = parseCues(
      bytes.subarray(header.cuesOffset!),
      header.segmentDataStart,
      header.timestampScaleNs,
      header.video!.trackNumber,
    );
    expect(cues.map((c) => c.timeMs)).toEqual([0, 1000, 2000]);
    for (const cue of cues) {
      const element = scanElement(bytes, cue.offset);
      expect(element?.id).toBe(CLUSTER_ID);
    }
  });

  it("writes no audio track when none is configured", () => {
    const { bytes } = buildFile(false);
    const header = parseMkvHeader(bytes, bytes.length);
    expect(header.audio).toBeNull();
    expect(header.video).not.toBeNull();
    expect(demuxAll(bytes, header).every((s) => s.trackNumber === 1)).toBe(true);
  });

  it("assigns an audio packet that straddles a cluster boundary to the earlier cluster", () => {
    const out = writer();
    // Keyframe clusters at 0 and 1000 ms; a packet at 990 ms belongs to the
    // first cluster, one at 1000 to the second — the negative-offset case the
    // block timestamp's signedness exists for.
    out.addVideoChunk(new Uint8Array([1]), 0, true);
    out.addVideoChunk(new Uint8Array([2]), 990_000, false);
    out.addVideoChunk(new Uint8Array([3]), 1_000_000, true);
    out.addAudioChunk(new Uint8Array([0xaa]), 990_000);
    out.addAudioChunk(new Uint8Array([0xbb]), 1_000_000);
    const bytes = out.finish(2_000_000);
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);

    const audio = samples.filter((s) => s.trackNumber === 2).map((s) => s.timestampNs / MS);
    expect(audio).toEqual([990, 1000]);
  });

  it("refuses a file with no video keyframe and one with no chunks", () => {
    const noKeyframe = writer(false);
    noKeyframe.addVideoChunk(new Uint8Array([1]), 0, false);
    expect(() => noKeyframe.finish()).toThrow(/no video keyframe/);

    expect(() => writer().finish()).toThrow(/no chunks/);
  });

  it("splits a cluster when a GOP runs past the int16 block offset", () => {
    const out = writer(false);
    out.addVideoChunk(new Uint8Array([1]), 0, true);
    // 40 s without a keyframe: the second frame cannot be expressed as a
    // cluster-relative int16, so the writer starts an implicit cluster.
    out.addVideoChunk(new Uint8Array([2]), 40_000_000, false);
    const bytes = out.finish(41_000_000);
    const header = parseMkvHeader(bytes, bytes.length);
    const samples = demuxAll(bytes, header);
    expect(samples.map((s) => s.timestampNs / MS)).toEqual([0, 40_000]);
    expect(out.diagnostics.join(" ")).toMatch(/cluster split/);
  });
});
