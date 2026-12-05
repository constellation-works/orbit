#!/usr/bin/env bash
# DESTRUCTIVE: force-removes every worktree except the invoking tree and the
# primary worktree and trees on main or agent-main, and force-deletes every local branch except main,
# agent-main and the branches those two kept trees have checked out, with no
# merged/dirty check, confirmation or dry-run. Run only when that
# indiscriminate scope is intended.

set -euo pipefail

# Ensure we're in the invoking tree's root (the primary worktree or a linked one)
root=$(git rev-parse --show-toplevel && printf '\001')
root=${root%$'\001'}
cd "${root%$'\n'}"

# Capture both complete inventories before any destructive operation. A failed
# producer can emit partial output, so process substitution is not safe here.
inventory_dir=$(mktemp -d)
trap 'rm -rf "$inventory_dir"' EXIT
if ! git worktree list --porcelain -z >"$inventory_dir/before"; then
    echo "cleanup-branches: failed to enumerate worktrees" >&2
    exit 1
fi
if ! branch_inventory=$(git for-each-ref --format '%(refname:short)' refs/heads/); then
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

echo "Pruning unreachable worktrees..."
git worktree prune

# Prune keeps the record of a locked checkout even when its directory is gone.
# Re-list after prune: a missing checkout is a failure only while Git still
# registers it. No removal has started, so a failed listing stops here.
if ! git worktree list --porcelain -z >"$inventory_dir/after"; then
    echo "cleanup-branches: failed to enumerate worktrees after prune" >&2
    exit 1
fi

echo "Removing worktrees..."

failures=0
failed_items=()
# Branches checked out in the trees that are kept; git refuses to delete them.
kept_branches=()

# NUL-delimited porcelain keeps every byte of a path, including newlines.
# Read from a file so a producer failure cannot be hidden by a pipeline.
wt_paths=()
wt_branches=()
rec_path=""
rec_branch=""
while IFS= read -r -d '' field; do
    case "$field" in
        "worktree "*) rec_path=${field#worktree } ;;
        "branch "*)
            rec_branch=${field#branch }
            rec_branch=${rec_branch#refs/heads/}
            ;;
        "")
            if [[ -n "$rec_path" ]]; then
                wt_paths+=("$rec_path")
                wt_branches+=("$rec_branch")
            fi
            rec_path=""
            rec_branch=""
            ;;
    esac
done <"$inventory_dir/before"

remaining_paths=()
while IFS= read -r -d '' field; do
    case "$field" in
        "worktree "*) remaining_paths+=("${field#worktree }") ;;
    esac
done <"$inventory_dir/after"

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

    echo "Removing worktree: $wt_path (branch: ${branch:-detached})"
    if ! git worktree remove --force "$wt_path"; then
        echo "cleanup-branches: failed to remove worktree: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
    fi
done

echo "Removing branches..."
while read -r branch; do
    [[ -n "$branch" ]] || continue
    keep=0
    for kept in main agent-main ${kept_branches[@]+"${kept_branches[@]}"}; do
        if [[ "$branch" == "$kept" ]]; then
            keep=1
            break
        fi
    done
    if [[ "$keep" -eq 0 ]]; then
        echo "Deleting branch: $branch"
        if ! git branch -D "$branch"; then
            echo "cleanup-branches: failed to delete branch: $branch" >&2
            failed_items+=("branch: $branch")
            failures=$((failures + 1))
        fi
    fi
done <<< "$branch_inventory"

if [[ "$failures" -ne 0 ]]; then
    echo "cleanup-branches: $failures removal(s) failed:" >&2
    for item in "${failed_items[@]}"; do
        echo "  $item" >&2
    done
    exit 1
fi

echo "Cleanup complete."
