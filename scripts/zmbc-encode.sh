#!/usr/bin/env bash
#
# zmbc-encode — batch encode videos to .zmbc (mode 0 + mode 1).
#
# Usage:
#   scripts/zmbc-encode.sh [options] [<input-file> ...]
#
# Without positional arguments, processes every .mkv in avi-repack/.
# Each input file is encoded twice:
#   avi-zmbc/<stem>-m0.zmbc   (zlib baseline)
#   avi-zmbc/<stem>-m1.zmbc   (zstd deep-pack)
# Use --output-dir to change the destination.
#
# Requirements:
#   - zmbc-encoder built (cargo build --workspace)
#   - ffmpeg / ffprobe on PATH
#
# Options:
#   --output-dir DIR   Output directory for .zmbc files (default: avi-zmbc)
#   --force-pal8       Quantize to 256 colours (LOSSY for high-colour sources)
#   --keyframe-interval N  Every Nth frame is a keyframe (0=auto, default: 0)
#   --no-audio         Strip audio track
#   --no-footer        Omit footer seek index (disables random-access)
#   -h, --help         Show this help

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/.." && pwd)

# ── Locate zmbc-encoder binary ─────────────────────────────────────────────
find_encoder() {
    if command -v zmbc-encoder >/dev/null 2>&1; then
        echo "zmbc-encoder"
        return
    fi
    # Resolve the real cargo target directory (honours CARGO_TARGET_DIR).
    target_dir=$(cargo metadata --no-deps --format-version 1 2>/dev/null \
        | python3 -c "import sys,json; print(json.load(sys.stdin)['target_directory'])")
    if [[ -x "$target_dir/release/zmbc-encoder" ]]; then
        echo "$target_dir/release/zmbc-encoder"
        return
    fi
    if [[ -x "$target_dir/debug/zmbc-encoder" ]]; then
        echo "$target_dir/debug/zmbc-encoder"
        return
    fi
    # Fallback: local target/ dirs (cargo >= 1.76 defaults).
    for dir in "$project_root/target/release" "$project_root/target/debug"; do
        if [[ -x "$dir/zmbc-encoder" ]]; then
            echo "$dir/zmbc-encoder"
            return
        fi
    done
    echo ""
}
ENCODER=$(find_encoder)
if [[ -z "$ENCODER" ]]; then
    echo "zmbc-encode: zmbc-encoder binary not found." >&2
    echo "  Build it first: cargo build --release --workspace" >&2
    exit 1
fi

# ── Defaults ────────────────────────────────────────────────────────────────
OUTPUT_DIR="avi-zmbc"
FORCE_PAL8=""
KEYFRAME_INTERVAL=""
NO_AUDIO=""
NO_FOOTER=""
USER_INPUTS=()

# ── Argument parsing ────────────────────────────────────────────────────────
while [[ $# -gt 0 ]]; do
    case $1 in
        --output-dir) OUTPUT_DIR="$2"; shift 2 ;;
        --force-pal8) FORCE_PAL8="--force-pal8"; shift ;;
        --keyframe-interval) KEYFRAME_INTERVAL="--keyframe-interval $2"; shift 2 ;;
        --no-audio) NO_AUDIO="--no-audio"; shift ;;
        --no-footer) NO_FOOTER="--no-footer"; shift ;;
        -h|--help)
            cat >&2 <<'EOF'
zmbc-encode — batch encode videos to .zmbc (mode 0 + mode 1)

Usage: scripts/zmbc-encode.sh [options] [<input-file> ...]

Positional arguments (optional):
  One or more video files to encode.  Default: avi-repack/*.mkv.

Each input is encoded twice:
  avi-zmbc/<stem>-m0.zmbc   (zlib baseline)
  avi-zmbc/<stem>-m1.zmbc   (zstd deep-pack)

Options:
  --output-dir DIR        Output directory  (default: avi-zmbc)
  --force-pal8            Quantize to 256 colours (LOSSY for high-colour src)
  --keyframe-interval N   Every Nth frame a keyframe (0=auto)
  --no-audio              Strip audio track
  --no-footer             Omit footer seek index
  -h, --help              Show this help

Requirements: zmbc-encoder on PATH or under target/release/ or target/debug/.
EOF
            exit 0
            ;;
        --) shift; break ;;
        -*) echo "zmbc-encode: unknown option: $1" >&2; exit 64 ;;
        *) USER_INPUTS+=("$1"); shift ;;
    esac
done

# ── Input list ──────────────────────────────────────────────────────────────
if [[ ${#USER_INPUTS[@]} -gt 0 ]]; then
    INPUTS=("${USER_INPUTS[@]}")
else
    shopt -s nullglob
    INPUTS=(avi-repack/*.mkv)
    if [[ ${#INPUTS[@]} -eq 0 ]]; then
        echo "zmbc-encode: no input files given and no .mkv files in avi-repack/" >&2
        exit 66
    fi
fi

mkdir -p "$OUTPUT_DIR"

# ── Encode each input (parallel, scaled to CPU cores) ─────────────────────
max_jobs=1

encode_job() {
    local input=$1 mode=$2 output=$3
    echo "  mode $mode: $input → $output"
    # shellcheck disable=SC2086
    if "$ENCODER" pack \
        --from-video "$input" \
        -o "$output" \
        -m "$mode" \
        $FORCE_PAL8 \
        $KEYFRAME_INTERVAL \
        $NO_AUDIO \
        $NO_FOOTER; then
        echo "    done: $(wc -c < "$output") bytes"
    else
        echo "    FAILED: $output" >&2
    fi
}

for input in "${INPUTS[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbc-encode: skipping — no such file: $input" >&2
        continue
    fi

    stem=$(basename "$input")
    stem=${stem%.*}
    echo "=== $stem ==="

    for mode in 0 1; do
        output="$OUTPUT_DIR/${stem}-m${mode}.zmbc"

        encode_job "$input" "$mode" "$output" &

        # Throttle: wait for a slot when at capacity.
        while (( $(jobs -r | wc -l) >= max_jobs )); do
            wait -n
        done
    done
done

wait
echo
