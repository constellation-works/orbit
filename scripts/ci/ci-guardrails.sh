#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

# Keep workflow source reads comfortably below the engine's 256 KiB bound.
workflow_source_cap_bytes=$((256 * 1024))
workflow_source_guard_bytes=$((workflow_source_cap_bytes * 3 / 4))
shopt -s nullglob
workflow_files=("$repo_root"/.github/workflows/*.yml "$repo_root"/.github/workflows/*.yaml)
for workflow in "${workflow_files[@]}"; do
  size=$(wc -c <"$workflow")
  size=${size//[[:space:]]/}
  if ((size > workflow_source_guard_bytes)); then
    relative_path=${workflow#"$repo_root"/}
    echo "ci-guardrails: workflow $relative_path is $size bytes; cap is $workflow_source_cap_bytes bytes (75% guard threshold: $workflow_source_guard_bytes bytes)" >&2
    exit 1
  fi
done

# Modes: the default full run (`make ci`); --fast (`make ci-fast`); the offline
# static checks (`make ci-guards`); and the parts of the split hosted workflow
# (.github/workflows/ci.yml). --checks runs
# formatting, production Clippy, documentation, an Apple-target type-check
# and the supply-chain gate. Hosted CI splits that work with --checks-core
# (everything except the Apple-target type-check) and --checks-apple (only that
# type-check, on its own runner). Check awaits it; local --checks keeps both.
# --guards runs the repository guards and self-tests (the guard pool and the
# exclusive lane) in the CI guardrails job, beside the test build; with
# CI_SELF_TESTS=changed (pull requests) it selects self-tests by their inputs,
# as --fast does. Hosted CI splits that work with --guards-core (everything
# except the QA sweep) and --guards-qa (the QA inventory and selected fixture
# self-test). Both jobs are awaited by Check; local --guards keeps both.
# --guards-core with CI_SELF_TESTS=changed narrows further: it runs only the
# self-tests whose declared inputs (SELF_TEST_INPUTS in self_test_inventory.py)
# match a changed self-test input.
# --test-archive PATH
# runs only the workspace test build and archives its test binaries for the
# parallel nextest shards. --test-partitions PATH proves the shards' count
# partitions of that archive cover every test.
fast=false
static=false
checks=false
apple_check=false
apple_only=false
guards=false
separate_qa=false
qa_only=false
archive=""
partitions=false
usage() {
  echo "usage: ci-guardrails.sh [--fast | --static | --checks | --checks-core | --checks-apple | --guards | --guards-core | --guards-qa | --test-archive PATH | --test-partitions PATH]" >&2
  exit 2
}
case "${1:-}" in
  "") ;;
  --fast) fast=true ;;
  --static) fast=true; static=true ;;
  --checks) checks=true; apple_check=true ;;
  --checks-core) checks=true ;;
  --checks-apple) checks=true; apple_check=true; apple_only=true ;;
  --guards) guards=true ;;
  --guards-core) guards=true; separate_qa=true ;;
  --guards-qa) guards=true; qa_only=true ;;
  --test-archive | --test-partitions)
    [[ -n "${2:-}" ]] || usage
    [[ "$1" == --test-partitions ]] && partitions=true
    archive="$2"
    shift
    ;;
  *) usage ;;
esac
[[ $# -le 1 ]] || usage

# Several guardrail scripts shell out to ripgrep; a missing `rg` degrades
# them silently (empty search results read as "clean" or, worse, as false
# violations). Fail fast instead. [ORB-10021]
if [[ -z "$archive" && "$checks" == false && "$qa_only" == false ]] && ! command -v rg >/dev/null 2>&1; then
  echo "ci-guardrails: ripgrep (rg) is required; install it before running" >&2
  exit 1
fi

# The guardrails below import `tomllib` (Python >= 3.11); stop before any gate
# runs rather than die in a traceback partway through.
"$repo_root/scripts/ci/require-python.sh"

# Retain a compact phase breakdown at the end of both passing and failing
# logs. Individual Cargo output can be omitted from bounded delivery excerpts.
# SECONDS is Bash's portable wall clock (one-second resolution), not a sum of
# overlapping compilation units or testcases.
phase_records=()
failed=0
guard_pool_pid=""
guard_phase_started=0
guard_pool_started=0
guard_pool_finished=""
pool_and_waiting_finished=""
repository_guard_status=0
exclusive_lane_pid=""
exclusive_started=0
exclusive_finished=""
check_chain_pid=""
progress_pid=""
# Keep all runtime output within the checkout, including on macOS.
mkdir -p "$repo_root/.orbit/tmp"
guard_logs="$(mktemp -d "$repo_root/.orbit/tmp/ci-guardrails.XXXXXX")"

# Live progress. Each lane buffers its guards' output and prints it in launch
# order, so a slow early guard would leave the run silent. Progress lines go
# past those buffers to fd 4, the script's own stderr: each guard reports when
# it finishes, and this monitor names the guards still running every
# ORBIT_GUARD_PROGRESS_SECONDS. A guard is running while its output slot has a
# .started file and no .done file.
start_progress_monitor() {
  mkfifo "$guard_logs/progress.stop"
  exec 4>&2 5<>"$guard_logs/progress.stop"
  (
    trap - EXIT
    stop_signal=""
    # The timed read is the timer, so no `sleep` child can outlive the monitor.
    # A parent killed before it could stop the monitor ends the loop too.
    while ! read -r -t "$progress_seconds" stop_signal <&5 && kill -0 $$ 2>/dev/null; do
      running=""
      for slot_started in "$guard_logs"/*.started; do
        [[ -e "${slot_started%.started}.done" ]] || running="$running $(<"$slot_started")"
      done
      if [[ -n "$running" ]]; then
        echo "ci-guardrails-progress: still running:$running" >&4
      fi
    done
  ) >/dev/null &
  progress_pid=$!
}

# Stops the monitor once no lane is left to join, before the last lane's
# buffered output prints.
stop_progress_monitor() {
  if [[ -z "$progress_pid" || -n "$guard_pool_pid$exclusive_lane_pid" ]]; then return 0; fi
  printf 'stop\n' >&5
  wait "$progress_pid" || true
  progress_pid=""
  exec 4>&- 5>&-
}

# Joins the background guard pool: prints its output in launch order and folds
# its status into the first failure. The exit trap joins too, so a failing cargo
# phase cannot leave guard children running after the script exits.
join_guard_pool() {
  local status=0 pool_status
  if [[ -z "$guard_pool_pid" ]]; then return 0; fi
  wait "$guard_pool_pid" || status=$?
  guard_pool_pid=""
  stop_progress_monitor
  cat "$guard_logs/pool.out"
  cat "$guard_logs/pool.err" >&2
  if [[ -f "$guard_logs/pool.phase" ]]; then
    read -r guard_pool_finished pool_status pool_and_waiting_finished <"$guard_logs/pool.phase"
    phase_records+=("guard-pool wall_seconds=$((guard_pool_finished - guard_pool_started)) exit=$pool_status")
  fi
  repository_guard_status=$status
  if [[ "$failed" -eq 0 ]]; then failed="$status"; fi
}

# Joins the exclusive self-test lane: prints its output and folds its status
# into the first failure. It joins after the pool, so a pool failure stays the
# job's exit status.
join_exclusive_lane() {
  local status=0
  if [[ -z "$exclusive_lane_pid" ]]; then return 0; fi
  wait "$exclusive_lane_pid" || status=$?
  exclusive_lane_pid=""
  stop_progress_monitor
  cat "$guard_logs/exclusive.out"
  cat "$guard_logs/exclusive.err" >&2
  if [[ -f "$guard_logs/exclusive.end" ]]; then
    read -r exclusive_finished <"$guard_logs/exclusive.end"
    phase_records+=("exclusive-self-tests wall_seconds=$((exclusive_finished - exclusive_started)) exit=$status")
  fi
  if [[ "$repository_guard_status" -eq 0 ]]; then repository_guard_status=$status; fi
  if [[ "$failed" -eq 0 ]]; then failed="$status"; fi
}

# Joins the background production clippy and documentation chain:
# prints its output, adopts its phase records and folds its status into the
# first failure.
join_check_chain() {
  local status=0 record
  if [[ -z "$check_chain_pid" ]]; then return 0; fi
  wait "$check_chain_pid" || status=$?
  check_chain_pid=""
  cat "$guard_logs/checks.out"
  cat "$guard_logs/checks.err" >&2
  if [[ -f "$guard_logs/checks.phases" ]]; then
    while IFS= read -r record; do
      phase_records+=("$record")
    done <"$guard_logs/checks.phases"
  fi
  if [[ "$failed" -eq 0 ]]; then failed="$status"; fi
}

record_repository_guards() {
  if [[ -z "$pool_and_waiting_finished" ]]; then return 0; fi
  local lanes_finished=$guard_pool_finished completed=$pool_and_waiting_finished
  if [[ -n "$exclusive_finished" ]]; then
    if ((exclusive_finished > lanes_finished)); then lanes_finished=$exclusive_finished; fi
    if ((exclusive_finished > completed)); then completed=$exclusive_finished; fi
  fi
  # Only the waiting self-test can extend the guard window past both lanes.
  phase_records+=("repository-guards wall_seconds=$((completed - guard_phase_started)) exit=$repository_guard_status tail_seconds=$((completed - lanes_finished))")
}

report_phases() {
  local status=$? record
  join_guard_pool
  join_exclusive_lane
  stop_progress_monitor
  join_check_chain
  record_repository_guards
  if ((${#phase_records[@]})); then
    for record in "${phase_records[@]}"; do
      echo "ci-guardrails-phase: $record" >&2
    done
  fi
  python3 -c "import shutil, sys; shutil.rmtree(sys.argv[1])" "$guard_logs"
  exit "$status"
}
trap report_phases EXIT

run_phase() {
  local name="$1" started=$SECONDS status=0
  shift
  "$@" || status=$?
  phase_records+=("$name wall_seconds=$((SECONDS - started)) exit=$status")
  return "$status"
}

export GIT_OPTIONAL_LOCKS=0

# The hosted test-build job: the folded workspace test build, then an archive
# of its test binaries and the `orbit` binary the CLI fixtures execute. The
# shard jobs run nextest from that archive, one count partition each, and the
# Check job (--checks-core) and the Apple target check job (--checks-apple) run
# everything else. Archiving runs under the folded
# build's lint environment, so it does not recompile. Once the job has packed
# the transfer, --test-partitions runs the partition guard over the archive
# that transfer encodes, while the job uploads it; the job waits for the guard
# before the shards start (ci.yml).
# NEXTEST_PARTITIONS (ci.yml) is the count-partition count: the shard jobs
# and the additional partition jobs run every partition; the test-build
# job runs the proof beside the upload.
# A caller that sets only the older NEXTEST_SHARDS gets that many partitions.
#
# CI_TEST_SCOPE is the Change scope job's mode. For `affected:<crate>,...` (a
# pull request; scripts/ci-change-scope.sh) both builds take only those crates
# plus the members `ci-test-affected.py --test-build-packages` adds to keep
# the workspace's dependency features, and record that package list beside
# the archive (PATH.packages). The partition guard then admits empty shards.
# A selection the checkout cannot build falls back to the workspace. The
# shards run only the affected crates' tests (the build set adds feature
# anchors whose tests the change cannot affect), so the guard lists the same
# package filter they pass.
if [[ "$partitions" == true ]]; then
  allow_empty=()
  affected_filter=()
  if [[ -f "$archive.packages" ]]; then
    allow_empty=(--allow-empty)
  fi
  if [[ "${CI_TEST_SCOPE:-}" == affected:* ]]; then
    allow_empty=(--allow-empty)
    crates="${CI_TEST_SCOPE#affected:}"
    affected_filter=(-E "package(${crates//,/) | package(})")
  fi
  # Extract the archive once, inside the checkout, and list every selection
  # from that extraction's metadata, as the shard-1 sandbox gate does. Listing
  # the archive file itself extracted all of it again for each of the
  # NEXTEST_PARTITIONS + 1 listings (5.5 s each hosted). The listings still
  # execute the archive's own test binaries.
  extracted="$guard_logs/nextest-archive"
  mkdir "$extracted"
  run_phase workspace-test-archive-extract cargo nextest list --archive-file "$archive" \
    --workspace-remap "$repo_root" --extract-to "$extracted" >/dev/null
  run_phase workspace-test-partitions \
    "$repo_root/scripts/ci/check-nextest-partitions.py" --shards "${NEXTEST_PARTITIONS:-${NEXTEST_SHARDS:?set NEXTEST_PARTITIONS or NEXTEST_SHARDS}}" \
    ${allow_empty[@]+"${allow_empty[@]}"} -- cargo nextest list \
    --binaries-metadata "$extracted/target/nextest/binaries-metadata.json" \
    --cargo-metadata "$extracted/target/nextest/cargo-metadata.json" \
    --workspace-remap "$repo_root" --target-dir-remap "$extracted/target" \
    ${affected_filter[@]+"${affected_filter[@]}"}
  exit 0
fi
if [[ -n "$archive" ]]; then
  lint="$repo_root/scripts/ci/with-test-build-lint.sh"
  macos_selection=()
  # No --lib: it overrides [lib] test=false and builds empty harnesses.
  # --tests selects library unit tests whose test flag is true.
  read -r -a targets <<<"--workspace --bins --tests"
  rm -f "$archive.packages"
  if [[ "${CI_TEST_SCOPE:-}" == affected:* ]]; then
    build=$(python3 "$repo_root/scripts/ci/ci-test-affected.py" --test-build-packages "${CI_TEST_SCOPE#affected:}") ||
      build=""
    packages="$(sed -n 1p <<<"$build")"
    if [[ -n "$packages" && "$packages" != workspace ]]; then
      read -r -a targets <<<"$(sed -n 2p <<<"$build")"
      macos_selection=(--packages "${packages// /,}")
      printf '%s\n' "$packages" >"$archive.packages"
      echo "ci-guardrails: testing affected crates ${CI_TEST_SCOPE#affected:}; building $packages ($(sed -n 3p <<<"$build"))"
    else
      echo "ci-guardrails: testing every crate; no buildable selection for ${CI_TEST_SCOPE#affected:} ($(sed -n 3p <<<"$build"))"
    fi
  fi
  run_phase workflow-test-list-build "$repo_root/scripts/ci/check-ci-macos.sh" --workspace-build ${macos_selection[@]+"${macos_selection[@]}"}
  # The archive reuses the list build's artifacts. Cargo's fingerprint log
  # prints nothing for a fresh unit and the dirty reason for each rebuilt one,
  # so a lost reuse names its cause in the step log (ORB-20805).
  # This file is local to Test build. The transfer step compresses the
  # same tar stream separately, so favor speed for this intermediate.
  run_phase workspace-test-archive env CARGO_LOG=cargo::core::compiler::fingerprint=info \
    "$lint" cargo nextest archive --locked \
    "${targets[@]}" --zstd-level=-7 --archive-file "$archive"
  exit 0
fi

# Static guards may read Cargo metadata but must never fetch registries.
if [[ "$static" == true ]]; then
  export CARGO_NET_OFFLINE=true
fi

run_self_tests=true
run_dashboard_fixture=false
# Per-self-test selection: when true, only the scripts/-relative self-tests
# listed in selected_self_tests (newline-delimited) run.
select_by_inputs=false
selected_self_tests=""
if [[ "$static" == true ]]; then
  run_self_tests=false
elif [[ "$fast" == true || ("$guards" == true && "${CI_SELF_TESTS:-all}" == changed) ]]; then
  # Compare from the fork point: the merge base of HEAD and the delivery base.
  # Commits that landed on the base after the fork are not this change's inputs.
  # An unresolvable base or no merge base leaves $base empty, which runs every
  # self-test below.
  base=""
  if [[ -n "${CI_TEST_BASE:-}" ]]; then
    delivery_base="$(git rev-parse --verify "${CI_TEST_BASE}^{commit}" 2>/dev/null || true)"
    if [[ -n "$delivery_base" ]]; then
      base="$(git merge-base HEAD "$delivery_base" 2>/dev/null || true)"
    fi
  else
    for branch in refs/remotes/origin/agent-main refs/heads/agent-main; do
      if git rev-parse --verify --quiet "$branch" >/dev/null; then
        base="$(git merge-base HEAD "$branch" 2>/dev/null || true)"
        break
      fi
    done
  fi
  # Include committed, staged, unstaged, deleted and non-ignored untracked
  # inputs, including both sides of moves. A failed query runs every test.
  if [[ -n "$base" ]] &&
    git diff --name-only --no-renames -z "$base" -- >"$guard_logs/paths" &&
    git ls-files --others --exclude-standard -z >>"$guard_logs/paths"; then
    run_self_tests=false
    . "$repo_root/scripts/ci/ci-self-test-inputs.sh"
    : >"$guard_logs/inputs"
    while IFS= read -r -d '' path; do
      if [[ "$path" == scripts/docs/removed-dashboard-labels-allowlist.json && "$separate_qa" == true ]]; then
        # The live core guard needs only its owning fixture for this allowlist.
        # Keep the QA and unsplit routes conservative.
        run_dashboard_fixture=true
      elif [[ "$path" == scripts/test-guards/unit-test-baseline.json && ( "$separate_qa" == true || "$qa_only" == true ) ]]; then
        # Only the always-run unit-test inventory check reads this baseline, and
        # no self-test does, so it selects none. The hosted core and QA routes
        # skip the self-tests for it alone; unsplit --guards stays conservative.
        :
      elif is_self_test_input "$path"; then
        run_self_tests=true
        # Only the hosted core route selects per self-test; it needs every input.
        if [[ "$separate_qa" == false ]]; then break; fi
        printf '%s\0' "$path" >>"$guard_logs/inputs"
      fi
    done <"$guard_logs/paths"
    # The hosted core route runs only the self-tests whose declared inputs
    # match a changed input. A path no declaration claims, an undeclared
    # self-test or a selector failure runs every self-test.
    if [[ "$run_self_tests" == true && "$separate_qa" == true ]]; then
      if selection="$(python3 "$repo_root/scripts/ci/self_test_inventory.py" --select "$guard_logs/inputs")" &&
        [[ -n "$selection" ]]; then
        if [[ "$selection" == all ]]; then
          echo "ci-guardrails: a changed input or a self-test has no input declaration; running all self-tests"
        else
          select_by_inputs=true
          selected_self_tests=$'\n'"$selection"$'\n'
          echo "ci-guardrails: running the self-tests whose declared inputs changed: ${selection//$'\n'/ }"
        fi
      else
        echo "ci-guardrails: cannot select self-tests by declared inputs; running all self-tests" >&2
      fi
    fi
  else
    echo "ci-guardrails: cannot resolve changed inputs; running all self-tests" >&2
  fi
fi

# The guard pool always runs the auto-task body-history generator, which imports
# yaml at load, so every guard mode (fast, static, guards and guards-core) needs
# PyYAML before Cargo or any repository guard starts, whatever the self-test
# selection. --guards-qa keeps this gate too, and the --checks modes run no
# guard pool. The standalone local workflow linter can still warn and skip
# without it.
if [[ "$checks" == false ]]; then
  "$repo_root/scripts/ci/require-python.sh" --yaml
fi

# The same input selection governs both hosted jobs. The QA fixture gets its
# own runner instead of competing with the dependency-direction suite and the
# repository scans. Inventory validation always runs, including on crate-only
# PRs; only its existing fixture self-test is conditional.
if [[ "$qa_only" == true ]]; then
  qa_arguments=(--check)
  if [[ "$run_self_tests" == false ]]; then
    qa_arguments+=(--static)
    echo "ci-guardrails: QA fixture self-test SKIPPED (self-test inputs unchanged)"
  else
    echo "ci-guardrails: running QA inventory and fixture self-test"
  fi
  run_phase qa-guards "$repo_root/scripts/qa/test-qa-full-sweep.py" "${qa_arguments[@]}"
  exit 0
fi

# --fast runs formatting and script guardrails, never the Rust test suite.
# Use `make ci-test-affected` to run complete targets for affected crates.
if [[ "$static" == false && "$guards" == false && "$apple_only" == false ]]; then
  run_phase fmt cargo fmt --all -- --check
fi

# Repository guards and self-tests share one pool. Its width is the build
# budget's cargo job count, the same number Cargo receives, so guard fan-out
# stays inside the host-wide budget. A free slot admits the next guard as soon
# as any running member finishes: a slow early guard must not keep the slots of
# members that have already exited. The pool runs in a background subshell, so
# in full mode the workflow test build below overlaps it; nothing in the pool
# depends on that build, and no pool member takes the Cargo build lock. Each
# guard writes its own output files. The pool still prints those files in
# launch order, and the first failure in that order stays the pool's status.
# bash 3.2 has no `wait -n`, so each member writes its launch index to a fifo
# the lane holds open, and the parent waits only on that exited pid.
pool_width="$("$repo_root/scripts/build-budget.py" --cargo-jobs)"
pids=()
names=()
slots=()
statuses=()
finished=()
# The exclusive lane is a second subshell with copies of these counters, so it
# names its output slots apart from the pool's.
slot_prefix=""
launched=0
collected=0
printed=0
next_slot=0

# One completion fifo per lane. Read-write so the open does not block and a
# writer is not required to be the last closer. macOS bash 3.2 included.
open_done_fifo() {
  local fifo="$guard_logs/${slot_prefix}done.fifo"
  mkfifo "$fifo"
  exec 3<>"$fifo"
}

# Waits for one guard, prints its output and folds its status into the first
# failure. Arguments: pid, output slot, name. Used for the waiting guard,
# which is not a pool member.
reap_guard() {
  local status=0
  wait "$1" || status=$?
  cat "$guard_logs/$2.out"
  if [[ "$status" -ne 0 && -s "$guard_logs/$2.out" ]]; then
    cat "$guard_logs/$2.out" >&2
    printf '\n' >&2
  fi
  cat "$guard_logs/$2.err" >&2
  if [[ "$status" -ne 0 ]]; then
    echo "ci-guardrails: FAILED $3 (exit $status)" >&2
    # Preserve the first failure's exit status for existing callers.
    if [[ "$failed" -eq 0 ]]; then failed="$status"; fi
  fi
}

# Seconds the parent waits on the completion fifo before it checks whether a
# launched guard died without signaling. A long guard never times out: while
# every unfinished guard is alive the parent keeps waiting.
done_wait_seconds="${ORBIT_GUARD_POOL_WAIT_SECONDS:-30}"
if [[ ! "$done_wait_seconds" =~ ^[1-9][0-9]*$ ]]; then
  echo "ci-guardrails: ORBIT_GUARD_POOL_WAIT_SECONDS must be a positive integer: $done_wait_seconds" >&2
  exit 1
fi

# Seconds between the monitor's lines naming the guards still running.
progress_seconds="${ORBIT_GUARD_PROGRESS_SECONDS:-30}"
if [[ ! "$progress_seconds" =~ ^[1-9][0-9]*$ ]]; then
  echo "ci-guardrails: ORBIT_GUARD_PROGRESS_SECONDS must be a positive integer: $progress_seconds" >&2
  exit 1
fi

# Records one finished pool member. Arguments: launch index, status.
record_finished_guard() {
  statuses[$1]=$2
  finished[$1]=1
  collected=$((collected + 1))
}

# Reaps the first launched, unfinished guard whose process has exited and
# returns 0, returns 1 when every one is alive, or returns 2 when a completion
# was pending, leaving its launch index in pending_index. Check the fifo after
# observing death: a member can signal and exit between the caller's timeout
# and this check. The probe is a short positive timed read of one byte: bash 3.2
# treats `read -t 0` as an untimed blocking read, which would hang on an empty
# fifo or consume a completion.
pending_index=""
# Completion signals are read one byte at a time. A timed `read -r -t` that
# times out mid-line consumes its partial input from the fifo: Bash 4.0+ saves
# that input in the variable and returns >128, but Bash 3.2 returns 1 and
# discards it, so the next read would see only the remainder. A timed one-byte
# read consumes nothing when it times out, on either version. Bytes already
# received stay in completion_prefix until the newline arrives.
completion_prefix=""
signal_byte=""
signal_index=""

# Reads one byte of a completion signal into signal_byte, waiting at most $1
# seconds. Returns the read's status: 0 for a byte, where an empty byte is the
# newline that ends the signal, or the timeout status, 1 on Bash 3.2 and >128 on
# Bash 4.0+.
read_signal_byte() {
  signal_byte=""
  IFS= read -r -n 1 -t "$1" signal_byte <&3
}

# Reads one completion signal, waiting at most $1 seconds for each byte. Bytes
# already received stay in completion_prefix across a timeout, so the next call
# resumes the same signal. Returns 0 with the launch index in signal_index at the
# newline, or 1 on timeout. The fifo is held open read-write, so status 1 is
# never EOF here. Any other status means the fifo broke.
read_completion_signal() {
  local read_status
  while true; do
    read_status=0
    read_signal_byte "$1" || read_status=$?
    if [[ "$read_status" -eq 0 ]]; then
      if [[ -z "$signal_byte" ]]; then
        signal_index="$completion_prefix"
        completion_prefix=""
        return 0
      fi
      completion_prefix="${completion_prefix}${signal_byte}"
    elif [[ "$read_status" -eq 1 || "$read_status" -gt 128 ]]; then
      return 1
    else
      echo "ci-guardrails: guard pool lost a completion signal" >&2
      exit 1
    fi
  done
}

reap_unsignaled_guard() {
  local index status
  for ((index = 0; index < launched; index++)); do
    if [[ -n "${finished[$index]}" ]] || kill -0 "${pids[$index]}" 2>/dev/null; then
      continue
    fi
    if read_completion_signal 1; then
      pending_index="$signal_index"
      return 2
    fi
    # Timeout: no completion arrived, so the member is lost. Any partial signal
    # stays in completion_prefix.
    status=0
    wait "${pids[$index]}" || status=$?
    # A member that exits 0 without signaling is still a lost guard.
    if [[ "$status" -eq 0 ]]; then status=1; fi
    printf 'ci-guardrails: %s exited without signaling completion (exit %s)\n' \
      "${names[$index]}" "$status" >>"$guard_logs/${slots[$index]}.err"
    : >"$guard_logs/${slots[$index]}.done"
    echo "ci-guardrails-progress: ${names[$index]} exited without signaling completion" >&4
    record_finished_guard "$index" "$status"
    return 0
  done
  return 1
}

# Blocks until one pool member reports that it has finished, then reaps that
# pid. The signal is the member's launch index, written just before it exits.
# The fifo is held read-write, so it never reaches EOF: each wait is bounded,
# and a timeout looks for members that exited without signaling.
collect_finished_guard() {
  local index="" status=0 read_status
  while true; do
    if read_completion_signal "$done_wait_seconds"; then
      index="$signal_index"
      break
    fi
    # Timeout: a partial signal stays in completion_prefix. A member that
    # signaled and exited just now left its index in the fifo, so take it
    # before judging any dead member lost.
    if read_completion_signal 1; then
      index="$signal_index"
      break
    fi
    read_status=0
    reap_unsignaled_guard || read_status=$?
    if [[ "$read_status" -eq 0 ]]; then
      return 0
    elif [[ "$read_status" -eq 2 ]]; then
      index="$pending_index"
      break
    fi
  done
  if [[ ! "$index" =~ ^[0-9]+$ ]] || ((index >= launched)) || [[ -n "${finished[$index]}" ]]; then
    echo "ci-guardrails: guard pool completion signal is invalid: $index" >&2
    exit 1
  fi
  wait "${pids[$index]}" || status=$?
  record_finished_guard "$index" "$status"
}

# Prints finished guards in launch order and records the first failure in
# that order. Later guards that finished sooner stay buffered.
flush_finished_prefix() {
  local status
  while ((printed < launched)) && [[ -n "${finished[$printed]}" ]]; do
    status="${statuses[$printed]}"
    cat "$guard_logs/${slots[$printed]}.out"
    # Mirror failed stdout before the timing boundary so diagnostics remain
    # attributable when the caller captures stdout and stderr separately.
    if [[ "$status" -ne 0 && -s "$guard_logs/${slots[$printed]}.out" ]]; then
      cat "$guard_logs/${slots[$printed]}.out" >&2
      printf '\n' >&2
    fi
    cat "$guard_logs/${slots[$printed]}.err" >&2
    if [[ "$status" -ne 0 ]]; then
      echo "ci-guardrails: FAILED ${names[$printed]} (exit $status)" >&2
      if [[ "$failed" -eq 0 ]]; then failed="$status"; fi
    fi
    printed=$((printed + 1))
  done
}

drain_pool() {
  while ((collected < launched)); do
    collect_finished_guard
  done
  flush_finished_prefix
}

# Forks one guard into output slot $1 and leaves its pid in started_pid.
# $2 is the launch index, $3 is "true" when the guard must signal the fifo.
# bash's time keyword supplies fractional wall time on Linux and bash 3.2.
start_guard() {
  local slot="$1" index="$2" notify="$3" name="${4##*/}"
  shift 3
  printf '%s\n' "$name" >"$guard_logs/$slot.started"
  (
    started=$SECONDS
    # bash 3.2 drops TIMEFORMAT when errexit aborts a failing timed command,
    # so a guard that exits non-zero would publish no duration line. Suspend
    # errexit only around `time` and return the command status unchanged.
    # The command does not inherit the completion fifo or the progress fds.
    set +e
    (
      exec 3>&- 4>&- 5>&-
      TIMEFORMAT="ci-guardrails: $name %3R s"
      if [[ "$slot_prefix" == exclusive- ]]; then
        time { "$@"; }
      else
        time { run_lowered "$@"; }
      fi
    )
    status=$?
    : >"$guard_logs/$slot.done"
    echo "ci-guardrails-progress: $name finished in $((SECONDS - started)) s" >&4
    if [[ "$notify" == true ]]; then
      printf '%s\n' "$index" >&3
    fi
    exit "$status"
  ) >"$guard_logs/$slot.out" 2>"$guard_logs/$slot.err" &
  started_pid=$!
}

# Starts one pool member in the next output slot.
launch_guard() {
  local index=$launched
  local slot="$slot_prefix$next_slot"
  next_slot=$((next_slot + 1))
  start_guard "$slot" "$index" true "$@"
  pids+=("$started_pid")
  names+=("${1##*/}")
  slots+=("$slot")
  statuses+=("")
  finished+=("")
  launched=$((launched + 1))
}

# A self-test that spends nearly all of its wall time in fixed waits starts
# beside the pool, outside its window, and is reaped after the pool drains.
# Inside the window it would occupy one of the width slots for that whole wait.
waiting_pid=""
waiting_name=""
start_waiting_guard() {
  if skipped "$1"; then return 0; fi
  waiting_name="${1##*/}"
  # Not a pool member: it does not take a slot or write a completion signal.
  start_guard waiting 0 false "$@"
  waiting_pid="$started_pid"
}

reap_waiting_guard() {
  if [[ -z "$waiting_pid" ]]; then return 0; fi
  reap_guard "$waiting_pid" waiting "$waiting_name"
  waiting_pid=""
}

# Self-tests run only when their inputs changed; on the hosted core route, only
# those whose declared inputs changed. The QA sweep's --check is also a live
# CLI/MCP/web inventory check; it must still run for crates-only changes,
# unlike fixture-only self-tests.
skipped() {
  local name="${1##*/}"
  if [[ "$static" == true ]]; then
    case "$name" in
      check-workflow-action-pins.sh | check-desktop-ui.sh | smoke-plugin-install.sh)
        # Network checks, Node behavior tests and scratch installations stay
        # in --fast/full mode, outside the static lane.
        return 0
        ;;
      test-pilot-fixtures.py | test-gitignore-bytecode.py | test-check-source-style-diff.py)
        # Run the offline fixture checks on every handoff. Source style gets
        # only its parser regressions here, without calling rustc or rustfmt.
        return 1
        ;;
      test-*)
        # The one static-lane line covers every other self-test. Do not print
        # one SKIPPED line per suite. The QA inventory is not one of them.
        if [[ "$name" != test-qa-full-sweep.py ]]; then
          return 0
        fi
        ;;
    esac
  fi
  if [[ "$name" == test-ci-fast-guards.py && "$run_dashboard_fixture" == true && "$static" == false ]]; then
    return 1
  fi
  if [[ "$name" == test-* && "$name" != test-qa-full-sweep.py && "$run_self_tests" == false ]]; then
    if [[ "$static" == false ]]; then
      echo "ci-guardrails: SKIPPED $name (self-test inputs unchanged)"
    fi
    return 0
  fi
  if [[ "$name" == test-* && "$name" != test-qa-full-sweep.py && "$select_by_inputs" == true &&
    "$selected_self_tests" != *$'\n'"${1#"$repo_root/scripts/"}"$'\n'* ]]; then
    echo "ci-guardrails: SKIPPED $name (declared inputs unchanged)"
    return 0
  fi
  return 1
}

# Pool member: when every slot is busy, waits until any running member finishes.
run_guard() {
  if skipped "$1"; then return 0; fi
  while ((launched - collected >= pool_width)); do
    collect_finished_guard
  done
  launch_guard "$@"
  flush_finished_prefix
}

# Exclusive self-test: runs in the exclusive lane at normal priority, and is
# drained before the next starts. Use it for suites that assert elapsed time or
# timeouts, measure build-budget admission, or drive a real Cargo target.
run_exclusive_guard() {
  if skipped "$1"; then return 0; fi
  launch_guard "$@"
  drain_pool
}

# Type-checks aarch64-apple-darwin. Host checks never compile
# cfg(target_os = "macos") tests, so a rename of a shared item stays green
# on Linux and fails only the informational macOS job. Plain rustc keeps
# that job's Clippy lints from becoming a required gate. The C compiler is
# a stub (scripts/ci/ci-apple-target-cc.sh): build scripts run, C is not
# compiled, and cargo check does not link. One target: hosted macOS is ARM,
# and no cfg pairs target_os = "macos" with a single target_arch.
run_apple_target_check() {
  CC_aarch64_apple_darwin="$repo_root/scripts/ci/ci-apple-target-cc.sh" \
    run_phase apple-target-check run_lowered env -u RUSTC_WORKSPACE_WRAPPER -u CLIPPY_ARGS \
    cargo check --workspace --lib --bins --tests --target aarch64-apple-darwin
}

# Production clippy, then documentation. Each takes the Cargo build
# lock, so they run in sequence; a failure still reports the later phases, and
# the first failure is the chain's status. The crate-root attributes deny
# clippy::disallowed_methods in production code, so test-only channels stay
# exempt on the folded build; it checks lib and bin targets and writes no
# test binary.
# Doctests are disabled workspace-wide (`[lib] doctest = false`), so there is
# no doctest phase here or on the test-build runner: rustdoc has no runnable
# fence to find (see scripts/docs/check-doctest-fences.sh).
# --checks then runs the Apple-target type-check; --checks-apple runs only that.
run_check_chain() {
  local status=0 next=0
  if [[ "$apple_only" == true ]]; then
    run_apple_target_check || status=$?
    return "$status"
  fi
  run_phase clippy-production run_lowered "$lint" --check \
    cargo check --workspace --lib --bins --message-format=json || status=$?
  next=0
  RUSTDOCFLAGS="-D warnings" run_phase documentation run_lowered "$lint" --check \
    cargo doc --no-deps --workspace --message-format=json || next=$?
  if [[ "$status" -eq 0 ]]; then status="$next"; fi
  if [[ "$apple_check" == true ]]; then
    next=0
    run_apple_target_check || next=$?
    if [[ "$status" -eq 0 ]]; then status="$next"; fi
  fi
  return "$status"
}

# Lower priority at command launch, never by changing a parent process:
# macOS workers can lower their own priority but cannot renice their parent
# inside Seatbelt. Probe idle scheduling without executing the real command,
# so a command failure is never retried under the fallback scheduler. nice -n
# is an increment on both platforms and preserves an already-niced worker.
lowered_command=(nice -n 19)
if chrt --idle 0 true >/dev/null 2>&1; then
  lowered_command=(chrt --idle 0)
fi

# Runs an external command and its descendants at lowered priority. Keep nice
# errors visible if the environment also denies changing one's own priority.
run_lowered() {
  "${lowered_command[@]}" "$@"
}

# Runs the clippy/documentation chain in the background while nextest
# runs. At idle priority it takes only the CPU nextest leaves unused, so the
# workspace suites' elapsed-time and timeout assertions keep the host to
# themselves. None of its commands writes the test binaries nextest executes.
start_check_chain() {
  (
    # The report trap belongs to the parent shell, not to the chain.
    trap - EXIT
    phase_records=()
    status=0
    run_check_chain || status=$?
    printf '%s\n' "${phase_records[@]}" >"$guard_logs/checks.phases"
    exit "$status"
  ) >"$guard_logs/checks.out" 2>"$guard_logs/checks.err" &
  check_chain_pid=$!
}

# Exclusive self-tests run one at a time, at normal priority, in a lane that
# starts after formatting. Each one asserts elapsed time or timeouts, measures
# build-budget admission, or drives a real Cargo target; this includes the
# installer security guard's progressing slow-stream fixture. The rendezvous
# and deadline checks in ci-fast-guards count too. Everything beside them, the
# guard pool and in full mode the workflow test build, starts at lowered
# priority to reduce CPU contention with the suites. The lane joins after the
# pool and before the workspace tests start. Each suite is mostly one process,
# so the lane leaves most of the host to that lowered work.
guard_phase_started=$SECONDS
# docs/standards/check.sh walks the whole checkout in the pool and fails when a
# directory vanishes during the walk, so nothing in either lane may build scratch
# in the checkout. TMPDIR may point there; both lanes get the shared root instead.
if [[ "$checks" == false ]]; then
  guard_tmpdir="$(python3 "$repo_root/scripts/ci/guard_scratch.py")"
  start_progress_monitor
fi
if [[ "$static" == false && "$checks" == false ]]; then
  exclusive_started=$SECONDS
  (
    # Capture completion before the parent joins or replays buffered output.
    trap 'printf "%s\n" "$SECONDS" >"$guard_logs/exclusive.end"' EXIT
    slot_prefix=exclusive-
    export TMPDIR="$guard_tmpdir"
    open_done_fifo
    run_exclusive_guard "$repo_root/scripts/build/test-build-budget.sh"
    run_exclusive_guard "$repo_root/scripts/ci/test-ci-await-jobs.py"
    run_exclusive_guard "$repo_root/scripts/ci/test-ci-fast-guards.py"
    run_exclusive_guard "$repo_root/scripts/rust-style/test-rust-source-order.py"
    run_exclusive_guard "$repo_root/scripts/ci/test-ci-workspace-cache.py"
    run_exclusive_guard "$repo_root/scripts/release/test-installer-security.sh"
    run_exclusive_guard "$repo_root/scripts/ci/test-ci-test-affected.py"
    run_exclusive_guard "$repo_root/scripts/ci/test-ci-lint-affected.py"
    run_exclusive_guard "$repo_root/scripts/codeql/test-codeql-rust-local.py"
    run_exclusive_guard "$repo_root/scripts/build/test-compiler-cache.sh"
    run_exclusive_guard "$repo_root/scripts/build/test-compiler-cache-namespaces.sh"
    exit "$failed"
  ) >"$guard_logs/exclusive.out" 2>"$guard_logs/exclusive.err" &
  exclusive_lane_pid=$!
fi

# A promotion pull request into main (RELEASING.md step 10b) carries a release
# tag's commit whose checks already passed on agent-main. Against main, the
# source-style and removed-identifier guards would judge the whole release as
# one new change, so they take that commit as their own base instead. Every
# other pull request, hotfixes included, keeps CI_TEST_BASE. GitHub sets
# GITHUB_BASE_REF only for pull requests, whose jobs check out the PR head with
# full history and tags.
diff_guard_base="${CI_TEST_BASE:-}"
if [[ "$checks" == false && "${GITHUB_BASE_REF:-}" == main ]] &&
  git merge-base --is-ancestor HEAD refs/remotes/origin/agent-main 2>/dev/null; then
  release_tag_pattern='^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
  while IFS= read -r tag; do
    if [[ "$tag" =~ $release_tag_pattern ]]; then
      diff_guard_base="$(git rev-parse --verify 'HEAD^{commit}')"
      echo "ci-guardrails: this pull request into main promotes $tag; check-source-style-diff.py and check-removed-code-identifiers.py use base $diff_guard_base (the promoted commit), not main"
      break
    fi
  done < <(git tag --points-at HEAD)
fi

if [[ "$checks" == false ]]; then
guard_pool_started=$SECONDS
(
  # Save both the pool boundary and the end of its out-of-pool waiting guard.
  trap 'printf "%s %s %s\n" "${pool_finished:-$SECONDS}" "${pool_status:-$?}" "$SECONDS" >"$guard_logs/pool.phase"' EXIT
  export TMPDIR="$guard_tmpdir"
  open_done_fifo
  # The pilot-fixture, .gitignore and Rust parser checks run below.
  if [[ "$static" == true ]]; then
    echo "ci-guardrails: other self-tests were not run; they run in make ci-fast and full CI"
  fi
  # Beside the exclusive lane, each pool command starts at lowered priority.
  # About 6 s of CPU time across about 63 s of wall time, nearly all of it
  # fixed slow-child and hang delays. The helper's deadlines run on an
  # injected clock. A fixture step is killed after 120 s without output, with
  # each output refreshing that inactivity window; an independent 300 s
  # absolute ceiling also kills a step that keeps writing. Neither deadline
  # is approached by a correct run, so it runs beside the build instead of
  # extending the exclusive suites.
  start_waiting_guard "$repo_root/scripts/ci/test-ci-download-verified.py"
  # Start the longer repository scans first; the pool keeps pool_width running.
  # The dependency-direction self-test set the pool wall on hosted runs
  # (335-505 s, 2026-11-09 cohort) until it ran its cases four at a time; it,
  # the pr-state workflow self-test and the QA sweep remain the longest
  # members, so all launch in the first slots: started late, any tail alone
  # extends the wall past every other awaited job
  # (longest-processing-time-first makespan scheduling). The pr-state
  # self-test launched near the end until the 2026-11-14 profile replayed
  # its start at about 75 s of a 278 s pool wall it alone set.
  run_guard "$repo_root/scripts/architecture/test-check-dependency-direction.py"
  run_guard "$repo_root/scripts/ci/test-pr-state-workflows.py"
  run_guard "$repo_root/scripts/rust-style/check-orphan-modules.sh"
  run_guard "$repo_root/scripts/ci/check-workflow-action-pins.sh"
  # Walks every first-parent revision, so it is among the longest members.
  run_guard "$repo_root/scripts/assets/update-auto-task-body-history.py" --check
  # Its inventory check always runs; its fixture self-test (the non-static
  # --check) only when self-test inputs changed.
  if [[ "$separate_qa" == false ]]; then
    if [[ "$static" == true || "$run_self_tests" == false ]]; then
      run_guard "$repo_root/scripts/qa/test-qa-full-sweep.py" --check --static
    else
      run_guard "$repo_root/scripts/qa/test-qa-full-sweep.py" --check
    fi
  fi
  run_guard "$repo_root/scripts/architecture/check-error-translation.sh"
  run_guard "$repo_root/scripts/rust-style/check-parent-module-imports.py"
  run_guard "$repo_root/scripts/architecture/check-unused-dependencies.py"
  run_guard "$repo_root/scripts/architecture/check-sandbox-test-support.py"
  run_guard "$repo_root/docs/standards/check.sh"
  run_guard "$repo_root/scripts/docs/check-doc-links.py"
  run_guard "$repo_root/scripts/docs/check-design-doc-paths.py"
  run_guard "$repo_root/scripts/docs/test-check-design-doc-paths.py"
  run_guard "$repo_root/scripts/test-guards/unit-test-inventory.py" --check "$repo_root/scripts/test-guards/unit-test-baseline.json"
  run_guard "$repo_root/scripts/docs/check-doctest-fences.sh"
  run_guard "$repo_root/scripts/docs/generate-doc-indexes.sh" --check
  run_guard "$repo_root/scripts/docs/test-generate-doc-indexes.py"
  run_guard "$repo_root/scripts/history/test-agent-corpus.py"
  run_guard "$repo_root/scripts/release/check-installer-pubkey.sh"
  run_guard "$repo_root/scripts/architecture/check-dependency-direction.sh"
  run_guard "$repo_root/scripts/architecture/check-dependency-guard-fixture.py"
  run_guard "$repo_root/scripts/ci/check-self-test-registration.py"
  run_guard "$repo_root/scripts/ci/check-self-test-scratch.py"
  run_guard "$repo_root/scripts/ci/ci-test-affected.py" --check-markdown-readers
  run_guard "$repo_root/scripts/architecture/check-architecture-ratchet.py"
  run_guard "$repo_root/scripts/rust-style/check-rust-module-order.py"
  run_guard "$repo_root/scripts/architecture/check-too-many-arguments.py"
  run_guard "$repo_root/scripts/rust-style/check-rust-source-order.py" --check-baseline
  CI_TEST_BASE="$diff_guard_base" run_guard "$repo_root/scripts/rust-style/check-source-style-diff.py"
  run_guard "$repo_root/scripts/architecture/check-architecture-map.py"
  run_guard "$repo_root/scripts/ci/check-workflow-yaml.py"
  run_guard "$repo_root/scripts/test-guards/check-test-shell-waits.py"
  run_guard "$repo_root/scripts/docs/check-removed-dashboard-labels.py"
  CI_TEST_BASE="$diff_guard_base" run_guard "$repo_root/scripts/docs/check-removed-code-identifiers.py"
  run_guard "$repo_root/scripts/test-guards/check-test-child-runners.py"
  run_guard "$repo_root/scripts/codeql/check-codeql-production-paths.py"
  run_guard "$repo_root/scripts/codeql/check-codeql-extension-schema.py"
  run_guard "$repo_root/scripts/architecture/check-terminal-state-guard.sh"
  run_guard "$repo_root/scripts/architecture/check-durability-syncs.py"
  run_guard "$repo_root/scripts/portability/check-windows-portability.py"
  run_guard "$repo_root/scripts/portability/check-openpty-portability.py"
  run_guard "$repo_root/scripts/portability/check-linux-gated-test-items.py"
  run_guard "$repo_root/scripts/history/check-history-note-size.sh"
  run_guard "$repo_root/scripts/assets/check-instruction-size.py"
  run_guard "$repo_root/scripts/architecture/check-stability.sh"
  run_guard "$repo_root/scripts/architecture/check-artifact-redaction-guardrail.sh"
  run_guard "$repo_root/scripts/architecture/check-web-blocking-handlers.py"
  run_guard "$repo_root/scripts/ci/check-ci-failure-reporting.sh"
  run_guard "$repo_root/scripts/rust-style/check-public-artifact-ids.py"
  run_guard "$repo_root/scripts/release/check-changelog-style.sh"
  run_guard "$repo_root/scripts/docs/check-crate-agent-guides.sh"
  run_guard "$repo_root/scripts/assets/check-embedded-asset-portability.py"
  run_guard "$repo_root/scripts/mcp/check-desktop-ui.sh"
  run_guard "$repo_root/scripts/dashboard/check-dashboard-free-names.py"
  run_guard "$repo_root/scripts/dashboard/check-dashboard-vendor.py"
  run_guard "$repo_root/scripts/dashboard/check-dashboard-css-literals.py"
  run_guard "$repo_root/scripts/dashboard/check-dashboard-last-item-stretch.py"
  run_guard "$repo_root/scripts/plugins/sync-plugin-skills.sh" --check
  run_guard node "$repo_root/plugin/hooks/mod/tests/linkify.mjs"
  run_guard "$repo_root/scripts/plugins/smoke-plugin-install.sh"

  # Fixture self-tests that assert no elapsed time or timeout and touch no real
  # Cargo target. Full CI always runs these; fast mode selects them by inputs.
  # The exclusive suites run in their own lane, above.
  run_guard "$repo_root/scripts/release/test-mcp-registry-publish-workflow.sh"
  run_guard "$repo_root/scripts/rust-style/test-check-parent-module-imports.py"
  run_guard "$repo_root/scripts/architecture/test-check-unused-dependencies.py"
  run_guard "$repo_root/scripts/architecture/test-check-sandbox-test-support.py"
  run_guard "$repo_root/scripts/release/test-release-workflow.py"
  run_guard "$repo_root/scripts/release/test-release-candidate.py"
  run_guard "$repo_root/scripts/pilot-fixtures/test-pilot-fixtures.py"
  run_guard "$repo_root/scripts/release/test-release-promotion.py"
  run_guard "$repo_root/scripts/release/test-release-readiness-adapter.py"
  run_guard "$repo_root/scripts/release/test-release-breaking-changes.py"
  run_guard "$repo_root/scripts/ci/test-website-workflow.py"
  run_guard "$repo_root/scripts/portability/test-windows-portability.py"
  run_guard "$repo_root/scripts/portability/test-openpty-portability.py"
  run_guard "$repo_root/scripts/portability/test-linux-gated-test-items.py"
  run_guard "$repo_root/scripts/dashboard/test-dashboard-free-names.py"
  run_guard "$repo_root/scripts/dashboard/test-refresh-dashboard-vendor.py"
  run_guard "$repo_root/scripts/dashboard/test-check-dashboard-css-literals.py"
  run_guard "$repo_root/scripts/dashboard/test-check-dashboard-last-item-stretch.py"
  run_guard "$repo_root/scripts/architecture/test-check-architecture-map.py"
  run_guard "$repo_root/scripts/test-guards/test-unit-test-inventory.py"
  run_guard "$repo_root/scripts/architecture/test-check-too-many-arguments.py"
  run_guard "$repo_root/scripts/architecture/test-report-runtime-layers.py"
  if [[ "$static" == true ]]; then
    run_guard "$repo_root/scripts/rust-style/test-check-source-style-diff.py" \
      InlineCratePathRules \
      SourceStyleRules.test_lexer_keeps_bang_doc_comments_in_the_module_header \
      SourceStyleRules.test_doc_lines_after_a_foreign_block_stay_attached \
      SourceStyleRules.test_fix_does_not_merge_a_moved_test_mod_into_a_run_with_a_trailing_doc \
      SourceStyleDiffGate.test_method_chain_after_a_multiline_const_initializer_is_not_an_item \
      SourceStyleDiffGate.test_operator_after_a_const_block_is_part_of_the_initializer \
      SourceStyleDiffGate.test_nested_macro_rules_exemption_works_in_gate \
      SourceStyleDiffGate.test_sibling_nested_macro_rules_exemption_works_in_gate \
      SourceStyleDiffGate.test_contextual_and_primitive_nested_macro_rules_exemption_works_in_gate
  else
    run_guard "$repo_root/scripts/rust-style/test-check-source-style-diff.py"
  fi
  run_guard "$repo_root/scripts/rust-style/test-fix-super-super.py"
  run_guard "$repo_root/scripts/rust-style/test-fix-impl-order.py"
  run_guard "$repo_root/scripts/codeql/test-codeql-extension-schema.py"
  run_guard "$repo_root/scripts/codeql/test-codeql-production-paths.py"
  run_guard "$repo_root/scripts/assets/test-auto-task-body-history.py"
  run_guard "$repo_root/scripts/assets/test-check-instruction-size.py"
  run_guard "$repo_root/scripts/plugins/test-validate-codex-plugin.sh"
  run_guard "$repo_root/scripts/plugins/test-validate-agent-plugin.sh"
  run_guard "$repo_root/scripts/plugins/test-parent-declaration-check.py"
  run_guard "$repo_root/scripts/release/test-make-install.py"
  run_guard "$repo_root/scripts/release/test-check-npm-package.py"
  run_guard "$repo_root/scripts/dev/test-cross-revision-check.sh"
  run_guard "$repo_root/scripts/dev/test-cleanup-branches.sh"
  run_guard "$repo_root/scripts/ci/test-check-self-test-scratch.py"
  run_guard "$repo_root/scripts/ci/test-check-nextest-partitions.py"
  run_guard "$repo_root/scripts/ci/test-ci-p90.py"
  run_guard "$repo_root/scripts/ci/test-security-review-trial.py"
  run_guard "$repo_root/scripts/rust-style/test-audit-panics.py"
  run_guard "$repo_root/scripts/mcp/test-smoke-claude-mcp.py"
  run_guard "$repo_root/scripts/qa/test-wsl2-smoke.py"
  run_guard "$repo_root/scripts/ci/test-ci-repack-nextest.py"
  run_guard "$repo_root/scripts/ci/test-ci-download-artifact.py"
  run_guard "$repo_root/scripts/build/test-cpu-utilisation.py"
  run_guard "$repo_root/scripts/build/test-gitignore-bytecode.py"
  run_guard "$repo_root/scripts/build/test-bench-build-budget.py"
  run_guard "$repo_root/scripts/dashboard/test-web-memory-soak.py"
  drain_pool
  pool_finished=$SECONDS
  pool_status=$failed
  reap_waiting_guard
  exit "$failed"
) >"$guard_logs/pool.out" 2>"$guard_logs/pool.err" &
guard_pool_pid=$!
fi

# Every Cargo command that compiles workspace members after the folded build
# runs under its lint environment. Cargo fingerprints it, so without it the
# nextest pass would recompile the whole workspace.
lint="$repo_root/scripts/ci/with-test-build-lint.sh"

if [[ "$checks" == true ]]; then
  # The hosted Check and Apple jobs build no test binaries: the test-build job does, and
  # the shard jobs run nextest. The CI guardrails job runs the guard pool and
  # the exclusive lane on their own runner.
  start_check_chain
  join_check_chain
elif [[ "$guards" == true ]]; then
  join_guard_pool
  join_exclusive_lane
elif [[ "$fast" == false ]]; then
  # Enumerating workflow tests compiles their targets; keep it out of ci-fast.
  # --workspace-build lists them from the same `--workspace --bins
  # --tests` artifacts the nextest pass below runs, instead of a per-crate
  # `cargo test -p` build that resolves features differently and recompiles
  # the workspace chain a second time. [DANI-10428]
  # The list-build lints lib, bins, tests and examples with the former
  # all-targets flags (see with-test-build-lint.sh). That replaces the separate
  # clippy-all-targets phase, which re-checked the same crates after this
  # compile. Production clippy stays its own pass, in the background check
  # chain (run_check_chain). make ci-lint still runs a separate all-targets
  # clippy because that gate does not build test binaries.
  # It runs at lowered priority beside the exclusive lane.
  run_phase workflow-test-list-build run_lowered "$repo_root/scripts/ci/check-ci-macos.sh" --workspace-build
  # The pool and the exclusive lane have overlapped the build. Join both
  # before any test runs: the workspace suites assert elapsed time and
  # timeouts, so nothing else at normal priority shares the host with them.
  join_guard_pool
  join_exclusive_lane
  if cargo nextest --version >/dev/null 2>&1; then
    # List the folded build's test binaries (fresh, so nothing compiles), then
    # run nextest from that listing. The run invokes no Cargo build and holds
    # no build lock, so the check chain can use Cargo meanwhile.
    run_phase workspace-test-listing "$lint" cargo nextest list --list-type binaries-only \
      --message-format json --workspace --bins --tests >"$guard_logs/binaries.json"
    cargo metadata --format-version 1 --all-features --no-deps >"$guard_logs/cargo-metadata.json"
    start_check_chain
    # Profile ci raises test-threads above the 4-vCPU runner default.
    # The sampler prints one cpu-util line and keeps nextest's exit status.
    run_phase workspace-tests "$repo_root/scripts/build/cpu-utilisation.sh" --label nextest -- \
      cargo nextest run --profile ci --no-fail-fast \
      --success-output immediate \
      --binaries-metadata "$guard_logs/binaries.json" \
      --cargo-metadata "$guard_logs/cargo-metadata.json"
    join_check_chain
  else
    echo "cargo-nextest not found; falling back to cargo test" >&2
    run_phase workspace-tests "$lint" cargo test --no-fail-fast --workspace --bins --tests
    checks_status=0
    run_check_chain || checks_status=$?
    if [[ "$failed" -eq 0 ]]; then failed="$checks_status"; fi
  fi
fi

if [[ "$fast" == false && "$guards" == false && "$apple_only" == false ]]; then
  # Supply-chain gate: dependency advisories + license allow-list (deny.toml).
  # [ORB-00416] [ORB-11983] Soft-presence like nextest above — CI installs a pinned version;
  # local runs without the tool warn instead of hard-failing. It may fetch the
  # advisory database, so it runs at normal priority after the tests.
  if command -v cargo-deny >/dev/null 2>&1; then
    run_phase supply-chain "$repo_root/scripts/release/cargo-deny.sh" check
  else
    echo "cargo-deny not found; skipping supply-chain gate (install: cargo install cargo-deny --locked)" >&2
  fi
fi

# Fast mode joins here; the other modes already joined.
if [[ "$fast" == true ]]; then
  join_guard_pool
  join_exclusive_lane
fi
exit "$failed"
