# tests/scripts/load.bash
#
# Helper for `tests/scripts/zmbc-encode_grouping.bats`.
#
# Extracts the inline `group_inputs_by_prefix` Python heredoc function
# from `scripts/zmbc-encode.sh` (currently at line ~307) and sources
# it into the BATS test environment once per BATS invocation. The
# function is defined inline in the script — a full `source
# scripts/zmbc-encode.sh` would also execute the script's main path
# (`set -euo pipefail`, encoder-binary lookup, argument parsing, …),
# which exits before the test helpers can call it. This file keeps
# the test surface isolated to the function it asserts on.
#
# Drift guard: if the function moves, is refactored out, or its
# Python PATTERN regex is deleted, this script fails loudly so the
# test can't silently green-light an empty helper.

# BATS sets BATS_TEST_DIRNAME to the directory of the .bats file.
# The repo layout is `tests/scripts/<this>.bash`
#                        └── ../../scripts/zmbc-encode.sh`.
ZMB_ENCODE_SCRIPT="${BATS_TEST_DIRNAME}/../../scripts/zmbc-encode.sh"

# Anchor regex for the function. `^group_inputs_by_prefix()` is the
# exact bash function declaration. We awk-extract from that line
# (inclusive) until the next standalone `}` at column 0 that closes
# the function body. The Python heredoc contains the `PATTERN =`
# line, which is the drift guard.
func_def=$(awk '
    /^group_inputs_by_prefix\(\) \{$/ { in_func = 1; print; next }
    in_func { print; if (/^\}$/) { exit } }
' "${ZMB_ENCODE_SCRIPT}")

# Drift guard. We apply TWO checks so refactors that defeat one still
# trip the other:
#
#   1. Textual: the extracted block MUST contain the Python PATTERN
#      regex line (catches a refactor that splits the function).
#   2. Functional: invoke `group_inputs_by_prefix` with a sentinel
#      and confirm it returns status 0 + non-empty stdout (catches a
#      refactor that produces a syntactically-valid but non-callable
#      function, e.g. Python indentation breakage from a partial
#      heredoc extraction).
if [[ -z "${func_def}" ]] || ! grep -q 'PATTERN = re.compile' <<<"${func_def}"; then
    echo "load.bash: failed to extract group_inputs_by_prefix from ${ZMB_ENCODE_SCRIPT}" >&2
    echo "  Expected a bash \`group_inputs_by_prefix() { ... }\` block containing a Python" >&2
    echo "  \`PATTERN = re.compile(...)\` line. The function may have been refactored" >&2
    echo "  out of scripts/zmbc-encode.sh — in that case, update this helper." >&2
    exit 1
fi

# Source into the BATS environment. Using `source /dev/stdin <<<"$func_def"`
# would pollute variable scope, so we go through a here-string.
source /dev/stdin <<<"${func_def}"

# Functional drift check (complement to the textual check above).
# If the extracted function is not callable (e.g. a partial extraction
# produced text that bash can source but Python will reject at runtime),
# this fails the BATS run before any @test fires.
if ! out=$(group_inputs_by_prefix load_bash_drift_sentinel.mkv 2>&1) || [[ -z "${out}" ]]; then
    echo "load.bash: extracted group_inputs_by_prefix() is not callable (got: ${out:-<empty>})" >&2
    exit 1
fi
unset out
