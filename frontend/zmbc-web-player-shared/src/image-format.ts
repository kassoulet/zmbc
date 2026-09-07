/**
 * Image format utilities — AVIF canvas export with PNG fallback.
 *
 * AVIF provides ~50% smaller files than PNG for demoscene captures
 * (solid colours, sharp edges, limited palette). We detect browser
 * support at module load time and fall back to PNG when AVIF is not
 * available (e.g. Safari, older browsers).
 *
 * §C.3 in ROADMAP.md tracks the broader AVIF migration.
 */

/** Whether the runtime supports `canvas.toDataURL("image/avif")`. */
let _avifSupported: boolean | null = null;

/** Quality setting for lossy AVIF (0–1). 0.95 keeps thumbnails
 *  artefact-free at 2× DPI while staying a fraction of the PNG size
 *  (matches the server-side AVIF bump to 95, render). */
const AVIF_QUALITY = 0.95;

/**
 * Detect AVIF canvas export support.
 * Creates a tiny canvas, tries to export as AVIF, and checks the result.
 */
function detectAvifSupport(): boolean {
  if (_avifSupported !== null) return _avifSupported;
  try {
    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    const dataUrl = canvas.toDataURL("image/avif");
    _avifSupported = dataUrl.startsWith("data:image/avif;");
  } catch {
    _avifSupported = false;
  }
  return _avifSupported;
}

/**
 * Convert a canvas to a data URL, preferring AVIF with PNG fallback.
 *
 * @param canvas - The canvas element to export.
 * @param quality - AVIF quality (0–1). Ignored for PNG fallback.
 * @returns A data URL string.
 */
export function canvasToDataURL(
  canvas: HTMLCanvasElement,
  quality: number = AVIF_QUALITY,
): string {
  if (detectAvifSupport()) {
    try {
      const dataUrl = canvas.toDataURL("image/avif", quality);
      if (dataUrl.startsWith("data:image/avif;")) return dataUrl;
    } catch {
      // Fall through to PNG
    }
  }
  return canvas.toDataURL("image/png");
}

/**
 * Convert a canvas to a Blob asynchronously, preferring AVIF with PNG
 * fallback.
 *
 * @param canvas - The canvas element to export.
 * @param quality - AVIF quality (0–1). Ignored for PNG fallback.
 * @returns A Promise resolving to a Blob.
 */
export function canvasToBlob(
  canvas: HTMLCanvasElement,
  quality: number = AVIF_QUALITY,
): Promise<Blob> {
  return new Promise((resolve, reject) => {
    if (detectAvifSupport()) {
      canvas.toBlob(
        (blob) => {
          if (blob) {
            resolve(blob);
          } else {
            // toBlob with image/avif failed — fall back to PNG
            canvas.toBlob(
              (pngBlob) => {
                if (pngBlob) resolve(pngBlob);
                else reject(new Error("canvas.toBlob returned null for both AVIF and PNG"));
              },
              "image/png",
            );
          }
        },
        "image/avif",
        quality,
      );
    } else {
      canvas.toBlob(
        (blob) => {
          if (blob) resolve(blob);
          else reject(new Error("canvas.toBlob returned null for PNG"));
        },
        "image/png",
      );
    }
  });
}

/** Check if AVIF canvas export is supported in this browser. */
export function isAvifSupported(): boolean {
  return detectAvifSupport();
}
