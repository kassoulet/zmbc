#!/usr/bin/env bash
#
# zmbv-historical-benchmark — fast, reproducible benchmark of 3 pixel
# formats (PAL8, RGB565, XRGB8888) at 256 frames each. Designed to run
# per commit and track the evolution of compression ratio, encode speed,
# and decode speed over the project's history.
#
# Usage:
#   scripts/bench/zmbv-historical-benchmark.sh
#
# Output:
#   benchmark/fixtures/         — 256-frame clips extracted from avi-repack
#   benchmark/runs/<commit>.json — per-commit result blob
#   benchmark/history.json      — aggregate run log
#   benchmark/history.md        — human-readable trend report
#
# Requirements:
#   - cargo (Rust toolchain) with zmbc-encoder + zmbc-inspect built (release)
#   - GNU time (/usr/bin/time or gtime) for CPU + RSS measurement
#   - ffmpeg / ffprobe on PATH
#   - python3 on PATH
#   - avi-repack/andropolis.mkv, women_007.mkv, dope_003.mkv

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/../.." && pwd)

# ── Paths ─────────────────────────────────────────────────────────────────
BENCH_DIR="$project_root/benchmark"
FIXTURE_DIR="$BENCH_DIR/fixtures"
RUNS_DIR="$BENCH_DIR/runs"
HISTORY_JSON="$BENCH_DIR/history.json"
HISTORY_MD="$BENCH_DIR/history.md"

# ── Locate binaries ───────────────────────────────────────────────────────
find_bin() {
    local name=$1
    local candidates=()
    if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
        candidates+=("$CARGO_TARGET_DIR/release/$name")
        candidates+=("$CARGO_TARGET_DIR/debug/$name")
    fi
    candidates+=("$project_root/target/release/$name")
    candidates+=("$project_root/target/debug/$name")
    if command -v "$name" >/dev/null 2>&1; then
        echo "$name"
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

ZMBV_PACK=$(find_bin zmbc-encoder)
ZMBV_INSPECT=$(find_bin zmbc-inspect)

find_gnu_time() {
    for candidate in /usr/bin/time gtime; do
        local p
        p=$(command -v "$candidate" 2>/dev/null || echo "")
        if [[ -x "$p" ]]; then
            if "$p" -v /bin/true 2>&1 | grep 'Maximum resident' >/dev/null 2>&1; then
                echo "$p"
                return 0
            fi
        fi
    done
    echo ""
}
GNU_TIME=$(find_gnu_time)

# ── Upfront validation ────────────────────────────────────────────────────
die() { echo "ERROR: $*" >&2; exit 1; }

[[ -n "$ZMBV_PACK" ]]    || die "zmbc-encoder not found. Build: cargo build --release --workspace"
[[ -n "$ZMBV_INSPECT" ]] || die "zmbc-inspect not found. Build: cargo build --release -p zmbc-inspect"
[[ -n "$GNU_TIME" ]]     || die "GNU time not found. Install: apt install time"
command -v ffmpeg  >/dev/null || die "ffmpeg not found on PATH"
command -v ffprobe >/dev/null || die "ffprobe not found on PATH"
command -v python3 >/dev/null || die "python3 not found on PATH"

# ── Git info ──────────────────────────────────────────────────────────────
GIT_HASH=$(git -C "$project_root" rev-parse --short HEAD 2>/dev/null || echo "unknown")
TIMESTAMP=$(date -u '+%Y-%m-%dT%H:%M:%SZ')
TIMESTAMP_SHORT=$(date '+%Y-%m-%d %H:%M')

# ── Ensure directories ────────────────────────────────────────────────────
mkdir -p "$FIXTURE_DIR" "$RUNS_DIR"

# ── Source videos → 256-frame fixtures ────────────────────────────────────
# Each entry: <name>|<source_mkv>|<pix_fmt>|<width>|<height>|<seek_offset_secs>
# seek_offset_secs: how many seconds to skip into the source (before -i for
# fast seek). Tune per fixture to avoid blank/static intros — pick a section
# with representative content after manual review of the source video.
# We extract 256 frames as rawvideo then remux to a tiny MKV.
# Using rawvideo → zmbv intra re-encode keeps the per-frame pixel data
# byte-exact while avoiding the huge Matroska rawvideo overhead.  The
# zmbv codec is intra-only so the result is equivalent to raw frames.
declare -A FIXTURE_SPEC
FIXTURE_SPEC["pal8"]="avi-repack/andropolis.mkv|pal8|384|272|360"
FIXTURE_SPEC["rgb565"]="avi-repack/women_007.mkv|rgb565le|320|240|60"
FIXTURE_SPEC["xrgb8888"]="avi-repack/xtal_004.mkv|bgr0|320|200|50"

generate_fixtures() {
    echo "=== Generating 256-frame fixtures ===" >&2
    for name in pal8 rgb565 xrgb8888; do
        IFS='|' read -r src pix w h seek_secs <<< "${FIXTURE_SPEC[$name]}"
        local src_path="$project_root/$src"
        local out="$FIXTURE_DIR/${name}_s${seek_secs}_256f.mkv"

        if [[ -f "$out" ]]; then
            local existing
            existing=$(ffprobe -v error -count_frames -select_streams v:0 \
                -show_entries stream=nb_read_frames -of csv=p=0 "$out" 2>/dev/null | head -1)
            if [[ "$existing" == "256" ]]; then
                echo "  [skip] $name: already exists ($existing frames)" >&2
                continue
            fi
            echo "  [regen] $name: $existing frames → 256" >&2
            # Clean up any old-offset fixtures so we don't accumulate cruft
            rm -f "$FIXTURE_DIR/${name}_s"*"_256f.mkv"
        fi

        if [[ ! -f "$src_path" ]]; then
            die "source video not found: $src_path"
        fi

        echo "  [gen] $name: $src @ ${seek_secs}s → 256 frames ($w×$h $pix)" >&2
        # -ss offset skips into the source to avoid blank/static intros.
        # Placed before -i for fast seek.
        ffmpeg -y -hide_banner -loglevel error -stats \
            -ss "$seek_secs" \
            -i "$src_path" \
            -vframes 256 \
            -pix_fmt "$pix" \
            -c:v zmbv -compression_level 9 \
            -an \
            -f matroska \
            "$out" || die "ffmpeg failed for $name"

        local nframes
        nframes=$(ffprobe -v error -count_frames -select_streams v:0 \
            -show_entries stream=nb_read_frames -of csv=p=0 "$out" 2>/dev/null | head -1)
        echo "    wrote $out (${nframes:-?} frames, $(wc -c < "$out" | tr -d ' ') bytes)" >&2
    done
    echo "" >&2
}

# ── Helpers ───────────────────────────────────────────────────────────────

human_size() {
    local bytes=$1
    if [[ -z "$bytes" || "$bytes" -le 0 ]]; then
        echo "0B"
    elif (( bytes >= 1073741824 )); then
        awk "BEGIN { printf \"%.1fG\", $bytes/1073741824 }"
    elif (( bytes >= 1048576 )); then
        awk "BEGIN { printf \"%.1fM\", $bytes/1048576 }"
    elif (( bytes >= 1024 )); then
        awk "BEGIN { printf \"%.1fK\", $bytes/1024 }"
    else
        echo "${bytes}B"
    fi
}

# Parse GNU time -v output for user+system CPU time and peak RSS (kB).
parse_time_output() {
    local time_file=$1
    local cpu_s rss_kb
    cpu_s=$(awk '/User time/  { ut=$NF }
                  /System time/ { st=$NF }
                  END { if (ut!="" && st!="") printf "%.3f", ut+st }' "$time_file" 2>/dev/null || echo "")
    rss_kb=$(grep 'Maximum resident' "$time_file" 2>/dev/null | awk '{print $NF}' || echo "")
    echo "${cpu_s:-0}|${rss_kb:-0}"
}

# ── Benchmark one fixture ─────────────────────────────────────────────────
benchmark_one() {
    local name=$1
    IFS='|' read -r _src pix w h seek_secs <<< "${FIXTURE_SPEC[$name]}"
    local fixture="$FIXTURE_DIR/${name}_s${seek_secs}_256f.mkv"

    # Compute raw uncompressed size
    local bppb raw_per_frame raw_total
    case "$pix" in
        pal8|pal8le) bppb=1 ;;
        rgb565le|rgb565|rgb555le|rgb555) bppb=2 ;;
        bgr24) bppb=3 ;;
        bgr0|bgra|argb|rgba) bppb=4 ;;
        *) bppb=4 ;;
    esac
    raw_per_frame=$(( w * h * bppb ))
    raw_total=$(( raw_per_frame * 256 ))

    local tmpdir
    tmpdir=$(mktemp -d -t histbench.XXXXXX)
    # Cleanup on any exit path
    trap "rm -rf '$tmpdir'" EXIT

    local result_json="  {"
    result_json+="\"name\":\"$name\","
    result_json+="\"width\":$w,\"height\":$h,"
    result_json+="\"pix_fmt\":\"$pix\","
    result_json+="\"seek_offset_s\":$seek_secs,"
    result_json+="\"frames\":256,"
    result_json+="\"raw_bytes\":$raw_total,"
    result_json+="\"modes\":{"

    local first_mode=true
    for mode in 0 1; do
        local comp_label mode_label
        if (( mode == 0 )); then
            comp_label="zlib"
            mode_label="zlib"
        else
            comp_label="zstd"
            mode_label="zstd"
        fi

        local zmbc_out="$tmpdir/${name}_m${mode}.zmbc"
        local time_tmp="$tmpdir/time_m${mode}.txt"

        # ── Encode ─────────────────────────────────────────────────────
        echo -n "  ${name} ${mode_label}: encode..." >&2
        local enc_size enc_cpu
        local comp_flag=()
        if [[ "$mode" == "0" ]]; then
            comp_flag=(--mode zlib)
        fi
        if "$GNU_TIME" -v "$ZMBV_PACK" pack --from-video "$fixture" \
            -o "$zmbc_out" "${comp_flag[@]}" --no-audio \
            >/dev/null 2>"$time_tmp"; then
            enc_size=$(wc -c < "$zmbc_out" | tr -d ' ')
            IFS='|' read -r enc_cpu _enc_rss <<< "$(parse_time_output "$time_tmp")"
            echo " $(human_size "$enc_size") ${enc_cpu}s" >&2
        else
            echo " FAIL" >&2
            enc_size=0; enc_cpu=0
        fi

        # ── Decode (3 warm-up runs + 1 measured) ──────────────────────
        local dec_cpu=0 dec_rss=0
        if [[ -f "$zmbc_out" && "$enc_size" -gt 0 ]]; then
            # 3 warm-up decodes to stabilise CPU cache + branch predictor
            for _ in {1..3}; do
                "$ZMBV_INSPECT" zmbc "$zmbc_out" --bench >/dev/null 2>&1 || true
            done
            # Measured run
            echo -n "    decode..." >&2
            if "$GNU_TIME" -v "$ZMBV_INSPECT" zmbc "$zmbc_out" --bench \
                >/dev/null 2>"$time_tmp"; then
                IFS='|' read -r dec_cpu dec_rss <<< "$(parse_time_output "$time_tmp")"
                local dec_fps
                if [[ "$(awk "BEGIN { print ($dec_cpu > 0) }" 2>/dev/null)" == "1" ]]; then
                    dec_fps=$(awk "BEGIN { printf \"%.0f\", 256 / $dec_cpu }" 2>/dev/null || echo "0")
                else
                    dec_fps=0
                fi
                echo " ${dec_cpu}s (${dec_fps} fps)" >&2
            else
                echo " FAIL" >&2
            fi
        fi

        # Ratio vs raw
        local ratio="0"
        if [[ "$raw_total" -gt 0 && "$enc_size" -gt 0 ]]; then
            ratio=$(awk "BEGIN { printf \"%.2f\", 100.0 * $enc_size / $raw_total }" 2>/dev/null || echo "0")
        fi

        $first_mode || result_json+=","
        first_mode=false
        result_json+="\"$comp_label\":{"
        result_json+="\"compressed_bytes\":$enc_size,"
        result_json+="\"ratio_vs_raw_pct\":$ratio,"
        result_json+="\"encode_cpu_s\":$enc_cpu,"
        result_json+="\"decode_cpu_s\":$dec_cpu,"
        if [[ "$(awk "BEGIN { print ($dec_cpu > 0) }" 2>/dev/null)" == "1" ]]; then
            result_json+="\"decode_fps\":$(awk "BEGIN { printf \"%.1f\", 256 / $dec_cpu }" 2>/dev/null || echo "0"),"
        else
            result_json+="\"decode_fps\":0,"
        fi
        result_json+="\"decode_rss_kb\":${dec_rss:-0}"
        result_json+="}"
    done
    result_json+="}}"

    echo "$result_json"

    # Clean up temp dir
    rm -rf "$tmpdir"
    trap - EXIT
}

# ── Generate history.md ───────────────────────────────────────────────────
generate_report() {
    echo "=== Generating history report ===" >&2

    if [[ ! -f "$HISTORY_JSON" ]]; then
        echo "  [skip] no history.json yet" >&2
        return
    fi

    python3 - "$HISTORY_JSON" "$HISTORY_MD" <<'PYEOF'
import json, sys, os

history_path = sys.argv[1]
md_path = sys.argv[2]

with open(history_path) as f:
    data = json.load(f)

runs = data.get("runs", [])
if not runs:
    print("No runs in history.", file=sys.stderr)
    sys.exit(0)

lines = []
lines.append("# ZMBC Historical Benchmark")
lines.append("")
lines.append("Evolution of compression ratio, encode speed, and decode speed")
lines.append("across commits. Each run measures 256 frames per pixel format")
lines.append("(PAL8 384×272, RGB565 320×240, XRGB8888 320×200).")
lines.append("Timing is user+system CPU seconds (not wall clock).")
lines.append("")

# ── Shared formatters ─────────────────────────────────────────────────
def fmt_size(b):
    if b <= 0: return "—"
    if b >= 1073741824: return f"{b/1073741824:.1f}G"
    if b >= 1048576: return f"{b/1048576:.1f}M"
    if b >= 1024: return f"{b/1024:.1f}K"
    return f"{b}B"

def fmt_cpu(s):
    if s is None or s <= 0: return "—"
    return f"{s:.2f}s"

def avg(lst):
    return sum(lst)/len(lst) if lst else 0

# ── Per-fixture trend tables ──────────────────────────────────────────
fixture_names = ["pal8", "rgb565", "xrgb8888"]
fixture_labels = {
    "pal8": "PAL8 (384×272, indexed)",
    "rgb565": "RGB565 (320×240, 16-bit)",
    "xrgb8888": "XRGB8888 (320×200, 32-bit)",
}

for fname in fixture_names:
    label = fixture_labels[fname]
    lines.append(f"## {label}")
    lines.append("")
    lines.append("| Date | Commit | zlib size | zlib ratio | zlib enc | zstd size | zstd ratio | zstd enc | dec fps | RSS |")
    lines.append("|:-----|:-------|:---------:|:----------:|:--------:|:---------:|:----------:|:--------:|:------:|:---:|")

    for run in runs:
        ts = run.get("timestamp_short", run.get("timestamp", "")[:16])
        commit = run.get("commit", "?")
        fixtures = run.get("fixtures", [])
        for fix in fixtures:
            if fix.get("name") != fname:
                continue
            modes = fix.get("modes", {})

            zlib = modes.get("zlib", {})
            zstd = modes.get("zstd", {})

            zlib_sz = fmt_size(zlib.get("compressed_bytes", 0))
            zlib_ratio = f"{zlib.get('ratio_vs_raw_pct', 0):.2f}%"
            zlib_enc = fmt_cpu(zlib.get("encode_cpu_s", 0))
            zstd_sz = fmt_size(zstd.get("compressed_bytes", 0))
            zstd_ratio = f"{zstd.get('ratio_vs_raw_pct', 0):.2f}%"
            zstd_enc = fmt_cpu(zstd.get("encode_cpu_s", 0))
            dec_fps = f"{zstd.get('decode_fps', 0):.0f}"
            rss_kb = zstd.get("decode_rss_kb", 0)
            if rss_kb and rss_kb > 0:
                rss = fmt_size(rss_kb * 1024)
            else:
                rss = "—"

            lines.append(
                f"| {ts} | `{commit}` | {zlib_sz} | {zlib_ratio} | {zlib_enc} | "
                f"{zstd_sz} | {zstd_ratio} | {zstd_enc} | {dec_fps} | {rss} |"
            )
    lines.append("")

# ── Summary: geometric mean of compression ratios ─────────────────────
lines.append("## Summary")
lines.append("")
lines.append("| Date | Commit | zlib avg ratio | zstd avg ratio | avg dec fps | avg RSS |")
lines.append("|:-----|:-------|:--------------:|:--------------:|:----------:|:------:|")

for run in runs:
    ts = run.get("timestamp_short", run.get("timestamp", "")[:16])
    commit = run.get("commit", "?")
    zlib_ratios = []
    zstd_ratios = []
    dec_fpss = []
    rsss = []
    for fix in run.get("fixtures", []):
        zlib = fix.get("modes", {}).get("zlib", {})
        zstd = fix.get("modes", {}).get("zstd", {})
        zr = zlib.get("ratio_vs_raw_pct", 0)
        sr = zstd.get("ratio_vs_raw_pct", 0)
        df = zstd.get("decode_fps", 0)
        rk = zstd.get("decode_rss_kb", 0)
        zlib_cb = zlib.get("compressed_bytes", 0)
        zstd_cb = zstd.get("compressed_bytes", 0)
        if zlib_cb > 0: zlib_ratios.append(zr)
        if zstd_cb > 0: zstd_ratios.append(sr)
        if df > 0: dec_fpss.append(df)
        if rk > 0: rsss.append(rk)

    zlib_avg = f"{avg(zlib_ratios):.2f}%" if zlib_ratios else "—"
    zstd_avg = f"{avg(zstd_ratios):.2f}%" if zstd_ratios else "—"
    dec_avg = f"{avg(dec_fpss):.0f}" if dec_fpss else "—"

    if rsss:
        avg_rss_bytes = sum(rsss) / len(rsss) * 1024
        if avg_rss_bytes >= 1073741824:
            rss_avg = f"{avg_rss_bytes/1073741824:.1f}G"
        elif avg_rss_bytes >= 1048576:
            rss_avg = f"{avg_rss_bytes/1048576:.1f}M"
        elif avg_rss_bytes >= 1024:
            rss_avg = f"{avg_rss_bytes/1024:.1f}K"
        else:
            rss_avg = f"{avg_rss_bytes:.0f}B"
    else:
        rss_avg = "—"

    lines.append(f"| {ts} | `{commit}` | {zlib_avg} | {zstd_avg} | {dec_avg} | {rss_avg} |")

lines.append("")
lines.append(f"*Generated on {run.get('timestamp', '?')}*" if runs else "*No runs yet*")
lines.append("")
lines.append("Timing: user+system CPU seconds (not wall clock). Reproducible across runs.")
lines.append("Decode FPS = 256 frames / zstd decode CPU seconds.")

with open(md_path, "w") as f:
    f.write("\n".join(lines) + "\n")

print(f"  wrote {md_path}", file=sys.stderr)
PYEOF
    echo "  [report] $HISTORY_MD" >&2
}

# ═══════════════════════════════════════════════════════════════════════════
# Main
# ═══════════════════════════════════════════════════════════════════════════

echo "zmbv-historical-benchmark: commit=$GIT_HASH" >&2
echo "  zmbc-encoder: $ZMBV_PACK" >&2
echo "  zmbc-inspect: $ZMBV_INSPECT" >&2
echo "  output dir:   $BENCH_DIR" >&2
echo "" >&2

# Step 1: Generate 256-frame fixture clips (idempotent)
generate_fixtures

# Step 2: Benchmark each fixture
declare -a FIXTURE_JSONS=()
for name in pal8 rgb565 xrgb8888; do
    echo "--- $name ---" >&2
    json=$(benchmark_one "$name")
    FIXTURE_JSONS+=("$json")
done

# Step 3: Build per-run JSON
RUN_JSON="$RUNS_DIR/${GIT_HASH}.json"
HOST=$(uname -a 2>/dev/null | head -1 | tr -d '"')

{
    echo "{"
    echo "  \"commit\": \"$GIT_HASH\","
    echo "  \"timestamp\": \"$TIMESTAMP\","
    echo "  \"timestamp_short\": \"$TIMESTAMP_SHORT\","
    echo "  \"host\": \"$HOST\","
    echo "  \"zmbc_encoder\": \"$ZMBV_PACK\","
    echo "  \"zmbc_inspect\": \"$ZMBV_INSPECT\","
    echo "  \"ffmpeg\": \"$(ffmpeg -version 2>&1 | head -1 | tr -d '"')\","
    echo "  \"fixtures\": ["
    first=true
    for fj in "${FIXTURE_JSONS[@]}"; do
        $first || echo ","
        first=false
        echo -n "$fj"
    done
    echo ""
    echo "  ]"
    echo "}"
} > "$RUN_JSON"

echo "" >&2
echo "  [run] saved $RUN_JSON" >&2

# Step 4: Append to history.json
if [[ -f "$HISTORY_JSON" ]]; then
    # Read existing runs, append new one, rewrite
    python3 - "$HISTORY_JSON" "$RUN_JSON" <<'PYEOF'
import json, sys

history_path = sys.argv[1]
run_path = sys.argv[2]

with open(history_path) as f:
    history = json.load(f)

with open(run_path) as f:
    new_run = json.load(f)

# Deduplicate by commit hash
runs = history.get("runs", [])
existing_hashes = {r.get("commit") for r in runs}
if new_run["commit"] not in existing_hashes:
    runs.append(new_run)
    # Keep sorted by timestamp
    runs.sort(key=lambda r: r.get("timestamp", ""))
else:
    # Replace existing entry with same hash
    runs = [r for r in runs if r.get("commit") != new_run["commit"]]
    runs.append(new_run)
    runs.sort(key=lambda r: r.get("timestamp", ""))

history["runs"] = runs

with open(history_path, "w") as f:
    json.dump(history, f, indent=2)

print(f"  [history] {history_path}: {len(runs)} run(s)", file=sys.stderr)
PYEOF
else
    # First run: create history.json
    python3 - "$HISTORY_JSON" "$RUN_JSON" <<'PYEOF'
import json, sys

history_path = sys.argv[1]
run_path = sys.argv[2]

with open(run_path) as f:
    new_run = json.load(f)

history = {"runs": [new_run]}

with open(history_path, "w") as f:
    json.dump(history, f, indent=2)

print(f"  [history] created {history_path} (first run)", file=sys.stderr)
PYEOF
fi

# Step 5: Regenerate history.md
generate_report

echo "" >&2
echo "zmbv-historical-benchmark: done." >&2
echo "  Per-run:   $RUN_JSON" >&2
echo "  History:   $HISTORY_JSON" >&2
echo "  Report:    $HISTORY_MD" >&2
