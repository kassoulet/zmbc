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

# ZIDX_AT_START_COUNT_SIZE — crates/zmbc-core/src/footer.rs (§E.7 at-start
# ZIDX `u32 entry_count` prefix; the 16-byte trailer no longer exists).
ZIDX_COUNT_SIZE=$(grep -oE 'pub const ZIDX_AT_START_COUNT_SIZE: usize = [0-9]+' crates/zmbc-core/src/footer.rs \
    | grep -oE '[0-9]+' | head -1)
[[ -n "$ZIDX_COUNT_SIZE" ]] || { echo "ERROR: ZIDX_AT_START_COUNT_SIZE not extractable from crates/zmbc-core/src/footer.rs" >&2; exit 2; }

# INDEX_ENTRY_SIZE_AT_START — crates/zmbc-core/src/footer.rs (§E.7 at-start
# 5-byte per-GOP entry `u32 size | u8 frame_count`).
INDEX_ENTRY_SIZE=$(grep -oE 'pub const INDEX_ENTRY_SIZE_AT_START: usize = [0-9]+' crates/zmbc-core/src/footer.rs \
    | grep -oE '[0-9]+' | head -1)
[[ -n "$INDEX_ENTRY_SIZE" ]] || { echo "ERROR: INDEX_ENTRY_SIZE_AT_START not extractable from crates/zmbc-core/src/footer.rs" >&2; exit 2; }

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
# §E.7 caps GOPs at 255 frames; the default keyframe interval is u8::MAX.
KF_DEFAULT=255
KF_DEFAULT_SOURCE='zmbc-encoder/src/pack.rs: `fn keyframe_interval_frames` returns `u8::MAX` (255) by default'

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
printf "  ZIDX_COUNT_SIZE  = %s   src=zmbc-core/src/footer.rs\n" "$ZIDX_COUNT_SIZE"
printf "  INDEX_ENTRY_SIZE = %s   src=zmbc-core/src/footer.rs\n" "$INDEX_ENTRY_SIZE"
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
    assert_has "ZIDX_COUNT_SIZE=$ZIDX_COUNT_SIZE" "$doc" "entry_count"
    assert_has "INDEX_ENTRY_SIZE=$INDEX_ENTRY_SIZE" "$doc" "5-byte"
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
    # INDEX_ENTRY_SIZE: the legacy at-EOF entry sizes must not reappear.
    assert_lacks "INDEX_ENTRY_SIZE" "$doc" "8-byte entry"
    assert_lacks "INDEX_ENTRY_SIZE" "$doc" "4-byte entry"
    # KF_DEFAULT: the pre-§E.7 256-frame default and the pre-§6.0 600-frame
    # boundary value must not appear as the current default.
    assert_lacks "KF_DEFAULT" "$doc" "256 frames"
    assert_lacks "KF_DEFAULT" "$doc" "600 frames"
done

# ===== Crate module docs =====================================================
# The `//!` module headers in zmbc-core ARE the de-facto wire-format spec:
# they are more detailed and more current than docs/FORMAT.md, and
# `docs/FORMAT.md` cross-references them by name. Until this block existed
# they were outside every automated gate, which is how `K = 600` (a value the
# §E.7 255-frame cap made unreachable) survived in gop_block.rs long after the
# same string was banned from the docs.
#
# Only the NEGATIVE assertions are applied here. A positive "must mention the
# constant" rule does not transfer: a source file legitimately talks about one
# constant and not the others, whereas a stale VALUE is wrong wherever it
# appears.

SOURCE_DOCS=(
  crates/zmbc-core/src/header.rs
  crates/zmbc-core/src/gop_block.rs
  crates/zmbc-core/src/footer.rs
  crates/zmbc-core/src/decode.rs
  crates/zmbc-core/src/encode.rs
  crates/zmbc-core/src/chunk.rs
  crates/zmbc-core/src/metadata.rs
)

for src in "${SOURCE_DOCS[@]}"; do
    [[ -f "$src" ]] || { echo "WARN: $src not in repo, skipping" >&2; continue; }
    assert_lacks "GOP_LEAD_IN" "$src" "16-byte lead-in"
    assert_lacks "GOP_LEAD_IN" "$src" "27-byte lead-in"
    assert_lacks "GOP_LEAD_IN" "$src" "32-byte lead-in"
    assert_lacks "GOP_LEAD_IN_WITH_TIME_AUDIO" "$src" "42-byte lead-in"
    assert_lacks "INDEX_ENTRY_SIZE" "$src" "8-byte entry"
    assert_lacks "INDEX_ENTRY_SIZE" "$src" "4-byte entry"
    assert_lacks "KF_DEFAULT" "$src" "K = 256"
    assert_lacks "KF_DEFAULT" "$src" "K = 600"
    assert_lacks "KF_DEFAULT" "$src" "256 frames"
    assert_lacks "KF_DEFAULT" "$src" "600 frames"
done

# ===== Forbidden tokens ======================================================
# CLI-surface drift: `zmbc-encoder` has no `pack` subcommand (renamed to
# `encode`, 2026-08-02 — the CLI itself hard-rejects `pack`, fenced by the
# e2e test `e2e_encode_rename_pack_is_rejected_and_help_lists_encode`). These
# callers and current-state docs must never reference `zmbc-encoder pack` or
# a bare `pack --from-video`, or the first command a visitor runs fails.
# ROADMAP's dated changelog rows are historical records of the pre-rename
# surface and are exempt.

FORBIDDEN_FILES=(
  README.md
  crates/zmbc-encoder/README.md
  backend/zmbc-encode-farm/README.md
  backend/zmbc-encode-farm/app.py
  backend/zmbc-encode-farm/avi-to-zmbc.sh
  docs/CLI.md
  docs/TESTS.md
)

for file in "${FORBIDDEN_FILES[@]}"; do
    [[ -f "$file" ]] || { echo "WARN: $file not in repo, skipping forbidden-token check" >&2; continue; }
    if grep -nE 'zmbc-encoder pack|pack --from-video' "$file"; then
        while IFS= read -r line; do
            [[ -z "$line" ]] && continue
            FAIL_COUNT=$((FAIL_COUNT+1))
            FAILED+=("forbidden-token,$file:$line")
            printf "  FAIL  %-22s %-22s FORBIDDEN %q\n" "CLI surface" "$file" "$line" >&2
        done < <(grep -nE 'zmbc-encoder pack|pack --from-video' "$file")
    else
        PASS_COUNT=$((PASS_COUNT+1))
        printf "  PASS  %-22s %-22s lacks %q\n" "CLI surface" "$file" "zmbc-encoder pack"
    fi
done

# ROADMAP exempts dated changelog rows (historical records of the pre-rename
# surface), but flags any current-state mention of the removed subcommand.
if grep -nE 'zmbc-encoder pack|pack --from-video' docs/ROADMAP.md | grep -vE '^[0-9]+:\| 2026-' >/dev/null; then
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        FAIL_COUNT=$((FAIL_COUNT+1))
        FAILED+=("forbidden-token,docs/ROADMAP.md:$line")
        printf "  FAIL  %-22s %-22s FORBIDDEN %q\n" "CLI surface" "docs/ROADMAP.md" "$line" >&2
    done < <(grep -nE 'zmbc-encoder pack|pack --from-video' docs/ROADMAP.md | grep -vE '^[0-9]+:\| 2026-' || true)
else
    PASS_COUNT=$((PASS_COUNT+1))
    printf "  PASS  %-22s %-22s lacks %q\n" "CLI surface" "docs/ROADMAP.md" "zmbc-encoder pack"
fi

# knowledge.md mixes current-state guidance (Quickstart + Conventions) with a
# long historical section. Only the current-state part is checked: a stale
# `pack --from-video` survived in Conventions precisely because this file was
# not covered here. The audit trail below "## Recently-landed" records the
# pre-rename surface and is exempt, like ROADMAP's dated rows.
KNOWLEDGE_CUTOFF=$(grep -n '^## Recently-landed' knowledge.md | head -1 | cut -d: -f1)
KNOWLEDGE_CUTOFF=${KNOWLEDGE_CUTOFF:-$(wc -l < knowledge.md)}
if head -n "$KNOWLEDGE_CUTOFF" knowledge.md \
   | grep -nE 'zmbc-encoder pack|pack --from-video' >/dev/null; then
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        FAIL_COUNT=$((FAIL_COUNT+1))
        FAILED+=("forbidden-token,knowledge.md:$line")
        printf "  FAIL  %-22s %-22s FORBIDDEN %q\n" "CLI surface" "knowledge.md" "$line" >&2
    done < <(head -n "$KNOWLEDGE_CUTOFF" knowledge.md \
             | grep -nE 'zmbc-encoder pack|pack --from-video' || true)
else
    PASS_COUNT=$((PASS_COUNT+1))
    printf "  PASS  %-22s %-22s lacks %q\n" "CLI surface" "knowledge.md" "zmbc-encoder pack"
fi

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
