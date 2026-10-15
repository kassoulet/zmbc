/**
 * Unit tests for `src/media-base.ts`.
 *
 * Two deployment topologies must both keep working:
 *   - same-origin (reverse proxy / dev server) — the media base is empty and
 *     every path stays relative, exactly as before the indirection existed;
 *   - cross-origin (static host + object store) — paths resolve against an
 *     absolute base.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, afterEach } from "vitest";

import {
  linkBase,
  MANIFEST_PATH,
  mediaBase,
  resolveLinkUrl,
  resolveMediaUrl,
  s3UploadToken,
  uploadBucket,
  uploadEndpoint,
  objectKeyFromUrl,
} from "../src/media-base";

/** Clear every runtime global so each test starts from the build-time default. */
afterEach(() => {
  delete window.ZMBC_MEDIA_BASE_URL;
  delete window.ZMBC_CDN_BASE_URL;
  delete window.ZMBC_S3_UPLOAD_URL;
  delete window.ZMBC_S3_UPLOAD_BUCKET;
  delete window.ZMBC_S3_UPLOAD_TOKEN;
});

// ═══════════════════════════════════════════════════════════════════
describe("mediaBase", () => {
  it("is empty when nothing is configured (same-origin default)", () => {
    expect(mediaBase()).toBe("");
  });

  it("reads the runtime window global", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    expect(mediaBase()).toBe("https://media.example.org");
  });

  it("strips trailing slashes so joins never double up", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org///";
    expect(mediaBase()).toBe("https://media.example.org");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("MANIFEST_PATH", () => {
  it("is the catalog object key under the media prefix", () => {
    // The manifest is a bucket object just like the media, so it lives at
    // the same key the catalog pipeline writes ({S3_OBJECT_KEY_PREFIX}
    // manifest.json). Fixed const — every deployment reads the same key.
    expect(MANIFEST_PATH).toBe("lowres-stream/manifest.json");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("resolveMediaUrl", () => {
  it("passes paths through unchanged when no base is set", () => {
    expect(resolveMediaUrl("/lowres-stream/demo.zmbc")).toBe(
      "/lowres-stream/demo.zmbc",
    );
    expect(resolveMediaUrl("./manifest.json")).toBe("./manifest.json");
  });

  it("joins the base and the path with exactly one slash", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    expect(resolveMediaUrl("/lowres-stream/demo.zmbc")).toBe(
      "https://media.example.org/lowres-stream/demo.zmbc",
    );
  });

  it("tolerates a trailing slash on the base and a missing one on the path", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org/";
    expect(resolveMediaUrl("lowres-stream/demo.zmbc")).toBe(
      "https://media.example.org/lowres-stream/demo.zmbc",
    );
  });

  it("supports a base that includes a path prefix (path-style S3)", () => {
    window.ZMBC_MEDIA_BASE_URL = "http://localhost:9000/media.example.org";
    expect(resolveMediaUrl("/lowres-stream/demo.zmbc")).toBe(
      "http://localhost:9000/media.example.org/lowres-stream/demo.zmbc",
    );
  });

  it("leaves already-absolute URLs untouched", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    expect(resolveMediaUrl("https://elsewhere.example/a.zmbc")).toBe(
      "https://elsewhere.example/a.zmbc",
    );
    expect(resolveMediaUrl("//cdn.example/a.zmbc")).toBe("//cdn.example/a.zmbc");
    expect(resolveMediaUrl("data:application/json,{}")).toBe(
      "data:application/json,{}",
    );
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("linkBase", () => {
  it("falls back to the media base when no CDN base is configured", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    expect(linkBase()).toBe("https://media.example.org");
    expect(resolveLinkUrl("/lowres-stream/demo.zmbc")).toBe(
      "https://media.example.org/lowres-stream/demo.zmbc",
    );
  });

  it("prefers an explicit CDN base over the media base", () => {
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    window.ZMBC_CDN_BASE_URL = "https://cdn.example.org";
    expect(linkBase()).toBe("https://cdn.example.org");
  });

  it("is empty when neither is configured", () => {
    expect(linkBase()).toBe("");
    expect(resolveLinkUrl("/lowres-stream/demo.zmbc")).toBe(
      "/lowres-stream/demo.zmbc",
    );
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("upload configuration", () => {
  it("is empty when unset", () => {
    expect(uploadEndpoint()).toBe("");
    expect(uploadBucket()).toBe("");
  });

  it("reads the runtime window globals", () => {
    // Regression guard: these used to be read as `window.ZMBC_S3_UPLOAD_URL`
    // directly, which Vite's `define` text-substituted with the build-time
    // literal — making runtime injection a silent no-op.
    window.ZMBC_S3_UPLOAD_URL = "/__test_upload";
    window.ZMBC_S3_UPLOAD_BUCKET = "upload.example.org";
    expect(uploadEndpoint()).toBe("/__test_upload");
    expect(uploadBucket()).toBe("upload.example.org");
  });

  it("exposes the relay token only as a runtime value", () => {
    // No build-time counterpart exists on purpose: the public bundle must
    // never carry the relay's shared secret (see s3UploadToken).
    expect(s3UploadToken()).toBe("");
    window.ZMBC_S3_UPLOAD_TOKEN = "  dev-presign-token  ";
    expect(s3UploadToken()).toBe("dev-presign-token");
  });
});

describe("objectKeyFromUrl", () => {
  it("keeps the per-user path of an uploaded video", () => {
    expect(
      objectKeyFromUrl("https://media.lowres.stream/lowres-stream/u/user_a/b85-13_37.zmbc"),
    ).toBe("lowres-stream/u/user_a/b85-13_37.zmbc");
  });
  it("decodes the path and tolerates a base with its own path", () => {
    expect(objectKeyFromUrl("https://cdn.example/bucket/lowres-stream/a%20b.zmbc")).toBe(
      "lowres-stream/a b.zmbc",
    );
  });
  it("falls back to the prefix + basename for a foreign URL", () => {
    expect(objectKeyFromUrl("https://x.example/other/demo.zmbc")).toBe("lowres-stream/demo.zmbc");
  });
});
