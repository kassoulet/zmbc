/**
 * @vitest-environment jsdom
 *
 * Unit tests for the studio editor identity in `src/auth.ts`:
 * `configuredStudioEditor()` (build-time `ZMBC_STUDIO_EDITOR`, injected by
 * Vite's `define` — absent in plain vitest, so the runtime path returns
 * null), `parseStudioEditor()` (the JSON parser, exercised directly), and
 * `autoLoginStudioEditor()` (auto-login mints a session only when an
 * editor is configured).
 *
 * In plain vitest the `__ZMBC_STUDIO_EDITOR__` define is not substituted,
 * so `configuredStudioEditor()` exercises the unset path (every deployment
 * except the studio install); `parseStudioEditor` covers the set path.
 */

import { describe, it, expect } from "vitest";

import {
  autoLoginStudioEditor,
  configuredStudioEditor,
  parseStudioEditor,
} from "../src/auth";

// ═══════════════════════════════════════════════════════════════════
describe("configuredStudioEditor (build-time config)", () => {
  it("returns null when the define is absent (non-studio deployments)", () => {
    // Plain vitest never substitutes __ZMBC_STUDIO_EDITOR__, so this is
    // the unset path every deployment except the studio install hits.
    expect(configuredStudioEditor()).toBeNull();
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("parseStudioEditor (ZMBC_STUDIO_EDITOR JSON)", () => {
  it("parses a full identity", () => {
    const editor = parseStudioEditor(
      '{"id":"29","name":"SceneID user 29","username":"29"}',
    );
    expect(editor).toEqual({
      id: "29",
      name: "SceneID user 29",
      username: "29",
      email: "",
      avatar: "🎮",
    });
  });

  it("defaults name/username from the id when omitted", () => {
    const editor = parseStudioEditor('{"id":"29"}');
    expect(editor).toEqual({
      id: "29",
      name: "SceneID user 29",
      username: "29",
      email: "",
      avatar: "🎮",
    });
  });

  it("coerces a numeric id to a string", () => {
    const editor = parseStudioEditor('{"id":29}');
    expect(editor?.id).toBe("29");
  });

  it("returns null for empty, invalid JSON, or a missing id", () => {
    expect(parseStudioEditor("")).toBeNull();
    expect(parseStudioEditor("not-json")).toBeNull();
    expect(parseStudioEditor("{}")).toBeNull();
    expect(parseStudioEditor('{"name":"no id"}')).toBeNull();
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("autoLoginStudioEditor (studio install auto-login)", () => {
  it("is a no-op (false) when no editor is configured", async () => {
    // Build-time config absent in plain vitest → no session minted.
    expect(await autoLoginStudioEditor()).toBe(false);
    expect(sessionStorage.getItem("zmbc-auth-token")).toBeNull();
  });

  it("swallows Web Crypto failures instead of throwing (plain-HTTP origins)", async () => {
    // A studio install served over plain HTTP on a LAN host has no
    // crypto.subtle (secure context only). Auto-login must not crash the
    // studio — it returns false and editing still works via the no-op gate.
    const original = crypto.subtle;
    Object.defineProperty(crypto, "subtle", {
      configurable: true,
      get: () => undefined,
    });
    try {
      await expect(autoLoginStudioEditor()).resolves.toBe(false);
    } finally {
      Object.defineProperty(crypto, "subtle", {
        configurable: true,
        get: () => original,
      });
    }
  });
});
