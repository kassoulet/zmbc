#!/usr/bin/env node
/**
 * measure-browse-memory.mjs — sample the browse page's memory profile with
 * whatever catalog the local app currently serves.
 *
 * Used by scripts/dev/stress-catalog.py --measure after each catalog
 * multiplication step, but usable standalone:
 *
 *   node scripts/dev/measure-browse-memory.mjs --entries 1000 [--url http://localhost:5173/#/] [--timeout 180]
 *
 * What it measures (twice — at the top of the page, and after scrolling
 * through every card so all thumbgrid AVIFs have been fetched/decoded):
 *
 *   - JS heap        performance.memory (Chromium, --enable-precise-memory-info)
 *   - DOM nodes      CDP Memory.getDOMCounters
 *   - renderer mem   CDP SystemInfo.getProcessInfo (best-effort; process
 *                    private memory, which is where decoded images live —
 *                    NOT visible in the JS heap)
 *   - thumbgrids     resource-timing count + transfer bytes of *.avif
 *
 * Prints one JSON object (last line of stdout).
 */

import { createRequire } from "node:module";
import { readFileSync } from "node:fs";

const require = createRequire(import.meta.url);
const { chromium } = require("../../frontend/zmbc-web-platform/node_modules/playwright-core");

const args = {};
for (let i = 2; i < process.argv.length; i++) {
  const a = process.argv[i];
  if (a.startsWith("--")) {
    const key = a.slice(2);
    args[key] = process.argv[i + 1] !== undefined && !process.argv[i + 1].startsWith("--")
      ? process.argv[i + 1]
      : true;
    if (typeof args[key] !== "boolean") i++;
  }
}

const url = args.url || "http://localhost:5173/#/";
const entries = parseInt(args.entries, 10) || 1;
const phaseTimeoutMs = (parseInt(args.timeout, 10) || 180) * 1000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// launchServer exposes the browser process pid, which the /proc-based
// renderer-memory sampling below needs (Browser.process() is gone in
// recent playwright-core).
const server = await chromium.launchServer({
  headless: true,
  args: ["--enable-precise-memory-info", "--disable-dev-shm-usage"],
});
const browser = await chromium.connect({ wsEndpoint: server.wsEndpoint() });

let cdp; // page-level CDP session

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 720 } });
  const page = await context.newPage();
  cdp = await context.newCDPSession(page);

  const t0 = Date.now();
  const consoleErrors = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => consoleErrors.push(String(err)));

  await page.goto(url, { waitUntil: "domcontentloaded" });

  // Give the resource-timing buffer room for thousands of thumbgrids.
  await page.evaluate(() => {
    try { performance.setResourceTimingBufferSize(200000); } catch { /* older engines */ }
  });

  // ── Wait for the card window to render ────────────────────────────────
  // The paged grid only ever holds one page of cards (browse.ts
  // BROWSE_PAGE_SIZE), so wait for a STABLE card count rather than
  // `entries` — `entries` is the catalog size, reported for context.
  const cardDeadline = Date.now() + phaseTimeoutMs;
  let lastCount = -1;
  let stableSamples = 0;
  let cards = 0;
  while (Date.now() < cardDeadline) {
    const n = await page.evaluate(() => document.querySelectorAll(".card").length);
    if (n === 0 && (await page.evaluate(() => !!document.querySelector(".offline-page")))) {
      throw new Error("browse page shows the offline page — is the media store up?");
    }
    if (n > 0 && n === lastCount) {
      stableSamples++;
      if (stableSamples >= 2) {
        cards = n;
        break;
      }
    } else {
      stableSamples = 0;
      lastCount = n;
    }
    await sleep(400);
  }
  if (cards === 0) {
    throw new Error(`no cards rendered within ${phaseTimeoutMs / 1000}s`);
  }

  // ── Helpers ────────────────────────────────────────────────────────────
  const avifStats = () =>
    page.evaluate(() => {
      let count = 0, bytes = 0;
      for (const r of performance.getEntriesByType("resource")) {
        if (/\.avif($|\?)/.test(r.name)) {
          count++;
          bytes += r.transferSize || r.encodedBodySize || 0;
        }
      }
      return { count, bytes };
    });

  /** Wait until the number of loaded thumbgrids stops growing. */
  async function waitSettled() {
    let prev = -1;
    const deadline = Date.now() + phaseTimeoutMs;
    while (Date.now() < deadline) {
      const s = await avifStats();
      if (s.count === prev) {
        await sleep(1500);
        const s2 = await avifStats();
        if (s2.count === s.count) return s2;
      }
      prev = s.count;
      await sleep(1500);
    }
    return avifStats();
  }

  /** Renderer / whole-browser resident memory via /proc (Linux). Decoded
   *  thumbgrid AVIFs live in the renderer's memory, which the JS heap API
   *  does not see — this is the number that matters at catalog scale. */
  function walkChildren(pid, seen = new Set()) {
    const out = [pid];
    seen.add(pid);
    let children = [];
    try {
      children = readFileSync(`/proc/${pid}/task/${pid}/children`, "utf8")
        .trim().split(/\s+/).map(Number).filter(Boolean);
    } catch { /* leaf */ }
    for (const c of children) {
      if (!seen.has(c)) out.push(...walkChildren(c, seen));
    }
    return out;
  }

  function rssBytes(pid) {
    try {
      const st = readFileSync(`/proc/${pid}/status`, "utf8");
      const m = st.match(/^VmRSS:\s+(\d+) kB/m);
      return m ? parseInt(m[1], 10) * 1024 : 0;
    } catch {
      return 0;
    }
  }

  async function rendererMemoryMB() {
    try {
      const bp = server.process();
      if (!bp || !bp.pid) return null;
      const pids = walkChildren(bp.pid);
      let renderer = 0, total = 0;
      for (const pid of pids) {
        const cmdline = readFileSync(`/proc/${pid}/cmdline`, "utf8");
        const rss = rssBytes(pid);
        total += rss;
        if (cmdline.includes("--type=renderer")) renderer += rss;
      }
      if (total === 0) return null;
      return { renderer: renderer / 1048576, total: total / 1048576 };
    } catch {
      return null;
    }
  }

  async function sample() {
    const heap = await page.evaluate(() => {
      const m = performance.memory;
      return {
        used: m ? m.usedJSHeapSize : null,
        total: m ? m.totalJSHeapSize : null,
        limit: m ? m.jsHeapSizeLimit : null,
      };
    });
    let nodes = null;
    try {
      const dom = await cdp.send("Memory.getDOMCounters");
      nodes = dom.nodes;
    } catch { /* older protocol */ }
    const mem = await rendererMemoryMB();
    return {
      usedJsHeapMB: heap.used === null ? null : heap.used / 1048576,
      totalJsHeapMB: heap.total === null ? null : heap.total / 1048576,
      jsHeapLimitMB: heap.limit === null ? null : heap.limit / 1048576,
      domNodes: nodes,
      rendererMB: mem ? mem.renderer : null,
      rendererTotalMB: mem ? mem.total : null,
    };
  }

  // ── 1. Sample at the top of the page ───────────────────────────────────
  const avifTop = await waitSettled();
  const top = await sample();

  // ── 2. Scroll through every card, then re-sample ───────────────────────
  await page.evaluate(async () => {
    const step = Math.max(800, window.innerHeight * 2);
    let y = 0;
    while (y < document.body.scrollHeight) {
      window.scrollTo(0, y);
      await new Promise((r) => setTimeout(r, 40));
      y += step;
    }
    window.scrollTo(0, document.body.scrollHeight);
    await new Promise((r) => setTimeout(r, 500));
  });
  const avifFull = await waitSettled();
  const full = await sample();

  const out = {
    entries,
    cards,
    url,
    durationMs: Date.now() - t0,
    usedJsHeapTopMB: top.usedJsHeapMB,
    usedJsHeapFullMB: full.usedJsHeapMB,
    totalJsHeapTopMB: top.totalJsHeapMB,
    totalJsHeapFullMB: full.totalJsHeapMB,
    domNodesTop: top.domNodes,
    domNodesFull: full.domNodes,
    rendererTopMB: top.rendererMB,
    rendererFullMB: full.rendererMB,
    rendererTotalTopMB: top.rendererTotalMB,
    rendererTotalFullMB: full.rendererTotalMB,
    avifTop: avifTop.count,
    avifFull: avifFull.count,
    avifBytesTopMB: avifTop.bytes / 1048576,
    avifBytesFullMB: avifFull.bytes / 1048576,
    consoleErrors: consoleErrors.length,
    consoleErrorSample: consoleErrors.slice(0, 3),
  };
  console.log(JSON.stringify(out, null, 2));
} finally {
  try { await browser.close(); } catch { /* already closed */ }
  try { await server.close(); } catch { /* already closed */ }
}
