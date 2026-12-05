#!/usr/bin/env bash
# DESTRUCTIVE: force-removes every worktree except the invoking tree and the
# primary worktree and trees on main or agent-main, and force-deletes every local branch except main,
# agent-main and the branches those two kept trees have checked out, with no
# merged/dirty check, confirmation or dry-run. Run only when that
# indiscriminate scope is intended.

set -euo pipefail

# Ensure we're in the invoking tree's root (the primary worktree or a linked one)
cd "$(git rev-parse --show-toplevel)"

# Capture both complete inventories before any destructive operation. A failed
# producer can emit partial output, so process substitution is not safe here.
if ! worktree_inventory=$(git worktree list --porcelain); then
    echo "cleanup-branches: failed to enumerate worktrees" >&2
    exit 1
fi
if ! branch_inventory=$(git for-each-ref --format '%(refname:short)' refs/heads/); then
    echo "cleanup-branches: failed to enumerate branches" >&2
    exit 1
fi
invoking_path=$(pwd -P)
primary_path=$(printf '%s\n' "$worktree_inventory" | awk '/^worktree / && !seen { print substr($0, 10); seen = 1 }')
if [[ -z "$primary_path" ]]; then
    echo "cleanup-branches: worktree inventory is empty" >&2
    exit 1
fi
primary_path=$(cd "$primary_path" 2>/dev/null && pwd -P || printf '%s' "$primary_path")

echo "Pruning unreachable worktrees..."
git worktree prune

# Prune keeps the record of a locked checkout even when its directory is gone.
# Re-list after prune: a missing checkout is a failure only while Git still
# registers it. No removal has started, so a failed listing stops here.
if ! remaining_worktrees=$(git worktree list --porcelain); then
    echo "cleanup-branches: failed to enumerate worktrees after prune" >&2
    exit 1
fi
newline=$'\n'

echo "Removing worktrees..."

failures=0
failed_items=()
# Branches checked out in the trees that are kept; git refuses to delete them.
kept_branches=()

# Parse the captured listing by line prefix, not by a field separator: a checkout
# path may contain a literal tab. A record is a `worktree` line, an optional
# `branch` line and a blank line. Command substitution stripped the final blank
# line, so the here-string adds one to flush the last record.
wt_paths=()
wt_branches=()
rec_path=""
rec_branch=""
while IFS= read -r line; do
    case "$line" in
        "worktree "*) rec_path=${line#worktree } ;;
        "branch "*)
            rec_branch=${line#branch }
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
done <<< "$worktree_inventory"$'\n\n'

for ((i = 0; i < ${#wt_paths[@]}; i++)); do
    wt_path=${wt_paths[i]}
    branch=${wt_branches[i]}
    # Skip the invoking tree and the primary worktree, and keep their branches
    resolved_path=$(cd "$wt_path" 2>/dev/null && pwd -P || printf '%s' "$wt_path")
    if [[ "$resolved_path" == "$invoking_path" || "$resolved_path" == "$primary_path" ]]; then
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
        if [[ "$newline$remaining_worktrees$newline" == *"${newline}worktree ${wt_path}${newline}"* ]]; then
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
