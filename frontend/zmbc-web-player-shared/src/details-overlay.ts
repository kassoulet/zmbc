/**
 * Shared HTML builder for the unified details overlay.
 *
 * Both the watch player and the simple player show the same F1-togglable
 * details overlay with sections: Video, Stream, GOP, Performance, Cache.
 * This function eliminates the ~150-line duplication between the two
 * players by accepting all required data as a plain object.
 */

import type { AudioTimelineDiagnostics } from "./audio";
import type { GopTraceStats } from "./gop-trace";
import { GOP_STALL_WARN_MS } from "./gop-trace";
import type { HeaderInfo } from "./decoder";
import { pixelFormatLabel, audioLabel, compressionLabel, aspectRatioLabel } from "./format-helpers";
import { escapeHtml } from "./dom";

/** Rows attributing audio gaps, appended to the Cache section.
 *
 * Only rendered when there is something to say — a healthy timeline adds no
 * rows, so the overlay stays as short as it is today during normal playback.
 * Each row maps to one cause in OPUS.md:
 *  - **A/V rate** — buffers are being resampled (context rate ≠ PCM rate).
 *  - **Late** / **Epoch drift** — GOPs arriving after their slot; the audio
 *    clock has been slid forward and the video must follow it.
 *  - **Residual** — decoded GOP lengths do not tile the media timeline.
 *  - **Dropped** — GOPs refused as duplicates or as wholly past.
 */
/** One label/value line. Shared so every section emits identical markup. */
function row(label: string, value: string): string {
  return (
    `      <div class="details-row">\n` +
    `        <span class="details-label">${label}</span>\n` +
    `        <span class="details-value">${value}</span>\n` +
    `      </div>\n`
  );
}

export function audioTimelineRows(
  d: AudioTimelineDiagnostics | undefined,
  audioOnly?: number,
): string {
  if (!d) return "";
  const rows: string[] = [];
  const warn = (s: string) => `<span style="color:#ddaa44">${s}</span>`;

  if (d.rateMismatch && d.ctxSampleRate !== null && d.bufferSampleRate !== null) {
    rows.push(row("A/V rate", warn(`${d.bufferSampleRate} → ${d.ctxSampleRate} Hz`)));
  }
  if (d.lastLateBy > 0) {
    rows.push(row("Audio late", warn(`${(d.lastLateBy * 1000).toFixed(0)} ms`)));
  }
  if (d.epochShiftTotal > 0) {
    rows.push(row("Epoch drift", warn(`${(d.epochShiftTotal * 1000).toFixed(0)} ms`)));
  }
  if (d.worstBoundaryResidual > 0) {
    rows.push(row("Residual", warn(`${(d.worstBoundaryResidual * 1000).toFixed(1)} ms`)));
  }
  if (audioOnly !== undefined && audioOnly > 0) {
    // Not a warning: this is the F6 fix doing its job above the pixel ceiling.
    rows.push(row("Audio prefetch", `${audioOnly} solo`));
  }
  const drops = d.duplicateDrops + d.pastDrops + d.anchorPastEndDrops;
  if (drops > 0) {
    rows.push(
      row(
        "GOPs dropped",
        `${d.duplicateDrops} dup / ${warn(String(d.pastDrops))} past / ${d.anchorPastEndDrops} anchor`,
      ),
    );
  }
  return rows.join("");
}

/** The overlay's tab panels. */
export type DetailsOverlayTab =
  | "video"
  | "stream"
  | "gop"
  | "performance"
  | "cache"
  | "plot";

/** All the data needed to render the details overlay HTML. */
export interface DetailsOverlayData {
  header: HeaderInfo;
  /** All target platforms the production runs on (e.g. ["MS-DOS", "Amiga"]),
   *  rendered as chips in their own section above the technical ones.
   *  Optional — only the watch page populates it from the .meta.json
   *  sidecar / catalog. */
  platforms?: string[];
  dimW: number;
  dimH: number;
  frameCount: number;
  streaming: boolean;
  decoderLabel: string;
  vpW: number;
  vpH: number;
  totalGopBlocks: number;
  currentGopBlock: number;
  currentGopStartFrame: number;
  currentGopFrameCount: number;
  /** Which tab panel is active. Defaults to "video" when omitted.
   *
   *  The overlay's innerHTML is rebuilt on every rendered frame, and scripts
   *  inserted via innerHTML never execute — the original inline <script> tab
   *  switcher was dead code, so tab state must be owned by the controller
   *  (which survives rebuilds) and passed back in here. */
  activeTab?: DetailsOverlayTab;
  decodeTimes: number[];
  frameQueueLen: number;
  cacheHit: boolean;
  hasCachedAudio: boolean;
  cachedAudioDuration: number;
  audioContextState: AudioContextState | null;
  audioSourceActive: boolean;
  /** Timeline health from `AudioPlayer.timelineDiagnostics`. Omitted by
   *  callers that have no AudioPlayer (thumbnail/browse views). Used to
   *  attribute audio gaps — see OPUS.md for the decision tree. */
  audioTimeline?: AudioTimelineDiagnostics;
  /** Number of GOP blocks cached in raw-byte buffer. */
  gopCacheSize: number;
  /** Total bytes of compressed GOP data in buffer. */
  gopCacheBytes: number;
  /** Number of in-flight prefetch requests. */
  prefetchQueueLen: number;
  /** Active streaming fetch policy (GOP depth / request floor / cap).
   *  Optional so non-player callers can omit it. */
  fetchPolicy?: { minUndecodedGops: number; minBatchFetchSize: number; maxBatchFetchBytes: number };
  /** Resident decoded RGBA in the bounded sliding window, in bytes. This is
   *  the dominant memory term during playback — ROADMAP . */
  decodedQueueBytes: number;
  /** Frame batches pulled from the worker since load — the sliding
   *  window's real-activity counter, replacing the retired whole-GOP
   *  decode-ahead's launched/skipped counts. */
  batchesPulled: number;
  /** Audio-only pre-decodes that landed because the pixel ceiling had disabled
   *  the full pre-decode (OPUS.md F6). Optional so non-player callers can omit it. */
  audioOnlyPreDecodes?: number;
  /** Total GOP blocks decoded (sync + background) since load. */
  totalDecodedBlocks: number;
  /** Estimated network bandwidth (KB/s) from recent fetches. */
  bandwidthEstimate: number;
  /** Frame currently on screen, for the position readout. Optional so
   *  non-player callers can omit it. */
  currentFrame?: number;
  /** Which decoder handles Opus. WebCodecs is the only path (the pure-Rust
   *  wasm decoder was removed — it ran below real-time, PERF.md §6);
   *  `unavailable` means this browser lacks `AudioDecoder`, so Opus is
   *  silent. */
  audioBackend?: "webcodecs" | "unavailable";
  /** Boundary health from `gopTraceStats()`. */
  gopStats?: GopTraceStats;
  /** Total compressed size of the file, when known. */
  fileBytes?: number;
}

/** `h:mm:ss` / `m:ss` — seconds alone are unreadable past a minute. */
function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "—";
  const s = Math.floor(seconds % 60);
  const m = Math.floor(seconds / 60) % 60;
  const h = Math.floor(seconds / 3600);
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return `${h > 0 ? `${h}:` : ""}${mm}:${String(s).padStart(2, "0")}`;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}



/**
 * Build the full innerHTML for the details-overlay element.
 * Pure function — no DOM access, no side effects.
 */
export function buildDetailsOverlayHTML(data: DetailsOverlayData): string {
  const h = data.header;

  // ── Live performance stats ──────────────────────────────────────
  const decodeLast = data.decodeTimes.length > 0
    ? data.decodeTimes[data.decodeTimes.length - 1]
    : 0;
  let fpsEstimate = "-";
  if (data.decodeTimes.length >= 2) {
    const sum = data.decodeTimes.reduce((a, b) => a + b, 0);
    const avg = sum / data.decodeTimes.length;
    fpsEstimate = avg > 0 ? `${(1000 / avg).toFixed(1)}` : "-";
  }

  // ── Audio cache ──────────────────────────────────────────────
  const bufDur = data.cachedAudioDuration > 0
    ? `${data.cachedAudioDuration.toFixed(1)} s`
    : "—";
  const ctxState = data.audioContextState ?? "—";
  const srcState = data.audioSourceActive
    ? '<span style="color:#44aa66">active</span>'
    : "idle";

  const ok = (t: string) => `<span style="color:#44aa66">${t}</span>`;
  const warn = (t: string) => `<span style="color:#ddaa44">${t}</span>`;
  const bad = (t: string) => `<span style="color:#dd6644">${t}</span>`;

  const fps = h.framerate_num / h.framerate_den;
  const durationSec = fps > 0 ? data.frameCount / fps : 0;
  const posSec = fps > 0 && data.currentFrame !== undefined ? data.currentFrame / fps : null;

  // WebCodecs is the only Opus path; its absence means silent audio, which
  // must be visible rather than a mystery.
  const audioBackendRow =
    h.audio_codec === 2 && data.audioBackend
      ? row(
          "Audio decode",
          data.audioBackend === "webcodecs"
            ? ok("WebCodecs (native)")
            : bad("unavailable — no AudioDecoder"),
        )
      : "";

  // Overall bitrate, which is what tells you whether a file is oversized for
  // its content far quicker than a byte count does.
  const bitrateRow =
    data.fileBytes && durationSec > 0
      ? row("Bitrate", `${((data.fileBytes * 8) / durationSec / 1000).toFixed(0)} kbps`)
      : "";
  const sizeRow = data.fileBytes ? row("File size", formatBytes(data.fileBytes)) : "";

  const g = data.gopStats;
  const boundarySection =
    g && g.boundaries > 0
      ? `
    <div class="details-section">
      <div class="details-section-title">GOP boundaries</div>
${row("Crossed", `${g.boundaries}`)}${row(
          "Cost",
          `mean ${g.meanMs.toFixed(1)} ms · p95 ${g.p95Ms.toFixed(1)} ms · max ${g.maxMs.toFixed(0)} ms`,
        )}${row(
          "Stalls",
          g.stalls > 0
            ? warn(`${g.stalls} over ${GOP_STALL_WARN_MS} ms`)
            : ok("none"),
        )}${row(
          "Served by",
          `${ok(`${g.swaps} pre-decoded`)}${
            g.syncDecodes > 0 ? ` · ${warn(`${g.syncDecodes} synchronous`)}` : ""
          }`,
        )}${
          g.silentGops > 0 ? row("Silent GOPs", bad(String(g.silentGops))) : ""
        }${
          g.streamErrors > 0 ? row("Stream errors", bad(String(g.streamErrors))) : ""
        }    </div>
    `
      : "";

  /** Class suffix for the panel/tab matching the active tab. */
  const tabActive = (t: DetailsOverlayTab): string =>
    (data.activeTab ?? "video") === t ? " active" : "";

return `
    ${data.platforms && data.platforms.length > 0 ? `
    <div class="details-section">
      <div class="details-section-title">Platforms</div>
      <div class="details-platform-chips">
        ${[...new Set(data.platforms)].map((p) => `<span class="details-platform-chip">${escapeHtml(p)}</span>`).join("")}
      </div>
    </div>
    ` : ""}      <div class="details-tabs">
      <div class="details-tab-bar">
        ${(
          [
            ["video", "Video"],
            ["stream", "Stream"],
            ...(data.totalGopBlocks > 1 ? [["gop", "GOP"]] : []),
            ["performance", "Performance"],
            ["cache", "Cache"],
            ["plot", "Plot"],
          ] as [DetailsOverlayTab, string][]
        ).map(
          ([tab, label]) =>
            `<button class="details-tab${tab === (data.activeTab ?? "video") ? " active" : ""}" data-tab="${tab}">${label}</button>`,
        ).join("")}
      </div>

      <div class="details-tab-panel${tabActive("video")}" data-tab="video">
        <div class="details-row">
          <span class="details-label">Resolution</span>
          <span class="details-value">${data.dimW} × ${data.dimH}${h.width !== data.dimW || h.height !== data.dimH ? ` <span class="details-note">(max ${h.width}×${h.height})</span>` : ""}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Framerate</span>
          <span class="details-value">${h.framerate_num} / ${h.framerate_den} (${(h.framerate_num / h.framerate_den).toFixed(4)} Hz)</span>
        </div>
        <div class="details-row">
          <span class="details-label">Aspect ratio</span>
          <span class="details-value">${aspectRatioLabel(h.display_aspect_ratio)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Pixel format</span>
          <span class="details-value">${pixelFormatLabel(h.pixel_format)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Video codec</span>
          <span class="details-value">ZMBC / ${compressionLabel(h.compression)} (${pixelFormatLabel(h.pixel_format)})</span>
        </div>
        <div class="details-row">
          <span class="details-label">Compression</span>
          <span class="details-value">${compressionLabel(h.compression)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio</span>
          <span class="details-value">${h.audio_codec !== 0
            ? `${audioLabel(h.audio_codec)} · ${h.audio_channels}ch · ${h.audio_sample_rate} Hz · ${h.audio_bits_per_sample} bit`
            : "None"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frames</span>
          <span class="details-value">${data.frameCount}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Duration</span>
          <span class="details-value">${formatDuration(durationSec)}${
            posSec !== null
              ? ` <span class="details-note">at ${formatDuration(posSec)}</span>`
              : ""
          }</span>
        </div>
        ${sizeRow}${bitrateRow}
      </div>

      <div class="details-tab-panel${tabActive("stream")}" data-tab="stream">
        <div class="details-row">
          <span class="details-label">Mode</span>
          <span class="details-value">${data.streaming ? "Streaming (range-request)" : "Full-file"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoder</span>
          <span class="details-value">${data.decoderLabel}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Viewport</span>
          <span class="details-value">${data.vpW} × ${data.vpH} px</span>
        </div>
      </div>

      ${data.totalGopBlocks > 1 ? `
      <div class="details-tab-panel${tabActive("gop")}" data-tab="gop">
        <div class="details-row">
          <span class="details-label">Block</span>
          <span class="details-value">${data.currentGopBlock + 1} / ${data.totalGopBlocks}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame range</span>
          <span class="details-value">${data.currentGopStartFrame + 1}–${data.currentGopStartFrame + data.currentGopFrameCount} (${data.currentGopFrameCount} frames)</span>
        </div>
        ${boundarySection}
      </div>
      ` : ""}

      <div class="details-tab-panel${tabActive("performance")}" data-tab="performance">
        <div class="details-row">
          <span class="details-label">Decode</span>
          <span class="details-value">${decodeLast.toFixed(1)} ms</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decode rate</span>
          <span class="details-value">${fpsEstimate} fps <span class="details-note">vs ${fps.toFixed(2)} needed</span></span>
        </div>
        <div class="details-row">
          <span class="details-label">Samples</span>
          <span class="details-value">${data.decodeTimes.length}</span>
        </div>
      </div>

      <div class="details-tab-panel${tabActive("cache")}" data-tab="cache">
        <div class="details-row">
          <span class="details-label">Frame buf.</span>
          <span class="details-value">${data.frameQueueLen}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoded buf.</span>
          <span class="details-value">${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB</span>
        </div>
        <div class="details-row">
          <span class="details-label">Batches pulled</span>
          <span class="details-value">${data.batchesPulled}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Blocks decoded</span>
          <span class="details-value" id="stat-blocks-decoded">${data.totalDecodedBlocks}</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP cache</span>
          <span class="details-value">${data.gopCacheSize} blocks (${(data.gopCacheBytes / 1024).toFixed(0)} KB)</span>
        </div>
        <div class="details-row">
          <span class="details-label">Prefetch</span>
          <span class="details-value">${data.prefetchQueueLen} in-flight</span>
        </div>
        ${data.fetchPolicy ? `<div class="details-fetch-editor" id="fetch-policy-editor">
          <div class="details-row">
            <span class="details-label">Fetch policy</span>
            <span class="details-value">${data.fetchPolicy.minUndecodedGops} GOPs · ${(data.fetchPolicy.minBatchFetchSize / 1024).toFixed(0)} KB floor · ${(data.fetchPolicy.maxBatchFetchBytes / (1024 * 1024)).toFixed(0)} MB cap</span>
          </div>
          <div class="details-fetch-fields">
            <label class="details-fetch-label">GOPs<input type="number" id="fetch-policy-gops" min="1" max="16" step="1" value="${data.fetchPolicy.minUndecodedGops}"></label>
            <label class="details-fetch-label">Floor KB<input type="number" id="fetch-policy-floor" min="1" step="1" value="${Math.round(data.fetchPolicy.minBatchFetchSize / 1024)}"></label>
            <label class="details-fetch-label">Cap MB<input type="number" id="fetch-policy-cap" min="1" step="1" value="${Math.round(data.fetchPolicy.maxBatchFetchBytes / (1024 * 1024))}"></label>
          </div>
          <div class="details-fetch-actions">
            <button type="button" data-fetch-action="apply">Apply</button>
            <button type="button" data-fetch-action="reset">Reset</button>
          </div>
        </div>` : ""}
        <div class="details-row">
          <span class="details-label">Bandwidth</span>
          <span class="details-value">${data.bandwidthEstimate > 0 ? `${(data.bandwidthEstimate / 1024).toFixed(0)} KB/s` : '—'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame cache</span>
          <span class="details-value">${data.cacheHit ? '<span style="color:#44aa66">✓ hit</span>' : 'miss'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio buf.</span>
          <span class="details-value">${
            h.audio_codec === 0
              ? "—"
              : data.hasCachedAudio
                ? ok(`✓ ${audioLabel(h.audio_codec)}`)
                : "—"
          }</span>
        </div>
        <div class="details-row">
          <span class="details-label">Buf dur.</span>
          <span class="details-value">${bufDur}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio ctx</span>
          <span class="details-value">${ctxState}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio src</span>
          <span class="details-value">${srcState}</span>
        </div>
        ${audioBackendRow}${audioTimelineRows(data.audioTimeline, data.audioOnlyPreDecodes)}
      </div>        <div class="details-tab-panel${tabActive("plot")}" data-tab="plot">
        <canvas id="perf-plot-canvas" class="perf-plot-canvas" width="280" height="100"></canvas>
      </div>
    </div>
  `;
}
