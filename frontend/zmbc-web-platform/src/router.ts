/**
 * Minimal history-based router for the static browse/watch site.
 *
 * Routes are clean URLs, e.g.:
 *   /                 -> browse view
 *   /watch?v=...      -> watch view
 *
 * Requires server-side rewrite (Cloudflare Pages _redirects) to serve index.html
 * for all routes.
 */

export type RouteHandler = (path: string, query: URLSearchParams) => void | Promise<void>;

class Router {
  private handlers: RouteHandler[] = [];

  constructor() {
    window.addEventListener("popstate", () => this.emit());
    // Handle initial load
    queueMicrotask(() => this.emit());
  }

  /** Register a callback for route changes. */
  onRoute(handler: RouteHandler): void {
    this.handlers.push(handler);
  }

  /** Navigate to a clean path (uses pushState). */
  navigate(path: string): void {
    window.history.pushState({}, "", path);
    this.emit();
  }

  /** Replace current history entry (no back-entry). */
  replace(path: string): void {
    window.history.replaceState({}, "", path);
    this.emit();
  }

  private async emit(): Promise<void> {
    const path = window.location.pathname || "/";
    const search = window.location.search;
    const query = new URLSearchParams(search);
    // Support both sync and async handlers by awaiting each.
    for (const h of this.handlers) {
      const result = h(path, query);
      if (result instanceof Promise) await result;
    }
  }
}

export const router = new Router();

let navSeq = 0;

/**
 * Mark the start of a navigation. The returned predicate stays true only until
 * the next navigation starts: a route handler checks it after every await (lazy
 * chunk, catalog lookup) so a slow, superseded navigation never renders over
 * the current view or registers a second cleanup hook.
 */
export function beginNavigation(): () => boolean {
  const seq = ++navSeq;
  return () => seq === navSeq;
}

/** Convenience helper exported for one-off navigation. */
export function navigate(path: string): void {
  router.navigate(path);
}

/** Replace current history entry without adding to back stack. */
export function replaceRoute(path: string): void {
  router.replace(path);
}


