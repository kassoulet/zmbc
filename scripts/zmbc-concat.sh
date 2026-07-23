#!/usr/bin/env bash
# scripts/zmbc-concat.sh — ROADMAP §6.32 multi-input concat helper.
#
# Builds per-family `*-concat.zmbc` artifacts from
# `avi-repack/<prefix>*.{mkv,avi}`. Each input is ffprobe-probed and
# grouped into a sub-batch whose key exactly matches the equality
# check inside `zmbc-encoder::validate_concat_inputs`:
#
#     pix_fmt | w×h | r_frame_rate | has_audio |
#     audio_codec | audio_sample_rate | audio_channels
#
# Sub-batches with ≥2 members are passed as `--from-video a b …`
# to `zmbc-encoder pack -o <output[-spec]>.zmbc`.
# Pass `--zlib` for legacy zlib compression; default is zstd.
# Sub-batches of size 1 are SKIPPED — a single-input concat is
# byte-identical to a single-input encode and writing
# `<family>-concat-<solo>.zmbc` would be misleading.
#
# Outputs land in `avi-zmbc/<family>-concat[-<spec>].zmbc` and
# are picked up automatically by the existing glob in
# `scripts/zmbc-encode.sh verify` (no registration needed; the
# verify pass walks `avi-zmbc/*.zmbc`).
#
# Usage:
#   scripts/zmbc-concat.sh                    # default families (astral drift no stuff)
#   scripts/zmbc-concat.sh --families astral  # subset
#   scripts/zmbc-concat.sh --zlib             # legacy zlib
#   scripts/zmbc-concat.sh                     # zstd (default)
#   scripts/zmbc-concat.sh --opus-bitrate 96 # override opus bitrate (default 160)
#   scripts/zmbc-concat.sh --multi-res       # keep each input's native resolution in its own GOP
#   scripts/zmbc-concat.sh --loose-concat    # allow mismatched inputs; re-encode to first spec
#   scripts/zmbc-concat.sh --family-concat   # concat every input in a family, normalizing format
#                                            # and keeping native resolutions (implies --multi-res --loose-concat)
#   scripts/zmbc-concat.sh --no-verify       # skip post-verify
#   scripts/zmbc-concat.sh --dry-run         # probe + plan, skip encoding
#
# Environment overrides:
#   FFPROBE=<path>           e.g. FFPROBE=/usr/bin/ffprobe
#   CARGO=<path>             e.g. CARGO=cargo
#   AVI_REPACK=<dir>         default: avi-repack
#   AVI_MZBC=<dir>           default: avi-zmbc
#
# Exit status:
#   0  at least one `*-concat.zmbc` was emitted AND verifies clean
#   1  no sub-batch had ≥2 inputs OR any verify step failed
#   2  environment error (ffprobe / cargo missing, bad args, etc.)

set -euo pipefail

# Pull in pure helpers. Resolve relative to $0 so the script works
# when invoked via symlink or PATH lookup.
SELF_DIR="$(cd "$(dirname -- "${BASH_SOURCE[0]:-$0}")" && pwd)"
LIB_SH="${SELF_DIR}/_zmbc-concat-lib.sh"
if [[ ! -r "$LIB_SH" ]]; then
    echo "zmbc-concat: missing library: $LIB_SH" >&2
    exit 2
fi
# shellcheck source=./_zmbc-concat-lib.sh
. "$LIB_SH"

# ── Defaults ─────────────────────────────────────────────────────────
FFPROBE=${FFPROBE:-ffprobe}
CARGO=${CARGO:-cargo}
AVI_REPACK=${AVI_REPACK:-avi-repack}
AVI_MZBC=${AVI_MZBC:-avi-zmbc}
FAMILIES_DEFAULT="astral drift no stuff"
DEFAULT_USE_ZLIB=0
DEFAULT_OPUS_BITRATE=160

USE_ZLIB="$DEFAULT_USE_ZLIB"
FAMILIES="$FAMILIES_DEFAULT"
OPUS_BITRATE="$DEFAULT_OPUS_BITRATE"
DO_VERIFY=1
DRY_RUN=0
MULTI_RES=0
LOOSE_CONCAT=0
FAMILY_CONCAT=0

# ── CLI parsing ──────────────────────────────────────────────────────
print_help() {
    # Print the comment-header block (line 2 through the last
    # comment line above `set -euo pipefail`). POSIX-portable:
    # the address range `2,/^[^#]/` walks from line 2 to the
    # first line whose first character isn't `#`; within that
    # range, `!/^[^#]/p` further keeps only lines whose first
    # character IS `#` (so bare `#`-only comment lines are
    # included too). That combination naturally excludes the
    # `set -euo pipefail` boundary (whose leading `s` matches
    # `^[^#]`), so no trailing `sed '$d'` is needed. (Earlier
    # draft used `head -n -1` which is GNU-only and breaks on
    # macOS / Alpine BSD head(1); the form below needs neither
    # `head` nor a second `sed`.)
    sed -n '2,/^[^#]/{/^[^#]/!p;}' "$0"
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --families) FAMILIES="$2"; shift 2 ;;
        --families=*) FAMILIES="${1#*=}"; shift ;;
        --mode)
            MODE_VAL="$2"
            if [[ "$MODE_VAL" == "zlib" ]]; then
                USE_ZLIB=1
            elif [[ "$MODE_VAL" != "zstd" ]]; then
                echo "zmbc-concat: invalid --mode '$MODE_VAL' (expected zlib or zstd)" >&2
                exit 64
            fi
            shift 2
            ;;
        --opus-bitrate) OPUS_BITRATE="$2"; shift 2 ;;
        --opus-bitrate=*) OPUS_BITRATE="${1#*=}"; shift ;;
        --multi-res) MULTI_RES=1; shift ;;
        --loose-concat) LOOSE_CONCAT=1; shift ;;
        --family-concat) FAMILY_CONCAT=1; shift ;;
        --no-verify) DO_VERIFY=0; shift ;;
        --dry-run) DRY_RUN=1; DO_VERIFY=0; shift ;;
        -h|--help) print_help; exit 0 ;;
        *) echo "zmbc-concat: unknown option: $1" >&2; exit 2 ;;
    esac
done

# ── Static validation ────────────────────────────────────────────────
if [[ "$FAMILY_CONCAT" -eq 1 && ( "$MULTI_RES" -eq 1 || "$LOOSE_CONCAT" -eq 1 ) ]]; then
    echo "zmbc-concat: --family-concat implies --multi-res and --loose-concat; individual flags are ignored" >&2
fi

if [[ "$USE_ZLIB" != "0" && "$USE_ZLIB" != "1" ]]; then
    echo "zmbc-concat: invalid --zlib '$USE_ZLIB' (expected 0 or 1)" >&2
    exit 2
fi
if ! command -v "$FFPROBE" >/dev/null 2>&1; then
    echo "zmbc-concat: '$FFPROBE' not on PATH (set FFPROBE or install)" >&2
    exit 2
fi
if [[ "$DRY_RUN" -eq 0 ]] && ! command -v "$CARGO" >/dev/null 2>&1; then
    echo "zmbc-concat: '$CARGO' not on PATH (set CARGO or install; pass --dry-run to skip encoding)" >&2
    exit 2
fi
if [[ ! -d "$AVI_REPACK" ]]; then
    echo "zmbc-concat: input directory not found: $AVI_REPACK" >&2
    exit 2
fi
mkdir -p "$AVI_MZBC"

# capture_state: returned non-zero if any verify step failed; the
# main loop consults this on every iteration and surfaces it as the
# script's final exit code.
verify_failed=0

# ── main loop ────────────────────────────────────────────────────────
echo "== zmbc-concat =="
echo "  use_zlib=$USE_ZLIB  families=\"$FAMILIES\"  opus-bitrate=$OPUS_BITRATE"
if [[ $FAMILY_CONCAT -eq 1 ]]; then
    echo "  family-concat=1 (implies --multi-res --loose-concat)"
else
    echo "  multi-res=$MULTI_RES  loose-concat=$LOOSE_CONCAT  family-concat=$FAMILY_CONCAT"
fi
echo "  repack=$AVI_REPACK → mzbc=$AVI_MZBC  dry-run=$DRY_RUN  verify=$DO_VERIFY"

emitted_count=0
families_concat=()
families_solo=()

for family in $FAMILIES; do
    echo
    echo "-- family: $family --"

    shopt -s nullglob
    local_inputs=( "$AVI_REPACK/${family}"*.mkv "$AVI_REPACK/${family}"*.avi )
    shopt -u nullglob

    if [[ ${#local_inputs[@]} -eq 0 ]]; then
        echo "   (no inputs in $AVI_REPACK/${family}*.{mkv,avi})"
        families_solo+=("$family")
        continue
    fi

    # Numerically sort: astral_001/_004/_005/_006 stay lex-correct
    # but a future astral_010 would lex-sort before astral_002.
    sorted_inputs=()
    while IFS= read -r line; do
        [[ -n "$line" ]] && sorted_inputs+=("$line")
    done < <(printf '%s\n' "${local_inputs[@]}" | sort -V)

    # Group probed inputs by spec_key. Two parallel maps:
    #   BATCH_MEMBERS[$key] → newline-separated member paths
    #                          (leading `\n` is dropped on re-read)
    #   BATCH_FIRST_KEY[$key] → 7 space-separated fields, used for
    #                            output naming + audio codec flagging.
    declare -A BATCH_MEMBERS=()
    declare -A BATCH_FIRST_KEY=()

    if [[ $FAMILY_CONCAT -eq 1 ]]; then
        # Family-concat mode: put every input into a single batch keyed by
        # the family name. The encoder will be called with --multi-res
        # --loose-concat so native resolutions are kept while pixel format,
        # framerate, and audio are normalized to the first input's spec.
        key="$family"
        for inp in "${sorted_inputs[@]}"; do
            spec=$(probe_spec "$FFPROBE" "$inp") || {
                echo "   [SKIP] $inp: probe failed (empty video fields?)" >&2
                continue
            }
            read -r pf wh fr has_aud ac sr ch <<<"$spec"
            BATCH_MEMBERS["$key"]="${BATCH_MEMBERS[$key]:-}"$'\n'"$inp"
            # First input wins for naming / audio codec flagging.
            [[ -z "${BATCH_FIRST_KEY[$key]:-}" ]] && BATCH_FIRST_KEY["$key"]="$pf $wh $fr $has_aud $ac $sr $ch"
        done
    else
        for inp in "${sorted_inputs[@]}"; do
            spec=$(probe_spec "$FFPROBE" "$inp") || {
                echo "   [SKIP] $inp: probe failed (empty video fields?)" >&2
                continue
            }
            read -r pf wh fr has_aud ac sr ch <<<"$spec"
            key=$(spec_key "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch")
            BATCH_MEMBERS["$key"]="${BATCH_MEMBERS[$key]:-}"$'\n'"$inp"
            BATCH_FIRST_KEY["$key"]="$pf $wh $fr $has_aud $ac $sr $ch"
        done
    fi

    # Bucket counts.
    great=0
    solo=0
    for key in "${!BATCH_MEMBERS[@]}"; do
        n=$(awk -v s="${BATCH_MEMBERS[$key]-}" 'BEGIN { n=split(s, a, /\n/); print n-1 }')
        if [[ $n -ge 2 ]]; then
            great=$((great + 1))
        else
            solo=$((solo + 1))
        fi
    done
    echo "   inputs=${#sorted_inputs[@]}  ≥2-batches=$great  size-1-batches=$solo"

    if [[ $great -eq 0 ]]; then
        families_solo+=("$family")
        # Diagnostics: list every singleton sub-batch.
        for key in "${!BATCH_MEMBERS[@]}"; do
            n=$(awk -v s="${BATCH_MEMBERS[$key]-}" 'BEGIN { n=split(s, a, /\n/); print n-1 }')
            [[ $n -ge 2 ]] && continue
            first=$(awk -v s="${BATCH_MEMBERS[$key]-}" 'BEGIN { n=split(s, a, /\n/); print a[2] }')
            echo "   [singleton] key=$key  member=$first"
        done
        continue
    fi

    families_concat+=("$family")

    # Emit every ≥2 sub-batch.
    for key in "${!BATCH_MEMBERS[@]}"; do
        n=$(awk -v s="${BATCH_MEMBERS[$key]-}" 'BEGIN { n=split(s, a, /\n/); print n-1 }')
        [[ $n -lt 2 ]] && continue

        members=()
        while IFS= read -r m; do
            [[ -n "$m" ]] && members+=("$m")
        done <<<"${BATCH_MEMBERS[$key]-}"

        read -r pf wh fr has_aud ac sr ch <<<"${BATCH_FIRST_KEY[$key]-}"
        out=$(output_name "$pf" "$wh" "$fr" "$has_aud" "$ac" \
                       "$OPUS_BITRATE" "$great" "$family" "$AVI_MZBC")
        # Family-concat mode merges heterogeneous specs; tag the filename
        # so it is not mistaken for a same-spec concat.
        if [[ $FAMILY_CONCAT -eq 1 ]]; then
            out="${out%.zmbc}-family.zmbc"
        fi

        audio_args=()
        if [[ "$has_aud" == "1" ]]; then
            if [[ "$ac" == "opus" ]]; then
                audio_args=( --audio-codec opus --opus-bitrate "$OPUS_BITRATE" )
            elif [[ "$ac" == "flac" ]]; then
                audio_args=( --audio-codec flac )
            fi
        fi

        echo "   [emit] key=$key"
        echo "          members (n=${#members[@]}):"
        for m in "${members[@]}"; do
            echo "            - $m"
        done
        echo "          → $out"

        cmd=( "$CARGO" run --release --quiet --bin zmbc-encoder -- pack )
    if [[ $USE_ZLIB -eq 1 ]]; then
        cmd+=( --mode zlib )
    fi
        if [[ $FAMILY_CONCAT -eq 1 ]]; then
            cmd+=( --multi-res --loose-concat )
        else
            [[ $MULTI_RES -eq 1 ]] && cmd+=( --multi-res )
            [[ $LOOSE_CONCAT -eq 1 ]] && cmd+=( --loose-concat )
        fi

        if [[ $DRY_RUN -eq 1 ]]; then
            echo "   (dry-run) skip zmbc-encoder invocation: ${cmd[*]}"
            emitted_count=$((emitted_count + 1))
            continue
        fi
        for m in "${members[@]}"; do
            cmd+=( --from-video "$m" )
        done
        cmd+=( -o "$out" )
        [[ ${#audio_args[@]} -gt 0 ]] && cmd+=( "${audio_args[@]}" )

        echo "   \$ ${cmd[*]}"
        if "${cmd[@]}"; then
            emitted_count=$((emitted_count + 1))
            if [[ $DO_VERIFY -eq 1 ]]; then
                echo "   [verify] $out"
                # Capture stdout AND stderr in one var; if verify exits
                # non-zero, surface failure (not "success" tail) and
                # remember the failure so the script exits non-zero.
                # `set -e` is suppressed inside the `if` condition, so a
                # non-zero verify exit is captured here without
                # aborting the script. Array-form invocation matches
                # the pack step above (consistency over cleverness).
                #
                # As of ROADMAP (commit `f5307cba`, 2026-07-19,
                # branch `feature/streaming-gop-decoder`) `verify` branches
                # on `header.audio_codec` so Opus + FLAC + Pcm walk
                # clean. Prior to that closure, Opus
                # outputs produced a "FLAC magic / size" per-GOP FAIL
                # even on bit-rot-free files; the orchestrator's
                # `do_verify=1` is therefore now a real integrity gate
                # rather than a strict-but-noisy verify. The audit
                # documented a 2-frame `header.frame_count` divergence
                # on concat artifacts (`streaming.rs` rawvideo pipe vs
                # `extract_per_frame_flac` audio slices — fix deferred
                # to ); verify ignores that divergence so it's not
                # surfaced here.
                verify_cmd=( "$CARGO" run --release --quiet
                             --bin zmbc-encoder -- verify -i "$out" )
                if verify_out=$("${verify_cmd[@]}" 2>&1); then
                    echo "$verify_out" | tail -n 4 | sed 's/^/          /'
                else
                    verify_failed=1
                    echo "   [FAIL] verify FAILED for $out — surface:" >&2
                    echo "$verify_out" | tail -n 5 | sed 's/^/          /' >&2
                fi
            fi
        else
            echo "   [ERR] zmbc-encoder failed for $out" >&2
            verify_failed=1
        fi
    done

    # Drop the per-family maps so the next family iteration starts clean.
    unset BATCH_MEMBERS BATCH_FIRST_KEY
done

echo
echo "== summary =="
echo "   emitted:        $emitted_count concat output(s) into $AVI_MZBC/"
echo "   families w/ ≥2: ${families_concat[*]:-none}"
echo "   families solo:  ${families_solo[*]:-none}"
echo "   (verify picks   up new outputs automatically via the existing"
echo "    'avi-zmbc/*.zmbc' glob in scripts/zmbc-encode.sh verify.)"

if [[ $emitted_count -eq 0 ]]; then
    echo "   NOTE: no ≥2 sub-batch was found — see per-family diagnostics above." >&2
    exit 1
fi
if [[ $verify_failed -ne 0 ]]; then
    echo "   NOTE: at least one verify step FAILED; outputs are NOT bit-rot-free." >&2
    exit 1
fi
exit 0
