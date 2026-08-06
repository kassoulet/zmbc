/**
 * Shared HTML builder for the unified details overlay.
 *
 * Both the watch player and the simple player show the same F1-togglable
 * details overlay with sections: Video, Stream, GOP, Performance, Cache.
 * This function eliminates the ~150-line duplication between the two
 * players by accepting all required data as a plain object.
 */

import type { AudioTimelineDiagnostics } from "./audio";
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
export function audioTimelineRows(
  d: AudioTimelineDiagnostics | undefined,
  audioOnly?: number,
): string {
  if (!d) return "";
  const rows: string[] = [];
  const warn = (s: string) => `<span style="color:#ddaa44">${s}</span>`;
  const row = (label: string, value: string) =>
    `      <div class="details-row">\n` +
    `        <span class="details-label">${label}</span>\n` +
    `        <span class="details-value">${value}</span>\n` +
    `      </div>\n`;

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
  decodeTimes: number[];
  frameQueueLen: number;
  nextQueueLen: number;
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
  /** Resident decoded RGBA (active + decode-ahead queue), in bytes. This is
   *  the dominant memory term during playback — ROADMAP . */
  decodedQueueBytes: number;
  /** Background GOP pre-decodes launched; should track GOP boundaries. */
  bgDecodesLaunched: number;
  /** Pre-decode requests suppressed by the dedup guard / byte ceiling. */
  bgDecodesSkipped: number;
  /** Audio-only pre-decodes that landed because the pixel ceiling had disabled
   *  the full pre-decode (OPUS.md F6). Optional so non-player callers can omit it. */
  audioOnlyPreDecodes?: number;
  /** Total GOP blocks decoded (sync + background) since load. */
  totalDecodedBlocks: number;
  /** Estimated network bandwidth (KB/s) from recent fetches. */
  bandwidthEstimate: number;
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

  return `
    ${data.platforms && data.platforms.length > 0 ? `
    <div class="details-section">
      <div class="details-section-title">Platforms</div>
      <div class="details-platform-chips">
        ${[...new Set(data.platforms)].map((p) => `<span class="details-platform-chip">${escapeHtml(p)}</span>`).join("")}
      </div>
    </div>
    ` : ""}
    <div class="details-section">
      <div class="details-section-title">Video</div>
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
    </div>
    <div class="details-section">
      <div class="details-section-title">Stream</div>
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
      <div class="details-row">
        <span class="details-label">GOP Width</span>
        <span class="details-value">${data.dimW} px</span>
      </div>
      <div class="details-row">
        <span class="details-label">GOP Height</span>
        <span class="details-value">${data.dimH} px</span>
      </div>
    </div>
    ${data.totalGopBlocks > 1 ? `
    <div class="details-section">
      <div class="details-section-title">GOP</div>
      <div class="details-row">
        <span class="details-label">Block</span>
        <span class="details-value">${data.currentGopBlock + 1} / ${data.totalGopBlocks}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Frame range</span>
        <span class="details-value">${data.currentGopStartFrame + 1}–${data.currentGopStartFrame + data.currentGopFrameCount} (${data.currentGopFrameCount} frames)</span>
      </div>
    </div>
    ` : ""}
    <div class="details-section">
      <div class="details-section-title">Performance</div>
      <div class="details-row">
        <span class="details-label">Decode</span>
        <span class="details-value">${decodeLast.toFixed(1)} ms</span>
      </div>
      <div class="details-row">
        <span class="details-label">FPS (rolling)</span>
        <span class="details-value">${fpsEstimate}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Samples</span>
        <span class="details-value">${data.decodeTimes.length}</span>
      </div>
    </div>
    <div class="details-section">
      <div class="details-section-title">Cache</div>
      <div class="details-row">
        <span class="details-label">Frame buf.</span>
        <span class="details-value">${data.frameQueueLen}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Pre-decode</span>
        <span class="details-value">${data.nextQueueLen}${data.nextQueueLen > 0 ? ' <span class="details-note">ready</span>' : ''}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Decoded buf.</span>
        <span class="details-value">${(data.decodedQueueBytes / (1024 * 1024)).toFixed(1)} MB</span>
      </div>
      <div class="details-row">
        <span class="details-label">Pre-decode jobs</span>
        <span class="details-value">${data.bgDecodesLaunched} run <span class="details-note">${data.bgDecodesSkipped} deduped</span></span>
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
      <div class="details-row">
        <span class="details-label">Bandwidth</span>
        <span class="details-value">${data.bandwidthEstimate > 0 ? `${(data.bandwidthEstimate / 1024).toFixed(0)} KB/s` : '—'}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Frame cache</span>
        <span class="details-value">${data.cacheHit ? '<span style="color:#44aa66">✓ hit</span>' : 'miss'}</span>
      </div>
      <div class="details-row">
        <span class="details-label">Audio FLAC</span>
        <span class="details-value">${data.hasCachedAudio ? '<span style="color:#44aa66">✓</span>' : '—'}</span>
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
${audioTimelineRows(data.audioTimeline, data.audioOnlyPreDecodes)}    </div>
    <div class="details-section">
      <div class="details-section-title">Performance Plot</div>
      <canvas id="perf-plot-canvas" class="perf-plot-canvas" width="280" height="100"></canvas>
    </div>
  `;
}
