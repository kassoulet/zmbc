/**
 * Tests for the Ogg Opus OpusTags repair (the encoder strips the page,
 * — see audio.ts) and the Ogg CRC-32 implementation.
 *
 * The fixture (`test-fixtures/stripped-opus.bin`) is a real per-GOP
 * stream extracted from `videos/avi-zmbc/astral_001.zmbc` (audio codec =
 * Opus): the OpusHead page (seqno 0) plus the first audio page (seqno 2
 * — note the gap where the stripped OpusTags page, seqno 1, used to
 * be). Golden CRCs were produced by an independent Python reference
 * implementation and match the CRCs ffmpeg writes.
 */

import { readFileSync } from "node:fs";
import { describe, it, expect } from "vitest";
import { ensureOggOpusTags, oggCrc32 } from "./audio";

/** OpusHead page + first audio page of a -stripped GOP stream. */
const STRIPPED_FIXTURE: Uint8Array = new Uint8Array(
  readFileSync(new URL("./test-fixtures/stripped-opus.bin", import.meta.url)),
);

/** Golden: CRC stored in the OpusHead page header (bytes 22..25 LE). */
const OPUS_HEAD_CRC = 0x514e15d6;
/** Golden: CRC of the synthetic minimal OpusTags page. */
const OPUS_TAGS_PAGE_CRC = 0x60d0e3f3;

/** 44 bytes: a minimal Ogg page carrying "OpusTags" + 0 comments. */
const OPUS_TAGS_PAGE_LEN = 44;
/** 47 bytes: "OggS" header (27) + 1 lacing byte (0x13=19) + 19-byte OpusHead. */
const OPUS_HEAD_PAGE_LEN = 47;

/** Zero a page's 4-byte CRC field, per the Ogg checksum definition. */
function withZeroCrc(page: Uint8Array): Uint8Array {
  const out = page.slice();
  for (let i = 0; i < 4; i++) out[22 + i] = 0;
  return out;
}

function isMagic(bytes: Uint8Array, off: number, magic: string): boolean {
  if (off + magic.length > bytes.length) return false;
  for (let i = 0; i < magic.length; i++) {
    if (bytes[off + i] !== magic.charCodeAt(i)) return false;
  }
  return true;
}

describe("oggCrc32", () => {
  it("reproduces the CRC ffmpeg stored in the OpusHead page (golden)", () => {
    const headPage = STRIPPED_FIXTURE.subarray(0, OPUS_HEAD_PAGE_LEN);
    expect(oggCrc32(withZeroCrc(headPage))).toBe(OPUS_HEAD_CRC);
  });

  it("produces the golden CRC for the synthetic OpusTags page", () => {
    const repaired = ensureOggOpusTags(STRIPPED_FIXTURE);
    // Repaired layout: [OpusHead][OpusTags][audio…]
    const tagsPage = repaired.subarray(OPUS_HEAD_PAGE_LEN, OPUS_HEAD_PAGE_LEN + OPUS_TAGS_PAGE_LEN);
    expect(tagsPage.length).toBe(OPUS_TAGS_PAGE_LEN);
    expect(oggCrc32(withZeroCrc(tagsPage))).toBe(OPUS_TAGS_PAGE_CRC);
  });
});

describe("ensureOggOpusTags", () => {
  it("re-inserts a minimal OpusTags page after OpusHead", () => {
    const repaired = ensureOggOpusTags(STRIPPED_FIXTURE);

    expect(repaired).not.toBe(STRIPPED_FIXTURE);
    expect(repaired.length).toBe(STRIPPED_FIXTURE.length + OPUS_TAGS_PAGE_LEN);

    // Page 1 = OpusHead, page 2 = OpusTags, page 3 = audio.
    expect(isMagic(repaired, 28, "OpusHead")).toBe(true);
    const tagsOff = OPUS_HEAD_PAGE_LEN + 28; // skip page 2's 27-byte header + lacing
    expect(isMagic(repaired, tagsOff, "OpusTags")).toBe(true);
  });

  it("numbers the inserted page so seqnos are contiguous (0,1,2,…)", () => {
    const repaired = ensureOggOpusTags(STRIPPED_FIXTURE);

    const seqnoOf = (page: Uint8Array): number =>
      page[18] | (page[19] << 8) | (page[20] << 16) | (page[21] << 24);

    // The fixture's audio page had seqno 2 (the stripped OpusTags page
    // was seqno 1); after repair the sequence is contiguous 0,1,2.
    expect(seqnoOf(repaired.subarray(0, OPUS_HEAD_PAGE_LEN))).toBe(0);
    expect(
      seqnoOf(
        repaired.subarray(OPUS_HEAD_PAGE_LEN, OPUS_HEAD_PAGE_LEN + OPUS_TAGS_PAGE_LEN),
      ),
    ).toBe(1);
    const audioOff = OPUS_HEAD_PAGE_LEN + OPUS_TAGS_PAGE_LEN;
    expect(seqnoOf(repaired.subarray(audioOff, audioOff + 27))).toBe(2);
  });

  it("matches the OpusHead serial on the inserted page", () => {
    const repaired = ensureOggOpusTags(STRIPPED_FIXTURE);
    const serialOf = (page: Uint8Array): number =>
      page[14] | (page[15] << 8) | (page[16] << 16) | (page[17] << 24);
    expect(
      serialOf(repaired.subarray(OPUS_HEAD_PAGE_LEN, OPUS_HEAD_PAGE_LEN + OPUS_TAGS_PAGE_LEN)),
    ).toBe(serialOf(repaired.subarray(0, OPUS_HEAD_PAGE_LEN)));
  });

  it("is a no-op on streams that already carry OpusTags", () => {
    const repairedOnce = ensureOggOpusTags(STRIPPED_FIXTURE);
    const repairedTwice = ensureOggOpusTags(repairedOnce);
    expect(repairedTwice).toBe(repairedOnce); // same reference — no re-repair
  });

  it("returns the input unchanged for non-Ogg data (FLAC, empty, short)", () => {
    const flacHead = new Uint8Array([0x66, 0x4c, 0x61, 0x43, 0x00, 0x00, 0x00, 0x22]); // "fLaC"
    expect(ensureOggOpusTags(flacHead)).toBe(flacHead);
    expect(ensureOggOpusTags(new Uint8Array(0))).toEqual(new Uint8Array(0));
    const tiny = new Uint8Array([0x4f, 0x67, 0x67, 0x53]); // "OggS" only
    expect(ensureOggOpusTags(tiny)).toBe(tiny);
  });

  it("returns the input unchanged for a non-Opus Ogg stream (e.g. Vorbis)", () => {
    // Two pages whose first payload is "vorbis" (not OpusHead) — the
    // repair must not touch a non-Opus stream even with 2+ pages.
    const fake = new Uint8Array(27 + 1 + 8 + 27 + 1 + 8);
    fake.set([0x4f, 0x67, 0x67, 0x53], 0); // "OggS"
    fake[5] = 0x02; // BOS
    fake[26] = 1; // one segment
    fake[27] = 8; // 8-byte payload
    fake.set([0x76, 0x6f, 0x72, 0x62, 0x69, 0x73], 28); // "vorbis"
    fake.set([0x4f, 0x67, 0x67, 0x53], 36); // "OggS" page 2
    fake[62] = 1;
    fake[63] = 8;
    expect(ensureOggOpusTags(fake)).toBe(fake);
  });
});
