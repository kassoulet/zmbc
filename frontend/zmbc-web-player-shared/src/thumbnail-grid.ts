/**
 * Thumbnail grid — instant scrubber previews from a sprite-sheet of
 * 160×120 AVIF thumbnails.
 *
 * Two grid kinds are supported:
 *
 * 1. **Server-generated grids** ([`loadServerThumbgrid`]) — an AVIF contact
 *    sheet with **one cell per GOP keyframe**, fixed geometry: **8
 *    columns × N rows of 160×120 cells, every GOP rendered — no
 *    `layout.json` sidecar** (produced by `zmbc-inspect thumbgrid` / the
 *    encoder, served next to the `.zmbc`). Consumers clip cells with pure
 *    CSS — **no video decode at all**. The cell count comes from the
 *    `.zmbc` header's `gop_count` (carried in the catalog manifest as
 *    `gopCount`, or read from the loaded decoder); this is the preferred
 *    source (the watch scrubber uses it exclusively).
 * 2. **In-browser generated grids** ([`generateThumbnailGrid`]) — a
 *    dedicated decoder decodes ~50 frames, packs them into a canvas and
 *    exports AVIF. Kept for local files / fallback consumers.
 *
 * Either way, scrubber hovers become a cheap CSS `background-position`
 * lookup instead of a per-hover WASM decode (+ range request).
 *
 * Grid layout: 8 columns × N rows, each cell 160×120.
 * Grid size:    1280 × (N · 120) pixels.
 */

import { Decoder } from "./decoder";
import { canvasToDataURL } from "./image-format";
import { TIMEOUT_CATALOG } from "./timeouts";

// ── Constants ──────────────────────────────────────────────────────────

/** Number of columns in the thumbnail grid (fixed — server-generated
 *  grids always use 8 columns). */
const GRID_COLS = 8;
/** Width of each thumbnail cell (px). */
const CELL_W = 160;
/** Height of each thumbnail cell (px). */
const CELL_H = 120;
/** Maximum number of thumbnail frames to generate. */
const MAX_THUMBS = 50;
/** Quality setting for AVIF export (0–1). */
const GRID_QUALITY = 0.85;

// ── Types ──────────────────────────────────────────────────────────────

export interface ThumbnailGrid {
  /** Data URL of the grid image (AVIF or PNG fallback), or the remote AVIF
   *  URL for server-generated grids (used directly as a CSS background). */
  dataUrl: string;
  /** Number of columns in the grid. */
  cols: number;
  /** Number of rows in the grid (ceil(thumbnails / cols)). */
  rows: number;
  /** Width of each cell (px). */
  cellW: number;
  /** Height of each cell (px). */
  cellH: number;
  /** Total number of thumbnails in the grid. */
  thumbCount: number;
  /** Total number of frames in the source video. */
  frameCount: number;
  /** Index of the first frame of each thumbnail slot. */
  frameIndices: number[];
  /** Per-cell frame counts (server-generated grids only — each cell maps to
   *  a GOP range, so hover frames resolve to the CONTAINING cell rather than
   *  the nearest thumbnail). Absent for in-browser generated grids. */
  frameCounts?: number[];
}

// ── Server-generated grid loader ───────────────────────────────────────

/** Optional metadata for a server-generated grid. */
export interface ServerThumbgridOptions {
  /** Number of GOPs in the source — the grid has exactly this many cells
   *  (the `.zmbc` header's `gop_count`; carried in the catalog manifest as
   *  `gopCount` or read from the loaded decoder). Required — without it
   *  the fixed-geometry grid cannot be sized. */
  gopCount?: number;
  /** Total frame count of the source (manifest `frameCount` / decoder
   *  `frameCount`) — lets `getGridCell` map a frame to its containing
   *  cell by distributing frames across the GOPs. */
  frameCount?: number;
  /** Optional per-GOP frame counts (e.g. straight from the decoder's
   *  ZIDX index) — the most faithful frame→cell mapping. When absent,
   *  `frameCount` is distributed evenly across the GOPs. */
  gopFrameCounts?: number[];
}

/**
 * Load a server-generated thumbgrid: an AVIF contact sheet with one cell
 * per GOP keyframe. The geometry is fixed — **8 columns × N rows of
 * 160×120 cells** — and the cell count equals the source's GOP count
 * (passed in via {@link ServerThumbgridOptions}); there is **no
 * `layout.json` sidecar** to fetch.
 *
 * Returns a {@link ThumbnailGrid} whose `dataUrl` is the remote AVIF URL
 * (used directly as a CSS background — no video decode, no data-URL
 * conversion). Returns `null` when the grid file is missing or the GOP
 * count is unknown (callers then fall back to label-only previews).
 */
export async function loadServerThumbgrid(
  avifUrl: string,
  opts?: ServerThumbgridOptions,
): Promise<ThumbnailGrid | null> {
  const gopCount = opts?.gopCount ?? 0;
  if (gopCount < 1) return null;

  // Probe that the grid actually exists (a missing/404 grid must fall
  // back to label-only previews, exactly like the old layout.json fetch).
  try {
    const resp = await fetch(avifUrl, {
      method: "HEAD",
      signal: AbortSignal.timeout(TIMEOUT_CATALOG),
    });
    if (!resp.ok) return null;
  } catch {
    return null;
  }

  const cols = GRID_COLS;
  const rows = Math.ceil(gopCount / cols);
  const totalFrames = opts?.frameCount ?? 0;

  // Frame→cell mapping: prefer the caller's per-GOP counts; else
  // distribute the total frame count evenly across the GOPs (the
  // containing-cell approximation); else fall back to the nearest-
  // thumbnail mapping in getGridCell (no frameCounts).
  let frameCounts: number[] | undefined;
  let frameIndices: number[] = [];
  if (opts?.gopFrameCounts && opts.gopFrameCounts.length === gopCount) {
    frameCounts = opts.gopFrameCounts;
    let acc = 0;
    frameIndices = frameCounts.map((c) => {
      const start = acc;
      acc += c;
      return start;
    });
  } else if (totalFrames > 0) {
    const base = Math.floor(totalFrames / gopCount);
    const rem = totalFrames % gopCount;
    const counts: number[] = [];
    let acc = 0;
    for (let i = 0; i < gopCount; i++) {
      const c = base + (i < rem ? 1 : 0);
      counts.push(c);
      frameIndices.push(acc);
      acc += c;
    }
    frameCounts = counts;
  } else {
    // Unknown totals: nominal one-frame cells so the nearest-thumbnail
    // mapping still works per GOP index.
    frameIndices = Array.from({ length: gopCount }, (_, i) => i);
  }

  return {
    dataUrl: avifUrl,
    cols,
    rows,
    cellW: CELL_W,
    cellH: CELL_H,
    thumbCount: gopCount,
    frameCount: frameCounts ? frameCounts.reduce((a, b) => a + b, 0) : totalFrames || gopCount,
    frameIndices,
    frameCounts,
  };
}

// ── Generator (in-browser) ─────────────────────────────────────────────

/**
 * Generate a thumbnail grid from a loaded Decoder.
 *
 * Decodes evenly-spaced frames, renders each at 160×120, packs them into
 * a single canvas, and exports as AVIF (PNG fallback).
 *
 * @param decoder - Initialised decoder with a loaded .zmbc file.
 * @param signal  - Optional AbortSignal to cancel generation mid-flight.
 * @returns A ThumbnailGrid with the data URL and cell metadata, or null
 *          on failure / cancellation.
 */
export async function generateThumbnailGrid(
  decoder: Decoder,
  signal?: AbortSignal,
): Promise<ThumbnailGrid | null> {
  const frameCount = decoder.frameCount;
  if (frameCount < 1) return null;

  // ── Determine which frames to thumbnail ────────────────────────────
  const thumbCount = Math.min(frameCount, MAX_THUMBS);
  const step = frameCount > thumbCount ? Math.round(frameCount / thumbCount) : 1;
  const frameIndices: number[] = [];
  for (let i = 0; i < thumbCount; i++) {
    const idx = Math.min(i * step, frameCount - 1);
    // Avoid duplicates at the end.
    if (frameIndices.length === 0 || idx !== frameIndices[frameIndices.length - 1]) {
      frameIndices.push(idx);
    }
  }
  // Always include the last frame for completeness.
  if (frameIndices[frameIndices.length - 1] !== frameCount - 1) {
    frameIndices.push(frameCount - 1);
  }

  const finalThumbCount = frameIndices.length;
  if (finalThumbCount < 1) return null;

  // ── Compute grid dimensions ────────────────────────────────────────
  const cols = GRID_COLS;
  const rows = Math.ceil(finalThumbCount / cols);
  const gridW = cols * CELL_W;
  const gridH = rows * CELL_H;

  // ── Create the grid canvas ─────────────────────────────────────────
  const gridCanvas = document.createElement("canvas");
  gridCanvas.width = gridW;
  gridCanvas.height = gridH;
  const ctx = gridCanvas.getContext("2d")!;
  // Nearest-neighbour to match the AVIF grids (the Rust encoder/inspect
  // cells are downscale_nn), so scrubber cells pixel-match the cards.
  ctx.imageSmoothingEnabled = false;

  // Fill background with a dark colour so empty cells aren't white.
  ctx.fillStyle = "#000";
  ctx.fillRect(0, 0, gridW, gridH);

  // ── Decode and render each thumbnail ───────────────────────────────
  // Process sequentially to avoid overwhelming the decoder's streaming
  // state (which is not re-entrant).
  for (let i = 0; i < finalThumbCount; i++) {
    if (signal?.aborted) return null;

    const frameIdx = frameIndices[i];
    const col = i % cols;
    const row = Math.floor(i / cols);
    const dx = col * CELL_W;
    const dy = row * CELL_H;

    try {
      const dec = await decoder.decodeFrameAt(frameIdx);
      if (signal?.aborted) return null;

      // Create a temp canvas at the frame's full resolution.
      const tempC = document.createElement("canvas");
      tempC.width = dec.width;
      tempC.height = dec.height;
      const tempCtx = tempC.getContext("2d")!;
      const imgData = new ImageData(
        new Uint8ClampedArray(dec.pixels),
        dec.width,
        dec.height,
      );
      tempCtx.putImageData(imgData, 0, 0);

      // Draw the frame stretched to fill the whole cell (4:3), matching
      // the browse cards — the card box and every thumbgrid cell are
      // 4:3, so non-4:3 content is slightly stretched (the 4:3 display
      // convention), never letterboxed.
      ctx.drawImage(tempC, dx, dy, CELL_W, CELL_H);
    } catch {
      // Skip frames that fail to decode — leave the cell black.
      continue;
    }
  }

  // ── Export as AVIF (PNG fallback) ──────────────────────────────────
  let dataUrl: string;
  try {
    dataUrl = canvasToDataURL(gridCanvas, GRID_QUALITY);
  } catch {
    return null;
  }

  return {
    dataUrl,
    cols,
    rows,
    cellW: CELL_W,
    cellH: CELL_H,
    thumbCount: finalThumbCount,
    frameCount,
    frameIndices,
  };
}

/**
 * Given a frame index, compute the (col, row) position in the grid and
 * the CSS `background-position` / `background-size` needed to display
 * that cell.
 *
 * Maps the frame to the NEAREST generated thumbnail (so every hover
 * position in the video gets a preview — YouTube-style). Returns null
 * only when the grid has no thumbnails at all.
 */
export function getGridCell(
  grid: ThumbnailGrid,
  frameIndex: number,
): { col: number; row: number; x: number; y: number; w: number; h: number } | null {
  if (grid.thumbCount < 1) return null;

  let thumbIdx = -1;
  if (grid.frameCounts && grid.frameCounts.length === grid.thumbCount) {
    // Server grids: cells map to GOP ranges — map to the CONTAINING cell
    // (mirrors the browse-card hover mapping). Degenerate all-zero counts
    // resolve to the first cell; frames past the last GOP clamp to it.
    const total = grid.frameCounts.reduce((a, b) => a + b, 0);
    if (total < 1) {
      thumbIdx = 0;
    } else {
      let acc = 0;
      for (let i = 0; i < grid.frameCounts.length; i++) {
        acc += grid.frameCounts[i];
        if (frameIndex < acc) {
          thumbIdx = i;
          break;
        }
      }
      if (thumbIdx < 0) thumbIdx = grid.thumbCount - 1;
    }
  } else {
    // In-browser grids: find the nearest thumbnail index.
    let minDist = Infinity;
    for (let i = 0; i < grid.frameIndices.length; i++) {
      const dist = Math.abs(grid.frameIndices[i] - frameIndex);
      if (dist < minDist) {
        minDist = dist;
        thumbIdx = i;
      }
    }
  }
  if (thumbIdx < 0) return null;

  const col = thumbIdx % grid.cols;
  const row = Math.floor(thumbIdx / grid.cols);
  return {
    col,
    row,
    x: col * grid.cellW,
    y: row * grid.cellH,
    w: grid.cellW,
    h: grid.cellH,
  };
}
