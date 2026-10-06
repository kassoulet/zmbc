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
import { DetailsOverlayRenderer, type DetailsOverlayTab } from "./details-overlay";
import { gopTraceStats } from "./gop-trace";
import { paceTraceStats } from "./pace-trace";
import { DEFAULT_FETCH_POLICY } from "./fetch-policy";
import type { DecoderFetchPolicy } from "./fetch-policy";
import { saveFetchPolicy } from "./user-preferences";

/** What the controller reads from the view that owns it. */
export interface DetailsOverlaySource {
  readonly decoder: Decoder;
  readonly audio: AudioPlayer;
  /** Rolling decode latencies for the FPS estimate. */
  readonly decodeTimes: number[];
  /** Rolling renderer cost (texture upload + draw), in ms. Optional: a view
   *  that does not instrument its `Renderer` shows "—" for the Render row. */
  readonly renderTimes?: number[];
  /** Rolling presentation latency (upload start → compositor tick), in ms.
   *  Optional for the same reason as
   *  [`DetailsOverlaySource.renderTimes`]. */
  readonly presentTimes?: number[];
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
  /** Which tab panel is showing. The overlay's innerHTML is rebuilt every
   *  rendered frame and scripts inserted via innerHTML never execute, so the
   *  tab state cannot live in the DOM — the controller owns it and passes it
   *  into each rebuild. */
  private _activeTab: DetailsOverlayTab = "video";
  /** True once the delegated Apply/Reset listener is attached to the overlay
   *  container. The overlay's innerHTML is rebuilt every rendered frame, so
   *  direct button listeners would be dropped on the next rebuild; one
   *  delegated listener on the container survives them. */
  private _wired = false;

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
      // Cheapest guard first: a closed overlay must cost nothing per frame.
      // Everything below reads decoder/audio state and measures the viewport,
      // which on a low-end device is real work to throw away.
      if (!this._visible) return;
      const el = document.getElementById(this.elementId);
      const header = this.source.decoder.getHeader();
      if (!el || !header) return;
      // While a fetch-policy input has focus, leave the DOM alone — patching
      // values under the caret clobbers the keystroke being typed.
      if (this._editorInputFocused()) return;

      const decoder = this.source.decoder;
      const audio = this.source.audio;

      // The GOP panel only exists for multi-block files; a file change can
      // shrink the count under the currently-selected tab.
      if (this._activeTab === "gop" && decoder.totalGopBlocks <= 1) {
        this._activeTab = "video";
      }

      const rect = document.getElementById(this.viewportId)?.getBoundingClientRect();

      this._renderer.render(el, {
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
        activeTab: this._activeTab,
        decodeTimes: this.source.decodeTimes,
        renderTimes: this.source.renderTimes,
        presentTimes: this.source.presentTimes,
        frameQueueLen: decoder.frameQueueLength,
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
        fetchPolicy: decoder.fetchPolicy,
        decodedQueueBytes: decoder.decodedQueueBytes,
        batchesPulled: decoder.batchesPulled,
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
        paceStats: paceTraceStats(),
        fileBytes: decoder.fileBytes,
        missedFrames: decoder.missedFrames,
        // Memory / GC info
        jsHeapUsed: (performance as any).memory?.usedJSHeapSize,
        jsHeapTotal: (performance as any).memory?.totalJSHeapSize,
        jsHeapLimit: (performance as any).memory?.jsHeapSizeLimit,
        wasmMemoryPages: decoder.wasmMemoryPages,
        wasmMemoryMaxPages: decoder.wasmMemoryMaxPages,
        gopVideoUncompressed: decoder.gopVideoUncompressed,
      });

      this._renderer.setActiveTab(this._activeTab);
      this._wire(el);
      this.source.afterRender?.();
    } catch (e) {
      console.warn("Details overlay render error:", e);
    }
  }

  /** The overlay's innerHTML is rebuilt on every rendered frame. Editing a
   *  fetch-policy input must not be clobbered mid-keystroke: while an editor
   *  INPUT has focus, skip the rebuild (stats freeze for the moment — Apply
   *  re-renders with the normalized values). Buttons are excluded so clicking
   *  Apply/Reset still triggers the refresh. */
  private _editorInputFocused(): boolean {
    const a = document.activeElement;
    if (!a || a.tagName !== "INPUT") return false;
    return a.closest("#fetch-policy-editor") !== null;
  }

  private _renderer = new DetailsOverlayRenderer();

  /** Attach the one delegated listener for the tab bar and the fetch-policy
   *  editor's Apply/Reset buttons, if not already attached. Delegation is
   *  required: the overlay's innerHTML is rebuilt every rendered frame, so
   *  direct listeners would be dropped on the next rebuild. */
  private _wire(el: HTMLElement): void {
    if (this._wired) return;
    this._wired = true;
    el.addEventListener("click", (e) => {
      const tabTarget = (e.target as HTMLElement).closest<HTMLElement>(".details-tab");
      if (tabTarget) {
        const tab = tabTarget.dataset.tab as DetailsOverlayTab | undefined;
        if (tab) {
          this._activeTab = tab;
          this._renderer.setActiveTab(tab);
        }
        return;
      }
      const target = (e.target as HTMLElement).closest("[data-fetch-action]");
      if (!target) return;
      const action = target.getAttribute("data-fetch-action");
      if (action === "apply") {
        this._applyFetchPolicy();
      } else if (action === "reset") {
        this._resetFetchPolicy();
      }
    });
  }

  /** Read the editor inputs, persist + apply the policy, re-render to show
   *  the normalized values (e.g. a cap raised to the floor). Empty fields
   *  are OMITTED so `normalizeFetchPolicy` falls back to that field's
   *  default — the same treatment as garbage input (NaN → default) — rather
   *  than `Number("") === 0` silently clamping to the minimum. */
  private _applyFetchPolicy(): void {
    const el = document.getElementById(this.elementId);
    if (!el) return;
    const gops = (el.querySelector("#fetch-policy-gops") as HTMLInputElement | null)?.value;
    const floorKb = (el.querySelector("#fetch-policy-floor") as HTMLInputElement | null)?.value;
    const capMb = (el.querySelector("#fetch-policy-cap") as HTMLInputElement | null)?.value;
    const policy: DecoderFetchPolicy = {};
    if (gops !== undefined && gops !== "") policy.minUndecodedGops = Number(gops);
    if (floorKb !== undefined && floorKb !== "") policy.minBatchFetchSize = Number(floorKb) * 1024;
    if (capMb !== undefined && capMb !== "") policy.maxBatchFetchBytes = Number(capMb) * 1024 * 1024;
    this._applyPolicy(policy);
  }

  /** Restore the defaults: persist + apply + re-render. */
  private _resetFetchPolicy(): void {
    this._applyPolicy(DEFAULT_FETCH_POLICY);
  }

  /** Shared persist + apply + re-render step for both editor actions. */
  private _applyPolicy(policy: DecoderFetchPolicy): void {
    saveFetchPolicy(policy);
    this.source.decoder.setFetchPolicy(policy);
    // Force a full rebuild rather than the per-frame incremental update: the
    // editor's INPUT `value=` attributes are part of the static structure the
    // fast path never touches, so a plain render() would leave the boxes
    // showing what the user typed instead of the clamped values the decoder
    // actually adopted.
    this._renderer.invalidate();
    this.render();
  }
}
