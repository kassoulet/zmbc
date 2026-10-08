/**
 * Shared Pouët.net production lookup module.
 *
 * Provides a `PouetSearch` class that manages search/fetch state,
 * renders results to the DOM, and calls a consumer-provided callback
 * when a candidate is applied. Also exports pure helper functions
 * (`nameSimilarity`, `levenshtein`, `simplifyProduction`) used by the
 * class internally.
 *
 * Both `studio.ts` and `upload.ts` now import from this single module
 * instead of duplicating ~250 lines of Pouët logic.
 *
 * DOM element IDs expected (same as studio.ts — safe because routes
 * are mutually exclusive):
 *   #pouet-search-input, #pouet-search-btn, #pouet-id-input,
 *   #pouet-id-fetch-btn, #pouet-status, #pouet-results
 */

import { TIMEOUT_POUET_API } from "./timeouts";
import { escapeHtml } from "./dom";

// ── Constants ──────────────────────────────────────────────────────────

const POUET_SEARCH_URL = "https://api.pouet.net/v1/search/prod/";
const POUET_PROD_URL = "https://api.pouet.net/v1/prod/";

// ── Types ──────────────────────────────────────────────────────────────

/** Competition-result status when the production did not get a numeric
 *  placement. pouët stores the compo result as a code in `placings[].ranking`
 *  (and `party_place`): 1–96 are real ranks, 97 = disqualified, 98 = not
 *  applicable, 99 = not shown. Mirrored from pouët's own source
 *  (`include_pouet/request-classes-prod.inc.php`: `$ranks[97] = "disqualified"`).
 *  Null when the production placed numerically. */
export type RankStatus = "disqualified" | "n/a" | "not shown" | null;

export interface PouetCandidateMeta {
  title: string;
  pouet_id: number;
  type: string;
  release_date: string;
  groups: string[];
  author: string | null;
  platforms: string[];
  release_party: string | null;
  compo: string | null;
  ranked: number | null;
  /** Compo-result status code ("disqualified" / "n/a" / "not shown"), when
   *  the production did not place numerically. Mutually exclusive with
   *  `ranked`. */
  rank_status: RankStatus;
  vote_avg: number;
  popularity: number;
}

export interface PouetCandidate {
  meta: PouetCandidateMeta;
  score: number;
}

// ── PouetSearch class ──────────────────────────────────────────────────

export class PouetSearch {
  candidates: PouetCandidate[] = [];
  searching = false;
  lastQuery = "";
  error: string | null = null;

  /** Callback invoked when the user clicks "Apply" on a candidate. */
  onApply: ((candidate: PouetCandidate) => void) | null;

  constructor(onApply?: (candidate: PouetCandidate) => void) {
    this.onApply = onApply ?? null;
  }

  // ── Search ──────────────────────────────────────────────────────────

  async search(query: string): Promise<void> {
    if (!query.trim()) return;

    this.searching = true;
    this.lastQuery = query;
    this.error = null;
    this._updateStatus("Searching…", "searching");

    try {
      const resp = await fetch(`${POUET_SEARCH_URL}?q=${encodeURIComponent(query)}`, {
        signal: AbortSignal.timeout(TIMEOUT_POUET_API),
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);

      const data = await resp.json();
      if (!data.success || !data.results) {
        this.candidates = [];
        this._updateStatus("No results found.", "empty");
        this.renderResults();
        return;
      }

      const scored: { meta: any; score: number }[] = [];
      for (const [prodId, prod] of Object.entries(data.results) as [string, any][]) {
        const prodName = str(prod?.name);
        const score = nameSimilarity(query, prodName);
        if (score >= 0.3) {
          scored.push({
            meta: simplifyProduction(prod, parseInt(prodId, 10)),
            score,
          });
        }
      }

      scored.sort((a, b) => b.score - a.score);

      this.candidates = scored;
      this._updateStatus(
        scored.length > 0
          ? `Found ${scored.length} candidate${scored.length !== 1 ? "s" : ""}`
          : "No close matches found.",
        scored.length > 0 ? "found" : "empty"
      );
      this.renderResults();
    } catch (e: any) {
      if (e.name === "TimeoutError") {
        this.error = "Search timed out. The Pouët API may not support browser CORS — try entering a Pouët ID directly.";
      } else if (e.message?.includes("Failed to fetch") || e.message?.includes("NetworkError")) {
        this.error = "Cannot reach Pouët API from the browser (CORS). Enter a Pouët ID manually, or we'll add a server proxy later.";
      } else {
        this.error = `Search failed: ${e.message}`;
      }
      this._updateStatus(this.error, "error");
      this.candidates = [];
      this.renderResults();
    } finally {
      this.searching = false;
    }
  }

  // ── Fetch by ID ─────────────────────────────────────────────────────

  async fetchById(id: number): Promise<void> {
    if (!id || id <= 0) return;

    this.searching = true;
    this.error = null;
    this._updateStatus(`Fetching Pouët #${id}…`, "searching");

    try {
      const resp = await fetch(`${POUET_PROD_URL}${id}/`, {
        signal: AbortSignal.timeout(TIMEOUT_POUET_API),
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);

      const data = await resp.json();
      if (!data.production) {
        this._updateStatus(`Production #${id} not found.`, "empty");
        return;
      }

      const simplified = simplifyProduction(data.production, id);
      this.candidates = [{ meta: simplified, score: 1.0 }];
      this._updateStatus(`Found: ${simplified.title}`, "found");
      this.renderResults();
    } catch (e: any) {
      if (e.name === "TimeoutError" || e.message?.includes("Failed to fetch")) {
        this.error = "Cannot reach Pouët API from the browser (CORS). Enter a Pouët ID manually, or we'll add a server proxy later.";
      } else {
        this.error = `Fetch failed: ${e.message}`;
      }
      this._updateStatus(this.error, "error");
    } finally {
      this.searching = false;
    }
  }

  // ── Render results ──────────────────────────────────────────────────

  renderResults(): void {
    const el = document.getElementById("pouet-results");
    if (!el) return;

    if (this.candidates.length === 0) {
      el.innerHTML = "";
      return;
    }

    el.innerHTML = this.candidates
      .map(
        (pc, idx) => `
    <div class="pouet-candidate" data-index="${idx}">
      <div class="pouet-candidate-header">
        <strong>${escapeHtml(pc.meta.title)}</strong>
        ${pc.meta.pouet_id ? `<span class="badge">#${pc.meta.pouet_id}</span>` : ""}
        <span class="pouet-score">${(pc.score * 100).toFixed(0)}% match</span>
      </div>
      <div class="pouet-candidate-details">
        by ${escapeHtml(pc.meta.author || "?")}
        ${pc.meta.release_date ? `(${escapeHtml(pc.meta.release_date.slice(0, 10))})` : ""}
        · <span class="type-badge type-${typeClass(pc.meta.type)}">${escapeHtml(pc.meta.type || "?")}</span>
        ${pc.meta.vote_avg ? `· ★ ${pc.meta.vote_avg.toFixed(1)} / 10` : ""}
      </div>
      ${pc.meta.groups?.length ? `<div class="pouet-candidate-meta">Group: ${escapeHtml(pc.meta.groups.join(", "))}</div>` : ""}
      ${pc.meta.platforms?.length ? `<div class="pouet-candidate-meta">Platform: ${escapeHtml(pc.meta.platforms.join(", "))}</div>` : ""}
      <button class="studio-btn studio-btn-small studio-btn-primary apply-pouet-btn" data-index="${idx}">
        Apply
      </button>
    </div>
  `
      )
      .join("");

    // Bind Apply buttons
    el.querySelectorAll(".apply-pouet-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const idx = parseInt((btn as HTMLElement).dataset.index || "0", 10);
        const candidate = this.candidates[idx];
        if (candidate && this.onApply) {
          this.onApply(candidate);
        }
      });
    });
  }

  // ── Internal status updater ─────────────────────────────────────────

  private _updateStatus(msg: string, type: string): void {
    const el = document.getElementById("pouet-status");
    if (!el) return;
    el.textContent = msg;
    el.className = `pouet-status pouet-status-${type}`;
    el.style.display = "block";
  }

  // ── Bind DOM events for search/fetch ────────────────────────────────

  /** Wire up Pouët search/fetch buttons and Enter-key handlers. */
  bindEvents(): void {
    const searchInput = document.getElementById("pouet-search-input") as HTMLInputElement | null;
    const searchBtn = document.getElementById("pouet-search-btn") as HTMLButtonElement | null;
    const idInput = document.getElementById("pouet-id-input") as HTMLInputElement | null;
    const idFetchBtn = document.getElementById("pouet-id-fetch-btn") as HTMLButtonElement | null;

    if (searchBtn && searchInput) {
      const doSearch = () => {
        const q = searchInput.value.trim();
        if (q) this.search(q);
      };
      searchBtn.addEventListener("click", doSearch);
      searchInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter") doSearch();
      });
    }

    if (idFetchBtn && idInput) {
      const doFetchId = () => {
        const id = parseInt(idInput.value, 10);
        if (id > 0) this.fetchById(id);
      };
      idFetchBtn.addEventListener("click", doFetchId);
      idInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter") doFetchId();
      });
    }
  }
}

// ── Pure helper functions ──────────────────────────────────────────────

/**
 * Compute a similarity score (0–1) between two production names.
 * Exact matches score 1.0; substring matches score up to 0.8;
 * otherwise uses Levenshtein distance.
 */
export function nameSimilarity(a: string, b: string): number {
  const aL = a.toLowerCase().trim();
  const bL = b.toLowerCase().trim();
  if (aL === bL) return 1.0;
  if (aL.includes(bL) || bL.includes(aL)) {
    const longer = Math.max(aL.length, bL.length);
    const shorter = Math.min(aL.length, bL.length);
    return longer > 0 ? 0.8 * (shorter / longer) : 0.8;
  }
  const distance = levenshtein(aL, bL);
  const maxLen = Math.max(aL.length, bL.length);
  return maxLen === 0 ? 1.0 : 1.0 - distance / maxLen;
}

/** Standard Levenshtein edit-distance implementation. */
export function levenshtein(s1: string, s2: string): number {
  if (s1.length < s2.length) return levenshtein(s2, s1);
  if (s2.length === 0) return s1.length;
  let prev = Array.from({ length: s2.length + 1 }, (_, i) => i);
  for (let i = 0; i < s1.length; i++) {
    const curr = [i + 1];
    for (let j = 0; j < s2.length; j++) {
      const cost = s1[i] === s2[j] ? 0 : 1;
      curr.push(Math.min(prev[j + 1] + 1, curr[j] + 1, prev[j] + cost));
    }
    prev = curr;
  }
  return prev[prev.length - 1];
}

/**
 * Coerce a Pouët API type string into a CSS-safe class suffix.
 *
 * `pc.meta.type` crosses a trust boundary (it comes straight off the
 * pouët.net API with no vocabulary validation), and it is interpolated
 * into an HTML `class` attribute. HTML-escaping it is NOT enough for an
 * attribute that is also a class — the value must be inert as a CSS
 * identifier. Anything outside [a-z0-9] collapses to "-" so the result
 * can never break out of the attribute; unknown types just lose their
 * badge colour (the `.type-unknown` CSS class is never applied).
 * See OPUS-REVIEW finding 1.
 */
function typeClass(type: string): string {
  const cleaned = type
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return cleaned || "unknown";
}

/**
 * Normalise a raw Pouët API production object into a consistent shape
 * with flat fields suitable for form population.
 */
export function simplifyProduction(prod: any, id: number): PouetCandidateMeta {
  // F-I: the API response is untrusted JSON. Every field is coerced to its
  // declared type here so renderResults / escapeHtml and the studio/upload
  // apply callbacks never see a number, object or array where a string is
  // expected (escapeHtml(non-string) throws).
  if (!prod || typeof prod !== "object") prod = {};
  const name = (v: any): string => (typeof v === "string" ? v : str(v?.name));
  const names = (list: unknown): string[] =>
    (Array.isArray(list) ? list : list && typeof list === "object" ? Object.values(list) : [])
      .map(name)
      .filter(Boolean);
  const groups = names(prod.groups);
  const platforms = names(prod.platforms);

  const rawVote = prod.voteavg;
  const vote = typeof rawVote === "number" ? rawVote : parseFloat(str(rawVote));
  const voteAvg = Number.isFinite(vote) ? vote : 0;

  // Competition placement lives in `placings[]` (one entry per party where
  // the production competed: party + compo_name + ranking). Top-level `rank`
  // is the site-wide popularity rank, NOT the compo rank — reading it here
  // is why compo/ranked were never filled.
  const placings = Array.isArray(prod.placings) ? prod.placings : [];
  const placing = placings[0] ?? {};

  const { ranked, rankStatus } = parseRanking(placing?.ranking ?? prod?.party_place);

  return {
    title: str(prod.name),
    pouet_id: id,
    type: str(prod.type),
    release_date: str(prod.releaseDate),
    groups,
    author: groups[0] || null,
    platforms,
    release_party: str(placing?.party?.name ?? prod.party?.name) || null,
    compo: str(placing?.compo_name ?? prod.compo?.name ?? prod.compo_name) || null,
    ranked,
    rank_status: rankStatus,
    vote_avg: voteAvg,
    popularity: voteAvg,
  };
}

/** A string or number API field as a string; anything else is "". */
function str(v: unknown): string {
  return typeof v === "string" ? v : typeof v === "number" && Number.isFinite(v) ? String(v) : "";
}

/**
 * Decode a pouët compo ranking value into a numeric rank and/or a result
 * status. pouët stores the placement as a code: 1–96 are real ranks, 97 =
 * "disqualified", 98 = "n/a", 99 = "not shown" (see `PouetPlacing::PrintRanking`
 * and the admin rank picker in pouët's source). Absent/blank values yield
 * `{ ranked: null, rankStatus: null }`. The site-wide popularity `rank` is
 * never a placement and is NOT read here.
 */
export function parseRanking(value: unknown): { ranked: number | null; rankStatus: RankStatus } {
  if (typeof value === "number") return parseRankingCode(value);
  if (typeof value === "string" && /^\d+$/.test(value.trim())) {
    return parseRankingCode(parseInt(value.trim(), 10));
  }
  return { ranked: null, rankStatus: null };
}

function parseRankingCode(code: number): { ranked: number | null; rankStatus: RankStatus } {
  if (code === 97) return { ranked: null, rankStatus: "disqualified" };
  if (code === 98) return { ranked: null, rankStatus: "n/a" };
  if (code === 99) return { ranked: null, rankStatus: "not shown" };
  return { ranked: Number.isFinite(code) ? code : null, rankStatus: null };
}


