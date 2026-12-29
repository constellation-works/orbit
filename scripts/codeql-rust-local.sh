#!/usr/bin/env bash
# Local Rust extraction must retain semantic analysis before results are usable.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/codeql-rust-local.sh [--ram MB] [--toolchain VERSION] [--fresh] [--run-scoped-toolchain] QUERY_OR_SUITE

Run against this checkout using codeql and rustup already on PATH.
Linux hosts only: elsewhere it exits 3 before preparing anything.
Default: --ram 16384; toolchain selected for CodeQL 2.27.1 or 2.27.5.
Other bundles require --toolchain VERSION.
On Linux, --ram is capped at 60% of /proc/meminfo MemTotal divided by slots,
rounded down to MiB; a known-memory allocation below 2048 MiB is refused.
Unreadable or invalid meminfo leaves the requested RAM unchanged.
QUERY_OR_SUITE is a CodeQL pack selector, .ql file, or .qls suite.
Logs, database and SARIF stay in a new directory under $ORBIT_SCRATCH_DIR,
or this checkout's .orbit/tmp when unset; a passing run then removes the
database dataset and build scratch. Reuse is limited to non-path selectors and
keys the checkout, CodeQL version, and toolchain selection mode, not resolved
pack contents; use --fresh if those can change independently. Existing local .ql/.qls paths always run
again because referenced queries and imported libraries are not fingerprinted.
The pinned toolchain is installed once per host into ORBIT_CODEQL_CACHE_DIR
(default ~/.orbit/cache/codeql-rust-local), or into the run directory when
that cache is unusable or --run-scoped-toolchain is passed.
--run-scoped-toolchain skips reading, verifying, and writing
<cache>/rust-<version> even when the cache is cold and writable, and fails
clearly if the run-scoped install is unavailable; host slot locks under
<cache>/slots/ are still used when available. Extraction and analysis
wait for one of ORBIT_CODEQL_SLOTS host slots (else <cache>/slot-count, default 2)
and use ORBIT_CODEQL_THREADS threads (default: processors / slots).
Locks stay under <cache>/slots/; a legacy count file there is migrated first.
See docs/runbooks/RB-04-codeql-local.md for confirmation and failure handling.
EOF
}

fail() {
  echo "codeql-rust-local: $*" >&2
  exit 1
}

ram=16384
toolchain=
query=
fresh=
run_scoped_toolchain=
while [[ $# -gt 0 ]]; do
  case "$1" in
    --ram|--toolchain)
      [[ $# -ge 2 && -n "$2" ]] || fail "$1 requires a value"
      if [[ "$1" == --ram ]]; then ram="$2"; else toolchain="$2"; fi
      shift 2
      ;;
    --fresh) fresh=1; shift ;;
    --run-scoped-toolchain) run_scoped_toolchain=1; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) fail "unknown option: $1" ;;
    *)
      [[ -z "$query" ]] || fail "provide exactly one query or suite"
      query="$1"
      shift
      ;;
  esac
done
[[ -n "$query" ]] || { usage >&2; exit 2; }
[[ "$ram" =~ ^[1-9][0-9]*$ ]] || fail "--ram must be a positive number of MiB"

# Production modules gated on target_os = "linux" are outside the active cfg on
# any other host, so its extractor always skips their semantic analysis and no
# run there can be complete. Refuse with a distinct status before preparing
# anything; the check is owed by a Linux run of the same command.
host_os="$(uname -s)" || fail "cannot determine the host platform"
if [[ "$host_os" != Linux ]]; then
  echo "codeql-rust-local: host platform $host_os cannot extract the Linux-only Rust modules with semantic analysis, so a local run here is never complete; nothing was prepared or queried. Record this exact command as a required not_run check and name a Linux run of it as kind codeql external evidence (docs/runbooks/RB-04-codeql-local.md, Non-Linux hosts)" >&2
  exit 3
fi

command -v codeql >/dev/null || fail "codeql is required on PATH (use an existing CodeQL bundle)"
if [[ -z "$toolchain" ]]; then
  bundle_version="$(codeql version --format=terse)" || fail "cannot determine CodeQL version; pass --toolchain VERSION"
  case "$bundle_version" in
    2.27.1) toolchain=1.97.0 ;;
    2.27.5) toolchain=1.99.0 ;;
    *) fail "unknown CodeQL version '$bundle_version'; pass --toolchain VERSION" ;;
  esac
fi
[[ "$toolchain" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[[:alnum:]-]+)?$ ]] || fail "--toolchain must name a pinned Rust version"
command -v rustup >/dev/null || fail "rustup is required on PATH to prepare Rust $toolchain"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$repo_root"
scratch_root="${ORBIT_SCRATCH_DIR:-$repo_root/.orbit/tmp}"
mkdir -p "$scratch_root" || fail "cannot prepare scratch $scratch_root for Rust $toolchain"
scratch_root="$(cd "$scratch_root" && pwd -P)"
config="$repo_root/.github/codeql/codeql-config.yml"
[[ -f "$config" ]] || fail "missing CodeQL configuration $config"

# CodeQL enumerates every .rs file under the source root, so scratch inside the
# checkout (this run's rust-src and builds, earlier runs) must be excluded. The
# whole scratch tree is excluded, which is only safe if it holds no tracked source.
scratch_ignore=
scratch_rel=
# What the input fingerprint below skips: never read by extraction.
input_prune=(-path ./.git -o -path ./.orbit -o -path ./target)
# The same exclusions as Git pathspecs, for the source listing.
source_paths=(. ":(exclude,literal).orbit" ":(exclude,literal)target")
if [[ "$scratch_root" == "$repo_root" ]]; then
  fail "scratch $scratch_root is the checkout itself; choose a scratch directory that holds no tracked source"
elif [[ "$scratch_root" == "$repo_root"/* ]]; then
  scratch_rel="${scratch_root#"$repo_root"/}"
  [[ "$scratch_rel" =~ ^[[:alnum:]\ ._/@+-]+$ ]] \
    || fail "scratch $scratch_root contains characters that cannot be excluded from extraction exactly"
  tracked="$(git -C "$repo_root" ls-files -- ":(literal)$scratch_rel")" \
    || fail "cannot verify that scratch $scratch_root holds no tracked source"
  [[ -z "$tracked" ]] || fail "scratch $scratch_root holds tracked checkout files; choose a scratch directory that holds no tracked source"
  scratch_ignore="$scratch_rel/**"
  input_prune+=(-o -path "./$scratch_rel")
  source_paths+=(":(exclude,literal)$scratch_rel")
fi

# Earlier runs may have used another scratch inside the checkout. Their run
# directories, recognized by name and the configuration each run writes first,
# are excluded wherever they are; .orbit/ and target/ are already excluded.
# Check the marker before pruning: an unrelated scratch ancestor can have a
# matching name and still contain a marked run directory that must be found.
found="$(find . \( -path ./.git -o -path ./.orbit -o -path ./target ${scratch_rel:+-o -path "./$scratch_rel"} \) -prune \
  -o \( -type d -name 'codeql-rust-local.??????' -exec test -f '{}/codeql-config.yml' \; -print -prune \) | LC_ALL=C sort)" \
  || fail "cannot search $repo_root for earlier run directories to exclude from extraction"
while IFS= read -r prior; do
  prior_rel="${prior#./}"
  [[ "${prior_rel##*/}" =~ ^codeql-rust-local\.[[:alnum:]]{6}$ && -f "$prior/codeql-config.yml" ]] || continue
  [[ "$prior_rel" =~ ^[[:alnum:]\ ._/@+-]+$ ]] \
    || fail "earlier run directory $repo_root/$prior_rel contains characters that cannot be excluded from extraction exactly"
  tracked="$(git -C "$repo_root" ls-files -- ":(literal)$prior_rel")" \
    || fail "cannot verify that earlier run directory $repo_root/$prior_rel holds no tracked source"
  [[ -z "$tracked" ]] || fail "$repo_root/$prior_rel holds tracked checkout files, so it cannot be excluded as an earlier run directory"
  scratch_ignore+="${scratch_ignore:+$'\n'}$prior_rel/**"
  input_prune+=(-o -path "./$prior_rel")
  source_paths+=(":(exclude,literal)$prior_rel")
done <<<"$found"

# The run-scoped configuration is the repository one plus the scratch and
# earlier-run exclusions as the first paths-ignore entries; any other
# paths-ignore layout is refused.
effective_config="$(IGNORES="$scratch_ignore" awk '
  function add(indent,  n, i, list) {
    n = split(ENVIRON["IGNORES"], list, "\n")
    for (i = 1; i <= n; i++) print indent "- \"" list[i] "\""
  }
  pending && /^[[:space:]]*(#.*)?$/ { print; next }
  pending {
    if ($0 !~ /^[[:space:]]*-([[:space:]]|$)/) { bad = 1; exit }
    match($0, /^[[:space:]]*/); add(substr($0, 1, RLENGTH)); pending = 0
  }
  /^paths-ignore:/ {
    if (seen || $0 !~ /^paths-ignore:[[:space:]]*(#.*)?$/) { bad = 1; exit }
    seen = 1; pending = 1
  }
  { print }
  END {
    if (bad || pending) exit 1
    if (!seen && ENVIRON["IGNORES"] != "") { print "paths-ignore:"; add("  ") }
  }' "$config")" \
  || fail "cannot add the scratch exclusions to $config; paths-ignore must be one top-level block list"

note() {
  echo "codeql-rust-local: $*" >&2
}

# Host state shared by every run: the pinned toolchain and the slot locks.
# Lock files are opened read-only when the cache cannot be written (a reviewer
# or Bubblewrap owner run), which is enough to hold a flock.
cache_dir="${ORBIT_CODEQL_CACHE_DIR:-${HOME:+$HOME/.orbit/cache/codeql-rust-local}}"
if [[ -n "$cache_dir" && "$cache_dir" != /* ]]; then
  fail "ORBIT_CODEQL_CACHE_DIR must be an absolute path"
fi

# The old count file occupied the lock directory's path. Rename only that
# regular file, never the directory or its live locks. Lock the file read-only
# so concurrent migrations serialize on its inode without recreating it after
# another run has renamed it. A failed migration must not run unbounded.
migrate_slot_count() {
  local legacy="$cache_dir/slots" count="$cache_dir/slot-count" migration_fd
  [[ -n "$cache_dir" && -f "$legacy" ]] || return 0
  if { exec {migration_fd}<"$legacy"; } 2>/dev/null; then
    flock -x "$migration_fd" || fail "cannot lock the legacy CodeQL slot count $legacy; no extraction was run"
    # Another migrator may already have renamed the locked inode.
    if [[ -f "$legacy" ]]; then
      [[ ! -e "$count" && ! -L "$count" ]] \
        || fail "both $legacy and $count exist; reconcile the CodeQL slot counts before running; no extraction was run"
      mv -T -- "$legacy" "$count" \
        || fail "cannot migrate the legacy CodeQL slot count $legacy to $count; no extraction was run"
      note "migrated the legacy CodeQL slot count to $count"
    fi
    exec {migration_fd}>&-
  elif [[ -f "$legacy" || ! -f "$count" ]]; then
    fail "cannot open the legacy CodeQL slot count $legacy for migration; no extraction was run"
  fi
}
migrate_slot_count

# A counted host lock bounds concurrent extraction and analysis, which saturate
# the disk well before the CPUs. ORBIT_CODEQL_SLOTS overrides <cache>/slot-count.
slots="${ORBIT_CODEQL_SLOTS:-}"
if [[ -z "$slots" && -n "$cache_dir" && -f "$cache_dir/slot-count" ]]; then
  slots="$(tr -d '[:space:]' <"$cache_dir/slot-count")" || fail "cannot read the CodeQL slot count from $cache_dir/slot-count"
fi
slots="${slots:-2}"
[[ "$slots" =~ ^[1-9][0-9]*$ && "$slots" -le 128 ]] || fail "the CodeQL slot count must be from 1 through 128; got '$slots'"

# Reserve 40% of host RAM for the OS and other work; full slots share the rest.
# The behavior harness supplies a fake file so its budgets never depend on the
# host. Missing or malformed Linux memory data preserves the requested budget.
meminfo="${_ORBIT_CODEQL_MEMINFO_PATH:-/proc/meminfo}"
minimum_ram=2048
if memory_cap="$(awk -v slots="$slots" '
  $1 == "MemTotal:" && NF == 3 && $2 ~ /^[0-9]+$/ && $2 > 0 && $3 == "kB" {
    printf "%.0f\n", int($2 * 3 / (5 * 1024 * slots)); found = 1; exit
  }
  END { if (!found) exit 1 }
' "$meminfo" 2>/dev/null)"; then
  if [[ "$ram" -gt "$memory_cap" ]]; then
    note "clamping --ram from $ram to $memory_cap MiB (60% of MemTotal across $slots slots)"
    ram="$memory_cap"
  fi
  [[ "$ram" -ge "$minimum_ram" ]] \
    || fail "effective --ram $ram MiB is below the minimum $minimum_ram MiB (60% of MemTotal across $slots slots); reduce the slot count or use a host with more memory; no extraction or query was run"
else
  note "cannot read valid MemTotal from $meminfo; keeping requested --ram $ram MiB"
fi

# The source identity of a run: the content of every source file of the
# checkout, plus the files of a local query or suite path. In a Git work tree
# the sources are the tracked files and the untracked files Git does not
# ignore, as the working tree holds them; Git metadata, Orbit state, Cargo
# output and run scratch are left out. Ignored files are not sources: build
# scripts that extraction runs write generated files there, and those follow
# from the sources. Outside a Git work tree every file and symlink counts.
# The identity is taken before extraction and compared again after extraction
# and after analysis, for every selector: a database built while its sources
# changed, or one whose sources cannot be read back, describes no single
# version of the checkout, so that run fails and leaves no SARIF at the
# documented path.
checkout_git() {
  env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY \
    -u GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_OPTIONAL_LOCKS=0 \
    git -C "$repo_root" -c core.quotepath=off -c core.fsmonitor=false "$@"
}
git_sources=
if work_tree="$(checkout_git rev-parse --show-toplevel 2>/dev/null)" \
  && [[ -n "$work_tree" && "$(cd "$work_tree" && pwd -P)" == "$repo_root" ]]; then
  git_sources=1
fi

# One line per path: a symlink with its target (readlink: find -printf is
# GNU-only), a file with its digest, a nested repository Git lists as one
# directory entry, a tracked path the working tree lacks.
# xargs batches by argument size, which the environment changes between calls,
# so callers sort the lines.
source_entries() {
  xargs -0r sh -c '
    count=$#
    for path do
      if [ -L "$path" ]; then
        target="$(readlink -- "$path")" || exit 255
        printf "%s -> %s\n" "$path" "$target"
      elif [ -d "$path" ]; then
        printf "%s directory\n" "$path"
      elif [ -e "$path" ]; then
        set -- "$@" "$path"
      else
        printf "%s absent\n" "$path"
      fi
    done
    shift "$count"
    [ "$#" -eq 0 ] || sha256sum -- "$@" || exit 255' sh
}

source_identity() {
  {
    if [[ -n "$git_sources" ]]; then
      checkout_git ls-files -z --cached --others --exclude-standard -- "${source_paths[@]}" \
        | LC_ALL=C sort -z -u | source_entries | LC_ALL=C sort
    else
      find . \( "${input_prune[@]}" \) -prune -o \( -type f -o -type l \) -print0 \
        | LC_ALL=C sort -z | source_entries | LC_ALL=C sort
    fi \
      && if [[ -e "$query" ]]; then
        find -L "$query" -type f -print0 | LC_ALL=C sort -z | xargs -0r sha256sum --
      fi
  } | sha256sum | cut -d' ' -f1
}

# $1 says which phases had already run when the sources stopped matching.
require_stable_sources() {
  local now cause
  now="$(source_identity)" || now=
  if [[ "$now" == "$source_before" ]]; then return 0; fi
  cause="the checkout changed during this run"
  if [[ -z "$now" ]]; then cause="the checkout could not be read again to confirm its source identity"; fi
  if [[ -e "$run_dir/results.sarif" || -L "$run_dir/results.sarif" ]]; then
    mv -f -- "$run_dir/results.sarif" "$run_dir/results.source-unstable.sarif" \
      || fail "$cause, and the SARIF could not be set aside: $run_dir/results.sarif is not analysis evidence"
    fail "$cause, so the database and SARIF describe no single version of the sources ($1). The SARIF was set aside as $run_dir/results.source-unstable.sarif and is not analysis evidence; logs and the database are kept in $run_dir. Run again while nothing edits the checkout"
  fi
  fail "$cause, so the database describes no single version of the sources ($1). Logs and the database are kept in $run_dir. Run again while nothing edits the checkout"
}

source_before="$(source_identity)" && [[ -n "$source_before" ]] \
  || fail "cannot read every input of this checkout to record its source identity; a run whose sources cannot be identified is not analysis evidence. No extraction or query was run"

# Whether a run can be reused is a separate question from whether its sources
# held still. The reuse key adds the query selector, the effective
# configuration, the toolchain version and selection mode, the CodeQL version,
# and the environment that configures CodeQL, Cargo or rustc, less what this
# script overrides. A passing run records the key; an equal key later means the
# same database and SARIF, so that run answers the invocation.
inputs_environment() {
  env -0 | { grep -zE '^(CODEQL_|RUSTFLAGS=|RUSTDOCFLAGS=|CARGO_(ENCODED_RUSTFLAGS=|BUILD_|PROFILE_|TARGET_|UNSTABLE_))' || [[ $? -eq 1 ]]; } \
    | { grep -zv '^CARGO_TARGET_DIR=' || [[ $? -eq 1 ]]; } | LC_ALL=C sort -z | sha256sum
}

toolchain_mode=default
if [[ -n "$run_scoped_toolchain" ]]; then toolchain_mode=run-scoped; fi
inputs=
if [[ -e "$query" || -L "$query" ]]; then
  note "local query or suite path selected; referenced queries and imported libraries are not fingerprinted, so result reuse is disabled"
elif codeql_version="$(codeql version --format=terse)" && environment_digest="$(inputs_environment)"; then
  inputs="$(printf 'codeql-rust-local inputs 3\nquery %s\ntoolchain %s\ntoolchain-mode %s\ncodeql %s\nenvironment %s\n%s\nsources %s\n' \
    "$query" "$toolchain" "$toolchain_mode" "$codeql_version" "$environment_digest" "$effective_config" "$source_before" \
    | sha256sum | cut -d' ' -f1)" || inputs=
fi
if [[ -z "$inputs" ]]; then
  if [[ ! -e "$query" && ! -L "$query" ]]; then
    note "cannot read the CodeQL version or build environment for the reuse key, so no earlier run is reused and no later run will reuse this one"
  fi
elif [[ -z "$fresh" ]]; then
  # Each --fresh run writes its own passing run, and scratch names are random,
  # so several passing runs can share one key. Reuse the most recently
  # completed one: inputs.sha256 is the last file a passing run writes.
  reusable=
  for prior in "$scratch_root"/codeql-rust-local.??????; do
    [[ -f "$prior/inputs.sha256" && -s "$prior/results.sarif" && "$(<"$prior/inputs.sha256")" == "$inputs" ]] || continue
    if [[ -z "$reusable" || "$prior/inputs.sha256" -nt "$reusable/inputs.sha256" ]]; then
      reusable="$prior"
    fi
  done
  if [[ -n "$reusable" ]]; then
    echo "codeql-rust-local: run directory: $reusable" >&2
    note "reusing the passing run in $reusable: its sources, configuration, query, toolchain, toolchain mode and CodeQL version match this invocation byte for byte, so nothing was extracted or queried; pass --fresh to run again"
    echo "codeql-rust-local: analysis completed; inspect rule and affected locations in $reusable/results.sarif"
    exit 0
  fi
fi

run_dir="$(mktemp -d "$scratch_root/codeql-rust-local.XXXXXX")" || fail "cannot create run scratch for Rust $toolchain"
echo "codeql-rust-local: run directory: $run_dir" >&2

printf '%s\n' "$effective_config" >"$run_dir/codeql-config.yml"

export CARGO_HOME="$run_dir/cargo"
export RUSTUP_TOOLCHAIN="$toolchain"
export CARGO_TARGET_DIR="$run_dir/target"
export TMPDIR="$run_dir/tmp"
export XDG_CACHE_HOME="$run_dir/cache"
# Keep Cargo from invoking a host compiler cache through repository config.
export RUSTC_WRAPPER=
export RUSTC_WORKSPACE_WRAPPER=
mkdir -p "$CARGO_HOME" "$CARGO_TARGET_DIR" "$TMPDIR" "$XDG_CACHE_HOME" "$run_dir/codeql-logs"


open_lock() {
  # Sets lock_fd to a descriptor on $1, creating the file when it can.
  { exec {lock_fd}<>"$1"; } 2>/dev/null || { exec {lock_fd}<"$1"; } 2>/dev/null
}

# Content digests of the installed toolchain; any difference is corruption.
toolchain_manifest() {
  (cd "$1" && find toolchains \( -type f -o -type l \) -print0 | LC_ALL=C sort -z | xargs -0r sha256sum --)
}

# The one installed toolchain must be the pinned version with rust-src.
toolchain_is_pinned() {
  local toolchains=("$1"/toolchains/*/) version
  [[ ${#toolchains[@]} -eq 1 && -d "${toolchains[0]}" ]] || return 1
  [[ -f "${toolchains[0]}lib/rustlib/src/rust/library/core/src/lib.rs" ]] || return 1
  version="$("${toolchains[0]}bin/rustc" --version 2>/dev/null)" || return 1
  [[ "$version" == "rustc ${toolchain%%-*} "* || "$version" == "rustc ${toolchain%%-*}-"* ]]
}

cached_toolchain_is_valid() {
  [[ -f "$1/manifest.sha256" ]] && toolchain_is_pinned "$1" \
    && toolchain_manifest "$1" | cmp -s - "$1/manifest.sha256"
}

rustup_install() {
  rustup toolchain install "$toolchain" --profile minimal --component rust-src --no-self-update >>"$run_dir/toolchain.log" 2>&1
}

remove_tree() {
  # The mode is chmod's first operand, so -- precedes it (POSIX order).
  chmod -R -- u+w "$@" && rm -rf -- "$@"
}

# Installs the pinned toolchain into a fresh staging home and swaps it in whole,
# replacing a missing or corrupt one, so a reader sees all of it or none.
# Called with the exclusive lock held. Returns 1 when the cache is unwritable.
install_cached_toolchain() {
  local version_dir="$1" home="$1/rustup" staging leftover stale=
  staging="$(mktemp -d "$version_dir/.install.XXXXXX" 2>/dev/null)" || return 1
  # Leftovers of interrupted installs; only the lock holder writes here.
  for leftover in "$version_dir"/.install.* "$version_dir"/.stale.*; do
    [[ "$leftover" == "$staging" || ! -e "$leftover" ]] || remove_tree "$leftover" || true
  done
  note "installing Rust $toolchain with rust-src into the host cache $home"
  if ! (export RUSTUP_HOME="$staging" && rustup_install); then
    remove_tree "$staging" || true
    cat "$run_dir/toolchain.log" >&2
    fail "cannot prepare required Rust $toolchain with rust-src in $home; no query was run (see $run_dir/toolchain.log)"
  fi
  if ! toolchain_is_pinned "$staging"; then
    remove_tree "$staging" || true
    fail "rustup did not install Rust $toolchain with rust-src in $home; no query was run (see $run_dir/toolchain.log)"
  fi
  toolchain_manifest "$staging" >"$staging/manifest.sha256" && chmod -R a-w "$staging" \
    || fail "cannot seal the Rust $toolchain install in $staging"
  if [[ -e "$home" ]]; then
    # A same-parent rename; the exclusive lock makes the unused name safe.
    stale="$(mktemp -u "$version_dir/.stale.XXXXXX")" && mv -T -- "$home" "$stale" \
      || fail "cannot set aside the invalid Rust $toolchain install $home"
  fi
  mv -- "$staging" "$home" || fail "cannot move the Rust $toolchain install into $home"
  if [[ -n "$stale" ]]; then remove_tree "$stale" || true; fi
}

# Uses $cache_dir/rust-$toolchain/rustup, installing it first when it is
# missing or fails verification, and keeps a shared lock on it for the rest of
# the run so no install replaces it underneath. Returns 1 when the cache is
# unusable, and this run installs its own toolchain instead.
use_cached_toolchain() {
  local version_dir="$cache_dir/rust-$toolchain" installed=
  { (umask 077 && mkdir -p "$version_dir") 2>/dev/null || [[ -d "$version_dir" ]]; } \
    && open_lock "$version_dir/lock" || return 1
  toolchain_lock_fd="$lock_fd"
  flock -s "$toolchain_lock_fd" || fail "cannot lock the host toolchain cache $version_dir"
  if ! cached_toolchain_is_valid "$version_dir/rustup"; then
    # Conversion to exclusive is not atomic: another run may install first.
    flock -x "$toolchain_lock_fd" || fail "cannot lock the host toolchain cache $version_dir"
    if ! cached_toolchain_is_valid "$version_dir/rustup"; then
      if ! install_cached_toolchain "$version_dir"; then
        exec {toolchain_lock_fd}>&-
        return 1
      fi
      installed=1
    fi
    flock -s "$toolchain_lock_fd" || fail "cannot lock the host toolchain cache $version_dir"
  fi
  export RUSTUP_HOME="$version_dir/rustup"
  if [[ -z "$installed" ]]; then
    echo "codeql-rust-local: using cached Rust $toolchain with rust-src from $RUSTUP_HOME, verified against its manifest; no rustup install ran" \
      >>"$run_dir/toolchain.log"
    note "using cached Rust $toolchain with rust-src from $RUSTUP_HOME"
  fi
}

install_run_scoped_toolchain() {
  export RUSTUP_HOME="$run_dir/rustup"
  mkdir -p "$RUSTUP_HOME" \
    || fail "cannot prepare required Rust $toolchain with rust-src in $RUSTUP_HOME; no query was run (see $run_dir/toolchain.log)"
  if ! rustup_install; then
    cat "$run_dir/toolchain.log" >&2
    fail "cannot prepare required Rust $toolchain with rust-src in $RUSTUP_HOME; no query was run (see $run_dir/toolchain.log)"
  fi
  if ! toolchain_is_pinned "$RUSTUP_HOME"; then
    fail "rustup did not install Rust $toolchain with rust-src in $RUSTUP_HOME; no query was run (see $run_dir/toolchain.log)"
  fi
}

: >"$run_dir/toolchain.log"
if [[ -n "$run_scoped_toolchain" ]]; then
  run_scoped_msg="run-scoped toolchain requested (--run-scoped-toolchain); installing Rust $toolchain with rust-src into $run_dir/rustup; host toolchain cache is unchanged"
  echo "codeql-rust-local: $run_scoped_msg" >>"$run_dir/toolchain.log"
  note "$run_scoped_msg"
  install_run_scoped_toolchain
elif [[ -z "$cache_dir" ]] || ! use_cached_toolchain; then
  note "host toolchain cache ${cache_dir:-(no HOME)} is unusable; installing Rust $toolchain for this run only"
  install_run_scoped_toolchain
fi

# CodeQL imports and evaluates on one thread unless told otherwise, which kept
# most of a suite run single-threaded. Each slot gets an equal share of the
# processors, so full slots do not oversubscribe the host.
threads="${ORBIT_CODEQL_THREADS:-}"
if [[ -z "$threads" ]]; then
  processors="$(nproc)" || fail "cannot count this host's processors; set ORBIT_CODEQL_THREADS"
  threads=$((processors / slots > 1 ? processors / slots : 1))
fi
[[ "$threads" =~ ^[1-9][0-9]*$ && "$threads" -le 1024 ]] || fail "ORBIT_CODEQL_THREADS must be from 1 through 1024; got '$threads'"

now_us() {
  local now="$EPOCHREALTIME"
  echo "${now//[!0-9]/}"
}

seconds_since() {
  local elapsed=$(($(now_us) - $1))
  printf '%d.%01d' $((elapsed / 1000000)) $((elapsed % 1000000 / 100000))
}

# Sets slot_fd and reports the queued time, or warns and runs unbounded when
# the slot locks cannot be opened.
acquire_slot() {
  local slot_dir="$cache_dir/slots" fds=() fd slot started next_report waiting= report_every=45
  # The behavior test shortens the progress interval.
  if [[ "${_ORBIT_CODEQL_WAIT_REPORT_SECONDS:-}" =~ ^[1-9][0-9]{0,3}$ ]]; then
    report_every="$_ORBIT_CODEQL_WAIT_REPORT_SECONDS"
  fi
  slot_fd=
  if [[ -n "$cache_dir" ]] && { (umask 077 && mkdir -p "$slot_dir") 2>/dev/null || [[ -d "$slot_dir" ]]; }; then
    for ((slot = 1; slot <= slots; slot++)); do
      open_lock "$slot_dir/slot-$(printf '%03d' "$slot").lock" || break
      fds+=("$lock_fd")
    done
  fi
  if [[ ${#fds[@]} -ne "$slots" ]]; then
    for fd in "${fds[@]}"; do exec {fd}>&-; done
    note "cannot open the CodeQL slot locks under ${cache_dir:-(no HOME)}; running without a host slot"
    return 0
  fi
  started="$(now_us)"
  while true; do
    for slot in "${!fds[@]}"; do
      flock -n "${fds[$slot]}" || continue
      slot_fd="${fds[$slot]}"
      for fd in "${fds[@]}"; do [[ "$fd" == "$slot_fd" ]] || exec {fd}>&-; done
      note "acquired CodeQL slot $((slot + 1)) of $slots after queueing $(seconds_since "$started")s"
      return 0
    done
    if [[ -z "$waiting" ]]; then
      note "waiting for a CodeQL slot (slots=$slots, slot_dir=$slot_dir)"
      waiting=1
      next_report=$(($(now_us) + report_every * 1000000))
    elif (($(now_us) >= next_report)); then
      note "still waiting for a CodeQL slot (elapsed $(seconds_since "$started")s)"
      next_report=$(($(now_us) + report_every * 1000000))
    fi
    sleep 0.5
  done
}
acquire_slot

common=("--common-caches=$run_dir/codeql-cache" "--logdir=$run_dir/codeql-logs")
database="$run_dir/database"
create_status=0
phase_started="$(now_us)"
codeql database create "$database" --language=rust --build-mode=none \
  "--source-root=$repo_root" "--codescanning-config=$run_dir/codeql-config.yml" \
  "--ram=$ram" "--threads=$threads" "${common[@]}" >"$run_dir/extraction.log" 2>&1 || create_status=$?
note "extraction took $(seconds_since "$phase_started")s with $threads threads"

# Extractor warnings may only be in database/log, not the console stream.
# Reject all extraction warnings/errors as well as explicit fallback messages:
# an unknown new warning must not turn an incomplete database into acceptance.
bad_extraction='semantic (analyzer|analysis).*(unavailable|skip|disabl|fail)|macro expansion.*(skip|disabl|unavailable|fail)|(skip|disabl).*(semantic|macro expansion)|(^|[[:space:]]|\[)(WARN(ING)?|ERROR|FATAL)([[:space:]]|:|\]|$)'
logs=("$run_dir/extraction.log" "$run_dir/codeql-logs")
if [[ -d "$database/log" ]]; then logs+=("$database/log"); fi
scan_status=0
grep -rEin "$bad_extraction" "${logs[@]}" >"$run_dir/extraction-problems.log" || scan_status=$?
if [[ "$scan_status" -eq 0 ]]; then
  cat "$run_dir/extraction-problems.log" >&2
  fail "incomplete Rust extraction (prepared Rust $toolchain with rust-src); semantic analysis must not be skipped. No query was run; inspect $run_dir/extraction.log and extractor logs for the requested version/cause"
elif [[ "$scan_status" -ne 1 ]]; then
  fail "cannot inspect extraction logs for Rust $toolchain; no query was run"
fi
if [[ "$create_status" -ne 0 ]]; then
  cat "$run_dir/extraction.log" >&2
  fail "extraction failed with exit $create_status using Rust $toolchain; no query was run"
fi
# Sources edited while extraction read them leave a database of neither version.
require_stable_sources "extraction had finished; no query was run"

phase_started="$(now_us)"
if ! codeql database analyze "$database" "$query" "--ram=$ram" "--threads=$threads" \
  --format=sarifv2.1.0 "--output=$run_dir/results.sarif" \
  --no-default-compilation-cache "--compilation-cache=$run_dir/query-cache" \
  "${common[@]}" >"$run_dir/analysis.log" 2>&1; then
  cat "$run_dir/analysis.log" >&2
  fail "query analysis failed; any partial SARIF is unusable (see $run_dir/analysis.log)"
fi
[[ -s "$run_dir/results.sarif" ]] || fail "query produced no SARIF; see $run_dir/analysis.log"
note "query analysis took $(seconds_since "$phase_started")s with $threads threads"
# The SARIF is evidence only for sources that held still until it was written.
require_stable_sources "extraction and analysis had finished"
if [[ -n "$slot_fd" ]]; then exec {slot_fd}>&-; fi

# The evidence of a passing run is its logs, configuration, database/log,
# database/src.zip and SARIF. The dataset and build scratch only cost disk; a
# failed run exits above and keeps everything for diagnosis.
shopt -s nullglob
pruned=("$database"/db-* "$CARGO_TARGET_DIR" "$CARGO_HOME" "$TMPDIR" "$XDG_CACHE_HOME" \
  "$run_dir/codeql-cache" "$run_dir/query-cache")
if [[ "$RUSTUP_HOME" == "$run_dir/rustup" ]]; then pruned+=("$RUSTUP_HOME"); fi
rm -rf -- "${pruned[@]}" || note "could not remove all of the database dataset and build scratch in $run_dir"
if [[ -n "$inputs" ]]; then printf '%s\n' "$inputs" >"$run_dir/inputs.sha256"; fi
echo "codeql-rust-local: analysis completed; inspect rule and affected locations in $run_dir/results.sarif"
