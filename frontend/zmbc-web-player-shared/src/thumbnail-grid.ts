/**
 * Thumbnail grid — instant scrubber previews from a sprite-sheet of
 * 160×120 AVIF thumbnails.
 *
 * Two grid kinds are supported:
 *
 * 1. **Server-generated grids** ([`loadServerThumbgrid`]) — an AVIF contact
 *    sheet with one cell per GOP keyframe plus a `<thumb>.layout.json`
 *    sidecar (produced by `zmbc-inspect thumbgrid` / the encoder, served
 *    next to the `.zmbc`). Consumers clip cells with pure CSS — **no video
 *    decode at all**. This is the preferred source (the watch scrubber
 *    uses it exclusively).
 * 2. **In-browser generated grids** ([`generateThumbnailGrid`]) — a
 *    dedicated decoder decodes ~50 frames, packs them into a canvas and
 *    exports AVIF. Kept for local files / fallback consumers.
 *
 * Either way, scrubber hovers become a cheap CSS `background-position`
 * lookup instead of a per-hover WASM decode (+ range request).
 *
 * Grid layout: 5 columns × N rows, each cell 160×120.
 * Grid size:    800 × (N · 120) pixels.
 */

import { Decoder } from "./decoder";
import { canvasToDataURL } from "./image-format";
import { TIMEOUT_CATALOG } from "./timeouts";

// ── Constants ──────────────────────────────────────────────────────────

/** Number of columns in the thumbnail grid. */
const GRID_COLS = 5;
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

/**
 * Load a server-generated thumbgrid: an AVIF contact sheet (one cell per
 * GOP keyframe) plus a companion `<thumb>.layout.json` describing the grid
 * (cols/rows/cell dims + per-cell GOP frame counts).
 *
 * Returns a {@link ThumbnailGrid} whose `dataUrl` is the remote AVIF URL
 * (used directly as a CSS background — no video decode, no data-URL
 * conversion). Returns `null` when the layout sidecar is missing,
 * unparseable, or lists no cells.
 */
export async function loadServerThumbgrid(avifUrl: string): Promise<ThumbnailGrid | null> {
  const layoutUrl = `${avifUrl}.layout.json`;
  let resp: Response;
  try {
    resp = await fetch(layoutUrl, { signal: AbortSignal.timeout(TIMEOUT_CATALOG) });
    if (!resp.ok) return null;
  } catch {
    return null;
  }

  let raw: {
    cols?: number;
    rows?: number;
    cell_width?: number;
    cell_height?: number;
    cells?: { gop_index?: number; frame_count?: number; col?: number; row?: number }[];
  };
  try {
    raw = (await resp.json()) as typeof raw;
  } catch {
    return null;
  }
  const cellsRaw = raw.cells ?? [];
  if (!Array.isArray(cellsRaw) || cellsRaw.length === 0) return null;

  const cols = raw.cols ?? 5;
  const rows = raw.rows ?? Math.ceil(cellsRaw.length / cols);
  const cellW = raw.cell_width ?? 160;
  const cellH = raw.cell_height ?? 120;

  // Cells are listed in GOP order (gop_index) — accumulate frame ranges so
  // `getGridCell` can map any frame to its containing GOP's cell.
  const frameIndices: number[] = [];
  const frameCounts: number[] = [];
  let frameStart = 0;
  const sorted = cellsRaw
    .slice()
    .sort((a, b) => (a.gop_index ?? 0) - (b.gop_index ?? 0));
  for (const c of sorted) {
    const count = c.frame_count ?? 0;
    frameIndices.push(frameStart);
    frameCounts.push(count);
    frameStart += count;
  }

  return {
    dataUrl: avifUrl,
    cols,
    rows,
    cellW,
    cellH,
    thumbCount: frameIndices.length,
    frameCount: frameStart,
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
