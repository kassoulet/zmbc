#!/usr/bin/env bats
#
# tests/scripts/zmbc-concat_grouping.bats — pins the pure-bash pieces of
# `scripts/zmbc-concat.sh`. Stubs the `ffprobe` binary so the awk
# parser is exercised against fixtures WITHOUT requiring the real
# `ffmpeg` toolchain. The heavy integration path (`cargo run --bin
# zmbc-encoder …`) is covered separately by
# `zmbc-encoder/tests/e2e_concat_multi_input.rs`.
#
# Critically, this suite `source`s the lib (`_zmbc-concat-lib.sh`)
# rather than re-implementing the awk / printf bodies — that way if
# the orchestrator (or the lib) drifts, the bats pin tests FAIL.
#
# Run:
#   bats tests/scripts/zmbc-concat_grouping.bats

setup() {
    WORK="$(mktemp -d)"
    export WORK

    # Drop a static `ffprobe` stub on PATH ahead of the real one.
    # The stub emits the text of $ZMBC_STUB_OUTPUT_<djb2-hash($1)>
    # when one of its argv words matches that hash; otherwise exits 1
    # so the orchestrator's `probe_spec || echo SKIP` branch fires.
    BIN_DIR="$WORK/bin"
    mkdir -p "$BIN_DIR"
    cat >"$BIN_DIR/ffprobe" <<'EOF'
#!/usr/bin/env bash
# Stub ffprobe → key its output by the LAST positional argument (the
# input path). Tests set `ZMBC_STUB_OUTPUT_<basename>=<text>` and the
# stub emits that text. No djb2 hashing — just filename-keyed.
last=""
for a in "$@"; do last="$a"; done
base="${last##*/}"
var="ZMBC_STUB_OUTPUT_${base/./_}"
eval "out=\${!var:-}"
if [[ -n "$out" ]]; then
    printf '%s\n' "$out"
    exit 0
fi
echo "stub-ffprobe: no ZMBC_STUB_OUTPUT_${base/./_} set for $last" >&2
exit 1
EOF
    chmod +x "$BIN_DIR/ffprobe"
    export PATH="$BIN_DIR:$PATH"

    # Source the real lib so the bats tests pin the orchestrator's
    # actual behavior, not a copy-paste duplicate.
    LIB="${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh"
    # shellcheck source=./_zmbc-concat-lib.sh
    . "$LIB"
}

teardown() {
    [[ -n "$WORK" ]] && rm -rf "$WORK"
}

# ── spec_key construction equivalence classes ───────────────────────

@test "spec_key: 7 fields joined with '|' in validate_concat_inputs order" {
    # validate_concat_inputs compares (pix_fmt, w×h, fr, has_audio,
    # audio_codec, audio_sample_rate, audio_channels) field by field
    # — a swapped pair would slip through the bash key but be
    # rejected by the validator. This pin locks the order.
    run spec_key bgr0 720x400 25091/358 1 flac 48000 2
    [ "$output" = "bgr0|720x400|25091/358|1|flac|48000|2" ]
}

@test "spec_key: produces 6 '|' separators for 7 fields" {
    run spec_key rgb565le 640x400 17369/249 1 flac 48000 2
    n=$(printf '%s' "$output" | tr -cd '|' | wc -c)
    [ "$n" -eq 6 ]
}

@test "spec_key: framerate preserved verbatim (num/den exact-rational)" {
    # 5012/100 vs 50/1 — equal under f64 rounding, rejected by
    # validate_concat_inputs because the header is exact-rational.
    # spec_key must keep both num/den numbers intact so the
    # associative-array key comparison is bit-exact.
    a=$(spec_key bgr0 320x200 50/1     0 _ 0 0)
    b=$(spec_key bgr0 320x200 5012/100 0 _ 0 0)
    [ "$a" != "$b" ]
}

# ── One field different → different keys (matching the validator) ──

@test "spec_key: audio presence mismatch → different keys" {
    a=$(spec_key bgr0 320x200 23549/336 1 flac 48000 2)
    b=$(spec_key bgr0 320x200 23549/336 0 _     0     0)
    [ "$a" != "$b" ]
}

@test "spec_key: pixel format mismatch → different keys" {
    a=$(spec_key bgr0     720x400 25091/358 1 flac 48000 2)
    b=$(spec_key rgb565le 720x400 25091/358 1 flac 48000 2)
    [ "$a" != "$b" ]
}

@test "spec_key: audio codec (flac vs opus) → different keys" {
    a=$(spec_key bgr0 640x400 23549/336 1 flac 48000 2)
    b=$(spec_key bgr0 640x400 23549/336 1 opus 48000 2)
    [ "$a" != "$b" ]
}

@test "spec_key: channels mismatch → different keys" {
    a=$(spec_key bgr0 640x400 23549/336 1 flac 48000 2)
    b=$(spec_key bgr0 640x400 23549/336 1 flac 48000 1)
    [ "$a" != "$b" ]
}

@test "spec_key: sample rate mismatch → different keys" {
    a=$(spec_key bgr0 640x400 23549/336 1 flac 48000 2)
    b=$(spec_key bgr0 640x400 23549/336 1 flac 44100 2)
    [ "$a" != "$b" ]
}

@test "spec_key: width/height mismatch → different keys" {
    a=$(spec_key bgr0 720x400 25091/358 1 flac 48000 2)
    b=$(spec_key bgr0 720x480 25091/358 1 flac 48000 2)
    [ "$a" != "$b" ]
}

@test "spec_key: equal field tuples → identical keys (bucket invariant)" {
    a=$(spec_key bgr0 640x400 23549/336 1 opus 48000 2)
    b=$(spec_key bgr0 640x400 23549/336 1 opus 48000 2)
    [ "$a" = "$b" ]
}

# ── probe_spec parser equivalence classes ──────────────────────────

@test "probe_spec: emits 7 space-separated fields for v+a flac source" {
export ZMBC_STUB_OUTPUT_in_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=720\nheight=400\nr_frame_rate=25091/358\ncodec_type=audio\nindex=1\ncodec_name=flac\nsample_rate=48000\nchannels=2'
    run probe_spec "$WORK/bin/ffprobe" "$WORK/in.mkv"
    [ "$status" -eq 0 ]
    [ "$output" = "bgr0 720x400 25091/358 1 flac 48000 2" ]
}

@test "probe_spec: video-only source → has_audio=0 + 3 empty audio fields" {
    # No audio stream → `ac/sr/ch` slots stay empty. Bash `read`
    # with default IFS still parses the trailing whitespace as 3
    # empty fields. validate_concat_inputs needs has_audio=0 to
    # match a sibling video-only clip in the same sub-batch.
export ZMBC_STUB_OUTPUT_scene_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=23549/336'
    run probe_spec "$WORK/bin/ffprobe" "$WORK/scene.mkv"
    [ "$status" -eq 0 ]
    # 5 fields shown (last 3 are empty → ANDed-out tailing whitespace
    # collapses in bats's [ "$output" = ...] comparison via $(...) trim.
    # So the canonical string is "bgr0 320x200 23549/336 0  ".
    [ "$output" = "bgr0 320x200 23549/336 0  " ]
}

@test "probe_spec: opus audio source → codec_name=opus reaches spec" {
    # stuff_001.mkv / stuff_003.mkv canonical shape (opus + bgr0).
export ZMBC_STUB_OUTPUT_stuff_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=640\nheight=400\nr_frame_rate=23549/336\ncodec_type=audio\nindex=1\ncodec_name=opus\nsample_rate=48000\nchannels=2'
    run probe_spec "$WORK/bin/ffprobe" "$WORK/stuff.mkv"
    [ "$status" -eq 0 ]
    [ "$output" = "bgr0 640x400 23549/336 1 opus 48000 2" ]
}

@test "probe_spec: empty ffprobe output → exits 1 (skip in orchestrator)" {
    run probe_spec "$WORK/bin/ffprobe" "$WORK/empty.mkv"
    [ "$status" -eq 1 ]
}

# ── Round-trip: spec_key accepts probe_spec output unaltered ───────

@test "round-trip: probe_spec output flows into spec_key, then validator sees identical pairs" {
    # Two inputs with identical probe data → spec_keys equal →
    # bucket into the same sub-batch → zmbc-encoder's validator
    # accepts the merged --from-video invocation.
export ZMBC_STUB_OUTPUT_stuff_001_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=640\nheight=400\nr_frame_rate=23549/336\ncodec_type=audio\nindex=1\ncodec_name=opus\nsample_rate=48000\nchannels=2'
export ZMBC_STUB_OUTPUT_stuff_003_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=640\nheight=400\nr_frame_rate=23549/336\ncodec_type=audio\nindex=1\ncodec_name=opus\nsample_rate=48000\nchannels=2'
    s1=$(probe_spec "$WORK/bin/ffprobe" "$WORK/stuff_001.mkv")
    s2=$(probe_spec "$WORK/bin/ffprobe" "$WORK/stuff_003.mkv")
    [ "$s1" = "$s2" ]
    # Now feed probe_spec output through spec_key. The two keys must
    # be IDENTICAL (orchestrator's bucket invariant).
    read -r pf wh fr has_aud ac sr ch <<<"$s1"
    k1=$(spec_key "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch")
    read -r pf wh fr has_aud ac sr ch <<<"$s2"
    k2=$(spec_key "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch")
    [ "$k1" = "$k2" ]
    [ "$k1" = "bgr0|640x400|23549/336|1|opus|48000|2" ]
}

@test "round-trip: stuff_001 + stuff_002 mismatch → different keys" {
    # stuff_002 has different fps (28587/496) → different key →
    # separate sub-batch → emit as a singleton (no ≥2 → skip).
export ZMBC_STUB_OUTPUT_stuff_001_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=640\nheight=400\nr_frame_rate=23549/336\ncodec_type=audio\nindex=1\ncodec_name=opus\nsample_rate=48000\nchannels=2'
export ZMBC_STUB_OUTPUT_stuff_002_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=640\nheight=511\nr_frame_rate=28587/496\ncodec_type=audio\nindex=1\ncodec_name=opus\nsample_rate=48000\nchannels=2'
    s1=$(probe_spec "$WORK/bin/ffprobe" "$WORK/stuff_001.mkv")
    s2=$(probe_spec "$WORK/bin/ffprobe" "$WORK/stuff_002.mkv")
    [ "$s1" != "$s2" ]
    read -r pf wh fr has_aud ac sr ch <<<"$s1"
    k1=$(spec_key "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch")
    read -r pf wh fr has_aud ac sr ch <<<"$s2"
    k2=$(spec_key "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch")
    [ "$k1" != "$k2" ]
}

# ── output_name composition ───────────────────────────────────────

@test "output_name: single ≥2 sub-batch, flac audio → simple -concat.zmbc" {
    run output_name bgr0 720x400 25091/358 1 flac 160 1 astral avi-zmbc
    [ "$output" = "avi-zmbc/astral-concat.zmbc" ]
}

@test "output_name: single ≥2 sub-batch, opus audio → -concat-opusN.zmbc" {
    run output_name bgr0 640x400 23549/336 1 opus 160 1 stuff avi-zmbc
    [ "$output" = "avi-zmbc/stuff-concat-opus160.zmbc" ]
}

@test "output_name: single ≥2 sub-batch, video-only → simple -concat.zmbc (no opus suffix)" {
    run output_name bgr0 320x200 23549/336 0 "" 160 1 no avi-zmbc
    [ "$output" = "avi-zmbc/no-concat.zmbc" ]
}

@test "output_name: multiple ≥2 sub-batches, same video spec different audio → distinct filenames" {
    # Two ≥2 sub-batches sharing pix_fmt/w×h/fr but different audio
    # codecs. Without audio in the spec suffix, both would collide
    # on `<family>-concat-<video-spec>.zmbc`. Output_name now folds
    # the audio codec into the suffix to prevent the collision.
    out_a=$(output_name bgr0 640x400 23549/336 1 flac 160 2 astral avi-zmbc)
    out_b=$(output_name bgr0 640x400 23549/336 1 opus 160 2 astral avi-zmbc)
    [ "$out_a" != "$out_b" ]
    [[ "$out_a" == *"-flac"* ]]
    [[ "$out_b" == *"-opus"* ]]
}

@test "output_name: opus suffix bitrate override is honoured" {
    run output_name bgr0 640x400 23549/336 1 opus 96 1 stuff avi-zmbc
    [ "$output" = "avi-zmbc/stuff-concat-opus96.zmbc" ]
}

@test "output_name: rational framerate slashes are sanitised in filename" {
    # Disambiguating spec includes the framerate rational. The
    # '/' inside `25091/358` would create an unintended subdir on
    # save → squash to `_`.
    run output_name bgr0 800x600 10876/155 1 flac 160 2 astral avi-zmbc
    # Filename contains `25091/358` becomes `25091/358` (but '/' is
    # replaced → `25091_358`). Verify NO '/' remains inside the
    # post-`avi-zmbc/` portion of the path.
    base="${output#avi-zmbc/}"
    # Bash-safe: no '/' should remain after the first slash.
    after_first="${base#*/}"
    [[ "$after_first" != *"/"* ]]
    # And the spec component must contain `25091_358` (sanitised).
    [[ "$output" == *"25091_358"* ]] || [[ "$output" == *"10876_155"* ]]
}

# ── Orchestrator dispatch (sub-batch identification) ─────────────────
#
# These tests invoke the orchestrator binary (`scripts/zmbc-concat.sh
# --dry-run`) via `bash` against a synthetic `avi-repack/` populated
# with stubbed-ffprobe stubs. They validate the FULL flow: input
# discovery → probe → bucket → emit ≥2 only.

setup_orchestrator_fixture() {
    local family="$1"
    local repo_root="$WORK/repo"
    mkdir -p "$repo_root/avi-repack"
    # fixture_a
    cat >"$repo_root/avi-repack/${family}_a.mkv" <<<"stub"
    cat >"$repo_root/avi-repack/${family}_b.mkv" <<<"stub"
    cat >"$repo_root/avi-repack/${family}_c.mkv" <<<"stub"
export ZMBC_STUB_OUTPUT_${family}_a_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=23549/336'
export ZMBC_STUB_OUTPUT_${family}_b_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=23549/336'
export ZMBC_STUB_OUTPUT_${family}_c_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=400\nr_frame_rate=23549/336'
    export ZMBC_STUB_OUTPUT_${family}_a_mkv
    export ZMBC_STUB_OUTPUT_${family}_b_mkv
    export ZMBC_STUB_OUTPUT_${family}_c_mkv
    # Place stub ffmpeg/cargo (no-ops) so the orchestrator's
    # `command -v` checks pass even in dry-run (which skips cargo
    # now). CARGO=echo-style fake for non-dry-run mode is exercised
    # by the dedicated bats test below.
    cat >"$repo_root/.fake-cargo" <<'EOF'
#!/usr/bin/env bash
# Print all args as a single command line for assertion.
for a in "$@"; do printf '%s\n' "$a"; done | head -1
exit 0
EOF
    chmod +x "$repo_root/.fake-cargo"
    export PATH="$BIN_DIR:$repo_root:$PATH"
    echo "$repo_root"
}

@test "orchestrator (dry-run): 2-of-3 sub-batch ≥2 emits, 1-of-3 singleton skip" {
    local repo_root
    repo_root="$(setup_orchestrator_fixture drytest)"
    # Copy the script + lib into a temp location so we can run it
    # without polluting the real workspace.
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh" "$repo_root/"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/zmbc-concat.sh" "$repo_root/"
    run bash "$repo_root/zmbc-concat.sh" \
        --families drytest \
        --dry-run \
        --avi-repack "$repo_root/avi-repack" \
        --avi-mzbc "$repo_root/avi-zmbc"
    [ "$status" -eq 0 ]
    # Should emit exactly one ≥2 sub-batch (a + b, w×h=320x200).
    [[ "$output" == *"≥2-batches=1"* ]]
    [[ "$output" == *"size-1-batches=1"* ]]
    # Output dir path appears at least once.
    [[ "$output" == *"$repo_root/avi-zmbc"* ]]
    # And the (dry-run) skip marker shows up at least once.
    [[ "$output" == *"(dry-run) skip"* ]]
    # Summary line.
    [[ "$output" == *"emitted:        1 concat output"* ]]
}

@test "orchestrator (dry-run): --family-concat groups heterogeneous inputs into one batch" {
    local repo_root
    repo_root="$(setup_orchestrator_fixture familytest)"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh" "$repo_root/"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/zmbc-concat.sh" "$repo_root/"
    run bash "$repo_root/zmbc-concat.sh" \
        --families familytest \
        --dry-run \
        --family-concat
    [ "$status" -eq 0 ]
    # All three inputs (a, b, c) should be merged into one batch.
    [[ "$output" == *"members (n=3)"* ]]
    # Output filename gets the -family suffix.
    [[ "$output" == *"familytest-concat-family.zmbc"* ]]
    # Summary shows one emitted output.
    [[ "$output" == *"emitted:        1 concat output"* ]]
}

@test "orchestrator (dry-run): zero ≥2 → exits 1 with diagnostic" {
    local repo_root
    repo_root="$(setup_orchestrator_fixture emptest)"
    # mutate fixtures so each is unique (no shared spec_key bucket)
export ZMBC_STUB_OUTPUT_${family}_a_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=23549/336'
export ZMBC_STUB_OUTPUT_${family}_b_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=9801/140'
export ZMBC_STUB_OUTPUT_${family}_c_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=17369/249'
export ZMBC_STUB_OUTPUT_emptest_a_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=23549/336'
export ZMBC_STUB_OUTPUT_emptest_b_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=9801/140'
export ZMBC_STUB_OUTPUT_emptest_c_mkv=$'codec_type=video\nindex=0\npix_fmt=bgr0\nwidth=320\nheight=200\nr_frame_rate=17369/249'
    unset ZMBC_STUB_OUTPUT_${family}_a_mkv
    unset ZMBC_STUB_OUTPUT_${family}_b_mkv
    unset ZMBC_STUB_OUTPUT_${family}_c_mkv
    export ZMBC_STUB_OUTPUT_emptest_a_mkv
    export ZMBC_STUB_OUTPUT_emptest_b_mkv
    export ZMBC_STUB_OUTPUT_emptest_c_mkv
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh" "$repo_root/"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/zmbc-concat.sh" "$repo_root/"
    run bash "$repo_root/zmbc-concat.sh" \
        --families emptest \
        --dry-run
    [ "$status" -eq 1 ]
    [[ "$output" == *"≥2-batches=0"* ]]
    [[ "$output" == *"NOTE: no ≥2 sub-batch was found"* ]]
}

@test "orchestrator: --help exits 0 with banner text" {
    local repo_root
    repo_root="$(setup_orchestrator_fixture helptest)"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh" "$repo_root/"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/zmbc-concat.sh" "$repo_root/"
    run bash "$repo_root/zmbc-concat.sh" --help
    [ "$status" -eq 0 ]
    [[ "$output" == *"zmbc-concat"* ]]
    [[ "$output" == *"--families"* ]]
    [[ "$output" == *"--mode"* ]]
}

# Pin Ubuntu-22.04 / Debian 12 / macOS `head -n -1` portability:
# BSD head(1) does NOT support negative counts. The previous
# `head -n -1` based help printer broke on macOS. The fix uses
# `sed '$d'`. Confirm banner is correctly extracted (the
# `set -euo pipefail` line is the boundary marker and is NOT in
# the banner).
@test "orchestrator: --help banner excludes the 'set -euo pipefail' line" {
    local repo_root
    repo_root="$(setup_orchestrator_fixture helptest)"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/_zmbc-concat-lib.sh" "$repo_root/"
    cp "${BATS_TEST_DIRNAME%/tests}/scripts/zmbc-concat.sh" "$repo_root/"
    run bash "$repo_root/zmbc-concat.sh" --help
    [[ ! "$output" == *"set -euo pipefail"* ]]
}
