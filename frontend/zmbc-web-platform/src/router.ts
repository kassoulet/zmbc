/**
 * Minimal hash-based router for the static browse/watch site.
 *
 * Routes are expressed as URL hashes, e.g.:
 *   #/                 -> browse view
 *   #/watch?url=...    -> watch view
 *
 * Because the app is served as static files, hash routing avoids any
 * server-side rewrite requirements.
 */

export type RouteHandler = (path: string, query: URLSearchParams) => void | Promise<void>;

class Router {
  private handlers: RouteHandler[] = [];

  constructor() {
    window.addEventListener("hashchange", () => this.emit());
    // Emit the initial route on the next tick so callers can register first.
    queueMicrotask(() => this.emit());
  }

  /** Register a callback for route changes. */
  onRoute(handler: RouteHandler): void {
    this.handlers.push(handler);
  }

  /** Navigate to a hash path. */
  navigate(hash: string): void {
    window.location.hash = hash;
  }

  private async emit(): Promise<void> {
    const raw = window.location.hash.slice(1) || "/";
    const [path, search] = raw.split("?");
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
export function navigate(hash: string): void {
  router.navigate(hash);
}


