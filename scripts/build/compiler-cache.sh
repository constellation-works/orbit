#!/usr/bin/env bash
# Host compiler-cache operator surface [ORB-11259].
#
# Owns $HOME/.orbit/cache/compiler, the folder worker sandboxes share, and the
# sccache program in $CARGO_HOME/bin, which workers may run but not write.
# Does not share CARGO_TARGET_DIR, does not touch live workers, and does
# not apt-install packages.
#
# Usage:
#   scripts/build/compiler-cache.sh status
#   scripts/build/compiler-cache.sh setup [--install]
#   scripts/build/compiler-cache.sh remove [--yes]
set -euo pipefail

# The wrapper's own lookup: worker_cache_root, sccache_install_dir,
# in_worker_sandbox, resolve_sccache, resolve_cache_dir, default_server_uds.
# shellcheck source=scripts/build/rustc-compiler-cache.sh
case "${BASH_SOURCE[0]}" in
  */*) source "${BASH_SOURCE[0]%/*}/rustc-compiler-cache.sh" ;;
  *) source ./rustc-compiler-cache.sh ;;
esac

SCCACHE_VERSION="v0.17.0"
DEFAULT_SIZE="5G"

usage() {
  cat <<'EOF'
Usage: scripts/build/compiler-cache.sh <status|setup|remove> [--install|--yes]

status   Show whether the rustc wrapper would enable sccache, and cache stats.
setup    Create $HOME/.orbit/cache/compiler. With --install, verify a pinned
         sccache archive and install into $CARGO_HOME/bin (default
         $HOME/.cargo/bin), which workers may run but not write.
remove   Delete the compiler cache directory. Refuses unless --yes is passed.
EOF
}

die() {
  printf 'compiler-cache: %s\n' "$*" >&2
  exit 1
}

require_home() {
  [[ -n "${HOME:-}" ]] || die "HOME is unset"
}

cache_root() {
  require_home
  worker_cache_root
}

compiler_dir() {
  printf '%s/compiler\n' "$(cache_root)"
}

# An earlier version installed the program here, where workers could write.
report_old_program() {
  local old
  old="$(cache_root)/bin/sccache"
  [[ -e "$old" || -L "$old" ]] || return 0
  printf 'compiler-cache: %s is no longer used: workers could write that folder.\n' "$old"
  printf '  Do not move or run it. Install a verified copy with setup --install, then delete it.\n'
}

sccache_asset() {
  local os arch target checksum
  os="$(uname -s)"
  arch="$(uname -m)"
  # SHA-256 digests from the v0.17.0 release assets; update with SCCACHE_VERSION.
  # https://api.github.com/repos/mozilla/sccache/releases/tags/v0.17.0
  case "${os}/${arch}" in
    Linux/x86_64 | Linux/amd64)
      target="x86_64-unknown-linux-musl"
      checksum="67c4a96dd237c1f518f6b36083f270f9976d516f1e57fce891755ea782e50006"
      ;;
    Linux/aarch64 | Linux/arm64)
      target="aarch64-unknown-linux-musl"
      checksum="821a86343191aa1cbab74bd42f9e93c9a63bf85e4742945f40d3ae84193c1c77"
      ;;
    Darwin/x86_64 | Darwin/amd64)
      target="x86_64-apple-darwin"
      checksum="c2144cafbfe3d22e34ae637f9974ce53613543ac19477fdb287df22ea3668261"
      ;;
    Darwin/arm64 | Darwin/aarch64)
      target="aarch64-apple-darwin"
      checksum="0c560bfba31aef5bdfb4fb3d2677f6e61d71c5c00952f2a83344f47aa31f00f1"
      ;;
    *)
      return 1
      ;;
  esac
  printf 'sccache-%s-%s.tar.gz %s\n' "$SCCACHE_VERSION" "$target" "$checksum"
}

cmd_status() {
  if [[ $# -ne 0 ]]; then
    die "unknown status flag: $1"
  fi
  local dir wrapper rustc_wrapper cache_bin cache_size server_uds here=true
  if ! dir="$(resolve_cache_dir)"; then
    here=false
    dir="$(compiler_dir)"
  fi
  cache_size="${SCCACHE_CACHE_SIZE:-$DEFAULT_SIZE}"
  server_uds="${SCCACHE_SERVER_UDS:-}"
  if [[ -z "$server_uds" && -z "${SCCACHE_SERVER_PORT:-}" ]]; then
    if [[ "$here" == true ]]; then
      # Keep the sentinel through command substitution so trailing LF bytes survive.
      server_uds="$(default_server_uds "$dir" && printf '\001')"
      server_uds="${server_uds%$'\n\001'}"
    else
      server_uds="<unset, one per worker sandbox>"
    fi
  fi
  wrapper="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/scripts/build/rustc-compiler-cache.sh"
  rustc_wrapper="${RUSTC_WRAPPER:-}"
  printf 'compiler-cache status\n'
  printf '  cache_dir:          %s\n' "$dir"
  printf '  cache_dir_exists:   %s\n' "$([[ -d "$dir" ]] && echo yes || echo no)"
  printf '  cache_dir_writable: %s\n' "$([[ -d "$dir" && -w "$dir" ]] && echo yes || echo no)"
  printf '  wrapper:            %s\n' "$wrapper"
  printf '  RUSTC_WRAPPER:      %s\n' "${rustc_wrapper:-<unset>}"
  printf '  SCCACHE_DIR:        %s\n' "${SCCACHE_DIR:-<unset, wrapper default $dir>}"
  printf '  SCCACHE_CACHE_SIZE: %s (configured wrapper limit)\n' "$cache_size"
  printf '  ORBIT_COMPILER_CACHE=%s\n' "${ORBIT_COMPILER_CACHE:-<unset>}"
  printf '  SCCACHE_CLIENT_SIDE:  %s\n' "${SCCACHE_CLIENT_SIDE:-<unset, wrapper default 1>}"
  printf '  SCCACHE_SERVER_UDS:   %s\n' "${server_uds:-<unset, using TCP>}"
  printf '  SCCACHE_SERVER_PORT:  %s\n' "${SCCACHE_SERVER_PORT:-<unset>}"
  if cache_bin="$(resolve_sccache)"; then
    printf '  sccache:            %s\n' "$cache_bin"
    printf '  sccache_version:    %s\n' "$("$cache_bin" --version 2>/dev/null || echo unknown)"
    # The wrapper creates a missing cache dir (mkdir -p) before checking
    # writability, so a not-yet-created dir under a writable ancestor is usable.
    cache_usable=false
    if [[ -d "$dir" && -w "$dir" ]]; then
      cache_usable=true
    elif [[ ! -e "$dir" ]]; then
      ancestor="$dir"
      # A trailing slash makes -L follow the link instead of testing it.
      while [[ "$ancestor" == */ && "$ancestor" != / ]]; do ancestor="${ancestor%/}"; done
      # Stop at a dangling link: mkdir -p cannot create it or anything below it.
      while [[ ! -e "$ancestor" && ! -L "$ancestor" ]]; do
        ancestor="$(dirname -- "$ancestor")"
      done
      [[ -d "$ancestor" && -w "$ancestor" ]] && cache_usable=true
    fi
    if [[ "${ORBIT_COMPILER_CACHE:-}" == "0" ]]; then
      printf '  effective:          disabled by ORBIT_COMPILER_CACHE=0; wrapper falls back to rustc\n'
      report_old_program
      return 0
    elif [[ "$here" == false ]]; then
      printf '  effective:          off for builds started here, outside a worker sandbox; they run rustc\n'
      printf '  worker sandboxes:   %s\n' "$([[ "$cache_usable" == true ]] && echo 'enabled' || echo 'cache not usable; they run rustc')"
      report_old_program
      return 0
    elif [[ "$cache_usable" == true ]]; then
      printf '  effective:          enabled (wrapper will exec sccache)\n'
    else
      printf '  effective:          sccache present but cache not usable; wrapper falls back to rustc\n'
      report_old_program
      return 0
    fi
    printf '  daemon stats: Max cache size is the running daemon limit; a changed configured limit requires restarting that daemon.\n'
    (
      export SCCACHE_DIR="$dir" SCCACHE_CACHE_SIZE="$cache_size"
      export SCCACHE_CLIENT_SIDE="${SCCACHE_CLIENT_SIDE-1}"
      if [[ -n "$server_uds" ]]; then
        export SCCACHE_SERVER_UDS="$server_uds"
      else
        unset SCCACHE_SERVER_UDS
      fi
      "$cache_bin" --show-stats 2>/dev/null || true
    )
  else
    printf '  sccache:            not found in %s\n' "$(sccache_install_dir)"
    printf '  effective:          disabled (ordinary rustc)\n'
  fi
  report_old_program
}

install_sccache() (
  local bindir asset_info asset checksum actual url tmp dest member
  bindir="$(sccache_install_dir)"
  ! in_worker_cache "$bindir" || die "$bindir lies in the folder workers may write; set CARGO_HOME to another place"
  dest="$bindir/sccache"
  asset_info="$(sccache_asset)" || die "no pinned sccache asset for $(uname -s)/$(uname -m)"
  read -r asset checksum <<< "$asset_info"
  url="https://github.com/mozilla/sccache/releases/download/${SCCACHE_VERSION}/${asset}"
  tmp="$(mktemp -d)"
  # A subshell-scoped EXIT trap also runs when errexit aborts curl, hashing or tar.
  trap 'rm -rf "$tmp"' EXIT
  printf 'compiler-cache: downloading %s\n' "$url"
  curl -fsSL "$url" -o "$tmp/$asset"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$tmp/$asset")"
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$tmp/$asset")"
  else
    die "SHA-256 verification requires sha256sum or shasum"
  fi
  [[ "${actual%% *}" == "$checksum" ]] || die "SHA-256 mismatch for $asset"
  member="${asset%.tar.gz}/sccache"
  tar -xzf "$tmp/$asset" -C "$tmp" "$member"
  [[ -f "$tmp/$member" && ! -L "$tmp/$member" ]] || die "extracted sccache binary missing or not a regular file"
  mkdir -p "$bindir"
  # Install by rename so an interrupted copy never leaves a partial binary
  # at $dest that resolve_sccache would accept as runnable.
  staged="$bindir/.sccache.tmp.$$"
  cp "$tmp/$member" "$staged"
  chmod +x "$staged"
  mv -f "$staged" "$dest"
  "$dest" --version
)

cmd_setup() {
  local install=0
  local arg
  for arg in "$@"; do
    case "$arg" in
      --install) install=1 ;;
      *) die "unknown setup flag: $arg" ;;
    esac
  done
  local dir
  dir="$(compiler_dir)"
  if ! mkdir -p "$dir" 2>/dev/null; then
    die "cannot create $dir (read-only or missing grant). Run setup on the host, not inside a sandboxed worker. Linux implementer sandboxes write this path only after the Orbit binary with the host-cache grant is deployed."
  fi
  printf 'compiler-cache: created %s\n' "$dir"
  if [[ "$install" -eq 1 ]]; then
    install_sccache
  elif ! resolve_sccache >/dev/null; then
    printf 'compiler-cache: no sccache in %s. Re-run with --install to download %s,\n' "$(sccache_install_dir)" "$SCCACHE_VERSION"
    printf '  or put your own copy there (user-level; no apt required).\n'
  fi
  report_old_program
  cat <<EOF
compiler-cache: setup complete.

Workers detect effectiveness with:
  make compiler-cache-status
  # inside the worker, after a cargo build; queries the wrapper's daemon endpoint

The committed rustc wrapper enables sccache in a write-capable worker sandbox when:
  - sccache is at $(sccache_install_dir)/sccache
  - $dir is writable
Builds outside a sandbox run ordinary rustc: they take no output that a worker could have written.

Disable without uninstalling: chmod a-w "$dir" (chmod u+w to re-enable)
For an environment opt-out, workers need ORBIT_COMPILER_CACHE in execution.env.pass
and ORBIT_COMPILER_CACHE=0 in the launching Orbit process environment.
Bounded retention: SCCACHE_CACHE_SIZE=${SCCACHE_CACHE_SIZE:-$DEFAULT_SIZE} (sccache LRU)
Worker size overrides need SCCACHE_CACHE_SIZE in execution.env.pass; see docs/runbooks/RB-05-compiler-cache.md.
Remove: scripts/build/compiler-cache.sh remove --yes
EOF
}

cmd_remove() {
  local yes=0
  local arg
  for arg in "$@"; do
    case "$arg" in
      --yes) yes=1 ;;
      *) die "unknown remove flag: $arg" ;;
    esac
  done
  [[ "$yes" -eq 1 ]] || die "refusing to delete $(compiler_dir) without --yes"
  local dir
  dir="$(compiler_dir)"
  if [[ -e "$dir" ]]; then
    rm -rf "$dir"
    printf 'compiler-cache: removed %s\n' "$dir"
  else
    printf 'compiler-cache: %s already absent\n' "$dir"
  fi
}

main() {
  require_home
  local cmd="${1:-}"
  shift || true
  case "$cmd" in
    status) cmd_status "$@" ;;
    setup) cmd_setup "$@" ;;
    remove) cmd_remove "$@" ;;
    -h | --help | help | "") usage ;;
    *)
      usage >&2
      die "unknown command: $cmd"
      ;;
  esac
}

main "$@"
