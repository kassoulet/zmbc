/**
 * Transcode progress → the upload page's per-stream readouts.
 *
 * A `.zmbc` transcode is two passes whose rates have nothing to do with each
 * other: the Opus pre-pass runs WebCodecs `AudioEncoder` over the capture at
 * roughly playback speed, then the video pass recompresses every frame through
 * the wasm encoder — the pass that takes the minutes. One combined bar
 * therefore misinforms twice: it gives the fast audio pass as much of the bar
 * as the slow video pass, and it cannot say which pass is currently stalling.
 *
 * The worker reports `phaseProgress` (0–1 *within* the current pass) next to
 * the overall `progress`; this module turns that into the two labelled
 * readouts and the headline. `progress` stays the single number the main bar
 * and the ETA use, so nothing else has to learn the phase protocol.
 */

/** The passes `encode-worker.ts` reports. */
export type TranscodePhase = "scan" | "audio" | "mux" | "av1";

/** One `{ type: "progress" }` message from the encode worker. */
export interface EncodeProgressMessage {
  phase: TranscodePhase;
  /** Fraction of the whole transcode (the main bar). */
  progress: number;
  /** Fraction of the current pass (the stream readouts). Absent on messages
   *  from an older worker — falls back to `progress`. */
  phaseProgress?: number;
}

/** What the encoder was asked to produce, for the readout captions. */
export interface TranscodeStreamCodes {
  /** `none`: the capture has no audio stream at all, so no audio pass runs
   *  whatever the audio setting says. */
  audioCodec: "opus" | "flac" | "none";
  compression: "zstd" | "zlib";
  /** The AV1 + Opus rendition instead of a `.zmbc` (the browser AV1 path). */
  av1?: boolean;
  /** That rendition is encoded by the bundled WASM rav1e (no 4:4:4 in
   *  this browser's WebCodecs encoder). */
  wasmAv1?: boolean;
}

export interface StreamProgressView {
  /** 0–1 of the audio pass, or null when no separate audio pass runs (FLAC
   *  audio is encoded inside the video pass; the AV1 path muxes it). */
  audio: number | null;
  /** 0–1 of the video pass. */
  video: number;
  audioLabel: string;
  videoLabel: string;
  /** The headline above the bars. */
  text: string;
}

const clamp01 = (f: number): number => (Number.isFinite(f) ? Math.min(1, Math.max(0, f)) : 0);

const audioCodecLabel = (codes: TranscodeStreamCodes): string =>
  codes.audioCodec === "none"
    ? "Audio · none in the source"
    : codes.audioCodec === "opus"
      ? "Audio · Opus"
      : "Audio · FLAC (encoded with the video)";

const videoCodecLabel = (codes: TranscodeStreamCodes): string =>
  codes.av1
    ? `Video · AV1${codes.wasmAv1 ? " (WASM)" : ""}`
    : `Video · ZMBV → ${codes.compression}`;

/** The readouts before the first progress message arrives. */
export function initialStreamView(codes: TranscodeStreamCodes): StreamProgressView {
  return {
    audio: codes.audioCodec === "opus" ? 0 : null,
    video: 0,
    audioLabel: audioCodecLabel(codes),
    videoLabel: videoCodecLabel(codes),
    text: "Starting encoder…",
  };
}

/** The per-stream view of one worker progress message. */
export function streamProgressFor(
  msg: EncodeProgressMessage,
  codes: TranscodeStreamCodes,
): StreamProgressView {
  const phase = clamp01(msg.phaseProgress ?? msg.progress);
  const opus = codes.audioCodec === "opus";
  const audioLabel = audioCodecLabel(codes);
  const videoLabel = videoCodecLabel(codes);

  switch (msg.phase) {
    case "scan":
      // The AV1 path's pre-pass: an integer-scale scan over keyframes. No
      // audio has been touched yet, so the audio readout stays off.
      return { audio: null, video: phase, audioLabel, videoLabel, text: "Detecting integer scaling…" };
    case "audio":
      return { audio: phase, video: 0, audioLabel, videoLabel, text: "Encoding audio (Opus)…" };
    case "av1":
      return { audio: null, video: phase, audioLabel, videoLabel, text: "Encoding AV1…" };
    case "mux":
    default:
      // The video pass. With Opus the audio pass has already finished, so its
      // readout holds at 100% while the video work happens.
      return {
        audio: opus ? 1 : null,
        video: phase,
        audioLabel,
        videoLabel,
        text: opus ? "Encoding video…" : "Transcoding video + audio…",
      };
  }
}

/** `42` for a 0.42 fraction — the number shown beside each bar. */
export const progressPct = (fraction: number): number => Math.round(clamp01(fraction) * 100);

/**
 * Paint one per-stream view into the page.
 *
 * Both progress surfaces (`#/upload`'s transcode and `#/encode`) carry the same
 * readout markup, so they share this painter; `prefix` is the id stem — e.g.
 * `upload-stream` for `#upload-stream-video-pct`, `encode-stream` for
 * `#encode-stream-video-pct`. Elements are looked up per call: the pages render
 * their template before the worker starts, and a missing readout (an older
 * template) must not break the progress that still works.
 */
export function paintStreamProgress(prefix: string, view: StreamProgressView): void {
  const el = (suffix: string): HTMLElement | null =>
    document.getElementById(`${prefix}-${suffix}`);

  const container = el("progress");
  if (container) container.hidden = false;

  const audioLabel = el("audio-label");
  if (audioLabel) audioLabel.textContent = view.audioLabel;
  const videoLabel = el("video-label");
  if (videoLabel) videoLabel.textContent = view.videoLabel;

  const audioRow = el("audio-row");
  if (audioRow) audioRow.hidden = view.audio === null;
  if (view.audio !== null) {
    const audioPct = progressPct(view.audio);
    const audioFill = el("audio-fill");
    if (audioFill) audioFill.style.width = `${audioPct}%`;
    const audioPctEl = el("audio-pct");
    if (audioPctEl) audioPctEl.textContent = `${audioPct}%`;
  }

  const videoPct = progressPct(view.video);
  const videoFill = el("video-fill");
  if (videoFill) videoFill.style.width = `${videoPct}%`;
  const videoPctEl = el("video-pct");
  if (videoPctEl) videoPctEl.textContent = `${videoPct}%`;
}

/** Hide the readouts — the transcode is over, or a single-rate (upload) phase
 *  has taken the progress section over. */
export function hideStreamProgress(prefix: string): void {
  const container = document.getElementById(`${prefix}-progress`);
  if (container) container.hidden = true;
}
