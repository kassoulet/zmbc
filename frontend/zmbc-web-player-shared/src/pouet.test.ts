/**
 * @vitest-environment jsdom
 *
 * Unit tests for the shared Pouët lookup helpers — in particular the
 * `simplifyProduction` compo/rank extraction, which must read the
 * competition placement from the `placings[]` array (not the top-level
 * popularity `rank`).
 */
import { describe, it, expect } from "vitest";
import { simplifyProduction, nameSimilarity, levenshtein, PouetSearch } from "./pouet";

/** A production record shaped like the real Pouët API/dump response. */
function makeProd(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "62456",
    name: "Astral Blur",
    type: "demo",
    releaseDate: "1997-03-15",
    voteavg: "0.7383",
    groups: [{ id: "1", name: "The Black Lotus" }],
    platforms: { 65: { name: "BeOS" }, 67: { name: "MS-Dos" } },
    ...overrides,
  };
}

describe("simplifyProduction", () => {
  it("fills competition and rank from the placings[] array", () => {
    const meta = simplifyProduction(
      makeProd({
        placings: [
          {
            party: { id: "43", name: "The Gathering" },
            compo_name: "pc demo",
            ranking: "3",
            year: "1997",
          },
        ],
      }),
      62456,
    );

    expect(meta.compo).toBe("pc demo");
    expect(meta.ranked).toBe(3);
    expect(meta.release_party).toBe("The Gathering");
  });

  it("does not mistake the top-level popularity rank for the compo rank", () => {
    // `rank` at the top level is the site-wide popularity rank ("681").
    const meta = simplifyProduction(
      makeProd({ rank: "681", party_place: "3" }),
      62456,
    );
    expect(meta.ranked).toBe(3);
  });

  it("returns null compo/rank when there are no placings", () => {
    const meta = simplifyProduction(makeProd({}), 62456);
    expect(meta.compo).toBeNull();
    expect(meta.ranked).toBeNull();
    expect(meta.release_party).toBeNull();
  });

  it("uses the first placing for multi-party productions", () => {
    const meta = simplifyProduction(
      makeProd({
        placings: [
          { party: { name: "Assembly" }, compo_name: "pc 64k", ranking: "1" },
          { party: { name: "Alternative Party" }, compo_name: "wild compo", ranking: "2" },
        ],
      }),
      62456,
    );
    expect(meta.compo).toBe("pc 64k");
    expect(meta.ranked).toBe(1);
    expect(meta.release_party).toBe("Assembly");
  });

  it("coerces numeric ranking values", () => {
    const meta = simplifyProduction(
      makeProd({
        placings: [{ party: { name: "The Party" }, compo_name: "demo", ranking: 2 }],
      }),
      62456,
    );
    expect(meta.ranked).toBe(2);
    expect(meta.rank_status).toBeNull();
  });

  it("maps ranking code 97 (disqualified) to a status, not rank 97", () => {
    // pouët stores the compo result as a code in placings[].ranking /
    // party_place: 97 = disqualified (the site renders "ranked: disqualified").
    const meta = simplifyProduction(
      makeProd({
        placings: [
          { party: { name: "Assembly" }, compo_name: "pc demo", ranking: "97", year: "1997" },
        ],
        party_place: "97",
      }),
      296,
    );
    expect(meta.compo).toBe("pc demo");
    expect(meta.ranked).toBeNull();
    expect(meta.rank_status).toBe("disqualified");
  });

  it("maps ranking codes 98 and 99 to n/a and not shown", () => {
    const na = simplifyProduction(
      makeProd({ placings: [{ party: { name: "P" }, ranking: "98" }] }),
      1,
    );
    expect(na.ranked).toBeNull();
    expect(na.rank_status).toBe("n/a");

    const notShown = simplifyProduction(
      makeProd({ placings: [{ party: { name: "P" }, ranking: "99" }] }),
      2,
    );
    expect(notShown.ranked).toBeNull();
    expect(notShown.rank_status).toBe("not shown");
  });

  it("reads the ranking code from the top-level party_place fallback", () => {
    const meta = simplifyProduction(makeProd({ party_place: "97" }), 296);
    expect(meta.ranked).toBeNull();
    expect(meta.rank_status).toBe("disqualified");
  });

  it("coerces non-string API fields so rendering never throws (F-I)", () => {
    const meta = simplifyProduction(
      makeProd({
        name: 1337,
        type: { evil: true },
        releaseDate: ["1997"],
        voteavg: { x: 1 },
        groups: [{ name: 42 }, { name: { nested: 1 } }, null, "Plain"],
        platforms: "MS-Dos",
        placings: [{ party: { name: 7 }, compo_name: ["pc demo"], ranking: "3" }],
      }),
      1,
    );
    expect(meta.title).toBe("1337");
    expect(meta.type).toBe("");
    expect(meta.release_date).toBe("");
    expect(meta.vote_avg).toBe(0);
    expect(meta.groups).toEqual(["42", "Plain"]);
    expect(meta.author).toBe("42");
    expect(meta.platforms).toEqual([]);
    expect(meta.release_party).toBe("7");
    expect(meta.compo).toBeNull();
    expect(meta.ranked).toBe(3);
    expect(simplifyProduction(null, 2).title).toBe("");

    // The rendered candidate list must survive the coerced record.
    document.body.innerHTML = '<div id="pouet-results"></div>';
    const search = new PouetSearch();
    search.candidates = [{ meta, score: 1 }];
    expect(() => search.renderResults()).not.toThrow();
    expect(document.getElementById("pouet-results")?.textContent).toContain("1337");
  });
});

describe("nameSimilarity / levenshtein", () => {
  it("scores exact matches 1.0", () => {
    expect(nameSimilarity("Astral Blur", "Astral Blur")).toBe(1.0);
  });

  it("scores substring matches proportionally below exact", () => {
    // Substring hits score 0.8 × (shorter/longer): 6/11 ≈ 0.436 here.
    const s = nameSimilarity("Astral", "Astral Blur");
    expect(s).toBeGreaterThan(0.4);
    expect(s).toBeLessThan(0.8);
  });

  it("computes levenshtein distance", () => {
    expect(levenshtein("kitten", "sitting")).toBe(3);
    expect(levenshtein("same", "same")).toBe(0);
  });
});
