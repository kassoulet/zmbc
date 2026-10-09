/**
 * F3 guard suite (OPUS.md 2026-09-28): the Content-Security-Policy built by
 * `scripts/csp.mjs` must stay consistent across its three delivery
 * mechanisms, and every inline `<script>` in index.html must be covered by a
 * hash pin — a build of the SPA fails otherwise (buildCsp recomputes the
 * hashes), but these tests keep the static literals in `_headers` and the
 * prod nginx config honest.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import { buildCsp, cspFromEnv, inlineScriptHashes } from "../scripts/csp.mjs";

const pkgRoot = join(dirname(fileURLToPath(import.meta.url)), "..");

describe("CSP construction (F3)", () => {
  it("pins every inline script in index.html by SHA-256 hash", () => {
    const html = readFileSync(join(pkgRoot, "index.html"), "utf8");
    const inlineBodies = [...html.matchAll(/<script>([\s\S]*?)<\/script>/g)].map(
      (m) => m[1],
    );
    const hashes = inlineScriptHashes();
    expect(hashes.length).toBe(inlineBodies.length);
    for (const hash of hashes) {
      expect(hash).toMatch(/^'sha256-[A-Za-z0-9+/]{43}='$/);
    }
  });

  it("keeps the hardening directives that matter", () => {
    const policy = buildCsp([]);
    for (const directive of [
      "default-src 'self'",
      "object-src 'none'",
      "base-uri 'none'",
      "frame-ancestors 'self'",
    ]) {
      expect(policy).toContain(directive);
    }
    // wasm-unsafe-eval, never plain unsafe-eval for scripts.
    expect(policy).toContain("script-src 'self' 'wasm-unsafe-eval'");
    expect(policy).not.toMatch(/script-src[^;]*'unsafe-eval'/);
  });

  it("never allows inline scripts by keyword or nonce (F-E)", () => {
    // Cloudflare JS detections inject an unhashable inline loader; the
    // decision is to leave it blocked rather than reopen script-src.
    for (const policy of [buildCsp([]), cspFromEnv({ ZMBC_TURNSTILE_SITE_KEY: "0x4AAA" })]) {
      const scriptSrc = policy.match(/script-src ([^;]*)/)?.[1] ?? "";
      expect(scriptSrc).not.toContain("'unsafe-inline'");
      expect(scriptSrc).not.toContain("'nonce-");
      expect(scriptSrc).not.toContain("'strict-dynamic'");
      // Cloudflare's same-origin endpoints (/cdn-cgi/challenge-platform/
      // scripts, /cdn-cgi/rum beacon reports) are covered by 'self'.
      expect(scriptSrc.split(" ")).toContain("'self'");
      expect(policy).toMatch(/connect-src 'self'/);
      expect(scriptSrc).toContain("https://static.cloudflareinsights.com");
    }
  });

  it("routes ZMBC_CSP_EXTRA_SOURCES into img/media/connect only", () => {
    const policy = cspFromEnv({
      ZMBC_CSP_EXTRA_SOURCES: "https://media.example.com  https://api.example.com",
    });
    expect(policy).toContain("img-src 'self' data: blob: https://media.example.com https://api.example.com");
    expect(policy).toContain("media-src 'self' blob: https://media.example.com https://api.example.com");
    expect(policy).toContain("connect-src 'self' blob: wasm: https://api.pouet.net https://media.example.com https://api.example.com");
    // Must NOT widen script/style.
    expect(policy).not.toMatch(/script-src[^;]*example\.com/);
    expect(policy).not.toMatch(/style-src[^;]*example\.com/);
  });

  it("allows the origins of the configured base URLs", () => {
    const policy = cspFromEnv({
      ZMBC_CSP_EXTRA_SOURCES: "https://api.example.com",
      ZMBC_API_BASE_URL: "https://api.example.com/v1",
      ZMBC_MEDIA_BASE_URL: "https://media.example.com/lowres-stream/",
      ZMBC_CDN_BASE_URL: "",
    });
    expect(policy).toContain(
      "connect-src 'self' blob: wasm: https://api.pouet.net https://api.example.com https://media.example.com;",
    );
  });

  it("allows Turnstile's script and frame only when a site key is set (S4)", () => {
    const off = cspFromEnv({});
    expect(off).not.toContain("challenges.cloudflare.com");
    const on = cspFromEnv({ ZMBC_TURNSTILE_SITE_KEY: "0x4AAA" });
    expect(on).toMatch(/script-src [^;]* https:\/\/challenges\.cloudflare\.com(;|$)/);
    expect(on).toContain("frame-src 'self' https://challenges.cloudflare.com");
    expect(on).not.toMatch(/connect-src[^;]*challenges/);
  });

  it("matches the literal policy shipped in public/_headers", () => {
    const headers = readFileSync(join(pkgRoot, "public/_headers"), "utf8");
    const shipped = headers.match(/^  Content-Security-Policy: (.+)$/m)?.[1];
    expect(shipped).toBeDefined();
    expect(shipped?.trim()).toBe(buildCsp([]));
  });

  it("matches the literal policy in the prod nginx config", () => {
    const nginx = readFileSync(
      join(pkgRoot, "..", "..", "examples/self-host/prod/nginx.conf"),
      "utf8",
    );
    const shipped = nginx.match(/add_header Content-Security-Policy "([^"]+)"/)?.[1];
    expect(shipped).toBeDefined();
    expect(shipped).toBe(buildCsp([]));
  });
});
