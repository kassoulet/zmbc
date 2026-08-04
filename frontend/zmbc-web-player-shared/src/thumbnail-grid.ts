/**
 * Thumbnail grid generator — builds a sprite-sheet of 160×120 AVIF
 * thumbnails for instant scrubber previews.
 *
 * After the initial generation (decode ~50 frames + pack + AVIF export),
 * the consumer gets a single data URL + metadata. Scrubber hovers become
 * a cheap CSS `background-position` lookup instead of a per-hover WASM
 * decode (+ range request).
 *
 * Grid layout: 5 columns × N rows, each cell 160×120.
 * Grid size:    800 × (N · 120) pixels.
 */

import { Decoder } from "./decoder";
import { canvasToDataURL } from "./image-format";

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
  /** Data URL of the grid image (AVIF or PNG fallback). */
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
}

// ── Generator ──────────────────────────────────────────────────────────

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

  // Find the nearest thumbnail index.
  let thumbIdx = -1;
  let minDist = Infinity;
  for (let i = 0; i < grid.frameIndices.length; i++) {
    const dist = Math.abs(grid.frameIndices[i] - frameIndex);
    if (dist < minDist) {
      minDist = dist;
      thumbIdx = i;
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
