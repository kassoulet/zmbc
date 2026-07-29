/**
 * @vitest-environment node
 *
 * Unit tests for the shared timeout constants.
 *
 * These tests pin each constant against accidental changes. If a timeout
 * value is adjusted, the test must be updated — ensuring the developer
 * consciously considers the impact on all callers.
 */
import { describe, expect, it } from "vitest";
import {
  TIMEOUT_CATALOG,
  TIMEOUT_META_SIDECAR,
  TIMEOUT_FILE_PROBE,
  TIMEOUT_S3_PRESIGNED,
  TIMEOUT_POUET_API,
} from "./timeouts";

describe("TIMEOUT_CATALOG", () => {
  it("is 10 seconds (10_000 ms)", () => {
    expect(TIMEOUT_CATALOG).toBe(10_000);
  });

  it("is a positive integer", () => {
    expect(Number.isInteger(TIMEOUT_CATALOG)).toBe(true);
    expect(TIMEOUT_CATALOG).toBeGreaterThan(0);
  });
});

describe("TIMEOUT_META_SIDECAR", () => {
  it("is 5 seconds (5_000 ms)", () => {
    expect(TIMEOUT_META_SIDECAR).toBe(5_000);
  });

  it("is a positive integer", () => {
    expect(Number.isInteger(TIMEOUT_META_SIDECAR)).toBe(true);
    expect(TIMEOUT_META_SIDECAR).toBeGreaterThan(0);
  });
});

describe("TIMEOUT_FILE_PROBE", () => {
  it("is 3 seconds (3_000 ms)", () => {
    expect(TIMEOUT_FILE_PROBE).toBe(3_000);
  });

  it("is a positive integer", () => {
    expect(Number.isInteger(TIMEOUT_FILE_PROBE)).toBe(true);
    expect(TIMEOUT_FILE_PROBE).toBeGreaterThan(0);
  });
});

describe("TIMEOUT_S3_PRESIGNED", () => {
  it("is 15 seconds (15_000 ms)", () => {
    expect(TIMEOUT_S3_PRESIGNED).toBe(15_000);
  });

  it("is a positive integer", () => {
    expect(Number.isInteger(TIMEOUT_S3_PRESIGNED)).toBe(true);
    expect(TIMEOUT_S3_PRESIGNED).toBeGreaterThan(0);
  });
});

describe("TIMEOUT_POUET_API", () => {
  it("is 15 seconds (15_000 ms)", () => {
    expect(TIMEOUT_POUET_API).toBe(15_000);
  });

  it("is a positive integer", () => {
    expect(Number.isInteger(TIMEOUT_POUET_API)).toBe(true);
    expect(TIMEOUT_POUET_API).toBeGreaterThan(0);
  });
});

describe("all timeouts", () => {
  it("are unique (no two share the same value accidentally)", () => {
    const values = [
      TIMEOUT_CATALOG,
      TIMEOUT_META_SIDECAR,
      TIMEOUT_FILE_PROBE,
      TIMEOUT_S3_PRESIGNED,
      TIMEOUT_POUET_API,
    ];
    const unique = new Set(values);
    // Expect 4 unique values from 5 constants — S3_PRESIGNED and POUET_API
    // intentionally share 15_000 (same duration, different services).
    expect(unique.size).toBe(4);
  });
});
