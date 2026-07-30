#!/usr/bin/env bash
# scripts/check-doc-drift.sh — verify doc ↔ code numeric-literal alignment.
#
# For each canonical wire-format constant we (a) extract the source-of-truth
# value from the Rust source via grep and (b) assert each of the three doc
# files (ROADMAP / ARCHITECTURE / FORMAT) prose-mentions the value. Drift on
# either side is reported and produces a non-zero exit so the pre-commit hook
# halts the commit.
#
# Conventions:
# - One section per constant, with the source-file + grep pattern comment.
# - Per-(const, doc) PASS/FAIL summary table at the end.
# - Knowledge.md is NOT in the strict-doc list (drift there is allowed; the
#   doc is approximate-by-design), but the script leaves a hook to enable it
#   later by extending the DOCS array.

set -euo pipefail

cd "$(dirname "$0")/.."

# ====== Source-of-truth extraction ============================================
# Each grep failure aborts with a clear message naming the missing constant.

# HEADER_SIZE — crates/zmbc-core/src/header.rs
HEADER_SIZE=$(grep -oE 'pub const HEADER_SIZE: usize = [0-9]+' crates/zmbc-core/src/header.rs \
    | grep -oE '[0-9]+' | head -1)
[[ -n "$HEADER_SIZE" ]] || { echo "ERROR: HEADER_SIZE not extractable from crates/zmbc-core/src/header.rs" >&2; exit 2; }

# MAX_DIMENSION — crates/zmbc-core/src/header.rs
MAX_DIMENSION=$(grep -oE 'pub const MAX_DIMENSION: u16 = [0-9]+' crates/zmbc-core/src/header.rs \
    | grep -oE '= [0-9]+' | grep -oE '[0-9]+' | head -1)
[[ -n "$MAX_DIMENSION" ]] || { echo "ERROR: MAX_DIMENSION not extractable from crates/zmbc-core/src/header.rs" >&2; exit 2; }

# GOP_LEAD_IN — extracted via an anchored grep on the `28-byte lead-in`
# comments in crates/zmbc-core/src/gop_block.rs (the value is hardcoded — no pub const
# exists). The anchor is strict-only: matches the canonical `28-byte lead-in`
# / `28 bytes, fixed` prose; intentionally does NOT match `28 + payload`
# calculation sites elsewhere in the file so that source-side rename/delete
# of the lead-in comment produces an extraction failure (exit 2).
grep -qE 'Lead-in byte layout \(28 bytes, fixed\)' crates/zmbc-core/src/gop_block.rs \
    || { echo "ERROR: GOP_LEAD_IN '28-byte lead-in' anchor not found in crates/zmbc-core/src/gop_block.rs" >&2; exit 2; }
GOP_LEAD_IN=28
GOP_LEAD_IN_SOURCE='crates/zmbc-core/src/gop_block.rs: `28-byte lead-in` anchor'

# GOP_LEAD_IN_WITH_TIME_AUDIO — §6.35's optional 15-byte per-GOP
# framerate/audio block, present iff either HeaderFlags::PER_GOP_FRAMERATE
# or PER_GOP_AUDIO is set. Same anchored-comment-grep pattern as
# GOP_LEAD_IN above (no pub const exists on disk). §6.34's dims block
# is unconditional (see the historical note in docs/FORMAT.md), so this
# is the ONLY other reachable lead-in size in this codebase — a 27 or
# 42-byte lead-in is never produced or expected.
grep -qE '§6\.35 extended lead-in \(43 bytes total\)' crates/zmbc-core/src/gop_block.rs \
    || { echo "ERROR: GOP_LEAD_IN_WITH_TIME_AUDIO '43 bytes total' anchor not found in crates/zmbc-core/src/gop_block.rs" >&2; exit 2; }
GOP_LEAD_IN_WITH_TIME_AUDIO=43
GOP_LEAD_IN_WITH_TIME_AUDIO_SOURCE='crates/zmbc-core/src/gop_block.rs: `§6.35 extended lead-in (43 bytes total)` anchor'

# TRAILER_SIZE — crates/zmbc-core/src/footer.rs
TRAILER_SIZE=$(grep -oE 'pub const TRAILER_SIZE: usize = [0-9]+' crates/zmbc-core/src/footer.rs \
    | grep -oE '[0-9]+' | head -1)
[[ -n "$TRAILER_SIZE" ]] || { echo "ERROR: TRAILER_SIZE not extractable from crates/zmbc-core/src/footer.rs" >&2; exit 2; }

# MAGIC bytes — crates/zmbc-core/src/header.rs (the literal b"ZMBZ" appears in code
# and the three docs without the `b"..."` quoting).
grep -qF 'b"ZMBC"' crates/zmbc-core/src/header.rs \
    || { echo "ERROR: MAGIC b\"ZMBC\" not found in crates/zmbc-core/src/header.rs" >&2; exit 2; }
MAGIC_BYTES_DISPLAY='ZMBC'

# MAX_FIXTURE_SIZE — crates/zmbc-encoder/tests/large_fixture_guard.rs (§6.0 guard).
grep -qF '50 * MIB' crates/zmbc-encoder/tests/large_fixture_guard.rs \
    || { echo "ERROR: '50 * MIB' not found in crates/zmbc-encoder/tests/large_fixture_guard.rs" >&2; exit 2; }
MAX_FIXTURE_MB=50

# VERSION — crates/zmbc-core/src/header.rs
VERSION=$(grep -oE 'pub const VERSION: u16 = [0-9]+' crates/zmbc-core/src/header.rs \
    | grep -oE '= [0-9]+' | grep -oE '[0-9]+' | head -1)
[[ -n "$VERSION" ]] || { echo "ERROR: VERSION not extractable from crates/zmbc-core/src/header.rs" >&2; exit 2; }

# KEYFRAME_INTERVAL default — anchored strictly to the `fn keyframe_interval_frames`
# declaration in crates/zmbc-encoder/src/pack.rs (extracted from main.rs during
grep -qE 'fn keyframe_interval_frames' crates/zmbc-encoder/src/pack.rs \
    || { echo "ERROR: 'fn keyframe_interval_frames' anchor not found in crates/zmbc-encoder/src/pack.rs" >&2; exit 2; }
KF_DEFAULT=256
KF_DEFAULT_SOURCE='zmbc-encoder/src/pack.rs: `fn keyframe_interval_frames` `selects the default of 256 frames`'

# ====== Drift assertions ======================================================
# Each constant: positive assertions (expected present in EVERY doc) +
# negative assertions (forbidden drift values absent). Output formats are
# `<N>-byte` for byte-sized constants, `<N> MiB` for size caps,
# `Version <N>` for VERSION, `<N> frames` for keyframe default.

PASS_COUNT=0
FAIL_COUNT=0
FAILED=()

assert_has() {
    local const="$1" doc="$2" needle="$3"
    if grep -qF "$needle" "$doc"; then
        PASS_COUNT=$((PASS_COUNT+1))
        printf "  PASS  %-22s %-22s contains %q\n" "$const" "$doc" "$needle"
    else
        FAIL_COUNT=$((FAIL_COUNT+1))
        FAILED+=("$const/$doc (expected),$needle")
        printf "  FAIL  %-22s %-22s MISSING %q\n" "$const" "$doc" "$needle" >&2
    fi
}

assert_lacks() {
    local const="$1" doc="$2" needle="$3"
    if grep -qF "$needle" "$doc"; then
        FAIL_COUNT=$((FAIL_COUNT+1))
        FAILED+=("$const/$doc (forbidden),$needle")
        printf "  FAIL  %-22s %-22s FORBIDDEN %q present\n" "$const" "$doc" "$needle" >&2
    else
        PASS_COUNT=$((PASS_COUNT+1))
        printf "  PASS  %-22s %-22s lacks %q\n" "$const" "$doc" "$needle"
    fi
}

DOCS=(docs/ROADMAP.md docs/ARCHITECTURE.md docs/FORMAT.md)

# ===== Positive assertions (each const must mention its value in each doc) =====

echo "==== constants (sourced) ===="
printf "  HEADER_SIZE   = %s   src=zmbc-core/src/header.rs\n" "$HEADER_SIZE"
printf "  MAX_DIMENSION = %s   src=zmbc-core/src/header.rs\n" "$MAX_DIMENSION"
printf "  GOP_LEAD_IN   = %s   src=%s\n" "$GOP_LEAD_IN" "$GOP_LEAD_IN_SOURCE"
printf "  GOP_LEAD_IN_WITH_TIME_AUDIO = %s   src=%s\n" "$GOP_LEAD_IN_WITH_TIME_AUDIO" "$GOP_LEAD_IN_WITH_TIME_AUDIO_SOURCE"
printf "  TRAILER_SIZE  = %s   src=zmbc-core/src/footer.rs\n" "$TRAILER_SIZE"
printf "  MAGIC         = %s   src=zmbc-core/src/header.rs\n" "$MAGIC_BYTES_DISPLAY"
printf "  MAX_FIXTURE   = %s MiB  src=zmbc-encoder/tests/large_fixture_guard.rs\n" "$MAX_FIXTURE_MB"
printf "  VERSION       = %s   src=zmbc-core/src/header.rs\n" "$VERSION"
printf "  KF_DEFAULT    = %s   src=%s\n" "$KF_DEFAULT" "$KF_DEFAULT_SOURCE"
echo ""

for doc in "${DOCS[@]}"; do
    [[ -f "$doc" ]] || { echo "WARN: $doc not in repo, skipping" >&2; continue; }
    assert_has "HEADER_SIZE=$HEADER_SIZE" "$doc"    "${HEADER_SIZE}-byte"
    assert_has "MAX_DIMENSION=$MAX_DIMENSION" "$doc" "$MAX_DIMENSION"
    assert_has "GOP_LEAD_IN=$GOP_LEAD_IN" "$doc"    "${GOP_LEAD_IN}-byte"
    assert_has "GOP_LEAD_IN_WITH_TIME_AUDIO=$GOP_LEAD_IN_WITH_TIME_AUDIO" "$doc" "${GOP_LEAD_IN_WITH_TIME_AUDIO}-byte"
    assert_has "TRAILER_SIZE=$TRAILER_SIZE" "$doc"  "${TRAILER_SIZE}-byte"
    assert_has "MAGIC=$MAGIC_BYTES_DISPLAY" "$doc"  "$MAGIC_BYTES_DISPLAY"
    assert_has "MAX_FIXTURE=$MAX_FIXTURE_MB MiB" "$doc" "${MAX_FIXTURE_MB} MiB"
    assert_has "VERSION=$VERSION" "$doc"            "Version ${VERSION}"
    assert_has "KF_DEFAULT=$KF_DEFAULT" "$doc"      "${KF_DEFAULT} frames"
done

# ===== Negative assertions (forbidden drift values absent) =====
# Only the most likely drift values are listed; this is intentionally not
# exhaustive — adjacencies like '32-byte' for HEADER_SIZE are checked only
# when plausible.

for doc in "${DOCS[@]}"; do
    [[ -f "$doc" ]] || continue
    # MAX_DIMENSION: suspiciously large integer 65535 should not appear as a
    # `dimension cap`.
    assert_lacks "MAX_DIMENSION" "$doc" "65535×65535"
    # GOP_LEAD_IN: anything other than 28 should not appear as the lead-in size.
    assert_lacks "GOP_LEAD_IN" "$doc" "16-byte lead-in"
    assert_lacks "GOP_LEAD_IN" "$doc" "27-byte lead-in"
    assert_lacks "GOP_LEAD_IN" "$doc" "32-byte lead-in"
    # GOP_LEAD_IN_WITH_TIME_AUDIO: 42-byte is a stale value from an earlier
    # GOP_LEAD_IN_WITH_TIME_AUDIO: 42-byte is a stale value from an earlier
    # draft that assumed §6.34's dims block was itself flag-gated (it
    # isn't — see docs/FORMAT.md's §6.34 historical note) — must never
    # reappear as a real reachable lead-in size.
    assert_lacks "GOP_LEAD_IN_WITH_TIME_AUDIO" "$doc" "42-byte lead-in"
    # TRAILER_SIZE: anything other than 16 should not appear as the trailer size.
    assert_lacks "TRAILER_SIZE" "$doc" "8-byte trailer"
    assert_lacks "TRAILER_SIZE" "$doc" "32-byte trailer"
    # KF_DEFAULT: 600-frame boundary value (the pre-§6.0 cliffside value)
    # should not appear as a current default.
    assert_lacks "KF_DEFAULT" "$doc" "600 frames"
done

# ===== Summary =================================================================

echo ""
echo "==== SUMMARY ===="
echo "PASS: $PASS_COUNT"
echo "FAIL: $FAIL_COUNT"

if [[ $FAIL_COUNT -gt 0 ]]; then
    echo ""
    echo "Drift detected:"
    for f in "${FAILED[@]}"; do
        echo "  - $f"
    done
    echo ""
    echo "Fix the drifted doc(s) so the source-of-truth constants are referenced"
    echo "correctly, or update the source Rust constant + grow this script's"
    echo "assertion list accordingly."
    exit 1
fi

echo "no drift detected."
exit 0
