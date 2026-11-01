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

declare global {
  interface Window {
    /** Runtime mount path, e.g. "/zmbc" — wins over the build-time base. */
    ZMBC_BASE?: string;
  }
}

// Build-time base, injected by Vite's `define` (see `BASE` in vite.config.ts).
declare const __ZMBC_BASE__: string;

/**
 * The path this build is mounted at, without a trailing slash: "" at a domain
 * root, "/zmbc" for a deployment served from a subpath.
 *
 * A relative build base (`./`, the GitHub Pages landing build) carries no
 * prefix of its own — the browser resolves it against wherever the page was
 * served — so it yields "" here; a subpath deployment should build with an
 * absolute `ZMBC_BASE`, or set `window.ZMBC_BASE` at serve time (runtime wins,
 * like every other setting).
 */
export function routeBase(): string {
  const buildTime = typeof __ZMBC_BASE__ === "string" ? __ZMBC_BASE__ : "";
  const raw = window.ZMBC_BASE || buildTime;
  if (!raw.startsWith("/")) return "";
  return raw.replace(/\/+$/, "");
}

/** `pathname` with the mount prefix removed, ready to match a route. */
export function routePath(pathname: string): string {
  const base = routeBase();
  if (!base) return pathname || "/";
  if (pathname === base) return "/";
  if (pathname.startsWith(`${base}/`)) return pathname.slice(base.length);
  return pathname || "/";
}

/** An app route as a URL in this deployment: `routeHref("/admin")`. */
export function routeHref(path: string): string {
  return `${routeBase()}${path}`;
}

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
    window.history.pushState({}, "", routeHref(path));
    this.emit();
  }

  /** Replace current history entry (no back-entry). */
  replace(path: string): void {
    window.history.replaceState({}, "", routeHref(path));
    this.emit();
  }

  private async emit(): Promise<void> {
    // A subpath deployment serves `/zmbc/admin-video`; the route table is
    // written against the app's own paths, so strip the mount prefix first.
    const path = routePath(window.location.pathname || "/");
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


