#!/usr/bin/env bash
# Default (dry run): lists every linked worktree and local branch that would
# be removed (every linked worktree and local branch except the primary and
# invoking checkouts, main, agent-main and their checked-out branches),
# marking DIRTY worktrees, UNMERGED worktrees/branches, and orbit/* branches,
# and changes nothing.
#
# With --confirm (DESTRUCTIVE): saves each dirty worktree's uncommitted
# changes as a patch in a reported directory (not deleted), then force-removes
# the selected worktrees and force-deletes the selected local branches.
# Never prompts or reads stdin; --confirm is the only confirmation flag.
#
# WARNING: Do not run with --confirm on a host where an Orbit drain is in
# progress; it would remove live drain worktrees.

set -euo pipefail
export GIT_TERMINAL_PROMPT=0

usage() {
    cat <<'EOF'
Usage: cleanup-branches.sh [--confirm] [--help]

Lists every linked worktree and local branch except the primary and invoking
checkouts, main, agent-main and their checked-out branches.

  (no flags)  Dry run: print worktrees and branches that would be removed,
              marking DIRTY, UNMERGED, and ORBIT items; change nothing.
  --confirm   Save each dirty worktree's uncommitted changes as a patch in a
              reported directory, then force-remove selected worktrees and
              force-delete selected local branches (DESTRUCTIVE).
  -h, --help  Show this help and exit.

Do not run with --confirm on a host where an Orbit drain is in progress.
EOF
}

confirm=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --confirm)
            confirm=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "cleanup-branches: error: unknown argument '$1' (pass --confirm to proceed, or --help for usage)" >&2
            exit 2
            ;;
    esac
done

# Ensure we're in the invoking tree's root (the primary worktree or a linked one)
root=$(git rev-parse --show-toplevel && printf '\001')
root=${root%$'\001'}
cd "${root%$'\n'}"

# Capture both complete inventories before any destructive operation. A failed
# producer can emit partial output, so process substitution is not safe here.
inventory_dir=$(mktemp -d)
trap 'rm -rf "$inventory_dir"' EXIT
if ! git worktree list --porcelain -z </dev/null >"$inventory_dir/before"; then
    echo "cleanup-branches: failed to enumerate worktrees" >&2
    exit 1
fi
if ! branch_inventory=$(git for-each-ref --format '%(refname:lstrip=2)' refs/heads/ </dev/null); then
    echo "cleanup-branches: failed to enumerate branches" >&2
    exit 1
fi
invoking_path=$(pwd -P; printf '\001')
invoking_path=${invoking_path%$'\001'}
invoking_path=${invoking_path%$'\n'}
IFS= read -r -d '' primary_record <"$inventory_dir/before" || true
primary_path=${primary_record#worktree }
if [[ -z "$primary_path" ]]; then
    echo "cleanup-branches: worktree inventory is empty" >&2
    exit 1
fi

has_agent_main=0
has_main=0
if git show-ref --verify --quiet refs/heads/agent-main </dev/null; then
    has_agent_main=1
fi
if git show-ref --verify --quiet refs/heads/main </dev/null; then
    has_main=1
fi

is_merged_commit() {
    local rev=$1
    if [[ "$has_agent_main" -eq 1 ]] && git merge-base --is-ancestor "$rev" refs/heads/agent-main </dev/null 2>/dev/null; then
        return 0
    fi
    if [[ "$has_main" -eq 1 ]] && git merge-base --is-ancestor "$rev" refs/heads/main </dev/null 2>/dev/null; then
        return 0
    fi
    return 1
}

# Patches must not depend on user Git config (diff.external, textconv drivers,
# color.diff, diff.noprefix, diff.mnemonicPrefix). GIT_EXTERNAL_DIFF is covered
# by --no-ext-diff.
patch_diff_opts=(--no-ext-diff --no-textconv --no-color --src-prefix=a/ --dst-prefix=b/)

save_worktree_patch() {
    local wt_path=$1
    local patch_file=$2
    local base=""
    if git -C "$wt_path" rev-parse --verify -q HEAD </dev/null >/dev/null 2>&1; then
        base="HEAD"
    else
        base=$(git -C "$wt_path" hash-object -t tree /dev/null </dev/null) || return 1
    fi

    if ! git -C "$wt_path" diff "${patch_diff_opts[@]}" --binary "$base" </dev/null >"$patch_file"; then
        return 1
    fi

    local untracked_list="$inventory_dir/untracked"
    if ! git -C "$wt_path" ls-files --others --exclude-standard -z </dev/null >"$untracked_list"; then
        return 1
    fi

    local rel_path=""
    while IFS= read -r -d '' rel_path; do
        [[ -n "$rel_path" ]] || continue
        if [[ -d "$wt_path/$rel_path" && ! -L "$wt_path/$rel_path" ]]; then
            echo "cleanup-branches: cannot capture untracked directory as patch: $wt_path/$rel_path" >&2
            return 1
        fi
        local diff_rc=0
        (cd "$wt_path" && git diff "${patch_diff_opts[@]}" --no-index --binary -- /dev/null "$rel_path" </dev/null) >>"$patch_file" || diff_rc=$?
        if [[ "$diff_rc" -gt 1 ]]; then
            return 1
        fi
    done <"$untracked_list"

    if [[ ! -s "$patch_file" ]]; then
        if ! git -C "$wt_path" diff "${patch_diff_opts[@]}" --cached --binary "$base" </dev/null >"$patch_file"; then
            return 1
        fi
    fi

    [[ -s "$patch_file" ]]
}

# NUL-delimited porcelain keeps every byte of a path, including newlines.
# Read from a file so a producer failure cannot be hidden by a pipeline.
wt_paths=()
wt_branches=()
wt_locked=()
rec_path=""
rec_branch=""
rec_locked=0
while IFS= read -r -d '' field; do
    case "$field" in
        "worktree "*) rec_path=${field#worktree } ;;
        "branch "*)
            rec_branch=${field#branch }
            rec_branch=${rec_branch#refs/heads/}
            ;;
        "locked"|"locked "*) rec_locked=1 ;;
        "")
            if [[ -n "$rec_path" ]]; then
                wt_paths+=("$rec_path")
                wt_branches+=("$rec_branch")
                wt_locked+=("$rec_locked")
            fi
            rec_path=""
            rec_branch=""
            rec_locked=0
            ;;
    esac
done <"$inventory_dir/before"
if [[ -n "$rec_path" ]]; then
    wt_paths+=("$rec_path")
    wt_branches+=("$rec_branch")
    wt_locked+=("$rec_locked")
fi

# Branches checked out in the trees that are kept; git refuses to delete them.
kept_branches=()
selected_wt_indices=()

for ((i = 0; i < ${#wt_paths[@]}; i++)); do
    wt_path=${wt_paths[i]}
    branch=${wt_branches[i]}
    # Skip the invoking tree and the primary worktree, and keep their branches
    resolved_path=$wt_path
    if resolved_path=$(cd "$wt_path" 2>/dev/null && pwd -P && printf '\001'); then
        resolved_path=${resolved_path%$'\001'}
        resolved_path=${resolved_path%$'\n'}
    else
        resolved_path=$wt_path
    fi
    if [[ "$resolved_path" == "$invoking_path" || "$wt_path" == "$primary_path" ]]; then
        if [[ -n "$branch" ]]; then
            kept_branches+=("$branch")
        fi
        continue
    fi

    # Skip if branch is main or agent-main (detached worktrees have no branch)
    if [[ "$branch" == "main" || "$branch" == "agent-main" ]]; then
        continue
    fi

    selected_wt_indices+=("$i")
done

selected_branches=()
while IFS= read -r branch; do
    [[ -n "$branch" ]] || continue
    keep=0
    for kept in main agent-main ${kept_branches[@]+"${kept_branches[@]}"}; do
        if [[ "$branch" == "$kept" ]]; then
            keep=1
            break
        fi
    done
    if [[ "$keep" -eq 0 ]]; then
        selected_branches+=("$branch")
    fi
done <<< "$branch_inventory"

if [[ "$confirm" -eq 0 ]]; then
    echo "Dry run (no changes made; pass --confirm to proceed):"
    echo "Worktrees to remove:"
    if [[ "${#selected_wt_indices[@]}" -eq 0 ]]; then
        echo "  (none)"
    else
        for i in "${selected_wt_indices[@]}"; do
            wt_path=${wt_paths[i]}
            branch=${wt_branches[i]}
            locked=${wt_locked[i]}
            marks=()
            if [[ ! -e "$wt_path" ]]; then
                if [[ "$locked" -eq 1 ]]; then
                    marks+=("MISSING" "LOCKED")
                else
                    marks+=("MISSING" "PRUNABLE")
                fi
            else
                status_rc=0
                status_out=$(git -C "$wt_path" status --porcelain --untracked-files=normal </dev/null 2>/dev/null) || status_rc=$?
                if [[ "$status_rc" -ne 0 ]]; then
                    marks+=("UNREADABLE")
                elif [[ -n "$status_out" ]]; then
                    marks+=("DIRTY")
                fi

                if wt_head=$(git -C "$wt_path" rev-parse --verify -q HEAD </dev/null 2>/dev/null); then
                    if ! is_merged_commit "$wt_head"; then
                        marks+=("UNMERGED")
                    fi
                elif [[ "$status_rc" -eq 0 ]] && ! git -C "$wt_path" symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
                    marks+=("UNREADABLE")
                fi
            fi
            if [[ "$branch" == orbit/* ]]; then
                marks+=("ORBIT")
            fi
            if [[ "${#marks[@]}" -eq 0 ]]; then
                marks+=("clean")
            fi
            marks_str=""
            for mark in "${marks[@]}"; do
                if [[ -n "$marks_str" ]]; then
                    marks_str+=", $mark"
                else
                    marks_str=$mark
                fi
            done
            echo "  $wt_path  branch=${branch:-detached}  [$marks_str]"
        done
    fi

    echo "Branches to remove:"
    if [[ "${#selected_branches[@]}" -eq 0 ]]; then
        echo "  (none)"
    else
        for branch in "${selected_branches[@]}"; do
            marks=()
            if ! is_merged_commit "refs/heads/$branch"; then
                marks+=("UNMERGED")
            fi
            if [[ "$branch" == orbit/* ]]; then
                marks+=("ORBIT")
            fi
            if [[ "${#marks[@]}" -eq 0 ]]; then
                marks+=("merged")
            fi
            marks_str=""
            for mark in "${marks[@]}"; do
                if [[ -n "$marks_str" ]]; then
                    marks_str+=", $mark"
                else
                    marks_str=$mark
                fi
            done
            echo "  $branch  [$marks_str]"
        done
    fi
    exit 0
fi

echo "Pruning unreachable worktrees..."
git worktree prune </dev/null

# Prune keeps the record of a locked checkout even when its directory is gone.
# Re-list after prune: a missing checkout is a failure only while Git still
# registers it. No removal has started, so a failed listing stops here.
if ! git worktree list --porcelain -z </dev/null >"$inventory_dir/after"; then
    echo "cleanup-branches: failed to enumerate worktrees after prune" >&2
    exit 1
fi

remaining_paths=()
while IFS= read -r -d '' field; do
    case "$field" in
        "worktree "*) remaining_paths+=("${field#worktree }") ;;
    esac
done <"$inventory_dir/after"

echo "Removing worktrees..."

failures=0
failed_items=()
patch_dir=""
patch_idx=0
saved_patches=0

for i in ${selected_wt_indices[@]+"${selected_wt_indices[@]}"}; do
    wt_path=${wt_paths[i]}
    branch=${wt_branches[i]}

    # The inventory was captured before `git worktree prune`. A missing checkout
    # that prune removed is done. One that Git still registers (for example,
    # locked) is a failure and its registration is left alone. Branch deletion
    # still runs from the branch inventory below.
    if [[ ! -e "$wt_path" ]]; then
        still_registered=0
        for remaining in ${remaining_paths[@]+"${remaining_paths[@]}"}; do
            if [[ "$remaining" == "$wt_path" ]]; then
                still_registered=1
                break
            fi
        done
        if [[ "$still_registered" -eq 1 ]]; then
            echo "cleanup-branches: missing worktree still registered after prune (it may be locked): $wt_path" >&2
            failed_items+=("worktree: $wt_path")
            failures=$((failures + 1))
        fi
        continue
    fi

    status_rc=0
    status_out=$(git -C "$wt_path" status --porcelain --untracked-files=normal </dev/null 2>/dev/null) || status_rc=$?
    if [[ "$status_rc" -ne 0 ]]; then
        echo "cleanup-branches: failed to read worktree status; keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
    fi

    if [[ -n "$status_out" ]]; then
        if [[ -z "$patch_dir" ]]; then
            tmp_base=${TMPDIR:-/tmp}
            tmp_base=${tmp_base%/}
            if ! patch_dir=$(mktemp -d "$tmp_base/cleanup-branches-patches.XXXXXX"); then
                echo "cleanup-branches: failed to create patch directory; keeping dirty worktree: $wt_path" >&2
                failed_items+=("worktree: $wt_path")
                failures=$((failures + 1))
                continue
            fi
        fi
        patch_idx=$((patch_idx + 1))
        label=${branch:-detached}
        safe_label=${label//[^A-Za-z0-9._-]/_}
        patch_file="$patch_dir/$(printf '%03d' "$patch_idx")-${safe_label}.patch"
        if ! save_worktree_patch "$wt_path" "$patch_file"; then
            rm -f "$patch_file"
            echo "cleanup-branches: failed to save uncommitted changes; keeping dirty worktree: $wt_path" >&2
            failed_items+=("worktree: $wt_path")
            failures=$((failures + 1))
            continue
        fi
        saved_patches=$((saved_patches + 1))
        echo "Saved dirty worktree patch: $patch_file (worktree: $wt_path, branch: $label)"
    fi

    echo "Removing worktree: $wt_path (branch: ${branch:-detached})"
    if ! git worktree remove --force "$wt_path" </dev/null; then
        echo "cleanup-branches: failed to remove worktree: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
    fi
done

echo "Removing branches..."
for branch in ${selected_branches[@]+"${selected_branches[@]}"}; do
    echo "Deleting branch: $branch"
    if ! git branch -D "$branch" </dev/null; then
        echo "cleanup-branches: failed to delete branch: $branch" >&2
        failed_items+=("branch: $branch")
        failures=$((failures + 1))
    fi
done

if [[ "$saved_patches" -gt 0 ]]; then
    echo "Dirty worktree patches saved in: $patch_dir"
elif [[ -n "$patch_dir" ]]; then
    rmdir "$patch_dir" 2>/dev/null || true
fi

if [[ "$failures" -ne 0 ]]; then
    echo "cleanup-branches: $failures removal(s) failed:" >&2
    for item in "${failed_items[@]}"; do
        echo "  $item" >&2
    done
    exit 1
fi

echo "Cleanup complete."
