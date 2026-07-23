#!/usr/bin/env python3
"""Look up demoscene metadata from AVI filenames using the Pouët API.

For each input file (or all .avi files in a directory), extracts the
production name from the filename, queries the Pouët API, caches the
result, and writes a metadata JSON file.

Filename parsing rules:
  - Strip .avi extension
  - Strip trailing _NNN / _NNNN capture-session number
  - Replace hyphens with spaces
  - Title-case each word (preserving numeric-only names like "1337")

Usage:
    scripts/lookup-metadata.py [--cache-dir DIR] [--output-dir DIR]
                               [--ttl DAYS] [--dry-run] [--verbose] [--interactive]
                               <avi-file-or-dir> [<avi-file-or-dir> ...]

Examples:
    # Look up a single file
    scripts/lookup-metadata.py avi-raw/1337.avi

    # Look up all files in avi-raw/ with interactive selection
    scripts/lookup-metadata.py --interactive avi-raw/

    # Dry-run: show what would be looked up without calling the API
    scripts/lookup-metadata.py --dry-run avi-raw/
"""

from __future__ import annotations

import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# ── Constants ──────────────────────────────────────────────────────────────

POUET_SEARCH_URL = "https://api.pouet.net/v1/search/prod/"
POUET_PROD_URL = "https://api.pouet.net/v1/prod/"
DEFAULT_CACHE_DIR = Path.home() / ".cache" / "zmbc-metadata"
DEFAULT_CACHE_TTL_DAYS = 7
REQUEST_DELAY_SECONDS = 0.5  # Be polite to the API
USER_AGENT = "zmbc-metadata-lookup/1.0 (demoscene capture tool)"
METADATA_VERSION = 1  # Schema version for output JSON

# Capture-session suffix pattern: _NN or _NNN or _NNNN at end of stem
CAPTURE_SUFFIX_RE = re.compile(r"_(0?\d{1,4})$")

# ── Helpers ────────────────────────────────────────────────────────────────


def extract_production_name(filename: str) -> str:
    """Extract the demoscene production name from an AVI filename.

    >>> extract_production_name("astral_001.avi")
    'Astral'
    >>> extract_production_name("1337.avi")
    '1337'
    >>> extract_production_name("the-wild-bunch.avi")
    'The Wild Bunch'
    >>> extract_production_name("women_007.avi")
    'Women'
    """
    stem = os.path.splitext(os.path.basename(filename))[0]

    # Strip trailing capture-session number (e.g. _001, _07, _1234)
    match = CAPTURE_SUFFIX_RE.search(stem)
    if match:
        stem = stem[: match.start()]

    # Replace hyphens with spaces
    name = stem.replace("-", " ").replace("_", " ").strip()

    # If the name is purely numeric (e.g. "1337"), return as-is
    if name.isdigit():
        return name

    # Title-case: "the wild bunch" → "The Wild Bunch"
    return name.title()


def name_similarity(a: str, b: str) -> float:
    """Compute a similarity score between two strings (0.0 = no match).

    Uses a simple algorithm: case-insensitive equality, substring match,
    and Levenshtein distance as fallback.
    """
    a_lower = a.lower().strip()
    b_lower = b.lower().strip()

    if a_lower == b_lower:
        return 1.0
    if a_lower in b_lower or b_lower in a_lower:
        # Scale by length ratio: a short string matching a much
        # longer one is less confident (e.g. 'Flt' in 'FLT Logo'
        # should not score 0.8, but rather ~0.3).
        longer = max(len(a_lower), len(b_lower))
        shorter = min(len(a_lower), len(b_lower))
        if longer > 0:
            return 0.8 * (shorter / longer)
        return 0.8
    # Levenshtein-based similarity
    distance = levenshtein(a_lower, b_lower)
    max_len = max(len(a_lower), len(b_lower))
    if max_len == 0:
        return 1.0
    return 1.0 - (distance / max_len)


def levenshtein(s1: str, s2: str) -> int:
    """Compute the Levenshtein edit distance between two strings."""
    if len(s1) < len(s2):
        return levenshtein(s2, s1)
    if len(s2) == 0:
        return len(s1)
    prev_row = list(range(len(s2) + 1))
    for i, c1 in enumerate(s1):
        curr_row = [i + 1]
        for j, c2 in enumerate(s2):
            cost = 0 if c1 == c2 else 1
            curr_row.append(
                min(
                    prev_row[j + 1] + 1,  # deletion
                    curr_row[j] + 1,       # insertion
                    prev_row[j] + cost,    # substitution
                )
            )
        prev_row = curr_row
    return prev_row[-1]


def fetch_json(url: str, params: dict[str, str] | None = None) -> dict[str, Any] | None:
    """Fetch a JSON response from a URL with optional query parameters."""
    if params:
        qs = urllib.parse.urlencode(params)
        full_url = f"{url}?{qs}"
    else:
        full_url = url
    req = urllib.request.Request(full_url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except (urllib.error.URLError, urllib.error.HTTPError, json.JSONDecodeError, OSError) as exc:
        print(f"  [WARN] API request failed for {full_url}: {exc}", file=sys.stderr)
        return None


# ── Pouët API ──────────────────────────────────────────────────────────────


def _search_single(name: str) -> tuple[dict[str, Any] | None, float]:
    """Single Pouët search query.

    Returns (metadata_or_None, best_score). best_score is 0.0 when no
    acceptable result is found (or API fails). The caller can use the
    score to decide whether to fall back to alternative name parses.
    """
    data = fetch_json(POUET_SEARCH_URL, {"q": name})
    if not data or not data.get("success"):
        return None, 0.0

    results = data.get("results")
    if not results:
        return None, 0.0

    # Score results by name similarity
    scored: list[tuple[float, dict[str, Any]]] = []
    for prod_id, prod in results.items():
        prod_name: str = prod.get("name", "")
        score = name_similarity(name, prod_name)
        scored.append((score, prod))

    if not scored:
        return None, 0.0

    # Sort by score descending, then by type preference
    scored.sort(key=lambda x: (-x[0], _type_priority(x[1].get("type", ""))))

    best_score, best = scored[0]
    if best_score < 0.3:
        return None, 0.0

    return _simplify_production(best), best_score


def _search_candidates(name: str, max_results: int = 10) -> list[tuple[dict[str, Any], float]]:
    """Search Pouët and return ALL candidates scoring above threshold.

    Returns a list of (metadata, score) sorted by descending score.
    Used by interactive mode to present the user with choices.
    """
    data = fetch_json(POUET_SEARCH_URL, {"q": name})
    if not data or not data.get("success"):
        return []

    results = data.get("results")
    if not results:
        return []

    scored: list[tuple[float, dict[str, Any]]] = []
    for prod_id, prod in results.items():
        prod_name: str = prod.get("name", "")
        score = name_similarity(name, prod_name)
        if score >= 0.3:
            scored.append((score, prod))

    if not scored:
        return []

    scored.sort(key=lambda x: (-x[0], _type_priority(x[1].get("type", ""))))

    return [(_simplify_production(p), s) for s, p in scored[:max_results]]


def _raw_to_display(raw: str) -> str:
    """Convert a raw stem segment to a display name (hyphen→space, title-case).

    Does NOT strip capture suffixes — this is a pure separator-to-space
    conversion for generating 'full raw' candidates.
    """
    s = raw.replace("-", " ").replace("_", " ").strip()
    if not s:
        return ""
    if s.isdigit():
        return s
    return s.title()


def _clean_name(raw: str) -> str:
    """Convert a raw underscore/hyphen-separated string to a display name.

    Strips trailing capture-suffix numbers, replaces separators with spaces,
    and title-cases (preserving pure-numeric names).
    """
    s = raw
    m = CAPTURE_SUFFIX_RE.search(s)
    if m:
        s = s[: m.start()]
    s = s.replace("-", " ").replace("_", " ").strip()
    if not s:
        return ""
    if s.isdigit():
        return s
    return s.title()


def _generate_fallback_names(stem: str) -> list[str]:
    """Generate candidate production names from a raw filename stem.

    Handles convention `<prefix>_<production_name>[_<capture_num>]`.
    Returns candidates ordered by likelihood, deduplicated.
    """
    candidates: list[str] = []
    seen: set[str] = set()

    def _add(name: str) -> None:
        if name and name not in seen:
            seen.add(name)
            candidates.append(name)

    _add(_raw_to_display(stem))
    _add(_clean_name(stem))

    parts = stem.split("_")
    if len(parts) >= 3:
        inner = "_".join(parts[1:])
        _add(_raw_to_display(inner))
        _add(_clean_name(inner))
    elif len(parts) == 2:
        _, second = parts
        _add(_raw_to_display(second))
        _add(_clean_name(second))

    return candidates


def _best_display_name(stem: str, parsed_name: str, metadata: dict[str, Any]) -> str:
    """Pick the fallback-candidate display name closest to the matched title."""
    match_title = metadata.get("title", "").lower()
    if not match_title:
        return parsed_name
    candidates = _generate_fallback_names(stem)
    best_name = parsed_name
    best_sim = name_similarity(parsed_name, metadata.get("title", ""))
    for fb in candidates:
        sim = name_similarity(fb, metadata.get("title", ""))
        if sim > best_sim:
            best_sim = sim
            best_name = fb
    return best_name


def search_pouet(production_name: str, stem: str = "") -> dict[str, Any] | None:
    """Search Pouët for a production, with fallback to alternative name parses.

    First searches with the primary `production_name`. If the match score
    is below 0.7 (not a strong match) and a `stem` is provided, generates
    alternative parses and retries. Returns the best result found.
    """
    meta, score = _search_single(production_name)
    if meta is not None and score >= 0.7:
        return meta

    if not stem:
        return meta

    candidates = _generate_fallback_names(stem)
    for fallback in candidates:
        if fallback == production_name:
            continue
        time.sleep(REQUEST_DELAY_SECONDS)
        fb_meta, fb_score = _search_single(fallback)
        if fb_meta is not None and (meta is None or fb_score > score):
            meta, score = fb_meta, fb_score
            if score >= 0.7:
                return meta

    return meta


def _type_priority(prod_type: str) -> int:
    """Prefer certain production types when scoring ambiguous results."""
    preferences = {
        "demo": 0,
        "64k": 1,
        "128k": 2,
        "4k": 3,
        "256b": 4,
        "intro": 5,
        "invitation": 6,
        "music": 7,
        "bbstro": 8,
        "c64demo": 9,
    }
    return preferences.get(prod_type, 99)


def _simplify_production(prod: dict[str, Any]) -> dict[str, Any]:
    """Extract a simplified metadata dict from a full Pouët production object."""
    groups = [g["name"] for g in prod.get("groups", []) if g.get("name")]
    platforms = [
        p["name"]
        for p in (prod.get("platforms") or {}).values()
        if isinstance(p, dict) and p.get("name")
    ]
    return {
        "title": prod.get("name", ""),
        "pouet_id": int(prod["id"]) if str(prod.get("id", "0")).isdigit() else 0,
        "type": prod.get("type", ""),
        "release_date": prod.get("releaseDate", ""),
        "added_date": prod.get("addedDate", ""),
        "groups": groups,
        "author": groups[0] if groups else None,
        "platforms": platforms,
        "download": prod.get("download", ""),
        "vote_avg": prod.get("voteavg", 0),
    }


# ── Interactive selection ──────────────────────────────────────────────────


def _interactive_select(
    filename: str,
    stem: str,
    production_name: str,
    candidates: list[tuple[dict[str, Any], float]],
    verbose: bool = False,
) -> tuple[dict[str, Any] | None, str | None]:
    """Present an interactive menu for the user to choose the correct production.

    Args:
        filename: Display name of the file being looked up.
        stem: Raw filename stem (for fallback name generation).
        production_name: Parsed production name from filename.
        candidates: List of (metadata, score) from Pouët search.
        verbose: Show extra options like custom name entry.

    Returns:
        (selected_metadata, selected_display_name).
        selected_display_name is the production title the user chose.
        Both are None when user skips.
    """
    print(f"\n{'=' * 60}")
    print(f"  File: {filename}")
    print(f"  Parsed name: {production_name}")
    total = len(candidates)
    if total > 0:
        best_title = candidates[0][0].get("title", "?")
        print(f"  Best auto-match: {best_title}  (score: {candidates[0][1]:.2f})")
    print(f"{'=' * 60}")

    if not candidates:
        print("  (no candidates from Pouët — enter a name manually)")
        while True:
            raw = input("  Production name (or 's' to skip): ").strip()
            if raw.lower() == "s":
                return None, None
            if raw:
                return None, raw
        return None, None

    for i, (meta, score) in enumerate(candidates, 1):
        title = meta.get("title", "?")
        author = meta.get("author") or "?"
        date = (meta.get("release_date") or "?")[:10]
        ptype = meta.get("type", "?")
        print(f"    {i:2d}. {title}")
        print(f"       by {author} ({date}) [{ptype}]  (score: {score:.2f})")

    print(f"    {'─' * 56}")
    print(f"    Enter number (1-{total}), or:")
    if verbose:
        print(f"    c = enter a custom name")
    print(f"    s = skip (no match)")
    print(f"    q = quit")

    while True:
        try:
            choice = input("  > ").strip().lower()
        except (EOFError, KeyboardInterrupt):
            print()
            print("  Quitting...")
            sys.exit(1)

        if choice == "q":
            print("  Quitting...")
            sys.exit(0)

        if choice == "s":
            return None, None

        if verbose and choice == "c":
            custom = input("  Enter production name: ").strip()
            if custom:
                return None, custom
            continue

        try:
            idx = int(choice)
            if 1 <= idx <= total:
                selected_meta = candidates[idx - 1][0]
                display = selected_meta.get("title", production_name)
                return selected_meta, display
        except ValueError:
            pass

        print(f"  Invalid choice. Enter 1-{total}, 's' to skip, or 'q' to quit.")


# ── Cache ──────────────────────────────────────────────────────────────────


class MetadataCache:
    """Persistent JSON cache for Pouët API results.

    Cache file: <cache_dir>/metadata-cache.json
    Each entry indexed by the original filename stem (e.g. "astral_001").
    Supports a ``user_selected`` flag to distinguish auto-matched vs
    user-confirmed entries.
    """

    def __init__(self, cache_dir: str | Path, ttl_days: int = DEFAULT_CACHE_TTL_DAYS):
        self.path = Path(cache_dir) / "metadata-cache.json"
        self.ttl_seconds = ttl_days * 86400
        self._data: dict[str, Any] = {}
        self._dirty = False
        self._load()

    def _load(self) -> None:
        if self.path.exists():
            try:
                with open(self.path) as f:
                    self._data = json.load(f)
            except (json.JSONDecodeError, IOError):
                self._data = {}

    def _save(self) -> None:
        if not self._dirty:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path, "w") as f:
            json.dump(self._data, f, indent=2, sort_keys=True)
        self._dirty = False

    def get(self, filename_stem: str) -> dict[str, Any] | None:
        """Return cached metadata for a filename stem, or None if stale/missing."""
        entry = self._data.get(filename_stem)
        if not entry:
            return None
        cached_at = entry.get("cached_at", 0)
        if time.time() - cached_at > self.ttl_seconds:
            del self._data[filename_stem]
            self._dirty = True
            return None
        return entry.get("metadata")

    def put(
        self, filename_stem: str, metadata: dict[str, Any], user_selected: bool = False
    ) -> None:
        """Store metadata in the cache.

        Args:
            filename_stem: The cache key (from the filename).
            metadata: The metadata dict to store.
            user_selected: Whether the user explicitly confirmed this entry.
        """
        self._data[filename_stem] = {
            "metadata": metadata,
            "cached_at": time.time(),
            "schema_version": METADATA_VERSION,
            "user_selected": user_selected,
        }
        self._dirty = True
        self._save()

    def is_user_selected(self, filename_stem: str) -> bool:
        """Return True if the cached entry was explicitly confirmed by the user."""
        entry = self._data.get(filename_stem)
        if not entry:
            return False
        return bool(entry.get("user_selected"))

    def list_entries(self) -> list[tuple[str, float]]:
        """List all cache entries: (filename_stem, cached_at_epoch)."""
        return [
            (stem, entry["cached_at"])
            for stem, entry in self._data.items()
            if "cached_at" in entry
        ]

    def clear(self) -> None:
        """Clear the cache entirely."""
        self._data = {}
        self._dirty = True
        if self.path.exists():
            self.path.unlink()

    @property
    def path_str(self) -> str:
        return str(self.path)


# ── Output ─────────────────────────────────────────────────────────────────


def write_metadata_file(
    output_dir: str | Path,
    filename: str,
    production_name: str,
    metadata: dict[str, Any] | None,
    cached: bool,
    user_selected: bool,
    lookup_time: str,
) -> Path:
    """Write per-file metadata JSON and return the path."""
    output_dir_p = Path(output_dir)
    output_dir_p.mkdir(parents=True, exist_ok=True)

    stem = os.path.splitext(os.path.basename(filename))[0]
    out_path = output_dir_p / f"{stem}.metadata.json"

    payload: dict[str, Any] = {
        "filename": os.path.basename(filename),
        "production_name": production_name,
        "metadata": metadata,
        "cached": cached,
        "user_selected": user_selected,
        "lookup_time": lookup_time,
        "schema_version": METADATA_VERSION,
    }

    with open(out_path, "w") as f:
        json.dump(payload, f, indent=2, sort_keys=False)

    return out_path


def format_duration(seconds: float) -> str:
    """Format seconds as a human-readable duration."""
    if seconds < 1:
        return f"{seconds * 1000:.0f}ms"
    if seconds < 60:
        return f"{seconds:.1f}s"
    return f"{seconds / 60:.1f}m"


# ── Main ───────────────────────────────────────────────────────────────────


def _now_iso() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def run_lookup(
    cache: MetadataCache,
    filename: str,
    dry_run: bool = False,
    verbose: bool = False,
    interactive: bool = False,
) -> dict[str, Any]:
    """Run a single-file metadata lookup.

    Returns a dict with keys: filename, production_name, metadata,
    cached, user_selected.
    """
    stem = os.path.splitext(os.path.basename(filename))[0]
    production_name = extract_production_name(filename)

    if verbose:
        print(f"  stem: {stem!r} → production: {production_name!r}")

    # Check cache
    cached_meta = cache.get(stem)
    if cached_meta is not None:
        user_selected = cache.is_user_selected(stem)

        # In interactive mode, re-ask for non-user-confirmed cache hits
        if interactive and not user_selected:
            if verbose:
                print(f"  [cache HIT (no user confirmation)] {stem} — re-asking")
            # Fall through to interactive selection below
        else:
            if not cached_meta.get("_no_match"):
                display_name = _best_display_name(stem, production_name, cached_meta)
            else:
                display_name = production_name
            if verbose:
                tag = " (user confirmed)" if user_selected else ""
                if cached_meta.get("_no_match"):
                    print(f"  [cache HIT (no-match){tag}] {stem}")
                else:
                    print(f"  [cache HIT{tag}] {stem}")
            return {
                "filename": os.path.basename(filename),
                "production_name": display_name,
                "metadata": cached_meta if not cached_meta.get("_no_match") else None,
                "cached": True,
                "user_selected": user_selected,
            }

    if interactive and not dry_run:
        return _run_interactive_lookup(cache, stem, filename, production_name, verbose)

    if verbose and cached_meta is None:
        print(f"  [cache MISS] {stem}")

    # Non-interactive path (auto-match logic)
    if dry_run:
        return {
            "filename": os.path.basename(filename),
            "production_name": production_name,
            "metadata": None,
            "cached": False,
            "user_selected": False,
        }

    time.sleep(REQUEST_DELAY_SECONDS)

    t0 = time.time()
    metadata = search_pouet(production_name, stem=stem)
    elapsed = time.time() - t0

    if metadata:
        cache.put(stem, metadata, user_selected=False)
        if verbose:
            print(f"  [API OK] {stem} → {metadata['title']!r} ({format_duration(elapsed)})")
    else:
        cache.put(stem, {"_no_match": True, "production_name": production_name}, user_selected=False)
        if verbose:
            print(f"  [API NO MATCH] {stem} ({format_duration(elapsed)})")

    display_name = production_name
    if metadata:
        display_name = _best_display_name(stem, production_name, metadata)

    return {
        "filename": os.path.basename(filename),
        "production_name": display_name,
        "metadata": metadata,
        "cached": False,
        "user_selected": False,
    }


def _run_interactive_lookup(
    cache: MetadataCache,
    stem: str,
    filename: str,
    production_name: str,
    verbose: bool,
) -> dict[str, Any]:
    """Run a single-file lookup with interactive user selection.

    Fetches all candidates from Pouët (via the primary name and fallbacks),
    then presents them to the user for selection. Stores the choice in
    cache with ``user_selected=True``.
    """
    basename = os.path.basename(filename)

    if verbose:
        print(f"  [interactive] {basename} — fetching candidates")

    # Fetch candidates for the primary name
    all_candidates: list[tuple[dict[str, Any], float]] = []

    time.sleep(REQUEST_DELAY_SECONDS)
    primary_candidates = _search_candidates(production_name)
    seen_pouet_ids: set[int] = set()
    for meta, score in primary_candidates:
        pid = meta.get("pouet_id", 0)
        if pid and pid not in seen_pouet_ids:
            seen_pouet_ids.add(pid)
            all_candidates.append((meta, score))

    # Also try fallback names (prefix stripped, etc.)
    fallback_names = _generate_fallback_names(stem)
    for fb_name in fallback_names:
        if fb_name == production_name:
            continue  # already tried
        time.sleep(REQUEST_DELAY_SECONDS)
        fb_candidates = _search_candidates(fb_name)
        for meta, score in fb_candidates:
            pid = meta.get("pouet_id", 0)
            if pid and pid not in seen_pouet_ids:
                seen_pouet_ids.add(pid)
                # Boost score slightly since this came from a fallback parse
                all_candidates.append((meta, score + 0.05))

    # Sort final list
    all_candidates.sort(key=lambda x: (-x[1], _type_priority(x[0].get("type", ""))))

    if verbose and all_candidates:
        print(f"  [interactive] {len(all_candidates)} unique candidates from Pouët")

    # If no candidates at all, let user enter manually
    if not all_candidates:
        print(f"\n  No candidates found for {basename}")
        sel_meta, sel_name = _interactive_select(
            basename, stem, production_name, [], verbose=verbose
        )
        if sel_meta or sel_name:
            # Custom name entered — store as no-match with display name
            no_match_meta = {
                "_no_match": True,
                "production_name": sel_name or production_name,
                "user_custom_name": sel_name or production_name,
            }
            cache.put(stem, no_match_meta, user_selected=True)
            if verbose:
                print(f"  [stored custom name] {stem} → {sel_name}")
            return {
                "filename": basename,
                "production_name": sel_name or production_name,
                "metadata": None,
                "cached": False,
                "user_selected": True,
            }
        else:
            # User skipped
            nm = {"_no_match": True, "production_name": production_name}
            cache.put(stem, nm, user_selected=True)
            if verbose:
                print(f"  [stored skip] {stem}")
            return {
                "filename": basename,
                "production_name": production_name,
                "metadata": None,
                "cached": False,
                "user_selected": True,
            }

    # Show interactive menu
    sel_meta, sel_name = _interactive_select(
        basename, stem, production_name, all_candidates, verbose=verbose
    )

    if sel_meta:
        # User selected a production
        cache.put(stem, sel_meta, user_selected=True)
        display_name = sel_name or sel_meta.get("title", production_name)
        if verbose:
            print(f"  [user selected] {stem} → {display_name}")
        return {
            "filename": basename,
            "production_name": display_name,
            "metadata": sel_meta,
            "cached": False,
            "user_selected": True,
        }
    elif sel_name:
        # Custom name
        nm = {"_no_match": True, "production_name": sel_name, "user_custom_name": sel_name}
        cache.put(stem, nm, user_selected=True)
        if verbose:
            print(f"  [user custom name] {stem} → {sel_name}")
        return {
            "filename": basename,
            "production_name": sel_name,
            "metadata": None,
            "cached": False,
            "user_selected": True,
        }
    else:
        # User skipped
        nm = {"_no_match": True, "production_name": production_name}
        cache.put(stem, nm, user_selected=True)
        if verbose:
            print(f"  [user skipped] {stem}")
        return {
            "filename": basename,
            "production_name": production_name,
            "metadata": None,
            "cached": False,
            "user_selected": True,
        }


def print_summary(results: list[dict[str, Any]], elapsed: float) -> None:
    """Print a human-readable summary table of lookup results."""
    print()
    print("Metadata Lookup Results")
    print("=" * 72)

    found = 0
    cached_hits = 0
    user_confirmed = 0
    no_match = 0

    for r in results:
        name = r["production_name"]
        meta = r["metadata"]
        cached = r["cached"]
        user_sel = r.get("user_selected", False)
        filename = r["filename"]

        if meta:
            found += 1
            if cached:
                cached_hits += 1
            if user_sel:
                user_confirmed += 1
            author = meta.get("author") or meta.get("groups", [None])[0] or "?"
            date = meta.get("release_date", "")[:10] if meta.get("release_date") else "?"
            icon = "📦" if cached else "🌐"
            sel_tag = " ✓" if user_sel else ""
            print(
                f"  {icon}{sel_tag} {filename:<30s}  {name:<22s}  "
                f"by {author:<20s}  ({date})"
            )
        elif meta is None and not cached:
            no_match += 1
            print(f"  ❌ {filename:<30s}  {name:<22s}  NO MATCH FOUND")
        else:
            no_match += 1
            tag = " (user skipped)" if user_sel else ""
            print(f"  ⚠️  {filename:<30s}  {name:<22s}  (cached as no match{tag})")

    print("=" * 72)
    parts = [f"Total: {len(results)}", f"Found: {found}"]
    if cached_hits:
        parts.append(f"cache hits: {cached_hits}")
    if user_confirmed:
        parts.append(f"user confirmed: {user_confirmed}")
    parts.append(f"No match: {no_match}")
    parts.append(f"Time: {format_duration(elapsed)}")
    print("  | ".join(parts))
    print()


def main() -> int:
    import argparse

    parser = argparse.ArgumentParser(
        description="Look up demoscene metadata from AVI filenames using the Pouët API.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument(
        "inputs",
        nargs="*",
        default=[],
        help="One or more .avi files or directories containing .avi files",
    )
    parser.add_argument(
        "--cache-dir",
        default=str(DEFAULT_CACHE_DIR),
        help=f"Cache directory (default: {DEFAULT_CACHE_DIR})",
    )
    parser.add_argument(
        "--output-dir",
        default=None,
        help="Output directory for per-file metadata JSON (default: same directory as each AVI)",
    )
    parser.add_argument(
        "--ttl",
        type=int,
        default=DEFAULT_CACHE_TTL_DAYS,
        help=f"Cache TTL in days (default: {DEFAULT_CACHE_TTL_DAYS})",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Parse filenames and show what would be looked up, but skip API calls",
    )
    parser.add_argument(
        "--verbose",
        "-v",
        action="store_true",
        help="Show detailed progress for each file",
    )
    parser.add_argument(
        "--interactive",
        "-i",
        action="store_true",
        help="Interactive mode: show candidate list and let user choose for each file",
    )
    parser.add_argument(
        "--clear-cache",
        action="store_true",
        help="Clear the metadata cache and exit",
    )

    args = parser.parse_args()

    cache = MetadataCache(args.cache_dir, ttl_days=args.ttl)

    if args.clear_cache:
        cache.clear()
        print(f"Cache cleared: {cache.path_str}")
        return 0

    if args.verbose:
        print(f"Cache: {cache.path_str}")
        entries = cache.list_entries()
        if entries:
            print(f"  {len(entries)} cached entries")

    # Collect AVI files from inputs
    avi_files: list[str] = []
    for inp in args.inputs:
        p = Path(inp)
        if p.is_file():
            if p.suffix.lower() == ".avi":
                avi_files.append(str(p.resolve()))
            else:
                print(f"[WARN] Skipping non-AVI file: {p}", file=sys.stderr)
        elif p.is_dir():
            found = sorted(p.glob("*.avi")) + sorted(p.glob("*.AVI"))
            for f in found:
                avi_files.append(str(f.resolve()))
            if not found:
                print(f"[WARN] No .avi files found in {p}", file=sys.stderr)
        else:
            print(f"[WARN] Not found: {p}", file=sys.stderr)

    if not avi_files:
        print("No .avi files to process.", file=sys.stderr)
        return 1

    if args.verbose:
        print(f"Found {len(avi_files)} .avi file(s)")
        print()

    if args.dry_run:
        print("DRY RUN — no API calls will be made")
        print()

    t0 = time.time()
    results: list[dict[str, Any]] = []
    for i, avi_path in enumerate(avi_files):
        output_dir = args.output_dir or str(Path(avi_path).parent)
        if args.verbose or args.dry_run:
            print(f"[{i + 1}/{len(avi_files)}] {os.path.basename(avi_path)}")

        result = run_lookup(
            cache,
            avi_path,
            dry_run=args.dry_run,
            verbose=args.verbose,
            interactive=args.interactive,
        )
        results.append(result)

        if not args.dry_run:
            production_name = result["production_name"]
            out_path = write_metadata_file(
                output_dir=output_dir,
                filename=avi_path,
                production_name=production_name,
                metadata=result["metadata"],
                cached=result["cached"],
                user_selected=result.get("user_selected", False),
                lookup_time=_now_iso(),
            )
            if args.verbose:
                status = "cached" if result["cached"] else "from API"
                meta_status = (
                    result["metadata"]["title"]
                    if result["metadata"]
                    else "NO MATCH"
                )
                print(f"    wrote {out_path.name} ({status}: {meta_status})")

    elapsed = time.time() - t0

    if not args.dry_run:
        print_summary(results, elapsed)
    else:
        print()
        print("DRY RUN complete — would process", len(avi_files), "file(s)")
        for r in results:
            print(f"  {r['filename']:<30s} → {r['production_name']}")
        print()

    return 0


if __name__ == "__main__":
    sys.exit(main())
