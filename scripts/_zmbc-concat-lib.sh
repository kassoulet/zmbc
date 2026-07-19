#!/usr/bin/env bash
# scripts/_zmbc-concat-lib.sh — pure-bash library sourced from both
# `scripts/zmbc-concat.sh` (the orchestrator) and
# `tests/scripts/zmbc-concat_grouping.bats` (the regression suite).
# Keeping the three pure functions here lets the bats tests pin the
# orchestrator's actual behavior (no copy-paste drift in setup()).
#
# Public API:
#   spec_key      <pix_fmt> <w×h> <fr> <has_audio> <ac> <sr> <ch>
#                  → canonical "|" -joined key matching
#                  validate_concat_inputs equality tests
#   probe_spec    <ffprobe> <path>
#                  → "<pix_fmt> <w×h> <fr> <has_audio> <ac> <sr> <ch>"
#   output_name   <pf> <wh> <fr> <has_audio> <ac> <opus_bitrate>
#                  <n_batches> <family> <avi_mzbc>
#                  → "</path/to/avi-mzbc/<family>-concat[-<spec>][-opusN].zmbc"
#
# All three are intentionally side-effect-free. No `set -u` magic, no
# `local` outside of `output_name`'s scope, no read of global state.

# ── spec_key ────────────────────────────────────────────────────────
#
# Joins the seven equality-tested fields into the bash associative-
# array key. Order MUST match `zmbc-encoder::validate_concat_inputs`
# exactly:
#
#   pix_fmt | w×h | r_frame_rate (num/den) | has_audio |
#   audio_codec | audio_sample_rate | audio_channels
#
# Two clips with identical spec land in the same key; the helper's
# `--from-video a b …` invocation then passes the validator because
# field-by-field equality holds.
spec_key() {
    local pf="$1" wh="$2" fr="$3" has_aud="$4" ac="$5" sr="$6" ch="$7"
    printf '%s|%s|%s|%s|%s|%s|%s\n' \
        "$pf" "$wh" "$fr" "$has_aud" "$ac" "$sr" "$ch"
}

# ── probe_spec ──────────────────────────────────────────────────────
#
# Argument 1 = ffprobe binary path (so the bats stub can swap it).
# Argument 2 = input file path.
#
# Output: "pix_fmt w×h fr has_audio ac sr ch" on stdout, with 7
# space-separated fields. When the source has no audio stream,
# `has_audio=0` and the three trailing fields stay empty
# (`<space><space><space>`). The trailing whitespace is meaningful:
# `read -r pf wh fr has_audio ac sr ch <<<"$line"` (default IFS)
# parses the absent audio as 3 empty strings.
#
# The awk program resets video/audio field sets on each `codec_type`
# transition so a stream listing with multiple video streams (e.g.
# a slideshow subtitle stream DOSBox fixtures occasionally have) is
# handled — the final video stream's fields win, and audio fields
# reset cleanly to empty between audio streams.
probe_spec() {
    local ffprobe_bin="$1"
    local p="$2"
    "$ffprobe_bin" -v error -of default \
        -show_entries stream=codec_type,index,pix_fmt,width,height,r_frame_rate,codec_name,sample_rate,channels \
        "$p" 2>/dev/null \
      | awk -F= '
        BEGIN { state="_"; cur_codec="" }
        # `codec_name` appears alphabetically BEFORE `codec_type` within
        # the same stream block (ffprobe -of default sorts fields alpha).
        # We have to stash it in `cur_codec` and bind it to `ac` ONLY
        # when `codec_type=audio` arrives — otherwise the codec_type
        # transition reset wipes the just-extracted codec_name.
        /codec_name=/ { cur_codec=$2 }
        /^codec_type=/ {
          state=($2=="video"?"v":($2=="audio"?"a":"_"))
          if (state=="v") { pf=""; w=""; h=""; fr="" }
          if (state=="a") { ac=cur_codec; sr=""; ch="" }
        }
        state=="v" {
          if ($1=="pix_fmt") pf=$2
          else if ($1=="width") w=$2
          else if ($1=="height") h=$2
          else if ($1=="r_frame_rate") fr=$2
        }
        state=="a" {
          if ($1=="sample_rate") sr=$2
          else if ($1=="channels") ch=$2
        }
        END {
          has_audio=(ac ~/./ ? "1" : "0")
          if (pf=="" || w=="" || h=="" || fr=="") exit 1
          print pf, w"x"h, fr, has_audio, ac, sr, ch
        }
      '
}

# ── output_name ─────────────────────────────────────────────────────
#
# Composes `avi-zmbc/<family>-concat[-<spec>][-opusN].zmbc`.
#
# When a family produces exactly one ≥2 sub-batch: filename is
# `<family>-concat[-opusN].zmbc` (no disambiguating spec suffix).
# When N ≥ ≥2 sub-batches: filename is
# `<family>-concat-<spec>[-opusN].zmbc` where `<spec>` =
# `<pf>_<wh>_<fr>_<ac>` (audio codec folded into the suffix so that
# two sub-batches sharing video spec but differing audio codec —
# possible in future growth, not exercised by today's fixtures —
# would NOT collide on filename). Slashes inside `r_frame_rate`
# (e.g. `25091/358`) and any non-`[a-zA-Z0-9_-]` byte are
# squashed to `_` so the filename stays POSIX-clean.
#
# Args (kept positional to keep the bats assertions stable):
#   1 pf           pix_fmt
#   2 wh           width×height
#   3 fr           frame rate (rational num/den kept verbatim on
#                  the bash key, normalised to `_num_den` on the
#                  filename)
#   4 has_audio    0 or 1
#   5 ac           flac | opus | "" (empty when video-only)
#   6 opus_bitrate  kbps (default 160 if unset)
#   7 n_batches    count of ≥2 sub-batches in this family
#   8 family       the prefix family (astral, drift, no, stuff, …)
#   9 avi_mzbc     output directory (default `avi-zmbc`)
output_name() {
    local pf="$1" wh="$2" fr="$3" has_audio="$4" ac="$5"
    local opus_bitrate="${6:-160}"
    local n_batches="$7"
    local family="$8"
    local avi_mzbc="${9:-avi-zmbc}"

    local audio_suffix=""
    if [[ "$has_audio" == "1" && "$ac" == "opus" ]]; then
        audio_suffix="-opus${opus_bitrate}"
    fi

    if [[ "$n_batches" -eq 1 ]]; then
        printf '%s/%s-concat%s.zmbc\n' "$avi_mzbc" "$family" "$audio_suffix"
        return
    fi

    # Multi-sub-batch: append `<pf>_<wh>_<fr>_<ac>` so two ≥2 sub-batches
    # sharing video spec but differing audio codec still get distinct
    # filenames (real risk in hypothetical mixed-codec families).
    local ac_part=""
    if [[ "$has_audio" == "1" ]]; then
        ac_part="_${ac}"
    fi
    local spec
    spec=$(printf '%s_%s_%s%s' "$pf" "$wh" "$fr" "$ac_part" \
           | tr '/' '_' \
           | tr -c '[:alnum:]_.-' '_')
    printf '%s/%s-concat-%s%s.zmbc\n' "$avi_mzbc" "$family" "$spec" "$audio_suffix"
}
