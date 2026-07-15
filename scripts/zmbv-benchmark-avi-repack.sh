#!/usr/bin/env bash
#
# zmbv-benchmark-avi-repack — Same as zmbv-benchmark.sh but uses the
# avi-repack/*.mkv files as input (already-repacked ZMBV+FLAC captures)
# instead of raw fixtures / DOSBox AVIs.
#
# Usage:
#   scripts/zmbv-benchmark-avi-repack.sh [options] [<input-file> ...]
#
# Without positional arguments, processes all avi-repack/*.mkv files.
#
# For each input, the script creates:
#   <stem>_m0.zmbc         — ZMBC Mode 0 (zlib)
#   <stem>_m1.zmbc         — ZMBC Mode 1 (zstd)
#   <stem>_m0.html         — per-pack HTML report for m0 (zmbc-encoder --report)
#   <stem>_m1.html         — per-pack HTML report for m1 (zmbc-encoder --report)
#   <stem>_m0.report.html  — per-pack zmbc-inspect report for m0 (legacy)
#   <stem>_m1.report.html  — per-pack zmbc-inspect report for m1 (legacy)
# The per-pack encoder reports use the same sibling-of-.zmbc layout as
# scripts/zmbc-encode.sh, and accept the same --no-report / --report-dir
# overrides for batch control. The legacy zmbc-inspect reports are
# written as <stem>_m{N}.report.html and coexist with the new ones.
#
# Output: written to stdout AND to $OUTPUT_DIR/benchmark-report.md,
#   together with all .zmbc files and the raw row data.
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
#                       every input (the legacy zmbc-inspect reports
#                       and the benchmark markdown report are still
#                       written).
#   --skip-m1           Skip Mode 1 (zstd) packing to save time
#   -h, --help          Show this help
#
# Requirements:
#   - cargo (Rust toolchain) with zmbc-encoder built (release preferred)
#   - zmbc-inspect built (release preferred)
#   - ffmpeg / ffprobe on PATH
#   - avi-repack/*.mkv files present (produced by zmbv-repack.sh)

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/.." && pwd)

# ── Defaults ──────────────────────────────────────────────────────────────
TIMESTAMP="$(date '+%Y%m%d-%H%M%S')-$$"
OUTPUT_DIR="$project_root/benchmark-output/avi-repack-$TIMESTAMP"
SKIP_M1=false
GENERATE_REPORT=1       # default ON; --no-report sets this to 0
REPORT_DIR=""           # empty = sibling-of-.zmbc (default); set = custom dir

# ── Help text ─────────────────────────────────────────────────────────────
show_help() {
    cat <<'EOF'
zmbv-benchmark-avi-repack — Same as zmbv-benchmark.sh but uses the
avi-repack/*.mkv files as input (already-repacked ZMBV+FLAC captures)
instead of raw fixtures / DOSBox AVIs.

Usage:
  scripts/zmbv-benchmark-avi-repack.sh [options] [<input-file> ...]

Without positional arguments, processes all avi-repack/*.mkv files.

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
                      written; legacy zmbc-inspect reports still
                      written.
  --skip-m1           Skip Mode 1 (zstd) packing to save time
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
        --skip-m1) SKIP_M1=true; shift ;;
        -h|--help) show_help; exit 0 ;;
        --) shift; break ;;
        -*)
            echo "zmbv-benchmark-avi-repack: unknown option: $1" >&2
            exit 64
            ;;
        *) USER_INPUTS+=("$1"); shift ;;
    esac
done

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
    if [[ -x "$project_root/target/release/zmbc-inspect" ]]; then
        echo "$project_root/target/release/zmbc-inspect"
    elif [[ -x "$project_root/target/debug/zmbc-inspect" ]]; then
        echo "WARNING: using DEBUG build ($project_root/target/debug/zmbc-inspect) — inspect will be slower." >&2
        echo "  Build the release binary first: cargo build --release -p zmbc-inspect" >&2
        echo "$project_root/target/debug/zmbc-inspect"
    elif command -v zmbc-inspect >/dev/null 2>&1; then
        echo "zmbc-inspect"
    else
        echo ""
    fi
}
ZMBV_INSPECT=$(find_zmbc_inspect)
if [[ -z "$ZMBV_INSPECT" ]]; then
    echo "ERROR: zmbc-inspect binary not found. Build the workspace first:" >&2
    echo "  cargo build --release -p zmbc-inspect" >&2
    exit 1
fi

# ── Build input list ──────────────────────────────────────────────────────
declare -a INPUTS=()
if [[ ${#USER_INPUTS[@]} -gt 0 ]]; then
    INPUTS=("${USER_INPUTS[@]}")
else
    shopt -s nullglob
    for f in "$project_root/avi-repack/"*.mkv; do
        INPUTS+=("$f")
    done
fi

if [[ ${#INPUTS[@]} -eq 0 ]]; then
    echo "zmbv-benchmark-avi-repack: no input files found" >&2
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
        *)                 bpp=4 ;;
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
    # available across the project's batch tooling. Coexists with the
    # legacy zmbc-inspect reports written by inspect_one below — they
    # use a different filename suffix (*.report.html vs *.html) so the
    # two report generators never collide on disk.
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

# ── Inspect one ZMBC via zmbc-inspect ────────────────────────────────────
inspect_one() {
    local input=$1 output=$2 label=$3
    echo "  → inspect $label ..." >&2
    "$ZMBV_INSPECT" zmbc "$input" -o "$output" 2>/dev/null && echo "ok" || echo "FAIL"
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

    # All inputs are avi-repack files
    local category="avi-repack"

    echo "" >&2
    echo "=== $stem ($category) ===" >&2

    # ── Source probe ──────────────────────────────────────────────────
    IFS='|' read -r src_w src_h src_pix src_fps src_frames src_raw src_audio <<< "$(probe_source "$input")"
    src_size=$(wc -c < "$input")

    # ── No repack comparison (these ARE the repacks) ──────────────────
    local repack_size="" repack_pct=""

    # ── Mode 0 (zlib) ─────────────────────────────────────────────────
    local m0_out="$OUTPUT_DIR/${stem}_m0.zmbc"
    local m0_report="$OUTPUT_DIR/${stem}_m0.report.html"
    IFS='|' read -r m0_size m0_time <<< "$(pack_one "$input" "$m0_out" 0 "Mode 0")"
    if [[ -n "$m0_size" && "$m0_size" != "FAIL" ]]; then
        inspect_one "$m0_out" "$m0_report" "Mode 0 report"
    fi

    # ── Mode 1 (zstd) ─────────────────────────────────────────────────
    local m1_size="" m1_time=""
    if ! $SKIP_M1; then
        local m1_out="$OUTPUT_DIR/${stem}_m1.zmbc"
        local m1_report="$OUTPUT_DIR/${stem}_m1.report.html"
        IFS='|' read -r m1_size m1_time <<< "$(pack_one "$input" "$m1_out" 1 "Mode 1")"
        if [[ -n "$m1_size" && "$m1_size" != "FAIL" ]]; then
            inspect_one "$m1_out" "$m1_report" "Mode 1 report"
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
    echo >> "$REPORT_TMP" \
        "${category}|${stem}|${src_w}x${src_h}|${src_pix}|${src_fps}|${src_frames}|"\
"${src_size}|${src_raw}|${src_audio}|"\
"${repack_size:-}|${repack_pct:-}|"\
"${m0_size:-}|${m0_time:-}|${m0_vs_src:-}|${m0_vs_raw:-}|"\
"${m1_size:-}|${m1_time:-}|${m1_vs_src:-}|${m1_vs_raw:-}"
}

# ── Print the report ─────────────────────────────────────────────────────
print_report() {
    local out_fd=${1:-1}

    cat > "$HEADER_TMP" <<'HEADER'
# ZMBC Benchmark Report — avi-repack

Generated by `scripts/zmbv-benchmark-avi-repack.sh`

| Category | Fixture | Resolution | PixFmt | FPS | Frames | Source | Raw (est) | Audio | Repack | vsSrc | M0 zlib | M0/src | M0/raw | M0/s | M1 zstd | M1/src | M1/raw | M1/s |
|:---------|:--------|:----------:|:------:|:---:|:-----:|:-----:|:---------:|:-----:|:-----:|:----:|:-------:|:----:|:-----:|:------:|:-------:|:----:|:-----:|:------:|
HEADER
    cat "$HEADER_TMP" >&"$out_fd"

    # Only one category: avi-repack
    while IFS='|' read -r c stem res pix fps frames src_size raw_raw audio \
        repack_size repack_pct \
        m0_size m0_time m0_vs_src m0_vs_raw \
        m1_size m1_time m1_vs_src m1_vs_raw; do

        [[ -z "$stem" ]] && continue

        local src_h
        src_h=$(human_size "$src_size")
        local raw_h
        raw_h=$(human_size "$raw_raw")
        local repack_h="—"
        [[ -n "$repack_size" ]] && repack_h="$(human_size "$repack_size")"
        local repack_pct_display="—"
        [[ -n "$repack_pct" ]] && repack_pct_display="${repack_pct}%"

        local m0_h="FAIL" m0_vs_src_d="—" m0_vs_raw_d="—" m0_t_d="—"
        if [[ -n "$m0_size" && "$m0_size" != "FAIL" ]]; then
            m0_h=$(human_size "$m0_size")
            m0_vs_src_d="${m0_vs_src}%"
            m0_vs_raw_d="${m0_vs_raw}%"
            m0_t_d="${m0_time}s"
        fi

        local m1_h="—" m1_vs_src_d="—" m1_vs_raw_d="—" m1_t_d="—"
        if [[ -n "$m1_size" && "$m1_size" != "FAIL" ]]; then
            m1_h=$(human_size "$m1_size")
            m1_vs_src_d="${m1_vs_src}%"
            m1_vs_raw_d="${m1_vs_raw}%"
            m1_t_d="${m1_time}s"
        fi

        printf "|%-10s|%-24s|%9s|%6s|%5s|%6s|%7s|%10s|%11s|%7s|%6s|%7s|%6s|%6s|%7s|%7s|%6s|%6s|%7s|\n" \
            "$c" "$stem" "$res" "$pix" "$fps" "$frames" \
            "$src_h" "$raw_h" "$audio" \
            "$repack_h" "$repack_pct_display" \
            "$m0_h" "$m0_vs_src_d" "$m0_vs_raw_d" "$m0_t_d" \
            "$m1_h" "$m1_vs_src_d" "$m1_vs_raw_d" "$m1_t_d" \
            >&"$out_fd"
    done < "$REPORT_TMP"

    echo "" >&"$out_fd"
    echo "Generated on $(date '+%Y-%m-%d %H:%M:%S')" >&"$out_fd"
    echo "zmbc-encoder: $ZMBV_PACK" >&"$out_fd"
    echo "zmbc-inspect: $ZMBV_INSPECT" >&"$out_fd"
    echo "ffmpeg: $(ffmpeg -version 2>&1 | head -1)" >&"$out_fd"
}

# ══════════════════════════════════════════════════════════════════════════
# Main
# ══════════════════════════════════════════════════════════════════════════

echo "zmbv-benchmark-avi-repack: packing ${#INPUTS[@]} input(s) into $OUTPUT_DIR" >&2
echo "  zmbc-encoder: $ZMBV_PACK" >&2
echo "  zmbc-inspect: $ZMBV_INSPECT" >&2
if $SKIP_M1; then
    echo "  Mode 1 (zstd): SKIPPED" >&2
fi
echo "  Per-pack encoder HTML reports → <stem>_m{N}.html (next to each .zmbc)" >&2
echo "  Legacy zmbc-inspect reports → <stem>_m{N}.report.html" >&2
echo >&2

for input in "${INPUTS[@]}"; do
    if [[ ! -f "$input" ]]; then
        echo "zmbv-benchmark-avi-repack: skipping — no such file: $input" >&2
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
