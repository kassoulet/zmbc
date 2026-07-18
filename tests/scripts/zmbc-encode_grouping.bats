#!/usr/bin/env bats
#
# tests/scripts/zmbc-encode_grouping.bats
#
# Pins the 7 grouping cases of `group_inputs_by_prefix` (the inline
# Python heredoc function in scripts/zmbc-encode.sh, sourced via
# tests/scripts/load.bash). The encoder consumes the bucket via
# repeated `--from-video` flags (§6.32) so a single batch becomes one
# .zmbc with one GOP per input. Any silent regression here — wrong
# bucket, broken numeric sort, lost singleton, etc. — would degrade
# every `--from-video stuff_*.mkv` run.
#
# The expected outputs below were captured from a clean run of the
# function in 2026-07; any change to them means the function's
# observable behaviour changed, NOT that the test is stale.
#
# Self-contained: every test uses synthetic basename-only paths
# (e.g. `fake_001.mkv`) so the file does not depend on avi-repack/
# existing or any particular filesystem layout. The function keys
# on the trailing `_NNN` so synthetic / real paths behave identically.

load 'load.bash'

# -----------------------------------------------------------------------------
# 1. Numeric sort with zero-padded numbers (sanity).
#
# Lex order is identical to numeric here (3-digit zero-padded
# numbers all compare char-by-char the same as integers). This
# test is the baseline; it would NOT catch a regression to
# string-sort, but it confirms the function doesn't break for
# the most common filename shape.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: zero-padded numeric sort" {
    run group_inputs_by_prefix \
        fake_009.mkv fake_010.mkv fake_002.mkv fake_001.mkv fake_999.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = "fake_001.mkv fake_002.mkv fake_009.mkv fake_010.mkv fake_999.mkv" ]
}

# -----------------------------------------------------------------------------
# 2. MIXED-PAD-WIDTH (the lex-vs-numeric regression that the prior
# review round flagged as not covered by case 1).
#
# `fake_2` (1 digit) before `fake_10` (2 digits): lex puts
# `fake_10` first because at the basename's 6th char, `'1' < '2'`.
# Numeric sort puts `fake_2` first. Pinning the EXACT output as
# `fake_2 fake_10 fake_20 fake_100` lets any future regression
# to a string-sort fail loudly here.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: mixed-pad-width (numeric, not lex)" {
    run group_inputs_by_prefix \
        fake_2.mkv fake_10.mkv fake_100.mkv fake_20.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = "fake_2.mkv fake_10.mkv fake_20.mkv fake_100.mkv" ]
}

# -----------------------------------------------------------------------------
# 3. Real-file bundle (`stuff_*.mkv` from avi-repack/).
#
# Three paths sharing the `stuff_` prefix and `bgr0/mkv` shape
# form one group; output is one line, space-separated, numeric-
# sorted.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: stuff_*.mkv bundle" {
    run group_inputs_by_prefix \
        stuff_001.mkv stuff_002.mkv stuff_003.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = "stuff_001.mkv stuff_002.mkv stuff_003.mkv" ]
}

# -----------------------------------------------------------------------------
# 4. Bundle WITH a gap (`astral_001, _004, _005, _006` — 002/003
# are intentionally missing).
#
# This pins a deliberate semantic choice: the §6.32 wire-up
# groups ALL files sharing a prefix, not only "adjacent" runs.
# If a future refactor tightens the rule to only contiguous
# numbers, this test catches it — astral_001 would split off
# into its own singleton and the group would split into two
# lines.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: astral_*.mkv bundle with gap (not adjacent-only)" {
    run group_inputs_by_prefix \
        astral_001.mkv astral_004.mkv astral_005.mkv astral_006.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = "astral_001.mkv astral_004.mkv astral_005.mkv astral_006.mkv" ]
}

# -----------------------------------------------------------------------------
# 5. Mixed prefixes + a singleton non-matching filename in one call.
#
# Asserts four bucket invariants at once:
#   - the `astral_` paths form one numeric-sorted group,
#   - the `drift_` paths form one numeric-sorted group,
#   - the `stuff_` paths form one numeric-sorted group,
#   - `random.mkv` (which does NOT match `prefix_NNN.ext`) becomes
#     its own singleton record.
# Output: 4 lines. Order is by Python's dict sort on the bucket
# key tuples. Prefix buckets key as `("prefix", prefix, ext)` and
# sort before singletons which key as `("singleton", path)` —
# `"prefix" < "singleton"` lexically. Within the prefix buckets,
# the second element of the key (`prefix`) sorts lex:
# `"astral" < "drift" < "stuff"`. The singleton comes last.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: mixed prefixes + singleton random.mkv" {
    run group_inputs_by_prefix \
        astral_004.mkv drift_001.mkv stuff_001.mkv stuff_002.mkv stuff_003.mkv random.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 4 ]
    [ "${lines[0]}" = "astral_004.mkv" ]
    [ "${lines[1]}" = "drift_001.mkv" ]
    [ "${lines[2]}" = "stuff_001.mkv stuff_002.mkv stuff_003.mkv" ]
    [ "${lines[3]}" = "random.mkv" ]
}

# -----------------------------------------------------------------------------
# 6. Singleton non-matching: a file whose name does NOT match the
# `prefix_NNN.ext` regex is its own one-line group.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: singleton non-matching filename" {
    run group_inputs_by_prefix random.mkv
    [ "$status" -eq 0 ]
    [ "${#lines[@]}" -eq 1 ]
    [ "${lines[0]}" = "random.mkv" ]
}

# -----------------------------------------------------------------------------
# 7. Empty input. Function emits nothing; Python exits 0.
# -----------------------------------------------------------------------------
@test "group_inputs_by_prefix: empty input emits no output" {
    run group_inputs_by_prefix
    [ "$status" -eq 0 ]
    [ -z "$output" ]
}
