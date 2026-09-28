/**
 * Stress-test view — plays every video from the manifest simultaneously
 * in a grid, with live per-video and aggregate performance stats.
 *
 * Each video decodes on the main thread (no workers) to stress both the
 * WASM decoder and the rendering pipeline. All videos share a single
 * requestAnimationFrame loop.
 */

import { loadManifest } from "./manifest";
import { Decoder, DecodedFrameAt, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { navigate } from "./router";

// ── Constants ───────────────────────────────────────────────────────────────

/** Target canvas size for each thumbnail in the grid. */
const CANVAS_W = 180;
const CANVAS_H = 140;

/** How often (ms) to update aggregate stats display. */
const STATS_INTERVAL_MS = 500;

// ── Per-video player ────────────────────────────────────────────────────────

interface StressPlayer {
  entry: { url: string; title: string };
  decoder: Decoder;
  header: HeaderInfo;
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D;
  statsEl: HTMLElement;
  resEl: HTMLElement;

  // Playback state
  currentFrame: number;
  frameIntervalMs: number;  // 1000 * den / num
  nextFrameTime: number;
  playing: boolean;
  finished: boolean;
  /** In-flight decode guard — prevents concurrent Decoder state mutations. */
  _decoding: boolean;

  // Per-frame performance tracking
  framesDecoded: number;
  totalDecodeMs: number;
  lastDecodeMs: number;
}

// ── Aggregate state ─────────────────────────────────────────────────────────

interface StressState {
  players: StressPlayer[];
  animId: number;
  playing: boolean;
  startTime: number;
  statsTimer: ReturnType<typeof setInterval> | null;
  /** Whether all videos have reached their last frame. */
  allFinished: boolean;
}

// ── Main render function ────────────────────────────────────────────────────

export async function renderStress(container: HTMLElement): Promise<void> {
  container.innerHTML = `
    <div class="stress">
      <header class="stress-header">
        <button id="stress-back" class="back-btn" aria-label="Back">←</button>
        <span class="logo-3d">lowres</span>
        <span id="stress-title" class="stress-title">Stress Test — All Videos Simultaneously</span>
        <span class="watch-header-spacer" aria-hidden="true"></span>
        <div id="settings-slot"></div>
      </header>
      <div class="stress-controls">
        <button id="stress-play-all" class="control-btn stress-btn" disabled>▶ Play All</button>
        <button id="stress-pause-all" class="control-btn stress-btn" disabled>⏸ Pause All</button>
        <button id="stress-reload" class="control-btn stress-btn">↻ Reload</button>
        <span id="stress-load-status" class="stress-status">Loading manifest…</span>
      </div>
      <div id="stress-aggregate" class="stress-aggregate"></div>
      <div id="stress-grid" class="stress-grid"></div>
    </div>
  `;

  document.getElementById("stress-back")!.addEventListener("click", () => navigate("/"));
  document.getElementById("stress-reload")!.addEventListener("click", () => {
    window.location.hash = "/stress";
    window.location.reload();
  });

  const state: StressState = {
    players: [],
    animId: 0,
    playing: false,
    startTime: 0,
    statsTimer: null,
    allFinished: false,
  };

  // Register cleanup so main.ts can stop playback and free the WASM decoders
  // on route change (wasm-bindgen objects aren't GC'd by JS).
  (container as any).__stressCleanup = () => {
    cancelAnimationFrame(state.animId);
    if (state.statsTimer) {
      clearInterval(state.statsTimer);
      state.statsTimer = null;
    }
    for (const p of state.players) {
      p.decoder.free();
    }
    state.players = [];
  };

  try {
    const manifest = await loadManifest();
    let entries = manifest.entries.filter((e) => e.url && e.title);
    if (entries.length === 0) {
      setStressStatus("No videos found in manifest");
      return;
    }
    // Cap at 12 to avoid total browser meltdown.
    if (entries.length > 12) {
      entries = entries.slice(0, 12);
    }

    const grid = document.getElementById("stress-grid")!;

    // Build the grid cards first so the user sees something.
    for (const entry of entries) {
      const card = document.createElement("div");
      card.className = "stress-card";
      card.innerHTML = `
        <div class="stress-card-header">
          <span class="stress-card-title">${escapeHtml(entry.title)}</span>
          <span class="stress-card-res" id="res-${cssId(entry.url)}"></span>
        </div>
        <canvas class="stress-canvas" width="${CANVAS_W}" height="${CANVAS_H}"></canvas>
        <div class="stress-card-stats" id="stats-${cssId(entry.url)}">Loading…</div>
      `;
      grid.appendChild(card);
    }

    setStressStatus(`Initialising WASM decoder… (${entries.length} videos)`);

    // Create a decoder for each video and load it.
    // Each `decoder.load()` calls `initWasm()` internally.
    const loadPromises = entries.map(async (entry, i) => {
      const cards = grid.querySelectorAll(".stress-card");
      const cardNode = cards[i] as HTMLElement;
      const canvas = cardNode.querySelector(".stress-canvas") as HTMLCanvasElement;
      const statsEl = document.getElementById(`stats-${cssId(entry.url)}`)!;
      const resEl = document.getElementById(`res-${cssId(entry.url)}`)!;

      statsEl.textContent = "Fetching…";

      const decoder = new Decoder();
      let header;
      try {
        await decoder.initWasm();
        header = await decoder.loadStreaming(entry.url);
      } catch (e: any) {
        decoder.free();
        statsEl.textContent = `❌ ${e.message}`;
        return null;
      }

      const frameIntervalMs =
        (1000 * header.framerate_den) / header.framerate_num;

      resEl.textContent = `${header.width}×${header.height}`;

      const ctx = canvas.getContext("2d")!;

      // Draw first frame immediately.
      statsEl.textContent = "Decoding…";
      let frame: DecodedFrameAt;
      try {
        frame = await decoder.decodeFrameAt(0);
      } catch (e: any) {
        decoder.free();
        statsEl.textContent = `❌ ${e.message}`;
        return null;
      }

      renderFrameToCanvas(ctx, frame, CANVAS_W, CANVAS_H);
      statsEl.textContent = "Ready";

      const player: StressPlayer = {
        entry,
        decoder,
        header,
        canvas,
        ctx,
        statsEl,
        resEl,
        currentFrame: 0,
        frameIntervalMs,
        nextFrameTime: 0,
        playing: false,
        finished: false,
        _decoding: false,
        framesDecoded: 0,
        totalDecodeMs: 0,
        lastDecodeMs: 0,
      };

      return player;
    });

    const players = (await Promise.all(loadPromises)).filter(Boolean) as StressPlayer[];
    state.players = players;

    if (players.length === 0) {
      setStressStatus("No videos could be loaded");
      return;
    }

    // Enable play button.
    const playBtn = document.getElementById("stress-play-all") as HTMLButtonElement;
    const pauseBtn = document.getElementById("stress-pause-all") as HTMLButtonElement;
    playBtn.disabled = false;

    playBtn.addEventListener("click", () => startAll(state));
    pauseBtn.addEventListener("click", () => pauseAll(state));

    setStressStatus(`${players.length}/${entries.length} videos loaded. Click Play All.`);
    updateAggregateStats(state);
  } catch (e: any) {
    setStressStatus(`Error: ${e.message}`);
  }
}

// ── Playback control ────────────────────────────────────────────────────────

function startAll(state: StressState): void {
  if (state.playing || state.players.length === 0) return;
  state.playing = true;
  state.allFinished = false;
  state.startTime = performance.now();

  const now = performance.now();
  for (const p of state.players) {
    p.playing = true;
    p.finished = false;
    p.nextFrameTime = now + p.frameIntervalMs;
  }

  (document.getElementById("stress-play-all") as HTMLButtonElement).disabled = true;
  (document.getElementById("stress-pause-all") as HTMLButtonElement).disabled = false;

  // Start aggregate stats refresh timer.
  state.statsTimer = setInterval(() => updateAggregateStats(state), STATS_INTERVAL_MS);

  state.animId = requestAnimationFrame((t) => loop(t, state));
}

function pauseAll(state: StressState): void {
  state.playing = false;
  for (const p of state.players) p.playing = false;
  cancelAnimationFrame(state.animId);
  if (state.statsTimer) {
    clearInterval(state.statsTimer);
    state.statsTimer = null;
  }
  (document.getElementById("stress-play-all") as HTMLButtonElement).disabled = false;
  (document.getElementById("stress-pause-all") as HTMLButtonElement).disabled = true;
  updateAggregateStats(state);
}

// ── Main loop ───────────────────────────────────────────────────────────────

function loop(now: number, state: StressState): void {
  if (!state.playing) return;

  let anyActive = false;

  for (const p of state.players) {
    if (!p.playing || p.finished) continue;
    // Skip if a previous decode for this player is still in flight.
    if (p._decoding) { anyActive = true; continue; }

    if (now >= p.nextFrameTime) {
      anyActive = true;
      decodeAndRender(p, now);
      // decodeAndRender updates _decoding, lastDecodeMs, and checks completion
    } else {
      anyActive = true;
    }
  }

  if (!anyActive || state.players.every((p) => p.finished)) {
    state.allFinished = true;
    state.playing = false;
    cancelAnimationFrame(state.animId);
    if (state.statsTimer) {
      clearInterval(state.statsTimer);
      state.statsTimer = null;
    }
    (document.getElementById("stress-play-all") as HTMLButtonElement).disabled = false;
    (document.getElementById("stress-pause-all") as HTMLButtonElement).disabled = true;
    updateAggregateStats(state);
    setStressStatus("✅ All videos finished playback");
    return;
  }

  state.animId = requestAnimationFrame((t) => loop(t, state));
}

// ── Per-frame decode + render ───────────────────────────────────────────────

async function decodeAndRender(p: StressPlayer, now: number): Promise<void> {
  if (p._decoding) return;
  p._decoding = true;
  try {
    const nextFrame = p.currentFrame + 1;
    if (nextFrame >= p.decoder.frameCount) {
      p.finished = true;
      p.playing = false;
      p.statsEl.textContent = "✅ Done";
      p._decoding = false;
      return;
    }
    p.currentFrame = nextFrame;

    const t0 = performance.now();
    const dec = await p.decoder.decodeFrameAt(nextFrame);
    const decodeMs = performance.now() - t0;

    renderFrameToCanvas(p.ctx, dec, CANVAS_W, CANVAS_H);

    // Track decode performance.
    p.lastDecodeMs = decodeMs;
    p.totalDecodeMs += decodeMs;
    p.framesDecoded++;

    // Update per-card stats line.
    const fps = p.frameIntervalMs > 0
      ? (1000 / p.frameIntervalMs).toFixed(1)
      : "?";
    p.statsEl.textContent =
      `F${nextFrame + 1}/${p.decoder.frameCount} | ${decodeMs.toFixed(1)} ms | ${fps} fps`;

    p.nextFrameTime = now + p.frameIntervalMs;
  } catch {
    // Silently skip decode errors during stress.
  } finally {
    p._decoding = false;
  }
}

// ── Rendering helper ────────────────────────────────────────────────────────

function renderFrameToCanvas(
  ctx: CanvasRenderingContext2D,
  frame: DecodedFrameAt,
  cw: number,
  ch: number,
): void {
  // Create an offscreen canvas at native resolution for the ImageData,
  // then drawImage to scale down to the card canvas. This gives pixel-perfect
  // nearest-neighbour scaling for crisp thumbnails.
  const off = document.createElement("canvas");
  off.width = frame.width;
  off.height = frame.height;
  const offCtx = off.getContext("2d")!;
  const imgData = new ImageData(
    new Uint8ClampedArray(frame.pixels),
    frame.width,
    frame.height,
  );
  offCtx.putImageData(imgData, 0, 0);
  ctx.imageSmoothingEnabled = false;
  ctx.drawImage(off, 0, 0, cw, ch);
}

// ── Aggregate stats ─────────────────────────────────────────────────────────

function updateAggregateStats(state: StressState): void {
  const el = document.getElementById("stress-aggregate");
  if (!el) return;

  const totalVids = state.players.length;
  const finishedVids = state.players.filter((p) => p.finished).length;
  // Compute aggregate stats from per-player accumulated totals.
  const totalFrames = state.players.reduce((s, p) => s + p.framesDecoded, 0);
  const totalTime = state.players.reduce((s, p) => s + p.totalDecodeMs, 0);
  const avgDecodeMs =
    totalFrames > 0
      ? (totalTime / totalFrames).toFixed(2)
      : "—";

  const elapsed = state.startTime > 0
    ? ((performance.now() - state.startTime) / 1000).toFixed(1)
    : "—";

  const trueFps =
    state.startTime > 0 && parseFloat(elapsed) > 0
      ? (totalFrames / parseFloat(elapsed)).toFixed(1)
      : "—";

  el.innerHTML = `
    <div class="stress-aggregate-label">AGGREGATE</div>
    <div class="stress-aggregate-row">
      <span>Videos</span>
      <span>${finishedVids}/${totalVids}</span>
    </div>
    <div class="stress-aggregate-row">
      <span>Frames decoded</span>
      <span>${totalFrames}</span>
    </div>
    <div class="stress-aggregate-row">
      <span>Avg decode</span>
      <span>${avgDecodeMs} ms</span>
    </div>
    <div class="stress-aggregate-row">
      <span>Total decode time</span>
      <span>${totalTime.toFixed(0)} ms</span>
    </div>
    <div class="stress-aggregate-row">
      <span>Elapsed</span>
      <span>${elapsed}s</span>
    </div>
    <div class="stress-aggregate-row">
      <span>True FPS (all vids)</span>
      <span>${trueFps}</span>
    </div>
    <div class="stress-aggregate-row">
      <span>Status</span>
      <span>${state.playing ? "▶ Running" : state.allFinished ? "✅ Done" : "⏸ Paused"}</span>
    </div>
  `;
}

// ── Helpers ─────────────────────────────────────────────────────────────────

function setStressStatus(msg: string): void {
  const el = document.getElementById("stress-load-status");
  if (el) el.textContent = msg;
}

/** Derive a CSS-safe ID fragment from a URL. */
function cssId(url: string): string {
  return url.replace(/[^a-zA-Z0-9_-]/g, "_").slice(-40);
}
