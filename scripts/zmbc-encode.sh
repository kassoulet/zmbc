#!/usr/bin/env bash
#
# zmbc-encode — batch encode videos to .zmbc (mode 0 + mode 1).
#
# Usage:
#   scripts/zmbc-encode.sh [options] [<input-file> ...]
#
# Without positional arguments, processes every .mkv in avi-repack/.
# Each input file is encoded twice:
#   avi-zmbc/<stem>-m0.zmbc (zlib baseline) + avi-zmbc/<stem>-m0.html (HTML report)
#   avi-zmbc/<stem>-m1.zmbc (zstd deep-pack) + avi-zmbc/<stem>-m1.html (HTML report)
# The report path is derived from the .zmbc output path by replacing the
# `.zmbc` extension with `.html`. Use --no-report to skip them, or
# --report-dir DIR to write all reports into a single folder instead of
# next to each .zmbc (e.g. `--report-dir avi-zmbc/reports/`).
# Use --output-dir to change the destination of the .zmbc files.
#
# Requirements:
#   - zmbc-encoder built (cargo build --workspace)
#   - ffmpeg / ffprobe on PATH
#
# Options:
#   --output-dir DIR   Output directory for .zmbc files (default: avi-zmbc)
#   --report-dir DIR   Override report location: write all .html reports
#                      into DIR/<stem>-m{N}.html instead of next to each
#                      .zmbc. Mutually compatible with the default report
#                      ON; combine with --no-report to skip reports entirely.
#   --force-pal8       Quantize to 256 colours (LOSSY for high-colour sources)
#   --keyframe-interval N  Every Nth frame is a keyframe (0=auto, default: 0)
#   --no-audio         Strip audio track
#   --no-footer        Omit footer seek index (disables random-access)
#   --no-report        Skip the per-output HTML report (default: report is ON)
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
REPORT_DIR=""           # empty = sibling-of-.zmbc (default); set = custom dir
FORCE_PAL8=""
KEYFRAME_INTERVAL=""
NO_AUDIO=""
NO_FOOTER=""
GENERATE_REPORT=1   # default ON; --no-report sets this to 0
USER_INPUTS=()

# ── Argument parsing ────────────────────────────────────────────────────────
while [[ $# -gt 0 ]]; do
    case $1 in
        --output-dir) OUTPUT_DIR="$2"; shift 2 ;;
        --report-dir) REPORT_DIR="$2"; shift 2 ;;
        --force-pal8) FORCE_PAL8="--force-pal8"; shift ;;
        --keyframe-interval) KEYFRAME_INTERVAL="--keyframe-interval $2"; shift 2 ;;
        --no-audio) NO_AUDIO="--no-audio"; shift ;;
        --no-footer) NO_FOOTER="--no-footer"; shift ;;
        --no-report) GENERATE_REPORT=0; shift ;;
        -h|--help)
            cat >&2 <<'EOF'
zmbc-encode — batch encode videos to .zmbc (mode 0 + mode 1)

Usage: scripts/zmbc-encode.sh [options] [<input-file> ...]

Positional arguments (optional):
  One or more video files to encode.  Default: avi-repack/*.mkv.

Each input is encoded twice:
  avi-zmbc/<stem>-m0.zmbc (zlib baseline) + avi-zmbc/<stem>-m0.html (HTML report)
  avi-zmbc/<stem>-m1.zmbc (zstd deep-pack) + avi-zmbc/<stem>-m1.html (HTML report)

Options:
  --output-dir DIR        Output directory  (default: avi-zmbc)
  --report-dir DIR        Override report location: write all .html reports
                          into DIR/<stem>-m{N}.html instead of next to each
                          .zmbc (e.g. `--report-dir avi-zmbc/reports/`).
                          Combine with --no-report to skip reports entirely.
  --force-pal8            Quantize to 256 colours (LOSSY for high-colour src)
  --keyframe-interval N   Every Nth frame a keyframe (0=auto)
  --no-audio              Strip audio track
  --no-footer             Omit footer seek index
  --no-report             Skip the per-output HTML report (default: on)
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
# Only create the custom report dir when the user asked for it
# (--report-dir); the default sibling layout needs no extra dir.
if [[ -n "$REPORT_DIR" ]]; then
    mkdir -p "$REPORT_DIR"
fi

# ── Encode each input (parallel, scaled to CPU cores) ─────────────────────
max_jobs=1

encode_job() {
    local input=$1 mode=$2 output=$3
    # Derive the report path:
    #   default:       foo.zmbc → ./foo.html              (sibling of the .zmbc)
    #   --report-dir:  foo.zmbc → $REPORT_DIR/foo.html    (all reports in one folder)
    # The filename stem is the same in both cases (e.g. `foo-m0.html`),
    # so a downstream `find . -name '*.html' | sort` returns reports
    # in deterministic order regardless of which layout was used.
    local report_path=""
    local report_arg=()
    if (( GENERATE_REPORT )); then
        local report_filename
        report_filename=$(basename "$output" .zmbc).html
        if [[ -n "$REPORT_DIR" ]]; then
            report_path="$REPORT_DIR/$report_filename"
        else
            report_path="${output%.zmbc}.html"
        fi
        report_arg=(--report "$report_path")
    fi
    echo "  mode $mode: $input → $output"
    # shellcheck disable=SC2086
    if "$ENCODER" pack \
        --from-video "$input" \
        -o "$output" \
        -m "$mode" \
        "${report_arg[@]}" \
        $FORCE_PAL8 \
        $KEYFRAME_INTERVAL \
        $NO_AUDIO \
        $NO_FOOTER; then
        if (( GENERATE_REPORT )); then
            echo "    done: $(wc -c < "$output") bytes + report $report_path"
        else
            echo "    done: $(wc -c < "$output") bytes"
        fi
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
