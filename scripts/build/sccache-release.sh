#!/usr/bin/env bash
# Pinned sccache release metadata and verified installer.
#
# Sourced by scripts/build/compiler-cache.sh and
# scripts/build/bench-compiler-cache.sh so the version, SHA-256 digests,
# extraction rules and rename install live in one place.
# Not part of rustc-compiler-cache.sh: that wrapper runs for every rustc call
# and stays self-contained.

SCCACHE_VERSION="v0.17.0"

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

sccache_release_url() {
  printf 'https://github.com/mozilla/sccache/releases/download/%s/%s\n' "$SCCACHE_VERSION" "$1"
}

# Download, verify, extract only the expected regular-file member, and install
# it to <dest> by rename. Returns non-zero without caller-prefixed messages so
# each caller keeps its own reporting and failure policy.
#
# Arguments: <dest> <asset> <checksum> [tmp-parent]
# Return codes:
#   0  installed
#   1  failed to create temporary download directory
#   2  curl download failed
#   3  neither sha256sum nor shasum found
#   4  SHA-256 verification failed or mismatched
#   5  tar extraction failed or member missing / not a regular file
#   6  creating destination directory, staging, or renaming failed
install_sccache_release() (
  local dest="$1" asset="$2" checksum="$3" tmp_parent="${4:-}"
  local url tmp="" actual member bindir staged=""
  url="$(sccache_release_url "$asset")"
  # A subshell-scoped EXIT trap preserves the caller's trap and cleans up even
  # when errexit is disabled by the caller (e.g. inside `if ! ...`).
  trap '[[ -z "$tmp" ]] || rm -rf "$tmp"; [[ -z "$staged" ]] || rm -f "$staged"' EXIT
  if [[ -n "$tmp_parent" ]]; then
    tmp="$(mktemp -d "$tmp_parent/download.XXXXXX")" || return 1
  else
    tmp="$(mktemp -d)" || return 1
  fi
  curl -fsSL "$url" -o "$tmp/$asset" || return 2
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum "$tmp/$asset")" || return 4
  elif command -v shasum >/dev/null 2>&1; then
    actual="$(shasum -a 256 "$tmp/$asset")" || return 4
  else
    return 3
  fi
  [[ "${actual%% *}" == "$checksum" ]] || return 4
  member="${asset%.tar.gz}/sccache"
  tar -xzf "$tmp/$asset" -C "$tmp" "$member" || return 5
  [[ -f "$tmp/$member" && ! -L "$tmp/$member" ]] || return 5
  bindir="${dest%/*}"
  [[ "$bindir" != "$dest" ]] || bindir=.
  [[ -n "$bindir" ]] || bindir=/
  mkdir -p "$bindir" || return 6
  # Install by rename so an interrupted copy never leaves a partial binary
  # at $dest that a lookup would accept as runnable.
  staged="$bindir/.sccache.tmp.$$"
  cp "$tmp/$member" "$staged" || return 6
  chmod +x "$staged" || return 6
  mv -f "$staged" "$dest" || return 6
  staged=""
)
