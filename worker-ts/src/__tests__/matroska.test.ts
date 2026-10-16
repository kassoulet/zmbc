// The Matroska (AV1 + Opus) upload check — accept/reject table.
//
// Two fixture sources, both real:
//
//   - `helpers.buildMkv`: a minimal EBML writer, so each defect (a codec, a
//     missing track, a lying Segment size, tracks after the first cluster)
//     can be exercised one at a time without a video file;
//   - `mkv_fixtures`: the head bytes of the files in `zmbc/testdata/av1/`,
//     generated with ffmpeg — the same bytes the Rust `zmbc-inspect` suite
//     reads in full, so the two implementations are pinned to each other and
//     a real muxer stays in the loop.
//
// `checkAv1Matroska` is handed a HEAD plus the object's true size, exactly as
// `upload_complete` hands it R2's ranged read plus `object.size`.

import { describe, it, expect } from 'vitest';
import { checkAv1Matroska, parseMatroskaStart, verifyAv1Matroska } from '../matroska';
import { buildMkv } from './helpers';
import { MKV_HEADS, MKV_SIZES } from './mkv_fixtures';

function indexOfSequence(haystack: Uint8Array, needle: number[]): number {
  outer: for (let i = 0; i + needle.length <= haystack.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return i;
  }
  return -1;
}

function headOf(name: string): Uint8Array {
  const b64 = MKV_HEADS[name];
  if (!b64) throw new Error(`no fixture head for ${name}`);
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

/** The check as the upload path runs it: head bytes + the object's real size. */
function checkFixture(name: string) {
  return checkAv1Matroska(headOf(name), MKV_SIZES[name]);
}

describe('matroska: real ffmpeg fixtures', () => {
  it('accepts an AV1 + Opus MKV', () => {
    const result = checkFixture('av1-opus.mkv');
    expect(typeof result).not.toBe('string');
    if (typeof result === 'string') return;
    expect(result.width).toBe(320);
    expect(result.height).toBe(240);
    expect(result.videoTracks).toBe(1);
    expect(result.audioTracks).toBe(1);
    // ffmpeg writes ~1.008s for a 1s source at 10fps.
    expect(result.durationMs).toBeGreaterThan(900);
    expect(result.durationMs).toBeLessThan(1200);
  });

  it.each([
    ['h264-opus.mkv', "video track codec is 'V_MPEG4/ISO/AVC', expected 'V_AV1' (AV1)"],
    ['vp9-opus.mkv', "video track codec is 'V_VP9', expected 'V_AV1' (AV1)"],
    ['av1-noaudio.mkv', 'no audio track (an Opus track is required)'],
    ['av1-opus.mp4', 'not a Matroska file'],
    ['truncated.mkv', 'exceeds the file size'],
  ])('rejects %s with a reason that names the failure', (name, expected) => {
    const result = checkFixture(name);
    expect(typeof result).toBe('string');
    expect(result as string).toContain(expected);
  });
});

describe('matroska: constructed containers', () => {
  it('accepts a well-formed AV1 + Opus container and reports what it read', () => {
    const bytes = buildMkv();
    const result = checkAv1Matroska(bytes, bytes.length);
    expect(typeof result).not.toBe('string');
    if (typeof result === 'string') return;
    expect(result.width).toBe(320);
    expect(result.height).toBe(240);
    expect(result.durationMs).toBe(1000);
  });

  it('accepts DocType webm and ignores extra tracks', () => {
    const bytes = buildMkv({
      docType: 'webm',
      extraTracks: [{ trackType: 17, codecId: 'S_TEXT/UTF8' }],
    });
    const parsed = parseMatroskaStart(bytes, bytes.length);
    expect(typeof parsed).not.toBe('string');
    if (typeof parsed === 'string') return;
    expect(parsed.tracks).toHaveLength(3);
    expect(verifyAv1Matroska(parsed)).not.toBeTypeOf('string');
  });

  it('rejects a DocType that is neither matroska nor webm', () => {
    const bytes = buildMkv({ docType: 'notmatroska' });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('DocType');
  });

  it.each([['V_MPEG4/ISO/AVC'], ['V_VP9'], ['V_MPEG2']])(
    'rejects video codec %s naming AV1',
    (codec) => {
      const bytes = buildMkv({ videoCodec: codec });
      const reason = checkAv1Matroska(bytes, bytes.length) as string;
      expect(reason).toContain('V_AV1');
      expect(reason).toContain(codec);
    }
  );

  it.each([['A_AAC'], ['A_AC3'], ['A_VORBIS']])('rejects audio codec %s naming Opus', (codec) => {
    const bytes = buildMkv({ audioCodec: codec });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('A_OPUS');
  });

  it('rejects a file with no video track', () => {
    const bytes = buildMkv({ noVideo: true });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('no video track');
  });

  it.each([
    ['width', { widthOverride: 0 }],
    ['height', { heightOverride: 0 }],
  ])('rejects a video track with no %s', (_label, spec) => {
    const bytes = buildMkv(spec);
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('PixelWidth/PixelHeight');
  });

  it('rejects a container with no Duration (it cannot be catalogued)', () => {
    const bytes = buildMkv({ durationTicks: null });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('Duration');
  });

  it('rejects a Segment that declares more than the file holds', () => {
    const bytes = buildMkv({ segmentSizeOverride: 9_000_000 });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('Segment size');
  });

  it('rejects Tracks written after the first Cluster', () => {
    const bytes = buildMkv({ clusterBeforeTracks: true });
    expect(checkAv1Matroska(bytes, bytes.length)).toContain('Tracks');
  });

  it('rejects bytes that are not EBML at all', () => {
    expect(checkAv1Matroska(new TextEncoder().encode('ZMBC not EBML at all'), 23)).toContain(
      'not a Matroska file'
    );
    expect(checkAv1Matroska(new Uint8Array(64), 64)).toContain('not a Matroska file');
  });

  it('rejects a head whose declared size runs past the window it was read into', () => {
    // A truncated head read (the object is longer than what we hold) must
    // report the structural problem rather than read out of bounds.
    const bytes = buildMkv().slice(0, 12);
    expect(typeof checkAv1Matroska(bytes, 100_000)).toBe('string');
  });

  it('accepts an unknown-size Segment (as a live muxer writes it)', () => {
    // Rewrite the Segment's size prefix as `01 FF FF FF FF FF FF FF`: an
    // 8-byte VINT with every data bit set, which a live/streaming muxer uses.
    const wellFormed = buildMkv();
    const segmentStart = indexOfSequence(wellFormed, [0x18, 0x53, 0x80, 0x67]);
    expect(segmentStart).toBeGreaterThan(0);
    const body = wellFormed.subarray(segmentStart + 5); // 4-byte id + 1-byte size
    const rewritten = new Uint8Array(segmentStart + 12 + body.length);
    rewritten.set(wellFormed.subarray(0, segmentStart + 4), 0);
    rewritten.set([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], segmentStart + 4);
    rewritten.set(body, segmentStart + 12);

    const parsed = parseMatroskaStart(rewritten, rewritten.length);
    expect(typeof parsed).not.toBe('string');
    if (typeof parsed === 'string') return;
    expect(parsed.segmentSize).toBeNull();
    expect(verifyAv1Matroska(parsed)).not.toBeTypeOf('string');
  });

  it('accepts a head window of an object larger than the window', () => {
    // The real case: a multi-gigabyte rendition, read as a head window plus
    // R2's full size. The Segment's declared size exceeds the window, so the
    // walk must clamp it and still find Info + Tracks.
    const whole = buildMkv();
    const head = whole.subarray(0, whole.length);
    const result = checkAv1Matroska(head, 8 * 1024 * 1024 * 1024);
    expect(typeof result).not.toBe('string');
  });
});
