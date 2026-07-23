#!/usr/bin/env bats
#
# tests/scripts/zmbc-concat_print_help.bats — regression-test the
# `print_help()` output of `scripts/zmbc-concat.sh --help`.
#
# Specifically guards the `sed` invocation in `print_help()`
# against future over-/under-trim bugs (the recent
# `head -n -1` → `sed '$d'` → bare-sed sequence motivated this
# whole suite) and code/sign-character leakage past the
# comment-header boundary.
#
# Three invariants are pinned:
#
#   (1) the COUNT of `#`-prefixed comment lines in `--help` output
#       equals the COUNT of `#`-prefixed comment lines in the
#       source header — the CANONICAL regression pin for the
#       over-trim class.
#
#   (2) the TOTAL line count (including blank lines) of `--help`
#       equals the total line count of the source header — catches
#       future blank-line regressions (e.g., a trailing newline
#       leak from sed that would silently be masked by tests using
#       `grep '^#'`).
#
#   (3) every non-blank line in `--help` starts with `#` — a
#       structural assertion that catches sed-slung code or
#       boundary leakage without over-firing on legitimate
#       English mentions of common tokens (`while`, `command -v`,
#       etc.) the way per-token negative checks would.
#
# Sidebar checks lock idempotence, cross-platform portability
# (`head -n -1`-presence is forbidden, `print_help` does not pipe
# into a trailing `| sed`), and isolation (filesystem-inert +
# PATH-tolerant). Together they raise the gate so that future
# `print_help` refactors FAIL cleanly instead of slipping through
# review.
#
# All tests are pure-bash; no cargo / ffmpeg / ffprobe stubs are
# required because `--help` short-circuits the CLI parser before
# any environment checks (the orchestrator's `case "$1" in`
# clause fires `print_help; exit 0` immediately, and `set -euo
# pipefail` reports `$?` = 0 on its own).
#
# Run:
#   bats tests/scripts/zmbc-concat_print_help.bats

# ── Setup / teardown ──────────────────────────────────────────────

setup() {
    SCRIPT_DIR="${BATS_TEST_DIRNAME%/tests}/scripts"
    SCRIPT="${SCRIPT_DIR}/zmbc-concat.sh"
    [[ -r "$SCRIPT" ]] || skip "missing orchestrator: $SCRIPT"
    # NOTE: we intentionally do NOT source `_zmbc-concat-lib.sh`
    # here — none of the `--help` tests need any lib function
    # (spec_key / probe_spec / output_name are unused). Sourcing
    # the lib would add per-test overhead and false-positive skip
    # on missing lib.
}

teardown() {
    :
}

# ── Helpers: source-header introspection ──────────────────────────

# Count `#`-prefixed comment lines in source header — used by
# the canonical regression pin. Counts ONLY lines starting with
# `#` (NOT blank lines). Mirrors `bash $SCRIPT --help | grep -c '^#'`
# for symmetric counting.
source_header_comments() {
    awk '
        NR < 2 { next }
        /^[^#]/ { exit }
        /^#/ { n++ }
        END { print n+0 }
    ' "$SCRIPT"
}

# Capture the last `#`-prefixed comment line of the source
# header. Used by the first/last-line preservation tests.
source_header_last_comment() {
    awk '
        NR < 2 { next }
        /^[^#]/ { exit }
        /^#/ { last = $0 }
        END { print last }
    ' "$SCRIPT"
}

# Count ALL lines (including blanks) in source header — used by
# the total-line-count invariant. Catches future blank-line
# regressions that the `#`-count test would silently mask.
source_header_total_lines() {
    awk '
        NR < 2 { next }
        /^[^#]/ { exit }
        { n++ }
        END { print n+0 }
    ' "$SCRIPT"
}

# ── Status / sanity ───────────────────────────────────────────────

@test "print_help: --help exits 0" {
    run bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
}

@test "print_help: produces non-empty output with 'Usage:' marker" {
    # If the banner has no 'Usage:' marker, something in the sed
    # invocation went badly wrong (cropped, slurped past the
    # boundary, returned empty, etc.).
    run bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
    [ -n "$output" ]
    [[ "$output" == *"Usage:"* ]]
}

@test "print_help: -h and --help produce identical output" {
    # Both code paths in the case clause must funnel into the
    # same `print_help; exit 0` body.
    run bash "$SCRIPT" --help
    long_out="$output"
    run bash "$SCRIPT" -h
    short_out="$output"
    [ "$long_out" = "$short_out" ]
}

@test "print_help: mentions --multi-res and --loose-concat flags" {
    # The new concat-relaxation flags must be documented in the
    # banner so users discover them without reading source.
    run bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"--multi-res"* ]]
    [[ "$output" == *"--loose-concat"* ]]
}

# ── Count invariant (canonical regression pin) ────────────────────

@test "print_help: '#'-prefixed line count equals source comment-header count" {
    # The CANONICAL regression pin for over-/under-trim. If the
    # inner sed drops an extra comment line (over-trim, e.g.,
    # a stray `sed '$d'` is reintroduced) or adds spurious
    # content (under-trim, e.g., slurping past the boundary),
    # the two counts diverge and this test fails.
    #
    # NOTE: actual-side uses `awk` (always exits 0) instead of
    # `grep -c '^#'` (exits 1 on zero matches), so the pipeline
    # is robust against `set -o pipefail` (which some bats configs
    # inherit). Symmetric with the source-side `source_header_comments`
    # awk helper. Pipefail propagation would otherwise surface as
    # a misleading exit-1 instead of a clean "expected ≠ actual"
    # diagnostic on a hypothetical future zero-match regression.
    expected=$(source_header_comments)
    actual=$(bash "$SCRIPT" --help | awk '/^#/{n++} END{print n+0}')
    [ "$expected" -gt 0 ]
    [ "$actual" -eq "$expected" ] || {
        echo "expected (source header '#' lines): $expected"
        echo "actual   (--help '#' lines):       $actual"
        return 1
    }
}

@test "print_help: total line count equals source comment-header total" {
    # Catches future blank-line regressions that the `#`-count
    # pin would silently mask (e.g., a stray trailing `\n` added
    # by a future sed/pipeline refactor). Today both sides are
    # 41 (40 `#` + 1 blank between comment block and `set`).
    expected=$(source_header_total_lines)
    actual=$(bash "$SCRIPT" --help | wc -l)
    [ "$expected" -gt 0 ]
    [ "$actual" -eq "$expected" ] || {
        echo "expected (source header total lines): $expected"
        echo "actual   (--help total lines):       $actual"
        return 1
    }
}

# ── Boundary: --help does NOT include any script code ────────────

@test "print_help: excludes shebang '#!/usr/bin/env bash'" {
    # Line 1 must never leak into the banner — sed's address
    # range starts at line 2 by construction.
    run bash "$SCRIPT" --help
    [[ ! "$output" == *"#!/usr/bin/env bash"* ]]
}

@test "print_help: excludes 'set -euo pipefail' boundary" {
    # The boundary marker for `print_help()`'s sed walk is the
    # `set -euo pipefail` line. If it leaks into the banner the
    # sed invocation has shifted past the comment header.
    run bash "$SCRIPT" --help
    [[ ! "$output" == *"set -euo pipefail"* ]]
}

@test "print_help: every non-blank line starts with '#' (structural)" {
    # Replaces per-token negative checks (`while `, `command -v`,
    # etc.) that over-fire on legitimate doc edits. The structural
    # form asserts the actual invariant: --help contains ONLY
    # `#`-prefixed lines and blank lines (a structural shape that
    # survives arbitrary doc-reflow / re-numbering / refresh).
    run bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
    # NOTE: `leaked` is intentionally NOT `local` — older bash
    # (e.g., macOS 3.2) emits warnings on `local` inside non-
    # function contexts and some bats versions. Function-local
    # scoping is the default in bats `@test` bodies; the
    # declaration is omitted for portability.
    leaked=""
    while IFS= read -r line; do
        if [[ -n "$line" && "$line" != "#"* ]]; then
            leaked="[$line]"
            break
        fi
    done <<<"$output"
    [ -z "$leaked" ] || {
        echo "non-'#' line leaked into --help: $leaked"
        return 1
    }
}

# ── Boundary: --help preserves first / last comment line ─────────

@test "print_help: first line equals source line 2 (first comment line)" {
    # Catches a sed invocation that starts at line 3 instead of
    # line 2 (silent one-line drop at the start).
    expected=$(sed -n '2p' "$SCRIPT")
    run bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
    [ "${lines[0]}" = "$expected" ]
}

@test "print_help: last '#'-line equals source header's last '#'-line" {
    # NOTE: actual-side uses `awk` instead of `grep '^#' | tail -n 1`
    # for the same pipefail-safety reason as test #4 above. `awk`
    # always exits 0 even on zero-match input, so the comparison's
    # exit status is decoupled from the count's correctness.
    expected=$(source_header_last_comment)
    actual=$(bash "$SCRIPT" --help | awk '$0 ~ /^#/ { last = $0 } END { print last }')
    [ -n "$expected" ]
    [ "$actual" = "$expected" ] || {
        echo "expected (source header last '#' line): $expected"
        echo "actual   (--help last '#' line):       $actual"
        return 1
    }
}

# ── Idempotence ───────────────────────────────────────────────────

@test "print_help: two consecutive invocations are byte-identical" {
    # Catches nondeterministic state leaks (e.g., if print_help
    # starts reading from a mutable second arg or
    # environment-derived path).
    a=$(bash "$SCRIPT" --help)
    b=$(bash "$SCRIPT" --help)
    [ "$a" = "$b" ]
}

# ── Side-effects: filesystem-inert + PATH-tolerant ───────────────

@test "print_help: filesystem-inert (does NOT create avi-zmbc/)" {
    # The orchestrator's `mkdir -p "$AVI_MZBC"` fires AFTER
    # the case clause today. If a future refactor moves env
    # setup before the case clause (so --help runs mkdir), this
    # test catches it. Two correctness notes:
    #
    #   (1) `cd "$scratch"` (via pushd/popd) so the relative-
    #       path `$AVI_MZBC=avi-zmbc` resolves inside scratch.
    #       Otherwise the mkdir (if it ever fires) would create
    #       `avi-zmbc/` in BATS's project-root cwd and the
    #       `! -d "$scratch/avi-zmbc"` assertion would silently
    #       pass on the regression.
    #
    #   (2) Pre-clean `rm -rf "$scratch/avi-zmbc"` so a stale
    #       directory from a prior run cannot mask a regression
    #       that nukes-and-recreates the directory.
    local scratch="$BATS_TEST_TMPDIR/scratch"
    mkdir -p "$scratch"
    cp "$SCRIPT" "$scratch/"
    cp "${SCRIPT_DIR}/_zmbc-concat-lib.sh" "$scratch/"
    rm -rf "$scratch/avi-zmbc"
    pushd "$scratch" > /dev/null
    run bash "./zmbc-concat.sh" --help
    popd > /dev/null
    [ "$status" -eq 0 ]
    [ ! -d "$scratch/avi-zmbc" ]
}

@test "print_help: exits 0 with PATH stripped of cargo and ffprobe" {
    # Per the case-clause short-circuit design, --help exits
    # before any `command -v "$FFPROBE"` / `command -v "$CARGO"`
    # check. Future regressions that move env validation before
    # the case clause would fail this gate.
    run env -i PATH=/usr/bin:/bin HOME=/tmp \
        bash "$SCRIPT" --help
    [ "$status" -eq 0 ]
}

# ── Cross-platform sed / head portability regression ─────────────
#
# History: the original `print_help` used `head -n -1` (GNU-only)
# which broke on macOS / Alpine BSD head(1). The fix moved to
# POSIX-portable `sed '$d'`, then dropped that entirely once the
# inner sed was confirmed to naturally exclude the boundary.
# Pin that neither `head -n -1` nor a stray `sed '$d'` (the
# specific over-trim source) is reintroduced.

@test "orchestrator source: does not use 'head -n -1' in code (GNU-only hazard)" {
    # Filters out comment lines so the test pins FUNCTIONAL use
    # of `head -n -1`, not its historical mention in the
    # print_help archeology comment (which literally writes
    # `head -n -1`). Two subtleties:
    #
    #   (1) The filter is `!/^[[:space:]]*#/` (with optional
    #       leading whitespace before `#`), NOT bare `!/^#/`.
    #       Bare `!/^#/` would false-positive on the INDENTED
    #       comments inside `print_help()`'s body
    #       (`    # Print the comment-header block...`,
    #       `    # (Earlier draft used \`head -n -1\`...)`)
    #       because they start with whitespace, not `#`.
    #
    #   (2) `gsub(..., "&")` counts occurrences per NON-COMMENT
    #       line and accumulates. `awk` always exits 0 so no
    #       `|| true` guard is needed (and would be dead-weight).
    n=$(awk '!/^[[:space:]]*#/ { n += gsub(/head -n -1/, "&") } END { print n+0 }' "$SCRIPT")
    [ "$n" -eq 0 ]
}

@test "orchestrator source: print_help does not pipe into trailing '| sed' in code (over-trim hazard)" {
    # Today's print_help is a single sed invocation. The awk
    # range `/^print_help\(\)/,/^}/` walks from `print_help()`
    # to the first `^}` line, assuming the function body has
    # NO line STARTING with `}` (here-doc, subshell block, or
    # multi-line sed arg like `/^…/}` on its own line). Today's
    # sed arg `{/^[^#]/!p;}` contains `}` mid-line (not at
    # start), so the range opens into the closing `}` line
    # correctly. If a future refactor adds a body line that
    # begins with `}` (e.g., a regex anchored at `^}` on its
    # own line), this scan would close prematurely — promote
    # to a parser-aware range if that ever happens:
    # `awk '/^print_help\(\)/{f=1;print;next}f&&/^}$/{print;f=0;exit}f{print}'`
    #
    # Notes on the count step:
    #
    #   (1) Filter `!/^[[:space:]]*#/` strips BOTH top-level
    #       and INDENTED comment lines inside print_help's body
    #       (same form as test #14). Today's body has no literal
    #       `| sed` mention, but a future archeology comment
    #       referencing `| sed '$d'` would false-positive the
    #       bare `grep -c '| sed'` baseline.
    #
    #   (2) Uses `awk` (always exits 0) instead of `grep -c` to
    #       keep the pipeline robust under `set -o pipefail` —
    #       same reasoning as tests #4 / #10 / #14.
    body=$(awk '/^print_help\(\)/,/^}/' "$SCRIPT")
    n=$(printf '%s\n' "$body" | awk '!/^[[:space:]]*#/ && /\| sed/ { n++ } END { print n+0 }')
    [ "$n" -eq 0 ]
}

# ── Sanity floor: never accidentally strip the entire header ─────

@test "orchestrator source: source header '#' comment-line count >= 30" {
    # Sanity floor: header should never be < 30 comment lines.
    # Document-shrinks to 25 lines silent-pass; wholesale
    # erasure to < 30 surfaces here. Today the count is ~40.
    expected=$(source_header_comments)
    [ "$expected" -ge 30 ]
}
