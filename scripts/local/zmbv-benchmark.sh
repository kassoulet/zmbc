#!/usr/bin/env bash
#
# zmbv-benchmark — pack every test fixture through the modern ZMBC zstd compression,
# compare against original and repacked sources, and print a report.
# The legacy zlib baseline is available via --legacy-zlib for historical comparison.
#
# Usage:
#   scripts/local/zmbv-benchmark.sh [options] [<input-file> ...]
#
# Without positional arguments, processes all available fixtures:
#   - zmbc-encoder/test-fixtures/*.mkv             (hand-curated short clips)
#   - zmbc-encoder/test-fixtures/generated/*.mkv   (longer 60s clips)
#   - avi-raw/*.avi                             (original DOSBox captures)
#
# For each input, the script creates (zstd is default; zlib requires --legacy-zlib):
#   <stem>_zstd.zmbc   — ZMBC zstd
#   <stem>_zlib.zmbc   — ZMBC zlib (only with --legacy-zlib)
#   <stem>_zstd.html   — per-pack HTML report for zstd (zmbc-encoder --report)
#   <stem>_zlib.html   — per-pack HTML report for zlib (zmbc-encoder --report, only with --legacy-zlib)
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
#                       (e.g. <stem>_zlib.html next to <stem>_zlib.zmbc).
#                       With --report-dir, all per-pack reports go
#                       into DIR/<stem>_m{N}.html instead.
#   --no-report         Skip the per-pack encoder HTML report for
#                       every input (the benchmark markdown report
#                       is still written).
#   --skip-zstd           Skip zstd packing to save time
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
project_root=$(cd "$script_dir/../.." && pwd)

# ── Defaults ──────────────────────────────────────────────────────────────
TIMESTAMP="$(date '+%Y%m%d-%H%M%S')-$$"
OUTPUT_DIR="$project_root/benchmark-output/$TIMESTAMP"
ARCHIVE_DIR=""    # set to reports/... when --archive is used
ARCHIVE_ENABLED=1     # default ON; --no-archive sets to 0
SKIP_ZSTD=false
LEGACY_ZLIB=false     # default OFF; --legacy-zlib enables legacy zlib baseline
GENERATE_REPORT=1       # default ON; --no-report sets this to 0
REPORT_DIR=""           # empty = sibling-of-.zmbc (default); set = custom dir

# ── Help text ─────────────────────────────────────────────────────────────
show_help() {
    cat <<'EOF'
zmbv-benchmark — pack every test fixture through the modern ZMBC zstd compression,
compare against original and repacked sources, and print a report.
The legacy zlib baseline is available via --legacy-zlib for historical comparison.

Usage:
  scripts/local/zmbv-benchmark.sh [options] [<input-file> ...]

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
  --skip-zstd           Skip zstd packing to save time
  --legacy-zlib       Also benchmark the legacy zlib baseline (off by default)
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
        --skip-zstd) SKIP_ZSTD=true; shift ;;
        --legacy-zlib) LEGACY_ZLIB=true; shift ;;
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
ZMBV_REPACK="$script_dir/../zmbv-repack.sh"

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
    #   default:       foo_zlib.zmbc → ./foo_zlib.html          (sibling of the .zmbc)
    #   --report-dir:  foo_zlib.zmbc → $REPORT_DIR/foo_zlib.html (collected in one dir)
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
    local comp_flag=()
    if [[ "$mode" == "zlib" ]]; then
        comp_flag=(--mode zlib)
    fi
    if "$ZMBV_PACK" pack --from-video "$input" -o "$output" "${comp_flag[@]}" "${report_arg[@]}"; then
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

    # -- zlib (legacy baseline, off by default) ──────────────
    local zlib_size="" zlib_time="" zlib_dec_time="" zlib_dec_mem=""
    if $LEGACY_ZLIB; then
        local zlib_out="$OUTPUT_DIR/${stem}_zlib.zmbc"
        IFS='|' read -r zlib_size zlib_time <<< "$(pack_one "$input" "$zlib_out" zlib "zlib")"
        if [[ -n "$zlib_size" && "$zlib_size" != "FAIL" ]]; then
            IFS='|' read -r zlib_dec_time zlib_dec_mem <<< "$(bench_decode "$zlib_out" "zlib decode")"
        fi
    fi

    # -- zstd ─────────────────────────────────────────────────
    local zstd_size="" zstd_time="" zstd_dec_time="" zstd_dec_mem=""
    if ! $SKIP_ZSTD; then
        local zstd_out="$OUTPUT_DIR/${stem}_zstd.zmbc"
        IFS='|' read -r zstd_size zstd_time <<< "$(pack_one "$input" "$zstd_out" zstd "zstd")"
        if [[ -n "$zstd_size" && "$zstd_size" != "FAIL" ]]; then
            IFS='|' read -r zstd_dec_time zstd_dec_mem <<< "$(bench_decode "$zstd_out" "zstd decode")"
        fi
    fi

    # ── Compute percentages ───────────────────────────────────────────
    local zlib_vs_src="" zlib_vs_raw="" zstd_vs_src="" zstd_vs_raw="" repack_vs_src=""
    if [[ -n "$zlib_size" && "$zlib_size" != "FAIL" && "$src_size" -gt 0 ]]; then
        zlib_vs_src=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $zlib_size / $src_size }")
    fi
    if [[ -n "$zlib_size" && "$zlib_size" != "FAIL" && "$src_raw" -gt 0 ]]; then
        zlib_vs_raw=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $zlib_size / $src_raw }")
    fi
    if [[ -n "$zstd_size" && "$zstd_size" != "FAIL" && "$src_size" -gt 0 ]]; then
        zstd_vs_src=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $zstd_size / $src_size }")
    fi
    if [[ -n "$zstd_size" && "$zstd_size" != "FAIL" && "$src_raw" -gt 0 ]]; then
        zstd_vs_raw=$(awk "BEGIN { printf \"%.1f%%\", 100.0 * $zstd_size / $src_raw }")
    fi

    # ── Emit report line ──────────────────────────────────────────────
    # Format (pipe-separated):
    #   category | stem | w×h | pix_fmt | fps | frames | src_size | raw_est |
    #   repack_size | repack_vs_src | zlib_size | zlib_time | zlib_vs_src | zlib_vs_raw |
    #   zstd_size | zstd_time | zstd_vs_src | zstd_vs_raw
    echo >> "$REPORT_TMP" \
        "${category}|${stem}|${src_w}x${src_h}|${src_pix}|${src_fps}|${src_frames}|"\
"${src_size}|${src_raw}|${src_audio}|"\
"${repack_size:-}|${repack_pct:-}|"\
"${zlib_size:-}|${zlib_time:-}|${zlib_vs_src:-}|${zlib_vs_raw:-}|"\
"${zlib_dec_time:-}|${zlib_dec_mem:-}|"\
"${zstd_size:-}|${zstd_time:-}|${zstd_vs_src:-}|${zstd_vs_raw:-}|"\
"${zstd_dec_time:-}|${zstd_dec_mem:-}"
}

# ── Print the report (main table) ───────────────────────────────────────
print_report() {
    local out_fd=${1:-1}  # default: stdout

    cat > "$HEADER_TMP" <<'HEADER'
# ZMBC Benchmark Report

Generated by `scripts/local/zmbv-benchmark.sh`

| Category | Fixture | Resolution | PixFmt | FPS | Frames | Source | Raw (est) | Audio | Repack | vsSrc | zlib | zlib/src | zlib/raw | zlib/s | zlib dec/s | zlib mem | zstd | zstd/src | zstd/raw | zstd/s | zstd dec/s | zstd mem |
|:---------|:--------|:----------:|:------:|:---:|:-----:|:-----:|:---------:|:-----:|:-----:|:----:|:-------:|:----:|:-----:|:------:|:--------:|:-----:|:-------:|:----:|:-----:|:------:|:--------:|:-----:|
HEADER
    cat "$HEADER_TMP" >&"$out_fd"

    for cat in "fixture" "generated" "avi-raw"; do
        while IFS='|' read -r c stem res pix fps frames src_size raw_raw audio \
            repack_size repack_pct \
            zlib_size zlib_time zlib_vs_src zlib_vs_raw \
            zlib_dec_time zlib_dec_mem \
            zstd_size zstd_time zstd_vs_src zstd_vs_raw \
            zstd_dec_time zstd_dec_mem; do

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

            local zlib_h="FAIL" zlib_vs_src_d="\u2014" zlib_vs_raw_d="\u2014" zlib_t_d="\u2014"
            if [[ -n "$zlib_size" && "$zlib_size" != "FAIL" ]]; then
                zlib_h=$(human_size "$zlib_size")
                zlib_vs_src_d="${zlib_vs_src}"
                zlib_vs_raw_d="${zlib_vs_raw}"
                zlib_t_d="${zlib_time}s"
            fi

            # Decode display helpers
            local zlib_dec_disp="—" zlib_mem_disp="—"
            if [[ -n "$zlib_dec_time" && "$zlib_dec_time" != "FAIL" && -n "$frames" && "$frames" -gt 0 && "$(awk "BEGIN { print ($zlib_dec_time > 0) }" 2>/dev/null)" == "1" ]]; then
                local zlib_fps
                zlib_fps=$(awk "BEGIN { printf \"%.1f\", $frames / $zlib_dec_time }" 2>/dev/null || echo "?")
                zlib_dec_disp="${zlib_fps}/s"
                zlib_mem_disp="$(human_size $(( zlib_dec_mem * 1024 )))"
            fi

            local zstd_h="\u2014" zstd_vs_src_d="\u2014" zstd_vs_raw_d="\u2014" zstd_t_d="\u2014"
            if [[ -n "$zstd_size" && "$zstd_size" != "FAIL" ]]; then
                zstd_h=$(human_size "$zstd_size")
                zstd_vs_src_d="${zstd_vs_src}"
                zstd_vs_raw_d="${zstd_vs_raw}"
                zstd_t_d="${zstd_time}s"
            fi

            local zstd_dec_disp="—" zstd_mem_disp="—"
            if [[ -n "$zstd_dec_time" && "$zstd_dec_time" != "FAIL" && -n "$frames" && "$frames" -gt 0 && "$(awk "BEGIN { print ($zstd_dec_time > 0) }" 2>/dev/null)" == "1" ]]; then
                local zstd_fps
                zstd_fps=$(awk "BEGIN { printf \"%.1f\", $frames / $zstd_dec_time }" 2>/dev/null || echo "?")
                zstd_dec_disp="${zstd_fps}/s"
                zstd_mem_disp="$(human_size $(( zstd_dec_mem * 1024 )))"
            fi

            printf "|%-10s|%-24s|%9s|%6s|%5s|%6s|%7s|%10s|%11s|%7s|%6s|%7s|%6s|%6s|%7s|%9s|%6s|%7s|%6s|%6s|%7s|%9s|%6s|\n" \
                "$c" "$stem" "$res" "$pix" "$fps" "$frames" \
                "$src_h" "$raw_h" "$audio" \
                "$repack_h" "$repack_pct_display" \
                "$zlib_h" "$zlib_vs_src_d" "$zlib_vs_raw_d" "$zlib_t_d" \
                "$zlib_dec_disp" "$zlib_mem_disp" \
                "$zstd_h" "$zstd_vs_src_d" "$zstd_vs_raw_d" "$zstd_t_d" \
                "$zstd_dec_disp" "$zstd_mem_disp" \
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
    echo "| Fixture | zlib size Δ | zlib time Δ | zlib dec Δ | zlib mem Δ | zstd size Δ | zstd time Δ | zstd dec Δ | zstd mem Δ |" >&"$out_fd"
    echo "|:--------|:---------:|:---------:|:--------:|:--------:|:---------:|:---------:|:--------:|:--------:|" >&"$out_fd"

    # Build a lookup from the previous run: stem+mode -> value
    declare -A prev_zlib_size prev_zlib_time prev_zlib_dec_time prev_zlib_dec_mem prev_zstd_size prev_zstd_time prev_zstd_dec_time prev_zstd_dec_mem
    while IFS='|' read -r pc pstem _ _ _ _ _ _ _ _ _ pzlib_size pzlib_time pzlib_vs_src pzlib_vs_raw pzlib_dec_time pzlib_dec_mem pzstd_size pzstd_time pzstd_vs_src pzstd_vs_raw pzstd_dec_time pzstd_dec_mem; do
        local key_zlib="${pstem}|m0"
        local key_zstd="${pstem}|m1"
        prev_zlib_size["$key_zlib"]="${pzlib_size:-}"
        prev_zlib_time["$key_zlib"]="${pzlib_time:-}"
        prev_zlib_dec_time["$key_zlib"]="${pzlib_dec_time:-}"
        prev_zlib_dec_mem["$key_zlib"]="${pzlib_dec_mem:-}"
        prev_zstd_size["$key_zstd"]="${pzstd_size:-}"
        prev_zstd_time["$key_zstd"]="${pzstd_time:-}"
        prev_zstd_dec_time["$key_zstd"]="${pzstd_dec_time:-}"
        prev_zstd_dec_mem["$key_zstd"]="${pzstd_dec_mem:-}"
    done < "$prev_rows"

    while IFS='|' read -r c stem _ _ _ _ _ _ _ _ _ zlib_size zlib_time _ _ zlib_dec_time zlib_dec_mem zstd_size zstd_time _ _ zstd_dec_time zstd_dec_mem; do
        [[ -z "$stem" ]] && continue

        local key_zlib="${stem}|m0"
        local key_zstd="${stem}|m1"

        local zlib_size_delta="—" zlib_time_delta="—" zstd_size_delta="—" zstd_time_delta="—"

        # Compute zlib size delta
        local prev_m0="${prev_zlib_size[$key_zlib]:-}"
        if [[ -n "$zlib_size" && "$zlib_size" != "FAIL" && -n "$prev_m0" && "$prev_m0" != "FAIL" && "$prev_m0" -gt 0 ]]; then
            zlib_size_delta=$(awk "BEGIN { d = 100.0 * ($zlib_size - $prev_m0) / $prev_m0; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute zlib time delta
        local prev_m0t="${prev_zlib_time[$key_zlib]:-}"
        if [[ -n "$zlib_time" && -n "$prev_m0t" && "$(awk "BEGIN { print ($prev_m0t > 0) }" 2>/dev/null)" == "1" ]]; then
            zlib_time_delta=$(awk "BEGIN { d = 100.0 * ($zlib_time - $prev_m0t) / $prev_m0t; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute zstd size delta
        local prev_m1="${prev_zstd_size[$key_zstd]:-}"
        if [[ -n "$zstd_size" && -n "$prev_m1" && "$prev_m1" != "FAIL" && "$prev_m1" -gt 0 ]]; then
            zstd_size_delta=$(awk "BEGIN { d = 100.0 * ($zstd_size - $prev_m1) / $prev_m1; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Compute zstd time delta
        local prev_m1t="${prev_zstd_time[$key_zstd]:-}"
        if [[ -n "$zstd_time" && -n "$prev_m1t" && "$(awk "BEGIN { print ($prev_m1t > 0) }" 2>/dev/null)" == "1" ]]; then
            zstd_time_delta=$(awk "BEGIN { d = 100.0 * ($zstd_time - $prev_m1t) / $prev_m1t; printf "%+.1f%%", d }" 2>/dev/null || echo "?")
        fi

        # Decode time/mem deltas
        local zlib_dec_delta="—" zlib_mem_delta="—" zstd_dec_delta="—" zstd_mem_delta="—"
        local prev_m0d="${prev_zlib_dec_time[$key_zlib]:-}"
        if [[ -n "$zlib_dec_time" && "$zlib_dec_time" != "FAIL" && -n "$prev_m0d" && "$prev_m0d" != "FAIL" && "$(awk "BEGIN { print ($prev_m0d > 0) }" 2>/dev/null)" == "1" ]]; then
            zlib_dec_delta=$(awk "BEGIN { d = 100.0 * ($zlib_dec_time - $prev_m0d) / $prev_m0d; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m0dm="${prev_zlib_dec_mem[$key_zlib]:-}"
        if [[ -n "$zlib_dec_mem" && "$zlib_dec_mem" != "FAIL" && -n "$prev_m0dm" && "$prev_m0dm" != "FAIL" && "$prev_m0dm" -gt 0 ]]; then
            zlib_mem_delta=$(awk "BEGIN { d = 100.0 * ($zlib_dec_mem - $prev_m0dm) / $prev_m0dm; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m1d="${prev_zstd_dec_time[$key_zstd]:-}"
        if [[ -n "$zstd_dec_time" && "$zstd_dec_time" != "FAIL" && -n "$prev_m1d" && "$prev_m1d" != "FAIL" && "$(awk "BEGIN { print ($prev_m1d > 0) }" 2>/dev/null)" == "1" ]]; then
            zstd_dec_delta=$(awk "BEGIN { d = 100.0 * ($zstd_dec_time - $prev_m1d) / $prev_m1d; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi
        local prev_m1dm="${prev_zstd_dec_mem[$key_zstd]:-}"
        if [[ -n "$zstd_dec_mem" && "$zstd_dec_mem" != "FAIL" && -n "$prev_m1dm" && "$prev_m1dm" != "FAIL" && "$prev_m1dm" -gt 0 ]]; then
            zstd_mem_delta=$(awk "BEGIN { d = 100.0 * ($zstd_dec_mem - $prev_m1dm) / $prev_m1dm; printf \"%+.1f%%\", d }" 2>/dev/null || echo "?")
        fi

        printf "|%-24s|%11s|%11s|%11s|%11s|%11s|%11s|%11s|%11s|\n" \
            "$stem" "$zlib_size_delta" "$zlib_time_delta" "$zlib_dec_delta" "$zlib_mem_delta" \
            "$zstd_size_delta" "$zstd_time_delta" "$zstd_dec_delta" "$zstd_mem_delta" \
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

Historical performance over time. Appended by \`scripts/local/zmbv-benchmark.sh\` each run.

| Date | Commit | Fixtures | zlib avg/src | zstd avg/src | zlib avg time | zstd avg time | zlib avg dec/s | zstd avg dec/s | zlib avg mem | zstd avg mem |
|:----|:------|:--------:|:----------:|:----------:|:-----------:|:-----------:|:------------:|:------------:|:----------:|:----------:|
TRENDHEADER
    fi

    # Compute averages from the current run
    local zlib_sum_src=0 zlib_count_src=0 zstd_sum_src=0 zstd_count_src=0
    local zlib_sum_time=0 zlib_count_time=0 zstd_sum_time=0 zstd_count_time=0
    local zlib_sum_dec=0 zlib_count_dec=0 zstd_sum_dec=0 zstd_count_dec=0
    while IFS='|' read -r c stem _ _ _ frames _ _ _ _ _ zlib_size zlib_time zlib_vs_src _ zlib_dec_time zlib_dec_mem zstd_size zstd_time zstd_vs_src _ zstd_dec_time zstd_dec_mem; do
        [[ -z "$stem" ]] && continue
        if [[ -n "$zlib_vs_src" ]]; then
            zlib_sum_src=$(echo "$zlib_sum_src + ${zlib_vs_src%%%}" | bc -l 2>/dev/null || echo "$zlib_sum_src")
            zlib_count_src=$((zlib_count_src + 1))
        fi
        if [[ -n "$zstd_vs_src" ]]; then
            zstd_sum_src=$(echo "$zstd_sum_src + ${zstd_vs_src%%%}" | bc -l 2>/dev/null || echo "$zstd_sum_src")
            zstd_count_src=$((zstd_count_src + 1))
        fi
        if [[ -n "$zlib_time" ]]; then
            zlib_sum_time=$(echo "$zlib_sum_time + $zlib_time" | bc -l 2>/dev/null || echo "$zlib_sum_time")
            zlib_count_time=$((zlib_count_time + 1))
        fi
        if [[ -n "$zstd_time" ]]; then
            zstd_sum_time=$(echo "$zstd_sum_time + $zstd_time" | bc -l 2>/dev/null || echo "$zstd_sum_time")
            zstd_count_time=$((zstd_count_time + 1))
        fi
        # Decode speed: frames / time → higher is better
        if [[ -n "$zlib_dec_time" && "$zlib_dec_time" != "FAIL" && "$(awk "BEGIN { print ($zlib_dec_time > 0) }" 2>/dev/null)" == "1" && -n "$frames" && "$frames" -gt 0 ]]; then
            local zlib_fps
            zlib_fps=$(awk "BEGIN { printf "%.1f", $frames / $zlib_dec_time }" 2>/dev/null || echo "0")
            zlib_sum_dec=$(echo "$zlib_sum_dec + $zlib_fps" | bc -l 2>/dev/null || echo "$zlib_sum_dec")
            zlib_count_dec=$((zlib_count_dec + 1))
        fi
        if [[ -n "$zstd_dec_time" && "$zstd_dec_time" != "FAIL" && "$(awk "BEGIN { print ($zstd_dec_time > 0) }" 2>/dev/null)" == "1" && -n "$frames" && "$frames" -gt 0 ]]; then
            local zstd_fps
            zstd_fps=$(awk "BEGIN { printf "%.1f", $frames / $zstd_dec_time }" 2>/dev/null || echo "0")
            zstd_sum_dec=$(echo "$zstd_sum_dec + $zstd_fps" | bc -l 2>/dev/null || echo "$zstd_sum_dec")
            zstd_count_dec=$((zstd_count_dec + 1))
        fi
    done < "$REPORT_TMP"

    local zlib_avg_src="—" zstd_avg_src="—" zlib_avg_time="—" zstd_avg_time="—"
    if (( zlib_count_src > 0 )); then
        zlib_avg_src=$(awk "BEGIN { printf "%.1f%%", $zlib_sum_src / $zlib_count_src }" 2>/dev/null || echo "—")
    fi
    if (( zstd_count_src > 0 )); then
        zstd_avg_src=$(awk "BEGIN { printf "%.1f%%", $zstd_sum_src / $zstd_count_src }" 2>/dev/null || echo "—")
    fi
    if (( zlib_count_time > 0 )); then
        zlib_avg_time=$(awk "BEGIN { printf "%.2fs", $zlib_sum_time / $zlib_count_time }" 2>/dev/null || echo "—")
    fi
    if (( zstd_count_time > 0 )); then
        zstd_avg_time=$(awk "BEGIN { printf "%.2fs", $zstd_sum_time / $zstd_count_time }" 2>/dev/null || echo "—")
    fi

    local zlib_avg_dec="—" zstd_avg_dec="—" zlib_avg_mem="—" zstd_avg_mem="—"
    if (( zlib_count_dec > 0 )); then
        zlib_avg_dec=$(awk "BEGIN { printf \"%.1f/s\", $zlib_sum_dec / $zlib_count_dec }" 2>/dev/null || echo "—")
    fi
    if (( zstd_count_dec > 0 )); then
        zstd_avg_dec=$(awk "BEGIN { printf \"%.1f/s\", $zstd_sum_dec / $zstd_count_dec }" 2>/dev/null || echo "—")
    fi

    printf "|%-6s |%-8s|%9d|%12s|%12s|%13s|%13s|%13s|%13s|%11s|%11s|\n" \
        "$timestamp_short" "$git_hash" ${#INPUTS[@]} \
        "$zlib_avg_src" "$zstd_avg_src" "$zlib_avg_time" "$zstd_avg_time" \
        "$zlib_avg_dec" "$zstd_avg_dec" "$zlib_avg_mem" "$zstd_avg_mem" >> "$trend_file"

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
    zstd_src_pcts = []
    zstd_times = []
    zstd_dec_speeds = []
    zstd_dec_mems = []
    zlib_src_pcts = []
    zlib_times = []
    zlib_dec_speeds = []
    zlib_dec_mems = []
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
                # zlib_size(11) zlib_time(12) zlib_vs_src(13) zlib_vs_raw(14)
                # zlib_dec_time(15) zlib_dec_mem(16)
                # zstd_size(17) zstd_time(18) zstd_vs_src(19) zstd_vs_raw(20)
                # zstd_dec_time(21) zstd_dec_mem(22)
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

                zstdsp = pct_val(parts[19] if len(parts) > 19 else "")
                if zstdsp is not None:
                    zstd_src_pcts.append(zstdsp)
                zstdt = float_val(parts[18] if len(parts) > 18 else "")
                if zstdt is not None:
                    zstd_times.append(zstdt)

                zlibsp = pct_val(parts[13] if len(parts) > 13 else "")
                if zlibsp is not None:
                    zlib_src_pcts.append(zlibsp)
                zlibt = float_val(parts[12] if len(parts) > 12 else "")
                if zlibt is not None:
                    zlib_times.append(zlibt)

                # Decode speed: frames / time
                fr = float_val(parts[5] if len(parts) > 5 else "")
                if fr is not None and fr > 0:
                    zstddt = float_val(parts[21] if len(parts) > 21 else "")
                    if zstddt is not None and zstddt > 0:
                        zstd_dec_speeds.append(fr / zstddt)
                    zlibdt = float_val(parts[15] if len(parts) > 15 else "")
                    if zlibdt is not None and zlibdt > 0:
                        zlib_dec_speeds.append(fr / zlibdt)

                # Decode memory (KB)
                zstddm = float_val(parts[22] if len(parts) > 22 else "")
                if zstddm is not None:
                    zstd_dec_mems.append(zstddm)
                zlibdm = float_val(parts[16] if len(parts) > 16 else "")
                if zlibdm is not None:
                    zlib_dec_mems.append(zlibdm)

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
        "zstd_src": fmt_pct(avg(zstd_src_pcts)),
        "zstd_time": fmt_time(avg(zstd_times)),
        "zstd_dec": fmt_speed(avg(zstd_dec_speeds)),
        "zstd_mem": fmt_mem(avg(zstd_dec_mems)),
        "zlib_src": fmt_pct(avg(zlib_src_pcts)),
        "zlib_time": fmt_time(avg(zlib_times)),
        "zlib_dec": fmt_speed(avg(zlib_dec_speeds)),
        "zlib_mem": fmt_mem(avg(zlib_dec_mems)),
        # Raw values for charting
        "zstd_src_raw": avg(zstd_src_pcts),
        "zstd_time_raw": avg(zstd_times),
        "zstd_dec_raw": avg(zstd_dec_speeds),
        "zstd_mem_raw": avg(zstd_dec_mems) if zstd_dec_mems else None,
        "zlib_src_raw": avg(zlib_src_pcts),
        "zlib_time_raw": avg(zlib_times),
        "zlib_dec_raw": avg(zlib_dec_speeds),
        "zlib_mem_raw": avg(zlib_dec_mems) if zlib_dec_mems else None,
        "short_ts": meta.get("timestamp", "")[:10] if meta.get("timestamp") else d[-12:-8],
    })

if not archives:
    # No archives yet — write a placeholder
    with open(HISTORY_FILE, "w") as f:
        f.write("""<!doctype html><html lang="en"><head><meta charset="utf-8">
<title>Benchmark History</title><style>body{font-family:system-ui,sans-serif;margin:2rem auto;max-width:800px;color:#888;}</style>
</head><body><h1>Benchmark History</h1><p>No archived runs yet. Run <code>scripts/local/zmbv-benchmark.sh</code> to start collecting data.</p></body></html>""")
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

def fmt_zstd_src(v):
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
<td>{d["zlib_src"]}</td>
<td>{d["zstd_src"]}</td>
<td>{d["zlib_time"]}</td>
<td>{d["zstd_time"]}</td>
<td>{d["zlib_dec"]}</td>
<td>{d["zstd_dec"]}</td>
<td>{d["zlib_mem"]}</td>
<td>{d["zstd_mem"]}</td>
</tr>"""

zstd_src_chart = svg_timeline(archives, "zstd_src_raw", "Zstd avg/src", "%", fmt_zstd_src, "#3d9e6a")
zstd_time_chart = svg_timeline(archives, "zstd_time_raw", "Zstd avg encode time", "s", fmt_time_sec, "#e68a2e")
zstd_dec_chart = svg_timeline(archives, "zstd_dec_raw", "Zstd avg decode speed", "fps", fmt_fps, "#4a78c8")
zstd_mem_chart = svg_timeline(archives, "zstd_mem_raw", "Zstd avg decode memory", "KB", fmt_mem_kb, "#9b59b6")

best_src = min((d for d in archives if d["zstd_src_raw"] is not None), key=lambda d: d["zstd_src_raw"], default=archives[0] if archives else None)
best_dec = max((d for d in archives if d["zstd_dec_raw"] is not None), key=lambda d: d["zstd_dec_raw"], default=archives[0] if archives else None)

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
  <div class="stat-card"><div class="num best">{best_src["zstd_src"]}</div><div class="label">Best Zstd/src</div></div>
  <div class="stat-card"><div class="num best">{best_dec["zstd_dec"]}</div><div class="label">Best Zstd dec speed</div></div>
</div>

<h2>Timeline</h2>
<div class="chart-container">
<h3>Zstd avg compression ratio (% of source)</h3>
{zstd_src_chart}
</div>
<div class="chart-container">
<h3>Zstd avg encode time</h3>
{zstd_time_chart}
</div>
<div class="chart-container">
<h3>Zstd avg decode speed</h3>
{zstd_dec_chart}
</div>
<div class="chart-container">
<h3>Zstd avg decode memory</h3>
{zstd_mem_chart}
</div>

<h2>All Runs</h2>
<table>
<thead><tr>
<th>Date</th><th>Commit</th><th>N</th>
<th>zlib/src</th><th>zstd/src</th><th>zlib time</th><th>zstd time</th>
<th>zlib dec/s</th><th>zstd dec/s</th><th>zlib mem</th><th>zstd mem</th>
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
if $SKIP_ZSTD; then
    echo "  zstd: SKIPPED" >&2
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
