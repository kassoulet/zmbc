#!/usr/bin/env bash
#
# zmbv-import — run inspect + repack on ZMBV AVI captures.
#
# Usage:
#   scripts/zmbv-import.sh [options] [<input.avi> ...]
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
project_root=$(cd "$script_dir/.." && pwd)

# Locate zmbv-inspect: check PATH first, then cargo metadata target dir,
# then local $project_root/target (same resolution as zmbc-encode.sh).
find_zmbv_inspect() {
    if command -v zmbv-inspect >/dev/null 2>&1; then
        echo "zmbv-inspect"
        return
    fi
    # Resolve the real cargo target directory (honours CARGO_TARGET_DIR).
    local target_dir
    target_dir=$(cargo metadata --no-deps --format-version 1 2>/dev/null \
        | python3 -c "import sys,json; print(json.load(sys.stdin)['target_directory'])")
    if [[ -n "$target_dir" ]]; then
        if [[ -x "$target_dir/release/zmbv-inspect" ]]; then
            echo "$target_dir/release/zmbv-inspect"
            return
        fi
        if [[ -x "$target_dir/debug/zmbv-inspect" ]]; then
            echo "WARNING: using DEBUG build ($target_dir/debug/zmbv-inspect) — inspect will be slower." >&2
            echo "  Build the release binary first: cargo build --release -p zmbc-inspect" >&2
            echo "$target_dir/debug/zmbv-inspect"
            return
        fi
    fi
    # Fallback: local target/ dirs (cargo >= 1.76 defaults).
    if [[ -x "$project_root/target/release/zmbv-inspect" ]]; then
        echo "$project_root/target/release/zmbv-inspect"
        return
    fi
    if [[ -x "$project_root/target/debug/zmbv-inspect" ]]; then
        echo "WARNING: using DEBUG build ($project_root/target/debug/zmbv-inspect) — inspect will be slower." >&2
        echo "  Build the release binary first: cargo build --release -p zmbc-inspect" >&2
        echo "$project_root/target/debug/zmbv-inspect"
        return
    fi
    echo ""
}
ZMBV_INSPECT=$(find_zmbv_inspect)

# Repack a ZMBV+PCM AVI → maximally-compressed ZMBV (zlib 9) + FLAC MKV.
# Returns (not exits) so the parent's `set -e` + per-file `|| warn` keeps
# the loop alive on errors. Return codes: 69 (no ffmpeg), 70 (no zmbv enc),
# * (ffmpeg encode failure).
zmbv_repack() {
    local input=$1
    local output=$2

    if ! command -v ffmpeg >/dev/null 2>&1; then
        cat >&2 <<'EOF'
zmbv-import: ffmpeg not found on PATH.

  Install ffmpeg ≥ 4.x built with the zmbv encoder:
    Linux:  apt install ffmpeg  /  dnf install ffmpeg
    macOS:  brew install ffmpeg
    Source: https://ffmpeg.org/download.html
EOF
        return 69
    fi

    # `-w zmbv` avoids false matches against a hypothetical `zmbvfoo` codec.
    if ! ffmpeg -hide_banner -encoders 2>/dev/null | grep -w zmbv >/dev/null; then
        cat >&2 <<'EOF'
zmbv-import: the installed ffmpeg does not advertise a zmbv encoder.

  This script requires ffmpeg compiled with the zmbv codec. On Debian/Ubuntu
  the stock ffmpeg usually has it; on some distro splits (e.g. ffmpeg-light)
  it may be absent. Rebuild from source or install a full ffmpeg build.
EOF
        return 70
    fi

    # Probe stream #0:0 specifically — `-map 0:v:0` only encodes that one,
    # so a multi-stream AVI where stream #1 is zmbv (but #0 isn't) would
    # otherwise sneak past this guard silently.
    probe=$(ffmpeg -hide_banner -i "$input" 2>&1 || true)
    if ! grep -qE 'Stream #0:0.*Video: zmbv' <<<"$probe"; then
        cat >&2 <<EOF
zmbv-import: WARNING — input does not look like a ZMBV video stream:

${probe}

Continuing anyway; ffmpeg will re-encode whatever the first video stream is.
EOF
    fi
    has_audio="no"
    if grep -q "Audio:" <<<"$probe"; then
        has_audio="yes"
    fi
    echo "zmbv-import: detected audio stream: $has_audio" >&2

    # FLAC-in-Matroska: AVI doesn't natively support FLAC; mkv does.
    echo "zmbv-import: $input → $output" >&2
    ffmpeg -hide_banner -loglevel error -stats -y \
        -i "$input" \
        -map 0:v:0 -c:v zmbv -compression_level 9 \
        -map "0:a:0?" -c:a flac -compression_level 8 \
        -f matroska \
        "$output"

    local in_bytes out_bytes savings
    in_bytes=$(wc -c < "$input")
    out_bytes=$(wc -c < "$output")
    # Sign chosen to read correctly even when re-encode inflates (tiny inputs).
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
    echo "zmbv-import: wrote $output  (${in_bytes} → ${out_bytes} bytes, ${savings})" >&2
}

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
zmbv-import: usage: zmbv-import.sh [options] [<input.avi> ...]

For each file:
  1. inspect on the original AVI  → reports/<stem>.report.html
  2. repack into MKV               → avi-repack/<stem>.mkv

Options forwarded to zmbv-inspect:
  --select <largest|spaced>   frame selection mode  (default: largest)
  --frames  <N>               number of snapshots   (default: 5)
  -n <N>                      alias for --frames

zmbv-inspect is searched for on PATH, then target/release/, target/debug/.
If no input files are given, all avi-raw/*.avi are processed.
EOF
            exit 0
            ;;
        -*)
            echo "zmbv-import: unknown option: $1" >&2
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
        echo "zmbv-import: no .avi files in avi-raw/ and no paths given" >&2
        exit 66
    fi
fi

mkdir -p avi-repack reports

for input in "${inputs[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-import: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename "$input" .avi)
    stem=${stem%.*}
    repacked="avi-repack/${stem}.mkv"
    report="reports/${stem}.report.html"

    echo "=== $stem ==="

    if [[ -f "$report" ]]; then
        echo "  inspect: skipping — $report already exists"
    elif [[ -n "$ZMBV_INSPECT" ]]; then
        echo "  inspect: $input → $report"
        "$ZMBV_INSPECT" "$input" -o "$report" "${inspect_opts[@]}" || \
            echo "  inspect: zmbv-inspect failed (exit $?)" >&2
    else
        echo "  inspect skipped (zmbv-inspect not found on PATH or target/)"
    fi

    if [[ -f "$repacked" ]]; then
        echo "  repack: skipping — $repacked already exists"
    else
        echo "  repack: $input → $repacked"
        zmbv_repack "$input" "$repacked" || \
            echo "  repack: failed (exit $?)" >&2
    fi
    echo
done
