#!/usr/bin/env bash
# Default (dry run): lists every linked worktree and local branch that would
# be removed (every linked worktree and local branch except the primary and
# invoking checkouts, main, agent-main and their checked-out branches),
# marking DIRTY worktrees, worktrees with HIDDEN_EDITS (tracked files edited
# while marked skip-worktree or assume-unchanged, or absent while only
# assume-unchanged), worktrees with IGNORED files, worktrees kept for
# SUBMODULE work, LOCKED worktrees, UNREADABLE worktrees, MISSING worktrees
# (PRUNABLE or LOCKED), UNMERGED worktrees/branches, and orbit/* branches, and
# changes nothing. A selected worktree that exists with a valid .git link is
# also marked CONTAINS_DAMAGED when it contains a damaged registered worktree,
# CONTAINS_PRIMARY when it contains the primary worktree, CONTAINS_INVOKING when
# it contains the invoking checkout, CONTAINS_PROTECTED when it contains a
# checkout on main or agent-main, or CONTAINS_KEPT when it contains a selected
# worktree that --confirm keeps (such as one with hidden edits, unsaved
# submodule work, a lock, unreadable state, or another kept worktree inside
# it); --confirm keeps it. A selected worktree whose contained selected
# worktrees --confirm removes first gets no CONTAINS_* mark.
#
# With --confirm (DESTRUCTIVE): saves each dirty worktree's uncommitted
# changes (staged and working-tree) as patch files in a reported directory
# (not deleted) and its ignored files, which may be user data, as a
# .ignored.tar beside them, then force-removes the selected worktrees and
# force-deletes the selected local branches. A directory with a valid
# CACHEDIR.TAG (Cargo's target/) is build output: it is named and not saved. A
# worktree whose ignored files cannot be saved, or whose .ignored.tar would
# hold more than CLEANUP_BRANCHES_IGNORED_MAX_BYTES bytes (default 268435456),
# is kept and reported. Tracked edits hidden from git status/diff by
# skip-worktree or assume-unchanged (including content, symlink target,
# executable bit as far as core.symlinks and core.filemode allow, or an absent
# file marked only assume-unchanged) are not captured by patches: such a
# worktree is kept, named and counted as a failed removal; an absent
# skip-worktree file is a sparse checkout, not an edit, and is removed as
# before. Before a worktree or branch whose tip is not merged
# into main or agent-main is removed (including a missing worktree whose
# registration is about to be pruned), its tip is pinned under
# refs/cleanup-backups/<run>/ in the repository and reported with its SHA; when
# the ref cannot be created the worktree or branch is kept. Each saved patch
# reports the base commit it applies to. The patch directory is created under
# TMPDIR, /tmp or /var/tmp, whichever is the first whose canonical path lies
# outside every selected worktree; when none does, the dirty worktree is kept
# and the failure is reported, and a worktree with only ignored files is kept
# too. A dirty worktree whose changes cannot all be captured as a patch, such
# as an untracked symlink to a directory, is kept and reported. A
# selected worktree is rechecked against Git's current registration before it
# is removed; one that is no longer registered, now holds main or agent-main,
# holds a different branch, or whose HEAD moved from the pinned commit (whether
# detached or on a branch) is kept and reported as changed since discovery.
# Submodule content is never saved: a worktree is kept, and the submodule named,
# when a submodule, nested ones included, holds modified (including edits
# hidden by skip-worktree or assume-unchanged), untracked or ignored
# files (build output too) or commits its remote-tracking refs do not reach,
# when an unpopulated submodule directory holds files, or when any submodule
# gitdir under <worktree-git-dir>/modules/ (including after `git submodule
# deinit`, switching to a branch without the submodule, or after the worktree
# directory or its .git file was deleted, nested ones included) holds commits
# not reached by remote-tracking refs or cannot be read. A registered worktree
# whose directory still exists without a valid .git link to its own git
# directory is inspected from that git directory (never an enclosing
# repository) and kept along with its .git/worktrees/<name> directory, as is
# any selected worktree that contains it. A locked worktree is kept and
# reported without removing it or writing backups. Selected worktrees are
# processed with contained worktrees before any worktree that holds them, so a
# contained worktree is backed up and removed first when both may go; a
# selected worktree is kept and reported while any registered worktree inside
# it still exists (including a kept selected worktree, a damaged worktree, the
# primary worktree, the invoking checkout, or a checkout on main or
# agent-main).
# Never prompts or reads stdin; --confirm is the only confirmation flag.
#
# WARNING: Do not run with --confirm on a host where an Orbit drain is in
# progress; it would remove live drain worktrees.

set -euo pipefail
export GIT_TERMINAL_PROMPT=0

# Says $* on stderr, as this script.
warn() {
  echo "cleanup-branches: $*" >&2
}

usage() {
  cat <<'EOF'
Usage: cleanup-branches.sh [--confirm] [--help]

Lists every linked worktree and local branch except the primary and invoking
checkouts, main, agent-main and their checked-out branches.

  (no flags)  Dry run: print worktrees and branches that would be removed,
              marking DIRTY, HIDDEN_EDITS, IGNORED, SUBMODULE, LOCKED,
              UNREADABLE, MISSING, UNMERGED, and ORBIT items; change nothing.
              HIDDEN_EDITS marks a worktree holding tracked edits hidden by
              skip-worktree or assume-unchanged (or deletions of files marked
              only assume-unchanged; absent skip-worktree files are a sparse
              checkout and stay clean). LOCKED marks a locked worktree (present
              or missing), which --confirm keeps. A selected worktree that
              exists with a valid .git link is also marked CONTAINS_DAMAGED
              when it contains a damaged registered worktree, CONTAINS_PRIMARY
              when it contains the primary worktree, CONTAINS_INVOKING when it
              contains the invoking checkout, CONTAINS_PROTECTED when it
              contains a checkout on main or agent-main, or CONTAINS_KEPT when
              it contains a selected worktree that --confirm keeps (such as one
              with hidden edits, unsaved submodule work, a lock, unreadable
              state, or another kept worktree inside it); --confirm keeps it. A
              selected worktree whose contained selected worktrees --confirm
              removes first gets no CONTAINS_* mark.
  --confirm   Save each dirty worktree's uncommitted changes (staged and
              working-tree) as patch files in a reported directory, and the
              files Git ignores as a .ignored.tar beside them, pin the
              tip of every unmerged worktree (including missing worktrees
              before pruning) and branch under refs/cleanup-backups/<run>/
              (restore with `git branch <name> <ref>`), then force-remove
              selected worktrees and force-delete selected local branches
              (DESTRUCTIVE). A directory with a valid CACHEDIR.TAG, such as
              Cargo's target/, is build output: it is named, not saved. A
              worktree is kept when its other ignored files cannot be saved
              or their .ignored.tar would hold more than
              CLEANUP_BRANCHES_IGNORED_MAX_BYTES (default 268435456). A
              worktree holding tracked edits hidden by skip-worktree or
              assume-unchanged (or deletions of files marked only
              assume-unchanged) is kept, named and counted as a failed
              removal; a sparse checkout whose skip-worktree files are merely
              absent is removed as before. Before removal, each worktree is
              rechecked against Git's current registration and pinned HEAD
              commit (detached or on a branch); one whose registration,
              branch, or HEAD changed is kept and reported. Submodule content
              is never saved: a worktree (or a missing or damaged worktree's
              git directory) is kept (marked SUBMODULE, or UNREADABLE when
              unreadable) when a submodule or its worktree module gitdir
              (including nested ones and unpopulated, non-checked-out,
              damaged, or missing worktrees) holds modified (including edits
              hidden by skip-worktree or assume-unchanged), untracked or
              ignored files (build output too) or commits its remote-tracking
              refs do not reach, or its unpopulated directory holds files. A
              registered worktree whose directory exists without a valid .git
              link to its own git directory is marked UNREADABLE from its own
              git directory and kept along with that git directory, as is any
              selected worktree that contains it. A locked worktree is kept and
              reported without removing it or writing backups. Selected
              worktrees are processed with contained worktrees before any
              worktree that holds them, so a contained worktree is backed up
              and removed first when both may go; a selected worktree is kept
              and reported while any registered worktree inside it still exists
              (including a kept selected worktree, a damaged worktree, the
              primary worktree, the invoking checkout, or a checkout on main or
              agent-main).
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
    -h | --help)
      usage
      exit 0
      ;;
    *)
      warn "error: unknown argument '$1' (pass --confirm to proceed, or --help for usage)"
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
  warn "failed to enumerate worktrees"
  exit 1
fi
if ! branch_inventory=$(
  git for-each-ref --format '%(refname:lstrip=2)' refs/heads/ </dev/null
); then
  warn "failed to enumerate branches"
  exit 1
fi
invoking_path=$(
  pwd -P
  printf '\001'
)
invoking_path=${invoking_path%$'\001'}
invoking_path=${invoking_path%$'\n'}
IFS= read -r -d '' primary_record <"$inventory_dir/before" || true
primary_path=${primary_record#worktree }
if [[ -z "$primary_path" ]]; then
  warn "worktree inventory is empty"
  exit 1
fi
if ! common_dir=$(
  git rev-parse --path-format=absolute --git-common-dir </dev/null && printf '\001'
); then
  warn "failed to locate common git directory"
  exit 1
fi
common_dir=${common_dir%$'\001'}
common_dir=${common_dir%$'\n'}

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
  if [[ "$has_agent_main" -eq 1 ]] &&
    git merge-base --is-ancestor "$rev" refs/heads/agent-main </dev/null 2>/dev/null; then
    return 0
  fi
  if [[ "$has_main" -eq 1 ]] &&
    git merge-base --is-ancestor "$rev" refs/heads/main </dev/null 2>/dev/null; then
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
  local file_idx rc=0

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

  for file_idx in ${shared_files[@]+"${!shared_files[@]}"}; do
    touch -m -r "${shared_refs[file_idx]}" "${shared_files[file_idx]}" 2>/dev/null || true
    rm -f "${shared_refs[file_idx]}"
  done
  return "$rc"
}

# Porcelain status of a worktree, used as its dirty marker. Untracked files are
# always listed: `--untracked-files=all` overrides a user's
# status.showUntrackedFiles=no, which would otherwise hide them from the gates.
worktree_status() {
  read_worktree "$1" status --porcelain --untracked-files=all
}

# Reads boolean Git config $2 in repo $1, printing $3 when unset. Fails on
# invalid values or unreadable config.
read_git_bool() {
  local repo=$1
  local key=$2
  local default=$3
  local val rc=0
  val=$(git --no-optional-locks -C "$repo" config --bool --get "$key" </dev/null 2>/dev/null) ||
    rc=$?
  if [[ "$rc" -eq 0 ]]; then
    printf '%s\n' "$val"
    return 0
  elif [[ "$rc" -eq 1 ]]; then
    printf '%s\n' "$default"
    return 0
  fi
  return 1
}

# Sets hidden_edits to the tracked paths in checkout $1 whose skip-worktree or
# assume-unchanged index bit hides a working-tree modification or deletion from
# `git status` and `git diff`. Absent skip-worktree files are a sparse checkout
# (not an edit); absent files marked only assume-unchanged are hidden deletions.
# Fails closed when the index, config, or an inspected path cannot be read.
list_hidden_edits() {
  local repo=$1
  local listing entry meta tag rest mode oid stage path file
  local is_skip_worktree config_loaded=0 use_filemode="true" use_symlinks="true"
  local rel_dir cur seg raw_oid stored_oid target link_oid sub_prefix sub_head
  local last_hidden=""

  hidden_edits=()
  listing=$(
    read_worktree "$repo" -c advice.sparseIndexExpanded=false ls-files -v --stage -z |
      tr '\0' '\001'
  ) || return 1

  while IFS= read -r -d $'\001' entry; do
    meta=${entry%%$'\t'*}
    path=${entry#*$'\t'}
    tag=${meta%% *}
    case "$tag" in
      S | s)
        is_skip_worktree=1
        ;;
      [abcdefghijklmnopqrstuvwxyz])
        is_skip_worktree=0
        ;;
      *)
        continue
        ;;
    esac

    if [[ "$config_loaded" -eq 0 ]]; then
      use_filemode=$(read_git_bool "$repo" core.filemode true) || return 1
      use_symlinks=$(read_git_bool "$repo" core.symlinks true) || return 1
      config_loaded=1
    fi

    rest=${meta#* }
    mode=${rest%% *}
    rest=${rest#* }
    oid=${rest%% *}
    stage=${rest#* }

    if [[ "$stage" != "0" ]]; then
      if [[ "$path" != "$last_hidden" ]]; then
        hidden_edits+=("$path")
        last_hidden=$path
      fi
      continue
    fi

    file="$repo/$path"
    if [[ ! -e "$file" && ! -L "$file" ]]; then
      # Distinguish truly absent paths from EACCES on an ancestor directory.
      if [[ "$path" == */* ]]; then
        rel_dir=${path%/*}
        cur=$repo
        rest=$rel_dir
        while [[ -n "$rest" ]]; do
          if [[ "$rest" == */* ]]; then
            seg=${rest%%/*}
            rest=${rest#*/}
          else
            seg=$rest
            rest=""
          fi
          cur="$cur/$seg"
          if [[ -d "$cur" && ! -x "$cur" ]]; then
            return 1
          fi
          [[ -d "$cur" ]] || break
        done
      fi
      if [[ "$is_skip_worktree" -eq 1 ]]; then
        continue
      fi
      if [[ "$path" != "$last_hidden" ]]; then
        hidden_edits+=("$path")
        last_hidden=$path
      fi
      continue
    fi

    case "$mode" in
      100644 | 100755)
        if [[ -L "$file" || ! -f "$file" ]]; then
          if [[ "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
          continue
        fi
        if [[ ! -r "$file" ]]; then
          return 1
        fi
        if [[ "$use_filemode" == "true" ]]; then
          if [[ "$mode" == "100755" && ! -x "$file" ]]; then
            if [[ "$path" != "$last_hidden" ]]; then
              hidden_edits+=("$path")
              last_hidden=$path
            fi
            continue
          fi
          if [[ "$mode" == "100644" && -x "$file" ]]; then
            if [[ "$path" != "$last_hidden" ]]; then
              hidden_edits+=("$path")
              last_hidden=$path
            fi
            continue
          fi
        fi
        raw_oid=$(
          git --no-optional-locks -C "$repo" hash-object --no-filters --stdin <"$file" 2>/dev/null
        ) || return 1
        if [[ "$raw_oid" == "$oid" ]]; then
          continue
        fi
        stored_oid=$(
          git --no-optional-locks -C "$repo" hash-object --path="$path" --stdin <"$file" 2>/dev/null
        ) || return 1
        if [[ "$stored_oid" == "$oid" ]]; then
          continue
        fi
        if [[ "$path" != "$last_hidden" ]]; then
          hidden_edits+=("$path")
          last_hidden=$path
        fi
        ;;
      120000)
        if [[ "$use_symlinks" == "true" ]]; then
          if [[ ! -L "$file" ]]; then
            if [[ "$path" != "$last_hidden" ]]; then
              hidden_edits+=("$path")
              last_hidden=$path
            fi
            continue
          fi
          target=$(readlink "$file" 2>/dev/null && printf '\001') || return 1
          target=${target%$'\001'}
          target=${target%$'\n'}
          link_oid=$(
            printf '%s' "$target" |
              git --no-optional-locks -C "$repo" hash-object --no-filters --stdin 2>/dev/null
          ) || return 1
          if [[ "$link_oid" != "$oid" && "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
        elif [[ -L "$file" ]]; then
          target=$(readlink "$file" 2>/dev/null && printf '\001') || return 1
          target=${target%$'\001'}
          target=${target%$'\n'}
          link_oid=$(
            printf '%s' "$target" |
              git --no-optional-locks -C "$repo" hash-object --no-filters --stdin 2>/dev/null
          ) || return 1
          if [[ "$link_oid" != "$oid" && "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
        elif [[ -f "$file" ]]; then
          if [[ ! -r "$file" ]]; then
            return 1
          fi
          raw_oid=$(
            git --no-optional-locks -C "$repo" hash-object --no-filters --stdin <"$file" 2>/dev/null
          ) || return 1
          if [[ "$raw_oid" != "$oid" && "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
        else
          if [[ "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
        fi
        ;;
      160000)
        if [[ -L "$file" || ! -d "$file" ]]; then
          if [[ "$path" != "$last_hidden" ]]; then
            hidden_edits+=("$path")
            last_hidden=$path
          fi
          continue
        fi
        if [[ ! -e "$file/.git" && ! -L "$file/.git" ]]; then
          continue
        fi
        if ! sub_prefix=$(
          git --no-optional-locks -C "$file" rev-parse --show-prefix </dev/null 2>/dev/null
        ) || [[ -n "$sub_prefix" ]]; then
          return 1
        fi
        if ! sub_head=$(
          git --no-optional-locks -C "$file" rev-parse --verify -q "HEAD^{commit}" </dev/null 2>/dev/null
        ); then
          if git --no-optional-locks -C "$file" symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
            if [[ "$path" != "$last_hidden" ]]; then
              hidden_edits+=("$path")
              last_hidden=$path
            fi
            continue
          fi
          return 1
        fi
        if [[ "$sub_head" != "$oid" && "$path" != "$last_hidden" ]]; then
          hidden_edits+=("$path")
          last_hidden=$path
        fi
        ;;
      *)
        return 1
        ;;
    esac
  done <<<"$listing"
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

# Appends $1 to held_submodules if it is not already recorded.
record_held_submodule() {
  local name=$1
  local existing
  for existing in ${held_submodules[@]+"${held_submodules[@]}"}; do
    [[ "$existing" != "$name" ]] || return 0
  done
  held_submodules+=("$name")
}

# True when $1 was already inspected via a populated submodule checkout.
gitdir_is_checked() {
  local gd=$1
  local existing
  for existing in ${checked_module_gitdirs[@]+"${checked_module_gitdirs[@]}"}; do
    [[ "$existing" != "$gd" ]] || return 0
  done
  return 1
}

# Prints a commit in gitdir $1 that no remote-tracking ref reaches (empty when
# all commits are reached), without touching the working tree or index. Fails
# when refs or objects cannot be read.
check_module_gitdir_commits() {
  local mod_git_dir=$1
  # `git rev-list --all` silently skips unreadable directories under `refs/`,
  # so verify the ref store tree is traversable first.
  if [[ -e "$mod_git_dir/refs" ]] && ! find "$mod_git_dir/refs" >/dev/null; then
    return 1
  fi
  if [[ -e "$mod_git_dir/reftable" ]] && ! find "$mod_git_dir/reftable" >/dev/null; then
    return 1
  fi
  git --no-optional-locks -c core.bare=false \
    --git-dir="$mod_git_dir" --work-tree="$mod_git_dir" \
    rev-list -n 1 --all --not --remotes </dev/null
}

# Walks a `modules/` gitdir tree ($1), recording any module gitdir (nested ones
# included) whose commits are not all reached by `--remotes`. $2 is the owning
# worktree path for diagnostics; $3 prefixes reported submodule names. Fails
# (after naming the affected submodule on stderr) when a directory or module
# gitdir under $1 cannot be read.
add_held_module_gitdirs() {
  local dir=${1%/}
  local wt_path=$2
  local prefix=$3
  local listing entry name commits

  if [[ ! -d "$dir" || -L "$dir" ]]; then
    if [[ -n "$prefix" ]]; then
      warn "failed to read submodule: $wt_path/${prefix%/}"
    else
      warn "failed to read submodule gitdirs: $dir"
    fi
    return 1
  fi
  if ! listing=$(find "$dir" -mindepth 1 -maxdepth 1 -print0 | tr '\0' '\001'); then
    if [[ -n "$prefix" ]]; then
      warn "failed to read submodule: $wt_path/${prefix%/}"
    else
      warn "failed to read submodule gitdirs: $dir"
    fi
    return 1
  fi

  # Inside a `modules/` namespace, only intermediate directories and module
  # gitdirs belong. Any regular file or symlink here means a corrupt or
  # unreadable module gitdir (e.g. broken HEAD or unreadable config/refs) or an
  # unexpected entry.
  while IFS= read -r -d $'\001' entry; do
    if [[ ! -d "$entry" || -L "$entry" ]]; then
      if [[ -n "$prefix" ]]; then
        warn "failed to read submodule: $wt_path/${prefix%/}"
      else
        name=${entry#"$dir"/}
        warn "failed to read submodule: $wt_path/$name"
      fi
      return 1
    fi
  done <<<"$listing"

  while IFS= read -r -d $'\001' entry; do
    name=${entry#"$dir"/}
    if git --no-optional-locks -c core.bare=false \
      --git-dir="$entry" --work-tree="$entry" \
      rev-parse --git-dir </dev/null >/dev/null 2>&1; then
      if ! gitdir_is_checked "$entry"; then
        if ! commits=$(check_module_gitdir_commits "$entry"); then
          warn "failed to read submodule: $wt_path/$prefix$name"
          return 1
        fi
        [[ -z "$commits" ]] || record_held_submodule "$prefix$name"
      fi
      if [[ -e "$entry/modules" || -L "$entry/modules" ]]; then
        add_held_module_gitdirs "$entry/modules" "$wt_path" "$prefix$name/" || return 1
      fi
    else
      add_held_module_gitdirs "$entry" "$wt_path" "$prefix$name/" || return 1
    fi
  done <<<"$listing"
}

# Appends to held_submodules the submodules of checkout $1, nested ones
# included, that hold something removal would destroy and no patch or archive
# here saves: modified, untracked or ignored files, commits no remote-tracking
# ref reaches (including inside `<worktree-git-dir>/modules/` after deinit or
# branch switches), or files in an unpopulated directory. $2 prefixes their
# paths; $3 carries the owning worktree path for diagnostics. Fails when a
# submodule or module gitdir cannot be read.
add_held_submodules() {
  local repo=$1
  local prefix=$2
  local wt_root=${3:-$1}
  local listing entry path last="" dir inner mod_git_dir files commits repo_git_dir
  if [[ -z "$prefix" ]]; then
    checked_module_gitdirs=()
  fi
  listing=$(read_worktree "$repo" ls-files --stage -z | tr '\0' '\001') || return 1
  while IFS= read -r -d $'\001' entry; do
    # Mode 160000 is a submodule; an unmerged one is listed once per stage.
    [[ "$entry" == "160000 "* ]] || continue
    path=${entry#*$'\t'}
    [[ "$path" != "$last" ]] || continue
    last=$path
    dir="$repo/$path"
    [[ -d "$dir" && ! -L "$dir" ]] || continue
    if [[ ! -e "$dir/.git" ]]; then
      if ! files=$(ls -A "$dir"); then
        warn "failed to read submodule: $wt_root/$prefix$path"
        return 1
      fi
      [[ -z "$files" ]] || record_held_submodule "$prefix$path"
      continue
    fi
    # A broken .git can make Git answer for the enclosing repository instead.
    if ! inner=$(git -C "$dir" rev-parse --show-prefix </dev/null) || [[ -n "$inner" ]]; then
      warn "failed to read submodule: $wt_root/$prefix$path"
      return 1
    fi
    if ! mod_git_dir=$(git -C "$dir" rev-parse --absolute-git-dir </dev/null && printf '\001'); then
      warn "failed to read submodule: $wt_root/$prefix$path"
      return 1
    fi
    mod_git_dir=${mod_git_dir%$'\001'}
    mod_git_dir=${mod_git_dir%$'\n'}
    hidden_edits=()
    if ! files=$(read_worktree "$dir" status --porcelain --untracked-files=all \
      --ignored --ignore-submodules=none) ||
      ! commits=$(check_module_gitdir_commits "$mod_git_dir") ||
      ! list_hidden_edits "$dir"; then
      warn "failed to read submodule: $wt_root/$prefix$path"
      return 1
    fi
    checked_module_gitdirs+=("$mod_git_dir")
    [[ -z "$files$commits" && "${#hidden_edits[@]}" -eq 0 ]] ||
      record_held_submodule "$prefix$path"
    add_held_submodules "$dir" "$prefix$path/" "$wt_root" || return 1
    # Unabsorbed submodules keep nested module gitdirs inside their own .git/.
    if [[ -d "$dir/.git" && ! -L "$dir/.git" ]] &&
      [[ -e "$dir/.git/modules" || -L "$dir/.git/modules" ]]; then
      add_held_module_gitdirs "$dir/.git/modules" "$wt_root" "$prefix$path/" || return 1
    fi
  done <<<"$listing"
  if [[ -z "$prefix" ]]; then
    repo_git_dir=$(git -C "$repo" rev-parse --absolute-git-dir </dev/null && printf '\001') ||
      return 1
    repo_git_dir=${repo_git_dir%$'\001'}
    repo_git_dir=${repo_git_dir%$'\n'}
    if [[ -e "$repo_git_dir/modules" || -L "$repo_git_dir/modules" ]]; then
      add_held_module_gitdirs "$repo_git_dir/modules" "$wt_root" "" || return 1
    fi
  fi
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
    warn "CLEANUP_BRANCHES_IGNORED_MAX_BYTES must be a number of bytes: $max"
    return 1
  fi
  printf '%s\0' "${ignored_paths[@]}" |
    tar -cf - -C "$wt_path" --null -T - |
    head -c "$((max + 1))" >"$archive"
  rcs=("${PIPESTATUS[@]}")
  size=$(wc -c <"$archive") || return 1
  if [[ "$size" -gt "$max" ]]; then
    warn "the .ignored.tar holds over $max bytes;" \
      "move them, or raise CLEANUP_BRANCHES_IGNORED_MAX_BYTES"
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
    warn "cannot capture unmerged index entries as patch: $wt_path"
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
  local -a diff_cmd=(
    -c diff.noprefix=false -c diff.mnemonicPrefix=false -c diff.relative=false
    diff --no-ext-diff --no-textconv --no-color --binary
  )

  if ! git -C "$wt_path" "${diff_cmd[@]}" --cached "$base" </dev/null >"$staged_patch_file"; then
    return 1
  fi

  if ! git -C "$wt_path" "${diff_cmd[@]}" </dev/null >"$patch_file"; then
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
      warn "cannot capture untracked directory (or symlink to one) as patch: $wt_path/$rel_path"
      return 1
    fi
    local diff_rc=0
    (
      cd "$wt_path" &&
        git "${diff_cmd[@]}" --no-index -- /dev/null "$rel_path" </dev/null
    ) >"$one_patch" || diff_rc=$?
    # Exit 1 means the file differs from /dev/null, which is the normal
    # result for a new file. A path whose diff writes nothing is not saved,
    # whatever the exit code.
    if [[ "$diff_rc" -gt 1 || ! -s "$one_patch" ]]; then
      warn "cannot capture untracked path as patch: $wt_path/$rel_path"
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
  if held=$(git rev-parse --verify -q "$ref^{commit}" </dev/null 2>/dev/null) &&
    [[ "$held" == "$sha" ]]; then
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
    warn "failed to pin unmerged tip $sha as $ref; keeping $what"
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
      warn "backup location is inside a selected worktree; skipping: $candidate"
      continue
    fi
    dir=$(mktemp -d "${base%/}/cleanup-branches-patches.XXXXXX" 2>/dev/null) || continue
    # Re-check the created directory: it must still resolve outside.
    real=$(cd "$dir" 2>/dev/null && pwd -P && printf '\001') || {
      rmdir "$dir" 2>/dev/null || true; continue
    }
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
# what discovery selected (branch $2, empty when detached) and, when $3 is
# provided, with the pinned HEAD commit (empty when unborn). A checkout that is
# no longer registered at that path, now holds main or agent-main, holds a
# different branch, or whose HEAD moved from the pinned commit is no longer the
# selection: it is kept (STD-03 R29). Prints the reason and returns 1 when the
# selection changed or cannot be re-read.
selection_unchanged() {
  local wt_path=$1
  local want_branch=$2
  local check_head=0 want_head=""
  if [[ $# -ge 3 ]]; then
    check_head=1
    want_head=$3
  fi
  local listing field cur_path="" cur_branch="" cur_head="" found=0
  local cur_found_branch="" cur_found_head="" cur_display=""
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
        cur_head=""
        ;;
      "HEAD "*)
        cur_head=${field#HEAD }
        ;;
      "branch "*)
        cur_branch=${field#branch }
        cur_branch=${cur_branch#refs/heads/}
        ;;
      "")
        if [[ -n "$cur_path" && "$cur_path" == "$wt_path" ]]; then
          found=1
          cur_found_branch=$cur_branch
          cur_found_head=$cur_head
        fi
        cur_path=""
        cur_branch=""
        cur_head=""
        ;;
    esac
  done <<<"$listing"
  if [[ -n "$cur_path" && "$cur_path" == "$wt_path" ]]; then
    found=1
    cur_found_branch=$cur_branch
    cur_found_head=$cur_head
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
  if [[ "$check_head" -eq 1 ]]; then
    if [[ -z "$cur_found_head" ]]; then
      echo "its HEAD cannot be read"
      return 1
    fi
    if [[ -z "$want_head" ]]; then
      if [[ -n "${cur_found_head//0/}" ]]; then
        echo "its HEAD changed from unborn to $cur_found_head"
        return 1
      fi
    elif [[ "$cur_found_head" != "$want_head" ]]; then
      cur_display=$cur_found_head
      if [[ -z "${cur_found_head//0/}" ]]; then
        cur_display="unborn"
      fi
      echo "its HEAD changed from $want_head to $cur_display"
      return 1
    fi
  fi
  return 0
}

# Lexically normalizes an absolute path (resolving `.` and `..` and collapsing
# duplicate slashes) without requiring the target to exist. Prints the path
# followed by `\001` so trailing newlines survive command substitution.
normalize_abs_path() {
  local rest=$1
  local part out=""
  local -a segments=()
  local depth=0 seg_idx
  while [[ -n "$rest" ]]; do
    if [[ "$rest" == */* ]]; then
      part=${rest%%/*}
      rest=${rest#*/}
    else
      part=$rest
      rest=""
    fi
    case "$part" in
      "" | ".") ;;
      "..")
        if [[ "$depth" -gt 0 ]]; then
          depth=$((depth - 1))
        fi
        ;;
      *)
        segments[depth]=$part
        depth=$((depth + 1))
        ;;
    esac
  done
  for ((seg_idx = 0; seg_idx < depth; seg_idx++)); do
    out+="/${segments[seg_idx]}"
  done
  printf '%s\001' "${out:-/}"
}

# Resolves a registered linked worktree path ($1) to its admin directory under
# `$common_dir/worktrees/`, setting `found_wt_git_dir`. Fails closed when the
# admin directory cannot be uniquely located or read.
find_worktree_git_dir() {
  local wt_path=$1
  local worktrees_dir="$common_dir/worktrees"
  local listing entry raw_gitdir cand norm norm_wt matched_dir=""
  local matches=0
  found_wt_git_dir=""
  if [[ ! -d "$worktrees_dir" || -L "$worktrees_dir" ]]; then
    return 1
  fi
  if ! listing=$(find "$worktrees_dir" -mindepth 1 -maxdepth 1 -print0 2>/dev/null |
    tr '\0' '\001'); then
    return 1
  fi
  norm_wt=$(normalize_abs_path "$wt_path")
  norm_wt=${norm_wt%$'\001'}
  while IFS= read -r -d $'\001' entry; do
    [[ -d "$entry" && ! -L "$entry" ]] || continue
    raw_gitdir=$(cat "$entry/gitdir" 2>/dev/null && printf '\001') || continue
    raw_gitdir=${raw_gitdir%$'\001'}
    raw_gitdir=${raw_gitdir%$'\n'}
    if [[ "$raw_gitdir" == /* ]]; then
      cand=${raw_gitdir%/.git}
      norm=$(normalize_abs_path "$raw_gitdir")
      norm=${norm%$'\001'}
      norm=${norm%/.git}
    else
      norm=$(normalize_abs_path "$entry/$raw_gitdir")
      norm=${norm%$'\001'}
      norm=${norm%/.git}
      cand=$norm
    fi
    if [[ "$cand" == "$wt_path" || "$norm" == "$wt_path" || "$norm" == "$norm_wt" ]]; then
      matches=$((matches + 1))
      matched_dir=$entry
    fi
  done <<<"$listing"
  if [[ "$matches" -ne 1 ]]; then
    return 1
  fi
  found_wt_git_dir=$matched_dir
  return 0
}

# True when existing worktree $1 has its own `.git` entry resolving to its
# registered admin git directory under `$common_dir/worktrees/` (not missing,
# not broken, not an enclosing repository, and not an unrelated repository).
worktree_links_own_git_dir() {
  local wt_path=$1
  local prefix resolved_git_dir
  if [[ ! -d "$wt_path" || (! -e "$wt_path/.git" && ! -L "$wt_path/.git") ]]; then
    return 1
  fi
  find_worktree_git_dir "$wt_path" || return 1
  prefix=$(git -C "$wt_path" rev-parse --show-prefix </dev/null 2>/dev/null) || return 1
  [[ -z "$prefix" ]] || return 1
  resolved_git_dir=$(
    git -C "$wt_path" rev-parse --absolute-git-dir </dev/null 2>/dev/null && printf '\001'
  ) || return 1
  resolved_git_dir=${resolved_git_dir%$'\001'}
  resolved_git_dir=${resolved_git_dir%$'\n'}
  [[ "$resolved_git_dir" -ef "$found_wt_git_dir" ]]
}

# Inspects a linked worktree's own admin git directory without running Git in
# the working tree. Sets git_dir_unreadable, git_dir_submodule and
# git_dir_unmerged to 0 or 1.
inspect_worktree_git_dir() {
  local wt_path=$1
  local wt_git_dir wt_head
  git_dir_unreadable=0
  git_dir_submodule=0
  git_dir_unmerged=0
  if ! find_worktree_git_dir "$wt_path"; then
    git_dir_unreadable=1
    return 0
  fi
  wt_git_dir=$found_wt_git_dir
  if [[ -e "$wt_git_dir/modules" || -L "$wt_git_dir/modules" ]]; then
    checked_module_gitdirs=()
    held_submodules=()
    if ! add_held_module_gitdirs "$wt_git_dir/modules" "$wt_path" "" 2>/dev/null; then
      git_dir_unreadable=1
    elif [[ "${#held_submodules[@]}" -gt 0 ]]; then
      git_dir_submodule=1
    fi
  fi
  if wt_head=$(
    git --no-optional-locks --git-dir="$wt_git_dir" \
      rev-parse --verify -q "HEAD^{commit}" </dev/null 2>/dev/null
  ); then
    if ! is_merged_commit "$wt_head"; then
      git_dir_unmerged=1
    fi
  elif ! git --no-optional-locks --git-dir="$wt_git_dir" \
    symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
    git_dir_unreadable=1
  fi
}

# Prints the canonical path of $1 (followed by `\001`), resolving its parent
# when $1 itself cannot be entered (for example, chmod 000), and falling back
# to lexical normalization otherwise.
real_or_parent_path() {
  local path=$1
  local norm parent base parent_real
  if parent_real=$(cd "$path" 2>/dev/null && pwd -P && printf '\001'); then
    parent_real=${parent_real%$'\001'}
    parent_real=${parent_real%$'\n'}
    printf '%s\001' "$parent_real"
    return 0
  fi
  norm=$(normalize_abs_path "$path")
  norm=${norm%$'\001'}
  if [[ "$norm" != "/" ]]; then
    parent=${norm%/*}
    base=${norm##*/}
    if parent_real=$(cd "${parent:-/}" 2>/dev/null && pwd -P && printf '\001'); then
      parent_real=${parent_real%$'\001'}
      parent_real=${parent_real%$'\n'}
      printf '%s\001' "${parent_real%/}/$base"
      return 0
    fi
  fi
  printf '%s\001' "$norm"
}

# True when removing worktree $1 could reach path $2 (raw, lexically
# normalized, or canonical / parent-resolved).
worktree_contains_path() {
  local outer=$1
  local target=$2
  local outer_norm target_norm outer_real target_real
  if path_within "$target" "$outer"; then
    return 0
  fi
  outer_norm=$(normalize_abs_path "$outer")
  outer_norm=${outer_norm%$'\001'}
  target_norm=$(normalize_abs_path "$target")
  target_norm=${target_norm%$'\001'}
  if path_within "$target_norm" "$outer_norm"; then
    return 0
  fi
  outer_real=$(real_or_parent_path "$outer")
  outer_real=${outer_real%$'\001'}
  target_real=$(real_or_parent_path "$target")
  target_real=${target_real%$'\001'}
  path_within "$target_real" "$outer_real"
}

# True when worktree $1 is locked (either flagged at discovery in $2 or
# carrying a `locked` file in its admin git directory).
worktree_is_locked() {
  local wt_path=$1
  local discovered_locked=${2:-0}
  if [[ "$discovered_locked" -eq 1 ]]; then
    return 0
  fi
  if find_worktree_git_dir "$wt_path" &&
    [[ -e "$found_wt_git_dir/locked" || -L "$found_wt_git_dir/locked" ]]; then
    return 0
  fi
  return 1
}

# Joins one or more dry-run mark tokens with ", ".
format_marks() {
  local mark out=""
  for mark in "$@"; do
    if [[ -n "$out" ]]; then
      out+=", $mark"
    else
      out=$mark
    fi
  done
  printf '%s' "$out"
}

# True when $1 was already marked as removed during dry-run simulation. Always
# false during --confirm, where `simulated_removed_paths` stays empty and
# removed worktrees are already gone from Git's worktree list.
is_simulated_removed() {
  local path=$1
  local removed
  for removed in ${simulated_removed_paths[@]+"${simulated_removed_paths[@]}"}; do
    [[ "$removed" != "$path" ]] || return 0
  done
  return 1
}

# Checks whether removing worktree $1 would delete any kept damaged worktree or
# any other currently registered worktree whose directory still exists on disk
# (primary, damaged, invoking, main/agent-main, or any other registered
# worktree not already removed). Returns 0 when safe, 1 (printing the reason on
# stdout) when $1 must be kept or when worktree registrations cannot be
# verified.
check_contained_worktree() {
  local wt_path=$1
  local kept listing field cand_path="" cand_branch="" cand_prunable=0
  local cand_real idx first_registered=""
  local -a cand_paths=()
  local -a cand_branches=()
  local -a cand_prunables=()

  for kept in ${kept_damaged_paths[@]+"${kept_damaged_paths[@]}"}; do
    if worktree_contains_path "$wt_path" "$kept"; then
      echo "contains kept damaged worktree $kept"
      return 1
    fi
  done

  # Also check live registrations in case a nested worktree is unselected (for
  # example, on main or agent-main), was kept earlier in this run, was added
  # after discovery, or became damaged after the first pass. Held in memory,
  # not in a file: TMPDIR may lie inside a removed worktree.
  if ! listing=$(git worktree list --porcelain -z </dev/null | tr '\0' '\001'); then
    echo "cannot re-read worktree registrations"
    return 1
  fi
  while IFS= read -r -d $'\001' field; do
    case "$field" in
      "worktree "*) cand_path=${field#worktree } ;;
      "branch "*) cand_branch=${field#branch refs/heads/} ;;
      "prunable" | "prunable "*) cand_prunable=1 ;;
      "")
        if [[ -n "$cand_path" ]]; then
          cand_paths+=("$cand_path")
          cand_branches+=("$cand_branch")
          cand_prunables+=("$cand_prunable")
        fi
        cand_path=""
        cand_branch=""
        cand_prunable=0
        ;;
    esac
  done <<<"$listing"
  if [[ -n "$cand_path" ]]; then
    cand_paths+=("$cand_path")
    cand_branches+=("$cand_branch")
    cand_prunables+=("$cand_prunable")
  fi

  for idx in ${cand_paths[@]+"${!cand_paths[@]}"}; do
    cand_path=${cand_paths[idx]}
    cand_branch=${cand_branches[idx]}
    cand_prunable=${cand_prunables[idx]}
    [[ "$cand_path" != "$wt_path" ]] || continue
    [[ -e "$cand_path" || -L "$cand_path" ]] || continue
    is_simulated_removed "$cand_path" && continue
    worktree_contains_path "$wt_path" "$cand_path" || continue
    if [[ "$cand_path" == "$primary_path" ]]; then
      echo "contains primary worktree $cand_path"
      return 1
    fi
    if [[ "$cand_prunable" -eq 1 ]] || ! worktree_links_own_git_dir "$cand_path"; then
      echo "contains damaged worktree $cand_path"
      return 1
    fi
    # An intact checkout that is the invoking tree, or that is on main or
    # agent-main, is removed with the selected worktree too.
    if cand_real=$(cd "$cand_path" 2>/dev/null && pwd -P && printf '\001'); then
      cand_real=${cand_real%$'\001'}
      cand_real=${cand_real%$'\n'}
    else
      cand_real=$cand_path
    fi
    if [[ "$cand_real" == "$invoking_path" ]]; then
      echo "contains invoking worktree $cand_path"
      return 1
    fi
    if [[ "$cand_branch" == "main" || "$cand_branch" == "agent-main" ]]; then
      echo "contains protected worktree $cand_path"
      return 1
    fi
    if [[ -z "$first_registered" ]]; then
      first_registered=$cand_path
    fi
  done

  if [[ -n "$first_registered" ]]; then
    echo "contains registered worktree $first_registered"
    return 1
  fi

  return 0
}

# True when remaining_wt_indices entry $1 contains entry $2, using the
# precomputed raw, lexically normalized and canonical paths in `rem_raw`,
# `rem_norm` and `rem_real`.
rem_entry_contains() {
  local outer_i=$1
  local inner_i=$2
  path_within "${rem_raw[inner_i]}" "${rem_raw[outer_i]}" ||
    path_within "${rem_norm[inner_i]}" "${rem_norm[outer_i]}" ||
    path_within "${rem_real[inner_i]}" "${rem_real[outer_i]}"
}

# Depth-first post-order helper for `order_contained_worktrees`.
visit_contained_worktree() {
  local i=$1
  local j
  rem_state[i]=1
  for ((j = 0; j < rem_count; j++)); do
    [[ "$j" -ne "$i" ]] || continue
    [[ "${rem_state[j]}" -eq 0 ]] || continue
    if rem_entry_contains "$i" "$j" && ! rem_entry_contains "$j" "$i"; then
      visit_contained_worktree "$j"
    fi
  done
  rem_state[i]=2
  ordered_wt_indices+=("${remaining_wt_indices[i]}")
}

# Reorders `remaining_wt_indices` so every contained worktree is processed
# before any worktree that holds it, preserving Git's order for unrelated
# worktrees.
order_contained_worktrees() {
  local rem_count=${#remaining_wt_indices[@]}
  if [[ "$rem_count" -le 1 ]]; then
    return 0
  fi
  local i wt_path norm real
  local -a rem_raw=()
  local -a rem_norm=()
  local -a rem_real=()
  local -a rem_state=()
  local -a ordered_wt_indices=()
  for ((i = 0; i < rem_count; i++)); do
    wt_path=${wt_paths[remaining_wt_indices[i]]}
    rem_raw[i]=$wt_path
    norm=$(normalize_abs_path "$wt_path")
    rem_norm[i]=${norm%$'\001'}
    real=$(real_or_parent_path "$wt_path")
    rem_real[i]=${real%$'\001'}
    rem_state[i]=0
  done
  for ((i = 0; i < rem_count; i++)); do
    if [[ "${rem_state[i]}" -eq 0 ]]; then
      visit_contained_worktree "$i"
    fi
  done
  remaining_wt_indices=("${ordered_wt_indices[@]}")
}

# Keeps a selected worktree whose directory still exists on disk but whose
# `.git` link is missing, broken, prunable, or does not resolve to its own
# registered admin git directory. Prevents global `git worktree prune` from
# deleting `.git/worktrees/<name>` (preserving any detached HEAD, index and
# `modules/`), names any held or unreadable submodule gitdirs on stderr, and
# records a failure so the run exits non-zero.
keep_damaged_worktree() {
  local wt_path=$1
  local prunable=$2
  local wt_git_dir held
  local reported_submodule=0

  keep_missing_worktrees=1
  kept_damaged_paths+=("$wt_path")

  if ! find_worktree_git_dir "$wt_path"; then
    warn "failed to locate worktree git directory; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi
  wt_git_dir=$found_wt_git_dir

  if [[ -e "$wt_git_dir/modules" || -L "$wt_git_dir/modules" ]]; then
    checked_module_gitdirs=()
    held_submodules=()
    if ! add_held_module_gitdirs "$wt_git_dir/modules" "$wt_path" ""; then
      warn "failed to read submodules; keeping: $wt_path"
      reported_submodule=1
    elif [[ "${#held_submodules[@]}" -gt 0 ]]; then
      for held in "${held_submodules[@]}"; do
        warn "keeping worktree for unsaved work in submodule: $wt_path/$held"
      done
      reported_submodule=1
    fi
  fi

  if [[ "$reported_submodule" -eq 0 ]]; then
    if [[ ! -e "$wt_path/.git" && ! -L "$wt_path/.git" ]]; then
      warn "worktree .git file is missing; keeping: $wt_path"
    elif [[ "$prunable" -eq 1 ]]; then
      warn "worktree registration is prunable; keeping: $wt_path"
    else
      warn "failed to read worktree status; keeping: $wt_path"
    fi
  fi

  failed_items+=("worktree: $wt_path")
  failures=$((failures + 1))
}

# Inspects a selected worktree whose directory is missing ($1, branch $2,
# locked flag $3) before pruning its registration. Keeps the git directory and
# records a failure when its modules/ gitdirs hold unpushed commits or cannot
# be read, when the worktree is locked, when its git directory or HEAD cannot
# be read, when its unmerged tip cannot be pinned, or when its registration
# changed since discovery.
prune_missing_worktree() {
  local wt_path=$1
  local branch=$2
  local locked=$3
  local changed wt_git_dir held wt_base pin_name pin_what

  if ! changed=$(selection_unchanged "$wt_path" "$branch"); then
    warn "selected worktree changed since discovery ($changed); keeping: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi

  if ! find_worktree_git_dir "$wt_path"; then
    warn "failed to locate missing worktree git directory; keeping: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi
  wt_git_dir=$found_wt_git_dir

  if [[ -e "$wt_git_dir/modules" || -L "$wt_git_dir/modules" ]]; then
    checked_module_gitdirs=()
    held_submodules=()
    if ! add_held_module_gitdirs "$wt_git_dir/modules" "$wt_path" ""; then
      warn "failed to read submodules; keeping: $wt_path"
      keep_missing_worktrees=1
      failed_items+=("worktree: $wt_path")
      failures=$((failures + 1))
      return 0
    fi
    if [[ "${#held_submodules[@]}" -gt 0 ]]; then
      for held in "${held_submodules[@]}"; do
        warn "keeping worktree for unsaved work in submodule: $wt_path/$held"
      done
      keep_missing_worktrees=1
      failed_items+=("worktree: $wt_path")
      failures=$((failures + 1))
      return 0
    fi
  fi

  if [[ "$locked" -eq 1 || -e "$wt_git_dir/locked" || -L "$wt_git_dir/locked" ]]; then
    warn "missing worktree is locked; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi

  wt_base=""
  if wt_base=$(
    git --no-optional-locks --git-dir="$wt_git_dir" \
      rev-parse --verify -q "HEAD^{commit}" </dev/null 2>/dev/null
  ); then
    if [[ -n "$branch" ]]; then
      pin_name="heads/$branch"
      pin_what="branch: $branch, worktree: $wt_path"
    else
      detached_idx=$((detached_idx + 1))
      pin_name="detached/$(printf '%03d' "$detached_idx")"
      pin_what="detached HEAD, worktree: $wt_path"
    fi
    if ! preserve_unmerged_tip "$pin_name" "$wt_base" "$pin_what"; then
      keep_missing_worktrees=1
      failed_items+=("worktree: $wt_path")
      failures=$((failures + 1))
      return 0
    fi
  elif git --no-optional-locks --git-dir="$wt_git_dir" \
    symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
    wt_base="" # unborn branch: no commit to lose
  else
    warn "failed to read worktree HEAD; keeping: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi

  if ! changed=$(selection_unchanged "$wt_path" "$branch" "$wt_base"); then
    warn "selected worktree changed since discovery ($changed); keeping: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi
  if [[ -e "$wt_path" ]]; then
    warn "missing worktree reappeared before pruning; keeping: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    return 0
  fi

  echo "Pruning missing worktree: $wt_path (branch: ${branch:-detached})"
  if ! git worktree remove --force "$wt_path" </dev/null; then
    warn "failed to prune missing worktree: $wt_path"
    keep_missing_worktrees=1
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
  fi
}

# NUL-delimited porcelain keeps every byte of a path, including newlines.
# Read from a file so a producer failure cannot be hidden by a pipeline.
wt_paths=()
wt_branches=()
wt_locked=()
wt_prunable=()
rec_path=""
rec_branch=""
rec_locked=0
rec_prunable=0
while IFS= read -r -d '' field; do
  case "$field" in
    "worktree "*) rec_path=${field#worktree } ;;
    "branch "*)
      rec_branch=${field#branch }
      rec_branch=${rec_branch#refs/heads/}
      ;;
    "locked" | "locked "*) rec_locked=1 ;;
    "prunable" | "prunable "*) rec_prunable=1 ;;
    "")
      if [[ -n "$rec_path" ]]; then
        wt_paths+=("$rec_path")
        wt_branches+=("$rec_branch")
        wt_locked+=("$rec_locked")
        wt_prunable+=("$rec_prunable")
      fi
      rec_path=""
      rec_branch=""
      rec_locked=0
      rec_prunable=0
      ;;
  esac
done <"$inventory_dir/before"
if [[ -n "$rec_path" ]]; then
  wt_paths+=("$rec_path")
  wt_branches+=("$rec_branch")
  wt_locked+=("$rec_locked")
  wt_prunable+=("$rec_prunable")
fi

# Branches checked out in the trees that are kept; git refuses to delete them.
kept_branches=()
selected_wt_indices=()
has_unselected_missing=0

for ((wt_idx = 0; wt_idx < ${#wt_paths[@]}; wt_idx++)); do
  wt_path=${wt_paths[wt_idx]}
  branch=${wt_branches[wt_idx]}
  locked=${wt_locked[wt_idx]}
  prunable=${wt_prunable[wt_idx]}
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
    if [[ "$wt_path" != "$primary_path" && "$locked" -eq 0 ]] &&
      [[ "$prunable" -eq 1 || ! -e "$wt_path" || (! -e "$wt_path/.git" && ! -L "$wt_path/.git") ]]; then
      has_unselected_missing=1
    fi
    continue
  fi

  # Skip if branch is main or agent-main (detached worktrees have no branch)
  if [[ "$branch" == "main" || "$branch" == "agent-main" ]]; then
    if [[ "$locked" -eq 0 ]] &&
      [[ "$prunable" -eq 1 || ! -e "$wt_path" || (! -e "$wt_path/.git" && ! -L "$wt_path/.git") ]]; then
      has_unselected_missing=1
    fi
    continue
  fi

  selected_wt_indices+=("$wt_idx")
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
done <<<"$branch_inventory"

if [[ "$confirm" -eq 0 ]]; then
  echo "Dry run (no changes made; pass --confirm to proceed):"
  echo "Worktrees to remove:"
  if [[ "${#selected_wt_indices[@]}" -eq 0 ]]; then
    echo "  (none)"
  else
    kept_damaged_paths=()
    simulated_removed_paths=()
    remaining_wt_indices=()
    wt_dry_marks=()

    # First pass mirrors --confirm's pre-removal phase: classify missing and
    # damaged worktrees and collect kept damaged paths before inspecting
    # healthy linked worktrees deepest-first.
    for wt_idx in "${selected_wt_indices[@]}"; do
      wt_path=${wt_paths[wt_idx]}
      branch=${wt_branches[wt_idx]}
      locked=${wt_locked[wt_idx]}
      prunable=${wt_prunable[wt_idx]}
      marks=()
      if [[ ! -e "$wt_path" ]]; then
        marks+=("MISSING")
        inspect_worktree_git_dir "$wt_path"
        if worktree_is_locked "$wt_path" "$locked"; then
          marks+=("LOCKED")
        elif [[ "$git_dir_unreadable" -eq 0 && "$git_dir_submodule" -eq 0 ]]; then
          marks+=("PRUNABLE")
          simulated_removed_paths+=("$wt_path")
        fi
        if [[ "$git_dir_unreadable" -eq 1 ]]; then
          marks+=("UNREADABLE")
        fi
        if [[ "$git_dir_submodule" -eq 1 ]]; then
          marks+=("SUBMODULE")
        fi
        if [[ "$git_dir_unmerged" -eq 1 ]]; then
          marks+=("UNMERGED")
        fi
        if [[ "$branch" == orbit/* ]]; then
          marks+=("ORBIT")
        fi
        wt_dry_marks[wt_idx]=$(format_marks "${marks[@]}")
      elif [[ "$prunable" -eq 1 ]] || ! worktree_links_own_git_dir "$wt_path"; then
        kept_damaged_paths+=("$wt_path")
        inspect_worktree_git_dir "$wt_path"
        marks+=("UNREADABLE")
        if worktree_is_locked "$wt_path" "$locked"; then
          marks+=("LOCKED")
        fi
        if [[ "$git_dir_submodule" -eq 1 ]]; then
          marks+=("SUBMODULE")
        fi
        if [[ "$git_dir_unmerged" -eq 1 ]]; then
          marks+=("UNMERGED")
        fi
        if [[ "$branch" == orbit/* ]]; then
          marks+=("ORBIT")
        fi
        wt_dry_marks[wt_idx]=$(format_marks "${marks[@]}")
      else
        remaining_wt_indices+=("$wt_idx")
      fi
    done

    # Inspect remaining worktrees in the same contained-first order --confirm
    # uses, so an outer worktree gets CONTAINS_KEPT only when a contained
    # selected worktree would be kept rather than removed first.
    order_contained_worktrees

    for wt_idx in ${remaining_wt_indices[@]+"${remaining_wt_indices[@]}"}; do
      wt_path=${wt_paths[wt_idx]}
      branch=${wt_branches[wt_idx]}
      locked=${wt_locked[wt_idx]}
      marks=()
      will_keep=0

      status_rc=0
      status_out=$(worktree_status "$wt_path" 2>/dev/null) || status_rc=$?
      if [[ "$status_rc" -ne 0 ]]; then
        marks+=("UNREADABLE")
        will_keep=1
      elif [[ -n "$status_out" ]]; then
        marks+=("DIRTY")
      fi
      if [[ "$status_rc" -eq 0 ]]; then
        held_submodules=()
        hidden_edits=()
        if ! add_held_submodules "$wt_path" "" 2>/dev/null ||
          ! list_saveable_ignored "$wt_path" 2>/dev/null ||
          ! list_hidden_edits "$wt_path" 2>/dev/null; then
          marks+=("UNREADABLE")
          will_keep=1
        else
          if [[ "${#hidden_edits[@]}" -gt 0 ]]; then
            marks+=("HIDDEN_EDITS")
            will_keep=1
          fi
          if [[ "${#ignored_paths[@]}" -gt 0 ]]; then
            marks+=("IGNORED")
          fi
          if [[ "${#held_submodules[@]}" -gt 0 ]]; then
            marks+=("SUBMODULE")
            will_keep=1
          fi
        fi
      fi
      if worktree_is_locked "$wt_path" "$locked"; then
        marks+=("LOCKED")
        will_keep=1
      fi

      # Run the same containment check --confirm makes before removing a
      # worktree; contained selected worktrees that --confirm removes first are
      # in simulated_removed_paths, leaving only worktrees that stay.
      if ! contained_reason=$(check_contained_worktree "$wt_path"); then
        will_keep=1
        case "$contained_reason" in
          "contains damaged worktree "* | "contains kept damaged worktree "*)
            marks+=("CONTAINS_DAMAGED")
            ;;
          "contains primary worktree "*) marks+=("CONTAINS_PRIMARY") ;;
          "contains invoking worktree "*) marks+=("CONTAINS_INVOKING") ;;
          "contains protected worktree "*) marks+=("CONTAINS_PROTECTED") ;;
          "contains registered worktree "*) marks+=("CONTAINS_KEPT") ;;
          *)
            if [[ " ${marks[*]-} " != *" UNREADABLE "* ]]; then
              marks+=("UNREADABLE")
            fi
            ;;
        esac
      fi

      if wt_head=$(git -C "$wt_path" rev-parse --verify -q HEAD </dev/null 2>/dev/null); then
        if ! is_merged_commit "$wt_head"; then
          marks+=("UNMERGED")
        fi
      elif [[ "$status_rc" -eq 0 ]] &&
        ! git -C "$wt_path" symbolic-ref -q HEAD </dev/null >/dev/null 2>&1; then
        will_keep=1
        if [[ " ${marks[*]-} " != *" UNREADABLE "* ]]; then
          marks+=("UNREADABLE")
        fi
      fi

      if [[ "$branch" == orbit/* ]]; then
        marks+=("ORBIT")
      fi
      if [[ "${#marks[@]}" -eq 0 ]]; then
        marks+=("clean")
      fi
      if [[ "$will_keep" -eq 0 ]]; then
        simulated_removed_paths+=("$wt_path")
      fi
      wt_dry_marks[wt_idx]=$(format_marks "${marks[@]}")
    done

    for wt_idx in "${selected_wt_indices[@]}"; do
      wt_path=${wt_paths[wt_idx]}
      branch=${wt_branches[wt_idx]}
      echo "  $wt_path  branch=${branch:-detached}  [${wt_dry_marks[wt_idx]}]"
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
      marks_str=$(format_marks "${marks[@]}")
      echo "  $branch  [$marks_str]"
    done
  fi
  exit 0
fi

failures=0
failed_items=()
recovery_ns="refs/cleanup-backups/$(date -u +%Y%m%dT%H%M%SZ)-$$"
pinned_refs=()
detached_idx=0
patch_dir=""
patch_idx=0
saved_files=0
keep_missing_worktrees=$has_unselected_missing
kept_damaged_paths=()
simulated_removed_paths=()
remaining_wt_indices=()

# Inspect and prune safe missing worktrees individually before any global
# `git worktree prune`, which would otherwise delete `.git/worktrees/<name>`
# entries whose `modules/` hold unpushed commits or whose unmerged tip could
# not be pinned, or entries for damaged worktrees whose directory still exists
# without a valid `.git` link.
for wt_idx in ${selected_wt_indices[@]+"${selected_wt_indices[@]}"}; do
  wt_path=${wt_paths[wt_idx]}
  branch=${wt_branches[wt_idx]}
  locked=${wt_locked[wt_idx]}
  prunable=${wt_prunable[wt_idx]}
  if [[ ! -e "$wt_path" ]]; then
    prune_missing_worktree "$wt_path" "$branch" "$locked"
  elif [[ "$prunable" -eq 1 ]] || ! worktree_links_own_git_dir "$wt_path"; then
    keep_damaged_worktree "$wt_path" "$prunable"
  else
    remaining_wt_indices+=("$wt_idx")
  fi
done

if [[ "$keep_missing_worktrees" -eq 0 ]]; then
  echo "Pruning unreachable worktrees..."
  git worktree prune </dev/null
fi

order_contained_worktrees

echo "Removing worktrees..."

for wt_idx in ${remaining_wt_indices[@]+"${remaining_wt_indices[@]}"}; do
  wt_path=${wt_paths[wt_idx]}
  branch=${wt_branches[wt_idx]}
  locked=${wt_locked[wt_idx]}

  if [[ ! -e "$wt_path" ]]; then
    prune_missing_worktree "$wt_path" "$branch" "$locked"
    continue
  fi

  # The selection was made before `git worktree prune`. Recheck the target
  # itself: a checkout that became protected or was re-registered is kept.
  if ! changed=$(selection_unchanged "$wt_path" "$branch"); then
    warn "selected worktree changed since discovery ($changed); keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if ! worktree_links_own_git_dir "$wt_path"; then
    keep_damaged_worktree "$wt_path" 0
    continue
  fi

  if ! contained_reason=$(check_contained_worktree "$wt_path"); then
    warn "worktree $contained_reason; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if worktree_is_locked "$wt_path" "$locked"; then
    warn "worktree is locked; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  status_rc=0
  status_out=$(worktree_status "$wt_path" 2>/dev/null) || status_rc=$?
  if [[ "$status_rc" -ne 0 ]]; then
    warn "failed to read worktree status; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  # Checked before anything is saved: a patch holds only a submodule's commit ID.
  held_submodules=()
  if ! add_held_submodules "$wt_path" ""; then
    warn "failed to read submodules; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi
  if [[ "${#held_submodules[@]}" -gt 0 ]]; then
    for held in "${held_submodules[@]}"; do
      warn "keeping worktree for unsaved work in submodule: $wt_path/$held"
    done
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  # Checked before anything is saved: git diff omits skip-worktree and
  # assume-unchanged edits, so patches cannot capture them.
  hidden_edits=()
  if ! list_hidden_edits "$wt_path"; then
    warn "failed to check hidden edits (skip-worktree/assume-unchanged); keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi
  if [[ "${#hidden_edits[@]}" -gt 0 ]]; then
    for hidden_path in "${hidden_edits[@]}"; do
      warn "keeping worktree for hidden edit (skip-worktree/assume-unchanged): $wt_path/$hidden_path"
    done
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if ! list_saveable_ignored "$wt_path"; then
    warn "failed to list ignored files; keeping: $wt_path"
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
    warn "failed to read worktree HEAD; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if [[ -n "$status_out" || "${#ignored_paths[@]}" -gt 0 ]]; then
    if [[ -z "$patch_dir" ]]; then
      if ! patch_dir=$(make_surviving_patch_dir); then
        patch_dir=""
        warn "no backup location outside the selected worktrees; keeping worktree: $wt_path"
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
      fi
      scratch_dir="$patch_dir/.scratch"
      if ! mkdir "$scratch_dir"; then
        scratch_dir=""
        rmdir "$patch_dir" 2>/dev/null || true
        patch_dir=""
        warn "failed to create patch directory; keeping worktree: $wt_path"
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
        warn "failed to save uncommitted changes; keeping dirty worktree: $wt_path"
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
      fi
      if [[ -s "$staged_patch_file" ]]; then
        saved_files=$((saved_files + 1))
        echo "Saved dirty worktree staged patch: $staged_patch_file" \
          "(worktree: $wt_path, branch: $label, base: ${wt_base:-none})"
      else
        rm -f "$staged_patch_file"
      fi
      if [[ -s "$patch_file" ]]; then
        saved_files=$((saved_files + 1))
        echo "Saved dirty worktree patch: $patch_file" \
          "(worktree: $wt_path, branch: $label, base: ${wt_base:-none})"
      else
        rm -f "$patch_file"
      fi
    fi
    if [[ "${#ignored_paths[@]}" -gt 0 ]]; then
      if ! save_worktree_ignored "$wt_path" "$ignored_archive"; then
        rm -f "$ignored_archive"
        warn "failed to save ignored files; keeping worktree: $wt_path"
        failed_items+=("worktree: $wt_path")
        failures=$((failures + 1))
        continue
      fi
      saved_files=$((saved_files + 1))
      echo "Saved ignored files: $ignored_archive" \
        "(worktree: $wt_path, branch: $label; restore with tar -xf in a checkout)"
    fi
  fi

  # Pinning and saving patches take time: recheck the target right before
  # the removal that cannot be undone.
  if ! changed=$(selection_unchanged "$wt_path" "$branch" "$wt_base"); then
    warn "selected worktree changed since discovery ($changed); keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if ! contained_reason=$(check_contained_worktree "$wt_path"); then
    warn "worktree $contained_reason; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  if worktree_is_locked "$wt_path" "$locked"; then
    warn "worktree is locked; keeping: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
    continue
  fi

  echo "Removing worktree: $wt_path (branch: ${branch:-detached})"
  if ! git worktree remove --force "$wt_path" </dev/null; then
    warn "failed to remove worktree: $wt_path"
    failed_items+=("worktree: $wt_path")
    failures=$((failures + 1))
  fi
done

echo "Removing branches..."
for branch in ${selected_branches[@]+"${selected_branches[@]}"}; do
  if ! branch_tip=$(
    git rev-parse --verify -q "refs/heads/$branch^{commit}" </dev/null 2>/dev/null
  ); then
    warn "failed to read branch tip; keeping: $branch"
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
    warn "failed to delete branch: $branch"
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
  warn "$failures removal(s) failed:"
  for item in "${failed_items[@]}"; do
    echo "  $item" >&2
  done
  exit 1
fi

echo "Cleanup complete."
