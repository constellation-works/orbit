#!/usr/bin/env bash
# rustc wrapper that uses sccache in Orbit's write-capable worker sandboxes.
#
# Cargo invokes this as: rustc-compiler-cache.sh <rustc> [args...]
# It must never write to stdout (that stream is rustc's). Missing or unusable
# cache degrades to ordinary rustc. [ORB-11259] [ORB-11755]
#
# Workers share one cache folder and may write all of it. So nothing in that
# folder is ever started as a program, and a build outside a sandbox takes no
# compiled output from it: it runs ordinary rustc.
#
# The other compiler-cache scripts source this file for the functions below, so
# they follow the same rules. The file stays self-contained because tests and
# benchmarks copy it alone into their trees.
set -euo pipefail

worker_cache_root() {
  printf '%s\n' "${HOME:-}/.orbit/cache"
}

# Workers may read this folder and not write it.
sccache_install_dir() {
  printf '%s\n' "${CARGO_HOME:-${HOME:-}/.cargo}/bin"
}

# Print $1 with every link resolved; a tail that does not exist yet is kept.
physical_path() {
  local path="$1" tail="" name link hops=0
  [[ "$path" == /* ]] || path="$PWD/$path"
  while :; do
    while [[ "$path" == */ && "$path" != / ]]; do path="${path%/}"; done
    if [[ -L "$path" ]]; then
      hops=$((hops + 1))
      [[ "$hops" -le 40 ]] || return 1
      link="$(readlink "$path")" || return 1
      if [[ "$link" == /* ]]; then path="$link"; else path="${path%/*}/$link"; fi
    elif [[ -d "$path" ]]; then
      path="$(cd -P -- "$path" 2>/dev/null && pwd -P)" || return 1
      printf '%s%s\n' "${path%/}" "$tail"
      return 0
    else
      name="${path##*/}"
      [[ "$name" != .. ]] || return 1
      tail="/$name$tail"
      path="${path%/*}"
      [[ -n "$path" ]] || path=/
    fi
  done
}

# True when $1 is the workers' cache folder or lies in it, through any link. A
# path that cannot be resolved counts as inside.
in_worker_cache() {
  local path root shared
  shared="$(worker_cache_root)"
  path="$(physical_path "$1")" || return 0
  root="$(physical_path "$shared")" || return 0
  while [[ -n "$path" ]]; do
    if [[ "$path" == "$root" || "$path" -ef "$shared" ]]; then return 0; fi
    path="${path%/*}"
  done
  return 1
}

# A worker sandbox leaves the Orbit folder read-only and grants only the cache
# below it. The user who owns the folder can write it everywhere else.
in_worker_sandbox() {
  local probe="${HOME:-}/.orbit"
  [[ -n "${HOME:-}" ]] || return 1
  [[ -d "$probe" ]] || probe="$HOME"
  [[ ! -w "$probe" ]]
}

resolve_sccache() {
  local candidate
  if [[ -n "${ORBIT_COMPILER_CACHE_BIN:-}" && -x "${ORBIT_COMPILER_CACHE_BIN}" ]]; then
    candidate="${ORBIT_COMPILER_CACHE_BIN}"
  else
    candidate="$(sccache_install_dir)/sccache"
  fi
  [[ -f "$candidate" && -x "$candidate" ]] || return 1
  ! in_worker_cache "$candidate" || return 1
  printf '%s\n' "$candidate"
}

# Print the cache folder this build may use, or fail. ORBIT_COMPILER_CACHE=1
# with an SCCACHE_DIR of its own turns the cache on outside a sandbox, for a
# measurement.
resolve_cache_dir() {
  if in_worker_sandbox; then
    printf '%s\n' "${SCCACHE_DIR:-$(worker_cache_root)/compiler}"
  elif [[ "${ORBIT_COMPILER_CACHE:-}" == "1" && -n "${SCCACHE_DIR:-}" ]] \
    && ! in_worker_cache "$SCCACHE_DIR"; then
    printf '%s\n' "$SCCACHE_DIR"
  else
    return 1
  fi
}

# The daemon socket for cache folder $1. A sandbox on Linux has a private /tmp,
# so each one gets its own daemon. Outside, /tmp is shared with macOS workers, so
# a measurement's daemon has its socket beside its own cache.
default_server_uds() {
  if [[ -n "${ORBIT_COMPILER_CACHE_SERVER_UDS:-}" ]]; then
    printf '%s\n' "$ORBIT_COMPILER_CACHE_SERVER_UDS"
  elif in_worker_sandbox; then
    printf '/tmp/orbit-sccache.sock\n'
  else
    printf '%s/sccache.sock\n' "$1"
  fi
}

# Sourced: the caller wants the functions only.
[[ "${BASH_SOURCE[0]}" == "$0" ]] || return 0

# Tests may override these aliases to avoid sharing host-global /tmp paths.
# Managed Linux sandboxes use the defaults below.
STABLE_SRC="${ORBIT_COMPILER_CACHE_STABLE_SRC:-/tmp/orbit-workspace}"
STABLE_TGT="${ORBIT_COMPILER_CACHE_STABLE_TGT:-/tmp/orbit-build}"

debug() {
  if [[ "${ORBIT_COMPILER_CACHE_DEBUG:-}" == "1" ]]; then
    printf 'orbit-compiler-cache: %s\n' "$*" >&2
  fi
}

if [[ "${ORBIT_COMPILER_CACHE:-}" == "0" ]]; then
  debug "disabled by ORBIT_COMPILER_CACHE=0"
  exec "$@"
fi

if [[ -z "${HOME:-}" ]]; then
  debug "HOME unset; using rustc"
  exec "$@"
fi

if ! cache_dir="$(resolve_cache_dir)"; then
  debug "outside a worker sandbox; using rustc"
  exec "$@"
fi

if ! cache_bin="$(resolve_sccache)"; then
  debug "no sccache in $(sccache_install_dir); using rustc"
  exec "$@"
fi

if [[ ! -d "$cache_dir" ]]; then
  if ! mkdir -p -- "$cache_dir" 2>/dev/null; then
    debug "cannot create $cache_dir; using rustc"
    exec "$@"
  fi
fi

if [[ ! -w "$cache_dir" ]]; then
  debug "$cache_dir is not writable; using rustc"
  exec "$@"
fi

script_dir="$(cd "$(dirname "$0")" && pwd -P)"
repo_root="$(cd "$script_dir/../.." && pwd -P)"
orig_cwd="$(pwd -P)"
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  target_real="${CARGO_TARGET_DIR}"
  if [[ "$target_real" != /* ]]; then
    target_real="${orig_cwd}/${target_real}"
  fi
else
  target_real="${repo_root}/target"
fi

file_id() {
  local path="$1"
  if stat -L -c '%d:%i' "$path" >/dev/null 2>&1; then
    stat -L -c '%d:%i' "$path"
  else
    stat -L -f '%d:%i' "$path"
  fi
}

same_inode() {
  local first_path="$1" second_path="$2"
  [[ -e "$first_path" && -e "$second_path" ]] || return 1
  [[ "$(file_id "$first_path")" == "$(file_id "$second_path")" ]]
}

# Source and target aliasing are independent. A private custom CARGO_TARGET_DIR
# that is not bind-mounted at STABLE_TGT used to skip *all* rewriting, so
# worktree prefixes stayed in argv, CARGO_* env, and cwd — silent cache misses.
# sccache hashes rustc cwd and the input path; --out-dir is excluded from the
# key, so source/cwd normalization is enough for reuse when outputs stay private.
source_aliased=0
target_aliased=0
if same_inode "$STABLE_SRC/Cargo.toml" "$repo_root/Cargo.toml"; then
  source_aliased=1
fi
if same_inode "$STABLE_TGT" "$target_real"; then
  target_aliased=1
fi

# Managed Linux sandboxes bind the worktree and its target/ at stable /tmp
# paths so sccache keys do not include the jrun worktree prefix.
rewrite_value() {
  local value="$1"
  if [[ "$target_aliased" -eq 1 && -n "$target_real" && ( "$value" == "$target_real" || "$value" == "$target_real/"* ) ]]; then
    printf '%s%s' "$STABLE_TGT" "${value#"$target_real"}"
    return
  fi
  if [[ "$source_aliased" -eq 1 && ( "$value" == "$repo_root" || "$value" == "$repo_root/"* ) ]]; then
    printf '%s%s' "$STABLE_SRC" "${value#"$repo_root"}"
    return
  fi
  printf '%s' "$value"
}

if [[ "$source_aliased" -eq 1 || "$target_aliased" -eq 1 ]]; then
  debug "rewriting paths onto source=$source_aliased ($STABLE_SRC) target=$target_aliased ($STABLE_TGT)"
  rewritten=()
  for arg in "$@"; do
    # The sentinel prevents command substitution from trimming input LF bytes.
    new="$(rewrite_value "$arg"; printf '\001')"
    # Strip it first: Bash 3.2 keeps it when that happens inside the append.
    new="${new%$'\001'}"
    rewritten+=("$new")
  done
  set -- "${rewritten[@]}"
  # Bash 3.2 lacks array loading, and macOS env does not provide GNU env -0.
  # compgen emits exported names without touching their values, so indirect
  # expansion keeps spaces, equals signs, newlines, and empty values intact.
  # Relative compiler args are left relative: after a stable-src chdir they
  # resolve to the same files, and rewriting them to the original worktree
  # absolute path would re-introduce unique prefixes into sccache's key.
  while IFS= read -r name; do
    case "$name" in
      # Daemon endpoints are shared with the status command, not cache keys.
      ""|PWD|OLDPWD|SCCACHE_SERVER_UDS|ORBIT_COMPILER_CACHE_SERVER_UDS) continue ;;
    esac
    value="${!name}"
    # Keep the sentinel through command substitution, then remove only it.
    new="$(rewrite_value "$value"; printf '\001')"
    new="${new%$'\001'}"
    if [[ "$new" != "$value" ]]; then
      export "${name}=${new}"
    fi
  done < <(compgen -e)
  if [[ "$source_aliased" -eq 1 && "$target_aliased" -eq 0 ]]; then
    debug "custom CARGO_TARGET_DIR is not aliased to $STABLE_TGT; source/cwd only"
  fi
fi

# sccache hashes rustc cwd into the rustc cache key (and embeds it in rlibs).
# Bubblewrap --chdir stays on the real worktree so the provider agent cwd is
# unchanged; only this rustc wrapper remaps compiler cwd onto the stable
# source mount. Preserve a nested suffix (crates/foo) so relative rustc
# inputs keep their referent. Do not move an unrelated cwd onto the repo root.
if [[ "$source_aliased" -eq 1 ]]; then
  dest_cwd=""
  case "$orig_cwd" in
    "$STABLE_SRC" | "$STABLE_SRC"/*)
      dest_cwd="$orig_cwd"
      ;;
    "$repo_root")
      dest_cwd="$STABLE_SRC"
      ;;
    "$repo_root"/*)
      dest_cwd="$STABLE_SRC${orig_cwd#"$repo_root"}"
      ;;
  esac
  if [[ -n "$dest_cwd" && "$orig_cwd" != "$dest_cwd" ]]; then
    if cd "$dest_cwd"; then
      export PWD="$dest_cwd"
      debug "cwd normalized $orig_cwd -> $dest_cwd"
    else
      debug "cannot chdir to $dest_cwd; keeping $orig_cwd"
    fi
  fi
fi

export SCCACHE_DIR="$cache_dir"
export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-5G}"
# sccache v0.17.0 does not use SCCACHE_BASEDIRS for rustc; retain this export
# for sccache's non-Rust compatibility. Rust path normalization is performed by
# the STABLE_SRC/STABLE_TGT rewrite above when the stable mounts are available.
export SCCACHE_BASEDIRS="${SCCACHE_BASEDIRS:-$STABLE_SRC:$STABLE_TGT:$repo_root:$target_real}"

# Compile in the client process so a daemon in another mount namespace cannot
# write artifacts through that namespace's /tmp/orbit-workspace bind. Honor an
# explicit operator override (including SCCACHE_CLIENT_SIDE=0 for reproducing
# the shared-daemon missing-artifact failure).
if [[ -z "${SCCACHE_CLIENT_SIDE+x}" ]]; then
  export SCCACHE_CLIENT_SIDE=1
fi
# A socket per namespace, unless the operator picked a TCP port or socket. Linux
# sandboxes share the host network: one TCP daemon would compile through another
# namespace's stable mounts.
if [[ -z "${SCCACHE_SERVER_UDS:-}" && -z "${SCCACHE_SERVER_PORT:-}" ]]; then
  # Keep the sentinel through command substitution so trailing LF bytes survive.
  SCCACHE_SERVER_UDS="$(default_server_uds "$cache_dir" && printf '\001')"
  SCCACHE_SERVER_UDS="${SCCACHE_SERVER_UDS%$'\n\001'}"
  export SCCACHE_SERVER_UDS
fi

debug "enabled bin=$cache_bin dir=$cache_dir client_side=${SCCACHE_CLIENT_SIDE-} uds=${SCCACHE_SERVER_UDS-}"
exec "$cache_bin" "$@"
