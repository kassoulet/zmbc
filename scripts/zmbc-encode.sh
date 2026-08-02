#!/usr/bin/env bash
#
# zmbc-encode — batch encode videos to .zmbc (zstd + Opus by default, zlib optional).
#
# Usage:
#   scripts/zmbc-encode.sh [options] [<input-file> ...]
#
# Without positional arguments, processes every .mkv in avi-repack/.
# Inputs sharing a `prefix_NNN.ext` pattern (e.g. stuff_001.mkv,
# stuff_002.mkv, stuff_003.mkv) are auto-grouped into a single batch
# and produce one .zmbc per mode — the encoder consumes the group via
# repeated --from-video flags (the §6.32 concat form). A positional
# argument like `stuff_*.mkv` is glob-expanded by the calling shell, so
# `scripts/zmbc-encode.sh stuff_*.mkv` triggers the same grouping.
# Each input file (or group) is encoded with the selected modes/audio
# codecs + GOP variants. By default only the modern zstd + Opus track is
# produced:
#   avi-zmbc/<stem>-m1.zmbc       (zstd deep-pack, Opus audio, 500-frame GOP)
#   avi-zmbc/<stem>-m1-kf64.zmbc  (zstd deep-pack, Opus audio, 64-frame GOP) — only with --kfN
#   avi-zmbc/<stem>-m1-kf128.zmbc (zstd deep-pack, Opus audio, 128-frame GOP) — only with --kfN
#   avi-zmbc/<stem>-m1-kf256.zmbc (zstd deep-pack, Opus audio, 256-frame GOP) — only with --kfN
# The zlib + FLAC baseline can still be produced with --zlib:
#   avi-zmbc/<stem>-m0.zmbc       (zlib baseline, FLAC audio, 500-frame GOP)
#   avi-zmbc/<stem>-m0-kf64.zmbc  (zlib baseline, FLAC audio, 64-frame GOP) — only with --kfN
#   avi-zmbc/<stem>-m0-kf128.zmbc (zlib baseline, FLAC audio, 128-frame GOP) — only with --kfN
#   avi-zmbc/<stem>-m0-kf256.zmbc (zlib baseline, FLAC audio, 256-frame GOP) — only with --kfN
# The report path is derived from the .zmbc output path by replacing the
# `.zmbc` extension with `.html`. Use --no-report to skip them, or
# --report-dir DIR to write all reports into a single folder instead of
# next to each .zmbc (e.g. `--report-dir avi-zmbc/reports/`).
# Use --output-dir to change the destination of the .zmbc files.
#
# Requirements:
#   - zmbc-encoder built (cargo build --release --workspace)
#   - ffmpeg / ffprobe on PATH (libopus encoder required for Opus mode)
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
#   --kfN              Also encode 64/128/256-frame GOP variants (3 extra files per input)
#   --zlib      Also encode the zlib + FLAC baseline (off by default)
#   --opus-bitrate N   Opus bitrate in kbps (default: 96)
#  --zstd-level N          Zstd compression level (0-22, default 19) for zstd
#   --zlib-level N     Zlib compression level (0-9, default 6) for zlib (only with --zlib)
#   --max-jobs N, -j N
#                      Max parallel encoder processes (default: auto = all
#                      CPU cores). Each zmbc-encoder also internally uses
#                      $(nproc)-2 worker threads, so lower values reduce
#                      system overload. Try -j 1 on memory-constrained hosts.
#   -h, --help         Show this help

set -euo pipefail

script_dir=$(cd "$(dirname "$0")" && pwd)
project_root=$(cd "$script_dir/.." && pwd)

# ── Find the encoder binary FIRST ──────────────────────────────────────────
# Resolve ENCODER before the verify dispatch so `run_verify_subcommand`
# has the binary ready (the old code had it after dispatch, causing a
# silent failure when calling `zmbc-encode.sh verify ...`).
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
        echo "WARNING: using DEBUG build ($target_dir/debug/zmbc-encoder) — encoding will be 10-50× slower." >&2
        echo "  Build the release binary first: cargo build --release --workspace" >&2
        echo "$target_dir/debug/zmbc-encoder"
        return
    fi
    # Fallback: local target/ dirs (cargo >= 1.76 defaults).
    if [[ -x "$project_root/target/release/zmbc-encoder" ]]; then
        echo "$project_root/target/release/zmbc-encoder"
        return
    fi
    if [[ -x "$project_root/target/debug/zmbc-encoder" ]]; then
        echo "WARNING: using DEBUG build ($project_root/target/debug/zmbc-encoder) — encoding will be 10-50× slower." >&2
        echo "  Build the release binary first: cargo build --release --workspace" >&2
        echo "$project_root/target/debug/zmbc-encoder"
        return
    fi
    echo ""
}
ENCODER=$(find_encoder)
if [[ -z "$ENCODER" ]]; then
    echo "zmbc-encode: zmbc-encoder binary not found." >&2
    echo "  Build it first: cargo build --release --workspace" >&2
    exit 1
fi

# ── Verify subcommand helper — batch .zmbc integrity checker ──────────
#
# Defined BEFORE the dispatch block because bash executes function
# definitions at runtime — if we called it before defining it, we'd get
# `command not found`. Scans avi-zmbc/ (default encode output dir) when
# no args are given. Aggregates OK/failed counts across all files and
# exits 0 only if every file is clean.
run_verify_subcommand() {
    local ok=0
    local failed=0
    local files=()

    if [[ $# -eq 0 ]]; then
        # Default: scan avi-zmbc/ (the default output directory).
        shopt -s nullglob
        files=(avi-zmbc/*.zmbc)
        if [[ ${#files[@]} -eq 0 ]]; then
            echo "zmbc-encode verify: no .zmbc files in default directory 'avi-zmbc/'" >&2
            echo "  Pass explicit file paths or use --dir <directory>" >&2
            return 1
        fi
    else
        while [[ $# -gt 0 ]]; do
            case $1 in
                --dir)
                    local dir="$2"
                    shift 2
                    if [[ ! -d "$dir" ]]; then
                        echo "zmbc-encode verify: directory not found: $dir" >&2
                        return 1
                    fi
                    shopt -s nullglob
                    local dir_files=("$dir"/*.zmbc)
                    if [[ ${#dir_files[@]} -eq 0 ]]; then
                        echo "zmbc-encode verify: no .zmbc files in directory: $dir" >&2
                    fi
                    files+=("${dir_files[@]}")
                    ;;
                -h|--help)
                    cat >&2 <<'EOF'
zmbc-encode verify — batch-integrity check for .zmbc files.

Usage:
  scripts/zmbc-encode.sh verify [options] [<file> ...]

Without arguments, scans avi-zmbc/*.zmbc (the default output directory).

Options:
  --dir DIRECTORY   Scan all .zmbc files in a directory
  -h, --help        Show this help

For each file, runs `zmbc-encoder verify` which checks:
  - Whole-stream CRC-32C vs the footer trailer
  - Per-GOP CRC-32C vs (gop_video_payload + gop_audio_payload)
  - Video decode of every frame through the inner codec
  - Audio payload FLAC magic + STREAMINFO stub

Exit status: 0 only when every file is bit-rot-free.
EOF
                    return 0
                    ;;
                -*)
                    echo "zmbc-encode verify: unknown option: $1" >&2
                    echo "Usage: scripts/zmbc-encode.sh verify [--dir DIR] [<file> ...]" >&2
                    return 64
                    ;;
                *)
                    files+=("$1")
                    shift
                    ;;
            esac
        done
    fi

    for f in "${files[@]}"; do
        if [[ ! -f "$f" ]]; then
            echo "zmbc-encode verify: skipping — no such file: $f" >&2
            failed=$((failed + 1))
        else
            if "$ENCODER" verify --input "$f"; then
                ok=$((ok + 1))
            else
                failed=$((failed + 1))
            fi
        fi
    done

    echo
    if [[ $ok -gt 0 && $failed -eq 0 ]]; then
        echo "zmbc-encode verify summary: $ok file(s) OK"
        return 0
    else
        echo "zmbc-encode verify summary: $ok OK, $failed failed"
        return 1
    fi
}

# ── Subcommand dispatch ──────────────────────────────────────────────────
# `verify` is the integrity-check subcommand; everything below this
# branch is the encode pipeline. Detect it FIRST so the encode path's
# flag parser (--output-dir, --report-dir, ...) doesn't accidentally
# consume a verify-specific argument.
if [[ ${1:-} == "verify" ]]; then
    shift
    run_verify_subcommand "$@"
    exit $?
fi

# ── Defaults ────────────────────────────────────────────────────────────────
OUTPUT_DIR="avi-zmbc"
REPORT_DIR=""           # empty = sibling-of-.zmbc (default); set = custom dir
FORCE_PAL8=""
KEYFRAME_INTERVAL=""
NO_AUDIO=""
NO_FOOTER=""
ZSTD_LEVEL=""
ZLIB_LEVEL=""
ZLIB_MODE=0              # default OFF; --zlib enables mode 0 (zlib+FLAC)
ENCODE_KF=0                # default OFF; --kfN sets this to 1
KF_SIZES=(64 128 256)       # GOP sizes for --kfN variants
OPUS_BITRATE="--opus-bitrate 96"  # default 96 kbps
GENERATE_REPORT=1        # default ON; --no-report sets this to 0
GENERATE_SUMMARY_REPORT=1  # default ON; --no-summary-report sets this to 0
SUMMARY_REPORT_PATH=""     # empty = $OUTPUT_DIR/index.html; set = custom path
MAX_JOBS=""               # empty = auto (nproc); --max-jobs / -j overrides
USER_INPUTS=()
GENERATED_ZMBCS=()         # populated by the main loop; consumed by write_summary_report

# ── Argument parsing ────────────────────────────────────────────────────────
while [[ $# -gt 0 ]]; do
    case $1 in
        --output-dir) OUTPUT_DIR="$2"; shift 2 ;;
        --report-dir) REPORT_DIR="$2"; shift 2 ;;
        --summary-report) SUMMARY_REPORT_PATH="$2"; GENERATE_SUMMARY_REPORT=1; shift 2 ;;
        --no-summary-report) GENERATE_SUMMARY_REPORT=0; shift ;;
        --force-pal8) FORCE_PAL8="--force-pal8"; shift ;;
        --keyframe-interval) KEYFRAME_INTERVAL="--keyframe-interval $2"; shift 2 ;;
        --no-audio) NO_AUDIO="--no-audio"; shift ;;
        --no-footer) NO_FOOTER="--no-footer"; shift ;;
        --no-report) GENERATE_REPORT=0; shift ;;
        --kfN) ENCODE_KF=1; shift ;;
        --zlib) ZLIB_MODE=1; shift ;;
        --max-jobs) MAX_JOBS="$2"; shift 2 ;;
        -j) MAX_JOBS="$2"; shift 2 ;;
        -j[0-9]*) MAX_JOBS="${1#-j}"; shift ;;
        --opus-bitrate) OPUS_BITRATE="--opus-bitrate $2"; shift 2 ;;
        --zstd-level) ZSTD_LEVEL="--zstd-level $2"; shift 2 ;;
        --zlib-level) ZLIB_LEVEL="--zlib-level $2"; shift 2 ;;
        -h|--help)
            cat >&2 <<'EOF'
zmbc-encode — batch encode videos to .zmbc (zlib + zstd)
              + verify integrity / full decoding of .zmbc files.

Usage:
  scripts/zmbc-encode.sh [options] [<input-file> ...]  # encode
  scripts/zmbc-encode.sh verify <file> [<file> ...]    # verify

Positional arguments (optional):
  One or more video files to encode.  Default: avi-repack/*.mkv.

  Inputs sharing prefix_NNN.ext are auto-grouped — stuff_001 stuff_002
  stuff_003 produces one .zmbc per mode via repeated --from-video (§6.32).

Each input is encoded with zstd + Opus by default:
  avi-zmbc/<stem>-m1.zmbc       (zstd deep-pack, Opus audio, 500-frame GOP)
  avi-zmbc/<stem>-m1-kf64.zmbc  (zstd deep-pack, Opus audio,  64-frame GOP) — only with --kfN
  avi-zmbc/<stem>-m1-kf128.zmbc (zstd deep-pack, Opus audio, 128-frame GOP) — only with --kfN
  avi-zmbc/<stem>-m1-kf256.zmbc (zstd deep-pack, Opus audio, 256-frame GOP) — only with --kfN

With --zlib, also produce the zlib + FLAC baseline:
  avi-zmbc/<stem>-m0.zmbc       (zlib baseline, FLAC audio, 500-frame GOP)
  avi-zmbc/<stem>-m0-kf64.zmbc  (zlib baseline, FLAC audio,  64-frame GOP) — only with --kfN
  avi-zmbc/<stem>-m0-kf128.zmbc (zlib baseline, FLAC audio, 128-frame GOP) — only with --kfN
  avi-zmbc/<stem>-m0-kf256.zmbc (zlib baseline, FLAC audio, 256-frame GOP) — only with --kfN

`verify` reads each .zmbc, walks every block, and checks:
  - whole-stream CRC-32C vs the trailer
  - per-GOP CRC-32C vs (gop_video_payload + gop_audio_payload)
  - video decode of every frame (keyframe layout + delta opcodes)
  - audio payload FLAC magic + STREAMINFO stub
Exit status: 0 only when every file is bit-rot-free.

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
  --kfN                   Also encode 64/128/256-frame GOP variants
  --zlib           Also encode the zlib + FLAC baseline
  --zlib-level N          Zlib compression level (0-9, default 6) for zlib (requires --zlib)
  --max-jobs N, -j N     Max parallel encoder processes (default: auto = all
                          CPU cores). Each zmbc-encoder also internally uses
                          $(nproc)-2 worker threads, so lower values reduce
                          system overload. Try -j 1 on memory-constrained hosts.
  -h, --help              Show this help

Requirements: zmbc-encoder on PATH or under target/release/ or target/debug/.
  Run `cargo build --release --workspace` first.
EOF
            exit 0
            ;;
        --) shift; break ;;
        -*) echo "zmbc-encode: unknown option: $1" >&2; exit 64 ;;
        *) USER_INPUTS+=("$1"); shift ;;
    esac
done

# ── Validate --max-jobs value (must be a positive integer) ──────────────
if [[ -n "$MAX_JOBS" ]]; then
    if ! [[ "$MAX_JOBS" =~ ^[1-9][0-9]*$ ]]; then
        echo "zmbc-encode: --max-jobs / -j requires a positive integer; got '$MAX_JOBS'" >&2
        exit 64
    fi
fi

# ── Group inputs by common prefix+ext (so --concat can join them) ────────
# Files of form `prefix_NNN.ext` that share the same `prefix.ext` are
# bucketized into one record so a single .zmbc output can absorb them
# all via repeated `--from-video` flags (the §6.32 concat form). Each
# bucket is sorted NUMERICALLY by trailing number so `stuff_010.mkv`
# follows `stuff_009.mkv` (lex sort would put 10 before 2). Files not
# matching the pattern become singleton buckets keyed by their path so
# unrelated inputs don't accidentally merge.
group_inputs_by_prefix() {
    python3 - "$@" <<'PY'
import sys, re, subprocess

PATTERN = re.compile(r"^(.+)_(\d+)\.([a-zA-Z0-9]+)$")


def get_dims(path):
    """Return `WxH` (e.g. `640x400`) or `"unknown"` if ffprobe fails.

    The bucket key below includes dims so files with mismatched
    dimensions within the same `prefix_NNN.ext` family split into
    separate buckets — otherwise the encoder's `validate_concat_inputs`
    (added in §6.32 commit 88b4197) rejects the whole batch with
    "dimensions must match across all inputs".

    Specific exceptions only: `CalledProcessError` covers ffprobe
    returning non-zero (corrupt / unrecognized container);
    `FileNotFoundError` covers ffprobe missing from PATH. Both are
    silenced to "unknown" so a single broken file doesn't abort the
    whole batch; the encoder's per-batch validate_concat_inputs will
    surface the real failure downstream if the corruption was severe.
    `KeyboardInterrupt` and other exceptions propagate normally.
    """
    try:
        out = subprocess.check_output(
            ["ffprobe", "-v", "error", "-select_streams", "v:0",
             "-show_entries", "stream=width,height",
             "-of", "csv=s=x:p=0", path],
            text=True,
        )
        return out.strip()
    except (subprocess.CalledProcessError, FileNotFoundError):
        return "unknown"


buckets = {}
for path in sys.argv[1:]:
    if not path:
        continue
    base = path.rsplit("/", 1)[-1]
    m = PATTERN.match(base)
    if m:
        prefix, num, ext = m.group(1), int(m.group(2)), m.group(3)
        dims = get_dims(path)
        # Bucket key now includes dims so a single prefix with mixed
        # dimensions (e.g. astral_* captures that switched resolution
        # mid-stream) splits into per-dimension sub-buckets instead of
        # being rejected as one mismatched batch.
        buckets.setdefault(("prefix", prefix, ext, dims), []).append((num, path))
    else:
        # Singleton: each non-matching file is its own group, keyed by
        # its path so unrelated inputs never share a bucket.
        buckets.setdefault(("singleton", path), []).append((0, path))

# Deterministic output: sort bucket keys, sort entries within.
for key in sorted(buckets.keys()):
    entries = sorted(buckets[key])
    print(" ".join(p for _, p in entries))
PY
}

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

# Bucket each `prefix_NNN.ext` family into one group so the encoder
# can --concat them via repeated --from-video (§6.32). mapfile splits
# stdin into INPUT_GROUPS[] one record per line.
#
# IMPORTANT: the array name MUST NOT be `GROUPS` — that is a bash-
# reserved readonly array holding the current user's GIDs (1000, 20,
# 24, ...). `mapfile -t GROUPS` would silently no-op, and the
# downstream `for group in "${GROUPS[@]}"` loop would iterate over
# GIDs instead of the function output, causing every per-file
# existence check to fail with "no such file: 1000". Three bugs deep
# in a single §6.32 wire-up before someone noticed. Don't undo this.
#
# The `set +o pipefail` / `set -o pipefail` bracket is also load-bearing:
# Python's stdout is closed by mapfile once all N lines are read, so
# Python's atexit flush raises BrokenPipeError (exit 141). With
# pipefail that propagates out of the `<(...)` substitution, and
# `|| true` *inside* the substitution does NOT save us — bash's
# `set -e` still fires on the compound command's perceived exit
# status and kills the script even though mapfile already received
# every byte. Suspending just pipefail (not errexit) is the surgical
# fix (verified by minimal-repro TEST 6 in the commit history).
# `2>/dev/null` still suppresses the BrokenPipeError traceback from
# Python's stderr.
set +o pipefail
mapfile -t INPUT_GROUPS < <(group_inputs_by_prefix "${INPUTS[@]}" 2>/dev/null)
set -o pipefail

mkdir -p "$OUTPUT_DIR"
# Only create the custom report dir when the user asked for it
# (--report-dir); the default sibling layout needs no extra dir.
if [[ -n "$REPORT_DIR" ]]; then
    mkdir -p "$REPORT_DIR"
fi

# ── Encode each input (parallel, scaled to CPU cores) ─────────────────────
if [[ -n "$MAX_JOBS" ]]; then
    max_jobs="$MAX_JOBS"
else
    max_jobs=$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 4)
fi

# HTML-escape a string for safe embedding in element text. The four
# characters that matter: & < > " (apostrophe omitted — we don't use
# attribute-quoted single-quotes anywhere in the report).
html_escape() {
    printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g'
}

# Format a byte count as a human-readable string (KiB / MiB / GiB).
# Binary IEC units (1024-based) to match the per-video HTML report.
human_bytes() {
    local n=$1
    if (( n >= 1073741824 )); then
        awk -v n="$n" 'BEGIN {printf "%.2f GiB", n/1073741824}'
    elif (( n >= 1048576 )); then
        awk -v n="$n" 'BEGIN {printf "%.2f MiB", n/1048576}'
    elif (( n >= 1024 )); then
        awk -v n="$n" 'BEGIN {printf "%.2f KiB", n/1024}'
    else
        printf '%d B' "$n"
    fi
}

# Parse one `zmbc-encoder info` output and emit a single HTML <tr>.
# Empty / failed files get a row with "(error: <reason>)" in a
# single spanning cell so the table is still readable; missing
# values get "—".
info_row() {
    local zmbc_path=$1
    local stem
    stem=$(basename "$zmbc_path" .zmbc)
    # Derive the input stem by stripping the trailing -m{0,1} suffix
    # and optional -kfN variant portion (e.g. stem-m0-kf50 → stem).
    local input_stem
    input_stem=$(printf '%s' "$stem" | sed -E 's/-m[01](-kf[0-9]+)?$//')
    # Derive mode (last char before .zmbc extension).
    local mode="?"
    if [[ "$stem" =~ -m([01])(-kf[0-9]+|-opus)?$ ]]; then
        mode="${BASH_REMATCH[1]}"
    fi

    local info
    if ! info=$("$ENCODER" info --input "$zmbc_path" 2>&1); then
        printf '      <tr><td>%s</td><td>%s</td><td colspan="9" class="err">(error: %s)</td></tr>\n' \
            "$(html_escape "$input_stem")" \
            "$(html_escape "$mode")" \
            "$(html_escape "$info")"
        return
    fi

    # Parse the line-based info output. Each field is on its own line,
    # formatted as "Label:    value" (padded for alignment). We trim
    # leading whitespace + label + ":" + leading whitespace, then take
    # the first space-separated token for the value (to drop the
    # parenthesised notes appended after the main value on some lines).
    local resolution framerate frames compression audio size_bytes rel_path
    resolution=$(printf '%s\n' "$info" | awk -F': *' '/^Resolution:/{print $2; exit}')
    framerate=$(printf '%s\n' "$info" | awk -F': *' '/^Framerate:/{print $2; exit}')
    frames=$(printf '%s\n' "$info" | awk -F': *' '/^Frames seen:/{print $2; exit}')
    compression=$(printf '%s\n' "$info" | awk -F': *' '/^Compression:/{print $2; exit}')
    audio=$(printf '%s\n' "$info" | awk -F': *' '/^Audio:/{print $2; exit}')
    size_bytes=$(wc -c < "$zmbc_path" | tr -d ' ')
    rel_path=$(realpath --relative-to=. "$zmbc_path" 2>/dev/null || echo "$zmbc_path")

    # Format audio to a short token (drop channel/sample-rate details).
    local audio_short
    audio_short=$(printf '%s' "$audio" | awk '{print $1}')

    local report_link="(no report)"
    if (( GENERATE_REPORT )); then
        # Mirror the report path derivation in encode_job (default sibling
        # OR --report-dir). Clicking the .zmbc link opens the per-video HTML.
        local report_filename
        report_filename=$(basename "$zmbc_path" .zmbc).html
        local report_path
        if [[ -n "$REPORT_DIR" ]]; then
            report_path="$REPORT_DIR/$report_filename"
        else
            report_path="${zmbc_path%.zmbc}.html"
        fi
        if [[ -f "$report_path" ]]; then
            local rel_report
            rel_report=$(realpath --relative-to=. "$report_path" 2>/dev/null || echo "$report_path")
            report_link="<a href=\"$(html_escape "$rel_report")\">report</a>"
        fi
    fi

    printf '      <tr>\n'
    printf '        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td>%s</td>\n        <td><code>%s</code></td>\n        <td>%s</td>\n      </tr>\n' \
        "$(html_escape "$input_stem")" \
        "$(html_escape "$mode")" \
        "$(html_escape "$resolution")" \
        "$(html_escape "$framerate")" \
        "$(html_escape "${frames:-—}")" \
        "$(html_escape "$(human_bytes "${size_bytes:-0}")")" \
        "$(html_escape "$compression")" \
        "$(html_escape "$audio_short")" \
        "$(html_escape "$rel_path")" \
        "$report_link"
}

# Write the batch summary HTML table. Called once at the end of the script
# with GENERATED_ZMBCS populated by the main loop. No-op when the user
# passed --no-summary-report.
write_summary_report() {
    if (( ! GENERATE_SUMMARY_REPORT )); then
        return
    fi
    if [[ ${#GENERATED_ZMBCS[@]} -eq 0 ]]; then
        echo "  summary: no .zmbc files generated, skipping"
        return
    fi
    local summary_path
    if [[ -n "$SUMMARY_REPORT_PATH" ]]; then
        summary_path="$SUMMARY_REPORT_PATH"
    else
        summary_path="$OUTPUT_DIR/index.html"
    fi
    # Ensure the parent directory exists (in case --summary-report points
    # to a subdir the user hasn't mkdir'd yet).
    mkdir -p "$(dirname "$summary_path")"

    {
        cat <<HEADER
<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<title>zmbc-encode batch summary — ${#GENERATED_ZMBCS[@]} file(s)</title>
<style>
:root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1280px; padding: 0 1rem;
       background: #fff; color: #111; }
@media (prefers-color-scheme: dark) { body { background: #16181d; color: #e8e8e8; } }
h1 { margin-bottom: 0.2rem; }
.subtitle { color: #888; margin-top: 0; font-family: monospace; }
table { border-collapse: collapse; width: 100%; margin-top: 1rem; }
th, td { text-align: left; padding: 0.4rem 0.8rem; border-bottom: 1px solid #8883;
        font-family: monospace; font-size: 0.88rem; vertical-align: top; }
th { background: #8882; font-weight: 600; color: #666; position: sticky; top: 0; }
@media (prefers-color-scheme: dark) { th { color: #aaa; } }
tbody tr:hover { background: #8881; }
td.err { color: #c33; font-style: italic; }
code { background: #8882; padding: 0.05rem 0.25rem; border-radius: 2px;
       font-family: monospace; font-size: 0.85rem; }
a { color: #4a78c8; text-decoration: none; }
a:hover { text-decoration: underline; }
</style>
</head><body>
<h1>zmbc-encode batch summary</h1>
<p class="subtitle">${#GENERATED_ZMBCS[@]} .zmbc file(s) generated by <code>zmbc-encode.sh</code></p>
<table>
  <thead>
    <tr>
      <th>Input</th><th>Mode</th><th>Resolution</th><th>Framerate</th>
      <th>Frames</th><th>Size</th><th>Compression</th><th>Audio</th>
      <th>.zmbc path</th><th>Report</th>
    </tr>
  </thead>
  <tbody>
HEADER
        for zmbc in "${GENERATED_ZMBCS[@]}"; do
            info_row "$zmbc"
        done
        cat <<FOOTER
  </tbody>
</table>
</body></html>
FOOTER
    } > "$summary_path"
    echo "  summary: wrote $summary_path"
}

encode_group() {
    # mode $1          (0 or 1, the encode mode)
    # output $2        (target .zmbc path)
    # kfi_override $3  (optional: --keyframe-interval N override; pass "" for default)
    # inputs $@        (one or more input files; each becomes a --from-video arg)
    #
    # Multi-input buckets consume all files via repeated --from-video
    # flags so the encoder produces one .zmbc containing a GOP per input
    # (§6.32 concat). Each input boundary forces a new keyframe in the
    # resulting stream; per-frame PCM boundaries are derived from the
    # header's exact rational framerate via `floor((n+1)·R) − floor(n·R)`
    # so A/V sync cannot drift across the boundary.
    local mode=$1
    local output=$2
    local kfi_override=${3:-}
    shift 3
    local inputs=("$@")

    # Skip if the output file already exists.
    if [[ -f "$output" ]]; then
        echo "  mode $mode: skipping — $output already exists"
        return 0
    fi

    # Mode 1 (zstd) uses Opus audio by default. Mode 0 (zlib) still uses
    # FLAC since zlib+opus is an unusual combination not worth testing.
    local audio_codec_arg=()
    if [[ $mode -eq 1 ]]; then
        audio_codec_arg=(--audio-codec opus $OPUS_BITRATE)
    fi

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

    # Build one --from-video flag per input (the §6.32 repeatable form).
    local from_video_args=()
    local f
    for f in "${inputs[@]}"; do
        from_video_args+=(--from-video "$f")
    done

    local compression_flag=()
    if [[ $mode -eq 0 ]]; then
        compression_flag=(--mode zlib)
    fi

    # Multi-input buckets are explicit concatenations (each group is
    # one .zmbc with N GOPs), so force --concat; the default auto mode
    # would otherwise treat non-prefix files as independent encodes.
    local concat_flag=()
    local n=${#inputs[@]}
    if (( n > 1 )); then
        concat_flag=(--concat)
    fi
    if (( n == 1 )); then
        echo "  mode $mode: 1 input → $output"
    else
        echo "  mode $mode: ${n} inputs → $output"
    fi
    # shellcheck disable=SC2086
    if "$ENCODER" encode \
        "${concat_flag[@]}" \
        "${from_video_args[@]}" \
        -o "$output" \
        "${report_arg[@]}" \
        "${audio_codec_arg[@]}" \
        $ZSTD_LEVEL \
        $ZLIB_LEVEL \
        "${compression_flag[@]}" \
        $FORCE_PAL8 \
        ${kfi_override:-$KEYFRAME_INTERVAL} \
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

# ── Main encode loop ──────────────────────────────────────────────────────
# Iterate over bucketized groups (built by group_inputs_by_prefix above).
# Singletons (1 file per group) keep the old per-input behaviour;
# multi-file groups become one .zmbc with N GOPs (the §6.32 concat).
for group in "${INPUT_GROUPS[@]}"; do
    # Split space-separated paths into an array.
    # shellcheck disable=SC2206
    files=( $group )
    n=${#files[@]}

    # Derive stem: use common prefix for multi-file groups, basename for singletons.
    if (( n == 1 )); then
        stem=$(basename "${files[0]}")
        stem=${stem%.*}
    else
        first=$(basename "${files[0]}")
        if [[ "$first" =~ ^(.+)_[0-9]+\.[a-zA-Z0-9]+$ ]]; then
            stem="${BASH_REMATCH[1]}"
        else
            stem="$(basename "${files[0]}" | sed 's/\.[^.]*$//')-concat"
        fi
    fi

    # Verify all input files exist before launching encodes.
    missing=0
    for f in "${files[@]}"; do
        if [[ ! -f "$f" ]]; then
            echo "zmbc-encode: skipping — no such file: $f" >&2
            missing=1
        fi
    done
    if (( missing )); then continue; fi

    if (( n == 1 )); then
        echo "=== $stem ==="
    else
        echo "=== $stem (${n} files: $(basename "${files[0]}") ... $(basename "${files[-1]}")) ==="
    fi

    # Default encode set: zstd + Opus. Zlib + FLAC is opt-in
    # via --zlib so the default workflow produces the modern
    # format only.
    default_modes=(1)
    if (( ZLIB_MODE )); then
        default_modes=(0 1)
    fi

    for mode in "${default_modes[@]}"; do
        output="$OUTPUT_DIR/${stem}-m${mode}.zmbc"
        GENERATED_ZMBCS+=("$output")

        encode_group "$mode" "$output" "" "${files[@]}" &

        # Throttle: wait for a slot when at capacity.
        while (( $(jobs -r | wc -l) >= max_jobs )); do
            wait -n
        done
    done

    if (( ENCODE_KF )); then
        for kf_size in "${KF_SIZES[@]}"; do
            kf_modes=(1)
            if (( ZLIB_MODE )); then
                kf_modes=(0 1)
            fi
            for mode in "${kf_modes[@]}"; do
                output="$OUTPUT_DIR/${stem}-m${mode}-kf${kf_size}.zmbc"
                GENERATED_ZMBCS+=("$output")
                encode_group "$mode" "$output" "--keyframe-interval $kf_size" "${files[@]}" &
                while (( $(jobs -r | wc -l) >= max_jobs )); do
                    wait -n
                done
            done
        done
    fi
done

wait

# ── Batch summary report ────────────────────────────────────────────────────
# Iterate over the .zmbc files we just generated, run `zmbc-encoder info`
# on each, parse the text output, and write a single HTML table.
write_summary_report

echo
