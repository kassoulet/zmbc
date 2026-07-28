/**
 * Shared DOM helpers — extracted from duplicated implementations across
 * encode.ts, studio.ts, upload.ts, browse.ts, and simple-player.ts.
 *
 * Contains pure DOM utilities that don't belong in a specific page module:
 * - `formatSize()` — human-readable byte sizes (B, KB, MB)
 * - `setupDropZone()` — drag-and-drop zone boilerplate (dragDepth counter,
 *   class toggling, preventDefault on all 4 events)
 */

// ── formatSize ───────────────────────────────────────────────────────────

/** Format a byte count as a human-readable string (B, KB, or MB).
 *  Identical implementation duplicated in encode.ts, studio.ts, and
 *  upload.ts before extraction. */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

// ── setupDropZone ─────────────────────────────────────────────────────────

/** Options for {@link setupDropZone}. */
export interface DropZoneOptions {
  /** Called when files are dropped on the zone. `files` may be null or
   *  empty (e.g. the user dropped non-file content). */
  onDrop: (files: FileList | null) => void;
  /** CSS class toggled on the zone element while a drag is active.
   *  Default: `"drag-active"`. */
  activeClass?: string;
}

/**
 * Set up drag-and-drop event handlers on a DOM element.
 *
 * Handles the boilerplate shared by encode.ts, upload.ts, browse.ts, and
 * simple-player.ts: dragDepth counter, preventDefault on all four drag
 * events, and `drag-active` / custom class toggling.
 *
 * Does **not** handle click-to-browse or file input change events — those
 * vary per page and are set up by the caller alongside this call.
 *
 * Usage:
 * ```ts
 * const zone = document.getElementById("drop-zone")!;
 * setupDropZone(zone, {
 *   onDrop: (files) => { if (files?.[0]) handleFile(files[0]); },
 * });
 * zone.addEventListener("click", () => fileInput.click());
 * ```
 *
 * For full-page drop (simple-player.ts), pass `document.body` as the
 * element and `"drag-over"` as the active class:
 * ```ts
 * setupDropZone(document.body, {
 *   onDrop: (files) => { /* handle *\/ },
 *   activeClass: "drag-over",
 * });
 * ```
 */
export function setupDropZone(zoneEl: HTMLElement, options: DropZoneOptions): void {
  const activeClass = options.activeClass ?? "drag-active";
  let dragDepth = 0;

  zoneEl.addEventListener("dragenter", (e) => {
    e.preventDefault();
    dragDepth++;
    zoneEl.classList.add(activeClass);
  });

  zoneEl.addEventListener("dragover", (e) => e.preventDefault());

  zoneEl.addEventListener("dragleave", () => {
    dragDepth--;
    if (dragDepth <= 0) {
      dragDepth = 0;
      zoneEl.classList.remove(activeClass);
    }
  });

  zoneEl.addEventListener("drop", (e) => {
    e.preventDefault();
    dragDepth = 0;
    zoneEl.classList.remove(activeClass);
    options.onDrop(e.dataTransfer?.files ?? null);
  });
}
