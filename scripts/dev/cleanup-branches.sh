#!/usr/bin/env bash
# Default (dry run): lists every linked worktree and local branch that would
# be removed (every linked worktree and local branch except the primary and
# invoking checkouts, main, agent-main and their checked-out branches),
# marking DIRTY worktrees, worktrees with IGNORED files, UNMERGED
# worktrees/branches, and orbit/* branches, and changes nothing.
#
# With --confirm (DESTRUCTIVE): saves each dirty worktree's uncommitted
# changes (staged and working-tree) as patch files in a reported directory
# (not deleted) and its ignored files, which may be user data, as a
# .ignored.tar beside them, then force-removes the selected worktrees and
# force-deletes the selected local branches. A directory with a valid
# CACHEDIR.TAG (Cargo's target/) is build output: it is named and not saved.
# A worktree whose ignored files cannot be saved is kept and reported. Before a worktree or branch whose tip is not
# merged into main or agent-main is removed, its tip is pinned under
# refs/cleanup-backups/<run>/ in the repository and reported with its SHA; when
# the ref cannot be created the worktree or branch is kept. Each saved patch
# reports the base commit it applies to. The patch directory is created under TMPDIR,
# /tmp or /var/tmp, whichever is the first whose canonical path lies outside
# every selected worktree; when none does, the dirty worktree is kept and the
# failure is reported. A dirty worktree whose changes cannot all be captured as a
# patch, such as an untracked symlink to a directory, is kept and reported.
# A selected worktree is rechecked against Git's current registration before
# it is removed; one that is no longer registered, now holds main or agent-main,
# or holds a different branch is kept and reported as changed since discovery.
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
              marking DIRTY, IGNORED, UNMERGED, and ORBIT items; change nothing.
  --confirm   Save each dirty worktree's uncommitted changes (staged and
              working-tree) as patch files in a reported directory, and the
              files Git ignores as a .ignored.tar beside them, pin the
              tip of every unmerged worktree and branch under
              refs/cleanup-backups/<run>/ (restore with
              `git branch <name> <ref>`), then force-remove selected
              worktrees and force-delete selected local branches
              (DESTRUCTIVE). A directory with a valid CACHEDIR.TAG, such as
              Cargo's target/, is build output: it is named, not saved. A
              worktree is kept when its other ignored files cannot be saved
              or hold more than CLEANUP_BRANCHES_IGNORED_MAX_BYTES (default
              268435456).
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
scratch_dir=""
cleanup_exit() {
    rm -rf "$inventory_dir"
    if [[ -n "$scratch_dir" ]]; then
        rm -rf "$scratch_dir"
    fi
}
trap cleanup_exit EXIT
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

# Runs a reading Git command ($2 and on) in worktree $1 and changes nothing
# there. `--no-optional-locks` stops status from refreshing and writing back the
# worktree's index when its stat cache is stale; the dry run changes nothing.
# Git still freshens the mtime of a split index's `sharedindex.*` file on every
# read, whatever the options, so the mtimes are recorded first and put back
# afterwards.
read_worktree() {
    local wt_path=$1
    shift
    local git_dir=""
    local shared ref
    local -a shared_files=()
    local -a shared_refs=()
    local i rc=0

    if git_dir=$(git -C "$wt_path" rev-parse --absolute-git-dir </dev/null 2>/dev/null); then
        for shared in "$git_dir"/sharedindex.*; do
            [[ -f "$shared" ]] || continue
            ref="$inventory_dir/sharedindex-mtime.${#shared_files[@]}"
            if touch -r "$shared" "$ref" 2>/dev/null; then
                shared_files+=("$shared")
                shared_refs+=("$ref")
            fi
        done
    fi

    git --no-optional-locks -C "$wt_path" "$@" </dev/null || rc=$?

    for i in ${shared_files[@]+"${!shared_files[@]}"}; do
        touch -m -r "${shared_refs[i]}" "${shared_files[i]}" 2>/dev/null || true
        rm -f "${shared_refs[i]}"
    done
    return "$rc"
}

# Porcelain status of a worktree, used as its dirty marker. Untracked files are
# always listed: `--untracked-files=all` overrides a user's
# status.showUntrackedFiles=no, which would otherwise hide them from the gates.
worktree_status() {
    read_worktree "$1" status --porcelain --untracked-files=all
}

# Sets ignored_paths to the ignored files of worktree $1 under the pathspecs $2
# and on. Held in memory, not in a file: TMPDIR may lie inside a worktree
# removed earlier in this run. NUL becomes \001 so bash keeps it, and pipefail
# fails the capture when the listing fails.
list_ignored() {
    local wt_path=$1
    shift
    local listing path
    ignored_paths=()
    listing=$(read_worktree "$wt_path" ls-files --others --ignored --exclude-standard -z -- "$@" |
        tr '\0' '\001') || return 1
    while IFS= read -r -d $'\001' path; do
        ignored_paths+=("$path")
    done <<<"$listing"
}

# The first bytes of a CACHEDIR.TAG that marks its directory as rebuildable
# output (https://bford.info/cachedir/). Cargo writes one into target/.
cachedir_signature="Signature: 8a477f597d28d172789f06886806bc55"

# Sets ignored_paths to the ignored files of worktree $1 that may be user data,
# and build_dirs to the directories left out because they hold a valid, ignored
# CACHEDIR.TAG (a regular file that starts with the signature). A target/
# without one is user data, and a tag in the worktree's root does not count.
list_saveable_ignored() {
    local wt_path=$1
    local tag sig
    local -a excludes=()
    build_dirs=()
    list_ignored "$wt_path" ':(glob)**/CACHEDIR.TAG' || return 1
    for tag in ${ignored_paths[@]+"${ignored_paths[@]}"}; do
        [[ "$tag" == */CACHEDIR.TAG && -f "$wt_path/$tag" && ! -L "$wt_path/$tag" ]] || continue
        sig=$(head -c "${#cachedir_signature}" "$wt_path/$tag" 2>/dev/null | tr -d '\0') || continue
        [[ "$sig" == "$cachedir_signature" ]] || continue
        build_dirs+=("${tag%/CACHEDIR.TAG}")
        excludes+=(":(exclude,literal)${tag%/CACHEDIR.TAG}")
    done
    list_ignored "$wt_path" . ${excludes[@]+"${excludes[@]}"}
}

# Archives ignored_paths of worktree $1 into $2 (restore with `tar -xf` in a
# checkout). Writes at most one byte over the size limit, and fails when the
# archive is larger or a file cannot be read.
save_worktree_ignored() {
    local wt_path=$1
    local archive=$2
    local max=${CLEANUP_BRANCHES_IGNORED_MAX_BYTES:-268435456}
    local size
    local -a rcs
    if [[ ! "$max" =~ ^[1-9][0-9]{0,17}$ ]]; then
        echo "cleanup-branches: CLEANUP_BRANCHES_IGNORED_MAX_BYTES must be a number of bytes: $max" >&2
        return 1
    fi
    printf '%s\0' "${ignored_paths[@]}" |
        tar -cf - -C "$wt_path" --null -T - |
        head -c "$((max + 1))" >"$archive"
    rcs=("${PIPESTATUS[@]}")
    size=$(wc -c <"$archive") || return 1
    if [[ "$size" -gt "$max" ]]; then
        echo "cleanup-branches: ignored files hold over $max bytes; move them, or raise CLEANUP_BRANCHES_IGNORED_MAX_BYTES" >&2
        return 1
    fi
    [[ "${rcs[*]}" == "0 0 0" ]]
}

save_worktree_patch() {
    local wt_path=$1
    local patch_file=$2
    local staged_patch_file=$3

    local unmerged_list="$scratch_dir/unmerged"
    if ! git -C "$wt_path" ls-files --unmerged -z </dev/null >"$unmerged_list"; then
        return 1
    fi
    if [[ -s "$unmerged_list" ]]; then
        echo "cleanup-branches: cannot capture unmerged index entries as patch: $wt_path" >&2
        return 1
    fi

    local base=""
    if git -C "$wt_path" rev-parse --verify -q HEAD </dev/null >/dev/null 2>&1; then
        base="HEAD"
    else
        base=$(git -C "$wt_path" hash-object -t tree /dev/null </dev/null) || return 1
    fi

    # Saved patches must apply with `git apply`: pin prefixes, and disable
    # colour codes, textconv and external diff drivers from the user's config.
    local -a diff_cfg=(-c diff.noprefix=false -c diff.mnemonicPrefix=false -c diff.relative=false)

    if ! git -C "$wt_path" "${diff_cfg[@]}" diff --cached --no-ext-diff --no-textconv --no-color --binary "$base" </dev/null >"$staged_patch_file"; then
        return 1
    fi

    if ! git -C "$wt_path" "${diff_cfg[@]}" diff --no-ext-diff --no-textconv --no-color --binary </dev/null >"$patch_file"; then
        return 1
    fi

    local untracked_list="$scratch_dir/untracked"
    if ! git -C "$wt_path" ls-files --others --exclude-standard -z </dev/null >"$untracked_list"; then
        return 1
    fi

    local rel_path=""
    local one_patch="$scratch_dir/untracked-one.patch"
    while IFS= read -r -d '' rel_path; do
        [[ -n "$rel_path" ]] || continue
        # `[[ -d ]]` follows links, so a symlink to a directory is refused too.
        # `git diff --no-index` cannot read one: it writes nothing and fails.
        if [[ -d "$wt_path/$rel_path" ]]; then
            echo "cleanup-branches: cannot capture untracked directory (or symlink to one) as patch: $wt_path/$rel_path" >&2
            return 1
        fi
        local diff_rc=0
        (cd "$wt_path" && git "${diff_cfg[@]}" diff --no-index --no-ext-diff --no-textconv --no-color --binary -- /dev/null "$rel_path" </dev/null) >"$one_patch" || diff_rc=$?
        # Exit 1 means the file differs from /dev/null, which is the normal
        # result for a new file. A path whose diff writes nothing is not saved,
        # whatever the exit code.
        if [[ "$diff_rc" -gt 1 || ! -s "$one_patch" ]]; then
            echo "cleanup-branches: cannot capture untracked path as patch: $wt_path/$rel_path" >&2
            return 1
        fi
        cat "$one_patch" >>"$patch_file"
    done <"$untracked_list"

    [[ -s "$staged_patch_file" || -s "$patch_file" ]]
}

# Pin $2 (a commit) under the recovery namespace as $1 so the tip outlives the
# removal of every ref and checkout that reached it. An existing ref that
# already holds the same commit is reused. Fails unless the ref ends up on $2.
pin_tip() {
    local ref=$1
    local sha=$2
    local held
    if held=$(git rev-parse --verify -q "$ref^{commit}" </dev/null 2>/dev/null) && [[ "$held" == "$sha" ]]; then
        return 0
    fi
    git update-ref "$ref" "$sha" </dev/null || return 1
    held=$(git rev-parse --verify -q "$ref^{commit}" </dev/null 2>/dev/null) || return 1
    [[ "$held" == "$sha" ]]
}

# Pin the unmerged tip $2 under $1 (a path below the run's namespace) and report
# how to restore it. Merged tips stay reachable from main or agent-main and
# need no pin. Returns 1, after reporting, when the pin cannot be made.
preserve_unmerged_tip() {
    local name=$1
    local sha=$2
    local what=$3
    local ref="$recovery_ns/$name"
    if is_merged_commit "$sha"; then
        return 0
    fi
    if ! pin_tip "$ref" "$sha"; then
        echo "cleanup-branches: failed to pin unmerged tip $sha as $ref; keeping $what" >&2
        return 1
    fi
    if [[ -z "${pinned_refs[*]-}" || " ${pinned_refs[*]} " != *" $ref "* ]]; then
        pinned_refs+=("$ref")
        echo "Preserved unmerged tip: $ref $sha ($what)"
    fi
    return 0
}

# True when the canonical path $1 is the canonical path $2 or lies below it.
path_within() {
    local path=$1
    local base=$2
    [[ "$path" == "$base" || "$path" == "${base%/}/"* ]]
}

# True when the canonical directory $1 lies within any selected worktree that
# still exists. Removing such a worktree would delete everything inside $1,
# whether $1 was reached through a symlink or not.
within_selected_worktree() {
    local dir=$1
    local idx wt_real
    for idx in ${selected_wt_indices[@]+"${selected_wt_indices[@]}"}; do
        [[ -e "${wt_paths[idx]}" ]] || continue
        if wt_real=$(cd "${wt_paths[idx]}" 2>/dev/null && pwd -P && printf '\001'); then
            wt_real=${wt_real%$'\001'}
            wt_real=${wt_real%$'\n'}
        else
            # Cannot canonicalize: fall back to the registered path so an
            # uncertain location is never trusted.
            wt_real=${wt_paths[idx]}
        fi
        if path_within "$dir" "$wt_real" || path_within "$dir" "${wt_paths[idx]}"; then
            return 0
        fi
    done
    return 1
}

# Create the backup directory in the first candidate location that survives the
# removal of every selected worktree and print its path. Fails when none does.
make_surviving_patch_dir() {
    local candidate base real dir
    local -a candidates=("${TMPDIR:-/tmp}" /tmp /var/tmp)
    for candidate in "${candidates[@]}"; do
        base=${candidate%/}
        [[ -n "$base" ]] || base=/
        real=$(cd "$base" 2>/dev/null && pwd -P && printf '\001') || continue
        real=${real%$'\001'}
        real=${real%$'\n'}
        if within_selected_worktree "$real"; then
            echo "cleanup-branches: backup location is inside a selected worktree; skipping: $candidate" >&2
            continue
        fi
        dir=$(mktemp -d "${base%/}/cleanup-branches-patches.XXXXXX" 2>/dev/null) || continue
        # Re-check the created directory: it must still resolve outside.
        real=$(cd "$dir" 2>/dev/null && pwd -P && printf '\001') || { rmdir "$dir" 2>/dev/null || true; continue; }
        real=${real%$'\001'}
        real=${real%$'\n'}
        if within_selected_worktree "$real"; then
            rmdir "$dir" 2>/dev/null || true
            continue
        fi
        printf '%s\n' "$dir"
        return 0
    done
    return 1
}

# Re-read Git's registration of the selected checkout $1 and compare it with
# what discovery selected (branch $2, empty when detached). A checkout that is
# no longer registered at that path, now holds main or agent-main, or holds a
# different branch is no longer the selection: it is kept (STD-03 R29). Prints
# the reason and returns 1 when the selection changed or cannot be re-read.
selection_unchanged() {
    local wt_path=$1
    local want_branch=$2
    local listing field cur_path="" cur_branch="" found=0 cur_found_branch=""
    # Held in memory, not in a file: the scratch directory may lie inside a
    # worktree removed earlier in this run. NUL becomes \001 so bash keeps it,
    # and pipefail fails the capture when the listing fails.
    if ! listing=$(git worktree list --porcelain -z </dev/null | tr '\0' '\001'); then
        echo "cannot re-read worktree registrations"
        return 1
    fi
    while IFS= read -r -d $'\001' field; do
        case "$field" in
            "worktree "*)
                cur_path=${field#worktree }
                cur_branch=""
                ;;
            "branch "*)
                cur_branch=${field#branch }
                cur_branch=${cur_branch#refs/heads/}
                ;;
            "")
                if [[ -n "$cur_path" && "$cur_path" == "$wt_path" ]]; then
                    found=1
                    cur_found_branch=$cur_branch
                fi
                cur_path=""
                cur_branch=""
                ;;
        esac
    done <<<"$listing"
    if [[ -n "$cur_path" && "$cur_path" == "$wt_path" ]]; then
        found=1
        cur_found_branch=$cur_branch
    fi
    if [[ "$found" -eq 0 ]]; then
        echo "its registration is gone"
        return 1
    fi
    if [[ "$cur_found_branch" == "main" || "$cur_found_branch" == "agent-main" ]]; then
        echo "it now holds protected branch $cur_found_branch"
        return 1
    fi
    if [[ "$cur_found_branch" != "$want_branch" ]]; then
        echo "its branch changed from ${want_branch:-detached} to ${cur_found_branch:-detached}"
        return 1
    fi
    return 0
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
                status_out=$(worktree_status "$wt_path" 2>/dev/null) || status_rc=$?
                if [[ "$status_rc" -ne 0 ]]; then
                    marks+=("UNREADABLE")
                elif [[ -n "$status_out" ]]; then
                    marks+=("DIRTY")
                fi
                if [[ "$status_rc" -eq 0 ]]; then
                    if ! list_saveable_ignored "$wt_path" 2>/dev/null; then
                        marks+=("UNREADABLE")
                    elif [[ "${#ignored_paths[@]}" -gt 0 ]]; then
                        marks+=("IGNORED")
                    fi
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
recovery_ns="refs/cleanup-backups/$(date -u +%Y%m%dT%H%M%SZ)-$$"
pinned_refs=()
detached_idx=0
patch_dir=""
patch_idx=0
saved_files=0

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

    # The selection was made before `git worktree prune`. Recheck the target
    # itself: a checkout that became protected or was re-registered is kept.
    if ! changed=$(selection_unchanged "$wt_path" "$branch"); then
        echo "cleanup-branches: selected worktree changed since discovery ($changed); keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
    fi

    status_rc=0
    status_out=$(worktree_status "$wt_path" 2>/dev/null) || status_rc=$?
    if [[ "$status_rc" -ne 0 ]]; then
        echo "cleanup-branches: failed to read worktree status; keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
    fi

    if ! list_saveable_ignored "$wt_path"; then
        echo "cleanup-branches: failed to list ignored files; keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
    fi
    for build_dir in ${build_dirs[@]+"${build_dirs[@]}"}; do
        echo "Not saving build output: $wt_path/$build_dir"
    done

    # Pin the checkout's tip before anything is removed. A dirty patch applies
    # against this commit, so it is pinned even when the checkout is clean.
    wt_base=""
    if wt_base=$(git -C "$wt_path" rev-parse --verify -q "HEAD^{commit}" </dev/null 2>/dev/null); then
        if [[ -n "$branch" ]]; then
            pin_name="heads/$branch"
            pin_what="branch: $branch, worktree: $wt_path"
        else
            detached_idx=$((detached_idx + 1))
            pin_name="detached/$(printf '%03d' "$detached_idx")"
            pin_what="detached HEAD, worktree: $wt_path"
        fi
        if ! preserve_unmerged_tip "$pin_name" "$wt_base" "$pin_what"; then
            failed_items+=("worktree: $wt_path")
            failures=$((failures + 1))
            continue
        fi
    elif git -C "$wt_path" symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
        wt_base="" # unborn branch: no commit to lose
    else
        echo "cleanup-branches: failed to read worktree HEAD; keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
    fi

    if [[ -n "$status_out" || "${#ignored_paths[@]}" -gt 0 ]]; then
        if [[ -z "$patch_dir" ]]; then
            if ! patch_dir=$(make_surviving_patch_dir); then
                patch_dir=""
                echo "cleanup-branches: no backup location outside the selected worktrees; keeping worktree: $wt_path" >&2
                failed_items+=("worktree: $wt_path")
                failures=$((failures + 1))
                continue
            fi
            scratch_dir="$patch_dir/.scratch"
            if ! mkdir "$scratch_dir"; then
                scratch_dir=""
                rmdir "$patch_dir" 2>/dev/null || true
                patch_dir=""
                echo "cleanup-branches: failed to create patch directory; keeping worktree: $wt_path" >&2
                failed_items+=("worktree: $wt_path")
                failures=$((failures + 1))
                continue
            fi
        fi
        patch_idx=$((patch_idx + 1))
        label=${branch:-detached}
        safe_label=${label//[^A-Za-z0-9._-]/_}
        patch_prefix="$patch_dir/$(printf '%03d' "$patch_idx")-${safe_label}"
        patch_file="${patch_prefix}.patch"
        staged_patch_file="${patch_prefix}.staged.patch"
        ignored_archive="${patch_prefix}.ignored.tar"
        if [[ -n "$status_out" ]]; then
            if ! save_worktree_patch "$wt_path" "$patch_file" "$staged_patch_file"; then
                rm -f "$patch_file" "$staged_patch_file"
                echo "cleanup-branches: failed to save uncommitted changes; keeping dirty worktree: $wt_path" >&2
                failed_items+=("worktree: $wt_path")
                failures=$((failures + 1))
                continue
            fi
            if [[ -s "$staged_patch_file" ]]; then
                saved_files=$((saved_files + 1))
                echo "Saved dirty worktree staged patch: $staged_patch_file (worktree: $wt_path, branch: $label, base: ${wt_base:-none})"
            else
                rm -f "$staged_patch_file"
            fi
            if [[ -s "$patch_file" ]]; then
                saved_files=$((saved_files + 1))
                echo "Saved dirty worktree patch: $patch_file (worktree: $wt_path, branch: $label, base: ${wt_base:-none})"
            else
                rm -f "$patch_file"
            fi
        fi
        if [[ "${#ignored_paths[@]}" -gt 0 ]]; then
            if ! save_worktree_ignored "$wt_path" "$ignored_archive"; then
                rm -f "$ignored_archive"
                echo "cleanup-branches: failed to save ignored files; keeping worktree: $wt_path" >&2
                failed_items+=("worktree: $wt_path")
                failures=$((failures + 1))
                continue
            fi
            saved_files=$((saved_files + 1))
            echo "Saved ignored files: $ignored_archive (worktree: $wt_path, branch: $label; restore with tar -xf in a checkout)"
        fi
    fi

    # Pinning and saving patches take time: recheck the target right before
    # the removal that cannot be undone.
    if ! changed=$(selection_unchanged "$wt_path" "$branch"); then
        echo "cleanup-branches: selected worktree changed since discovery ($changed); keeping: $wt_path" >&2
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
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
    if ! branch_tip=$(git rev-parse --verify -q "refs/heads/$branch^{commit}" </dev/null 2>/dev/null); then
        echo "cleanup-branches: failed to read branch tip; keeping: $branch" >&2
        failed_items+=("branch: $branch")
        failures=$((failures + 1))
        continue
    fi
    if ! preserve_unmerged_tip "heads/$branch" "$branch_tip" "branch: $branch"; then
        failed_items+=("branch: $branch")
        failures=$((failures + 1))
        continue
    fi
    echo "Deleting branch: $branch"
    if ! git branch -D "$branch" </dev/null; then
        echo "cleanup-branches: failed to delete branch: $branch" >&2
        failed_items+=("branch: $branch")
        failures=$((failures + 1))
    fi
done

if [[ -n "$scratch_dir" ]]; then
    rm -rf "$scratch_dir"
    scratch_dir=""
fi
if [[ "${#pinned_refs[@]}" -gt 0 ]]; then
    echo "Unmerged tips preserved under: $recovery_ns/ (restore with: git branch <name> <ref>)"
fi
if [[ "$saved_files" -gt 0 ]]; then
    echo "Worktree backups saved in: $patch_dir"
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
