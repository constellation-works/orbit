#!/usr/bin/env bash
# Regression fixtures for scripts/dev/cross-revision-check.sh [ORB-11981].
#
# The fixture is a throwaway Git repository with ancient commit dates and a
# different marker per revision, so each guard is proved against the shape of
# the failure that motivated it rather than asserted in prose. No Rust compile:
# the helper is command-agnostic and the probe reports the environment it ran in.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HELPER="$ROOT/scripts/dev/cross-revision-check.sh"
# Physical path: the helper resolves --workdir with `pwd -P`, and macOS
# mktemp hands out /var/folders/... which is a symlink to /private/var/...
TMP="$(cd "$(mktemp -d)" && pwd -P)"
SRC="$TMP/src"
START_EPOCH="$(date +%s)"
PRESERVED_WORK=""

# The read-only-.git case leaves the fixture unwritable; restore it before rm.
cleanup() {
  chmod -R u+w "$TMP" 2>/dev/null || true
  rm -rf "$TMP"
  [[ -z "$PRESERVED_WORK" ]] || rm -rf -- "$PRESERVED_WORK"
}
trap cleanup EXIT

# 2020-01-01: far enough back that a preserved archive mtime is unmistakable.
ARCHIVE_EPOCH=1577836800
ARCHIVE_DATE="@$ARCHIVE_EPOCH +0000"

fail() {
  printf 'test-cross-revision-check: FAIL: %s\n' "$*" >&2
  exit 1
}

assert_eq() {
  local got="$1" want="$2" msg="$3"
  [[ "$got" == "$want" ]] || fail "$msg: got '$got' want '$want'"
}

assert_contains() {
  local file="$1" needle="$2" msg="$3"
  grep -Fq -- "$needle" "$file" || fail "$msg: '$needle' not found in $file"
}

assert_absent() {
  local file="$1" needle="$2" msg="$3"
  grep -Fq -- "$needle" "$file" && fail "$msg: '$needle' unexpectedly found in $file"
  return 0
}

file_mtime() {
  if stat -c '%Y' "$1" >/dev/null 2>&1; then
    stat -c '%Y' "$1"
  else
    stat -f '%m' "$1"
  fi
}

# Recursive path + mtime listing, used to prove the source checkout is untouched.
snapshot() {
  local root="$1" path
  (
    cd "$root"
    find . -print | sort | while IFS= read -r path; do
      printf '%s %s\n' "$path" "$(file_mtime "$path")"
    done
  )
}

# Match the Git routing policy in orbit_common::test_env on each command,
# including init and read-only controls: -C alone cannot override these locators.
fixture_git() {
  env -u GIT_DIR -u GIT_WORK_TREE -u GIT_COMMON_DIR -u GIT_INDEX_FILE \
    -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES git "$@"
}

git_fixture() {
  fixture_git -c user.name=orbit-test -c user.email=orbit-test@example.invalid \
    -c init.defaultBranch=main -C "$SRC" "$@"
}

# --- fixture repository -------------------------------------------------------

mkdir -p "$SRC"
git_fixture init -q

cat >"$SRC/probe.sh" <<'EOF'
#!/bin/sh
# Reports the provenance and environment of the arm that ran it.
printf 'marker=%s\n' "$(cat marker.txt)"
printf 'target=%s\n' "$CARGO_TARGET_DIR"
printf 'cache=%s\n' "${ORBIT_COMPILER_CACHE-unset}"
printf 'wrapper=[%s]\n' "${RUSTC_WRAPPER-unset}"
printf 'build_wrapper=[%s]\n' "${CARGO_BUILD_RUSTC_WRAPPER-unset}"
printf 'incremental=%s\n' "${CARGO_INCREMENTAL-unset}"
printf 'source_mtime=%s\n' "$(stat -c '%Y' marker.txt 2>/dev/null || stat -f '%m' marker.txt)"
# Extracts have no Git repository. Ambient locators must not bypass the helper's
# discovery ceiling and describe the caller's repository as this arm's source.
if git rev-parse --git-dir >/dev/null 2>&1; then
  printf 'unexpected Git repository in extracted source\n' >&2
  exit 1
fi
i=0
while [ "$i" -lt "${PROBE_NOISE_LINES:-0}" ]; do
  printf 'noise %s\n' "$i"
  i=$((i + 1))
done
exit "${PROBE_EXIT:-0}"
EOF
chmod +x "$SRC/probe.sh"

# Prints its own revision's marker and then, unconditionally, the candidate
# marker: the shape of a stale binary or reused fixture leaking a sibling
# revision's identity into an arm's output.
cat >"$SRC/leak.sh" <<'EOF'
#!/bin/sh
printf 'marker=%s\n' "$(cat marker.txt)"
printf 'leaked=MARKER_CANDIDATE\n'
EOF
chmod +x "$SRC/leak.sh"

printf 'MARKER_BASELINE\n' >"$SRC/marker.txt"
printf 'baseline-only\n' >"$SRC/baseline-only.txt"
git_fixture add probe.sh leak.sh marker.txt
git_fixture add baseline-only.txt
GIT_AUTHOR_DATE="$ARCHIVE_DATE" GIT_COMMITTER_DATE="$ARCHIVE_DATE" \
  git_fixture commit -q -m "baseline revision"
BASELINE_SHA="$(git_fixture rev-parse HEAD)"

printf 'MARKER_CANDIDATE\n' >"$SRC/marker.txt"
git_fixture rm -q baseline-only.txt
git_fixture add marker.txt
GIT_AUTHOR_DATE="$ARCHIVE_DATE" GIT_COMMITTER_DATE="$ARCHIVE_DATE" \
  git_fixture commit -q -m "candidate revision"
CANDIDATE_SHA="$(git_fixture rev-parse HEAD)"

run_helper() {
  local out="$1"
  shift
  run_helper_revisions "$out" "$BASELINE_SHA" "$CANDIDATE_SHA" "$@"
}

run_helper_revisions() {
  local out="$1" baseline="$2" candidate="$3"
  shift 3
  local status=0
  "$HELPER" --repo "$SRC" --baseline "$baseline" --candidate "$candidate" \
    "$@" >"$out" 2>&1 || status=$?
  printf '%s' "$status"
}

# --- 0. The fixture really does carry stale archive mtimes --------------------
# Without this control, the mtime-normalization assertion below could pass
# against a fixture that was never stale to begin with.

mkdir -p "$TMP/raw-archive"
git_fixture archive "$BASELINE_SHA" | tar -x -C "$TMP/raw-archive"
assert_eq "$(file_mtime "$TMP/raw-archive/marker.txt")" "$ARCHIVE_EPOCH" \
  "plain git-archive extraction should preserve the ancient commit mtime"

# --- 1. Arm isolation, provenance, mtime normalization, cache opt-out ---------

work="$TMP/work-isolation"
out="$TMP/isolation.out"
status="$(run_helper "$out" --workdir "$work" \
  --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE \
  -- ./probe.sh)"
assert_eq "$status" "0" "matching arms should succeed"

assert_contains "$work/baseline.log" "marker=MARKER_BASELINE" "baseline ran its own source set"
assert_contains "$work/candidate.log" "marker=MARKER_CANDIDATE" "candidate ran its own source set"
assert_absent "$work/baseline.log" "MARKER_CANDIDATE" "baseline must not see the candidate source set"
assert_absent "$work/candidate.log" "MARKER_BASELINE" "candidate must not see the baseline source set"

assert_contains "$work/baseline.log" "target=$work/baseline-target" "baseline uses a private target dir"
assert_contains "$work/candidate.log" "target=$work/candidate-target" "candidate uses a private target dir"
[[ -d "$work/baseline-target" && -d "$work/candidate-target" ]] \
  || fail "each arm should get its own target directory"

for arm in baseline candidate; do
  assert_contains "$work/$arm.log" "cache=0" "$arm must force ORBIT_COMPILER_CACHE=0"
  assert_contains "$work/$arm.log" "wrapper=[]" "$arm must clear RUSTC_WRAPPER"
  assert_contains "$work/$arm.log" "build_wrapper=[]" "$arm must clear CARGO_BUILD_RUSTC_WRAPPER"
  assert_contains "$work/$arm.log" "incremental=0" "$arm must pin CARGO_INCREMENTAL=0"

  arm_mtime="$(sed -n 's/^source_mtime=//p' "$work/$arm.log")"
  [[ -n "$arm_mtime" ]] || fail "$arm probe did not report a source mtime"
  [[ "$arm_mtime" -ge "$START_EPOCH" ]] \
    || fail "$arm source mtime $arm_mtime was not normalized past run start $START_EPOCH"
done

assert_contains "$out" "provenance=ok" "helper should report verified provenance"

# --- 2. Reusing a workdir refreshes trees and targets ------------------------

work="$TMP/work-reuse"
out="$TMP/reuse-first.out"
status="$(run_helper_revisions "$out" "$BASELINE_SHA" "$CANDIDATE_SHA" \
  --workdir "$work" --expect-baseline pass --expect-candidate fail \
  -- sh -c 'touch "$CARGO_TARGET_DIR/stale-target-marker"; test -e baseline-only.txt')"
assert_eq "$status" "0" "the first reused-workdir run should match its revision contents"
[[ -e "$work/baseline/baseline-only.txt" ]] \
  || fail "the baseline revision should contain its baseline-only file"
[[ ! -e "$work/candidate/baseline-only.txt" ]] \
  || fail "the candidate revision should not contain the baseline-only file"

out="$TMP/reuse-second.out"
status="$(run_helper_revisions "$out" "$CANDIDATE_SHA" "$CANDIDATE_SHA" \
  --workdir "$work" \
  -- sh -c 'test ! -e baseline-only.txt && test ! -e "$CARGO_TARGET_DIR/stale-target-marker"')"
assert_eq "$status" "0" "a reused workdir must not retain prior tree or target state"
for arm in baseline candidate; do
  [[ ! -e "$work/$arm/baseline-only.txt" ]] \
    || fail "$arm tree retained a file absent from the current revision"
  [[ ! -e "$work/$arm-target/stale-target-marker" ]] \
    || fail "$arm target retained an artifact from the prior invocation"
done

# --- 2a. An unowned non-directory arm occupant is preserved ------------------
# A regular file or dangling symlink at an arm slot is caller data. The helper
# must refuse before any arm log or producer and leave that entry in place.

for occupant in file dangling; do
  for slot in baseline baseline-target candidate candidate-target; do
    work="$TMP/work-occupant-$occupant-$slot"
    mkdir -p "$work"
    case "$occupant" in
      file) printf 'distinctive-bytes-%s\n' "$slot" >"$work/$slot" ;;
      dangling) ln -s "missing-$slot" "$work/$slot" ;;
    esac
    out="$TMP/occupant-$occupant-$slot.out"
    status="$(run_helper "$out" --workdir "$work" -- ./probe.sh)"
    assert_eq "$status" "1" "a $occupant at $slot must be refused"
    assert_contains "$out" \
      "refusing to remove an unowned arm path; left in place: $work/$slot" \
      "the refusal must name the preserved $slot path"
    assert_absent "$out" "==> " "no arm may run when $slot is an unowned $occupant"
    [[ ! -e "$work/baseline.log" && ! -L "$work/baseline.log" \
      && ! -e "$work/candidate.log" && ! -L "$work/candidate.log" ]] \
      || fail "a refused $occupant at $slot must not write an arm log"
    case "$occupant" in
      file)
        [[ -f "$work/$slot" && ! -L "$work/$slot" ]] \
          || fail "a regular file at $slot must stay a regular file"
        assert_eq "$(cat "$work/$slot")" "distinctive-bytes-$slot" \
          "a regular file at $slot must keep its bytes"
        ;;
      dangling)
        [[ -L "$work/$slot" && ! -e "$work/$slot" ]] \
          || fail "a dangling symlink at $slot must be left in place"
        assert_eq "$(readlink "$work/$slot")" "missing-$slot" \
          "a dangling symlink at $slot must keep its relative target"
        ;;
    esac
    for other in baseline baseline-target candidate candidate-target; do
      [[ "$other" == "$slot" ]] && continue
      [[ ! -e "$work/$other" && ! -L "$work/$other" ]] \
        || fail "refusing $slot must not create $other"
    done
  done
done

# The reported layout pairs both shapes at once: a regular file at one arm and
# a relative dangling symlink at another. Neither may be replaced, and the
# file bytes must survive only at the caller's path.
work="$TMP/work-occupant-combined"
mkdir -p "$work"
printf 'distinctive-baseline-bytes\n' >"$work/baseline"
ln -s "missing-target" "$work/candidate-target"
out="$TMP/occupant-combined.out"
status="$(run_helper "$out" --workdir "$work" -- ./probe.sh)"
assert_eq "$status" "1" "a file and a dangling symlink at arm paths must be refused"
assert_contains "$out" \
  "refusing to remove an unowned arm path; left in place: $work/baseline" \
  "the combined refusal must name the preserved file"
assert_absent "$out" "==> " "no arm may run when an unowned file occupies a slot"
[[ ! -e "$work/baseline.log" && ! -L "$work/baseline.log" \
  && ! -e "$work/candidate.log" && ! -L "$work/candidate.log" ]] \
  || fail "the combined refusal must not write an arm log"
[[ -f "$work/baseline" && ! -L "$work/baseline" ]] \
  || fail "the combined case must leave the caller file in place"
assert_eq "$(cat "$work/baseline")" "distinctive-baseline-bytes" \
  "the combined case must preserve the caller file bytes"
[[ -L "$work/candidate-target" && ! -e "$work/candidate-target" ]] \
  || fail "the combined case must leave the dangling link in place"
assert_eq "$(readlink "$work/candidate-target")" "missing-target" \
  "the combined case must keep the relative dangling link"
entries="$(cd "$work" && find . -mindepth 1 -print | sort)"
assert_eq "$entries" "$(printf './baseline\n./candidate-target')" \
  "the combined refusal must leave only the caller entries"

# --- 2b. An arm writes only a log it owns ------------------------------------
# A reused workdir's earlier logs are replaced, never appended to.

work="$TMP/work-log-retained"
mkdir -p "$work"
printf 'earlier run output\n' >"$work/baseline.log"
printf 'earlier run output\n' >"$work/candidate.log"
out="$TMP/log-retained.out"
status="$(run_helper "$out" --workdir "$work" \
  --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE \
  -- ./probe.sh)"
assert_eq "$status" "0" "a reused workdir with earlier logs should succeed"
for arm in baseline candidate; do
  assert_absent "$work/$arm.log" "earlier run output" "$arm log must be replaced, not appended to"
  [[ -f "$work/$arm.log" && ! -L "$work/$arm.log" ]] || fail "$arm log should be a regular file"
done
assert_contains "$work/baseline.log" "marker=MARKER_BASELINE" "the replaced baseline log holds this run"
assert_contains "$work/candidate.log" "marker=MARKER_CANDIDATE" "the replaced candidate log holds this run"

# A link at either log path is refused before any arm runs, and what it names
# outside the workdir is left exactly as it was.
for kind in symlink dangling hardlink directory; do
  for arm in baseline candidate; do
    work="$TMP/work-log-$kind-$arm"
    outside="$TMP/outside-$kind-$arm"
    mkdir -p "$work"
    printf 'outside sentinel\n' >"$outside"
    case "$kind" in
      symlink) ln -s "$outside" "$work/$arm.log" ;;
      dangling) rm "$outside" && ln -s "$outside" "$work/$arm.log" ;;
      hardlink) ln "$outside" "$work/$arm.log" ;;
      directory) mkdir "$work/$arm.log" ;;
    esac
    out="$TMP/log-$kind-$arm.out"
    status="$(run_helper "$out" --workdir "$work" -- ./probe.sh)"
    assert_eq "$status" "1" "a $kind at the $arm log path must be refused"
    assert_contains "$out" "$work/$arm.log" "the refusal must name the $arm log path"
    assert_absent "$out" "==> " "no arm may run once a $kind log path is refused"
    [[ ! -e "$work/baseline" && ! -e "$work/candidate" ]] \
      || fail "a refused $kind log path must not extract a revision"
    case "$kind" in
      dangling)
        [[ -L "$work/$arm.log" && ! -e "$outside" ]] \
          || fail "a dangling $arm log link must be left alone and its target not created"
        ;;
      directory)
        [[ -d "$work/$arm.log" ]] || fail "a directory at the $arm log path must be left alone"
        ;;
      *)
        assert_eq "$(cat "$outside")" "outside sentinel" "the $kind target must be unchanged"
        [[ -e "$work/$arm.log" || -L "$work/$arm.log" ]] || fail "the $kind must be left in place"
        ;;
    esac
  done
done

# A link placed after the first check, while the baseline arm runs, is refused
# when the candidate arm reaches it.
work="$TMP/work-log-late"
outside="$TMP/outside-late"
printf 'outside sentinel\n' >"$outside"
out="$TMP/log-late.out"
status="$(
  export LATE_LINK_TARGET="$outside"
  run_helper "$out" --workdir "$work" \
    -- sh -c '[ -e ../candidate.log ] || [ -L ../candidate.log ] || ln -s "$LATE_LINK_TARGET" ../candidate.log'
)"
assert_eq "$status" "1" "a link placed at the candidate log path mid-run must be refused"
assert_contains "$out" "refusing to write an arm log through a symlink: $work/candidate.log" \
  "the late refusal must name the candidate log"
assert_eq "$(cat "$outside")" "outside sentinel" "the late link target must be unchanged"
[[ -f "$work/baseline.log" && ! -L "$work/baseline.log" ]] || fail "the baseline log should remain as evidence"

# --- 3. A failing producer stays a failure behind bounded output -------------

work="$TMP/work-exit"
out="$TMP/exit.out"
status="$(
  export PROBE_EXIT=7 PROBE_NOISE_LINES=200
  run_helper "$out" --workdir "$work" --tail 40 \
    --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE \
    -- ./probe.sh
)"
assert_eq "$status" "1" "a failing producer must fail the helper by default"
assert_contains "$out" "exit_code=7" "the producer exit code must survive the bounded display"
assert_contains "$out" "baseline expected to pass but exited 7" "the helper must name the unmet expectation"

# The bounded tail displays only the trailing noise, yet provenance still holds:
# marker verification reads the full log, and the status came from the producer
# rather than from whatever wrote last.
assert_absent "$out" "marker=MARKER_BASELINE" "tail -40 should have bounded the marker out of the display"
assert_contains "$out" "noise 199" "the bounded display should show the trailing lines"
assert_contains "$out" "provenance=ok" "provenance must be verified against the full log, not the tail"

# The same failing producer is a success only when the operator declared it.
work="$TMP/work-expected-fail"
out="$TMP/expected-fail.out"
status="$(
  export PROBE_EXIT=7
  run_helper "$out" --workdir "$work" --expect-baseline fail --expect-candidate fail -- ./probe.sh
)"
assert_eq "$status" "0" "an explicitly expected failure should pass"

# The regression-proof shape: baseline fails, candidate passes.
work="$TMP/work-ab"
out="$TMP/ab.out"
status=0
"$HELPER" --repo "$SRC" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
  --workdir "$work" --expect-baseline fail --expect-candidate pass \
  -- sh -c 'marker=$(cat marker.txt); echo "marker=$marker"; [ "$marker" = MARKER_CANDIDATE ]' \
  >"$out" 2>&1 || status=$?
assert_eq "$status" "0" "before-fails/after-passes is the regression-proof shape"

# --- 4. Provenance failures are detected, not assumed absent -----------------

work="$TMP/work-missing-marker"
out="$TMP/missing-marker.out"
status="$(run_helper "$out" --workdir "$work" --baseline-marker NOT_IN_ANY_LOG -- ./probe.sh)"
assert_eq "$status" "1" "a missing own marker must fail the run"
assert_contains "$out" "missing its own marker" "the helper should name the missing marker"

work="$TMP/work-contaminated"
out="$TMP/contaminated.out"
status="$(run_helper "$out" --workdir "$work" \
  --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE -- ./leak.sh)"
assert_eq "$status" "1" "a sibling marker in an arm's log must fail the run"
assert_contains "$out" "contains the sibling revision marker" "the helper should name the contamination"
assert_contains "$out" "provenance=contaminated" "the report should mark the arm contaminated"

# With only one marker given, sibling contamination does not apply (usage:
# it applies when both markers are given), so the leaking baseline arm passes.
work="$TMP/work-single-marker"
out="$TMP/single-marker.out"
status="$(run_helper "$out" --workdir "$work" \
  --candidate-marker MARKER_CANDIDATE -- ./leak.sh)"
assert_eq "$status" "0" "a single marker must not trigger sibling contamination"

# --- 5. Read-only Git metadata and an unmodified source checkout -------------

before="$TMP/snapshot-before"
after="$TMP/snapshot-after"
snapshot "$SRC" >"$before"

chmod -R a-w "$SRC/.git"
work="$TMP/work-readonly"
out="$TMP/readonly.out"
readonly_status="$(run_helper "$out" --workdir "$work" \
  --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE -- ./probe.sh)"
chmod -R u+w "$SRC/.git"
assert_eq "$readonly_status" "0" "the helper must work with read-only Git metadata: $(cat "$out")"

snapshot "$SRC" >"$after"
diff -u "$before" "$after" \
  || fail "the helper must not modify the source checkout (including .git mtimes)"
[[ ! -e "$SRC/.git/index.lock" ]] || fail "the helper must not leave a Git index lock behind"

# --- 6. Explicit scratch authority preserves checkout and state boundaries ---

out="$TMP/inside-repo.out"
status="$(run_helper "$out" --workdir "$SRC/scratch" -- ./probe.sh)"
assert_eq "$status" "1" "a workdir inside the source checkout must be refused"
assert_contains "$out" "must live outside the source checkout" "the refusal should explain itself"
[[ ! -e "$SRC/scratch" ]] || fail "a refused workdir must not be created inside the checkout"

out="$TMP/orbit-state.out"
status="$(run_helper "$out" --workdir "$TMP/.orbit/state/scratch" -- ./probe.sh)"
assert_eq "$status" "1" "a workdir inside .orbit must be refused"
assert_contains "$out" "must not be inside Orbit state" "the refusal should name Orbit state"
[[ ! -e "$TMP/.orbit/state/scratch" ]] || fail "a refused state workdir must not be created"

# Model the managed checkout's ancestor layout independently of the caller's
# TMPDIR. Only its explicit .orbit/tmp root is scratch; .orbit/state remains live.
host="$TMP/scratch-host"
managed="$host/.orbit/state/worktrees/managed"
scratch="$managed/.orbit/tmp"
mkdir -p "$scratch" "$managed/.orbit/state" "$SRC/.orbit/tmp" "$SRC/subdir"
fixture_git -c init.defaultBranch=main init -q "$managed"

out="$TMP/authorized-scratch.out"
work="$scratch/explicit"
status="$(
  export ORBIT_SCRATCH_DIR="$scratch" TMPDIR="$scratch"
  run_helper "$out" --workdir "$work" \
    --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE -- ./probe.sh
)"
assert_eq "$status" "0" "explicit scratch beneath managed worktree ancestors must succeed"
assert_contains "$work/baseline.log" "marker=MARKER_BASELINE" "authorized scratch runs the baseline revision"
assert_contains "$work/candidate.log" "marker=MARKER_CANDIDATE" "authorized scratch runs the candidate revision"

out="$TMP/automatic-scratch.out"
status="$(
  export ORBIT_SCRATCH_DIR="$scratch" TMPDIR="$scratch"
  run_helper "$out" --baseline-marker MARKER_BASELINE --candidate-marker MARKER_CANDIDATE -- ./probe.sh
)"
assert_eq "$status" "0" "automatic workdirs must honor the same explicit scratch contract"
auto_work="$(sed -n 's/^  workdir=//p' "$out")"
[[ "$auto_work" == "$scratch/"* && ! -e "$auto_work" ]] \
  || fail "a successful automatic run must use authorized scratch and clean up its workdir"
assert_contains "$out" "marker=MARKER_BASELINE" "automatic scratch runs the baseline revision"
assert_contains "$out" "marker=MARKER_CANDIDATE" "automatic scratch runs the candidate revision"

# Each hostile path must fail before any extract, target, log or directory is
# created. Resolve symlinks and existing '..' components before containment.
ln -s "$managed/.orbit/state" "$scratch/state-link"
ln -s "$SRC" "$scratch/source-link"
ln -s "$managed/.orbit/state" "$managed/state-as-tmp"
mkdir -p "$scratch/.orbit/tmp" "$scratch/.orbit/state"
for refused in \
  "$scratch" \
  "$managed/.orbit/state/refused" \
  "$managed/.orbit/tmp-sibling/refused" \
  "$scratch/state-link/refused" \
  "$scratch/source-link/refused" \
  "$scratch/../state/refused" \
  "$scratch/missing/../../state/refused" \
  "$scratch/.orbit/tmp/refused" \
  "$scratch/.orbit/state/refused"; do
  out="$TMP/refused-scratch.out"
  status="$(
    export ORBIT_SCRATCH_DIR="$scratch"
    run_helper "$out" --workdir "$refused" -- ./probe.sh
  )"
  assert_eq "$status" "1" "scratch authority must not permit $refused"
  [[ ! -e "$managed/.orbit/state/refused" && ! -e "$SRC/refused" \
    && ! -e "$managed/.orbit/tmp-sibling" && ! -e "$scratch/missing" \
    && ! -e "$scratch/.orbit/tmp/refused" && ! -e "$scratch/.orbit/state/refused" \
    && ! -e "$scratch/baseline.log" ]] || fail "a refused path must not create output"
done

for declared in "" "$managed/.orbit/state" "$managed/state-as-tmp" "$scratch/.orbit/tmp" "$SRC/.orbit/tmp"; do
  out="$TMP/refused-authority.out"
  status="$(
    export ORBIT_SCRATCH_DIR="$declared"
    run_helper "$out" --workdir "$scratch/undeclared" -- ./probe.sh
  )"
  assert_eq "$status" "1" "scratch authority must reject an absent, unsafe or unrelated root: $declared"
  [[ ! -e "$scratch/undeclared" ]] || fail "invalid scratch authority must not create output"
done

out="$TMP/source-scratch.out"
status="$(
  export ORBIT_SCRATCH_DIR="$SRC/.orbit/tmp"
  run_helper "$out" --workdir "$SRC/.orbit/tmp/refused" -- ./probe.sh
)"
assert_eq "$status" "1" "explicit scratch authority must not override source-checkout protection"
assert_contains "$out" "must live outside the source checkout" "source refusal takes precedence over scratch authority"
[[ ! -e "$SRC/.orbit/tmp/refused" ]] || fail "declared source scratch must not be written"

out="$TMP/source-subdir.out"
status="$(
  export ORBIT_SCRATCH_DIR="$SRC/.orbit/tmp"
  run_helper "$out" --repo "$SRC/subdir" --workdir "$SRC/.orbit/tmp/refused" -- ./probe.sh
)"
assert_eq "$status" "1" "selecting a source subdirectory must still protect the entire checkout"
assert_contains "$out" "must live outside the source checkout" "source protection resolves the Git root"
[[ ! -e "$SRC/.orbit/tmp/refused" ]] || fail "a source subdirectory must not permit sibling writes"

for temp_root in "$managed/.orbit/state" "$SRC/.orbit/tmp"; do
  out="$TMP/refused-automatic.out"
  before="$TMP/automatic-before"
  after="$TMP/automatic-after"
  snapshot "$temp_root" >"$before"
  status="$(
    export ORBIT_SCRATCH_DIR="$scratch" TMPDIR="$temp_root"
    run_helper "$out" -- ./probe.sh
  )"
  assert_eq "$status" "1" "automatic workdirs must refuse protected TMPDIR: $temp_root"
  snapshot "$temp_root" >"$after"
  diff -u "$before" "$after" || fail "refused automatic workdirs must not mutate their TMPDIR"
done

# A workdir that is an ancestor of the source is fine until an arm's extract or
# target would equal or contain it: those are cleared before each rebuild. Every
# case uses its own disposable clone with uncommitted and untracked data, so a
# regression deletes the clone, not the shared fixture, and is still detected.
make_overlap_clone() {
  local dest="$1"
  mkdir -p "$(dirname "$dest")"
  fixture_git clone -q "$SRC" "$dest"
  printf 'uncommitted\n' >"$dest/untracked.txt"
  printf 'dirty\n' >>"$dest/marker.txt"
}

assert_overlap_refused() {
  local label="$1" work="$2" clone="$3" out="$TMP/overlap.out" snap_before snap_after status
  snap_before="$TMP/overlap-before"
  snap_after="$TMP/overlap-after"
  snapshot "$clone" >"$snap_before"
  status=0
  "$HELPER" --repo "$clone" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
    --workdir "$work" -- sh -c 'touch "$0"' "$TMP/producer-ran" >"$out" 2>&1 || status=$?
  assert_eq "$status" "1" "$label: an arm path overlapping the source must be refused"
  assert_contains "$out" "would clear the source checkout" "$label: the refusal should explain itself"
  assert_absent "$out" "==> " "$label: no arm may run"
  [[ -f "$clone/untracked.txt" && -d "$clone/.git" ]] || fail "$label: the source checkout was damaged"
  snapshot "$clone" >"$snap_after"
  diff -u "$snap_before" "$snap_after" || fail "$label: the source checkout changed"
  [[ ! -e "$work/baseline.log" && ! -e "$work/candidate.log" && ! -e "$TMP/producer-ran" ]] || fail "$label: a refused run must not run or log an arm"
}

for arm in baseline candidate baseline-target candidate-target; do
  # The source is exactly an arm path.
  work="$TMP/overlap-equal-$arm"
  make_overlap_clone "$work/$arm"
  assert_overlap_refused "source equals $arm" "$work" "$work/$arm"

  # The source lives inside an arm path.
  work="$TMP/overlap-inside-$arm"
  make_overlap_clone "$work/$arm/nested/src"
  assert_overlap_refused "source inside $arm" "$work" "$work/$arm/nested/src"
done

# An existing symlink standing in for an arm path is judged by its target.
work="$TMP/overlap-link"
make_overlap_clone "$TMP/overlap-link-source"
mkdir -p "$work"
ln -s "$TMP/overlap-link-source" "$work/candidate-target"
assert_overlap_refused "arm path symlinked to the source" "$work" "$TMP/overlap-link-source"

# The automatic scratch path shares the guard: a TMPDIR that is the source's
# ancestor is fine, because its fresh child never contains the source.
auto_tmp="$TMP/overlap-auto-tmp"
make_overlap_clone "$auto_tmp/src"
out="$TMP/overlap-auto.out"
status=0
TMPDIR="$auto_tmp" "$HELPER" --repo "$auto_tmp/src" --baseline "$BASELINE_SHA" \
  --candidate "$CANDIDATE_SHA" -- ./probe.sh >"$out" 2>&1 || status=$?
assert_eq "$status" "0" "an automatic workdir beneath the source's ancestor must succeed"
[[ -f "$auto_tmp/src/untracked.txt" ]] || fail "the automatic run must leave the source intact"

# An explicit workdir that merely contains the source beside its arm paths is
# allowed, and the source survives the run.
work="$TMP/overlap-ancestor"
make_overlap_clone "$work/src"
out="$TMP/overlap-ancestor.out"
status=0
"$HELPER" --repo "$work/src" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
  --workdir "$work" -- ./probe.sh >"$out" 2>&1 || status=$?
assert_eq "$status" "0" "a workdir that is an ancestor of the source must still be usable"
[[ -f "$work/src/untracked.txt" && -d "$work/src/.git" ]] || fail "the ancestor run must leave the source intact"

# A failed run with an auto-created workdir must retain its logs for diagnosis.
auto_tmp="$TMP/auto-tmp"
mkdir -p "$auto_tmp"
out="$TMP/auto-workdir-failure.out"
status=0
TMPDIR="$auto_tmp" PROBE_EXIT=9 "$HELPER" --repo "$SRC" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
  -- ./probe.sh >"$out" 2>&1 || status=$?
assert_eq "$status" "1" "an unexpected producer failure should fail the helper"
PRESERVED_WORK="$(sed -n 's/^cross-revision-check: logs preserved at //p' "$out")"
[[ -n "$PRESERVED_WORK" && -d "$PRESERVED_WORK" && "$PRESERVED_WORK" == "$auto_tmp/"* ]] \
  || fail "a failed auto-workdir run should preserve its scratch root under TMPDIR"
[[ -f "$PRESERVED_WORK/baseline.log" && -f "$PRESERVED_WORK/candidate.log" ]] \
  || fail "a failed auto-workdir run should preserve both arm logs"

# --- 7. The cache opt-out is a default, not a hard-coded policy --------------

work="$TMP/work-keep-cache"
out="$TMP/keep-cache.out"
status="$(
  export ORBIT_COMPILER_CACHE=inherited RUSTC_WRAPPER=/inherited/wrapper
  run_helper "$out" --workdir "$work" --keep-compiler-cache -- ./probe.sh
)"
assert_eq "$status" "0" "--keep-compiler-cache should still run both arms"
assert_contains "$work/baseline.log" "cache=inherited" "--keep-compiler-cache must not force the opt-out"
assert_contains "$work/baseline.log" "wrapper=[/inherited/wrapper]" "--keep-compiler-cache must keep the wrapper"
assert_contains "$out" "enabled by --keep-compiler-cache" "the report should disclose the opt-in"

# --- 8. Argument handling ----------------------------------------------------

"$HELPER" --help >/dev/null || fail "--help should succeed"

status=0
"$HELPER" --repo "$SRC" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
  >"$TMP/no-command.out" 2>&1 || status=$?
assert_eq "$status" "1" "a missing command must be rejected"
assert_contains "$TMP/no-command.out" "no command given" "the helper should name the missing command"

status=0
"$HELPER" --repo "$SRC" --baseline "$BASELINE_SHA" --candidate no-such-revision \
  -- ./probe.sh >"$TMP/bad-rev.out" 2>&1 || status=$?
assert_eq "$status" "1" "an unresolvable revision must be rejected"
assert_contains "$TMP/bad-rev.out" "cannot resolve revision" "the helper should name the bad revision"

status=0
"$HELPER" --repo "$SRC" --baseline "$BASELINE_SHA" --candidate "$CANDIDATE_SHA" \
  --expect-baseline maybe -- ./probe.sh >"$TMP/bad-expect.out" 2>&1 || status=$?
assert_eq "$status" "1" "an unknown expectation must be rejected"

# Re-run the public fixture boundary with Git authority aimed at an independent
# sentinel. The child runs every ordinary helper case, including managed
# scratch validation, but does not recursively launch this containment check.
if [[ "${1:-}" != "--git-isolation-child" ]]; then
  python3 - "$TMP" "$ROOT/scripts/ci" "${BASH_SOURCE[0]}" <<'PY'
import os
from pathlib import Path
import stat
import sys

sys.path.insert(0, sys.argv[2])
import self_test_hang

root = Path(sys.argv[1]) / "git-isolation"
sentinel = root / "sentinel"
sentinel.mkdir(parents=True)
home = root / "home"
home.mkdir()
temporary = root / "tmp"
temporary.mkdir()
locators = {
    "GIT_DIR": str(sentinel / ".git"),
    "GIT_WORK_TREE": str(sentinel),
    "GIT_COMMON_DIR": str(sentinel / ".git"),
    "GIT_INDEX_FILE": str(sentinel / ".git/index"),
    "GIT_OBJECT_DIRECTORY": str(sentinel / ".git/objects"),
    "GIT_ALTERNATE_OBJECT_DIRECTORIES": str(sentinel / ".git/objects"),
}
environment = {key: value for key, value in os.environ.items() if key not in locators}
environment.update(HOME=str(home), TMPDIR=str(temporary),
                   GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

def sentinel_git(*args):
    return self_test_hang.run(
        ["git", "-C", str(sentinel), "-c", "user.name=sentinel",
         "-c", "user.email=sentinel@example.invalid", *args],
        step="prepare Git isolation sentinel", env=environment,
        check=True, capture_output=True, text=True)

sentinel_git("init", "-q", "-b", "sentinel-main")
(sentinel / "tracked.txt").write_text("committed sentinel\n")
sentinel_git("add", "tracked.txt")
sentinel_git("commit", "-q", "-m", "sentinel baseline")
sentinel_git("tag", "sentinel-tag")
(sentinel / "tracked.txt").write_text("staged sentinel\n")
sentinel_git("add", "tracked.txt")
(sentinel / "tracked.txt").write_text("unstaged sentinel\n")
(sentinel / "untracked.txt").write_text("untracked sentinel\n")

def snapshot_sentinel():
    # Compare bytes and modes of the whole checkout, including HEAD, every ref,
    # the index, config, object database and dirty/untracked worktree contents.
    return {
        str(path.relative_to(sentinel)): (
            stat.S_IMODE(path.lstat().st_mode),
            os.readlink(path) if path.is_symlink()
            else path.read_bytes() if path.is_file() else None)
        for path in sentinel.rglob("*")
    }

failures = []
for case, overrides in [
    ("GIT_DIR", {"GIT_DIR": locators["GIT_DIR"]}),
    ("GIT_COMMON_DIR", {"GIT_COMMON_DIR": locators["GIT_COMMON_DIR"]}),
    ("GIT_WORK_TREE", {"GIT_WORK_TREE": locators["GIT_WORK_TREE"]}),
    ("GIT_INDEX_FILE", {"GIT_INDEX_FILE": locators["GIT_INDEX_FILE"]}),
    ("all Git locators", locators),
]:
    before = snapshot_sentinel()
    result = self_test_hang.run(
        ["bash", str(Path(sys.argv[3]).resolve()), "--git-isolation-child"],
        step=f"cross-revision fixture under {case}",
        env=dict(environment, **overrides), capture_output=True, text=True)
    after = snapshot_sentinel()
    changed = sorted(key for key in before.keys() | after.keys()
                     if before.get(key) != after.get(key))
    print(f"Git isolation ({case}): exit={result.returncode}; changed={changed}", flush=True)
    if result.returncode or changed:
        failures.append(f"{case}: exit={result.returncode}; changed={changed}\n"
                        f"{result.stdout}{result.stderr}")
if failures:
    raise AssertionError("public cross-revision boundary violated Git isolation:\n"
                         + "\n".join(failures))
PY
fi

# An option missing its value names itself instead of exiting silently.
set +e
missing="$("$HELPER" --baseline 2>&1)"
missing_status=$?
set -e
assert_eq "$missing_status" "1" "a missing option value should fail"
[[ "$missing" == *"--baseline requires a value"* ]] || fail "a missing option value should be diagnosed: $missing"

printf 'test-cross-revision-check: ok\n'
