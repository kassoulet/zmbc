/**
 * `DetailsOverlayController` — the F1 overlay's visibility + data plumbing.
 *
 * `details-overlay.ts` was already a shared *renderer*, but both player views
 * kept their own identical wiring around it: a visibility flag, a toggle, and a
 * ~45-line object literal reading the same three dozen decoder/audio getters.
 * `updateDetailsOverlay` was byte-identical between the views and the literal
 * was 92 % identical, so this is the presentation half of `OPUS-REVIEW.md` R1 —
 * split out separately from the audio layer, as that finding suggested.
 *
 * The four things that genuinely differed are the constructor's job now
 * ([`DetailsOverlaySource`]): the platform chips, the decoder label, and an
 * after-render hook for the watch page's performance plot. The fourth was a
 * defect rather than a difference — see `bandwidthEstimate` below.
 */
import type { AudioPlayer } from "./audio";
import type { Decoder } from "./decoder";
import { buildDetailsOverlayHTML } from "./details-overlay";
import { gopTraceStats } from "./gop-trace";

/** What the controller reads from the view that owns it. */
export interface DetailsOverlaySource {
  readonly decoder: Decoder;
  readonly audio: AudioPlayer;
  /** Rolling decode latencies for the FPS estimate. */
  readonly decodeTimes: number[];
  /** Platform chips from the `.meta.json` sidecar; only the watch page has them. */
  readonly platforms?: string[];
  /** "Web Worker" or "Main thread" — the watch page can run either. */
  readonly decoderLabel: string;
  /** Frame on screen, for the position readout. Optional: a view that does
   *  not track one simply omits the "at h:mm:ss" note. */
  readonly currentFrame?: number;
  /** Run after the HTML is written. The watch page redraws its perf plot here. */
  afterRender?(): void;
}

export class DetailsOverlayController {
  private _visible = false;

  /** @param elementId DOM id of the overlay container; `viewportId` sizes the
   *  reported viewport. Both are the same in either view today, but passing
   *  them keeps the controller free of assumptions about the page. */
  constructor(
    private readonly source: DetailsOverlaySource,
    private readonly elementId = "details-overlay",
    private readonly viewportId = "viewport",
  ) {}

  get visible(): boolean {
    return this._visible;
  }

  toggle(): void {
    this._visible = !this._visible;
    const el = document.getElementById(this.elementId);
    if (el) el.style.display = this._visible ? "block" : "none";
    if (this._visible) this.render();
  }

  /** Rebuild the overlay, if it is showing. Safe to call every frame.
   *
   *  Guarded: a broken overlay must never take playback down with it. Both views
   *  wrapped their render in this identical try/catch, so it moves here. */
  render(): void {
    try {
      this._render();
    } catch (e) {
      console.warn("Details overlay render error:", e);
    }
  }

  private _render(): void {
    if (!this._visible) return;
    const el = document.getElementById(this.elementId);
    const header = this.source.decoder.getHeader();
    if (!el || !header) return;

    const decoder = this.source.decoder;
    const audio = this.source.audio;
    const rect = document.getElementById(this.viewportId)?.getBoundingClientRect();

    el.innerHTML = buildDetailsOverlayHTML({
      header,
      platforms: this.source.platforms ?? [],
      dimW: decoder.lastGopWidth || header.width,
      dimH: decoder.lastGopHeight || header.height,
      frameCount: decoder.frameCount,
      streaming: decoder.streaming,
      decoderLabel: this.source.decoderLabel,
      vpW: rect ? Math.round(rect.width) : 0,
      vpH: rect ? Math.round(rect.height) : 0,
      totalGopBlocks: decoder.totalGopBlocks,
      currentGopBlock: decoder.currentGopBlock,
      currentGopStartFrame: decoder.currentGopStartFrame,
      currentGopFrameCount: decoder.currentGopFrameCount,
      decodeTimes: this.source.decodeTimes,
      frameQueueLen: decoder.frameQueueLength,
      nextQueueLen: decoder.nextQueueLength,
      cacheHit: decoder.lastFrameCacheHit,
      hasCachedAudio: audio.hasCachedBuffer,
      cachedAudioDuration: audio.cachedBufferDuration,
      audioContextState: audio.contextState,
      audioSourceActive: audio.hasActiveSource,
      audioTimeline: audio.timelineDiagnostics,
      audioOnlyPreDecodes: decoder.audioOnlyPreDecodes,
      gopCacheSize: decoder.gopCacheSize,
      gopCacheBytes: decoder.gopCacheBytes,
      prefetchQueueLen: decoder.prefetchQueueLength,
      decodedQueueBytes: decoder.decodedQueueBytes,
      bgDecodesLaunched: decoder.backgroundDecodesLaunched,
      bgDecodesSkipped: decoder.backgroundDecodesSkipped,
      totalDecodedBlocks: decoder.totalDecodedBlocks,
      // Read from the decoder in BOTH views now. `simple-player.ts` hardcoded
      // 0 here, so its overlay reported no bandwidth while the estimate was
      // being maintained perfectly well a getter away — a copy-paste omission,
      // not a deliberate difference.
      bandwidthEstimate: decoder.bandwidthEstimate,
      currentFrame: this.source.currentFrame,
      audioBackend: decoder.audioBackend,
      // Boundary health comes from the trace module rather than a second set
      // of counters, so the overlay and the console cannot disagree.
      gopStats: gopTraceStats(),
      fileBytes: decoder.fileBytes,
    });

    this.source.afterRender?.();
  }
}
