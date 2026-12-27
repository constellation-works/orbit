#!/usr/bin/env bash
# Regression fixture for scripts/dev/cleanup-branches.sh and its Makefile target.
# A run without `--confirm` lists targets without mutating worktrees, branches
# or indexes; `--confirm` pins unmerged tips under `refs/cleanup-backups/`, saves
# uncommitted changes as patches and ignored files (except CACHEDIR.TAG build
# output) as `.ignored.tar`, rechecks each worktree right before removal, and
# keeps any worktree whose state changed or cannot be saved. The script must
# also finish when `git worktree list --porcelain` keeps writing after the
# primary record, and must fail closed when an inventory fails.
#
# The fixture is a throwaway repository. A `git` shim on PATH pads the porcelain
# listing past any pipe buffer with lines the script ignores; everything else
# runs the real git, so removal and branch deletion act only on the fixture.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPT="$ROOT/scripts/dev/cleanup-branches.sh"
# Physical path: the script compares `pwd -P` results.
TMP="$(cd "$(mktemp -d)" && pwd -P)"
CLEANUP_EXTRA_DIRS=()
cleanup_fixture() {
  local d
  for d in ${CLEANUP_EXTRA_DIRS[@]+"${CLEANUP_EXTRA_DIRS[@]}"}; do
    [[ -n "$d" ]] && rm -rf "$d" 2>/dev/null || true
  done
  chmod -R u+rwX "$TMP" 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup_fixture EXIT

fail() {
  printf 'test-cleanup-branches: FAIL: %s\n' "$*" >&2
  exit 1
}

REAL_GIT="$(command -v git)"
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR \
  GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES \
  GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
mkdir -p "$TMP/home"
export HOME="$TMP/home"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_CEILING_DIRECTORIES="$TMP"
# Patch directories land under this TMPDIR, inside the fixture.
mkdir -p "$TMP/tmpdir"
export TMPDIR="$TMP/tmpdir"
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid

mkdir "$TMP/bin"
cat >"$TMP/bin/git" <<SHIM
#!/usr/bin/env bash
if [[ "\${FAIL_INVENTORY:-}" == worktree && "\${1:-}" == worktree && "\${2:-}" == list ]]; then
  [[ "\${PARTIAL:-0}" == 0 ]] || "$REAL_GIT" "\$@"
  exit 2
fi
if [[ "\${FAIL_INVENTORY:-}" == branch && "\${1:-}" == for-each-ref ]]; then
  [[ "\${PARTIAL:-0}" == 0 ]] || "$REAL_GIT" "\$@"
  exit 2
fi
# With FAIL_RELIST_AFTER_PRUNE, prune runs for real and the next listing fails.
if [[ -n "\${FAIL_RELIST_AFTER_PRUNE:-}" && "\${1:-}" == worktree && "\${2:-}" == prune ]]; then
  "$REAL_GIT" "\$@" || exit \$?
  : >"$TMP/pruned-marker"
  exit 0
fi
if [[ -n "\${FAIL_RELIST_AFTER_PRUNE:-}" && -e "$TMP/pruned-marker" && "\${1:-}" == worktree && "\${2:-}" == list ]]; then
  exit 2
fi
# Emit the real listing, then a record of 1 MiB of unrecognised lines, so the
# producer outlives any early-exiting reader regardless of scheduling. Like
# Git's own, the record ends with an empty line, or an empty field with -z.
if [[ "\${1:-}" == worktree && "\${2:-}" == list && "\${3:-}" == --porcelain ]]; then
  "$REAL_GIT" "\$@"
  end='\\n'
  [[ "\${4:-}" != -z ]] || end='\\0'
  { head -c 1048576 /dev/zero | tr '\\0' 'x' | fold -w 80; echo; echo; } | tr '\\n' "\$end"
  exit 0
fi
exec "$REAL_GIT" "\$@"
SHIM
chmod +x "$TMP/bin/git"

REPO="$TMP/primary"
"$REAL_GIT" init -q -b main "$REPO"
(
  cd "$REPO"
  printf 'base\n' >tracked.txt
  "$REAL_GIT" add tracked.txt
  "$REAL_GIT" commit -q -m init
  "$REAL_GIT" branch agent-main
  "$REAL_GIT" branch stale
  "$REAL_GIT" branch other
  "$REAL_GIT" worktree add -q -b invoking "$TMP/invoking"
  "$REAL_GIT" worktree add -q -b doomed "$TMP/doomed"
  "$REAL_GIT" worktree add -q -b dirty "$TMP/dirty"
  printf 'dirty change\n' >"$TMP/dirty/tracked.txt"
  printf 'brand new file\n' >"$TMP/dirty/untracked.txt"
  # Detached, then moved aside: an unlocked record that prune removes.
  "$REAL_GIT" worktree add -q --detach "$TMP/prunable" HEAD
  mv "$TMP/prunable" "$TMP/prunable.aside"
)

# Exit 0 when Git's porcelain listing registers a worktree at exactly this path.
# Matching stays in-shell: piping into grep -q can SIGPIPE the producer.
registered() {
  local newline=$'\n' listing
  listing="$("$REAL_GIT" -C "$REPO" worktree list --porcelain)"
  [[ "$newline$listing$newline" == *"${newline}worktree $1${newline}"* ]]
}

# Failed inventories, including partial ones, must never reach removals or prune,
# with or without --confirm.
for inventory in worktree branch; do
  for partial in 0 1; do
    for flag in dry-run --confirm; do
      args=()
      [[ "$flag" == --confirm ]] && args=(--confirm)
      status=0
      out="$(cd "$TMP/invoking" && FAIL_INVENTORY="$inventory" PARTIAL="$partial" PATH="$TMP/bin:$PATH" "$SCRIPT" ${args[@]+"${args[@]}"} 2>&1)" || status=$?
      [[ "$status" -ne 0 ]] || fail "$inventory enumeration failure was accepted ($flag)"
      [[ "$out" == *"failed to enumerate"* ]] || fail "missing enumeration diagnostic: $out"
      [[ -d "$TMP/doomed" ]] || fail "worktree removed after failed $inventory inventory ($flag)"
      "$REAL_GIT" -C "$REPO" show-ref --verify --quiet refs/heads/stale || fail "branch removed after failed inventory ($flag)"
      registered "$TMP/prunable" || fail "prune ran after failed $inventory inventory ($flag)"
    done
  done
done

# Unknown arguments and alternate confirm spellings are refused before anything runs.
for bad_arg in --bogus --yes --force -y confirm; do
  status=0
  out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" "$SCRIPT" "$bad_arg" 2>&1)" || status=$?
  [[ "$status" -eq 2 ]] || fail "unknown argument '$bad_arg' exited $status: $out"
  [[ "$out" == *"$bad_arg"* && "$out" == *"--confirm"* ]] ||
    fail "missing usage hint for '$bad_arg': $out"
  [[ -d "$TMP/doomed" ]] || fail "worktree removed after unknown argument '$bad_arg'"
done

# Dry run (no flag), invoked from the linked tree, also over a long worktree
# listing: it names every target, marks the dirty one, and removes nothing.
status=0
out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" "$SCRIPT" 2>&1)" || status=$?
[[ "$status" -eq 0 ]] || fail "dry run exited $status on a long worktree listing: $out"
[[ "$out" == "Dry run"* ]] || fail "dry run did not announce itself: $out"
[[ "$out" != *"Cleanup complete."* ]] || fail "dry run reported a cleanup: $out"
[[ "$out" == *"$TMP/doomed "* ]] || fail "dry run did not list the doomed worktree: $out"
[[ "$out" == *"$TMP/dirty "*"DIRTY"* ]] || fail "dry run did not mark the dirty worktree: $out"
[[ "$out" == *"  stale "* && "$out" == *"  other "* ]] || fail "dry run did not list the branches: $out"
[[ "$out" != *"$TMP/invoking "* ]] || fail "dry run listed the invoking checkout: $out"
for kept in "$TMP/doomed" "$TMP/dirty" "$TMP/invoking"; do
  [[ -d "$kept" ]] || fail "dry run removed $kept"
done
for branch in stale other doomed dirty; do
  "$REAL_GIT" -C "$REPO" show-ref --verify --quiet "refs/heads/$branch" || fail "dry run deleted branch $branch"
done
registered "$TMP/prunable" || fail "dry run pruned a registration"
[[ "$(cat "$TMP/dirty/tracked.txt")" == "dirty change" ]] || fail "dry run touched the dirty worktree"
[[ -z "$(ls -A "$TMP/tmpdir")" ]] || fail "dry run left files under TMPDIR: $(ls -A "$TMP/tmpdir")"

# --confirm removes the targets, saving the dirty worktree's changes first.
status=0
out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -eq 0 ]] || fail "script exited $status on a long worktree listing: $out"
[[ "$out" == *"Cleanup complete."* ]] || fail "script did not reach completion: $out"
patch_line="$(printf '%s\n' "$out" | grep '^Saved dirty worktree patch: ' || true)"
[[ -n "$patch_line" ]] || fail "no dirty worktree patch was reported: $out"
patch="${patch_line#Saved dirty worktree patch: }"
patch="${patch%% (worktree: *}"
[[ -s "$patch" ]] || fail "reported patch is missing or empty: $patch"
[[ "$patch" == "$TMP/tmpdir/"* ]] || fail "patch saved outside TMPDIR: $patch"
[[ ! -e "$TMP/dirty" ]] || fail "dirty worktree was not removed"
# The patch must restore the uncommitted changes: tracked edit and untracked file.
"$REAL_GIT" -C "$REPO" worktree add -q --detach "$TMP/applycheck" HEAD
"$REAL_GIT" -C "$TMP/applycheck" apply "$patch" || fail "saved patch does not apply"
[[ "$(cat "$TMP/applycheck/tracked.txt")" == "dirty change" ]] || fail "patch lost the tracked edit"
[[ "$(cat "$TMP/applycheck/untracked.txt")" == "brand new file" ]] || fail "patch lost the untracked file"
"$REAL_GIT" -C "$REPO" worktree remove --force "$TMP/applycheck"

[[ -d "$REPO/.git" ]] || fail "primary checkout was removed"
[[ -d "$TMP/invoking" ]] || fail "invoking checkout was removed"
[[ ! -e "$TMP/doomed" ]] || fail "other linked worktree was not removed"
registered "$TMP/prunable" && fail "genuinely pruned checkout kept its registration"

branches="$("$REAL_GIT" -C "$REPO" for-each-ref --format '%(refname:short)' refs/heads/ | sort | tr '\n' ' ')"
[[ "$branches" == "agent-main invoking main " ]] || fail "unexpected surviving branches: $branches"

# A listing that fails after prune must keep the worktree and its branch.
"$REAL_GIT" -C "$REPO" worktree add -q -b doomed2 "$TMP/doomed2"
status=0
out="$(cd "$TMP/invoking" && FAIL_RELIST_AFTER_PRUNE=1 PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -ne 0 ]] || fail "post-prune listing failure was accepted: $out"
[[ "$out" == *"cannot re-read worktree registrations"*"$TMP/doomed2"* ]] || fail "missing post-prune diagnostic: $out"
[[ -d "$TMP/doomed2" ]] || fail "worktree removed after failed post-prune listing"
"$REAL_GIT" -C "$REPO" show-ref --verify --quiet refs/heads/doomed2 || fail "branch removed after failed post-prune listing"

# Both kept trees may be detached. Bash 3.2 treats an empty array as unset
# under set -u, so exercise the script with the system shell on macOS too.
"$REAL_GIT" -C "$REPO" checkout -q --detach
"$REAL_GIT" -C "$TMP/invoking" checkout -q --detach
"$REAL_GIT" -C "$REPO" branch disposable
status=0
out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" /bin/bash "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -eq 0 ]] || fail "detached kept trees: script exited $status: $out"
[[ "$out" == *"Cleanup complete."* ]] || fail "detached cleanup did not finish: $out"
"$REAL_GIT" -C "$REPO" show-ref --verify --quiet refs/heads/disposable && fail "detached cleanup kept disposable branch"

# Git keeps a locked checkout's registration after prune, even when its directory
# is gone. The run must fail and name it, leaving the lock and registration intact.
# An unlocked missing checkout beside it is genuinely pruned and must not be
# reported as a failure.
"$REAL_GIT" -C "$REPO" worktree add -q --detach "$TMP/locked" HEAD
"$REAL_GIT" -C "$REPO" worktree lock --reason 'offline checkout' "$TMP/locked"
mv "$TMP/locked" "$TMP/locked.aside"
"$REAL_GIT" -C "$REPO" worktree add -q --detach "$TMP/pruned" HEAD
mv "$TMP/pruned" "$TMP/pruned.aside"

status=0
out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -ne 0 ]] || fail "missing locked detached worktree was accepted: $out"
[[ "$out" == *"$TMP/locked"* ]] || fail "diagnostic does not name the locked worktree: $out"
[[ "$out" != *"Cleanup complete."* ]] || fail "missing locked worktree reported as complete: $out"
[[ "${out#*removal(s) failed:}" != *"$TMP/pruned"* ]] ||
  fail "genuinely pruned checkout reported as a failure: $out"
registered "$TMP/locked" || fail "locked worktree registration was removed"
listing="$("$REAL_GIT" -C "$REPO" worktree list --porcelain)"
[[ "$listing" == *"worktree $TMP/locked"$'\n'*"locked offline checkout"* ]] || fail "locked worktree lost its lock"
registered "$TMP/pruned" && fail "genuinely pruned checkout kept its registration"

# A literal tab is part of a checkout path, not a field separator. In a separate
# repository, the detached tab-named tree is removed, and the invoking tab-named
# tree keeps its checkout and branch.
tab=$'\t'
TABREPO="$TMP/tabrepo"
"$REAL_GIT" init -q -b main "$TABREPO"
(
  cd "$TABREPO"
  "$REAL_GIT" commit -q --allow-empty -m init
  "$REAL_GIT" worktree add -q --detach "$TMP/doomed${tab}tab" HEAD
  "$REAL_GIT" worktree add -q -b tabbed "$TMP/invoking${tab}tab"
)
status=0
out="$(cd "$TMP/invoking${tab}tab" && PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -eq 0 ]] || fail "tab-named worktrees: script exited $status: $out"
[[ "$out" == *"Cleanup complete."* ]] || fail "tab-named worktrees: cleanup did not finish: $out"
[[ ! -e "$TMP/doomed${tab}tab" ]] || fail "detached tab-named worktree was not removed"
registered_tab="$("$REAL_GIT" -C "$TABREPO" worktree list --porcelain)"
[[ "$registered_tab" != *"worktree $TMP/doomed${tab}tab"* ]] ||
  fail "detached tab-named worktree kept its registration"
[[ -d "$TMP/invoking${tab}tab" ]] || fail "tab-named invoking checkout was removed"
"$REAL_GIT" -C "$TABREPO" show-ref --verify --quiet refs/heads/tabbed ||
  fail "tab-named invoking branch was deleted"

# Newlines in protected and removable paths, including a trailing newline,
# must survive both Git enumeration and shell command substitution.
nl=$'\n'
NLREPO="$TMP/primary${nl}"
NLCALL="$TMP/invoking${nl}checkout${nl}"
NLDOOM="$TMP/doomed${nl}checkout"
NLLOCK="$TMP/locked${nl}checkout"
NLPRUNE="$TMP/pruned${nl}checkout"
"$REAL_GIT" init -q -b main "$NLREPO"
(
  cd "$NLREPO"
  "$REAL_GIT" commit -q --allow-empty -m init
  "$REAL_GIT" worktree add -q -b nl-invoking "$NLCALL"
  "$REAL_GIT" worktree add -q --detach "$NLDOOM" HEAD
  "$REAL_GIT" worktree add -q --detach "$NLLOCK" HEAD
  "$REAL_GIT" worktree lock --reason offline "$NLLOCK"
  mv "$NLLOCK" "$NLLOCK.aside"
  "$REAL_GIT" worktree add -q --detach "$NLPRUNE" HEAD
  mv "$NLPRUNE" "$NLPRUNE.aside"
)
registered_nl() {
  local field
  while IFS= read -r -d '' field; do
    [[ "$field" == "worktree $1" ]] && return 0
  done < <("$REAL_GIT" -C "$NLREPO" worktree list --porcelain -z)
  return 1
}
status=0
out="$(cd "$NLCALL" && PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -ne 0 ]] || fail "missing newline-named locked checkout was accepted"
[[ "$out" == *"$NLLOCK"* ]] || fail "newline-named locked checkout not reported: $out"
[[ "${out#*removal(s) failed:}" != *"$NLPRUNE"* ]] ||
  fail "pruned newline-named checkout reported as a failure: $out"
[[ -d "$NLREPO/.git" && -d "$NLCALL" ]] || fail "newline-named protected checkout removed"
[[ ! -e "$NLDOOM" ]] || fail "newline-named detached checkout not removed"
registered_nl "$NLDOOM" && fail "newline-named detached checkout remains registered"
registered_nl "$NLLOCK" || fail "newline-named locked checkout lost registration"
registered_nl "$NLPRUNE" && fail "newline-named pruned checkout remains registered"
"$REAL_GIT" -C "$NLREPO" show-ref --verify --quiet refs/heads/nl-invoking ||
  fail "newline-named invoking branch was deleted"

# Invoke from the newline-named primary as well, after removing the lock.
"$REAL_GIT" -C "$NLREPO" worktree unlock "$NLLOCK"
"$REAL_GIT" -C "$NLREPO" worktree add -q --detach "$NLDOOM" HEAD
status=0
out="$(cd "$NLREPO" && PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -eq 0 ]] || fail "newline-named primary invocation failed: $out"
[[ -d "$NLREPO/.git" ]] || fail "newline-named primary removed on invocation"
[[ ! -e "$NLDOOM" ]] || fail "primary invocation left newline-named checkout"
registered_nl "$NLDOOM" && fail "primary invocation left newline-named registration"

# User Git config must not hide dirty state or corrupt saved patches. Each round
# runs the script under a hostile global config in its own repository: untracked
# files hidden from status, a textconv driver, color and prefix settings, and an
# external diff driver (via diff.external or GIT_EXTERNAL_DIFF).
cat >"$TMP/ext-diff.sh" <<'EXT'
#!/usr/bin/env bash
echo "EXTERNAL DIFF OUTPUT"
EXT
cat >"$TMP/textconv.sh" <<'CONV'
#!/usr/bin/env bash
tr 'a-z' 'A-Z' <"$1"
CONV
chmod +x "$TMP/ext-diff.sh" "$TMP/textconv.sh"

user_config_round() {
  local round=$1 external_mode=$2
  local repo="$TMP/cfg-$round/primary" cfg="$TMP/cfg-$round.gitconfig"
  mkdir -p "$TMP/cfg-$round/tmpdir"
  {
    printf '[status]\n\tshowUntrackedFiles = no\n'
    printf '[color]\n\tdiff = always\n\tui = always\n'
    printf '[diff]\n\tnoprefix = true\n\tmnemonicPrefix = true\n'
    [[ "$external_mode" == config ]] && printf '\texternal = %s\n' "$TMP/ext-diff.sh"
    printf '[diff "txt"]\n\ttextconv = %s\n' "$TMP/textconv.sh"
  } >"$cfg"
  "$REAL_GIT" init -q -b main "$repo"
  (
    cd "$repo"
    printf '*.txt diff=txt\n' >.gitattributes
    printf 'base\n' >tracked.txt
    "$REAL_GIT" add .gitattributes tracked.txt
    "$REAL_GIT" commit -q -m init
    "$REAL_GIT" worktree add -q -b cfg-invoking "$TMP/cfg-$round/invoking"
    "$REAL_GIT" worktree add -q -b cfg-untracked "$TMP/cfg-$round/untracked"
    "$REAL_GIT" worktree add -q -b cfg-tracked "$TMP/cfg-$round/tracked"
  )
  printf 'only untracked\n' >"$TMP/cfg-$round/untracked/new.txt"
  printf 'edited\n' >"$TMP/cfg-$round/tracked/tracked.txt"
  printf 'also new\n' >"$TMP/cfg-$round/tracked/extra.txt"

  local -a env_cfg=(GIT_CONFIG_GLOBAL="$cfg")
  [[ "$external_mode" == env ]] && env_cfg+=(GIT_EXTERNAL_DIFF="$TMP/ext-diff.sh")

  local status=0 out
  out="$(cd "$TMP/cfg-$round/invoking" && env "${env_cfg[@]}" PATH="$TMP/bin:$PATH" "$SCRIPT" 2>&1)" || status=$?
  [[ "$status" -eq 0 ]] || fail "[$round] dry run exited $status: $out"
  [[ "$out" == *"cfg-$round/untracked "*"DIRTY"* ]] || fail "[$round] dry run missed untracked-only dirty worktree: $out"
  [[ "$out" == *"cfg-$round/tracked "*"DIRTY"* ]] || fail "[$round] dry run missed dirty tracked worktree: $out"

  status=0
  out="$(cd "$TMP/cfg-$round/invoking" && env "${env_cfg[@]}" TMPDIR="$TMP/cfg-$round/tmpdir" PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
  [[ "$status" -eq 0 ]] || fail "[$round] --confirm exited $status: $out"
  [[ ! -e "$TMP/cfg-$round/untracked" && ! -e "$TMP/cfg-$round/tracked" ]] || fail "[$round] dirty worktrees were not removed"

  local apply="$TMP/cfg-$round/apply" patch
  "$REAL_GIT" -C "$repo" worktree add -q --detach "$apply" HEAD
  for patch in "$TMP/cfg-$round"/tmpdir/cleanup-branches-patches.*/*-cfg-untracked.patch; do
    [[ -s "$patch" ]] || fail "[$round] no patch saved for the untracked-only worktree"
    "$REAL_GIT" -C "$apply" apply "$patch" || fail "[$round] untracked-only patch does not apply"
  done
  [[ "$(cat "$apply/new.txt")" == "only untracked" ]] || fail "[$round] patch lost the untracked file"
  "$REAL_GIT" -C "$apply" reset -q --hard
  "$REAL_GIT" -C "$apply" clean -fdq
  for patch in "$TMP/cfg-$round"/tmpdir/cleanup-branches-patches.*/*-cfg-tracked.patch; do
    [[ -s "$patch" ]] || fail "[$round] no patch saved for the tracked worktree"
    "$REAL_GIT" -C "$apply" apply "$patch" || fail "[$round] tracked patch does not apply"
  done
  [[ "$(cat "$apply/tracked.txt")" == "edited" ]] || fail "[$round] patch lost the tracked edit"
  [[ "$(cat "$apply/extra.txt")" == "also new" ]] || fail "[$round] patch lost the extra untracked file"
  "$REAL_GIT" -C "$repo" worktree remove --force "$apply"
}
user_config_round extcfg config
user_config_round extenv env

# --- Canon regression cases ---------------------------------------------------
# Shared fixture matching Canon's cleanup_branch.rs: primary on main, agent-main
# ahead by one commit, merged/orbit/unmerged branches, invoking worktree,
# agent-main worktree, dirty unmerged orbit worktree, clean merged worktree,
# detached unmerged worktree, plus tags named main and agent-main.

commit_file() {
  local dir=$1 name=$2 body=$3 msg=$4
  mkdir -p "$(dirname "$dir/$name")"
  printf '%s' "$body" >"$dir/$name"
  "$REAL_GIT" -C "$dir" add "$name"
  "$REAL_GIT" -C "$dir" commit -q -m "$msg"
}

setup_canon_fixture() {
  local case_id=$1
  CF_ROOT="$TMP/canon-$case_id"
  CF_TMP="$CF_ROOT/tmpdir"
  CF_PRIMARY="$CF_ROOT/repo"
  CF_INVOKING="$CF_ROOT/wt-invoking"
  CF_AGENT="$CF_ROOT/wt-agent"
  CF_DIRTY="$CF_ROOT/wt-dirty"
  CF_MERGED="$CF_ROOT/wt-merged"
  CF_DETACHED="$CF_ROOT/wt-detached"
  mkdir -p "$CF_TMP" "$CF_PRIMARY"

  "$REAL_GIT" init -q -b main "$CF_PRIMARY"
  commit_file "$CF_PRIMARY" "README.md" $'base\n' "initial"

  "$REAL_GIT" -C "$CF_PRIMARY" checkout -q -b agent-main
  commit_file "$CF_PRIMARY" "agent.txt" $'agent\n' "agent commit"
  "$REAL_GIT" -C "$CF_PRIMARY" checkout -q main

  "$REAL_GIT" -C "$CF_PRIMARY" branch merged-topic agent-main
  "$REAL_GIT" -C "$CF_PRIMARY" branch orbit/branch-only agent-main
  "$REAL_GIT" -C "$CF_PRIMARY" checkout -q -b unmerged-local agent-main
  commit_file "$CF_PRIMARY" "local.txt" $'local\n' "unmerged local"
  "$REAL_GIT" -C "$CF_PRIMARY" checkout -q main

  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q -b invoking-branch "$CF_INVOKING" agent-main
  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q "$CF_AGENT" agent-main
  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q -b orbit/task-1 "$CF_DIRTY" agent-main
  commit_file "$CF_DIRTY" "tracked.txt" $'v1\n' "orbit work"
  printf 'v2 uncommitted\n' >"$CF_DIRTY/tracked.txt"
  printf 'brand new file\n' >"$CF_DIRTY/untracked.txt"

  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q "$CF_MERGED" merged-topic
  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q --detach "$CF_DETACHED" agent-main
  commit_file "$CF_DETACHED" "detach.txt" $'d\n' "detached commit"

  "$REAL_GIT" -C "$CF_PRIMARY" tag main
  "$REAL_GIT" -C "$CF_PRIMARY" tag agent-main
}

run_canon_cleanup() {
  local cwd=$1
  shift
  CF_RC=0
  (
    cd "$cwd" &&
      TMPDIR="$CF_TMP" "$SCRIPT" "$@" >"$CF_ROOT/stdout" 2>"$CF_ROOT/stderr" </dev/null
  ) || CF_RC=$?
  CF_OUT="$(cat "$CF_ROOT/stdout")"
  CF_ERR="$(cat "$CF_ROOT/stderr")"
}

expire_unreachable() {
  "$REAL_GIT" -C "$CF_PRIMARY" reflog expire --expire=now --all
  "$REAL_GIT" -C "$CF_PRIMARY" gc -q --prune=now
}

reported_path_for() {
  local out=$1 prefix=$2 hint=$3 line rest path meta
  while IFS= read -r line; do
    if [[ "$line" == "$prefix"* ]]; then
      rest=${line#"$prefix"}
      path=${rest%% (worktree:*}
      meta=${rest#"$path"}
      if [[ "$meta" == *"$hint"* ]]; then
        printf '%s\n' "$path"
        return 0
      fi
    fi
  done <<< "$out"
  fail "missing '$prefix' for '$hint' in: $out"
}

reported_base_for() {
  local out=$1 prefix=$2 hint=$3 line rest meta base
  while IFS= read -r line; do
    if [[ "$line" == "$prefix"* ]]; then
      rest=${line#"$prefix"}
      meta=${rest#* (worktree:}
      if [[ "$meta" == *"$hint"* && "$meta" == *"base: "* ]]; then
        base=${meta#*base: }
        base=${base%)}
        printf '%s\n' "$base"
        return 0
      fi
    fi
  done <<< "$out"
  fail "missing reported base for '$hint' in: $out"
}

reported_tip_for() {
  local out=$1 hint=$2 line rest pair meta
  while IFS= read -r line; do
    if [[ "$line" == "Preserved unmerged tip: "* ]]; then
      rest=${line#Preserved unmerged tip: }
      pair=${rest%% (*}
      meta=${rest#"$pair"}
      if [[ "$meta" == *"$hint"* ]]; then
        printf '%s\n' "$pair"
        return 0
      fi
    fi
  done <<< "$out"
  fail "missing preserved tip for '$hint' in: $out"
}

restore_detached() {
  local name=$1 rev=$2 wt="$CF_ROOT/$1"
  expire_unreachable
  "$REAL_GIT" -C "$CF_PRIMARY" worktree add -q --detach "$wt" "$rev"
  printf '%s\n' "$wt"
}

canon_branches() {
  "$REAL_GIT" -C "$CF_PRIMARY" for-each-ref --format '%(refname:lstrip=2)' refs/heads/ | sort | tr '\n' ' '
}

make_stat_stale() {
  local dir=$1 name
  while IFS= read -r -d '' name; do
    [[ -n "$name" ]] || continue
    touch -t 200101010000 "$dir/$name"
  done < <("$REAL_GIT" -C "$dir" ls-files -z)
}

# 1. Dry run marks (DIRTY, UNMERGED, ORBIT, clean, detached, tags matching
#    protected branches), stale stat cache, and split-index non-mutation.
setup_canon_fixture dry-run
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "canon dry run exited $CF_RC: $CF_ERR"
dry_baseline="$CF_OUT"
line_dirty="$(printf '%s\n' "$CF_OUT" | grep 'wt-dirty' || true)"
[[ "$line_dirty" == *"orbit/task-1"* && "$line_dirty" == *"DIRTY"* && "$line_dirty" == *"UNMERGED"* && "$line_dirty" == *"ORBIT"* ]] ||
  fail "unexpected wt-dirty line: $line_dirty"
line_merged="$(printf '%s\n' "$CF_OUT" | grep 'wt-merged' || true)"
[[ "$line_merged" == *"merged-topic"* && "$line_merged" == *"clean"* ]] ||
  fail "unexpected wt-merged line: $line_merged"
line_detached="$(printf '%s\n' "$CF_OUT" | grep 'wt-detached' || true)"
[[ "$line_detached" == *"detached"* && "$line_detached" == *"UNMERGED"* ]] ||
  fail "unexpected wt-detached line: $line_detached"
[[ "$CF_OUT" != *"wt-invoking"* && "$CF_OUT" != *"wt-agent"* && "$CF_OUT" != *"invoking-branch"* ]] ||
  fail "dry run listed protected worktree or branch: $CF_OUT"
line_unmerged="$(printf '%s\n' "$CF_OUT" | grep '  unmerged-local ' || true)"
[[ "$line_unmerged" == *"UNMERGED"* ]] || fail "missing unmerged-local mark: $CF_OUT"
line_orbit="$(printf '%s\n' "$CF_OUT" | grep '  orbit/branch-only ' || true)"
[[ "$line_orbit" == *"ORBIT"* ]] || fail "missing orbit/branch-only mark: $CF_OUT"
[[ -z "$(ls -A "$CF_TMP")" ]] || fail "dry run wrote under TMPDIR"

# Stale stat cache must produce the exact same plan without rewriting any index.
idx_snap="$CF_ROOT/idx-snap"
mkdir -p "$idx_snap"
idx_i=0
for dir in "$CF_PRIMARY" "$CF_INVOKING" "$CF_AGENT" "$CF_DIRTY" "$CF_MERGED" "$CF_DETACHED"; do
  make_stat_stale "$dir"
  idx_path="$("$REAL_GIT" -C "$dir" rev-parse --absolute-git-dir)/index"
  cp "$idx_path" "$idx_snap/index.$idx_i"
  idx_i=$((idx_i + 1))
done
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "stale-stat dry run exited $CF_RC: $CF_ERR"
[[ "$CF_OUT" == "$dry_baseline" ]] || fail "stale stat cache changed dry-run output"
idx_i=0
for dir in "$CF_PRIMARY" "$CF_INVOKING" "$CF_AGENT" "$CF_DIRTY" "$CF_MERGED" "$CF_DETACHED"; do
  idx_path="$("$REAL_GIT" -C "$dir" rev-parse --absolute-git-dir)/index"
  cmp -s "$idx_path" "$idx_snap/index.$idx_i" || fail "dry run rewrote index at $idx_path"
  idx_i=$((idx_i + 1))
done

# Split index: dry run preserves both index and sharedindex.* bytes and mtimes.
split_snap="$CF_ROOT/split-snap"
mkdir -p "$split_snap"
split_i=0
split_paths=()
for dir in "$CF_DIRTY" "$CF_MERGED" "$CF_DETACHED"; do
  "$REAL_GIT" -C "$dir" update-index --split-index
  make_stat_stale "$dir"
  shared="$("$REAL_GIT" -C "$dir" rev-parse --path-format=absolute --shared-index-path)"
  [[ -f "$shared" ]] || fail "no shared index for $dir"
  touch -t 200101010000 "$shared"
  idx_path="$("$REAL_GIT" -C "$dir" rev-parse --absolute-git-dir)/index"
  for watched in "$idx_path" "$shared"; do
    cp "$watched" "$split_snap/bytes.$split_i"
    touch -r "$watched" "$split_snap/mtime.$split_i"
    split_paths+=("$watched")
    split_i=$((split_i + 1))
  done
done
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "split-index dry run exited $CF_RC: $CF_ERR"
[[ "$CF_OUT" == "$dry_baseline" ]] || fail "split index changed dry-run output"
for ((idx_i = 0; idx_i < ${#split_paths[@]}; idx_i++)); do
  watched="${split_paths[idx_i]}"
  cmp -s "$watched" "$split_snap/bytes.$idx_i" || fail "dry run altered bytes of $watched"
  if [[ "$watched" -nt "$split_snap/mtime.$idx_i" || "$watched" -ot "$split_snap/mtime.$idx_i" ]]; then
    fail "dry run altered mtime of $watched"
  fi
done

# 2. Unreadable worktree: marked UNREADABLE in dry run, kept on --confirm.
setup_canon_fixture unreadable
printf 'gitdir: /nonexistent\n' >"$CF_DIRTY/.git"
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "unreadable dry run exited $CF_RC: $CF_ERR"
line_dirty="$(printf '%s\n' "$CF_OUT" | grep 'wt-dirty' || true)"
[[ "$line_dirty" == *"UNREADABLE"* ]] || fail "unreadable worktree not marked: $line_dirty"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 1 ]] || fail "unreadable confirm exited $CF_RC"
[[ "$CF_ERR" == *"wt-dirty"* ]] || fail "unreadable stderr omitted wt-dirty: $CF_ERR"
[[ -d "$CF_DIRTY" ]] || fail "unreadable worktree was removed"
[[ ! -e "$CF_MERGED" && ! -e "$CF_DETACHED" ]] || fail "valid worktrees were not removed"

# 3. Staged, unstaged, and untracked changes together (distinct patches + base).
setup_canon_fixture staged-and-worktree
"$REAL_GIT" -C "$CF_DIRTY" reset --hard -q HEAD
rm -f "$CF_DIRTY/untracked.txt"
commit_file "$CF_DIRTY" "staged_matching_head.txt" $'head copy\n' "add staged_matching_head"
commit_file "$CF_DIRTY" "staged_and_unstaged.txt" $'base both\n' "add staged_and_unstaged"
commit_file "$CF_DIRTY" "unstaged.txt" $'u1\n' "add unstaged"
base_rev="$("$REAL_GIT" -C "$CF_DIRTY" rev-parse HEAD)"

printf 'staged only text\n' >"$CF_DIRTY/staged_matching_head.txt"
"$REAL_GIT" -C "$CF_DIRTY" add staged_matching_head.txt
printf 'head copy\n' >"$CF_DIRTY/staged_matching_head.txt"

printf 'staged both\n' >"$CF_DIRTY/staged_and_unstaged.txt"
"$REAL_GIT" -C "$CF_DIRTY" add staged_and_unstaged.txt
printf 'unstaged both\n' >"$CF_DIRTY/staged_and_unstaged.txt"

printf 'brand new staged\n' >"$CF_DIRTY/staged_new.txt"
"$REAL_GIT" -C "$CF_DIRTY" add staged_new.txt

printf 'u2\n' >"$CF_DIRTY/unstaged.txt"
printf 'brand new file\n' >"$CF_DIRTY/untracked.txt"

run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "staged+worktree confirm exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_DIRTY" ]] || fail "staged+worktree dirty worktree not removed"
staged_patch="$(reported_path_for "$CF_OUT" "Saved dirty worktree staged patch: " "wt-dirty")"
worktree_patch="$(reported_path_for "$CF_OUT" "Saved dirty worktree patch: " "wt-dirty")"
[[ -f "$staged_patch" && -f "$worktree_patch" ]] || fail "missing staged or worktree patch"
got_base="$(reported_base_for "$CF_OUT" "Saved dirty worktree staged patch: " "wt-dirty")"
[[ "$got_base" == "$base_rev" ]] || fail "reported base '$got_base' != '$base_rev'"
verify_wt="$(restore_detached verify-staged-and-worktree "$got_base")"
"$REAL_GIT" -C "$verify_wt" apply --index "$staged_patch"
"$REAL_GIT" -C "$verify_wt" apply "$worktree_patch"
[[ "$("$REAL_GIT" -C "$verify_wt" show :staged_matching_head.txt)" == "staged only text" ]] || fail "staged_matching_head index mismatch"
[[ "$(cat "$verify_wt/staged_matching_head.txt")" == "head copy" ]] || fail "staged_matching_head worktree mismatch"
[[ "$("$REAL_GIT" -C "$verify_wt" show :staged_and_unstaged.txt)" == "staged both" ]] || fail "staged_and_unstaged index mismatch"
[[ "$(cat "$verify_wt/staged_and_unstaged.txt")" == "unstaged both" ]] || fail "staged_and_unstaged worktree mismatch"
[[ "$("$REAL_GIT" -C "$verify_wt" show :staged_new.txt)" == "brand new staged" ]] || fail "staged_new index mismatch"
[[ "$(cat "$verify_wt/staged_new.txt")" == "brand new staged" ]] || fail "staged_new worktree mismatch"
[[ "$("$REAL_GIT" -C "$verify_wt" show :unstaged.txt)" == "u1" ]] || fail "unstaged index mismatch"
[[ "$(cat "$verify_wt/unstaged.txt")" == "u2" ]] || fail "unstaged worktree mismatch"
[[ -z "$("$REAL_GIT" -C "$verify_wt" ls-files untracked.txt)" ]] || fail "untracked.txt should not be staged"
[[ "$(cat "$verify_wt/untracked.txt")" == "brand new file" ]] || fail "untracked.txt content mismatch"

# 4. Staged-only worktree saves only a staged patch and restores into the index.
setup_canon_fixture staged-only
"$REAL_GIT" -C "$CF_DIRTY" reset --hard -q HEAD
rm -f "$CF_DIRTY/untracked.txt"
base_rev="$("$REAL_GIT" -C "$CF_DIRTY" rev-parse HEAD)"
printf 'only staged\n' >"$CF_DIRTY/tracked.txt"
"$REAL_GIT" -C "$CF_DIRTY" add tracked.txt
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "staged-only confirm exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_DIRTY" ]] || fail "staged-only worktree not removed"
backup_dir="$(printf '%s\n' "$CF_OUT" | sed -n 's/^Worktree backups saved in: //p')"
staged_patch="$(reported_path_for "$CF_OUT" "Saved dirty worktree staged patch: " "wt-dirty")"
[[ -d "$backup_dir" && -f "$staged_patch" ]] || fail "staged-only backup missing"
[[ "$(ls -A "$backup_dir")" == "$(basename "$staged_patch")" ]] ||
  fail "staged-only backup dir had unexpected files: $(ls -A "$backup_dir")"
got_base="$(reported_base_for "$CF_OUT" "Saved dirty worktree staged patch: " "wt-dirty")"
[[ "$got_base" == "$base_rev" ]] || fail "staged-only base mismatch"
verify_wt="$(restore_detached verify-staged-only "$got_base")"
"$REAL_GIT" -C "$verify_wt" apply --index "$staged_patch"
[[ "$("$REAL_GIT" -C "$verify_wt" show :tracked.txt)" == "only staged" ]] || fail "staged-only index mismatch"
[[ "$(cat "$verify_wt/tracked.txt")" == "only staged" ]] || fail "staged-only worktree mismatch"

# 5. Unmerged index entries (merge conflict) cannot be saved and keep worktree.
setup_canon_fixture merge-conflict
"$REAL_GIT" -C "$CF_DIRTY" reset --hard -q HEAD
rm -f "$CF_DIRTY/untracked.txt"
"$REAL_GIT" -C "$CF_PRIMARY" branch conflict-side refs/heads/agent-main
"$REAL_GIT" -C "$CF_PRIMARY" worktree add -q "$CF_ROOT/wt-conflict-side" conflict-side
commit_file "$CF_ROOT/wt-conflict-side" "tracked.txt" $'side\n' "side work"
merge_rc=0
"$REAL_GIT" -C "$CF_DIRTY" merge --no-commit conflict-side >/dev/null 2>&1 || merge_rc=$?
[[ "$merge_rc" -ne 0 ]] || fail "expected merge conflict"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 1 ]] || fail "merge-conflict confirm exited $CF_RC"
[[ "$CF_ERR" == *"wt-dirty"* ]] || fail "merge-conflict stderr omitted wt-dirty: $CF_ERR"
[[ -d "$CF_DIRTY" ]] || fail "conflicted worktree was removed"
[[ ! -e "$CF_MERGED" && ! -e "$CF_DETACHED" ]] || fail "other worktrees not removed beside conflict"

# 6. Backup moves outside selected worktrees when TMPDIR is inside one (direct
#    and via symlink), leaves no hidden scratch, and still applies.
test_backup_moves_outside() {
  local mode=$1
  setup_canon_fixture "tmpdir-$mode"
  local host_wt tmp_target exclude_path
  if [[ "$mode" == direct ]]; then
    host_wt="$CF_DIRTY"
    mkdir -p "$host_wt/scratch-tmp"
    tmp_target="$host_wt/scratch-tmp"
  else
    host_wt="$CF_MERGED"
    mkdir -p "$host_wt/scratch-tmp"
    ln -s "$host_wt/scratch-tmp" "$CF_ROOT/tmp-link"
    tmp_target="$CF_ROOT/tmp-link"
  fi
  exclude_path="$("$REAL_GIT" -C "$host_wt" rev-parse --git-path info/exclude)"
  [[ "$exclude_path" == /* ]] || exclude_path="$host_wt/$exclude_path"
  mkdir -p "$(dirname "$exclude_path")"
  printf 'scratch-tmp/\n' >>"$exclude_path"

  CF_TMP="$tmp_target"
  run_canon_cleanup "$CF_INVOKING" --confirm
  [[ "$CF_RC" -eq 0 ]] || fail "tmpdir-$mode confirm exited $CF_RC: $CF_ERR"
  [[ ! -e "$CF_DIRTY" && ! -e "$CF_MERGED" ]] || fail "tmpdir-$mode kept selected worktree"
  local backup_dir patch_path base verify_wt hidden
  backup_dir="$(printf '%s\n' "$CF_OUT" | sed -n 's/^Worktree backups saved in: //p')"
  [[ -n "$backup_dir" && -d "$backup_dir" ]] || fail "tmpdir-$mode backup dir gone: $CF_OUT"
  CLEANUP_EXTRA_DIRS+=("$backup_dir")
  [[ "$CF_ERR" == *"backup location is inside a selected worktree; skipping:"* ]] ||
    fail "tmpdir-$mode did not report skipping inside-worktree TMPDIR: $CF_ERR"
  [[ "$backup_dir" != "$host_wt"* ]] || fail "tmpdir-$mode saved backup inside $host_wt: $backup_dir"
  patch_path="$(reported_path_for "$CF_OUT" "Saved dirty worktree patch: " "wt-dirty")"
  [[ -f "$patch_path" ]] || fail "tmpdir-$mode patch gone: $patch_path"
  hidden="$(ls -A "$backup_dir" | grep '^\.' || true)"
  [[ -z "$hidden" ]] || fail "tmpdir-$mode left hidden scratch: $hidden"
  base="$(reported_base_for "$CF_OUT" "Saved dirty worktree patch: " "wt-dirty")"
  verify_wt="$(restore_detached "verify-$mode" "$base")"
  "$REAL_GIT" -C "$verify_wt" apply "$patch_path"
  [[ "$(cat "$verify_wt/tracked.txt")" == "v2 uncommitted" ]] || fail "tmpdir-$mode lost tracked edit"
  [[ "$(cat "$verify_wt/untracked.txt")" == "brand new file" ]] || fail "tmpdir-$mode lost untracked file"
}
test_backup_moves_outside direct
test_backup_moves_outside symlink

# 7. Unmerged branch and detached tips are pinned under refs/cleanup-backups/
#    and restorable after reflog expire + gc; merged tips are not pinned.
setup_canon_fixture pin-unmerged
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "pin-unmerged confirm exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_DETACHED" && ! -e "$CF_DIRTY" && ! -e "$CF_MERGED" ]] || fail "pin-unmerged kept removable worktree"
[[ "$(canon_branches)" == "agent-main invoking-branch main " ]] ||
  fail "pin-unmerged unexpected branches: $(canon_branches)"
[[ "$CF_OUT" == *"Unmerged tips preserved under: refs/cleanup-backups/"* ]] ||
  fail "missing recovery namespace summary: $CF_OUT"

read -r local_ref local_sha <<<"$(reported_tip_for "$CF_OUT" "branch: unmerged-local")"
read -r orbit_ref orbit_sha <<<"$(reported_tip_for "$CF_OUT" "branch: orbit/task-1")"
read -r detach_ref detach_sha <<<"$(reported_tip_for "$CF_OUT" "detached HEAD")"
[[ "$local_ref" == refs/cleanup-backups/* ]] || fail "bad local ref: $local_ref"
[[ "$detach_ref" == refs/cleanup-backups/*/detached/* ]] || fail "bad detached ref: $detach_ref"
orbit_pin_count="$(printf '%s\n' "$CF_OUT" | grep -F "Preserved unmerged tip: $orbit_ref " | wc -l | tr -d ' ')"
[[ "$orbit_pin_count" -eq 1 ]] || fail "checked-out branch pinned $orbit_pin_count times: $CF_OUT"
pinned_lines="$(printf '%s\n' "$CF_OUT" | grep '^Preserved unmerged tip: ' || true)"
[[ "$pinned_lines" != *"merged-topic"* && "$pinned_lines" != *"orbit/branch-only"* ]] ||
  fail "merged branch was pinned: $pinned_lines"

expire_unreachable
[[ "$("$REAL_GIT" -C "$CF_PRIMARY" rev-parse "${local_ref}^{commit}")" == "$local_sha" ]] || fail "local ref SHA mismatch"
[[ "$("$REAL_GIT" -C "$CF_PRIMARY" log -1 --format=%s "$local_ref")" == "unmerged local" ]] || fail "local ref subject mismatch"
[[ "$("$REAL_GIT" -C "$CF_PRIMARY" rev-parse "${orbit_ref}^{commit}")" == "$orbit_sha" ]] || fail "orbit ref SHA mismatch"
[[ "$("$REAL_GIT" -C "$CF_PRIMARY" log -1 --format=%s "$orbit_ref")" == "orbit work" ]] || fail "orbit ref subject mismatch"
[[ "$("$REAL_GIT" -C "$CF_PRIMARY" rev-parse "$detach_ref")" == "$detach_sha" ]] || fail "detached ref SHA mismatch"

"$REAL_GIT" -C "$CF_PRIMARY" branch restored-local "$local_ref"
"$REAL_GIT" -C "$CF_PRIMARY" worktree add -q "$CF_ROOT/restored-local" restored-local
[[ "$(cat "$CF_ROOT/restored-local/local.txt")" == "local" ]] || fail "restored-local lost file"
"$REAL_GIT" -C "$CF_PRIMARY" worktree add -q --detach "$CF_ROOT/restored-detached" "$detach_sha"
[[ "$(cat "$CF_ROOT/restored-detached/detach.txt")" == "d" ]] || fail "restored-detached lost file"

# 8. When unmerged tips cannot be pinned, unmerged worktrees and branches are
#    kept while merged ones are still removed.
setup_canon_fixture pin-fail
common_dir="$("$REAL_GIT" -C "$CF_PRIMARY" rev-parse --git-common-dir)"
[[ "$common_dir" == /* ]] || common_dir="$CF_PRIMARY/$common_dir"
printf 'not a directory\n' >"$common_dir/refs/cleanup-backups"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 1 ]] || fail "pin-fail confirm exited $CF_RC"
[[ "$CF_ERR" == *"failed to pin unmerged tip"* ]] || fail "pin-fail missing diagnostic: $CF_ERR"
[[ "$CF_OUT" != *"Preserved unmerged tip"* ]] || fail "pin-fail reported a pin: $CF_OUT"
[[ -d "$CF_DIRTY" && -d "$CF_DETACHED" ]] || fail "pin-fail removed unmerged worktree"
[[ ! -e "$CF_MERGED" ]] || fail "pin-fail kept merged worktree"
"$REAL_GIT" -C "$CF_PRIMARY" show-ref --verify --quiet refs/heads/unmerged-local || fail "pin-fail deleted unmerged-local"
"$REAL_GIT" -C "$CF_PRIMARY" show-ref --verify --quiet refs/heads/orbit/task-1 || fail "pin-fail deleted orbit/task-1"
"$REAL_GIT" -C "$CF_PRIMARY" show-ref --verify --quiet refs/heads/merged-topic && fail "pin-fail kept merged-topic"

# 9. Worktree changed after discovery (became protected OR switched branch) is
#    kept and reported while other selected worktrees are still removed.
run_changing_after_discovery() {
  local case_id=$1 target=$2
  shift 2
  local shim_dir="$CF_ROOT/shim"
  mkdir -p "$shim_dir"
  local quoted_args="" arg
  for arg in "$@"; do
    quoted_args+=" $(printf '%q' "$arg")"
  done
  cat >"$shim_dir/git" <<SHIM
#!/usr/bin/env bash
if [[ "\${1:-}" == worktree && "\${2:-}" == prune ]]; then
  $(printf '%q' "$REAL_GIT") -C $(printf '%q' "$target")$quoted_args >&2 || exit 99
fi
exec $(printf '%q' "$REAL_GIT") "\$@"
SHIM
  chmod +x "$shim_dir/git"
  CF_RC=0
  (
    cd "$CF_INVOKING" &&
      PATH="$shim_dir:$PATH" TMPDIR="$CF_TMP" "$SCRIPT" --confirm >"$CF_ROOT/stdout" 2>"$CF_ROOT/stderr" </dev/null
  ) || CF_RC=$?
  CF_OUT="$(cat "$CF_ROOT/stdout")"
  CF_ERR="$(cat "$CF_ROOT/stderr")"
}

setup_canon_fixture changed-protected
run_changing_after_discovery changed-protected "$CF_MERGED" checkout -q --ignore-other-worktrees agent-main
[[ "$CF_RC" -eq 1 ]] || fail "changed-protected exited $CF_RC: $CF_ERR"
[[ "$CF_ERR" == *"changed since discovery"* && "$CF_ERR" == *"protected branch"* && "$CF_ERR" == *"wt-merged"* ]] ||
  fail "changed-protected diagnostic missing: $CF_ERR"
[[ -d "$CF_MERGED" ]] || fail "changed-protected removed wt-merged"
cf_listing="$("$REAL_GIT" -C "$CF_PRIMARY" worktree list --porcelain)"
[[ "$cf_listing" == *"worktree $CF_MERGED"* ]] || fail "changed-protected wt-merged lost registration"
[[ "$("$REAL_GIT" -C "$CF_MERGED" symbolic-ref HEAD)" == "refs/heads/agent-main" ]] ||
  fail "changed-protected wt-merged not on agent-main"
"$REAL_GIT" -C "$CF_PRIMARY" show-ref --verify --quiet refs/heads/agent-main ||
  fail "changed-protected deleted agent-main"
[[ ! -e "$CF_DETACHED" ]] || fail "changed-protected kept other selected worktree"

setup_canon_fixture changed-branch
run_changing_after_discovery changed-branch "$CF_MERGED" checkout -q --detach
[[ "$CF_RC" -eq 1 ]] || fail "changed-branch exited $CF_RC: $CF_ERR"
[[ "$CF_ERR" == *"changed since discovery"* && "$CF_ERR" == *"branch changed from merged-topic to detached"* ]] ||
  fail "changed-branch diagnostic missing: $CF_ERR"
[[ -d "$CF_MERGED" ]] || fail "changed-branch removed wt-merged"
[[ ! -e "$CF_DETACHED" ]] || fail "changed-branch kept other selected worktree"

# 10. Untracked symlink to directory keeps dirty worktree; untracked symlink to
#     file is saved and restored as a symlink.
setup_canon_fixture symlink-dir
"$REAL_GIT" -C "$CF_DIRTY" reset --hard -q HEAD
rm -f "$CF_DIRTY/untracked.txt"
printf 'v2 uncommitted\n' >"$CF_DIRTY/tracked.txt"
mkdir -p "$CF_DIRTY/sub"
printf 'in sub\n' >"$CF_DIRTY/sub/f.txt"
ln -s sub "$CF_DIRTY/dir_link"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 1 ]] || fail "symlink-dir exited $CF_RC: $CF_ERR"
[[ "$CF_ERR" == *"dir_link"* ]] || fail "symlink-dir stderr omitted dir_link: $CF_ERR"
[[ -d "$CF_DIRTY" ]] || fail "symlink-dir removed dirty worktree"
[[ "$(readlink "$CF_DIRTY/dir_link")" == "sub" ]] || fail "symlink-dir altered symlink"
[[ "$(cat "$CF_DIRTY/tracked.txt")" == "v2 uncommitted" ]] || fail "symlink-dir altered tracked.txt"
[[ ! -e "$CF_MERGED" && ! -e "$CF_DETACHED" ]] || fail "symlink-dir kept other worktrees"

setup_canon_fixture symlink-file
"$REAL_GIT" -C "$CF_DIRTY" reset --hard -q HEAD
rm -f "$CF_DIRTY/untracked.txt"
printf 'v2 uncommitted\n' >"$CF_DIRTY/tracked.txt"
ln -s tracked.txt "$CF_DIRTY/file_link"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "symlink-file exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_DIRTY" ]] || fail "symlink-file kept dirty worktree"
patch_path="$(reported_path_for "$CF_OUT" "Saved dirty worktree patch: " "wt-dirty")"
base="$(reported_base_for "$CF_OUT" "Saved dirty worktree patch: " "wt-dirty")"
verify_wt="$(restore_detached verify-file-symlink "$base")"
"$REAL_GIT" -C "$verify_wt" apply "$patch_path"
[[ "$(readlink "$verify_wt/file_link")" == "tracked.txt" ]] || fail "symlink-file lost symlink target"
[[ "$(cat "$verify_wt/tracked.txt")" == "v2 uncommitted" ]] || fail "symlink-file lost tracked.txt"

# 11. Ignored files are marked, saved and restored, while CACHEDIR.TAG build
#     output is named and left out.
setup_canon_fixture ignored-save
printf '*.local\n-odd\ntarget/\nbuilt/\n' >"$CF_PRIMARY/.git/info/exclude"
mkdir -p "$CF_MERGED/target/debug"
printf 'Signature: 8a477f597d28d172789f06886806bc55\n' >"$CF_MERGED/target/CACHEDIR.TAG"
printf 'rebuildable\n' >"$CF_MERGED/target/debug/out"
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "ignored build-only dry run exited $CF_RC: $CF_ERR"
line_merged="$(printf '%s\n' "$CF_OUT" | grep 'wt-merged' || true)"
[[ "$line_merged" == *"[clean]"* ]] || fail "build output alone was not [clean]: $line_merged"

printf 'secret\n' >"$CF_MERGED/.env.local"
mkdir -p "$CF_MERGED/notes" "$CF_MERGED/sub/target" "$CF_MERGED/built"
nl_ignored="notes/deep file${nl}name.local"
printf 'nested\n' >"$CF_MERGED/$nl_ignored"
printf 'a name like an option\n' >"$CF_MERGED/-odd"
printf 'no tag\n' >"$CF_MERGED/sub/target/data"
printf 'Signature: another\n' >"$CF_MERGED/built/CACHEDIR.TAG"
printf 'beside an edit\n' >"$CF_DIRTY/beside.local"

run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "ignored dry run exited $CF_RC: $CF_ERR"
line_merged="$(printf '%s\n' "$CF_OUT" | grep 'wt-merged' || true)"
[[ "$line_merged" == *"[IGNORED]"* ]] || fail "wt-merged not marked [IGNORED]: $line_merged"
line_dirty="$(printf '%s\n' "$CF_OUT" | grep 'wt-dirty' || true)"
[[ "$line_dirty" == *"DIRTY, IGNORED"* ]] || fail "wt-dirty not marked DIRTY, IGNORED: $line_dirty"
[[ -z "$(ls -A "$CF_TMP")" ]] || fail "ignored dry run wrote under TMPDIR"

run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "ignored confirm exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_MERGED" && ! -e "$CF_DIRTY" ]] || fail "ignored confirm kept worktree"
printf '%s\n' "$CF_OUT" | grep -Fxq "Not saving build output: $CF_MERGED/target" ||
  fail "missing build-output notice: $CF_OUT"

restored="$CF_ROOT/restored"
mkdir -p "$restored"
for hint in wt-merged wt-dirty; do
  archive="$(reported_path_for "$CF_OUT" "Saved ignored files: " "$hint")"
  tar -xf "$archive" -C "$restored" || fail "tar -xf failed for $hint ($archive)"
done
[[ "$(cat "$restored/.env.local")" == "secret" ]] || fail "restored .env.local mismatch"
[[ "$(cat "$restored/$nl_ignored")" == "nested" ]] || fail "restored newline ignored file mismatch"
[[ "$(cat "$restored/-odd")" == "a name like an option" ]] || fail "restored -odd mismatch"
[[ "$(cat "$restored/sub/target/data")" == "no tag" ]] || fail "restored sub/target/data mismatch"
[[ "$(cat "$restored/built/CACHEDIR.TAG")" == "Signature: another" ]] || fail "restored wrong-sig tag mismatch"
[[ "$(cat "$restored/beside.local")" == "beside an edit" ]] || fail "restored beside.local mismatch"
[[ ! -e "$restored/target" ]] || fail "tagged build output target/ was saved"

# 12. Worktree is kept when ignored files cannot be saved (size limit or
#     unreadable file), while savable worktrees are still removed.
setup_canon_fixture ignored-unsavable
printf '*.local\n' >"$CF_PRIMARY/.git/info/exclude"
head -c 20000 /dev/zero | tr '\0' 'x' >"$CF_MERGED/large.local"
printf 'mine\n' >"$CF_DETACHED/unreadable.local"
chmod 000 "$CF_DETACHED/unreadable.local"

CF_RC=0
(
  cd "$CF_INVOKING" &&
    TMPDIR="$CF_TMP" CLEANUP_BRANCHES_IGNORED_MAX_BYTES=15000 \
      "$SCRIPT" --confirm >"$CF_ROOT/stdout" 2>"$CF_ROOT/stderr" </dev/null
) || CF_RC=$?
CF_OUT="$(cat "$CF_ROOT/stdout")"
CF_ERR="$(cat "$CF_ROOT/stderr")"
[[ "$CF_RC" -eq 1 ]] || fail "ignored-unsavable exited $CF_RC: $CF_ERR"
[[ "$CF_ERR" == *"the .ignored.tar holds over 15000 bytes"* ]] ||
  fail "missing size-limit diagnostic: $CF_ERR"
[[ "$CF_ERR" == *"failed to save ignored files; keeping worktree: $CF_MERGED"* ]] ||
  fail "missing keep diagnostic for oversized worktree: $CF_ERR"
[[ -f "$CF_MERGED/large.local" ]] || fail "oversized ignored worktree was removed"
if [[ "$(id -u)" -ne 0 ]]; then
  [[ "$CF_ERR" == *"failed to save ignored files; keeping worktree: $CF_DETACHED"* ]] ||
    fail "missing keep diagnostic for unreadable ignored file: $CF_ERR"
  [[ -e "$CF_DETACHED/unreadable.local" ]] || fail "unreadable ignored worktree was removed"
fi
chmod 644 "$CF_DETACHED/unreadable.local" 2>/dev/null || true
[[ ! -e "$CF_DIRTY" ]] || fail "savable worktree was kept beside unsavable ignored worktrees"
[[ "$CF_OUT" != *"Saved ignored files"* ]] || fail "reported saved ignored files on failure: $CF_OUT"

# 13. An edit that skip-worktree or assume-unchanged hides from status keeps its
#     worktree; after the reported commands, the edit is saved and restorable.
setup_canon_fixture hidden-edits
"$REAL_GIT" -C "$CF_MERGED" update-index --skip-worktree README.md
"$REAL_GIT" -C "$CF_DETACHED" update-index --assume-unchanged README.md
printf 'skip edit\n' >"$CF_MERGED/README.md"
printf 'assume edit\n' >"$CF_DETACHED/README.md"
[[ -z "$("$REAL_GIT" -C "$CF_MERGED" status --porcelain)" ]] || fail "skip-worktree edit is visible"
run_canon_cleanup "$CF_INVOKING"
[[ "$CF_RC" -eq 0 ]] || fail "hidden dry run exited $CF_RC: $CF_ERR"
for name in wt-merged wt-detached; do
  line="$(printf '%s\n' "$CF_OUT" | grep "$name" || true)"
  [[ "$line" == *"HIDDEN_EDITS"* && "$line" != *"clean"* ]] ||
    fail "hidden edit not marked for $name: $line"
done
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 1 ]] || fail "hidden confirm exited $CF_RC: $CF_ERR"
[[ "$CF_ERR" == *"$CF_MERGED/README.md"* && "$CF_ERR" == *"$CF_DETACHED/README.md"* ]] ||
  fail "hidden edits not named: $CF_ERR"
[[ "$(cat "$CF_MERGED/README.md")" == "skip edit" ]] || fail "lost the skip-worktree edit"
[[ "$(cat "$CF_DETACHED/README.md")" == "assume edit" ]] || fail "lost the assume-unchanged edit"
[[ ! -e "$CF_DIRTY" ]] || fail "other worktree kept beside hidden edits"
"$REAL_GIT" -C "$CF_MERGED" update-index --no-skip-worktree README.md
"$REAL_GIT" -C "$CF_DETACHED" update-index --no-assume-unchanged README.md
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "unhidden confirm exited $CF_RC: $CF_ERR"
for hint in wt-merged wt-detached; do
  patch_path="$(reported_path_for "$CF_OUT" "Saved dirty worktree patch: " "$hint")"
  base="$(reported_base_for "$CF_OUT" "Saved dirty worktree patch: " "$hint")"
  verify_wt="$(restore_detached "verify-hidden-$hint" "$base")"
  "$REAL_GIT" -C "$verify_wt" apply "$patch_path"
  [[ "$(cat "$verify_wt/README.md")" == *" edit" ]] || fail "patch lost the edit of $hint"
done

# Marked files that match the index, and absent skip-worktree files (by hand or
# by a sparse checkout), are not edits.
setup_canon_fixture hidden-none
"$REAL_GIT" -C "$CF_MERGED" update-index --skip-worktree README.md
"$REAL_GIT" -C "$CF_MERGED" update-index --assume-unchanged agent.txt
rm "$CF_MERGED/README.md"
"$REAL_GIT" -C "$CF_DETACHED" sparse-checkout set --no-cone /detach.txt
[[ ! -e "$CF_DETACHED/agent.txt" ]] || fail "sparse checkout kept agent.txt"
run_canon_cleanup "$CF_INVOKING"
line="$(printf '%s\n' "$CF_OUT" | grep 'wt-merged' || true)"
[[ "$line" == *"[clean]"* ]] || fail "unedited marked files not [clean]: $line"
line="$(printf '%s\n' "$CF_OUT" | grep 'wt-detached' || true)"
[[ "$line" == *"[UNMERGED]"* ]] || fail "sparse checkout reported as edited: $line"
run_canon_cleanup "$CF_INVOKING" --confirm
[[ "$CF_RC" -eq 0 ]] || fail "hidden-none confirm exited $CF_RC: $CF_ERR"
[[ ! -e "$CF_MERGED" && ! -e "$CF_DETACHED" ]] || fail "hidden-none kept a worktree"

# A marked symlink or executable counts by its target and mode, and a marked
# file that was deleted without skip-worktree is an edit.
for change in none target mode delete; do
  setup_canon_fixture "marked-$change"
  printf '#!/bin/sh\n' >"$CF_MERGED/run.sh"
  chmod +x "$CF_MERGED/run.sh"
  ln -s README.md "$CF_MERGED/link"
  "$REAL_GIT" -C "$CF_MERGED" add run.sh link
  "$REAL_GIT" -C "$CF_MERGED" commit -q -m "script and link"
  "$REAL_GIT" -C "$CF_MERGED" update-index --assume-unchanged run.sh link
  case "$change" in
    target) ln -sfn agent.txt "$CF_MERGED/link" ;;
    mode) chmod -x "$CF_MERGED/run.sh" ;;
    delete) rm "$CF_MERGED/run.sh" ;;
  esac
  run_canon_cleanup "$CF_INVOKING"
  line="$(printf '%s\n' "$CF_OUT" | grep 'wt-merged' || true)"
  if [[ "$change" == none ]]; then
    [[ "$line" != *"HIDDEN_EDITS"* ]] || fail "unchanged link and script reported: $line"
  else
    [[ "$line" == *"HIDDEN_EDITS"* ]] || fail "hidden $change change not reported: $line"
  fi
done

# 14. Makefile wires cleanup-branches safely and documents ignored files in help.
MKCHECK="$TMP/mkcheck"
mkdir -p "$MKCHECK/scripts/dev"
cp "$ROOT/Makefile" "$MKCHECK/Makefile"
cp "$SCRIPT" "$MKCHECK/scripts/dev/cleanup-branches.sh"
printf 'stray file\n' >"$MKCHECK/cleanup-branches"

# Isolate from any enclosing `make` (e.g. `make ci-fast`), which otherwise sets
# MAKELEVEL/MAKEFLAGS and makes GNU Make print Entering/Leaving directory lines.
run_fixture_make() {
  (cd "$MKCHECK" && env -u MAKELEVEL -u MAKEFLAGS -u MFLAGS make "$@")
}

help_out="$(run_fixture_make help 2>&1)"
help_line="$(printf '%s\n' "$help_out" | grep 'make cleanup-branches' || true)"
[[ -n "$help_line" ]] || fail "missing make cleanup-branches in make help: $help_out"
[[ "$help_line" == *"(DESTRUCTIVE)" ]] || fail "make help line does not end with (DESTRUCTIVE): $help_line"
[[ "$help_line" == *"CONFIRM=1"* ]] || fail "make help line missing CONFIRM=1: $help_line"
[[ "$help_line" == *"Orbit drain"* || "$help_line" == *"orbit drain"* ]] ||
  fail "make help line missing Orbit drain warning: $help_line"
[[ "$help_line" == *"ignored files"* ]] || fail "make help line does not mention ignored files: $help_line"

for extra in "" "CONFIRM=0" "CONFIRM=yes"; do
  if [[ -n "$extra" ]]; then
    recipe="$(run_fixture_make -n cleanup-branches "$extra")"
  else
    recipe="$(run_fixture_make -n cleanup-branches)"
  fi
  [[ "$recipe" == "./scripts/dev/cleanup-branches.sh" ]] ||
    fail "unexpected non-confirm make recipe ($extra): $recipe"
done
confirm_recipe="$(run_fixture_make -n cleanup-branches CONFIRM=1)"
[[ "$confirm_recipe" == "./scripts/dev/cleanup-branches.sh --confirm" ]] ||
  fail "unexpected confirm make recipe: $confirm_recipe"

printf 'test-cleanup-branches: ok\n'
