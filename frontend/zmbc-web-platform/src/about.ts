/**
 * About view — project info with a very big, beautiful 3D logo
 * and a live mini-player demo showing ZMBC playback in action.
 */

import { Decoder } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { renderAuthButton } from "./auth";
import { routeHref } from "./router";
import {
  components as verComponents,
  versionNotes,
  gitCommit,
  gitCommitUrl,
  appVersion,
} from "virtual:zmbc-versions";

// ── Demo state ──────────────────────────────────────────────────────────

// Mount-path aware: the demo ships in `public/data/`, so on a subpath deploy
// (`/zmbc/`) it is served from `/zmbc/data/demo.zmbc`.
const DEMO_URL = routeHref("/data/demo.zmbc");

interface DemoState {
  decoder: Decoder | null;
  frames: Uint8Array[];
  header: { width: number; height: number } | null;
  currentFrame: number;
  animTimer: ReturnType<typeof setInterval> | null;
}

let _demoState: DemoState = {
  decoder: null,
  frames: [],
  header: null,
  currentFrame: 0,
  animTimer: null,
};

/** Lazy-demo IntersectionObserver; tracked so cleanupDemo can detach it. */
let _demoObserver: IntersectionObserver | null = null;

// ── Cleanup ─────────────────────────────────────────────────────────────

function cleanupDemo(): void {
  // Detach the lazy-demo observer if the view was torn down before the
  // canvas scrolled into view (an IntersectionObserver keeps its callback
  // alive until disconnect()).
  if (_demoObserver) {
    _demoObserver.disconnect();
    _demoObserver = null;
  }
  if (_demoState.animTimer) {
    clearInterval(_demoState.animTimer);
    _demoState.animTimer = null;
  }
  // Free the WASM decoder (wasm-bindgen objects aren't GC'd by JS).
  _demoState.decoder?.free?.();
  _demoState.decoder = null;
  _demoState.frames = [];
  _demoState.header = null;
  _demoState.currentFrame = 0;
}

// ── Demo initialisation ─────────────────────────────────────────────────

async function initDemo(canvas: HTMLCanvasElement): Promise<void> {
  cleanupDemo();

  let decoder: Decoder | null = null;
  try {
    decoder = new Decoder();
    await decoder.initWasm();
    const header = await decoder.loadStreaming(DEMO_URL);
    const frameCount = decoder.frameCount;
    if (frameCount < 1) throw new Error("No frames in fixture");

    // Decode all frames.
    const frames: Uint8Array[] = [];
    for (let i = 0; i < frameCount; i++) {
      const pixels = await decoder.decodeFrame(i);
      frames.push(new Uint8Array(pixels));
    }

    _demoState.decoder = decoder;
    _demoState.frames = frames;
    _demoState.header = { width: header.width, height: header.height };

    // Size the canvas so an 8×8 pixel fixture fills a visible area.
    const displayW = Math.min(280, Math.max(160, header.width * 20));
    const displayH = Math.round(displayW * (header.height / header.width));
    canvas.style.width = `${displayW}px`;
    canvas.style.height = `${displayH}px`;

    // Draw the first frame immediately.
    drawFrame(canvas, 0);
    updateDemoFrameInfo(0, frameCount);

    // Update status.
    const status = document.getElementById("demo-status");
    if (status) {
      status.textContent = `▶ Live: ${header.width}×${header.height} · ${frameCount} frames · ${header.audio_codec ? "with audio" : "no audio"}`;
      status.className = "demo-status demo-status-live";
    }

    // Cycle through frames.
    const fps = header.framerate_num && header.framerate_den
      ? header.framerate_num / header.framerate_den
      : 10;
    const frameMs = Math.max(50, Math.round(1000 / fps));
    _demoState.animTimer = setInterval(() => {
      const next = (_demoState.currentFrame + 1) % frames.length;
      drawFrame(canvas, next);
      updateDemoFrameInfo(next, frames.length);
    }, frameMs);

  } catch (e) {
    // Free the decoder created on this attempt — wasm-bindgen objects aren't
    // GC'd by JS, and one that failed init/decode must not leak (it lives in
    // the local var pre-handoff, or in _demoState post-handoff).
    decoder?.free?.();
    _demoState.decoder = null;

    // Fallback: draw a stylish "demo unavailable" placeholder.
    drawFallbackPlaceholder(canvas);

    const status = document.getElementById("demo-status");
    if (status) {
      status.textContent = "⚠ Could not load demo — fallback visual shown";
      status.className = "demo-status demo-status-error";
    }
  }
}

function drawFrame(canvas: HTMLCanvasElement, index: number): void {
  const frame = _demoState.frames[index];
  const header = _demoState.header;
  if (!frame || !header) return;

  const ctx = canvas.getContext("2d")!;
  const w = header.width;
  const h = header.height;

  // Create a plain copy to avoid SharedArrayBuffer Uint8ClampedArray issues.
  const rgbData = new Uint8ClampedArray(frame);
  const imgData = new ImageData(rgbData, w, h);

  // Draw to the canvas at native resolution — CSS scales it up.
  canvas.width = w;
  canvas.height = h;
  ctx.putImageData(imgData, 0, 0);

  _demoState.currentFrame = index;
}

function updateDemoFrameInfo(index: number, total: number): void {
  const el = document.getElementById("demo-frame-info");
  if (el) {
    el.textContent = `Frame ${index + 1} / ${total}`;
  }
  // Update the mock progress bar width proportionally.
  const fill = document.getElementById("demo-progress-fill");
  if (fill) {
    const pct = total > 1 ? ((index + 1) / total) * 100 : 50;
    fill.style.width = `${pct}%`;
  }
}

function drawFallbackPlaceholder(canvas: HTMLCanvasElement): void {
  const w = 160;
  const h = 100;
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext("2d")!;

  // Retro gradient background.
  const grad = ctx.createLinearGradient(0, 0, w, h);
  grad.addColorStop(0, "#1a0a2e");
  grad.addColorStop(0.5, "#16213e");
  grad.addColorStop(1, "#0f3460");
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, w, h);

  // Scanline pattern.
  ctx.fillStyle = "rgba(255,255,255,0.03)";
  for (let y = 0; y < h; y += 3) {
    ctx.fillRect(0, y, w, 1);
  }

  // Demo text.
  ctx.fillStyle = "#d4943a";
  ctx.font = "10px monospace";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText("LOWRES DEMO", w / 2, h / 2 - 6);
  ctx.fillStyle = "rgba(255,255,255,0.4)";
  ctx.font = "8px monospace";
  ctx.fillText("player preview", w / 2, h / 2 + 10);

  // Animated dots in the corner.
  const t = Date.now() / 1000;
  ctx.fillStyle = "#d4943a";
  for (let i = 0; i < 3; i++) {
    const alpha = 0.3 + 0.7 * Math.sin(t * 2 + i * 2);
    ctx.globalAlpha = alpha;
    ctx.fillRect(w - 12 + i * 5, h - 8, 3, 3);
  }
  ctx.globalAlpha = 1;
}

// ── Intersection observer: start demo when scrolled into view ────────────

function observeDemo(canvas: HTMLCanvasElement): void {
  _demoObserver = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (entry.isIntersecting) {
          initDemo(canvas).catch(() => {});
          _demoObserver?.disconnect();
          _demoObserver = null;
        }
      }
    },
    { threshold: 0.3 },
  );
  _demoObserver.observe(canvas);
}

// ── Render ──────────────────────────────────────────────────────────────

export function renderAbout(container: HTMLElement): void {
  // Register cleanup so the router frees WASM memory on route change.
  (container as any).__aboutCleanup = cleanupDemo;

  container.innerHTML = `
    <div class="about-page">
      <div class="about-topbar">
        <a href="${routeHref("/")}" class="back-btn" aria-label="Back to Browse">←</a>
        <span class="watch-header-spacer" aria-hidden="true"></span>
        <div id="about-auth-btn"></div>
        <div id="settings-slot"></div>
      </div>

      <div class="about-hero">
        <div class="about-logo-wrapper">
          <div class="about-logo-glow"></div>
          <span class="about-logo-3d">lowres</span>
        </div>
        <p class="about-subtitle">Pixel-perfect demoscene captures</p>
      </div>

      <div class="about-body">
        <div class="about-card">
          <h2 class="about-card-title">What is ZMBC?</h2>
          <p class="about-text">
            A modern, lossless video container purpose-built for 1:1 pixel-perfect
            playback of legacy MS-DOS, C64 and Amiga demoscene captures. Every frame is
            bit-exact — no chroma subsampling, no temporal prediction, no quality loss.
          </p>
          <p class="about-text">
            ZMBC files are transcoded from ZMBV .avi created by emulators surch as DOSBox,
            Vice or UAE, offering the same pixel-perfect pristine playback, but from 3x to 6x smaller.
          </p>
          <p class="about-text">
            <strong>lowres.steam</strong> is an online video platform decidated to ZMBC videos.
          </p>
        </div>

        <!-- ── Live demo: player in action ────────────────────────────────
        <div class="about-demo" display="none">
          <div class="about-demo-header">
            <span class="about-demo-icon">▶</span>
            <span class="about-demo-title">Live Demo</span>
            <span class="about-demo-badge" id="demo-frame-info">Loading…</span>
          </div>
          <div class="about-demo-screen">
            <canvas id="demo-canvas" class="about-demo-canvas"></canvas>
            <div class="about-demo-scanlines"></div>
            <div class="about-demo-crt-overlay"></div>
          </div>
          <div class="about-demo-controls">
            <div class="about-demo-controls-left">
              <span class="about-demo-btn demo-btn-play" title="Playing">▶</span>
              <div class="about-demo-progress">
                <div class="about-demo-progress-track">
                  <div class="about-demo-progress-fill" id="demo-progress-fill"></div>
                </div>
              </div>
            </div>
            <div class="about-demo-controls-right">
              <span class="about-demo-btn" title="Volume">🔊</span>
              <span class="about-demo-btn" title="Fullscreen">⛶</span>
            </div>
          </div>
          <div class="about-demo-status" id="demo-status">
            <span class="demo-spinner"></span> Initializing decoder…
          </div>
        </div> -->
        <div class="about-features">
          <div class="about-feature">
            <span class="about-feature-icon">🎯</span>
            <div>
              <strong>Pixel-Perfect</strong>
              <span>Every pixel preserved — nearest-neighbour rendering, no interpolation</span>
            </div>
          </div>
          <div class="about-feature">
            <span class="about-feature-icon">🔊</span>
            <div>
              <strong>High-Quality Audio</strong>
              <span>Transparent Opus streams synced exactly to video framerate</span>
            </div>
          </div>
          <div class="about-feature">
            <span class="about-feature-icon">🖥️</span>
            <div>
              <strong>CRT Emulation</strong>
              <span>GPU-accelerated scanlines, phosphor mask, bloom &amp; geometry warp</span>
            </div>
          </div>
          <div class="about-feature">
            <span class="about-feature-icon">🌐</span>
            <div>
              <strong>Browser Native</strong>
              <span>WASM-powered decode plays directly in the browser — no plugins needed</span>
            </div>
          </div>
          <div class="about-feature">
            <span class="about-feature-icon">⚡</span>
            <div>
              <strong>In-Browser Encode</strong>
              <span>Encode AVI→ZMBC directly in the browser</span>
            </div>
          </div>
        </div>

        <!-- ── Component versions (auto-generated at build time) ── -->
        <div class="about-card about-versions" id="about-versions"></div>

        <div class="about-links">
          <a href="${routeHref("/")}" class="about-btn-primary">← Back to Browse</a>
          <a href="https://github.com/kassoulet/zmbc" class="about-btn-secondary" target="_blank" rel="noopener">GitHub ↗</a>
        </div>

        <p class="about-footer">
          ${import.meta.env.VITE_SITE_TITLE} · Open Source (MIT / Apache 2.0) · v${appVersion}
          ${gitCommit
            ? ` · commit ${
                gitCommitUrl
                  ? `<a class="about-commit" href="${escapeHtml(gitCommitUrl)}" target="_blank" rel="noopener">${escapeHtml(gitCommit)}</a>`
                  : `<code class="about-commit">${escapeHtml(gitCommit)}</code>`
              }`
            : ""}
        </p>
      </div>
    </div>
  `;

  // Render auth button in topbar
  const authBtnContainer = document.getElementById("about-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

  renderVersions();
  // Start demo (lazy — triggered by IntersectionObserver when the
  // canvas scrolls into view).
  const canvas = document.getElementById("demo-canvas") as HTMLCanvasElement;
  if (canvas) {
    observeDemo(canvas);
  }
}

// ── Component versions table ────────────────────────────────────────────

function renderVersions(): void {
  const el = document.getElementById("about-versions");
  if (!el) return;

  const headerRow = `
    <div class="about-version-row about-version-header">
      <span class="about-version-component">Component</span>
      <span class="about-version-ver">Version</span>
      <span class="about-version-size">Size</span>
    </div>`;

  const dataRows = verComponents
    .map(
      (c) => `
    <div class="about-version-row">
      <span class="about-version-component">${escapeHtml(c.name)}</span>
      <span class="about-version-ver">${escapeHtml(c.version)}</span>
      <span class="about-version-size">${escapeHtml(c.size)}</span>
    </div>`
    )
    .join("");

  el.innerHTML = `
    <h2 class="about-card-title">Component Versions</h2>
    <div class="about-versions-table">${headerRow}${dataRows}</div>
    ${versionNotes ? `<p class="about-version-note">${escapeHtml(versionNotes)}</p>` : ""}
  `;
}


