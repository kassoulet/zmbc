/**
 * Unit tests for `src/transcode-config.ts`.
 *
 * Three knobs must resolve in the right order:
 *   - forced settings win over configured defaults, which win over the
 *     built-in code defaults;
 *   - runtime `window.ZMBC_*` globals win over build-time values;
 *   - an empty / malformed blob degrades to code defaults instead of crashing.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, afterEach } from "vitest";

import {
  audioCodecMode,
  compressionMode,
  describeTranscodeSettings,
  hasForcedTranscodeSettings,
  resolveTranscodeSettings,
  transcodeDefaults,
  transcodeForced,
  type TranscodeSettings,
} from "../src/transcode-config";

/** Representative built-in code defaults (mirrors the encode page). */
const CODE_DEFAULTS: TranscodeSettings = {
  compression: "zstd",
  zstdLevel: 19,
  gopSize: 256,
  audioCodec: "flac",
  flacLevel: 5,
  opusBitrate: 128,
};

/** Clear every runtime global so each test starts from the build-time default. */
afterEach(() => {
  delete window.ZMBC_TRANSCODE_DEFAULTS;
  delete window.ZMBC_TRANSCODE_FORCED;
});

// ═══════════════════════════════════════════════════════════════════
describe("resolveTranscodeSettings", () => {
  it("returns the code defaults when nothing is configured", () => {
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual(CODE_DEFAULTS);
  });

  it("applies configured defaults on top of the code defaults", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { zstdLevel: 15 };
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual({
      compression: "zstd",
      zstdLevel: 15,
      gopSize: 256,
      audioCodec: "flac",
      flacLevel: 5,
      opusBitrate: 128,
    });
  });

  it("forced settings win over configured defaults", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { compression: "zlib", zstdLevel: 15, gopSize: 128 };
    window.ZMBC_TRANSCODE_FORCED = { compression: "zstd", zstdLevel: 22 };
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual({
      compression: "zstd",
      zstdLevel: 22,
      gopSize: 128, // not forced → falls through to the configured default
      audioCodec: "flac",
      flacLevel: 5,
      opusBitrate: 128,
    });
  });

  it("forced settings win over the code defaults entirely", () => {
    window.ZMBC_TRANSCODE_FORCED = { compression: "zlib", zstdLevel: 3, gopSize: 64 };
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual({
      compression: "zlib",
      zstdLevel: 3,
      gopSize: 64,
      audioCodec: "flac", // not forced → code default
      flacLevel: 5,
      opusBitrate: 128,
    });
  });

  it("accepts a JSON-string runtime global", () => {
    window.ZMBC_TRANSCODE_FORCED = '{"compression":"zstd","zstdLevel":19,"gopSize":256}';
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual({
      compression: "zstd",
      zstdLevel: 19,
      gopSize: 256,
      audioCodec: "flac",
      flacLevel: 5,
      opusBitrate: 128,
    });
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("hasForcedTranscodeSettings", () => {
  it("is false when nothing is forced", () => {
    expect(hasForcedTranscodeSettings()).toBe(false);
  });

  it("is false when only defaults are configured", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { zstdLevel: 15 };
    expect(hasForcedTranscodeSettings()).toBe(false);
  });

  it("is true when any forced field is present", () => {
    window.ZMBC_TRANSCODE_FORCED = { gopSize: 128 };
    expect(hasForcedTranscodeSettings()).toBe(true);
  });

  it("is true when only audioCodec is forced", () => {
    window.ZMBC_TRANSCODE_FORCED = { audioCodec: "opus" };
    expect(hasForcedTranscodeSettings()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════
describe("audioCodec setting", () => {
  it("accepts flac and opus, drops anything else", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { audioCodec: "opus" };
    expect(transcodeDefaults()).toEqual({ audioCodec: "opus" });
    window.ZMBC_TRANSCODE_DEFAULTS = { audioCodec: "mp3" } as never;
    expect(transcodeDefaults()).toEqual({});
  });

  it("forced audioCodec wins over configured defaults", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { audioCodec: "flac" };
    window.ZMBC_TRANSCODE_FORCED = { audioCodec: "opus" };
    expect(resolveTranscodeSettings(CODE_DEFAULTS).audioCodec).toBe("opus");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("validation", () => {
  it("ignores malformed JSON instead of throwing", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = "{not json";
    expect(transcodeDefaults()).toEqual({});
    expect(resolveTranscodeSettings(CODE_DEFAULTS)).toEqual(CODE_DEFAULTS);
  });

  it("ignores unknown / wrong-typed fields", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { compression: "brotli", zstdLevel: "high", gopSize: null } as never;
    expect(transcodeDefaults()).toEqual({});
  });

  it("clamps out-of-range numeric fields", () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { zstdLevel: 99, gopSize: -5 };
    expect(transcodeDefaults()).toEqual({ zstdLevel: 22, gopSize: 0 });
  });

  it("treats an empty blob as unconfigured", () => {
    window.ZMBC_TRANSCODE_FORCED = "{}";
    expect(hasForcedTranscodeSettings()).toBe(false);
    expect(transcodeForced()).toEqual({});
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("helpers", () => {
  it("compressionMode maps names to encoder numbers", () => {
    expect(compressionMode("zlib")).toBe(0);
    expect(compressionMode("zstd")).toBe(1);
  });

  it("audioCodecMode maps names to encoder numbers", () => {
    expect(audioCodecMode("flac")).toBe(0);
    expect(audioCodecMode("opus")).toBe(1);
  });

  it("describeTranscodeSettings renders a readable summary", () => {
    expect(
      describeTranscodeSettings({
        compression: "zstd",
        zstdLevel: 19,
        gopSize: 256,
        audioCodec: "flac",
        flacLevel: 5,
        opusBitrate: 128,
      }),
    ).toBe("Zstd · level 19 · 256 frames · FLAC level 5");

    expect(
      describeTranscodeSettings({
        compression: "zlib",
        zstdLevel: 6,
        gopSize: 0,
        audioCodec: "opus",
        flacLevel: 5,
        opusBitrate: 128,
      }),
    ).toBe("Zlib · level 6 · auto frames · Opus 128 kbps");
  });
});
