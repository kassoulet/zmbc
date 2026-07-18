#!/usr/bin/env bash
#
# zmbv-benchmark — pack every test fixture through both ZMBC modes,
# compare against original and repacked sources, and print a report.
#
# Usage:
#   scripts/zmbv-benchmark.sh [options] [<input-file> ...]
#
# Without positional arguments, processes all available fixtures:
#   - zmbc-encoder/test-fixtures/*.mkv             (hand-curated short clips)
#   - zmbc-encoder/test-fixtures/generated/*.mkv   (longer 60s clips)
#   - avi-raw/*.avi                             (original DOSBox captures)
#
# For each input, the script creates:
#   <stem>_m0.zmbc   — ZMBC Mode 0 (zlib)
#   <stem>_m1.zmbc   — ZMBC Mode 1 (zstd)
#   <stem>_m0.html   — per-pack HTML report for m0 (zmbc-encoder --report)
#   <stem>_m1.html   — per-pack HTML report for m1 (zmbc-encoder --report)
# The per-pack reports use the same sibling-of-.zmbc layout as
# scripts/zmbc-encode.sh, and accept the same --no-report / --report-dir
# overrides for batch control.
#
# For AVI sources, the script also compares against the corresponding
# avi-repack/<stem>.mkv (produced by zmbv-repack.sh) if it exists.
#
# Output: written to stdout AND to $OUTPUT_DIR/benchmark-report.md,
#   together with all .zmbc files and the raw row data. Everything is
#   preserved after the script exits so each run is fully inspectable.
#
# Options:
#   --output DIR        Directory for ZMBC files + benchmark-report.md
#                       (default: $project_root/benchmark-output/<timestamp>)
#   --report FILE       Write the benchmark markdown report to FILE
#                       (default: $OUTPUT_DIR/benchmark-report.md).
#                       Distinct from --report-dir below: this is the
#                       per-run benchmark report, not the per-pack
#                       encoder HTML report.
#   --report-dir DIR    Override the location of the per-pack encoder
#                       HTML reports. Default: sibling-of-.zmbc
#                       (e.g. <stem>_m0.html next to <stem>_m0.zmbc).
#                       With --report-dir, all per-pack reports go
#                       into DIR/<stem>_m{N}.html instead.
#   --no-report         Skip the per-pack encoder HTML report for
#                       every input (the benchmark markdown report
#                       is still written).
#   --skip-m1           Skip Mode 1 (zstd) packing to save time
#   --archive           Save run to reports/ for historical tracking (default)
#   --no-archive         Skip archiving this run
#   -h, --help          Show this help
#
# Requirements:
#   - cargo (Rust toolchain) with zmbc-encoder built (release preferred)
#   - zmbc-inspect built (release preferred) — needed for decode benchmarks
#   - /usr/bin/time (GNU time) — needed for memory measurement
#   - ffmpeg / ffprobe on PATH
#   - zmbv-repack.sh on PATH (for AVI repack comparison)

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/.." && pwd)

# ── Defaults ──────────────────────────────────────────────────────────────
TIMESTAMP="$(date '+%Y%m%d-%H%M%S')-$$"
OUTPUT_DIR="$project_root/benchmark-output/$TIMESTAMP"
ARCHIVE_DIR=""    # set to reports/... when --archive is used
ARCHIVE_ENABLED=1     # default ON; --no-archive sets to 0
SKIP_M1=false
GENERATE_REPORT=1       # default ON; --no-report sets this to 0
REPORT_DIR=""           # empty = sibling-of-.zmbc (default); set = custom dir

# ── Help text ─────────────────────────────────────────────────────────────
show_help() {
    cat <<'EOF'
zmbv-benchmark — pack every test fixture through both ZMBC modes,
compare against original and repacked sources, and print a report.

Usage:
  scripts/zmbv-benchmark.sh [options] [<input-file> ...]

Without positional arguments, processes all available fixtures:
  - zmbc-encoder/test-fixtures/*.mkv             (short clips)
  - zmbc-encoder/test-fixtures/generated/*.mkv   (long 60s clips)
  - avi-raw/*.avi                             (original DOSBox captures)

Options:
  --output DIR        Output directory for ZMBC files (default:
                      $project_root/benchmark-output/<timestamp>)
  --report FILE       Write the benchmark markdown report to FILE
                      (default: $OUTPUT_DIR/benchmark-report.md).
                      Distinct from --report-dir below.
  --report-dir DIR    Override the location of the per-pack encoder
                      HTML reports (default: sibling-of-.zmbc).
                      E.g. `--report-dir $OUTPUT_DIR/reports/` collects
                      all <stem>_m{N}.html in one folder.
  --no-report         Skip the per-pack encoder HTML report for
                      every input. Benchmark markdown report still
                      written.
  --skip-m1           Skip Mode 1 (zstd) packing to save time
  --archive           Save run to reports/ for historical tracking (default)
  --no-archive         Skip archiving this run
  -h, --help          Show this help
EOF
}

# ── Argument parsing ─────────────────────────────────────────────────────
USER_INPUTS=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --output) OUTPUT_DIR="$2"; shift 2 ;;
        --report) REPORT_FILE="$2"; shift 2 ;;
        --report-dir) REPORT_DIR="$2"; shift 2 ;;
        --no-report) GENERATE_REPORT=0; shift ;;
        --archive) ARCHIVE_ENABLED=1; shift ;;
        --no-archive) ARCHIVE_ENABLED=0; shift ;;
        --skip-m1) SKIP_M1=true; shift ;;
        -h|--help) show_help; exit 0 ;;
        --) shift; break ;;
        -*)
            echo "zmbv-benchmark: unknown option: $1" >&2
            exit 64
            ;;
        *) USER_INPUTS+=("$1"); shift ;;
    esac
done

# Lazy-default REPORT_FILE so:
#   - default behavior writes to $OUTPUT_DIR/benchmark-report.md,
#   - --output X reroutes the report to X/benchmark-report.md,
#   - --report FILE (if given) still wins because arg parsing set it
#     before this line runs (the := form only assigns when empty).
: "${REPORT_FILE:=$OUTPUT_DIR/benchmark-report.md}"

# ── Locate zmbc-encoder binary ───────────────────────────────────────────────
find_zmbv_pack() {
    if [[ -x "$project_root/target/release/zmbc-encoder" ]]; then
        echo "$project_root/target/release/zmbc-encoder"
    elif [[ -x "$project_root/target/debug/zmbc-encoder" ]]; then
        echo "WARNING: using DEBUG build ($project_root/target/debug/zmbc-encoder) — encoding will be 10-50× slower." >&2
        echo "  Build the release binary first: cargo build --release --workspace" >&2
        echo "$project_root/target/debug/zmbc-encoder"
    elif command -v zmbc-encoder >/dev/null 2>&1; then
        echo "zmbc-encoder"
    else
        echo ""
    fi
}
ZMBV_PACK=$(find_zmbv_pack)
if [[ -z "$ZMBV_PACK" ]]; then
    echo "ERROR: zmbc-encoder binary not found. Build the workspace first:" >&2
    echo "  cargo build --release --workspace" >&2
    exit 1
fi

# ── Locate zmbc-inspect binary ────────────────────────────────────────────
find_zmbc_inspect() {
    local candidates=()
    if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
        candidates+=("$CARGO_TARGET_DIR/release/zmbc-inspect")
        candidates+=("$CARGO_TARGET_DIR/debug/zmbc-inspect")
    fi
    candidates+=("$project_root/target/release/zmbc-inspect")
    candidates+=("$project_root/target/debug/zmbc-inspect")
    if command -v zmbc-inspect >/dev/null 2>&1; then
        echo "zmbc-inspect"
        return
    fi
    for c in "${candidates[@]}"; do
        if [[ -x "$c" ]]; then
            echo "$c"
            return
        fi
    done
    echo ""
}
ZMBV_INSPECT=$(find_zmbc_inspect)
if [[ -z "$ZMBV_INSPECT" ]]; then
    echo "WARNING: zmbc-inspect not found — decode benchmarks will be skipped. Build with:" >&2
    echo "  cargo build --release -p zmbc-inspect" >&2
fi

# ── Locate zmbv-repack.sh ────────────────────────────────────────────────
ZMBV_REPACK="$script_dir/zmbv-repack.sh"

# ── Build input list ──────────────────────────────────────────────────────
declare -a INPUTS=()
if [[ ${#USER_INPUTS[@]} -gt 0 ]]; then
    INPUTS=("${USER_INPUTS[@]}")
else
    shopt -s nullglob
    # Short hand-curated fixtures
    for f in "$project_root/zmbc-encoder/test-fixtures/"*.mkv; do
        INPUTS+=("$f")
    done
    # Long generated fixtures
    for f in "$project_root/zmbc-encoder/test-fixtures/generated/"*.mkv; do
        INPUTS+=("$f")
    done
    # Original AVI captures
    for f in "$project_root/avi-raw/"*.avi; do
        INPUTS+=("$f")
    done
fi

if [[ ${#INPUTS[@]} -eq 0 ]]; then
    echo "zmbv-benchmark: no input files found" >&2
    exit 66
fi

mkdir -p "$OUTPUT_DIR"
# Only create the custom report dir when the user asked for it
# (--report-dir); the default sibling layout needs no extra dir.
if [[ -n "$REPORT_DIR" ]]; then
    mkdir -p "$REPORT_DIR"
fi

# ── Temporary file for report lines ───────────────────────────────────────
REPORT_TMP="$OUTPUT_DIR/.report-rows.tmp"
HEADER_TMP="$OUTPUT_DIR/.report-header.tmp"

# ── Helper: human-readable size ──────────────────────────────────────────
human_size() {
    local bytes=$1
    if [[ -z "$bytes" || "$bytes" -le 0 ]]; then
        echo "0B"
    elif (( bytes >= 1073741824 )); then
        echo "$(awk "BEGIN { printf \"%.1f\", $bytes/1073741824 }")G"
    elif (( bytes >= 1048576 )); then
        echo "$(awk "BEGIN { printf \"%.1f\", $bytes/1048576 }")M"
    elif (( bytes >= 1024 )); then
        echo "$(awk "BEGIN { printf \"%.1f\", $bytes/1024 }")K"
    else
        echo "${bytes}B"
    fi
}

# ── Helper: ffprobe one field ─────────────────────────────────────────────
ffprobe_field() {
    local file=$1 field=$2
    ffprobe -v error -select_streams v:0 -show_entries "stream=$field" \
        -of csv=p=0 "$file" 2>/dev/null | head -1
}

# ── Helper: probe audio info ──────────────────────────────────────────────
ffprobe_audio() {
    local file=$1
    local rate channels
    rate=$(ffprobe -v error -select_streams a:0 -show_entries stream=sample_rate \
        -of csv=p=0 "$file" 2>/dev/null | head -1)
    channels=$(ffprobe -v error -select_streams a:0 -show_entries stream=channels \
        -of csv=p=0 "$file" 2>/dev/null | head -1)
    if [[ -n "$rate" && -n "$channels" ]]; then
        echo "${rate}Hz/${channels}ch"
    else
        echo "none"
    fi
}

# ── Helper: estimate raw framebuffer size ────────────────────────────────
raw_frame_size() {
    local file=$1
    local w h bpp
    w=$(ffprobe_field "$file" width) || w=0
    h=$(ffprobe_field "$file" height) || h=0
    local pix_fmt
    pix_fmt=$(ffprobe_field "$file" pix_fmt) || pix_fmt=""
    case "$pix_fmt" in
        pal8|pal8le)       bpp=1 ;;
        rgb555le|rgb555)   bpp=2 ;;
        rgb565le|rgb565)   bpp=2 ;;
        bgr24)             bpp=3 ;;
        bgra|argb|rgba)    bpp=4 ;;
        *)                 bpp=4 ;;  # assume 32-bit worst case
    esac
    echo $(( w * h * bpp ))
}

# ── Helper: get frame count ───────────────────────────────────────────────
frame_count() {
    local file=$1
    local nb
    nb=$(ffprobe -v error -select_streams v:0 -show_entries stream=nb_frames \
        -of csv=p=0 "$file" 2>/dev/null | head -1)
    if [[ -z "$nb" || "$nb" == "N/A" ]]; then
        # Fall back to estimate from duration
        local dur fps
        dur=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$file" 2>/dev/null | head -1)
        fps=$(ffprobe_field "$file" avg_frame_rate)
        if [[ -n "$dur" && -n "$fps" && "$fps" != "0/0" && "$fps" != "N/A" ]]; then
            if [[ "$fps" == */* ]]; then
                local num den
                IFS='/' read -r num den <<< "$fps"
                if [[ -n "$num" && -n "$den" && "$den" -gt 0 ]]; then
                    nb=$(awk "BEGIN { printf \"%.0f\", $dur * $num / $den }")
                fi
            else
                nb=$(awk "BEGIN { printf \"%.0f\", $dur * $fps }")
            fi
        fi
    fi
    echo "${nb:-0}"
}

# ── Pack one input → one ZMBC ─────────────────────────────────────────────
pack_one() {
    local input=$1 output=$2 mode=$3 label=$4
    echo "  → pack $label ..." >&2
    # Derive the per-pack encoder HTML report path:
    #   default:       foo_m0.zmbc → ./foo_m0.html          (sibling of the .zmbc)
    #   --report-dir:  foo_m0.zmbc → $REPORT_DIR/foo_m0.html (collected in one dir)
    # Mirrors scripts/zmbc-encode.sh so the report feature is uniformly
    # available across the project's batch tooling.
    local report_path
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
    local start elapsed
    start=$(date +%s%N)
    if "$ZMBV_PACK" pack --from-video "$input" -o "$output" -m "$mode" "${report_arg[@]}"; then
        elapsed=$(($(date +%s%N) - start))
        local bytes
        bytes=$(wc -c < "$output")
        local elapsed_s
        elapsed_s=$(awk "BEGIN { printf \"%.1f\", $elapsed / 1000000000 }")
        echo "$bytes|$elapsed_s"
    else
        echo "FAIL|0"
    fi
}

# ── Benchmark decode time + memory ──────────────────────────────────────
# Runs zmbc-inspect --bench via /usr/bin/time -v and parses the output.
# Returns: "<time_seconds>|<peak_rss_kb>" or "FAIL|FAIL".
bench_decode() {
    local zmbc_file=$1
    local label=$2
    echo "  → bench $label ..." >&2

    local decode_tmp mem_tmp
    decode_tmp=$(mktemp)
    mem_tmp=$(mktemp)

    if [[ -z "$ZMBV_INSPECT" ]]; then
        echo "FAIL|FAIL"
        rm -f "$decode_tmp" "$mem_tmp"
        return
    fi

    if /usr/bin/time -v "$ZMBV_INSPECT" zmbc "$zmbc_file" --bench > "$decode_tmp" 2>"$mem_tmp"; then
        local dec_time
        dec_time=$(awk '/^bench:/ {val=$NF; sub(/s$/, "", val); print val}' "$decode_tmp")
        local dec_mem_kb
        dec_mem_kb=$(grep 'Maximum resident set size' "$mem_tmp" | awk '{print $NF}')
        echo "${dec_time:-FAIL}|${dec_mem_kb:-FAIL}"
    else
        echo "FAIL|FAIL"
    fi

    rm -f "$decode_tmp" "$mem_tmp"
}

# ── Probe source info ─────────────────────────────────────────────────────
probe_source() {
    local file=$1
    local w h raw_bytes nb_frames total_raw
    w=$(ffprobe_field "$file" width)
    h=$(ffprobe_field "$file" height)
    pix_fmt=$(ffprobe_field "$file" pix_fmt)
    fps=$(ffprobe_field "$file" avg_frame_rate)
    nb_frames=$(frame_count "$file")
    raw_bytes=$(raw_frame_size "$file")
    total_raw=$(( raw_bytes * nb_frames ))
    audio=$(ffprobe_audio "$file")
    echo "$w|$h|$pix_fmt|$fps|$nb_frames|$total_raw|$audio"
}

# ── Collect results for one input ──────────────────────────────────────────
benchmark_one() {
    local input=$1
    local stem
    stem=$(basename "$input")
    stem=${stem%.*}

    # Determine input type for grouping
    local category="mkv"
    if [[ "$input" == *.avi ]]; then
        category="avi-raw"
    elif [[ "$input" == *generated* ]]; then
        category="generated"
    elif [[ "$input" == *test-fixtures/*.mkv ]]; then
        category="fixture"
    fi

    echo "" >&2
    echo "=== $stem ($category) ===" >&2

    # ── Source probe ──────────────────────────────────────────────────
    IFS='|' read -r src_w src_h src_pix src_fps src_frames src_raw src_audio <<< "$(probe_source "$input")"
    src_size=$(wc -c < "$input")

    # ── Repack (only for AVI inputs) ──────────────────────────────────
    local repack_size="" repack_pct=""
    if [[ "$input" == *.avi ]]; then
        local repack_path="$project_root/avi-repack/${stem}.mkv"
        if [[ -f "$repack_path" ]]; then
            repack_size=$(wc -c < "$repack_path")
            if (( src_size > 0 )); then
                repack_pct=$(awk "BEGIN { printf \"%.1f\", 100.0 * $repack_size / $src_size }")
            fi
        fi
    fi

    # ── Mode 0 (zlib) ─────────────────────────────────────────────────
    local m0_out="$OUTPUT_DIR/${stem}_m0.zmbc"
    IFS='|' read -r m0_size m0_time <<< "$(pack_one "$input" "$m0_out" 0 "Mode 0")"
    local m0_dec_time="" m0_dec_mem=""
    if [[ -n "$m0_size" && "$m0_size" != "FAIL" ]]; then
        IFS='|' read -r m0_dec_time m0_dec_mem <<< "$(bench_decode "$m0_out" "Mode 0 decode")"
    fi

    # ── Mode 1 (zstd) ─────────────────────────────────────────────────
    local m1_size="" m1_time="" m1_dec_time="" m1_dec_mem=""
    if ! $SKIP_M1; then
        local m1_out="$OUTPUT_DIR/${stem}_m1.zmbc"
        IFS='|' read -r m1_size m1_time <<< "$(pack_one "$input" "$m1_out" 1 "Mode 1")"
        if [[ -n "$m1_size" && "$m1_size" != "FAIL" ]]; then
            IFS='|' read -r m1_dec_time m1_dec_mem <<< "$(bench_decode "$m1_out" "Mode 1 decode")"
        fi
    fi

    # ── Compute percentages ───────────────────────────────────────────
    local m0_vs_src="" m0_vs_raw="" m1_vs_src="" m1_vs_raw="" repack_vs_src=""
    if [[ -n "$m0_size" && "$m0_size" != "FAIL" && "$src_size" -gt 0 ]]; then
        m0_vs_src=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $m0_size / $src_size }")
    fi
    if [[ -n "$m0_size" && "$m0_size" != "FAIL" && "$src_raw" -gt 0 ]]; then
        m0_vs_raw=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $m0_size / $src_raw }")
    fi
    if [[ -n "$m1_size" && "$m1_size" != "FAIL" && "$src_size" -gt 0 ]]; then
        m1_vs_src=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $m1_size / $src_size }")
    fi
    if [[ -n "$m1_size" && "$m1_size" != "FAIL" && "$src_raw" -gt 0 ]]; then
        m1_vs_raw=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $m1_size / $src_raw }")
    fi

    # ── Emit report line ──────────────────────────────────────────────
    # Format (pipe-separated):
    #   category | stem | w×h | pix_fmt | fps | frames | src_size | raw_est |
    #   repack_size | repack_vs_src | m0_size | m0_time | m0_vs_src | m0_vs_raw |
    #   m1_size | m1_time | m1_vs_src | m1_vs_raw
    echo >> "$REPORT_TMP" \
        "${category}|${stem}|${src_w}x${src_h}|${src_pix}|${src_fps}|${src_frames}|"\
"${src_size}|${src_raw}|${src_audio}|"\
"${repack_size:-}|${repack_pct:-}|"\
"${m0_size:-}|${m0_time:-}|${m0_vs_src:-}|${m0_vs_raw:-}|"\
"${m0_dec_time:-}|${m0_dec_mem:-}|"\
"${m1_size:-}|${m1_time:-}|${m1_vs_src:-}|${m1_vs_raw:-}|"\
"${m1_dec_time:-}|${m1_dec_mem:-}"
}

# ── Print the report (main table) ───────────────────────────────────────
print_report() {
    local out_fd=${1:-1}  # default: stdout

    cat > "$HEADER_TMP" <<'HEADER'
# ZMBC Benchmark Report

Generated by `scripts/zmbv-benchmark.sh`

| Category | Fixture | Resolution | PixFmt | FPS | Frames | Source | Raw (est) | Audio | Repack | vsSrc | M0 zlib | M0/src | M0/raw | M0/s | M0 dec/s | M0 mem | M1 zstd | M1/src | M1/raw | M1/s | M1 dec/s | M1 mem |
|:---------|:--------|:----------:|:------:|:---:|:-----:|:-----:|:---------:|:-----:|:-----:|:----:|:-------:|:----:|:-----:|:------:|:--------:|:-----:|:-------:|:----:|:-----:|:------:|:--------:|:-----:|
HEADER
    cat "$HEADER_TMP" >&"$out_fd"

    for cat in "fixture" "generated" "avi-raw"; do
        while IFS='|' read -r c stem res pix fps frames src_size raw_raw audio \
            repack_size repack_pct \
            m0_size m0_time m0_vs_src m0_vs_raw \
            m0_dec_time m0_dec_mem \
            m1_size m1_time m1_vs_src m1_vs_raw \
            m1_dec_time m1_dec_mem; do

            [[ "$c" != "$cat" ]] && continue
            [[ -z "$stem" ]] && continue

            local src_h
            src_h=$(human_size "$src_size")
            local raw_h
            raw_h=$(human_size "$raw_raw")
            local repack_h="\u2014"
            [[ -n "$repack_size" ]] && repack_h="$(human_size "$repack_size")"
            local repack_pct_display="\u2014"
            [[ -n "$repack_pct" ]] && repack_pct_display="${repack_pct}%"

            local m0_h="FAIL" m0_vs_src_d="\u2014" m0_vs_raw_d="\u2014" m0_t_d="\u2014"
            if [[ -n "$m0_size" && "$m0_size" != "FAIL" ]]; then
                m0_h=$(human_size "$m0_size")
                m0_vs_src_d="${m0_vs_src}"
                m0_vs_raw_d="${m0_vs_raw}"
                m0_t_d="${m0_time}s"
            fi

            # Decode display helpers
            local m0_dec_disp="—" m0_mem_disp="—"
            if [[ -n "$m0_dec_time" && "$m0_dec_time" != "FAIL" && -n "$frames" && "$frames" -gt 0 && "$(awk "BEGIN { print ($m0_dec_time > 0) }" 2>/dev/null)" == "1" ]]; then
                local m0_fps
                m0_fps=$(awk "BEGIN { printf \"%.1f\", $frames / $m0_dec_time }" 2>/dev/null || echo "?")
                m0_dec_disp="${m0_fps}/s"
                m0_mem_disp="$(human_size $(( m0_dec_mem * 1024 )))"
            fi

            local m1_h="\u2014" m1_vs_src_d="\u2014" m1_vs_raw_d="\u2014" m1_t_d="\u2014"
            if [[ -n "$m1_size" && "$m1_size" != "FAIL" ]]; then
                m1_h=$(human_size "$m1_size")
                m1_vs_src_d="${m1_vs_src}"
                m1_vs_raw_d="${m1_vs_raw}"
                m1_t_d="${m1_time}s"
            fi

            local m1_dec_disp="—" m1_mem_disp="—"
            if [[ -n "$m1_dec_time" && "$m1_dec_time" != "FAIL" && -n "$frames" && "$frames" -gt 0 && "$(awk "BEGIN { print ($m1_dec_time > 0) }" 2>/dev/null)" == "1" ]]; then
                local m1_fps
                m1_fps=$(awk "BEGIN { printf \"%.1f\", $frames / $m1_dec_time }" 2>/dev/null || echo "?")
                m1_dec_disp="${m1_fps}/s"
                m1_mem_disp="$(human_size $(( m1_dec_mem * 1024 )))"
            fi

            printf "|%-10s|%-24s|%9s|%6s|%5s|%6s|%7s|%10s|%11s|%7s|%6s|%7s|%6s|%6s|%7s|%9s|%6s|%7s|%6s|%6s|%7s|%9s|%6s|\n" \
                "$c" "$stem" "$res" "$pix" "$fps" "$frames" \
                "$src_h" "$raw_h" "$audio" \
                "$repack_h" "$repack_pct_display" \
                "$m0_h" "$m0_vs_src_d" "$m0_vs_raw_d" "$m0_t_d" \
                "$m0_dec_disp" "$m0_mem_disp" \
                "$m1_h" "$m1_vs_src_d" "$m1_vs_raw_d" "$m1_t_d" \
                "$m1_dec_disp" "$m1_mem_disp" \
                >&"$out_fd"
        done < "$REPORT_TMP"
    done

    echo "" >&"$out_fd"
    echo "Generated on $(date '+%Y-%m-%d %H:%M:%S')" >&"$out_fd"
    echo "zmbc-encoder: $ZMBV_PACK" >&"$out_fd"
    echo "ffmpeg: $(ffmpeg -version 2>&1 | head -1)" >&"$out_fd"
}

# ── Archive run + delta comparison ────────────────────────────────────────
#
# Saves the current benchmark run to reports/benchmark-<ts>-<git_hash>/,
# writes meta.json, copies the report, finds the previous archive,
# computes per-fixture deltas, and appends them to the report.

archive_run() {
    local report_file=$1
    local archive_root="$project_root/reports"
    mkdir -p "$archive_root"

    # Git hash
    local git_hash
    git_hash=$(git -C "$project_root" rev-parse --short HEAD 2>/dev/null || echo "unknown")
    local archive_name="benchmark-${TIMESTAMP}-${git_hash}"
    local archive_dir="$archive_root/$archive_name"
    ARCHIVE_DIR="$archive_dir"

    mkdir -p "$archive_dir"

    # Write meta.json
    cat > "$archive_dir/meta.json" <<METAEOF
{
  "timestamp": "$(date -u '+%Y-%m-%dT%H:%M:%SZ')",
  "git_hash": "$git_hash",
  "zmbc_encoder": "$ZMBV_PACK",
  "ffmpeg": "$(ffmpeg -version 2>&1 | head -1)",
  "fixture_count": ${#INPUTS[@]},
  "host": "$(uname -a 2>/dev/null | head -1)"
}
METAEOF

    # Copy the report
    if [[ -f "$report_file" ]]; then
        cp "$report_file" "$archive_dir/benchmark-report.md"
    fi

    # Copy row data for delta computation
    if [[ -f "$REPORT_TMP" ]]; then
        cp "$REPORT_TMP" "$archive_dir/report-rows.txt"
    fi

    echo "  [archive] saved to $archive_dir" >&2
}

# ── Find the latest previous archive ─────────────────────────────────────
find_previous_archive() {
    local archive_root="$project_root/reports"
    # List all benchmark-* dirs, pick the second-latest (latest != current)
    local prev
    prev=$(ls -d "$archive_root"/benchmark-* 2>/dev/null | sort | tail -2 | head -1)
    if [[ -n "$prev" && -d "$prev" && "$prev" != "$ARCHIVE_DIR" ]]; then
        echo "$prev"
    fi
}

# ── Compute and print delta section ──────────────────────────────────────
print_delta_section() {
    local prev_archive=$1
    local out_fd=${2:-1}
    local prev_rows="$prev_archive/report-rows.txt"

    if [[ ! -f "$prev_rows" ]]; then
        return 0  # no previous data
    fi

    echo "" >&"$out_fd"
    echo "---" >&"$out_fd"
    echo "" >&"$out_fd"
    echo "## Changes vs Previous Run" >&"$out_fd"
    echo "" >&"$out_fd"
    echo "Comparing with archive: $(basename "$prev_archive")" >&"$out_fd"
    echo "" >&"$out_fd"
    echo "| Fixture | M0 size Δ | M0 time Δ | M0 dec Δ | M0 mem Δ | M1 size Δ | M1 time Δ | M1 dec Δ | M1 mem Δ |" >&"$out_fd"
    echo "|:--------|:---------:|:---------:|:--------:|:--------:|:---------:|:---------:|:--------:|:--------:|" >&"$out_fd"

    # Build a lookup from the previous run: stem+mode -> value
    declare -A prev_m0_size prev_m0_time prev_m0_dec_time prev_m0_dec_mem prev_m1_size prev_m1_time prev_m1_dec_time prev_m1_dec_mem
    while IFS='|' read -r pc pstem _ _ _ _ _ _ _ _ _ pm0_size pm0_time pm0_vs_src pm0_vs_raw pm0_dec_time pm0_dec_mem pm1_size pm1_time pm1_vs_src pm1_vs_raw pm1_dec_time pm1_dec_mem; do
        local key_m0="${pstem}|m0"
        local key_m1="${pstem}|m1"
        prev_m0_size["$key_m0"]="${pm0_size:-}"
        prev_m0_time["$key_m0"]="${pm0_time:-}"
        prev_m0_dec_time["$key_m0"]="${pm0_dec_time:-}"
        prev_m0_dec_mem["$key_m0"]="${pm0_dec_mem:-}"
        prev_m1_size["$key_m1"]="${pm1_size:-}"
        prev_m1_time["$key_m1"]="${pm1_time:-}"
        prev_m1_dec_time["$key_m1"]="${pm1_dec_time:-}"
        prev_m1_dec_mem["$key_m1"]="${pm1_dec_mem:-}"
    done < "$prev_rows"

    while IFS='|' read -r c stem _ _ _ _ _ _ _ _ _ m0_size m0_time _ _ m0_dec_time m0_dec_mem m1_size m1_time _ _ m1_dec_time m1_dec_mem; do
        [[ -z "$stem" ]] && continue

        local key_m0="${stem}|m0"
        local key_m1="${stem}|m1"

        local m0_size_delta="—" m0_time_delta="—" m1_size_delta="—" m1_time_delta="—"

        # Compute M0 size delta
        local prev_m0="${prev_m0_size[$key_m0]:-}"
        if [[ -n "$m0_size" && "$m0_size" != "FAIL" && -n "$prev_m0" && "$prev_m0" != "FAIL" && "$prev_m0" -gt 0 ]]; then
            m0_size_delta=$(awk "BEGIN { d = 100.0 * ($m0_size - $prev_m0) / $prev_m0; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute M0 time delta
        local prev_m0t="${prev_m0_time[$key_m0]:-}"
        if [[ -n "$m0_time" && -n "$prev_m0t" && "$(awk "BEGIN { print ($prev_m0t > 0) }" 2>/dev/null)" == "1" ]]; then
            m0_time_delta=$(awk "BEGIN { d = 100.0 * ($m0_time - $prev_m0t) / $prev_m0t; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute M1 size delta
        local prev_m1="${prev_m1_size[$key_m1]:-}"
        if [[ -n "$m1_size" && -n "$prev_m1" && "$prev_m1" != "FAIL" && "$prev_m1" -gt 0 ]]; then
            m1_size_delta=$(awk "BEGIN { d = 100.0 * ($m1_size - $prev_m1) / $prev_m1; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute M1 time delta
        local prev_m1t="${prev_m1_time[$key_m1]:-}"
        if [[ -n "$m1_time" && -n "$prev_m1t" && "$(awk "BEGIN { print ($prev_m1t > 0) }" 2>/dev/null)" == "1" ]]; then
            m1_time_delta=$(awk "BEGIN { d = 100.0 * ($m1_time - $prev_m1t) / $prev_m1t; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Decode time/mem deltas
        local m0_dec_delta="—" m0_mem_delta="—" m1_dec_delta="—" m1_mem_delta="—"
        local prev_m0d="${prev_m0_dec_time[$key_m0]:-}"
        if [[ -n "$m0_dec_time" && "$m0_dec_time" != "FAIL" && -n "$prev_m0d" && "$prev_m0d" != "FAIL" && "$(awk "BEGIN { print ($prev_m0d > 0) }" 2>/dev/null)" == "1" ]]; then
            m0_dec_delta=$(awk "BEGIN { d = 100.0 * ($m0_dec_time - $prev_m0d) / $prev_m0d; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m0dm="${prev_m0_dec_mem[$key_m0]:-}"
        if [[ -n "$m0_dec_mem" && "$m0_dec_mem" != "FAIL" && -n "$prev_m0dm" && "$prev_m0dm" != "FAIL" && "$prev_m0dm" -gt 0 ]]; then
            m0_mem_delta=$(awk "BEGIN { d = 100.0 * ($m0_dec_mem - $prev_m0dm) / $prev_m0dm; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m1d="${prev_m1_dec_time[$key_m1]:-}"
        if [[ -n "$m1_dec_time" && "$m1_dec_time" != "FAIL" && -n "$prev_m1d" && "$prev_m1d" != "FAIL" && "$(awk "BEGIN { print ($prev_m1d > 0) }" 2>/dev/null)" == "1" ]]; then
            m1_dec_delta=$(awk "BEGIN { d = 100.0 * ($m1_dec_time - $prev_m1d) / $prev_m1d; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m1dm="${prev_m1_dec_mem[$key_m1]:-}"
        if [[ -n "$m1_dec_mem" && "$m1_dec_mem" != "FAIL" && -n "$prev_m1dm" && "$prev_m1dm" != "FAIL" && "$prev_m1dm" -gt 0 ]]; then
            m1_mem_delta=$(awk "BEGIN { d = 100.0 * ($m1_dec_mem - $prev_m1dm) / $prev_m1dm; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi

        printf "|%-24s|%11s|%11s|%11s|%11s|%11s|%11s|%11s|%11s|\n" \
            "$stem" "$m0_size_delta" "$m0_time_delta" "$m0_dec_delta" "$m0_mem_delta" \
            "$m1_size_delta" "$m1_time_delta" "$m1_dec_delta" "$m1_mem_delta" \
            >&"$out_fd"
    done < "$REPORT_TMP"

    echo "" >&"$out_fd"
}

# ── Append to trend.md ───────────────────────────────────────────────────
update_trend() {
    local trend_file="$project_root/reports/trend.md"
    local git_hash
    git_hash=$(git -C "$project_root" rev-parse --short HEAD 2>/dev/null || echo "unknown")
    local timestamp_short
    timestamp_short=$(date '+%Y-%m-%d %H:%M')

    if [[ ! -f "$trend_file" ]]; then
        cat > "$trend_file" <<TRENDHEADER
# Benchmark Trend

Historical performance over time. Appended by \`scripts/zmbv-benchmark.sh\` each run.

| Date | Commit | Fixtures | M0 avg/src | M1 avg/src | M0 avg time | M1 avg time | M0 avg dec/s | M1 avg dec/s | M0 avg mem | M1 avg mem |
|:----|:------|:--------:|:----------:|:----------:|:-----------:|:-----------:|:------------:|:------------:|:----------:|:----------:|
TRENDHEADER
    fi

    # Compute averages from the current run
    local m0_sum_src=0 m0_count_src=0 m1_sum_src=0 m1_count_src=0
    local m0_sum_time=0 m0_count_time=0 m1_sum_time=0 m1_count_time=0
    local m0_sum_dec=0 m0_count_dec=0 m1_sum_dec=0 m1_count_dec=0
    while IFS='|' read -r c stem _ _ _ frames _ _ _ _ _ m0_size m0_time m0_vs_src _ m0_dec_time m0_dec_mem m1_size m1_time m1_vs_src _ m1_dec_time m1_dec_mem; do
        [[ -z "$stem" ]] && continue
        if [[ -n "$m0_vs_src" ]]; then
            m0_sum_src=$(echo "$m0_sum_src + ${m0_vs_src%%%}" | bc -l 2>/dev/null || echo "$m0_sum_src")
            m0_count_src=$((m0_count_src + 1))
        fi
        if [[ -n "$m1_vs_src" ]]; then
            m1_sum_src=$(echo "$m1_sum_src + ${m1_vs_src%%%}" | bc -l 2>/dev/null || echo "$m1_sum_src")
            m1_count_src=$((m1_count_src + 1))
        fi
        if [[ -n "$m0_time" ]]; then
            m0_sum_time=$(echo "$m0_sum_time + $m0_time" | bc -l 2>/dev/null || echo "$m0_sum_time")
            m0_count_time=$((m0_count_time + 1))
        fi
        if [[ -n "$m1_time" ]]; then
            m1_sum_time=$(echo "$m1_sum_time + $m1_time" | bc -l 2>/dev/null || echo "$m1_sum_time")
            m1_count_time=$((m1_count_time + 1))
        fi
        # Decode speed: frames / time → higher is better
        if [[ -n "$m0_dec_time" && "$m0_dec_time" != "FAIL" && "$(awk "BEGIN { print ($m0_dec_time > 0) }" 2>/dev/null)" == "1" && -n "$frames" && "$frames" -gt 0 ]]; then
            local m0_fps
            m0_fps=$(awk "BEGIN { printf "%.1f", $frames / $m0_dec_time }" 2>/dev/null || echo "0")
            m0_sum_dec=$(echo "$m0_sum_dec + $m0_fps" | bc -l 2>/dev/null || echo "$m0_sum_dec")
            m0_count_dec=$((m0_count_dec + 1))
        fi
        if [[ -n "$m1_dec_time" && "$m1_dec_time" != "FAIL" && "$(awk "BEGIN { print ($m1_dec_time > 0) }" 2>/dev/null)" == "1" && -n "$frames" && "$frames" -gt 0 ]]; then
            local m1_fps
            m1_fps=$(awk "BEGIN { printf "%.1f", $frames / $m1_dec_time }" 2>/dev/null || echo "0")
            m1_sum_dec=$(echo "$m1_sum_dec + $m1_fps" | bc -l 2>/dev/null || echo "$m1_sum_dec")
            m1_count_dec=$((m1_count_dec + 1))
        fi
    done < "$REPORT_TMP"

    local m0_avg_src="—" m1_avg_src="—" m0_avg_time="—" m1_avg_time="—"
    if (( m0_count_src > 0 )); then
        m0_avg_src=$(awk "BEGIN { printf "%.1f%%", $m0_sum_src / $m0_count_src }" 2>/dev/null || echo "—")
    fi
    if (( m1_count_src > 0 )); then
        m1_avg_src=$(awk "BEGIN { printf "%.1f%%", $m1_sum_src / $m1_count_src }" 2>/dev/null || echo "—")
    fi
    if (( m0_count_time > 0 )); then
        m0_avg_time=$(awk "BEGIN { printf "%.2fs", $m0_sum_time / $m0_count_time }" 2>/dev/null || echo "—")
    fi
    if (( m1_count_time > 0 )); then
        m1_avg_time=$(awk "BEGIN { printf "%.2fs", $m1_sum_time / $m1_count_time }" 2>/dev/null || echo "—")
    fi

    local m0_avg_dec="—" m1_avg_dec="—" m0_avg_mem="—" m1_avg_mem="—"
    if (( m0_count_dec > 0 )); then
        m0_avg_dec=$(awk "BEGIN { printf \"%.1f/s\", $m0_sum_dec / $m0_count_dec }" 2>/dev/null || echo "—")
    fi
    if (( m1_count_dec > 0 )); then
        m1_avg_dec=$(awk "BEGIN { printf \"%.1f/s\", $m1_sum_dec / $m1_count_dec }" 2>/dev/null || echo "—")
    fi

    printf "|%-6s |%-8s|%9d|%12s|%12s|%13s|%13s|%13s|%13s|%11s|%11s|\n" \
        "$timestamp_short" "$git_hash" ${#INPUTS[@]} \
        "$m0_avg_src" "$m1_avg_src" "$m0_avg_time" "$m1_avg_time" \
        "$m0_avg_dec" "$m1_avg_dec" "$m0_avg_mem" "$m1_avg_mem" >> "$trend_file"

    echo "  [trend] updated $trend_file" >&2
}

# ── Regenerate history.html from all archived runs ────────────────────────
# Scans every reports/benchmark-*/ directory, reads meta.json and
# report-rows.txt, and writes reports/history.html — a cross-commit
# comparison with tables and SVG charts. Called automatically after
# each archive run (post-archive hook).
regenerate_history() {
    local archive_root="$project_root/reports"
    local history_file="$archive_root/history.html"
    mkdir -p "$archive_root"

    python3 <<PYEOF
import json, os, re

ARCHIVE_ROOT = os.path.expanduser("$archive_root")
HISTORY_FILE = os.path.expanduser("$history_file")

archives = []
for d in sorted(os.listdir(ARCHIVE_ROOT)):
    if not d.startswith("benchmark-"):
        continue
    dp = os.path.join(ARCHIVE_ROOT, d)
    if not os.path.isdir(dp):
        continue
    meta_path = os.path.join(dp, "meta.json")
    rows_path = os.path.join(dp, "report-rows.txt")
    if not os.path.isfile(meta_path) or not os.path.isfile(rows_path):
        continue
    try:
        with open(meta_path) as f:
            meta = json.load(f)
    except (json.JSONDecodeError, IOError):
        continue

    # Parse per-fixture rows to compute run-wide averages
    m1_src_pcts = []
    m1_times = []
    m1_dec_speeds = []
    m1_dec_mems = []
    m0_src_pcts = []
    m0_times = []
    m0_dec_speeds = []
    m0_dec_mems = []
    total_frames = 0
    n_fixtures = 0

    try:
        with open(rows_path) as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                parts = line.split("|")
                if len(parts) < 22:
                    continue
                # Fields: c(0) stem(1) res(2) pix(3) fps(4) frames(5) src_size(6)
                # raw_raw(7) audio(8) repack_size(9) repack_pct(10)
                # m0_size(11) m0_time(12) m0_vs_src(13) m0_vs_raw(14)
                # m0_dec_time(15) m0_dec_mem(16)
                # m1_size(17) m1_time(18) m1_vs_src(19) m1_vs_raw(20)
                # m1_dec_time(21) m1_dec_mem(22)
                def pct_val(s):
                    if s and s != "FAIL" and "%" in s:
                        try:
                            return float(s.replace("%", ""))
                        except ValueError:
                            return None
                    return None

                def float_val(s):
                    if s and s != "FAIL" and s != "":
                        try:
                            return float(s)
                        except ValueError:
                            return None
                    return None

                m1sp = pct_val(parts[19] if len(parts) > 19 else "")
                if m1sp is not None:
                    m1_src_pcts.append(m1sp)
                m1t = float_val(parts[18] if len(parts) > 18 else "")
                if m1t is not None:
                    m1_times.append(m1t)

                m0sp = pct_val(parts[13] if len(parts) > 13 else "")
                if m0sp is not None:
                    m0_src_pcts.append(m0sp)
                m0t = float_val(parts[12] if len(parts) > 12 else "")
                if m0t is not None:
                    m0_times.append(m0t)

                # Decode speed: frames / time
                fr = float_val(parts[5] if len(parts) > 5 else "")
                if fr is not None and fr > 0:
                    m1dt = float_val(parts[21] if len(parts) > 21 else "")
                    if m1dt is not None and m1dt > 0:
                        m1_dec_speeds.append(fr / m1dt)
                    m0dt = float_val(parts[15] if len(parts) > 15 else "")
                    if m0dt is not None and m0dt > 0:
                        m0_dec_speeds.append(fr / m0dt)

                # Decode memory (KB)
                m1dm = float_val(parts[22] if len(parts) > 22 else "")
                if m1dm is not None:
                    m1_dec_mems.append(m1dm)
                m0dm = float_val(parts[16] if len(parts) > 16 else "")
                if m0dm is not None:
                    m0_dec_mems.append(m0dm)

                n_fixtures += 1
    except IOError:
        pass

    def avg(arr):
        return sum(arr) / len(arr) if arr else None
    def fmt_pct(v):
        return f"{v:.1f}%" if v is not None else "—"
    def fmt_time(v):
        return f"{v:.1f}s" if v is not None else "—"
    def fmt_speed(v):
        return f"{v:.0f}/s" if v is not None else "—"
    def fmt_mem(v):
        if v is None:
            return "—"
        kb = v * 1024  # report-rows stores KB, hb needs bytes
        for unit in ['B', 'K', 'M', 'G']:
            if abs(kb) < 1024.0:
                return f"{kb:.1f}{unit}" if unit != 'B' else f"{int(kb)}B"
            kb /= 1024.0
        return f"{kb:.1f}T"

    archives.append({
        "name": d,
        "ts": meta.get("timestamp", ""),
        "hash": meta.get("git_hash", "unknown"),
        "fixtures": meta.get("fixture_count", n_fixtures),
        "m1_src": fmt_pct(avg(m1_src_pcts)),
        "m1_time": fmt_time(avg(m1_times)),
        "m1_dec": fmt_speed(avg(m1_dec_speeds)),
        "m1_mem": fmt_mem(avg(m1_dec_mems)),
        "m0_src": fmt_pct(avg(m0_src_pcts)),
        "m0_time": fmt_time(avg(m0_times)),
        "m0_dec": fmt_speed(avg(m0_dec_speeds)),
        "m0_mem": fmt_mem(avg(m0_dec_mems)),
        # Raw values for charting
        "m1_src_raw": avg(m1_src_pcts),
        "m1_time_raw": avg(m1_times),
        "m1_dec_raw": avg(m1_dec_speeds),
        "m1_mem_raw": avg(m1_dec_mems) if m1_dec_mems else None,
        "m0_src_raw": avg(m0_src_pcts),
        "m0_time_raw": avg(m0_times),
        "m0_dec_raw": avg(m0_dec_speeds),
        "m0_mem_raw": avg(m0_dec_mems) if m0_dec_mems else None,
        "short_ts": meta.get("timestamp", "")[:10] if meta.get("timestamp") else d[-12:-8],
    })

if not archives:
    # No archives yet — write a placeholder
    with open(HISTORY_FILE, "w") as f:
        f.write("""<!doctype html><html lang="en"><head><meta charset="utf-8">
<title>Benchmark History</title><style>body{font-family:system-ui,sans-serif;margin:2rem auto;max-width:800px;color:#888;}</style>
</head><body><h1>Benchmark History</h1><p>No archived runs yet. Run <code>scripts/zmbv-benchmark.sh</code> to start collecting data.</p></body></html>""")
    exit(0)

# ── Generate SVG timeline chart ───────────────────────────────────────────
def svg_timeline(data, key, label, unit, fmt_func, color="#4a78c8"):
    vals = [d[key] for d in data if d[key] is not None]
    if not vals:
        return "<p style='color:#888;font-style:italic;'>No data available.</p>"
    n = len(vals)
    w, h = 800, 160
    pad_l, pad_r, pad_t, pad_b = 60, 20, 20, 30
    chart_w = w - pad_l - pad_r
    chart_h = h - pad_t - pad_b
    vmin = min(vals)
    vmax = max(vals)
    vrange = vmax - vmin if vmax > vmin else 1

    lines = []
    lines.append(f'<svg viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg" style="width:100%;height:auto;max-width:{w}px;">')

    for tick in [0, 0.25, 0.5, 0.75, 1.0]:
        y = pad_t + chart_h - tick * chart_h
        lines.append(f'<line x1="{pad_l}" y1="{y:.0f}" x2="{w - pad_r}" y2="{y:.0f}" stroke="#8883" stroke-width="0.5"/>')
        val = vmin + tick * vrange
        lines.append(f'<text x="{pad_l - 6}" y="{y + 3}" text-anchor="end" font-size="10" font-family="monospace" fill="#888">{fmt_func(val)}</text>')

    bar_w = max(chart_w // n, 8)
    gap = min(4, bar_w // 3)
    for i, d in enumerate(data):
        v = d[key]
        if v is None:
            continue
        x = pad_l + i * (bar_w + gap)
        bar_h = ((v - vmin) / vrange) * chart_h
        y = pad_t + chart_h - bar_h
        lines.append(f'<rect x="{x}" y="{y}" width="{bar_w}" height="{bar_h}" fill="{color}" rx="2">')
        lines.append(f'<title>{d["short_ts"]} ({d["hash"]}): {fmt_func(v)}</title></rect>')
        # X-axis label
        lines.append(f'<text x="{x + bar_w / 2}" y="{pad_t + chart_h + 14}" text-anchor="end" font-size="8" transform="rotate(-45,{x + bar_w / 2},{pad_t + chart_h + 14})" font-family="monospace" fill="#888">{d["hash"][:6]}</text>')

    lines.append(f'</svg>')
    return "\n".join(lines)

def fmt_m1_src(v):
    return f"{v:.1f}%"
def fmt_time_sec(v):
    return f"{v:.1f}s"
def fmt_fps(v):
    return f"{v:.0f}/s"
def fmt_mem_kb(v):
    mb = v * 1024 / 1048576
    return f"{mb:.0f}MB"

# ── Build HTML ────────────────────────────────────────────────────────────
rows_html = ""
for d in reversed(archives):  # most recent first
    rows_html += f"""<tr>
<td>{d["short_ts"]}</td>
<td><code>{d["hash"][:8]}</code></td>
<td>{d["fixtures"]}</td>
<td>{d["m0_src"]}</td>
<td>{d["m1_src"]}</td>
<td>{d["m0_time"]}</td>
<td>{d["m1_time"]}</td>
<td>{d["m0_dec"]}</td>
<td>{d["m1_dec"]}</td>
<td>{d["m0_mem"]}</td>
<td>{d["m1_mem"]}</td>
</tr>"""

m1_src_chart = svg_timeline(archives, "m1_src_raw", "M1 avg/src", "%", fmt_m1_src, "#3d9e6a")
m1_time_chart = svg_timeline(archives, "m1_time_raw", "M1 avg encode time", "s", fmt_time_sec, "#e68a2e")
m1_dec_chart = svg_timeline(archives, "m1_dec_raw", "M1 avg decode speed", "fps", fmt_fps, "#4a78c8")
m1_mem_chart = svg_timeline(archives, "m1_mem_raw", "M1 avg decode memory", "KB", fmt_mem_kb, "#9b59b6")

best_src = min((d for d in archives if d["m1_src_raw"] is not None), key=lambda d: d["m1_src_raw"], default=archives[0] if archives else None)
best_dec = max((d for d in archives if d["m1_dec_raw"] is not None), key=lambda d: d["m1_dec_raw"], default=archives[0] if archives else None)

html = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<title>Benchmark History — zmbv.tv</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1200px; padding: 0 1rem;
       background: #fff; color: #111; }}
@media (prefers-color-scheme: dark) {{ body {{ background: #16181d; color: #e8e8e8; }} }}
h1 {{ margin-bottom: 0.2rem; }}
h2 {{ margin-top: 2rem; border-bottom: 1px solid #8888; padding-bottom: 0.3rem; }}
h3 {{ margin-top: 1.5rem; font-size: 1.05rem; }}
.subtitle {{ color: #888; margin-top: 0; font-family: monospace; }}
table {{ border-collapse: collapse; width: 100%; margin-top: 0.5rem; }}
th, td {{ text-align: right; padding: 0.3rem 0.6rem; border-bottom: 1px solid #8883;
        font-family: monospace; font-size: 0.82rem; }}
th {{ text-align: right; font-weight: 600; color: #666; background: #8881;
     position: sticky; top: 0; }}
th:first-child, td:first-child {{ text-align: left; }}
@media (prefers-color-scheme: dark) {{ th {{ color: #aaa; }} }}
tbody tr:hover {{ background: #8881; }}
code {{ background: #8882; padding: 0.05rem 0.25rem; border-radius: 2px; }}
.chart-container {{ margin: 1rem 0; }}
.stats-cards {{ display: flex; gap: 1rem; flex-wrap: wrap; margin: 1rem 0; }}
.stat-card {{ flex: 1; min-width: 140px; padding: 1rem; border: 1px solid #8884;
             border-radius: 8px; text-align: center; }}
.stat-card .num {{ font-size: 1.4rem; font-weight: 700; font-family: monospace; }}
.stat-card .label {{ font-size: 0.85rem; color: #888; margin-top: 0.3rem; }}
.best {{ color: #2a8; }}
a {{ color: #4a78c8; text-decoration: none; }}
a:hover {{ text-decoration: underline; }}
</style>
</head><body>
<h1>Benchmark History</h1>
<p class="subtitle">{len(archives)} archived run(s) across {len(set(d["hash"] for d in archives))} commit(s)</p>

<div class="stats-cards">
  <div class="stat-card"><div class="num">{len(archives)}</div><div class="label">Runs</div></div>
  <div class="stat-card"><div class="num">{len(set(d["hash"] for d in archives))}</div><div class="label">Commits</div></div>
  <div class="stat-card"><div class="num best">{best_src["m1_src"]}</div><div class="label">Best M1/src</div></div>
  <div class="stat-card"><div class="num best">{best_dec["m1_dec"]}</div><div class="label">Best M1 dec speed</div></div>
</div>

<h2>Timeline</h2>
<div class="chart-container">
<h3>M1 avg compression ratio (% of source)</h3>
{m1_src_chart}
</div>
<div class="chart-container">
<h3>M1 avg encode time</h3>
{m1_time_chart}
</div>
<div class="chart-container">
<h3>M1 avg decode speed</h3>
{m1_dec_chart}
</div>
<div class="chart-container">
<h3>M1 avg decode memory</h3>
{m1_mem_chart}
</div>

<h2>All Runs</h2>
<table>
<thead><tr>
<th>Date</th><th>Commit</th><th>N</th>
<th>M0/src</th><th>M1/src</th><th>M0 time</th><th>M1 time</th>
<th>M0 dec/s</th><th>M1 dec/s</th><th>M0 mem</th><th>M1 mem</th>
</tr></thead>
<tbody>
{rows_html}
</tbody>
</table>

<h2>Per-Run Archives</h2>
<ul>
"""

for d in archives:
    short = d["name"]
    html += f'  <li><a href="{short}/benchmark-report.md">{short}</a></li>\n'

html += """
</ul>
<p class="subtitle">Auto-generated by <code>regenerate_history()</code> after each benchmark run.</p>
</body></html>
"""

with open(HISTORY_FILE, "w") as f:
    f.write(html)

print(f"wrote {HISTORY_FILE} ({len(html)} bytes, {len(archives)} runs)")
PYEOF

    echo "  [history] regenerated $history_file" >&2
}

# ── Loop over all inputs ──────────────────────────────────────────────────
echo "zmbv-benchmark: packing ${#INPUTS[@]} input(s) into $OUTPUT_DIR" >&2
echo "  zmbc-encoder: $ZMBV_PACK" >&2
if $SKIP_M1; then
    echo "  Mode 1 (zstd): SKIPPED" >&2
fi
echo >&2

for input in "${INPUTS[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-benchmark: skipping — no such file: $input" >&2
        continue
    fi
    benchmark_one "$input"
done

# Print report
echo "=== BENCHMARK REPORT ==="
print_report 1

# Optionally write to file
if [[ -n "$REPORT_FILE" ]]; then
    {
        print_report 3
    } 3>"$REPORT_FILE"
    echo "(report also written to $REPORT_FILE)" >&2
fi

# ── Archive + delta + trend ───────────────────────────────────────────────
if (( ARCHIVE_ENABLED )); then
    archive_run "$REPORT_FILE"
    prev_archive=$(find_previous_archive)
    if [[ -n "$prev_archive" ]]; then
        # Append delta section to the report file
        {
            print_delta_section "$prev_archive"
        } >> "$REPORT_FILE"
        # Print to stdout too
        print_delta_section "$prev_archive"
    fi
    update_trend
    regenerate_history
fi
