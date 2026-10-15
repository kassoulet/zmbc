/**
 * Unit tests for `src/features.ts` — the deployment feature flags (CRT
 * effect, upload portal, studio editor).
 *
 * Every flag is an opt-OUT: the feature is ON by default and a deployment
 * disables it with a truthy value ("1" / "true" / "yes" / "on"). The
 * build-time value comes from Vite's `define` (absent in plain vitest, so
 * these tests exercise the runtime `window.ZMBC_DISABLE_*` path), and a
 * runtime value overrides the build-time one.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, afterEach } from "vitest";

import {
  isCrtEnabled,
  isLandingMode,
  isStudioEnabled,
  isUploadEnabled,
  isWorkerUploadEnabled,
} from "../src/features";

/** Clear every runtime global so each test starts from the enabled default. */
afterEach(() => {
  delete window.ZMBC_DISABLE_CRT;
  delete window.ZMBC_DISABLE_UPLOAD;
  delete window.ZMBC_DISABLE_STUDIO;
  delete window.ZMBC_DISABLE_WORKER_UPLOAD;
  delete window.ZMBC_LANDING;
});

// ═══════════════════════════════════════════════════════════════════
describe("feature flags default to enabled", () => {
  it("keeps every feature on when nothing is configured", () => {
    expect(isCrtEnabled()).toBe(true);
    expect(isUploadEnabled()).toBe(true);
    expect(isStudioEnabled()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("ZMBC_DISABLE_CRT (CRT-effect selector)", () => {
  it("disables the CRT selector for a truthy runtime value", () => {
    window.ZMBC_DISABLE_CRT = "1";
    expect(isCrtEnabled()).toBe(false);
  });

  it("accepts the full truthy vocabulary", () => {
    for (const v of ["1", "true", "TRUE", "yes", "on", " true "]) {
      window.ZMBC_DISABLE_CRT = v;
      expect(isCrtEnabled()).toBe(false);
    }
  });

  it("stays enabled for falsy or unknown values", () => {
    for (const v of ["", "0", "false", "maybe", "off"]) {
      window.ZMBC_DISABLE_CRT = v;
      expect(isCrtEnabled()).toBe(true);
    }
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("ZMBC_DISABLE_UPLOAD (upload portal)", () => {
  it("disables the upload portal for a truthy runtime value", () => {
    window.ZMBC_DISABLE_UPLOAD = "1";
    expect(isUploadEnabled()).toBe(false);
  });

  it("leaves the other flags untouched", () => {
    window.ZMBC_DISABLE_UPLOAD = "1";
    expect(isCrtEnabled()).toBe(true);
    expect(isStudioEnabled()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("ZMBC_DISABLE_STUDIO (studio editor)", () => {
  it("disables the studio editor for a truthy runtime value", () => {
    window.ZMBC_DISABLE_STUDIO = "1";
    expect(isStudioEnabled()).toBe(false);
  });

  it("leaves the other flags untouched", () => {
    window.ZMBC_DISABLE_STUDIO = "1";
    expect(isCrtEnabled()).toBe(true);
    expect(isUploadEnabled()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("ZMBC_LANDING (landing mode — GitHub Pages)", () => {
  it("is OFF by default (normal deployments show the browse gallery)", () => {
    expect(isLandingMode()).toBe(false);
  });

  it("turns ON for a truthy runtime value", () => {
    window.ZMBC_LANDING = "1";
    expect(isLandingMode()).toBe(true);
  });

  it("accepts the full truthy vocabulary", () => {
    for (const v of ["1", "true", "TRUE", "yes", "on", " true "]) {
      window.ZMBC_LANDING = v;
      expect(isLandingMode()).toBe(true);
    }
  });

  it("stays OFF for falsy or unknown values", () => {
    for (const v of ["", "0", "false", "maybe", "off"]) {
      window.ZMBC_LANDING = v;
      expect(isLandingMode()).toBe(false);
    }
  });

  it("does not affect the opt-out feature flags", () => {
    window.ZMBC_LANDING = "1";
    expect(isCrtEnabled()).toBe(true);
    expect(isUploadEnabled()).toBe(true);
    expect(isStudioEnabled()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════
// ═══════════════════════════════════════════════════════════════════
describe("ZMBC_DISABLE_WORKER_UPLOAD (upload transport)", () => {
  it("sends uploads to the Worker by default", () => {
    expect(isWorkerUploadEnabled()).toBe(true);
  });

  it("accepts the full truthy vocabulary", () => {
    for (const v of ["1", "true", "TRUE", "yes", "on", " true "]) {
      window.ZMBC_DISABLE_WORKER_UPLOAD = v;
      expect(isWorkerUploadEnabled()).toBe(false);
    }
  });

  it("stays on for falsy or unknown values", () => {
    for (const v of ["", "0", "false", "maybe", "off"]) {
      window.ZMBC_DISABLE_WORKER_UPLOAD = v;
      expect(isWorkerUploadEnabled()).toBe(true);
    }
  });

  it("does not disable the upload portal itself", () => {
    // The flag only picks the transport; `#/upload` stays reachable.
    window.ZMBC_DISABLE_WORKER_UPLOAD = "1";
    expect(isUploadEnabled()).toBe(true);
    expect(isWorkerUploadEnabled()).toBe(false);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("independent flag handling", () => {
  it("can disable several features at once", () => {
    window.ZMBC_DISABLE_CRT = "1";
    window.ZMBC_DISABLE_UPLOAD = "yes";
    expect(isCrtEnabled()).toBe(false);
    expect(isUploadEnabled()).toBe(false);
    expect(isStudioEnabled()).toBe(true);
  });

  it("re-enables a feature when the global is cleared", () => {
    window.ZMBC_DISABLE_CRT = "1";
    expect(isCrtEnabled()).toBe(false);
    delete window.ZMBC_DISABLE_CRT;
    expect(isCrtEnabled()).toBe(true);
  });
});
