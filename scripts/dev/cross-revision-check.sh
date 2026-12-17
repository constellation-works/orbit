#!/usr/bin/env bash
# Provenance-safe before/after validation across two immutable revisions [ORB-11981].
#
# Runs the same command once per revision in an independent scratch extract with
# its own build target directory, then reports each arm's producer exit status
# and a bounded tail of its log. Each guard below answers a measured false
# before/after result, not a suspected cache defect:
#
#   F2026-09-064  a shared CARGO_TARGET_DIR let the second arm reuse the first
#                 extract's embedded fixture paths     -> per-arm target dirs
#   F2026-09-081  archive/tar mtimes are older than an existing build, so the
#                 build skipped and reran a stale binary -> mtime normalization
#   F2026-09-082  an archived baseline compiled under the configured rustc
#                 wrapper and listed current-worktree tests -> cache opt-out
#   F2026-09-077  `cargo ... | tail` reported tail's success -> status captured
#                 from a redirect before any bounded display
#
# Git metadata is read-only (rev-parse + archive under GIT_OPTIONAL_LOCKS=0).
# The source checkout is never written and no Orbit state is touched.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

REPO="$ROOT"
BASELINE_REV=""
CANDIDATE_REV=""
BASELINE_MARKER=""
CANDIDATE_MARKER=""
EXPECT_BASELINE="pass"
EXPECT_CANDIDATE="pass"
WORKDIR=""
TAIL_LINES="40"
KEEP_COMPILER_CACHE=0
COMMAND=()
OWNED_WORKDIR=0

usage() {
  cat <<'EOF'
usage: scripts/dev/cross-revision-check.sh --baseline <rev> --candidate <rev> [options] -- <command> [args...]

Runs <command> once per revision in an isolated extract and reports both arms.

Required:
  --baseline <rev>            revision validated as "before"
  --candidate <rev>           revision validated as "after"

Options:
  --repo <dir>                source checkout to read revisions from (default: this repository)
  --baseline-marker <text>    literal text the baseline log must contain
  --candidate-marker <text>   literal text the candidate log must contain
  --expect-baseline <pass|fail>   intended baseline outcome (default: pass)
  --expect-candidate <pass|fail>  intended candidate outcome (default: pass)
  --workdir <dir>             scratch root; must live outside the source checkout
  --tail <n>                  log lines to display per arm (default: 40)
  --keep-compiler-cache       do not force the compiler-cache opt-out
  -h, --help                  show this help

Orbit scratch requires ORBIT_SCRATCH_DIR to name an existing Git checkout's
canonical .orbit/tmp directory. Only descendants of that root are allowed;
the source checkout and nested .orbit state remain protected. This contract
applies to both --workdir and automatic workdirs under TMPDIR.

Each arm's extract and target is rebuilt when that slot is missing or is
already a directory. A regular file or other non-directory already there is
left in place and the run stops.

When both markers are given, each arm's log must contain its own marker and must
not contain the other arm's. That is how a stale binary or a reused fixture path
from the sibling revision is detected rather than assumed absent.

Proving a regression test detects the original fault:

  scripts/dev/cross-revision-check.sh \
    --baseline <pre-fix-sha> --candidate <post-fix-sha> \
    --expect-baseline fail --expect-candidate pass \
    --baseline-marker 'test result: FAILED' \
    --candidate-marker 'test result: ok' \
    -- cargo test -p orbit-core --lib

Pass the producer directly. Do not wrap it in a pipeline: a filter at the end of
your own pipeline replaces the producer's exit status, which is the failure this
helper exists to prevent. Bounding is already handled by --tail.
EOF
}

die() {
  printf 'cross-revision-check: %s\n' "$*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --baseline | --candidate | --repo | --baseline-marker | --candidate-marker | \
      --expect-baseline | --expect-candidate | --workdir | --tail)
      # `shift 2` fails under `set -e` with no message when the value is missing.
      [[ $# -ge 2 ]] || die "$1 requires a value"
      ;;
  esac
  case "$1" in
    --baseline) BASELINE_REV="${2:-}"; shift 2 ;;
    --candidate) CANDIDATE_REV="${2:-}"; shift 2 ;;
    --repo) REPO="${2:-}"; shift 2 ;;
    --baseline-marker) BASELINE_MARKER="${2:-}"; shift 2 ;;
    --candidate-marker) CANDIDATE_MARKER="${2:-}"; shift 2 ;;
    --expect-baseline) EXPECT_BASELINE="${2:-}"; shift 2 ;;
    --expect-candidate) EXPECT_CANDIDATE="${2:-}"; shift 2 ;;
    --workdir) WORKDIR="${2:-}"; shift 2 ;;
    --tail) TAIL_LINES="${2:-}"; shift 2 ;;
    --keep-compiler-cache) KEEP_COMPILER_CACHE=1; shift ;;
    -h | --help) usage; exit 0 ;;
    --) shift; COMMAND=("$@"); break ;;
    *) die "unknown argument: $1 (use -- before the command)" ;;
  esac
done

[[ -n "$BASELINE_REV" ]] || die "--baseline is required"
[[ -n "$CANDIDATE_REV" ]] || die "--candidate is required"
[[ "${#COMMAND[@]}" -gt 0 ]] || die "no command given; put it after --"
[[ "$TAIL_LINES" =~ ^[0-9]+$ ]] || die "--tail expects a number, got '$TAIL_LINES'"

for expectation in "$EXPECT_BASELINE" "$EXPECT_CANDIDATE"; do
  case "$expectation" in
    pass | fail) ;;
    *) die "--expect-baseline/--expect-candidate accept pass or fail, got '$expectation'" ;;
  esac
done

[[ -d "$REPO" ]] || die "--repo is not a directory: $REPO"
REPO="$(cd "$REPO" && pwd -P)"

# Git's repository, index and object locators outrank -C and bypass discovery
# ceilings. Scrub them on each Git command and producer, so explicit source and
# scratch paths determine authority (matching orbit_common::test_env's policy).
without_git_location_overrides() (
  unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE \
    GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
  "$@"
)

# All helper Git access is read-only. GIT_OPTIONAL_LOCKS=0 keeps a managed
# read-only .git mount from failing on an index refresh it never needed.
git_read() {
  without_git_location_overrides env GIT_OPTIONAL_LOCKS=0 git "$@"
}

git_read -C "$REPO" rev-parse --git-dir >/dev/null 2>&1 || die "not a Git repository: $REPO"
# --repo may name a subdirectory. Protect the entire source checkout before
# considering scratch authority, rather than only that caller-selected prefix.
repo_root="$(git_read -C "$REPO" rev-parse --show-toplevel)" || die "--repo must be a Git checkout: $REPO"
REPO="$(cd "$repo_root" && pwd -P)"

resolve_rev() {
  local rev="$1"
  git_read -C "$REPO" rev-parse --verify --quiet "${rev}^{commit}" \
    || die "cannot resolve revision '$rev' in $REPO"
}

BASELINE_SHA="$(resolve_rev "$BASELINE_REV")"
CANDIDATE_SHA="$(resolve_rev "$CANDIDATE_REV")"

# Canonicalize a path that need not exist yet, by resolving its closest existing
# ancestor. A refused --workdir must not have been created first.
abs_path() {
  local path="$1" suffix=""
  case "$path" in
    /*) ;;
    *) path="$PWD/$path" ;;
  esac
  while [[ ! -d "$path" ]]; do
    [[ ! -e "$path" && ! -L "$path" ]] || die "not a directory: $path"
    case "$(basename "$path")" in
      . | ..) die "cannot resolve traversal through a missing directory: $path" ;;
    esac
    suffix="/$(basename "$path")$suffix"
    path="$(dirname "$path")"
    [[ "$path" != "/" ]] || break
  done
  printf '%s%s\n' "$(cd "$path" && pwd -P)" "$suffix"
}

# The helper only creates directories at an arm slot. A regular file, a dangling
# symlink, a symlink to a non-directory, or any other special file already there
# is caller data. Deleting it would discard those bytes with no recoverable
# copy. Refuse before any arm log or producer, and leave the occupant in place.
# A directory, including a symlink to one, is not handled here.
refuse_unowned_arm_slot() {
  local slot="$1"
  if [[ -e "$slot" || -L "$slot" ]] && [[ ! -d "$slot" ]]; then
    die "refusing to remove an unowned arm path; left in place: $slot"
  fi
}

# Each arm clears its extract and target before rebuilding them, so neither may
# be, or contain, the source checkout: that cleanup would delete it, with its
# uncommitted and untracked data. A workdir may legitimately be an ancestor of
# the source; only the derived arm paths are checked. A directory already
# present is also resolved, so a symlink standing in for an arm path is judged
# by its target. A non-directory cannot contain the checkout and is not helper
# scratch, so it is refused in place instead of being resolved or deleted.
# abs_path refuses existing non-directories, and those occupants never reach it.
refuse_source_in_arm_paths() {
  local workdir="${1%/}" arm name arm_path resolved
  for arm in baseline candidate; do
    for name in "$arm" "$arm-target"; do
      arm_path="$workdir/$name"
      refuse_unowned_arm_slot "$arm_path"
      resolved="$arm_path"
      if [[ -d "$arm_path" ]]; then
        resolved="$(abs_path "$arm_path")"
      fi
      case "$REPO/" in
        "$arm_path"/* | "$resolved"/*)
          die "--workdir would clear the source checkout: $REPO is or is inside $name ($arm_path)"
          ;;
      esac
    done
  done
}

validate_workdir() {
  local workdir="$1" scratch checkout git_root relative
  # The source is immutable even if a caller declares its own scratch there.
  case "$workdir" in
    "$REPO" | "$REPO"/*)
      die "--workdir must live outside the source checkout ($workdir is inside $REPO)"
      ;;
    */.orbit | */.orbit/*)
      # A managed checkout itself has .orbit/state/worktrees ancestors. An
      # explicit scratch root takes precedence over those ancestors, but never
      # over state below that root. TMPDIR alone grants no state exception.
      [[ -n "${ORBIT_SCRATCH_DIR:-}" && -d "$ORBIT_SCRATCH_DIR" ]] \
        || die "--workdir must not be inside Orbit state without an existing ORBIT_SCRATCH_DIR: $workdir"
      scratch="$(cd "$ORBIT_SCRATCH_DIR" && pwd -P)"
      case "$scratch" in
        */.orbit/tmp) checkout="${scratch%/.orbit/tmp}" ;;
        *) die "ORBIT_SCRATCH_DIR must resolve to a checkout's .orbit/tmp: $scratch" ;;
      esac
      git_root="$(git_read -C "$checkout" rev-parse --show-toplevel 2>/dev/null)" \
        || die "ORBIT_SCRATCH_DIR must belong to a Git checkout: $scratch"
      [[ "$(cd "$git_root" && pwd -P)" == "$checkout" ]] \
        || die "ORBIT_SCRATCH_DIR must belong to a Git checkout: $scratch"
      case "$workdir" in
        "$scratch"/*) relative="${workdir#"$scratch"/}" ;;
        *) die "--workdir must not be inside Orbit state outside ORBIT_SCRATCH_DIR: $workdir" ;;
      esac
      case "/$relative/" in
        */.orbit/*) die "--workdir must not be inside Orbit state beneath scratch: $workdir" ;;
      esac
      ;;
  esac
  refuse_source_in_arm_paths "$workdir"
}

if [[ -n "$WORKDIR" ]]; then
  WORKDIR="$(abs_path "$WORKDIR")"
  validate_workdir "$WORKDIR"
  mkdir -p "$WORKDIR"
else
  temp_root="$(abs_path "${TMPDIR:-/tmp}")"
  validate_workdir "$temp_root/orbit-cross-revision-XXXXXX"
  WORKDIR="$(mktemp -d "$temp_root/orbit-cross-revision-XXXXXX")"
  OWNED_WORKDIR=1
fi

# An arm's log is a regular file this run creates. A reused --workdir may hold
# an earlier run's log, which is replaced; a symlink, a file with another hard
# link or any other entry at that path is refused, because writing through it
# would change a file outside the scratch root. Both arms are checked before
# either runs, so a refusal costs no build.
refuse_unowned_log() {
  local log="$1"
  [[ -e "$log" || -L "$log" ]] || return 0
  [[ ! -L "$log" ]] || die "refusing to write an arm log through a symlink: $log"
  [[ -f "$log" ]] || die "arm log path is not a regular file: $log"
  [[ -n "$(find "$log" -maxdepth 0 -type f -links 1)" ]] \
    || die "refusing to replace an arm log that has another hard link: $log"
}
refuse_unowned_log "$WORKDIR/baseline.log"
refuse_unowned_log "$WORKDIR/candidate.log"

# A self-made scratch root is disposable only when every check held; otherwise
# the logs are the evidence and must outlive the run.
RUN_FAILED=1

cleanup() {
  [[ "$OWNED_WORKDIR" -eq 1 ]] || return 0
  if [[ "$RUN_FAILED" -eq 0 ]]; then
    rm -rf "$WORKDIR"
  else
    printf 'cross-revision-check: logs preserved at %s\n' "$WORKDIR" >&2
  fi
}
trap cleanup EXIT

# Extract a revision into its own tree. `git archive` embeds the commit time in
# the entries it writes, so a tree restored beside an older build can look
# up-to-date; normalize every extracted mtime to now (F2026-09-081).
extract_revision() {
  local sha="$1" tree="$2"
  mkdir -p "$tree"
  git_read -C "$REPO" archive "$sha" | tar -x -C "$tree"
  find "$tree" \( -type f -o -type d \) -exec touch {} +
}

# Report fields for the arm just executed.
ARM_STATUS=0
ARM_LOG=""
ARM_TREE=""
ARM_TARGET=""

run_arm() {
  local arm="$1" sha="$2"
  ARM_TREE="$WORKDIR/$arm"
  ARM_TARGET="$WORKDIR/$arm-target"
  ARM_LOG="$WORKDIR/$arm.log"

  # A caller may intentionally reuse --workdir to retain logs. Directory extract
  # and target slots are this helper's per-invocation scratch, so clear them
  # before rebuilding; otherwise files from an older revision can survive.
  # A non-directory at either path is caller data and is left in place.
  refuse_unowned_arm_slot "$ARM_TREE"
  refuse_unowned_arm_slot "$ARM_TARGET"
  rm -rf -- "$ARM_TREE" "$ARM_TARGET"

  extract_revision "$sha" "$ARM_TREE"
  mkdir -p "$ARM_TARGET"

  local arm_env=(
    "CARGO_TARGET_DIR=$ARM_TARGET"
    "CARGO_INCREMENTAL=0"
    # The extract has no .git. Stop any git the command runs from walking out of
    # the scratch root and describing an unrelated repository as this revision.
    "GIT_CEILING_DIRECTORIES=$WORKDIR"
  )
  if [[ "$KEEP_COMPILER_CACHE" -eq 0 ]]; then
    # The repository's .cargo/config.toml sets build.rustc-wrapper, and the
    # extract carries it. An empty RUSTC_WRAPPER overrides that config key;
    # ORBIT_COMPILER_CACHE=0 makes the committed wrapper exec plain rustc if
    # some other path still reaches it (F2026-09-082).
    arm_env+=(
      "ORBIT_COMPILER_CACHE=0"
      "RUSTC_WRAPPER="
      "CARGO_BUILD_RUSTC_WRAPPER="
    )
  fi

  # Unlink an earlier run's log, then create this arm's own: with noclobber the
  # open is exclusive, so an entry placed there meanwhile is refused, never
  # followed or truncated. The arm writes to that descriptor, not to the path.
  refuse_unowned_log "$ARM_LOG"
  rm -f -- "$ARM_LOG"
  set -o noclobber
  if ! { exec 9>"$ARM_LOG"; } 2>/dev/null; then
    set +o noclobber
    die "cannot create an owned arm log (an entry appeared at $ARM_LOG)"
  fi
  set +o noclobber

  # Redirect, then capture. A filter here would report its own success
  # (F2026-09-077); the bounded display reads the file afterwards instead.
  ARM_STATUS=0
  (
    exec 9>&-
    cd "$ARM_TREE"
    without_git_location_overrides env "${arm_env[@]}" "${COMMAND[@]}"
  ) >&9 2>&1 || ARM_STATUS=$?
  exec 9>&-
}

outcome_of() {
  [[ "$1" -eq 0 ]] && printf 'pass' || printf 'fail'
}

# Marker verification is the provenance check: an arm that never printed its own
# marker, or that printed its sibling's, did not run the source set it claims.
verify_markers() {
  local arm="$1" log="$2" own="$3" other="$4"
  local result="skipped"

  if [[ -n "$own" ]]; then
    if grep -Fq -- "$own" "$log"; then
      result="ok"
    else
      printf 'cross-revision-check: %s log is missing its own marker: %s\n' "$arm" "$own" >&2
      printf 'unverified'
      return 1
    fi
  fi

  if [[ -n "$own" && -n "$other" ]] && grep -Fq -- "$other" "$log"; then
    printf 'cross-revision-check: %s log contains the sibling revision marker: %s\n' "$arm" "$other" >&2
    printf 'contaminated'
    return 1
  fi

  printf '%s' "$result"
}

cache_mode="disabled (ORBIT_COMPILER_CACHE=0, empty RUSTC_WRAPPER)"
[[ "$KEEP_COMPILER_CACHE" -eq 0 ]] || cache_mode="enabled by --keep-compiler-cache"

printf 'cross-revision-check\n'
printf '  repo=%s\n' "$REPO"
printf '  baseline=%s (%s)\n' "$BASELINE_SHA" "$BASELINE_REV"
printf '  candidate=%s (%s)\n' "$CANDIDATE_SHA" "$CANDIDATE_REV"
printf '  command=%s\n' "${COMMAND[*]}"
printf '  workdir=%s\n' "$WORKDIR"
printf '  compiler_cache=%s\n' "$cache_mode"

failures=0

report_arm() {
  local arm="$1" sha="$2" expectation="$3" own_marker="$4" other_marker="$5"

  run_arm "$arm" "$sha"

  local status="$ARM_STATUS" log="$ARM_LOG"
  local actual
  actual="$(outcome_of "$status")"

  local marker_result marker_ok=1
  marker_result="$(verify_markers "$arm" "$log" "$own_marker" "$other_marker")" || marker_ok=0

  printf '\n==> %s  rev=%s\n' "$arm" "$sha"
  printf '    tree=%s\n' "$ARM_TREE"
  printf '    target=%s\n' "$ARM_TARGET"
  printf '    exit_code=%s  outcome=%s  expected=%s\n' "$status" "$actual" "$expectation"
  printf '    provenance=%s\n' "$marker_result"
  printf '    --- last %s log lines (%s) ---\n' "$TAIL_LINES" "$log"
  tail -n "$TAIL_LINES" "$log" | sed 's/^/    /'

  if [[ "$actual" != "$expectation" ]]; then
    printf 'cross-revision-check: %s expected to %s but exited %s\n' "$arm" "$expectation" "$status" >&2
    failures=$((failures + 1))
  fi
  if [[ "$marker_ok" -eq 0 ]]; then
    failures=$((failures + 1))
  fi
}

report_arm baseline "$BASELINE_SHA" "$EXPECT_BASELINE" "$BASELINE_MARKER" "$CANDIDATE_MARKER"
report_arm candidate "$CANDIDATE_SHA" "$EXPECT_CANDIDATE" "$CANDIDATE_MARKER" "$BASELINE_MARKER"

printf '\n'
if [[ "$failures" -ne 0 ]]; then
  printf 'cross-revision-check: FAILED (%s check(s) did not hold)\n' "$failures" >&2
  exit 1
fi

RUN_FAILED=0
printf 'cross-revision-check: ok (both arms matched their expected outcome)\n'
