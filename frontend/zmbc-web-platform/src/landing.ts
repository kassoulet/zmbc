/**
 * Landing view — ZMBC presentation page for the GitHub Pages site.
 *
 * Rendered as the default `#/` route when `ZMBC_LANDING` is set (see
 * features.ts isLandingMode()). Presents the project and embeds the two
 * live demos as same-origin iframes:
 *
 *   - Web player  → `#/player?url=data/demo.zmbc` (auto-loads the bundled
 *     demo capture; the player's own playlist stays available inside the
 *     iframe but the landing page itself shows no gallery/playlist).
 *   - Encoder     → `#/encode` (in-browser AVI → .zmbc transcoder).
 *
 * Iframes are used instead of inlining the two views because both the
 * simple player and the encode page bind global element IDs (`#drop-zone`,
 * `#file-input`, …) that would collide on one page.
 */

import "./landing.css";
import { renderAuthButton } from "./auth";
import { routeHref } from "./router";

const FEATURES = [
  {
    icon: "🧩",
    title: "Per-GOP compression",
    body: "Each GOP compresses independently — zlib or zstd, with a per-GOP pixel format (RGB565, PAL8, RGB888…) so flat screens stay tiny.",
  },
  {
    icon: "⚡",
    title: "Instant streaming",
    body: "Range-request streaming decodes only what you watch. Seek into a long capture without downloading the whole file.",
  },
  {
    icon: "🔊",
    title: "Audio included",
    body: "Per-GOP Opus audio on the same timeline as the frames — sound stays in sync across seeks, stalls and loops.",
  },
  {
    icon: "🎨",
    title: "Pixel-perfect",
    body: "Nearest-neighbour rendering, per-GOP resolutions, PAL8 auto-detection for 256-colour screens, and CRT shaders on top.",
  },
  {
    icon: "🕹️",
    title: "Made for demoscene",
    body: "Captures from DOSBox, Amiga and retro hardware, with 4:3 aspect handling and pouët.net metadata.",
  },
  {
    icon: "🧠",
    title: "In the browser",
    body: "A WebAssembly decoder and encoder ship with the site — try both below without installing anything.",
  },
];

export function renderLanding(container: HTMLElement): void {
  // View-teardown convention (tests/view-cleanup-convention.test.ts): every
  // routed view registers __<view>Cleanup, and main.ts invokes it on route
  // change. The landing page owns no long-lived resources today — the demo
  // player + encoder live in same-origin iframes that tear down themselves —
  // so this is a no-op, kept for the convention and for future teardown needs.
  (container as any).__landingCleanup = () => {};

  container.innerHTML = `
    <div class="landing">

      <!-- Auth button + settings gear in top right -->
      <div class="landing-auth-btn" id="landing-auth-btn"></div>
      <div id="settings-slot"></div>

      <!-- ── Hero ─────────────────────────────────────────────────── -->
      <section class="landing-hero">
        <div class="landing-hero-badge">WebAssembly · per-GOP · pixel-perfect</div>
        <h1 class="landing-logo">ZMBC</h1>
        <p class="landing-tagline">
          A compact video container for demoscene and retro captures —
          compressed per-GOP, streamed over HTTP ranges, played and encoded
          right in the browser.
        </p>
        <div class="landing-cta">
          <a href="${routeHref("/player?url=data/demo.zmbc")}" class="landing-btn landing-btn-primary">▶ Try the web player</a>
          <a href="${routeHref("/encode")}" class="landing-btn">🎬 Try the encoder</a>
        </div>
        <div class="landing-hero-links">
          <a href="https://github.com/kassoulet/zmbc" rel="noopener">GitHub</a>
          <a href="${routeHref("/player?url=data/demo.zmbc")}">Demo capture</a>
          <a href="https://github.com/kassoulet/zmbc/blob/main/docs/FORMAT.md" rel="noopener">Format</a>
          <a href="https://github.com/kassoulet/zmbc/blob/main/docs/CLI.md" rel="noopener">CLI reference</a>
        </div>
      </section>

      <!-- ── Live demos ───────────────────────────────────────────── -->
      <section class="landing-demos" id="demos">
        <h2 class="landing-section-title">Try it now — nothing to install</h2>

        <div class="landing-demo-grid">
          <div class="landing-demo-card">
            <div class="landing-demo-header">
              <span class="landing-demo-icon">▶</span>
              <div>
                <div class="landing-demo-title">Web player</div>
                <div class="landing-demo-sub">Plays the bundled demo capture. Drop your own .zmbc or load a URL inside.</div>
              </div>
            </div>
            <iframe class="landing-frame landing-frame-player"
                    src="${routeHref("/player?url=data/demo.zmbc")}"
                    title="ZMBC web player demo"
                    allow="autoplay"></iframe>
          </div>

          <div class="landing-demo-card">
            <div class="landing-demo-header">
              <span class="landing-demo-icon">🎬</span>
              <div>
                <div class="landing-demo-title">Encoder</div>
                <div class="landing-demo-sub">Convert an AVI capture to .zmbc in your browser. Try the bundled test_demo.avi.</div>
              </div>
            </div>
            <iframe class="landing-frame landing-frame-encode"
                    src="${routeHref("/encode")}"
                    title="ZMBC in-browser encoder demo"></iframe>
          </div>
        </div>
      </section>

      <!-- ── Features ─────────────────────────────────────────────── -->
      <section class="landing-features">
        <h2 class="landing-section-title">What makes ZMBC different</h2>
        <div class="landing-feature-grid">
          ${FEATURES.map(
            (f) => `
            <div class="landing-feature">
              <div class="landing-feature-icon">${f.icon}</div>
              <div class="landing-feature-title">${f.title}</div>
              <div class="landing-feature-body">${f.body}</div>
            </div>
          `,
          ).join("")}
        </div>
      </section>

      <!-- ── Quick start ──────────────────────────────────────────── -->
      <section class="landing-cli">
        <h2 class="landing-section-title">Command line</h2>
        <p class="landing-cli-intro">
          The encoder is also a CLI — feed it any video ffmpeg understands.
        </p>
        <pre class="landing-code">zmbc-encoder encode --from-video capture.avi --output capture.zmbc
zmbc-inspect zmbc capture.zmbc --summary</pre>
      </section>

      <footer class="landing-footer">
        <span>ZMBC — per-GOP video container</span>
        <span class="landing-footer-links">
          <a href="https://github.com/kassoulet/zmbc" rel="noopener">GitHub</a>
          ·
          <a href="https://github.com/kassoulet/zmbc/blob/main/docs/FORMAT.md" rel="noopener">Format</a>
          ·
          <a href="https://github.com/kassoulet/zmbc/blob/main/docs/CLI.md" rel="noopener">CLI</a>
        </span>
      </footer>
    </div>
  `;

  // Render auth button in header
  const authBtnContainer = document.getElementById("landing-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }
}
