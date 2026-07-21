/**
 * YouTube-style "Stats for nerds" overlay for the web player.
 *
 * Tracks frame decode timing, FPS, and playback stats, rendering a
 * semi-transparent overlay anchored bottom-right of the viewport.
 * Toggled via `Ctrl+D` keyboard shortcut.
 */

/** How many decode-time samples to keep for the rolling window. */
const TIMING_WINDOW = 120;

export interface PlayerStatsOptions {
  /** Container element to append the overlay into. */
  parent: HTMLElement;
}

export class PlayerStats {
  private container: HTMLElement;
  private overlay: HTMLElement;
  private visible = false;

  /** Rolling window of frame decode times (ms). */
  private decodeTimes: number[] = [];

  // DOM elements for live stats
  private elFrame: HTMLElement;
  private elRes: HTMLElement;
  private elDecode: HTMLElement;
  private elFps: HTMLElement;

  constructor(opts: PlayerStatsOptions) {
    this.container = opts.parent;

    // Create overlay
    this.overlay = document.createElement("div");
    this.overlay.className = "stats-for-nerds";
    this.overlay.innerHTML = `
      <div class="stats-row"><span class="stats-label">Frame</span><span class="stats-value" id="stats-frame">-</span></div>
      <div class="stats-row"><span class="stats-label">Resolution</span><span class="stats-value" id="stats-res">-</span></div>
      <div class="stats-row"><span class="stats-label">Decode</span><span class="stats-value" id="stats-decode">-</span></div>
      <div class="stats-row"><span class="stats-label">FPS</span><span class="stats-value" id="stats-fps">-</span></div>
    `;
    this.overlay.style.display = "none";
    this.container.appendChild(this.overlay);

    this.elFrame = this.overlay.querySelector("#stats-frame")!;
    this.elRes = this.overlay.querySelector("#stats-res")!;
    this.elDecode = this.overlay.querySelector("#stats-decode")!;
    this.elFps = this.overlay.querySelector("#stats-fps")!;

    // Bind keyboard shortcut
    this.onKeyDown = this.onKeyDown.bind(this);
    document.addEventListener("keydown", this.onKeyDown);
  }

  /** Tear down the overlay – remove DOM nodes and event listeners. */
  destroy(): void {
    document.removeEventListener("keydown", this.onKeyDown);
    this.overlay.remove();
  }

  /** Report a frame decode event. Call this after each frame render. */
  recordDecode(decodeMs: number, frameIndex: number, totalFrames: number,
               width: number, height: number): void {
    // Push decode time to rolling window
    this.decodeTimes.push(decodeMs);
    if (this.decodeTimes.length > TIMING_WINDOW) {
      this.decodeTimes.shift();
    }
    this.updateDisplay(frameIndex, totalFrames, width, height);
  }

  /** Toggle overlay visibility. */
  toggle(): void {
    this.visible = !this.visible;
    this.overlay.style.display = this.visible ? "block" : "none";
  }

  /** Show the overlay. */
  show(): void {
    this.visible = true;
    this.overlay.style.display = "block";
  }

  /** Hide the overlay. */
  hide(): void {
    this.visible = false;
    this.overlay.style.display = "none";
  }

  /** Get current visibility state. */
  get isVisible(): boolean {
    return this.visible;
  }

  // ── private ──

  private onKeyDown(e: KeyboardEvent): void {
    if (e.ctrlKey && e.key === "d") {
      e.preventDefault();
      this.toggle();
    }
  }

  private updateDisplay(frameIndex: number, totalFrames: number,
                        width: number, height: number): void {
    this.elFrame.textContent = `${frameIndex + 1} / ${totalFrames}`;
    this.elRes.textContent = `${width}×${height}`;

    const lastMs = this.decodeTimes[this.decodeTimes.length - 1] ?? 0;
    this.elDecode.textContent = `${lastMs.toFixed(1)} ms`;

    // Rolling FPS: average of the last N decode times
    if (this.decodeTimes.length >= 2) {
      const sum = this.decodeTimes.reduce((a, b) => a + b, 0);
      const avg = sum / this.decodeTimes.length;
      this.elFps.textContent = avg > 0 ? `${(1000 / avg).toFixed(1)}` : "-";
    } else {
      this.elFps.textContent = "-";
    }
  }
}
