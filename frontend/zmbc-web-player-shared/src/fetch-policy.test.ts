/**
 * @vitest-environment node
 *
 * Unit tests for the tunable streaming fetch policy (`fetch-policy.ts`):
 *   - defaults when nothing is configured
 *   - normalization clamps out-of-range / malformed values
 *   - URL query-param parsing (`gops`, `floor`, `cap`, with k/m suffixes)
 *   - resolveFetchPolicy layers saved preference under URL params
 */
import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";

import {
  gopBufferBudget,
  DEFAULT_FETCH_POLICY,
  normalizeFetchPolicy,
  parseFetchPolicyParams,
  resolveFetchPolicy,
} from "./fetch-policy";
import * as prefs from "./user-preferences";

describe("fetch policy defaults", () => {
  it("normalize(undefined) returns the defaults", () => {
    expect(normalizeFetchPolicy()).toEqual(DEFAULT_FETCH_POLICY);
    expect(normalizeFetchPolicy({})).toEqual(DEFAULT_FETCH_POLICY);
  });

  it("defaults keep the player's historical behavior: 2 GOPs, 1 MiB floor, 8 MiB cap", () => {
    expect(DEFAULT_FETCH_POLICY.minUndecodedGops).toBe(2);
    expect(DEFAULT_FETCH_POLICY.minBatchFetchSize).toBe(1024 * 1024);
    expect(DEFAULT_FETCH_POLICY.maxBatchFetchBytes).toBe(8 * 1024 * 1024);
  });
});

describe("normalizeFetchPolicy clamping", () => {
  it("fills missing fields from defaults", () => {
    expect(normalizeFetchPolicy({ minUndecodedGops: 4 })).toEqual({
      minUndecodedGops: 4,
      minBatchFetchSize: 1024 * 1024,
      maxBatchFetchBytes: 8 * 1024 * 1024,
    });
  });

  it("clamps GOP depth into [1, 16]", () => {
    expect(normalizeFetchPolicy({ minUndecodedGops: 0 }).minUndecodedGops).toBe(1);
    expect(normalizeFetchPolicy({ minUndecodedGops: -3 }).minUndecodedGops).toBe(1);
    expect(normalizeFetchPolicy({ minUndecodedGops: 99 }).minUndecodedGops).toBe(16);
    // non-numeric falls back to default
    expect(normalizeFetchPolicy({ minUndecodedGops: NaN }).minUndecodedGops).toBe(2);
  });

  it("clamps the floor into [1 KiB, cap]", () => {
    expect(normalizeFetchPolicy({ minBatchFetchSize: 64 }).minBatchFetchSize).toBe(1024);
    expect(normalizeFetchPolicy({ minBatchFetchSize: -100 }).minBatchFetchSize).toBe(1024);
    // floor never exceeds the cap
    const p = normalizeFetchPolicy({ minBatchFetchSize: 64 * 1024 * 1024 });
    expect(p.minBatchFetchSize).toBeLessThanOrEqual(p.maxBatchFetchBytes);
    expect(normalizeFetchPolicy({ minBatchFetchSize: NaN }).minBatchFetchSize).toBe(1024 * 1024);
  });

  it("clamps the cap into [floor, 64 MiB]", () => {
    // cap below the floor is raised to the floor
    const p = normalizeFetchPolicy({ minBatchFetchSize: 2 * 1024 * 1024, maxBatchFetchBytes: 1024 });
    expect(p.maxBatchFetchBytes).toBe(2 * 1024 * 1024);
    expect(normalizeFetchPolicy({ maxBatchFetchBytes: 128 * 1024 * 1024 }).maxBatchFetchBytes)
      .toBe(64 * 1024 * 1024);
  });
});

describe("parseFetchPolicyParams", () => {
  it("parses gops / floor / cap from query params", () => {
    const q = new URLSearchParams("gops=4&floor=256k&cap=4m");
    expect(parseFetchPolicyParams(q)).toEqual({
      minUndecodedGops: 4,
      minBatchFetchSize: 256 * 1024,
      maxBatchFetchBytes: 4 * 1024 * 1024,
    });
  });

  it("accepts plain-byte floor/cap values", () => {
    const q = new URLSearchParams("floor=1048576&cap=8388608");
    expect(parseFetchPolicyParams(q)).toEqual({
      minBatchFetchSize: 1024 * 1024,
      maxBatchFetchBytes: 8 * 1024 * 1024,
    });
  });

  it("drops malformed / out-of-range params", () => {
    expect(parseFetchPolicyParams(new URLSearchParams("gops=0"))).toEqual({});
    expect(parseFetchPolicyParams(new URLSearchParams("gops=abc"))).toEqual({});
    expect(parseFetchPolicyParams(new URLSearchParams("floor=banana"))).toEqual({});
    expect(parseFetchPolicyParams(new URLSearchParams("floor=12x"))).toEqual({});
    expect(parseFetchPolicyParams(null)).toEqual({});
    expect(parseFetchPolicyParams(new URLSearchParams(""))).toEqual({});
  });
});

describe("resolveFetchPolicy layering", () => {
  beforeEach(() => {
    vi.spyOn(prefs, "getFetchPolicy").mockReturnValue({});
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("URL params override saved preferences, which override defaults", () => {
    vi.spyOn(prefs, "getFetchPolicy").mockReturnValue({
      minUndecodedGops: 6,
      minBatchFetchSize: 512 * 1024,
    });
    const p = resolveFetchPolicy(new URLSearchParams("gops=4&floor=256k"));
    expect(p.minUndecodedGops).toBe(4); // URL wins over saved 6
    expect(p.minBatchFetchSize).toBe(256 * 1024); // URL wins over saved 512 KB
    expect(p.maxBatchFetchBytes).toBe(8 * 1024 * 1024); // untouched default
  });

  it("uses saved preferences when no URL params are present", () => {
    vi.spyOn(prefs, "getFetchPolicy").mockReturnValue({ minUndecodedGops: 8 });
    expect(resolveFetchPolicy(undefined).minUndecodedGops).toBe(8);
  });

  it("falls back to defaults with no saved prefs and no URL params", () => {
    expect(resolveFetchPolicy(undefined)).toEqual(DEFAULT_FETCH_POLICY);
  });
});

describe("gopBufferBudget", () => {
  const MiB = 1024 * 1024;
  const policy = normalizeFetchPolicy();
  const at = (sizes: number[]) => sizes.reduce<number[]>((a, s) => [...a, a[a.length - 1] + s], [0]);
  const entries = (sizes: number[]) => at(sizes).slice(0, -1).map((offset) => ({ offset }));

  it("keeps the 24 MiB floor for small GOPs", () => {
    const sizes = [1 * MiB, 1 * MiB, 1 * MiB];
    expect(gopBufferBudget(entries(sizes), at(sizes).pop()!, 0, policy)).toBe(24 * MiB);
  });

  it("holds depth+1 of the largest GOP (60 MB GOPs at depth 2)", () => {
    const sizes = [60 * MiB, 40 * MiB, 60 * MiB];
    expect(gopBufferBudget(entries(sizes), at(sizes).pop()!, 0, policy)).toBe(180 * MiB);
  });

  it("clamps to the 256 MiB ceiling", () => {
    const sizes = [200 * MiB, 200 * MiB];
    expect(gopBufferBudget(entries(sizes), at(sizes).pop()!, 0, policy)).toBe(256 * MiB);
  });
});
