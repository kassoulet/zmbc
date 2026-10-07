"""Regression tests for the Pouët search-response parsing and config loading.

Runs with plain pytest-free assertions so any python with the service deps
works. No network: `urllib.request.urlopen` is stubbed with recorded response
bodies. Run:

    ../.venv/bin/python test_pouet.py
"""

from __future__ import annotations

import io
import json
import sys
import tempfile
import urllib.request
from contextlib import contextmanager
from pathlib import Path

import app


class T:
    """Tiny assertion helper so the file runs without pytest."""

    failures = 0

    @staticmethod
    def eq(a, b, msg=""):
        if a != b:
            T.fail(f"{msg}: expected {b!r}, got {a!r}")

    @staticmethod
    def ok(a, msg=""):
        if not a:
            T.fail(f"{msg}: expected truthy, got {a!r}")

    @staticmethod
    def fail(msg):
        T.failures += 1
        print(f"  FAIL: {msg}")

    @staticmethod
    def summary():
        if T.failures:
            print(f"\n{T.failures} assertion(s) failed")
            sys.exit(1)
        print("\nall assertions passed")


@contextmanager
def stub_urlopen(payload):
    """Serve `payload` (a dict) as the next urlopen response body."""

    class _Resp(io.BytesIO):
        def __enter__(self):
            return self

        def __exit__(self, *a):
            self.close()
            return False

    original = urllib.request.urlopen
    urllib.request.urlopen = lambda *a, **k: _Resp(json.dumps(payload).encode())
    try:
        yield
    finally:
        urllib.request.urlopen = original


# A trimmed but shape-accurate capture of
# https://api.pouet.net/v1/search/prod/?q=andropolis (recorded 2026-09-04).
# Note `results` is an OBJECT KEYED BY PROD ID, not an array, and `platforms`
# is itself keyed by platform id — parsing `results` as a list is what broke
# every metadata job.
def _prod(pid, name, ptype="demo", vote="0.9554"):
    return {
        "id": pid,
        "name": name,
        "type": ptype,
        "groups": [{"id": "561", "name": "Booze Design", "acronym": "BD"}],
        "platforms": {"76": {"name": "Commodore 64", "slug": "commodore64"}},
        "voteavg": vote,
        "placings": [{"party": {"id": "74", "name": "Little Computer People"},
                      "compo": "c64demo", "ranking": "1"}],
    }


POUET_DICT_RESPONSE = {
    "success": True,
    "results": {
        "49954": _prod("49954", "Andropolis"),
        "12345": _prod("12345", "Andropolis 2", ptype="intro"),
    },
}

# The array shape, kept working defensively: the API's contract is evidently
# not pinned, so the parser must not depend on either shape exclusively.
POUET_LIST_RESPONSE = {
    "success": True,
    "results": [_prod("49954", "Andropolis")],
}


def test_search_parses_dict_shaped_results():
    """The live API's dict-of-prods shape must yield candidates, not raise."""
    with stub_urlopen(POUET_DICT_RESPONSE):
        got = app._search_pouet_api("Andropolis")
    T.ok(got, "dict-shaped results should produce candidates")
    T.eq(len(got), 2, "both prods parsed")
    for score, meta in got:
        T.ok(isinstance(score, float), "first tuple element is the score")
        T.ok(isinstance(meta, dict), "second tuple element is the meta dict")
    names = sorted(meta.get("title") or meta.get("name") for _s, meta in got)
    T.eq(names, ["Andropolis", "Andropolis 2"], "both names parsed")


def test_search_parses_list_shaped_results():
    """The array shape keeps working."""
    with stub_urlopen(POUET_LIST_RESPONSE):
        got = app._search_pouet_api("Andropolis")
    T.ok(got, "list-shaped results should produce candidates")
    meta = got[0][1]
    T.eq(meta.get("title") or meta.get("name"), "Andropolis",
         "prod parsed from list shape")


def test_search_survives_unexpected_shape():
    """Junk entries are skipped rather than raising AttributeError."""
    with stub_urlopen({"success": True, "results": ["nonsense", 42, None]}):
        got = app._search_pouet_api("Andropolis")
    T.eq(got, [], "unparseable entries yield no candidates and no exception")


def test_fetch_candidates_end_to_end():
    """The entry point the metadata worker calls must return usable candidates.

    This is the test that catches the (score, meta) tuple order: _search_pouet_api
    returns (score, meta), so a caller unpacking `meta, score` gets a float where
    it expects a dict and raises on the next .get().
    """
    with stub_urlopen(POUET_DICT_RESPONSE):
        got = app._fetch_pouet_candidates("andropolis", "Andropolis")
    T.ok(got, "candidates returned")
    first = got[0]
    T.ok(isinstance(first, dict), "candidate is a dict")
    T.ok(isinstance(first.get("meta"), dict), "candidate.meta is the prod dict")
    T.ok(isinstance(first.get("score"), float), "candidate.score is a float")


def test_load_config_warns_on_missing_explicit_path():
    """An explicitly-supplied config path that does not exist must not be
    silently ignored — that is what let the up.sh path bug survive."""
    with tempfile.TemporaryDirectory() as td:
        missing = str(Path(td) / "nope.yaml")
        cfg = app.load_config(missing)
        T.ok(cfg, "config still falls back to defaults")
        T.ok(
            getattr(app, "_last_config_warning", None),
            "a missing explicit config path should record a warning",
        )


def test_load_config_quiet_when_path_exists():
    """No warning for a config that loads normally."""
    with tempfile.TemporaryDirectory() as td:
        p = Path(td) / "config.yaml"
        p.write_text("mkv_workers: 3\n")
        app._last_config_warning = None
        cfg = app.load_config(str(p))
        T.eq(cfg.get("mkv_workers"), 3, "value read from the file")
        T.eq(getattr(app, "_last_config_warning", None), None, "no warning expected")


def test_simplify_production_sanitizes_non_finite_voteavg():
    """Non-finite voteavg values (like 'nan' or 'inf') must be converted to 0.0."""
    p_nan = _prod("111", "NaN Test", vote="nan")
    meta_nan = app._simplify_production(p_nan)
    T.eq(meta_nan.get("vote_avg"), 0.0, "nan converted to 0.0")
    T.eq(meta_nan.get("popularity"), 0.0, "nan popularity converted to 0.0")

    p_inf = _prod("222", "Inf Test", vote="inf")
    meta_inf = app._simplify_production(p_inf)
    T.eq(meta_inf.get("vote_avg"), 0.0, "inf converted to 0.0")
    T.eq(meta_inf.get("popularity"), 0.0, "inf popularity converted to 0.0")


if __name__ == "__main__":
    for fn in (
        test_search_parses_dict_shaped_results,
        test_search_parses_list_shaped_results,
        test_search_survives_unexpected_shape,
        test_fetch_candidates_end_to_end,
        test_load_config_warns_on_missing_explicit_path,
        test_load_config_quiet_when_path_exists,
        test_simplify_production_sanitizes_non_finite_voteavg,
    ):
        print(f"- {fn.__name__}")
        fn()
    T.summary()
