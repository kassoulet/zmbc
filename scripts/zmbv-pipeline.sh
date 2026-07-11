#!/usr/bin/env bash
#
# zmbv-pipeline — run inspect + repack on ZMBV AVI captures.
#
# Usage:
#   scripts/zmbv-pipeline.sh [options] [<input.avi> ...]
#
# By default processes every .avi in avi-raw/.  Explicit paths skip that.
#
# Each input file is:
#   1. Analysed via zmbv-inspect on the original AVI  → reports/<stem>.report.html
#   2. Repacked (ZMBV zlib 9 + FLAC level 8)         → avi-repack/<stem>.mkv
#
# Requirements: ffmpeg with zmbv encoder, zmbv-inspect built.

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)

# Locate zmbv-inspect: check PATH first, then common target dirs.
find_zmbv_inspect() {
    if command -v zmbv-inspect >/dev/null 2>&1; then
        echo "zmbv-inspect"
        return
    fi
    for dir in "$script_dir/../target/debug" "$script_dir/../target/release" \
               /home/gautier/target/debug /home/gautier/target/release; do
        if [[ -x "$dir/zmbv-inspect" ]]; then
            echo "$dir/zmbv-inspect"
            return
        fi
    done
    echo ""
}
ZMBV_INSPECT=$(find_zmbv_inspect)

# ── Repack a ZMBV+PCM AVI → maximally-compressed ZMBV (zlib 9) + FLAC MKV ──
# Inlined here from the former `scripts/zmbv-prepack.sh` so the pipeline
# stays self-contained. `set -e` is active in the caller, so we `return`
# rather than `exit` to keep the per-file loop's warn-and-continue semantics.
#
# Args:
#   $1 — input AVI path (caller has already verified it exists).
#   $2 — output MKV path (caller has already chosen the destination).
# Returns:
#   66 — file existence (shouldn't happen, caller checks)
#   69 — ffmpeg missing on PATH
#   70 — ffmpeg installed but `zmbv` encoder not advertised
#   *   — anything ffmpeg returns on encode failure
zmbv_repack() {
    local input=$1
    local output=$2

    if ! command -v ffmpeg >/dev/null 2>&1; then
        cat >&2 <<'EOF'
zmbv-pipeline: ffmpeg not found on PATH.

  Install ffmpeg ≥ 4.x built with the zmbv encoder:
    Linux:  apt install ffmpeg  /  dnf install ffmpeg
    macOS:  brew install ffmpeg
    Source: https://ffmpeg.org/download.html
EOF
        return 69
    fi

    # Some distro builds of ffmpeg omit the zmbv encoder. Probe for it directly
    # so we fail fast with a clear message instead of dying deep inside libavcodec
    # mid-encode. `-w` keeps `zmbv` from accidentally matching a future codec
    # `zmbvfoo` that shares the prefix.
    if ! ffmpeg -hide_banner -encoders 2>/dev/null | grep -w zmbv >/dev/null; then
        cat >&2 <<'EOF'
zmbv-pipeline: the installed ffmpeg does not advertise a zmbv encoder.

  This script requires ffmpeg compiled with the zmbv codec. On Debian/Ubuntu
  the stock ffmpeg usually has it; on some distro splits (e.g. ffmpeg-light)
  it may be absent. Rebuild from source or install a full ffmpeg build.
EOF
        # Return 70 (deliberately above sysexits.h's 69 cap) keeps
        # ffmpeg-missing distinguishable from encoder-missing in CI logs.
        return 70
    fi

    # Warn before ffmpeg -y clobbers an existing file.
    if [[ -e "$output" ]]; then
        echo "zmbv-pipeline: warning — overwriting existing file: $output" >&2
    fi

    # Inspect input streams so we can give the user actionable diagnostics.
    probe=$(ffmpeg -hide_banner -i "$input" 2>&1 || true)
    # Check stream #0:0 specifically — `-map 0:v:0` only encodes that one, so a
    # multi-stream AVI where stream #1 is zmbv (but stream #0 isn't) would
    # otherwise sneak through this guard silently.
    if ! grep -qE 'Stream #0:0.*Video: zmbv' <<<"$probe"; then
        cat >&2 <<EOF
zmbv-pipeline: WARNING — input does not look like a ZMBV audio stream:

${probe}

Continuing anyway; ffmpeg will re-encode whatever the first video stream is.
EOF
    fi
    has_audio="no"
    if grep -q "Audio:" <<<"$probe"; then
        has_audio="yes"
    fi
    echo "zmbv-pipeline: detected audio stream: $has_audio" >&2

    # ── Re-pack ────────────────────────────────────────────────────────────
    # Maps:
    #   - 0:v:0        → first video stream (required)
    #   - 0:a:0?       → first audio stream, OPTIONAL via trailing `?`
    #
    # Codecs:
    #   - zmbv -compression_level 9   → tightest ZMBV packing
    #   - flac -compression_level 8   → matches `flac --best`
    # Container: Matroska (FLAC natively supported, unlike AVI).
    echo "zmbv-pipeline: $input → $output" >&2
    ffmpeg -hide_banner -loglevel error -stats -y \
        -i "$input" \
        -map 0:v:0 -c:v zmbv -compression_level 9 \
        -map 0:a:0? -c:a flac -compression_level 8 \
        -f matroska \
        "$output"

    local in_bytes out_bytes savings
    in_bytes=$(wc -c < "$input")
    out_bytes=$(wc -c < "$output")
    # Compute a savings percentage that reads correctly even when the re-encode
    # legitimately inflates the file (lossy edge cases on tiny inputs, e.g.
    # flac overhead > pcm payload). Diff sign decides "smaller" vs "larger".
    savings=$(awk -v a="$in_bytes" -v b="$out_bytes" '
        BEGIN {
            if (a <= 0) { print "0.0%"
            } else {
                diff = 100.0 * (a - b) / a
                if (diff < 0) printf "%.1f%% larger", -diff
                else if (diff == 0) print "0.0%% (no change)"
                else printf "%.1f%% smaller", diff
            }
        }')
    echo "zmbv-pipeline: wrote $output  (${in_bytes} → ${out_bytes} bytes, ${savings})" >&2
}

# ── inspect option passthrough ─────────────────────────────────────────────
inspect_opts=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --) shift; break ;;
        --select|--frames|-n)
            inspect_opts+=("$1" "$2")
            shift 2
            ;;
        --select=*|--frames=*|-n=*)
            inspect_opts+=("$1")
            shift
            ;;
        -h|--help)
            cat >&2 <<'EOF'
zmbv-pipeline: usage: zmbv-pipeline.sh [options] [<input.avi> ...]

For each file:
  1. inspect on the original AVI  → reports/<stem>.report.html
  2. repack into MKV               → avi-repack/<stem>.mkv

Options forwarded to zmbv-inspect:
  --select <largest|spaced>   frame selection mode  (default: largest)
  --frames  <N>               number of snapshots   (default: 5)
  -n <N>                      alias for --frames

zmbv-inspect is searched for on PATH, then target/debug/, target/release/.
If no input files are given, all avi-raw/*.avi are processed.
EOF
            exit 0
            ;;
        -*)
            echo "zmbv-pipeline: unknown option: $1" >&2
            exit 64
            ;;
        *)
            # Not an option — positional arg (input file)
            break
            ;;
    esac
done

if [[ $# -gt 0 ]]; then
    inputs=("$@")
else
    shopt -s nullglob
    inputs=(avi-raw/*.avi)
    if [[ ${#inputs[@]} -eq 0 ]]; then
        echo "zmbv-pipeline: no .avi files in avi-raw/ and no paths given" >&2
        exit 66
    fi
fi

mkdir -p avi-repack reports

for input in "${inputs[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-pipeline: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename "$input" .avi)
    stem=${stem%.*}
    repacked="avi-repack/${stem}.mkv"
    report="reports/${stem}.report.html"

    echo "=== $stem ==="

    if [[ -n "$ZMBV_INSPECT" ]]; then
        echo "  inspect: $input → $report"
        "$ZMBV_INSPECT" "$input" -o "$report" "${inspect_opts[@]}" || \
            echo "  inspect: zmbv-inspect failed (exit $?)" >&2
    else
        echo "  inspect skipped (zmbv-inspect not found on PATH or target/)"
    fi

    echo "  repack: $input → $repacked"
    zmbv_repack "$input" "$repacked" || \
        echo "  repack: failed (exit $?)" >&2
    echo
done
