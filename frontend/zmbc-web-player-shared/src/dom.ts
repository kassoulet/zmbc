/**
 * Escape a string for safe interpolation into HTML innerHTML.
 *
 * The browse and watch views render user-supplied strings (capture
 * titles, descriptions, error messages, tag lists) into innerHTML strings.
 * Always pipe user-controlled content through escapeHtml first to avoid
 * injection (§6.11 dedup target — was duplicated byte-for-byte in
 * zmbc-web-platform/src/watch.ts and zmbc-web-platform/src/browse.ts).
 */
export function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}
