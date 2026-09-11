#!/usr/bin/env bash
#
# scripts/large-fixture-guard.sh
#
# pre-push hook that rejects pushes adding files larger than THRESHOLD_MIB
# (50 MiB) to the repo. The threshold matches GitHub's own "use Git LFS"
# recommendation boundary so pushed content never trips GitHub's own
# warning (50–100 MiB) or hard reject (100+ MiB).
#
# Why 50 MiB:
#   GitHub file-size limits (per docs.github.com, July 2026):
#     - 25 MiB  : web UI hard limit (browse-and-commit refuses larger files)
#     - 50 MiB  : Git's own warning + GitHub's "use Git LFS" recommendation
#     - 100 MiB : server-side hard `git push` reject
#   Stopping at 50 MiB aligns with GitHub's guidance and keeps pushes silent
#   and clean. Files just under the limit succeed with no warning, files
#   just over the limit trip our hook first so a fix-up is local.
#
# Hook contract (git's pre-push protocol):
#   stdin  — one line per ref being pushed:
#              "<local_ref> <local_sha> <remote_ref> <remote_sha>"
#   stdout — none in success path; one summary line on stderr on failure.
#   exit   —  0 on pass, 1 on any oversize file. prek will abort the push
#             and surface our stderr to the user.
#
# Edge cases handled:
#   - Deletion push (local_sha is all-zero): skipped, no blobs to size-check.
#   - New branch (remote_sha is all-zero): diff against origin/develop if it
#     exists locally, otherwise enumerate the entire tree at local_sha (still
#     enforces the threshold for every file in the new history).
#   - Force-push history rewrite: a per-file diff picks up large ADDITIONS;
#     deletions are filtered so we don't probe deleted paths via git cat-file.
#
# Why not a pure-Rust hook: the script runs outside cargo's test harness, on
# developer machines (CI included), and just needs `git` + `awk` + `bash`,
# all of which are already required by the rest of `scripts/`. Keeping it
# here matches the project's bash-script style and adds zero dependencies.

set -u

readonly THRESHOLD_MIB=50
readonly THRESHOLD_BYTES=$((THRESHOLD_MIB * 1024 * 1024))

failed=0
checked_refs=0

# Read every ref being pushed (one per line, four whitespace-separated SHAs).
while IFS=' ' read -r local_ref local_sha remote_ref remote_sha; do
    [[ -z "$local_ref" ]] && continue      # defensive: skim blank trailing lines
    checked_refs=$((checked_refs + 1))

    # Skip deletion-only pushes.
    if [[ "$local_sha" =~ ^0+x?$ ]]; then continue; fi

    # First push of a new branch, or force-push into an empty remote ref slot.
    if [[ "$remote_sha" =~ ^0+x?$ ]]; then
        if git rev-parse --verify --quiet origin/develop >/dev/null 2>&1; then
            base_sha="origin/develop"
        else
            base_sha=""
        fi
    else
        base_sha="$remote_sha"
    fi

    if [[ -n "$base_sha" ]]; then
        # `--diff-filter=d` (lowercase) excludes DELETIONS, leaving additions
        # and modifications. We probe only these via `git cat-file`.
        files=$(git diff --name-only --diff-filter=d "$base_sha" "$local_sha" 2>/dev/null || true)
    else
        # No defined baseline: enumerate everything in the local history.
        files=$(git ls-tree -r --name-only "$local_sha" 2>/dev/null || true)
    fi

    while IFS= read -r f; do
        [[ -z "$f" ]] && continue
        # Explicit existence check before sizing. `git cat-file -s` on a missing
        # `local_sha:path` would error; we use `cat-file -e` first so submodule churn
        # or a stray `-diff-filter=d` returning a deleted path silently skips
        # instead of registering as size=0 (which would mask any future bugs in
        # the filter mechanism).
        if ! git cat-file -e "$local_sha:$f" 2>/dev/null; then continue; fi
        size=$(git cat-file -s "$local_sha:$f")
        if (( size > THRESHOLD_BYTES )); then
            mb=$(awk -v s="$size" 'BEGIN { printf "%.1f", s / 1048576 }')
            printf 'large-fixture-guard: ERROR: %s is %s MiB (limit %d MiB)\n' \
                "$f" "$mb" "$THRESHOLD_MIB" >&2
            printf 'large-fixture-guard:        remove it, add it to .gitignore,\n' >&2
            printf 'large-fixture-guard:        or migrate to Git LFS / S3 object storage.\n' >&2
            failed=1
        fi
    done <<< "$files"
done

if (( failed != 0 )); then
    printf 'large-fixture-guard: push aborted (%d ref(s) checked). Fix above and retry.\n' "$checked_refs" >&2
fi
exit "$failed"
