#!/usr/bin/env bash
# Regression fixture for scripts/dev/cleanup-branches.sh. A run without
# `--confirm` lists the targets and changes nothing; `--confirm` removes them
# and first saves a dirty worktree's uncommitted changes as a patch. The script
# must also finish when `git worktree list --porcelain` keeps writing after the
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
trap 'rm -rf "$TMP"' EXIT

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
# Emit the real listing, then 1 MiB of unrecognised lines, so the producer
# outlives any early-exiting reader regardless of scheduling.
if [[ "\${1:-}" == worktree && "\${2:-}" == list && "\${3:-}" == --porcelain ]]; then
  "$REAL_GIT" "\$@"
  head -c 1048576 /dev/zero | tr '\\0' 'x' | fold -w 80
  echo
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

# An unknown argument is refused before anything runs.
status=0
out="$(cd "$TMP/invoking" && PATH="$TMP/bin:$PATH" "$SCRIPT" --bogus 2>&1)" || status=$?
[[ "$status" -eq 2 ]] || fail "unknown argument exited $status: $out"
[[ -d "$TMP/doomed" ]] || fail "worktree removed after an unknown argument"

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

# A listing that fails after prune must stop before any removal or branch deletion.
"$REAL_GIT" -C "$REPO" worktree add -q -b doomed2 "$TMP/doomed2"
status=0
out="$(cd "$TMP/invoking" && FAIL_RELIST_AFTER_PRUNE=1 PATH="$TMP/bin:$PATH" "$SCRIPT" --confirm 2>&1)" || status=$?
[[ "$status" -ne 0 ]] || fail "post-prune listing failure was accepted: $out"
[[ "$out" == *"failed to enumerate worktrees after prune"* ]] || fail "missing post-prune diagnostic: $out"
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
# An unlocked missing checkout beside it is genuinely pruned and must not be reported.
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
[[ "$out" != *"$TMP/pruned"* ]] || fail "genuinely pruned checkout reported as a failure: $out"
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
[[ "$out" != *"$NLPRUNE"* ]] || fail "pruned newline-named checkout reported: $out"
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

printf 'test-cleanup-branches: ok\n'
