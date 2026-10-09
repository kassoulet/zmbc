/**
 * Deployment configuration — default and forced transcode settings.
 *
 * Two optional JSON blobs, both with the same shape:
 *
 *   ZMBC_TRANSCODE_DEFAULTS — initial values for the transcode settings UI.
 *   ZMBC_TRANSCODE_FORCED   — fixed values. When ANY forced setting is
 *                             present, the transcode settings UI is hidden
 *                             and the forced values are always used.
 *
 * Blob shape (every field optional):
 *   {
 *     "compression": "zlib" | "zstd",
 *     "zstdLevel": 1..22,
 *     "gopSize": 0..4096,      // 0 = auto
 *     "audioCodec": "flac" | "opus",
 *     "flacLevel": 0..8,      // lossless compression effort
 *     "opusBitrate": 32..256  // kbps
 *   }
 *
 * The two groups resolve per-field in this order:
 *   forced > configured defaults > built-in code defaults.
 *
 * ## How configuration reaches the browser
 *
 * Identical to `media-base.ts`:
 *
 *   1. **Runtime** — `window.ZMBC_TRANSCODE_DEFAULTS` /
 *      `window.ZMBC_TRANSCODE_FORCED`, set by a `<script>` block or a
 *      `config.js` injected at serve time. Wins when present, so one build
 *      artifact can be promoted across environments.
 *   2. **Build time** — the matching `ZMBC_TRANSCODE_DEFAULTS` /
 *      `ZMBC_TRANSCODE_FORCED` env var, baked in by Vite's `define`
 *      (see `vite.config.ts`).
 *
 * These must be read through the accessors below. Reading
 * `window.ZMBC_TRANSCODE_FORCED` directly does *not* work: Vite's `define`
 * text-substitutes that exact expression with the build-time literal, so the
 * runtime value is never consulted and mechanism 1 silently does nothing.
 */

/** Full transcode settings as consumed by the encoder UI. */
export interface TranscodeSettings {
  compression: "zlib" | "zstd";
  zstdLevel: number; // 1–22
  gopSize: number;   // 0 = auto
  /** Audio codec for the .zmbc: `flac` (lossless, wasm-encoded, default)
   *  or `opus` (smaller; pre-encoded by the browser's AudioEncoder and
   *  muxed as raw per-GOP Opus packets). */
  audioCodec: "flac" | "opus";
  /** FLAC compression effort. FLAC remains lossless at every level. */
  flacLevel: number; // 0–8
  /** Opus target bitrate in kbps. */
  opusBitrate: number; // 32–256
}

declare global {
  interface Window {
    ZMBC_TRANSCODE_DEFAULTS?: Partial<TranscodeSettings> | string;
    ZMBC_TRANSCODE_FORCED?: Partial<TranscodeSettings> | string;
  }
}

// Build-time values injected by Vite's `define`. Declared, never imported —
// they are replaced with string literals during the build. The `typeof`
// guards keep the module usable in plain test environments where the
// substitution has not run.
declare const __ZMBC_TRANSCODE_DEFAULTS__: string;
declare const __ZMBC_TRANSCODE_FORCED__: string;

/**
 * Parse one config source (a JSON string, or an already-parsed object) into a
 * validated partial. Unknown, wrong-typed or out-of-range fields are dropped
 * silently, so a malformed blob degrades to the built-in defaults instead of
 * crashing the encode UI.
 */
function parseConfig(raw: unknown): Partial<TranscodeSettings> {
  if (!raw) return {};

  let value: unknown = raw;
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return {};
    try {
      value = JSON.parse(trimmed);
    } catch {
      return {};
    }
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const obj = value as Record<string, unknown>;

  const out: Partial<TranscodeSettings> = {};
  if (obj.compression === "zlib" || obj.compression === "zstd") {
    out.compression = obj.compression;
  }
  if (typeof obj.zstdLevel === "number" && Number.isFinite(obj.zstdLevel)) {
    out.zstdLevel = Math.min(22, Math.max(1, Math.round(obj.zstdLevel)));
  }
  if (typeof obj.gopSize === "number" && Number.isFinite(obj.gopSize)) {
    out.gopSize = Math.max(0, Math.round(obj.gopSize));
  }
  if (obj.audioCodec === "flac" || obj.audioCodec === "opus") {
    out.audioCodec = obj.audioCodec;
  }
  if (typeof obj.flacLevel === "number" && Number.isFinite(obj.flacLevel)) {
    out.flacLevel = Math.min(8, Math.max(0, Math.round(obj.flacLevel)));
  }
  if (typeof obj.opusBitrate === "number" && Number.isFinite(obj.opusBitrate)) {
    out.opusBitrate = Math.min(256, Math.max(32, Math.round(obj.opusBitrate)));
  }
  return out;
}

/**
 * Configured default transcode settings. Runtime wins per-field over the
 * build-time value; the result is the *configured* defaults, not yet merged
 * with the built-in code defaults.
 */
export function transcodeDefaults(): Partial<TranscodeSettings> {
  const build =
    typeof __ZMBC_TRANSCODE_DEFAULTS__ === "string"
      ? __ZMBC_TRANSCODE_DEFAULTS__
      : "";
  return { ...parseConfig(build), ...parseConfig(window.ZMBC_TRANSCODE_DEFAULTS) };
}

/**
 * Configured forced transcode settings. Empty (no configured fields) when
 * nothing is forced.
 */
export function transcodeForced(): Partial<TranscodeSettings> {
  const build =
    typeof __ZMBC_TRANSCODE_FORCED__ === "string"
      ? __ZMBC_TRANSCODE_FORCED__
      : "";
  return { ...parseConfig(build), ...parseConfig(window.ZMBC_TRANSCODE_FORCED) };
}

/** True when ANY forced transcode setting is configured — hide the settings UI. */
export function hasForcedTranscodeSettings(): boolean {
  return Object.keys(transcodeForced()).length > 0;
}

/**
 * Resolve the effective transcode settings for one page: forced fields win
 * over configured defaults, which win over the given built-in code defaults.
 */
export function resolveTranscodeSettings(
  codeDefaults: TranscodeSettings,
): TranscodeSettings {
  const defaults = transcodeDefaults();
  const forced = transcodeForced();
  return {
    compression: forced.compression ?? defaults.compression ?? codeDefaults.compression,
    zstdLevel: forced.zstdLevel ?? defaults.zstdLevel ?? codeDefaults.zstdLevel,
    gopSize: forced.gopSize ?? defaults.gopSize ?? codeDefaults.gopSize,
    audioCodec: forced.audioCodec ?? defaults.audioCodec ?? codeDefaults.audioCodec,
    flacLevel: forced.flacLevel ?? defaults.flacLevel ?? codeDefaults.flacLevel,
    opusBitrate: forced.opusBitrate ?? defaults.opusBitrate ?? codeDefaults.opusBitrate,
  };
}

/** Map the string compression name to the encoder's numeric mode (0=zlib, 1=zstd). */
export function compressionMode(compression: "zlib" | "zstd"): number {
  return compression === "zstd" ? 1 : 0;
}

/** Map the string audio codec to the wasm encoder's numeric mode (0=FLAC, 1=Opus). */
export function audioCodecMode(audioCodec: "flac" | "opus"): number {
  return audioCodec === "opus" ? 1 : 0;
}

/** Human-readable summary for the "settings locked by the operator" note. */
export function describeTranscodeSettings(settings: TranscodeSettings): string {
  const codec = settings.compression === "zstd" ? "Zstd" : "Zlib";
  const gop = settings.gopSize === 0 ? "auto" : String(settings.gopSize);
  const audio = settings.audioCodec === "opus"
    ? `Opus ${settings.opusBitrate} kbps`
    : `FLAC level ${settings.flacLevel}`;
  return `${codec} · level ${settings.zstdLevel} · ${gop} frames · ${audio}`;
}
