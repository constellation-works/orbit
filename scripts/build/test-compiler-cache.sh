#!/usr/bin/env bash
# Fallback and enablement tests for scripts/build/rustc-compiler-cache.sh [ORB-11259] [ORB-11755] [ORB-11767].
# No full crate compile: the wrapper is a rustc argv passthrough.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
WRAPPER="$ROOT/scripts/build/rustc-compiler-cache.sh"
if ! NS_REAL_CARGO="$(command -v cargo)"; then
  printf 'test-compiler-cache: FAIL: cargo is required for the offline lockfile fixture\n' >&2
  exit 1
fi
if ! NS_REAL_PYTHON="$(command -v python3)"; then
  printf 'test-compiler-cache: FAIL: python3 is required\n' >&2
  exit 1
fi
TMP="$(cd "$(mktemp -d)" && pwd -P)"
NS_REAL_HOME="$HOME"
export NS_REAL_CARGO NS_REAL_HOME NS_REAL_PYTHON
# A case that stages a worker's view leaves a read-only folder when it fails.
trap 'chmod -R u+w "$TMP"; rm -rf "$TMP"' EXIT

fail() {
  printf 'test-compiler-cache: FAIL: %s\n' "$*" >&2
  exit 1
}

assert_eq() {
  local got="$1" want="$2" msg="$3"
  [[ "$got" == "$want" ]] || fail "$msg: got '$got' want '$want'"
}

file_id() {
  if stat -L -c '%d:%i' "$1" >/dev/null 2>&1; then
    stat -L -c '%d:%i' "$1"
  else
    stat -L -f '%d:%i' "$1"
  fi
}

mkdir -p "$TMP/bin"
# Fake rustc: records argv and exits 0.
cat > "$TMP/bin/rustc" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" > "${FAKE_RUSTC_LOG}"
exit "${FAKE_RUSTC_EXIT_STATUS:-0}"
EOF
chmod +x "$TMP/bin/rustc"

# Fake sccache kept off PATH; tests opt in through ORBIT_COMPILER_CACHE_BIN.
cat > "$TMP/sccache" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" > "${FAKE_SCCACHE_LOG}"
if [[ -n "${FAKE_SCCACHE_ARGS0:-}" ]]; then
  printf '%s\0' "$@" > "$FAKE_SCCACHE_ARGS0"
fi
if [[ -n "${FAKE_SCCACHE_SERVER_UDS_RAW:-}" ]]; then
  if [[ -n "${SCCACHE_SERVER_UDS+x}" ]]; then
    printf '%s' "$SCCACHE_SERVER_UDS" > "$FAKE_SCCACHE_SERVER_UDS_RAW"
  else
    rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW"
  fi
fi
{
  printf 'SCCACHE_DIR=%s\n' "${SCCACHE_DIR-}"
  printf 'SCCACHE_CACHE_SIZE=%s\n' "${SCCACHE_CACHE_SIZE-}"
  printf 'SCCACHE_BASEDIRS=%s\n' "${SCCACHE_BASEDIRS-}"
  printf 'SCCACHE_CLIENT_SIDE=%s\n' "${SCCACHE_CLIENT_SIDE-}"
  printf 'SCCACHE_SERVER_UDS=%s\n' "${SCCACHE_SERVER_UDS-}"
  printf 'SCCACHE_SERVER_PORT=%s\n' "${SCCACHE_SERVER_PORT-}"
  printf 'CARGO_TARGET_DIR=%s\n' "${CARGO_TARGET_DIR-}"
  printf 'PWD=%s\n' "${PWD-}"
} > "${FAKE_SCCACHE_ENV:-/dev/null}"
pwd > "${FAKE_SCCACHE_CWD:-/dev/null}"
printf '%s' "${CACHE_ENV_SPACES-}" > "${FAKE_SCCACHE_SPACES:-/dev/null}"
printf '%s' "${CACHE_ENV_EQUALS-}" > "${FAKE_SCCACHE_EQUALS:-/dev/null}"
printf '%s' "${CACHE_ENV_MULTILINE-}" > "${FAKE_SCCACHE_MULTILINE:-/dev/null}"
printf '%s' "${CACHE_ENV_EMPTY-}" > "${FAKE_SCCACHE_EMPTY:-/dev/null}"
printf '%s' "${CACHE_ENV_TRAILING_ONE-}" > "${FAKE_SCCACHE_TRAILING_ONE:-/dev/null}"
printf '%s' "${CACHE_ENV_TRAILING_MANY-}" > "${FAKE_SCCACHE_TRAILING_MANY:-/dev/null}"
printf '%s' "${CACHE_ENV_BOUNDARY-}" > "${FAKE_SCCACHE_BOUNDARY:-/dev/null}"
printf '%s' "${CACHE_ENV_SOURCE_BOUNDARY-}" > "${FAKE_SCCACHE_SOURCE_BOUNDARY:-/dev/null}"
case "${1:-}" in
  --version) printf 'sccache fixture\n'; exit 0 ;;
  --show-stats) printf 'Max cache size %s\n' "$SCCACHE_CACHE_SIZE"; exit 0 ;;
esac
exec "$@"
EOF
chmod +x "$TMP/sccache"

export HOME="$TMP/home"
mkdir -p "$HOME"
unset SCCACHE_DIR SCCACHE_CACHE_SIZE ORBIT_COMPILER_CACHE_BIN RUSTC_WRAPPER ORBIT_COMPILER_CACHE
unset SCCACHE_CLIENT_SIDE SCCACHE_SERVER_UDS SCCACHE_SERVER_PORT
unset ORBIT_COMPILER_CACHE_STABLE_SRC ORBIT_COMPILER_CACHE_STABLE_TGT
unset ORBIT_COMPILER_CACHE_SERVER_UDS CARGO_HOME
export ORBIT_COMPILER_CACHE_DEBUG=0
# Isolate PATH so a host sccache cannot leak into fallback cases.
export PATH="$TMP/bin:/usr/bin:/bin"

# 1. Forced off -> exec rustc with original argv even if sccache is configured.
export ORBIT_COMPILER_CACHE_BIN="$TMP/sccache"
export FAKE_RUSTC_LOG="$TMP/rustc-forced-off.log"
export FAKE_SCCACHE_LOG="$TMP/sccache-forced-off.log"
rm -f "$FAKE_RUSTC_LOG" "$FAKE_SCCACHE_LOG"
ORBIT_COMPILER_CACHE=0 "$WRAPPER" "$TMP/bin/rustc" --crate-name demo -o /dev/null
[[ -f "$FAKE_RUSTC_LOG" ]] || fail "forced-off wrapper did not exec rustc"
[[ ! -f "$FAKE_SCCACHE_LOG" ]] || fail "forced-off wrapper must not exec sccache"
assert_eq "$(tr '\n' ' ' < "$FAKE_RUSTC_LOG" | sed 's/ *$//')" "--crate-name demo -o /dev/null" "forced-off argv"

# 2. Missing sccache -> exec rustc.
unset ORBIT_COMPILER_CACHE_BIN
export FAKE_RUSTC_LOG="$TMP/rustc-missing.log"
export FAKE_SCCACHE_LOG="$TMP/sccache-missing.log"
rm -f "$FAKE_RUSTC_LOG" "$FAKE_SCCACHE_LOG"
"$WRAPPER" "$TMP/bin/rustc" --crate-name demo
[[ -f "$FAKE_RUSTC_LOG" ]] || fail "missing-sccache wrapper did not exec rustc"
[[ ! -f "$FAKE_SCCACHE_LOG" ]] || fail "missing sccache must not exec sccache"

# Which program the wrapper starts for the current environment.
export ORBIT_COMPILER_CACHE_BIN="$TMP/sccache"
mkdir -p "$HOME/.orbit/cache/compiler" "$HOME/.orbit/cache/bin" "$HOME/.cargo/bin"
assert_starts() {
  local want="$1" label="$2" got=rustc
  export FAKE_SCCACHE_LOG="$TMP/starts-sccache.log" FAKE_RUSTC_LOG="$TMP/starts-rustc.log"
  export FAKE_SCCACHE_ENV="$TMP/starts-sccache.env"
  rm -f "$FAKE_SCCACHE_LOG" "$FAKE_RUSTC_LOG" "$FAKE_SCCACHE_ENV"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name starts
  [[ -f "$FAKE_RUSTC_LOG" ]] || fail "$label: rustc did not run"
  [[ ! -f "$FAKE_SCCACHE_LOG" ]] || got=sccache
  assert_eq "$got" "$want" "$label"
}

# 3a. A build outside a worker sandbox runs rustc, although a program and the
# workers' cache folder are there. It uses a cache only when a measurement names
# one of its own, which lies outside the workers' folder however it is spelled.
assert_starts rustc "build outside a sandbox"
SCCACHE_DIR="$TMP/own-cache" assert_starts rustc "cache folder without the measurement setting"
ORBIT_COMPILER_CACHE=1 assert_starts rustc "measurement setting without a cache folder"
ln -s "$HOME/.orbit/cache" "$TMP/linked-cache"
for dir in "$HOME/.orbit/cache/compiler" "$HOME/.orbit/cache/not-yet/there" \
  "$HOME/.orbit/../.orbit/cache/compiler/" "$TMP/linked-cache/compiler" "$TMP/linked-cache/new"; do
  ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$dir" assert_starts rustc "workers' cache folder as $dir"
done
ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$TMP/own-cache" assert_starts sccache "measurement with its own cache"
grep -Fxq "SCCACHE_SERVER_UDS=$TMP/own-cache/sccache.sock" "$FAKE_SCCACHE_ENV" \
  || fail "a build outside a sandbox must not default to the workers' /tmp socket"

# 3b. The program comes from Cargo's bin folder or an explicit path, and never
# from the workers' folder or from a link into it. PATH is not searched.
export ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$TMP/own-cache"
cp "$TMP/sccache" "$HOME/.orbit/cache/bin/sccache"
ln -s "$HOME/.orbit/cache/bin/sccache" "$TMP/linked-sccache"
for bin in "$HOME/.orbit/cache/bin/sccache" "$TMP/linked-sccache" "$TMP/linked-cache/bin/sccache"; do
  ORBIT_COMPILER_CACHE_BIN="$bin" assert_starts rustc "program in the workers' folder as $bin"
done
unset ORBIT_COMPILER_CACHE_BIN
assert_starts rustc "program only in the workers' folder"
cp "$TMP/sccache" "$TMP/bin/sccache"
assert_starts rustc "program only on PATH"
rm "$TMP/bin/sccache"
cp "$TMP/sccache" "$HOME/.cargo/bin/sccache"
assert_starts sccache "program in Cargo's bin folder"
mkdir -p "$TMP/cargo-home/bin" "$TMP/linked-cargo-home"
CARGO_HOME="$TMP/cargo-home" assert_starts rustc "empty CARGO_HOME"
ln -s "$HOME/.orbit/cache/bin" "$TMP/linked-cargo-home/bin"
CARGO_HOME="$TMP/linked-cargo-home" assert_starts rustc "CARGO_HOME linked into the workers' folder"
rm "$HOME/.cargo/bin/sccache"
unset ORBIT_COMPILER_CACHE SCCACHE_DIR
export ORBIT_COMPILER_CACHE_BIN="$TMP/sccache"

# Status with a cache folder that cannot be written: the wrapper falls back to
# rustc, so status names that fallback, omits the daemon stats note and asks
# sccache only for its version.
assert_status_unusable() {
  local label="$1" log="$TMP/status-unusable.log"
  rm -f "$FAKE_SCCACHE_LOG"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$log"
  grep -Fq 'sccache present but cache not usable; wrapper falls back to rustc' "$log" \
    || fail "$label: status must report the cache as not usable"
  grep -Fq 'daemon stats:' "$log" && fail "$label: status must omit the daemon stats note"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--version' "$label: status must invoke only --version"
}

# Fresh relative measurement paths use the writable current directory without
# status creating the cache. Both spellings must query the configured daemon.
mkdir -p "$TMP/status-relative"
for relative_dir in fresh-cache ./fresh-cache; do
  export FAKE_SCCACHE_LOG="$TMP/status-relative-sccache.log"
  (
    cd "$TMP/status-relative"
    ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$relative_dir" SCCACHE_SERVER_UDS="$TMP/status.sock" \
      "$ROOT/scripts/build/compiler-cache.sh" status > "$TMP/status-relative.log"
  )
  grep -Fq 'effective:          enabled' "$TMP/status-relative.log" \
    || fail "$relative_dir: status must report the cache enabled"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "$relative_dir: status must query stats"
  [[ ! -e "$TMP/status-relative/fresh-cache" ]] || fail "$relative_dir: status created the cache"
done

# A cache path that starts with a dash is a path, not an option: status reports
# it enabled without creating it, then the wrapper creates it and runs sccache.
for dash_dir in -fresh -nested/sub; do
  export FAKE_SCCACHE_LOG="$TMP/status-dash-sccache.log"
  rm -f "$FAKE_SCCACHE_LOG"
  (
    cd "$TMP/status-relative"
    export ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$dash_dir" SCCACHE_SERVER_UDS="$TMP/status.sock"
    "$ROOT/scripts/build/compiler-cache.sh" status > "$TMP/status-dash.log"
    grep -Fq 'effective:          enabled' "$TMP/status-dash.log" \
      || fail "$dash_dir: status must report the cache enabled"
    assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "$dash_dir: status must query stats"
    [[ ! -e "./$dash_dir" ]] || fail "$dash_dir: status created the cache"
    assert_starts sccache "wrapper with a cache folder at $dash_dir"
    [[ -d "./$dash_dir" ]] || fail "$dash_dir: wrapper must create the cache"
  )
done

# A dangling link, or a path below one, cannot become a folder: status reports
# the fallback the wrapper takes.
ln -s "$TMP/status-relative/absent" "$TMP/status-relative/broken-link"
for broken_dir in broken-link ./broken-link broken-link/ broken-link/sub "$TMP/status-relative/broken-link"; do
  (
    cd "$TMP/status-relative"
    export ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$broken_dir"
    export FAKE_SCCACHE_LOG="$TMP/status-broken-sccache.log"
    assert_status_unusable "dangling link as $broken_dir"
    assert_starts rustc "wrapper with a dangling link as $broken_dir"
    [[ ! -e absent ]] || fail "$broken_dir: the link target was created"
  )
done

# 3c. A worker's view: the Orbit folder is read-only and the cache below it is
# not. Unwritable cache dir -> rustc, not sccache. Root ignores directory mode
# bits, so neither can be staged there (containers and cloud sessions).
if [[ "$(id -u)" -eq 0 ]]; then
  printf "test-compiler-cache: skip worker-view and unwritable-cache cases (running as root)\n"
else
  chmod a-w "$HOME/.orbit"
  assert_starts sccache "write-capable worker"
  grep -Fxq "SCCACHE_DIR=$HOME/.orbit/cache/compiler" "$FAKE_SCCACHE_ENV" || fail "a worker must use the shared cache folder"
  grep -Fxq 'SCCACHE_SERVER_UDS=/tmp/orbit-sccache.sock' "$FAKE_SCCACHE_ENV" || fail "a worker must default to a private /tmp UDS"
  ORBIT_COMPILER_CACHE_BIN="$HOME/.orbit/cache/bin/sccache" assert_starts rustc "worker with a program in the shared folder"
  rm -f "$FAKE_SCCACHE_LOG"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-worker.log"
  grep -Fq 'effective:          enabled' "$TMP/status-worker.log" || fail "status in a worker must report the cache"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "status in a worker must query its own daemon's stats"
  grep -Fxq 'SCCACHE_SERVER_UDS=/tmp/orbit-sccache.sock' "$FAKE_SCCACHE_ENV" || fail "a worker's status must query its private /tmp UDS"
  rm -f "$FAKE_SCCACHE_LOG"
  ORBIT_COMPILER_CACHE=0 "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-worker-off.log"
  grep -Fq 'disabled by ORBIT_COMPILER_CACHE=0' "$TMP/status-worker-off.log" || fail "an opted-out worker must report the opt-out"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--version' "an opted-out worker's status must not query stats"
  chmod a-w "$HOME/.orbit/cache/compiler"
  export FAKE_SCCACHE_LOG="$TMP/sccache-unwritable.log"
  export FAKE_RUSTC_LOG="$TMP/rustc-unwritable.log"
  rm -f "$FAKE_SCCACHE_LOG" "$FAKE_RUSTC_LOG"
  "$WRAPPER" "$TMP/bin/rustc" --emit metadata
  [[ -f "$FAKE_RUSTC_LOG" ]] || fail "unwritable cache did not exec rustc"
  [[ ! -f "$FAKE_SCCACHE_LOG" ]] || fail "unwritable cache must not exec sccache"
  assert_status_unusable "worker with an unwritable cache"
  chmod u+w "$HOME/.orbit/cache/compiler"
  # A worker whose default cache folder is a dangling link.
  mv "$HOME/.orbit/cache/compiler" "$TMP/default-cache-aside"
  ln -s "$TMP/absent-default-cache" "$HOME/.orbit/cache/compiler"
  assert_status_unusable "worker with a dangling default cache link"
  assert_starts rustc "worker with a dangling default cache link"
  rm "$HOME/.orbit/cache/compiler"
  mv "$TMP/default-cache-aside" "$HOME/.orbit/cache/compiler"
  chmod u+w "$HOME/.orbit"
  # A measurement outside a sandbox whose SCCACHE_DIR cannot be written.
  unwritable_measure="$TMP/unwritable-measure-cache"
  mkdir -p "$unwritable_measure"
  chmod a-w "$unwritable_measure"
  ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$unwritable_measure" \
    assert_status_unusable "measurement with an unwritable SCCACHE_DIR"
  chmod u+w "$unwritable_measure"
fi

# Status outside a sandbox says that builds there are not cached, starts no
# daemon, and names a program left in the old place without running it.
rm -f "$FAKE_SCCACHE_LOG"
"$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-host.log"
grep -Fq 'off for builds started here' "$TMP/status-host.log" || fail "status must say that builds here are not cached"
grep -Fq "$HOME/.orbit/cache/bin/sccache is no longer used" "$TMP/status-host.log" || fail "status must name the old program"
[[ "$(cat "$FAKE_SCCACHE_LOG" 2>/dev/null)" != *--show-stats* ]] || fail "status outside a sandbox must not start a daemon"
rm "$HOME/.orbit/cache/bin/sccache"

# The remaining cases need an enabled cache, not a worker: give them their own.
export ORBIT_COMPILER_CACHE=1 SCCACHE_DIR="$TMP/own-cache"

# 4. Writable cache + sccache -> sccache then rustc, with per-namespace daemon defaults.
export FAKE_SCCACHE_LOG="$TMP/sccache-hit.log"
export FAKE_SCCACHE_ENV="$TMP/sccache-hit.env"
export FAKE_SCCACHE_CWD="$TMP/sccache-hit.cwd"
export FAKE_RUSTC_LOG="$TMP/rustc-hit.log"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_ENV" "$FAKE_SCCACHE_CWD" "$FAKE_RUSTC_LOG"
"$WRAPPER" "$TMP/bin/rustc" --crate-name cached
[[ -f "$FAKE_SCCACHE_LOG" ]] || fail "writable cache did not exec sccache"
[[ -f "$FAKE_RUSTC_LOG" ]] || fail "sccache did not exec rustc"
sccache_rustc="$(head -n 1 "$FAKE_SCCACHE_LOG")"
[[ -x "$sccache_rustc" ]] || fail "sccache first arg should resolve to rustc"
assert_eq "$(file_id "$sccache_rustc")" "$(file_id "$TMP/bin/rustc")" "sccache first arg should be the fake rustc"
grep -E -q '^SCCACHE_DIR=/.+' "$FAKE_SCCACHE_ENV" || fail "wrapper must export SCCACHE_DIR"
grep -E -q '^SCCACHE_CLIENT_SIDE=1$' "$FAKE_SCCACHE_ENV" || fail "wrapper must default SCCACHE_CLIENT_SIDE=1"
grep -E -q '^SCCACHE_SERVER_UDS=/.+' "$FAKE_SCCACHE_ENV" || fail "wrapper must default to a UDS"
grep -E -q '^SCCACHE_SERVER_PORT=$' "$FAKE_SCCACHE_ENV" || fail "wrapper must not invent a TCP port when using UDS"

# 5. Operator surfaces exist and do not require a host sccache.
"$ROOT/scripts/build/compiler-cache.sh" --help >/dev/null
# Query the same configuration the wrapper sends to sccache. Inspect the
# executed stub's environment, not script source or prose.
wrapper_env="$TMP/wrapper-default.env"
assert_status_env() {
  local setting
  for setting in SCCACHE_DIR SCCACHE_CACHE_SIZE SCCACHE_CLIENT_SIDE SCCACHE_SERVER_UDS SCCACHE_SERVER_PORT; do
    assert_eq "$(grep "^$setting=" "$FAKE_SCCACHE_ENV")" \
      "$(grep "^$setting=" "$wrapper_env")" "status and wrapper must agree on $setting"
  done
}
cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
rm -f "$FAKE_SCCACHE_LOG"
ORBIT_COMPILER_CACHE=0 "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-disabled.log"
grep -Fq 'disabled by ORBIT_COMPILER_CACHE=0' "$TMP/status-disabled.log" || fail "status must identify the opt-out"
# The stub keeps only its last invocation, so this is the disabled call's own record.
assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--version' "disabled status must probe only the version, not the stats"
rm -f "$FAKE_SCCACHE_LOG"
"$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-default.log"
assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "status must query sccache stats"
assert_status_env
default_size="$(sed -n 's/^SCCACHE_CACHE_SIZE=//p' "$wrapper_env")"
[[ -n "$default_size" ]] || fail "wrapper must export a bounded cache size"
grep -Fq "Max cache size $default_size" "$TMP/status-default.log" || fail "status stats must use the wrapper size default"
(
  export SCCACHE_DIR="$TMP/custom-cache" SCCACHE_CACHE_SIZE=12G
  export SCCACHE_CLIENT_SIDE=0 ORBIT_COMPILER_CACHE_SERVER_UDS="$TMP/custom.sock"
  mkdir -p "$SCCACHE_DIR"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name custom
  cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-custom.log"
  assert_status_env
  grep -Fq 'Max cache size 12G' "$TMP/status-custom.log" || fail "status stats must honor the size override"
  export SCCACHE_SERVER_PORT=4333
  "$WRAPPER" "$TMP/bin/rustc" --crate-name tcp
  cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
  "$ROOT/scripts/build/compiler-cache.sh" status >/dev/null
  assert_status_env
  export SCCACHE_SERVER_UDS=/fixture/status-explicit.sock
  "$WRAPPER" "$TMP/bin/rustc" --crate-name explicit
  cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
  "$ROOT/scripts/build/compiler-cache.sh" status >/dev/null
  assert_status_env
)

# A stable source alias must not change the endpoint used by status. The
# override is under the checkout even when this suite's scratch is elsewhere.
(
  ln -s "$ROOT" "$TMP/stable-source"
  export ORBIT_COMPILER_CACHE_STABLE_SRC="$TMP/stable-source"
  export ORBIT_COMPILER_CACHE_SERVER_UDS="$ROOT/cache-override.sock"
  unset SCCACHE_SERVER_UDS SCCACHE_SERVER_PORT
  "$WRAPPER" "$TMP/bin/rustc" --crate-name alias_socket
  cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
  grep -Fxq "SCCACHE_SERVER_UDS=$ORBIT_COMPILER_CACHE_SERVER_UDS" "$wrapper_env" \
    || fail "wrapper must preserve the socket override under a stable alias"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-alias.log"
  assert_status_env
  export SCCACHE_SERVER_UDS="$ROOT/explicit.sock"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name alias_explicit_socket
  cp "$FAKE_SCCACHE_ENV" "$wrapper_env"
  grep -Fxq "SCCACHE_SERVER_UDS=$SCCACHE_SERVER_UDS" "$wrapper_env" \
    || fail "wrapper must preserve an explicit socket under a stable alias"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-alias-explicit.log"
  assert_status_env
  # Trailing LF bytes in ORBIT_COMPILER_CACHE_SERVER_UDS are part of the socket
  # pathname on Linux and must survive command substitution in both consumers.
  unset SCCACHE_SERVER_UDS SCCACHE_SERVER_PORT
  for suffix in $'cache-override-lf\n' $'cache-override-lf\n\n'; do
    export ORBIT_COMPILER_CACHE_SERVER_UDS="$ROOT/$suffix"
    printf '%s' "$ORBIT_COMPILER_CACHE_SERVER_UDS" > "$TMP/uds-lf.expected"
    export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-lf-wrapper.actual"
    rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
    "$WRAPPER" "$TMP/bin/rustc" --crate-name alias_socket_lf
    cmp "$TMP/uds-lf.expected" "$FAKE_SCCACHE_SERVER_UDS_RAW" \
      || fail "wrapper must preserve trailing LF bytes in ORBIT_COMPILER_CACHE_SERVER_UDS"
    export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-lf-status.actual"
    rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
    "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-alias-lf.log"
    assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "status LF check must query stats"
    cmp "$TMP/uds-lf.expected" "$FAKE_SCCACHE_SERVER_UDS_RAW" \
      || fail "status must preserve trailing LF bytes in ORBIT_COMPILER_CACHE_SERVER_UDS"
  done
  # With an LF-ending ORBIT_COMPILER_CACHE_SERVER_UDS still set, an explicit
  # SCCACHE_SERVER_UDS takes precedence and SCCACHE_SERVER_PORT suppresses UDS.
  export ORBIT_COMPILER_CACHE_SERVER_UDS="$ROOT/"$'cache-override-lf\n'
  export SCCACHE_SERVER_UDS="$ROOT/"$'explicit-lf\n'
  printf '%s' "$SCCACHE_SERVER_UDS" > "$TMP/uds-explicit-lf.expected"
  export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-explicit-lf-wrapper.actual"
  rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name alias_explicit_socket_lf
  cmp "$TMP/uds-explicit-lf.expected" "$FAKE_SCCACHE_SERVER_UDS_RAW" \
    || fail "wrapper must prefer explicit SCCACHE_SERVER_UDS over ORBIT_COMPILER_CACHE_SERVER_UDS"
  export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-explicit-lf-status.actual"
  rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-alias-explicit-lf.log"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "status explicit LF check must query stats"
  cmp "$TMP/uds-explicit-lf.expected" "$FAKE_SCCACHE_SERVER_UDS_RAW" \
    || fail "status must prefer explicit SCCACHE_SERVER_UDS over ORBIT_COMPILER_CACHE_SERVER_UDS"
  unset SCCACHE_SERVER_UDS
  export SCCACHE_SERVER_PORT=4333
  export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-tcp-wrapper.actual"
  rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name alias_tcp_override
  [[ ! -e "$FAKE_SCCACHE_SERVER_UDS_RAW" ]] \
    || fail "wrapper must leave SCCACHE_SERVER_UDS unset when SCCACHE_SERVER_PORT is set"
  export FAKE_SCCACHE_SERVER_UDS_RAW="$TMP/uds-tcp-status.actual"
  rm -f "$FAKE_SCCACHE_SERVER_UDS_RAW" "$FAKE_SCCACHE_LOG"
  "$ROOT/scripts/build/compiler-cache.sh" status >"$TMP/status-alias-tcp.log"
  assert_eq "$(cat "$FAKE_SCCACHE_LOG")" '--show-stats' "status TCP override check must query stats"
  [[ ! -e "$FAKE_SCCACHE_SERVER_UDS_RAW" ]] \
    || fail "status must leave SCCACHE_SERVER_UDS unset when SCCACHE_SERVER_PORT is set"
  unset FAKE_SCCACHE_SERVER_UDS_RAW
)

# Installer failures must reject a local archive before extraction, preserve an
# existing binary, and remove temporary downloads. No network or host install.
(
  install_fixture="$TMP/install-fixture"
  mkdir -p "$install_fixture/bin" "$install_fixture/archive/unexpected"
  cat > "$install_fixture/archive/unexpected/sccache" <<'EOF'
#!/usr/bin/env bash
touch "$FAKE_INSTALL_EXECUTED"
EOF
  chmod +x "$install_fixture/archive/unexpected/sccache"
  tar -czf "$install_fixture/archive.tar.gz" -C "$install_fixture/archive" unexpected
  cat > "$install_fixture/bin/curl" <<'EOF'
#!/usr/bin/env bash
[[ "$FAKE_INSTALL_MODE" != download-failure ]] || exit 22
[[ "$#" -eq 4 && "$1" == -fsSL && "$3" == -o ]] || exit 2
cp "$FAKE_INSTALL_ARCHIVE" "$4"
EOF
  cat > "$install_fixture/bin/uname" <<'EOF'
#!/usr/bin/env bash
case "$1" in
  -s) printf '%s\n' "$FAKE_INSTALL_OS" ;;
  -m) printf '%s\n' "$FAKE_INSTALL_ARCH" ;;
  *) exit 2 ;;
esac
EOF
  cat > "$install_fixture/bin/tar" <<'EOF'
#!/usr/bin/env bash
touch "$FAKE_INSTALL_EXTRACTED"
exit 99
EOF
  chmod +x "$install_fixture/bin/"*
  export PATH="$install_fixture/bin:$PATH"
  export FAKE_INSTALL_ARCHIVE="$install_fixture/archive.tar.gz"
  while read -r FAKE_INSTALL_OS FAKE_INSTALL_ARCH FAKE_INSTALL_MODE; do
    case_dir="$install_fixture/$FAKE_INSTALL_OS-$FAKE_INSTALL_ARCH-$FAKE_INSTALL_MODE"
    export HOME="$case_dir/home" TMPDIR="$case_dir/downloads"
    export FAKE_INSTALL_OS FAKE_INSTALL_ARCH FAKE_INSTALL_MODE
    export FAKE_INSTALL_EXECUTED="$case_dir/executed"
    export FAKE_INSTALL_EXTRACTED="$case_dir/extracted"
    mkdir -p "$HOME" "$TMPDIR"
    dest="$HOME/.cargo/bin/sccache"
    if [[ "$FAKE_INSTALL_MODE" == existing ]]; then
      mkdir -p "$(dirname "$dest")"
      cp "$install_fixture/archive/unexpected/sccache" "$dest"
    fi
    if "$ROOT/scripts/build/compiler-cache.sh" setup --install > "$case_dir/install.log" 2>&1; then
      fail "installer accepted $FAKE_INSTALL_MODE for $FAKE_INSTALL_OS/$FAKE_INSTALL_ARCH"
    fi
    if [[ "$FAKE_INSTALL_MODE" != download-failure ]]; then
      grep -Fq 'SHA-256 mismatch' "$case_dir/install.log" || fail "installer did not report checksum rejection"
    fi
    [[ ! -e "$FAKE_INSTALL_EXTRACTED" ]] || fail "installer extracted an unverified archive"
    [[ ! -e "$FAKE_INSTALL_EXECUTED" ]] || fail "installer executed an unverified binary"
    if [[ "$FAKE_INSTALL_MODE" == existing ]]; then
      cmp "$install_fixture/archive/unexpected/sccache" "$dest" || fail "rejected archive replaced the installed binary"
    else
      [[ ! -e "$dest" ]] || fail "installer left a binary after failure"
    fi
    [[ ! -e "$HOME/.orbit/cache/bin" ]] || fail "installer created a program folder that workers may write"
    [[ -z "$(find "$TMPDIR" -mindepth 1 -print -quit)" ]] || fail "installer leaked its download directory"
  done <<'EOF'
Linux x86_64 fresh
Linux aarch64 fresh
Darwin x86_64 fresh
Darwin arm64 fresh
Linux x86_64 existing
Linux x86_64 download-failure
EOF
  # A verified archive is installed into Cargo's bin folder, and a CARGO_HOME
  # inside the workers' folder is refused before any download. The digest stub
  # answers with the pinned value, which only the mismatch cases above compute.
  pinned="$(awk -F'"' '/x86_64-unknown-linux-musl/ {getline; print $2; exit}' "$ROOT/scripts/build/sccache-release.sh")"
  [[ "$pinned" =~ ^[0-9a-f]{64}$ ]] || fail "cannot read the pinned digest"
  member=sccache-v0.17.0-x86_64-unknown-linux-musl
  mkdir -p "$install_fixture/archive/$member"
  printf '#!/usr/bin/env bash\nprintf "installed fixture\\n"\n' >"$install_fixture/archive/$member/sccache"
  chmod +x "$install_fixture/archive/$member/sccache"
  rm "$install_fixture/bin/tar"
  hash -r
  tar -czf "$install_fixture/archive.tar.gz" -C "$install_fixture/archive" "$member"
  printf '#!/usr/bin/env bash\nprintf "%%s  %%s\\n" %s "$1"\n' "$pinned" >"$install_fixture/bin/sha256sum"
  chmod +x "$install_fixture/bin/sha256sum"
  export HOME="$install_fixture/verified/home" TMPDIR="$install_fixture/verified/downloads"
  export FAKE_INSTALL_OS=Linux FAKE_INSTALL_ARCH=x86_64 FAKE_INSTALL_MODE=verified
  mkdir -p "$HOME" "$TMPDIR"
  "$ROOT/scripts/build/compiler-cache.sh" setup --install >"$install_fixture/verified.log" 2>&1 \
    || fail "verified install failed: $(cat "$install_fixture/verified.log")"
  cmp "$install_fixture/archive/$member/sccache" "$HOME/.cargo/bin/sccache" || fail "verified program is not in Cargo's bin folder"
  [[ ! -e "$HOME/.orbit/cache/bin" ]] || fail "setup created a program folder that workers may write"
  if CARGO_HOME="$HOME/.orbit/cache/cargo" "$ROOT/scripts/build/compiler-cache.sh" setup --install >"$install_fixture/inside.log" 2>&1; then
    fail "setup installed into the workers' folder"
  fi
  [[ ! -e "$HOME/.orbit/cache/cargo" ]] || fail "a refused install must leave nothing in the workers' folder"
  # The shared installer accepts only a regular file at the expected member path
  # and removes its download directory under the caller-provided parent.
  release_case="$install_fixture/release-member-checks"
  mkdir -p "$release_case/bad-archive/unexpected" "$release_case/sym-archive/$member" "$release_case/work"
  cp "$install_fixture/archive/$member/sccache" "$release_case/bad-archive/unexpected/sccache"
  tar -czf "$release_case/bad.tar.gz" -C "$release_case/bad-archive" unexpected
  ln -s /bin/true "$release_case/sym-archive/$member/sccache"
  tar -czf "$release_case/sym.tar.gz" -C "$release_case/sym-archive" "$member"
  for bad_archive in "$release_case/bad.tar.gz" "$release_case/sym.tar.gz"; do
    FAKE_INSTALL_ARCHIVE="$bad_archive" bash -c '
      set -euo pipefail
      source "$1"
      install_sccache_release "$2" "$3" "$4" "$5"
    ' _ "$ROOT/scripts/build/sccache-release.sh" "$release_case/work/bin/sccache" \
      "$member.tar.gz" "$pinned" "$release_case/work" >"$release_case/bad.log" 2>&1 \
      && fail "shared installer accepted $bad_archive"
    [[ ! -e "$release_case/work/bin/sccache" ]] || fail "shared installer left a binary for $bad_archive"
    [[ -z "$(find "$release_case/work" -mindepth 1 -print -quit)" ]] \
      || fail "shared installer leaked its download directory for $bad_archive"
  done
  # With errexit disabled by an `if !` caller, install_sccache_release still
  # installs a valid archive and cleans up its temporary directory.
  if ! FAKE_INSTALL_ARCHIVE="$install_fixture/archive.tar.gz" bash -c '
    set -euo pipefail
    source "$1"
    ! install_sccache_release "$2" "$3" "$4" "$5" && exit 1
    exit 0
  ' _ "$ROOT/scripts/build/sccache-release.sh" "$release_case/work/bin/sccache" \
    "$member.tar.gz" "$pinned" "$release_case/work" >"$release_case/ok.log" 2>&1; then
    fail "shared installer failed inside conditional context: $(cat "$release_case/ok.log")"
  fi
  cmp "$install_fixture/archive/$member/sccache" "$release_case/work/bin/sccache" \
    || fail "shared installer did not install verified member"
  [[ -z "$(find "$release_case/work" -name 'download.*' -print -quit)" ]] \
    || fail "shared installer leaked download directory on success"
)

# 6. When the Linux stable mounts alias this checkout, argv paths are rewritten
# and rustc cwd is the stable source mount (provider agent cwd is not changed).
fake_tgt="$TMP/stable-target"
stable_src="$TMP/orbit-workspace"
stable_tgt="$TMP/orbit-build"
mkdir -p "$fake_tgt" "$stable_src"
ln -s "$ROOT/Cargo.toml" "$stable_src/Cargo.toml"
# If TMPDIR is inside the checkout, rewritten fixture paths under TMP need to
# resolve through this test alias just as they do through the managed bind.
case "$TMP" in
  "$ROOT"/*)
    tmp_rel="${TMP#"$ROOT"/}"
    mkdir -p "$stable_src/$(dirname "$tmp_rel")"
    ln -s "$TMP" "$stable_src/$tmp_rel"
    ;;
esac
ln -s "$fake_tgt" "$stable_tgt"
export ORBIT_COMPILER_CACHE_STABLE_SRC="$stable_src"
export ORBIT_COMPILER_CACHE_STABLE_TGT="$stable_tgt"
export FAKE_SCCACHE_LOG="$TMP/sccache-rewrite.log"
export FAKE_SCCACHE_ENV="$TMP/sccache-rewrite.env"
export FAKE_SCCACHE_CWD="$TMP/sccache-rewrite.cwd"
export FAKE_RUSTC_LOG="$TMP/rustc-rewrite.log"
export CARGO_TARGET_DIR="$fake_tgt"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_ENV" "$FAKE_SCCACHE_CWD" "$FAKE_RUSTC_LOG"
"$WRAPPER" "$TMP/bin/rustc" --out-dir "$fake_tgt/debug" "$ROOT/crates/orbit-types/src/lib.rs"
grep -Fq "$stable_tgt/debug" "$FAKE_SCCACHE_LOG" || fail "out-dir should rewrite onto the stable build mount"
grep -Fq "$stable_src/crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" || fail "source path should rewrite onto the stable workspace mount"
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$stable_src" "stable-mount rustc cwd"

# Environment values are read without splitting, and only paths rooted at the
# checkout or target directory are rewritten. Keep expected files in TMP so
# this remains fully disposable under Bash 3.2 and current Linux Bash.
source_rewrite_expected() {
  local path="$1" stable_source="${2:-$stable_src}"
  if [[ "$path" == "$ROOT" || "$path" == "$ROOT/"* ]]; then
    printf '%s%s' "$stable_source" "${path#"$ROOT"}"
  else
    printf '%s' "$path"
  fi
}
export CACHE_ENV_SPACES='value with spaces = preserved'
export CACHE_ENV_EQUALS='left=middle=right'
export CACHE_ENV_MULTILINE="$fake_tgt/debug
last line"
export CACHE_ENV_EMPTY=''
export CACHE_ENV_BOUNDARY="$fake_tgt-sibling"
export CACHE_ENV_SOURCE_BOUNDARY="$ROOT-sibling"
export FAKE_SCCACHE_SPACES="$TMP/env-spaces.actual"
export FAKE_SCCACHE_EQUALS="$TMP/env-equals.actual"
export FAKE_SCCACHE_MULTILINE="$TMP/env-multiline.actual"
export FAKE_SCCACHE_EMPTY="$TMP/env-empty.actual"
export FAKE_SCCACHE_BOUNDARY="$TMP/env-boundary.actual"
export FAKE_SCCACHE_SOURCE_BOUNDARY="$TMP/env-source-boundary.actual"
printf '%s' "$CACHE_ENV_SPACES" > "$TMP/env-spaces.expected"
printf '%s' "$CACHE_ENV_EQUALS" > "$TMP/env-equals.expected"
printf '%s\nlast line' "$stable_tgt/debug" > "$TMP/env-multiline.expected"
: > "$TMP/env-empty.expected"
printf '%s' "$(source_rewrite_expected "$CACHE_ENV_BOUNDARY")" > "$TMP/env-boundary.expected"
printf '%s' "$CACHE_ENV_SOURCE_BOUNDARY" > "$TMP/env-source-boundary.expected"
"$WRAPPER" "$TMP/bin/rustc" --out-dir "$fake_tgt/debug" "$ROOT/crates/orbit-types/src/lib.rs" "$fake_tgt-sibling" "$ROOT-sibling"
grep -Fxq "$(source_rewrite_expected "$fake_tgt-sibling")" "$FAKE_SCCACHE_LOG" || fail "target path-prefix boundary should not be rewritten as a target path"
grep -Fq "$ROOT-sibling" "$FAKE_SCCACHE_LOG" || fail "source path-prefix boundary should remain unchanged in argv"
cmp "$TMP/env-spaces.expected" "$FAKE_SCCACHE_SPACES" || fail "spaces in environment value were not preserved"
cmp "$TMP/env-equals.expected" "$FAKE_SCCACHE_EQUALS" || fail "equals signs in environment value were not preserved"
cmp "$TMP/env-multiline.expected" "$FAKE_SCCACHE_MULTILINE" || fail "multiline environment value was not rewritten exactly"
cmp "$TMP/env-empty.expected" "$FAKE_SCCACHE_EMPTY" || fail "empty environment value was not preserved"
cmp "$TMP/env-boundary.expected" "$FAKE_SCCACHE_BOUNDARY" || fail "target path-prefix boundary was rewritten unexpectedly"
cmp "$TMP/env-source-boundary.expected" "$FAKE_SCCACHE_SOURCE_BOUNDARY" || fail "source path-prefix boundary was rewritten unexpectedly"

# The public wrapper must retain non-path bytes when either stable mount aliases
# the checkout. A NUL-delimited fake-sccache capture distinguishes trailing LF
# bytes and empty argv entries without changing the wrapper's real argv shape.
run_rewrite_input_probe() {
  local label="$1" target_arg="$2" expected_target="$3"
  local trailing_one=$'argument\n' trailing_many=$'argument\n\n'
  export CACHE_ENV_TRAILING_ONE="$trailing_one"
  export CACHE_ENV_TRAILING_MANY="$trailing_many"
  export CACHE_ENV_EMPTY=''
  export FAKE_SCCACHE_ARGS0="$TMP/${label}.args0"
  export FAKE_SCCACHE_TRAILING_ONE="$TMP/${label}-env-one.actual"
  export FAKE_SCCACHE_TRAILING_MANY="$TMP/${label}-env-many.actual"
  export FAKE_SCCACHE_EMPTY="$TMP/${label}-env-empty.actual"
  export FAKE_SCCACHE_LOG="$TMP/${label}.log"
  printf '%s' "$trailing_one" > "$TMP/${label}-env-one.expected"
  printf '%s' "$trailing_many" > "$TMP/${label}-env-many.expected"
  : > "$TMP/${label}-env-empty.expected"

  "$WRAPPER" "$TMP/bin/rustc" --out-dir "$target_arg/debug" \
    --cache-probe-one "$trailing_one" --cache-probe-many "$trailing_many" \
    --cache-probe-empty '' "$ROOT/crates/orbit-types/src/lib.rs"

  printf '%s\0' "$(source_rewrite_expected "$TMP/bin/rustc")" \
    --out-dir "$expected_target/debug" \
    --cache-probe-one "$trailing_one" --cache-probe-many "$trailing_many" \
    --cache-probe-empty '' "$stable_src/crates/orbit-types/src/lib.rs" \
    > "$TMP/${label}.args0.expected"
  cmp "$TMP/${label}.args0.expected" "$FAKE_SCCACHE_ARGS0" \
    || fail "$label: argv trailing LF bytes or empty value changed"
  cmp "$TMP/${label}-env-one.expected" "$FAKE_SCCACHE_TRAILING_ONE" \
    || fail "$label: one trailing LF in exported value changed"
  cmp "$TMP/${label}-env-many.expected" "$FAKE_SCCACHE_TRAILING_MANY" \
    || fail "$label: multiple trailing LFs in exported value changed"
  cmp "$TMP/${label}-env-empty.expected" "$FAKE_SCCACHE_EMPTY" \
    || fail "$label: empty exported value changed"
  unset FAKE_SCCACHE_ARGS0 FAKE_SCCACHE_EMPTY FAKE_SCCACHE_TRAILING_ONE FAKE_SCCACHE_TRAILING_MANY
  unset CACHE_ENV_TRAILING_ONE CACHE_ENV_TRAILING_MANY
}

run_rewrite_input_probe source-and-target-alias "$fake_tgt" "$stable_tgt"

# Relative compiler inputs stay relative so they resolve after the stable chdir
# instead of being expanded to a unique worktree prefix.
export FAKE_SCCACHE_LOG="$TMP/sccache-relative.log"
export FAKE_SCCACHE_CWD="$TMP/sccache-relative.cwd"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_CWD"
(
  cd "$ROOT"
  "$WRAPPER" "$TMP/bin/rustc" --out-dir "$fake_tgt/debug" crates/orbit-types/src/lib.rs
)
grep -Fq "crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" || fail "relative source arg should stay relative"
grep -Fq "$ROOT/crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" && fail "relative source arg must not expand to the original worktree path"
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$stable_src" "relative-arg rustc cwd after stable chdir"

# Nested workspace-member cwd keeps its suffix so relative src/lib.rs does not
# change referent when the stable source mount aliases the repo root.
mkdir -p "$stable_src/crates/orbit-types"
export FAKE_SCCACHE_LOG="$TMP/sccache-nested-cwd.log"
export FAKE_SCCACHE_CWD="$TMP/sccache-nested-cwd.cwd"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_CWD"
(
  cd "$ROOT/crates/orbit-types"
  "$WRAPPER" "$TMP/bin/rustc" --out-dir "$fake_tgt/debug" src/lib.rs
)
grep -Fq "src/lib.rs" "$FAKE_SCCACHE_LOG" || fail "nested-cwd relative src/lib.rs should stay relative"
grep -Fq "$ROOT/crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" && fail "nested-cwd relative input must not expand to the original worktree path"
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$stable_src/crates/orbit-types" "nested member rustc cwd"

# Symlinked checkout cwd resolves physically and still normalizes onto STABLE_SRC,
# without mutating PWD before chdir succeeds.
repo_link="$TMP/repo-symlink"
ln -s "$ROOT" "$repo_link"
export FAKE_SCCACHE_LOG="$TMP/sccache-symlink-cwd.log"
export FAKE_SCCACHE_CWD="$TMP/sccache-symlink-cwd.cwd"
export FAKE_SCCACHE_ENV="$TMP/sccache-symlink-cwd.env"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_CWD" "$FAKE_SCCACHE_ENV"
(
  cd "$repo_link/crates/orbit-types"
  "$WRAPPER" "$TMP/bin/rustc" --out-dir "$fake_tgt/debug" src/lib.rs
)
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$stable_src/crates/orbit-types" "symlinked checkout rustc cwd"
grep -Fxq "PWD=$stable_src/crates/orbit-types" "$FAKE_SCCACHE_ENV" \
  || fail "symlinked checkout PWD did not match normalized dest_cwd"

# cwd outside the checkout is left alone even when the stable source mount aliases,
# and PWD is not mutated when chdir is skipped.
external_cwd="$TMP/external-cwd"
if [[ "$external_cwd" == "$ROOT" || "$external_cwd" == "$ROOT/"* ]]; then
  external_cwd="/"
else
  mkdir -p "$external_cwd"
fi
export FAKE_SCCACHE_LOG="$TMP/sccache-external-cwd.log"
export FAKE_SCCACHE_CWD="$TMP/sccache-external-cwd.cwd"
export FAKE_SCCACHE_ENV="$TMP/sccache-external-cwd.env"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_CWD" "$FAKE_SCCACHE_ENV"
(
  cd "$external_cwd"
  "$WRAPPER" "$TMP/bin/rustc" --crate-name external src/lib.rs
)
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$external_cwd" "external cwd must not move to the repo root"
grep -Fxq "PWD=$external_cwd" "$FAKE_SCCACHE_ENV" \
  || fail "external cwd PWD must not be mutated when chdir is skipped"

# 7. Custom CARGO_TARGET_DIR that is not aliased to STABLE_TGT still rewrites
# source paths and cwd. Silently skipping all rewriting was the measured miss.
custom_tgt="$TMP/custom-target"
mkdir -p "$custom_tgt"
expected_custom_tgt="$(source_rewrite_expected "$custom_tgt")"
export CARGO_TARGET_DIR="$custom_tgt"
run_rewrite_input_probe source-only-alias "$custom_tgt" "$expected_custom_tgt"
export FAKE_SCCACHE_LOG="$TMP/sccache-custom-tgt.log"
export FAKE_SCCACHE_ENV="$TMP/sccache-custom-tgt.env"
export FAKE_SCCACHE_CWD="$TMP/sccache-custom-tgt.cwd"
rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_ENV" "$FAKE_SCCACHE_CWD"
"$WRAPPER" "$TMP/bin/rustc" --out-dir "$custom_tgt/debug" "$ROOT/crates/orbit-types/src/lib.rs"
grep -Fq "$stable_src/crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" || fail "custom target must not prevent source rewrite"
grep -Fxq "$expected_custom_tgt/debug" "$FAKE_SCCACHE_LOG" || fail "custom --out-dir should stay in the private target"
grep -Fxq "$stable_tgt/debug" "$FAKE_SCCACHE_LOG" && fail "unaliased custom target must not rewrite onto STABLE_TGT"
grep -Fxq "CARGO_TARGET_DIR=${expected_custom_tgt}" "$FAKE_SCCACHE_ENV" || fail "unaliased CARGO_TARGET_DIR must not be rewritten onto STABLE_TGT"
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$stable_src" "custom-target rustc cwd still normalizes"

# 8. Explicit daemon overrides are preserved (shared-daemon regression setup).
unset CARGO_TARGET_DIR
export SCCACHE_CLIENT_SIDE=0
export SCCACHE_SERVER_PORT=45265
unset SCCACHE_SERVER_UDS
export FAKE_SCCACHE_ENV="$TMP/sccache-override.env"
export FAKE_SCCACHE_LOG="$TMP/sccache-override.log"
rm -f "$FAKE_SCCACHE_ENV" "$FAKE_SCCACHE_LOG"
"$WRAPPER" "$TMP/bin/rustc" --crate-name override
grep -E -q '^SCCACHE_CLIENT_SIDE=0$' "$FAKE_SCCACHE_ENV" || fail "explicit SCCACHE_CLIENT_SIDE=0 must be preserved"
grep -E -q '^SCCACHE_SERVER_PORT=45265$' "$FAKE_SCCACHE_ENV" || fail "explicit SCCACHE_SERVER_PORT must be preserved"
grep -E -q '^SCCACHE_SERVER_UDS=$' "$FAKE_SCCACHE_ENV" || fail "explicit TCP port must not also set a UDS"
unset SCCACHE_CLIENT_SIDE SCCACHE_SERVER_PORT

# 9. Without a source alias, rustc cwd stays the caller's directory. Force
# non-matching aliases so a live /tmp/orbit-workspace mount cannot leak in.
mkdir -p "$TMP/no-src" "$TMP/no-tgt"
export ORBIT_COMPILER_CACHE_STABLE_SRC="$TMP/no-src"
export ORBIT_COMPILER_CACHE_STABLE_TGT="$TMP/no-tgt"
export FAKE_SCCACHE_CWD="$TMP/sccache-noalias.cwd"
export FAKE_SCCACHE_LOG="$TMP/sccache-noalias.log"
rm -f "$FAKE_SCCACHE_CWD" "$FAKE_SCCACHE_LOG"
noalias_cwd="$(pwd)"
"$WRAPPER" "$TMP/bin/rustc" --crate-name noalias
assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "$noalias_cwd" "unaliased wrapper must not chdir"
unset ORBIT_COMPILER_CACHE_STABLE_SRC ORBIT_COMPILER_CACHE_STABLE_TGT

# sccache must return the compiler's status unchanged.
export FAKE_RUSTC_EXIT_STATUS=23
set +e
"$WRAPPER" "$TMP/bin/rustc" --crate-name status-check
status=$?
set -e
assert_eq "$status" "23" "compiler exit status"
unset FAKE_RUSTC_EXIT_STATUS
unset CARGO_TARGET_DIR

# 10. Actual Linux stable mounts in this sandbox: source rewrite + cwd, even
# with a custom target path that is not /tmp/orbit-build.
if [[ -e /tmp/orbit-workspace/Cargo.toml && -e "$ROOT/Cargo.toml" ]] \
  && [[ "$(file_id /tmp/orbit-workspace/Cargo.toml)" == "$(file_id "$ROOT/Cargo.toml")" ]]; then
  real_custom="$TMP/real-custom-target"
  mkdir -p "$real_custom"
  expected_real_custom="$(source_rewrite_expected "$real_custom" /tmp/orbit-workspace)"
  unset ORBIT_COMPILER_CACHE_STABLE_SRC ORBIT_COMPILER_CACHE_STABLE_TGT
  export CARGO_TARGET_DIR="$real_custom"
  export FAKE_SCCACHE_LOG="$TMP/sccache-real-mount.log"
  export FAKE_SCCACHE_ENV="$TMP/sccache-real-mount.env"
  export FAKE_SCCACHE_CWD="$TMP/sccache-real-mount.cwd"
  rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_ENV" "$FAKE_SCCACHE_CWD"
  (
    cd "$ROOT"
    "$WRAPPER" "$TMP/bin/rustc" --out-dir "$real_custom/debug" "$ROOT/crates/orbit-types/src/lib.rs"
  )
  grep -Fq "/tmp/orbit-workspace/crates/orbit-types/src/lib.rs" "$FAKE_SCCACHE_LOG" \
    || fail "real stable source mount should rewrite the input path"
  grep -Fxq "$expected_real_custom/debug" "$FAKE_SCCACHE_LOG" \
    || fail "real-mount custom --out-dir should remain private"
  grep -Fq "/tmp/orbit-build/debug" "$FAKE_SCCACHE_LOG" \
    && fail "custom target must not silently alias onto /tmp/orbit-build"
  grep -Fxq "CARGO_TARGET_DIR=${expected_real_custom}" "$FAKE_SCCACHE_ENV" \
    || fail "real-mount custom CARGO_TARGET_DIR must not map onto the stable target"
  assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "/tmp/orbit-workspace" "real stable-mount rustc cwd"
  export FAKE_SCCACHE_LOG="$TMP/sccache-real-nested.log"
  export FAKE_SCCACHE_CWD="$TMP/sccache-real-nested.cwd"
  rm -f "$FAKE_SCCACHE_LOG" "$FAKE_SCCACHE_CWD"
  (
    cd "$ROOT/crates/orbit-types"
    "$WRAPPER" "$TMP/bin/rustc" --out-dir "$real_custom/debug" src/lib.rs
  )
  grep -Fq "src/lib.rs" "$FAKE_SCCACHE_LOG" || fail "real-mount nested relative src/lib.rs should stay relative"
  assert_eq "$(cat "$FAKE_SCCACHE_CWD")" "/tmp/orbit-workspace/crates/orbit-types" "real-mount nested member rustc cwd"
  unset CARGO_TARGET_DIR
fi

# The live sibling must refuse fixture env before any bwrap skip, so a nested
# call cannot pass by skipping namespaces.
set +e
FAKE_RUSTC_LOG="$TMP/leaked-rustc.log" \
  "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" \
  >"$TMP/guard.out" 2>"$TMP/guard.err"
guard_status=$?
set -e
[[ "$guard_status" -ne 0 ]] || fail "live suite must reject fixture FAKE_* vars"
grep -F -q 'unit-test fixture environment leaked' "$TMP/guard.err" \
  || fail "live suite should name the fixture leak, got: $(tr '\n' ' ' <"$TMP/guard.err")"

set +e
FAKE_RUSTC_LOG= FAKE_SCCACHE_LOG= \
  ORBIT_COMPILER_CACHE_BIN="$TMP/sccache" \
  "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" \
  >"$TMP/guard-bin.out" 2>"$TMP/guard-bin.err"
guard_bin_status=$?
set -e
[[ "$guard_bin_status" -ne 0 ]] || fail "live suite must reject the fixture sccache binary"
grep -F -q 'unit-test fake sccache' "$TMP/guard-bin.err" \
  || fail "live suite should reject fixture sccache, got: $(tr '\n' ' ' <"$TMP/guard-bin.err")"

# 11. The live namespace check reports a disabled cache as not applicable and
# never probes namespaces. With a usable cache it still probes, so the skip (and
# the REQUIRE_NS failure) stays reachable. A stub bwrap refuses namespaces and
# records each probe. env -i keeps the suite's fixture variables out.
NS_BWRAP_LOG="$TMP/ns-bwrap.log"
ns_bwrap_dir="$TMP/ns-bwrap"
ns_sccache="$TMP/ns-cache/sccache"
ns_out="$TMP/ns.out"
ns_err="$TMP/ns.err"
mkdir -p "$ns_bwrap_dir" "$(dirname "$ns_sccache")"
cat > "$ns_bwrap_dir/bwrap" <<'EOF'
#!/usr/bin/env bash
printf 'probe\n' >> "$FAKE_BWRAP_LOG"
printf 'bwrap: No permissions to create new namespace\n' >&2
exit 1
EOF
chmod +x "$ns_bwrap_dir/bwrap"
# Usable-looking sccache. Not the unit-test fake, which the live guard rejects.
printf '#!/usr/bin/env bash\nexit 0\n' > "$ns_sccache"
chmod +x "$ns_sccache"

run_live_ns() {
  local home="$1" path="$2" out="$3" err="$4"
  shift 4
  set +e
  env -i HOME="$home" PATH="$path" FAKE_BWRAP_LOG="$NS_BWRAP_LOG" "$@" \
    "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" >"$out" 2>"$err"
  NS_STATUS=$?
  set -e
}

assert_ns_not_applicable() {
  local label="$1"
  [[ "$NS_STATUS" -eq 0 ]] || fail "$label: expected exit 0, got $NS_STATUS"
  [[ "$(grep -c '' "$ns_out")" -eq 1 ]] || fail "$label: expected exactly one stdout line"
  grep -Fq 'not applicable' "$ns_out" || fail "$label: expected the not-applicable line"
  if grep -Fq 'skip:' "$ns_out"; then
    fail "$label: the not-applicable line must not use skip wording"
  fi
  [[ ! -s "$ns_err" ]] || fail "$label: unexpected stderr"
  [[ ! -e "$NS_BWRAP_LOG" ]] || fail "$label: must not probe namespaces"
}

ns_home="$TMP/ns-home"
ns_path="$ns_bwrap_dir:/usr/bin:/bin"
# Hermetic no-sccache PATH: only stubs for the tools the live suite needs
# before its no-sccache exit, so a host /usr/bin/sccache cannot leak in.
ns_clean_dir="$TMP/ns-clean-bin"
mkdir -p "$ns_clean_dir"
for tool in bash mkdir dirname; do
  ln -s "$(command -v "$tool")" "$ns_clean_dir/$tool"
done
ns_no_sccache_path="$ns_bwrap_dir:$ns_clean_dir"
unset ORBIT_COMPILER_CACHE_BIN

# Disabled by ORBIT_COMPILER_CACHE=0 even though a usable sccache is present.
rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE=0 ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=1
assert_ns_not_applicable "cache forced off"

# No sccache binary on HOME or PATH.
rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_no_sccache_path" "$ns_out" "$ns_err" ORBIT_COMPILER_CACHE_REQUIRE_NS=1
assert_ns_not_applicable "no sccache"

# Cache directory not writable. Root ignores directory mode bits, as in case 3.
if [[ "$(id -u)" -eq 0 ]]; then
  printf 'test-compiler-cache: skip unwritable namespace-cache case (running as root)\n'
else
  ns_home_ro="$TMP/ns-home-ro"
  mkdir -p "$ns_home_ro/.orbit/cache/compiler"
  chmod a-w "$ns_home_ro/.orbit/cache/compiler"
  rm -f "$NS_BWRAP_LOG"
  run_live_ns "$ns_home_ro" "$ns_path" "$ns_out" "$ns_err" \
    ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=1
  chmod u+w "$ns_home_ro/.orbit/cache/compiler"
  assert_ns_not_applicable "unwritable cache directory"
fi

# 12. Usable cache, namespaces refused. Outside an Orbit agent lane the probe
# failure stays a skip, and REQUIRE_NS=1 fails. Inside one (ORBIT_SCRATCH_DIR
# names an existing directory, as the CLI runner sets it for every dispatched
# agent) it is the agent sandbox's expected refusal: one not-applicable line
# naming the host run that covers it, never skip wording. REQUIRE_NS=1 still
# fails there, and a disabled cache still wins before any probe.
assert_ns_skip() {
  local label="$1"
  [[ "$NS_STATUS" -eq 0 ]] || fail "$label: expected exit 0, got $NS_STATUS"
  grep -Fq 'skip: cannot create a mount namespace (bwrap: No permissions to create new namespace)' "$ns_out" \
    || fail "$label: expected the skip line, got: $(tr '\n' ' ' <"$ns_out")"
  if grep -Fq 'agent sandbox' "$ns_out"; then
    fail "$label: outside an agent lane the skip must not claim the agent-sandbox exemption"
  fi
  [[ -e "$NS_BWRAP_LOG" ]] || fail "$label: must probe namespaces"
}

assert_ns_agent_lane() {
  local label="$1"
  [[ "$NS_STATUS" -eq 0 ]] || fail "$label: expected exit 0, got $NS_STATUS"
  [[ "$(grep -c '' "$ns_out")" -eq 1 ]] || fail "$label: expected exactly one stdout line"
  grep -Fq 'test-compiler-cache-namespaces: not applicable inside the Orbit agent sandbox, which refuses nested namespaces (bwrap: No permissions to create new namespace); covered outside the sandbox by the owner'"'"'s candidate_validate or the claim host'"'"'s claim_validate run of the required commands' "$ns_out" \
    || fail "$label: expected the agent-sandbox line, got: $(tr '\n' ' ' <"$ns_out")"
  if grep -Fq 'skip:' "$ns_out"; then
    fail "$label: the agent-sandbox line must not use skip wording"
  fi
  [[ ! -s "$ns_err" ]] || fail "$label: unexpected stderr: $(tr '\n' ' ' <"$ns_err")"
  [[ -e "$NS_BWRAP_LOG" ]] || fail "$label: must still probe namespaces"
}

assert_ns_required() {
  local label="$1"
  [[ "$NS_STATUS" -ne 0 ]] || fail "$label: REQUIRE_NS=1 must fail when namespaces are refused"
  grep -Fq 'namespace test required' "$ns_err" \
    || fail "$label: REQUIRE_NS failure should name the required namespace test, got: $(tr '\n' ' ' <"$ns_err")"
  if grep -Fq 'agent sandbox' "$ns_out"; then
    fail "$label: REQUIRE_NS=1 must not report the agent-sandbox exemption"
  fi
  [[ -e "$NS_BWRAP_LOG" ]] || fail "$label: must probe namespaces"
}

ns_lane_scratch="$TMP/ns-lane/.orbit/tmp"
mkdir -p "$ns_lane_scratch"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=0
assert_ns_skip "outside an agent lane"
[[ ! -e "$ns_home/.orbit" ]] || fail "namespace capability probe must not create HOME/.orbit/cache/compiler"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=1
assert_ns_required "outside an agent lane"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_SCRATCH_DIR="$ns_lane_scratch"
assert_ns_agent_lane "inside an agent lane"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_SCRATCH_DIR="$ns_lane_scratch" \
  ORBIT_COMPILER_CACHE_REQUIRE_NS=1
assert_ns_required "inside an agent lane"

# Only an existing directory marks a lane: empty or dangling values keep the skip.
rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_SCRATCH_DIR=
assert_ns_skip "empty ORBIT_SCRATCH_DIR"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_SCRATCH_DIR="$TMP/ns-lane/missing"
assert_ns_skip "missing ORBIT_SCRATCH_DIR directory"

rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_path" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE=0 ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_SCRATCH_DIR="$ns_lane_scratch"
assert_ns_not_applicable "cache forced off inside an agent lane"
grep -Fq 'host compiler cache is disabled' "$ns_out" \
  || fail "cache forced off inside an agent lane should report the disabled cache"

# 13. Drive participant failures through the public namespace entrypoint. These
# transport fixtures do not claim live namespace/cache coverage: they let the
# entrypoint reach each stage without compiling, then return exact statuses and
# oversized logs. No production test-only switch or private helper is invoked.
ns_diagnostic_bin="$TMP/ns-diagnostic-bin"
mkdir -p "$ns_diagnostic_bin"
ln -s "$NS_REAL_PYTHON" "$ns_diagnostic_bin/python3"
# The fixtures sit under another Cargo workspace, as they do when a benchmark runs
# from a checkout, so the probe packages must declare their own. That host is a
# stand-in: docs/standards/check.sh walks the real checkout beside this suite.
ns_host_checkout="$TMP/ns-host-checkout"
ns_fixture_root="$ns_host_checkout/.orbit/tmp/compiler-cache-ns"
mkdir -p "$ns_fixture_root"
printf '[workspace]\nmembers = []\n' > "$ns_host_checkout/Cargo.toml"
cat > "$ns_diagnostic_bin/cargo" <<'EOF'
#!/usr/bin/env bash
if [[ "$1" == generate-lockfile ]]; then
  # Use real workspace discovery offline; all compilation stays stubbed.
  HOME="$NS_REAL_HOME" "$NS_REAL_CARGO" generate-lockfile --offline
else
  exit 0
fi
EOF
cat > "$ns_diagnostic_bin/bwrap" <<'EOF'
#!/usr/bin/env python3
import os
from pathlib import Path
import sys
import signal
import time

args = sys.argv[1:]
if args[-1] == "/bin/true":
    sys.exit(0)
env = {}
for i, arg in enumerate(args):
    if arg == "--setenv":
        env[args[i + 1]] = args[i + 2]
target = Path(env["CARGO_TARGET_DIR"])
root = target.parent
participant = target.name[-1].upper()
stage = ("server-side-shared-tcp" if env.get("SCCACHE_CLIENT_SIDE") == "0"
         else "client-side-shared-tcp" if env.get("SCCACHE_CLIENT_SIDE") == "1"
         else "warm-identical-source" if participant == "E" else "isolated-daemon")
with open(os.environ["NS_DIAGNOSTIC_EVENTS"], "a") as events:
    events.write(f"{os.getpid()} {root}\n")
if env.get("SCCACHE_ERROR_LOG"):
    server_log = Path(env["SCCACHE_ERROR_LOG"])
    server_log.parent.mkdir(parents=True, exist_ok=True)
    with open(server_log, "a") as log:
        log.write(f"sccache-server-{stage}-begin participant={participant}\n"
                  + "s" * 12000
                  + f"\nsccache-server-{stage}-end participant={participant}\n")
scenario = os.environ.get("NS_SCENARIO", "")
if scenario == stage or (stage == "server-side-shared-tcp" and
                         ((scenario in ("owner-timeout", "failure-cleanup") and participant == "C")
                          or (scenario == "peer-timeout" and participant == "D"))):
    # Both generations ignore TERM; the grandchild escapes the process group.
    # Handshake before readiness makes cleanup exercise a known live tree.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    child = os.fork()
    child_ready = root / ("child-ready-" + participant)
    if child == 0:
        os.setsid()
        with open(os.environ["NS_DIAGNOSTIC_EVENTS"], "a") as events:
            events.write(f"{os.getpid()} {root}\n")
        child_ready.touch()
    else:
        while not child_ready.exists():
            time.sleep(0.01)
        if scenario == "failure-cleanup":
            # Deliberately fail the owner's stats precondition after readiness.
            Path(env["READY_FILE"]).touch()
    print("stubborn transport ready", flush=True)
    while True:
        time.sleep(1)
if stage == os.environ.get("NS_FAIL_STAGE", ""):
    # Keep both ends recognizable, including stats at the end of long stdout.
    sys.stdout.write(f"stdout-{participant}-begin\n" + "o" * 12000
                     + f"\n__SCCACHE_STATS__\nstdout-{participant}-end\n")
    sys.stderr.write(f"stderr-{participant}-begin\n" + "e" * 12000
                     + f"\nstderr-{participant}-end\n")
    sys.exit(int(os.environ.get("NS_EXIT_" + participant, "0")))
# Earlier successful controls need the same observable artifacts/results as
# the real transport. The live sibling separately verifies real compilation.
(target / "debug/deps").mkdir(parents=True)
binary = target / "debug/orbit_cache_probe"
binary.touch()
binary.chmod(0o700)
(target / "debug/deps/liborbit_cache_probe-fixture.rlib").touch()
print("6" if participant == "D" else "3")
print("__SCCACHE_STATS__\nCache hits (Rust) 1", flush=True)
if stage == "server-side-shared-tcp":
    if participant == "C":
        print("Compile requests 1", flush=True)
        Path(env["READY_FILE"]).touch()
        while not Path(env["DONE_FILE"]).exists():
            time.sleep(0.01)
    else:
        print("extern location does not exist", file=sys.stderr)
        sys.exit(42)
EOF
chmod +x "$ns_diagnostic_bin/bwrap" "$ns_diagnostic_bin/cargo"

assert_ns_diagnostics() {
  local stage="$1" c_status="$2" d_status="$3" e_status="$4"
  local fixture="$ns_fixture_root/ns-diagnostics-$stage-$c_status-$d_status"
  mkdir -p "$fixture/scratch"
  set +e
  env -i HOME="$ns_home" PATH="$ns_diagnostic_bin:/usr/bin:/bin" \
    TMPDIR="$fixture/scratch" ORBIT_COMPILER_CACHE_BIN="$ns_sccache" \
    ORBIT_COMPILER_CACHE_REQUIRE_NS=1 NS_REAL_CARGO="$NS_REAL_CARGO" NS_REAL_HOME="$NS_REAL_HOME" NS_DIAGNOSTIC_EVENTS="$fixture/events" \
    NS_FAIL_STAGE="$stage" NS_EXIT_C="$c_status" NS_EXIT_D="$d_status" NS_EXIT_E="$e_status" \
    "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" >"$fixture/out" 2>"$fixture/err"
  local status=$?
  set -e
  assert_eq "$status" 1 "$stage must fail"
  "$NS_REAL_PYTHON" - "$fixture" "$stage" "$c_status" "$d_status" "$e_status" <<'PYTEST'
import os
from pathlib import Path
import re
import sys

fixture = Path(sys.argv[1])
stage = sys.argv[2]
statuses = dict(zip("CDE", map(int, sys.argv[3:])))
participants = "E" if stage == "warm-identical-source" else "CD"
output = (fixture / "err").read_text()
bound = 23000 if stage == "client-side-shared-tcp" else 18000
assert len(output.encode()) < bound, "failure diagnostics must stay bounded"
for participant in participants:
    header = (f"stage={stage} participant={participant} "
              f"exit_status={statuses[participant]}\n")
    assert header in output, f"missing exact participant result: {header}"
    block = output.split(header, 1)[1].split("test-compiler-cache-namespaces:", 1)[0]
    for stream in ("stdout", "stderr"):
        assert re.search(rf"{stream} bytes=\d+ limit=4096\n", block), block[:200]
        assert f"{stream}-{participant}-begin\n" in block, "log head lost"
        assert f"{stream}-{participant}-end\n" in block, "log tail lost"
    assert block.count("[truncated: ") == 2, "both oversized streams must name truncation"
    assert "__SCCACHE_STATS__" in block, "retain stdout statistics even for successful peer"
if stage == "client-side-shared-tcp":
    assert f"stage={stage} sccache_server_log=" in output, "missing server log header"
    assert "sccache-server-log bytes=" in output, "missing server log stream report"
    assert f"sccache-server-{stage}-begin" in output, "server log head lost"
    assert f"sccache-server-{stage}-end" in output, "server log tail lost"
    server_block = output.split(f"stage={stage} sccache_server_log=", 1)[1]
    assert "[truncated: " in server_block, "oversized server log must name truncation"
else:
    assert "sccache-server-log" not in output, "non-shared stage must not report a server log"
# The script must report before removing logs, and leave neither fixture roots
# nor live/zombie transport children behind after its exit trap completes.
assert not list((fixture / "scratch").iterdir()), "namespace scratch leaked"
for line in (fixture / "events").read_text().splitlines():
    pid, root = line.split(" ", 1)
    assert not Path(root).exists(), "fixture root survived cleanup"
    try:
        os.kill(int(pid), 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError(f"owned transport child {pid} was not reaped")
PYTEST
}

assert_ns_diagnostics isolated-daemon 37 0 0
assert_ns_diagnostics warm-identical-source 0 0 23
assert_ns_diagnostics client-side-shared-tcp 37 0 0
assert_ns_diagnostics client-side-shared-tcp 0 41 0
assert_ns_diagnostics client-side-shared-tcp 37 41 0

# Python 3.10 on the applicable path: the supervisor's process_group needs 3.11,
# so the entrypoint must refuse before any participant starts and before WORKDIR
# exists. The shim answers only the version probe as 3.10.0 and runs everything
# else with the real python3. The stub bwrap accepts the /bin/true probe and
# writes no events there, so an event or a TMPDIR entry means the refusal came late.
ns_refuse_bin="$TMP/ns-refuse-bin"
ns_refuse_scratch="$ns_fixture_root/ns-refuse-scratch"
ns_refuse_events="$ns_fixture_root/ns-refuse-events"
mkdir -p "$ns_refuse_bin" "$ns_refuse_scratch"
cat > "$ns_refuse_bin/python3" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  *sys.version_info*) printf '3.10.0\n' ;;
  *) exec "$NS_REAL_PYTHON" "$@" ;;
esac
EOF
chmod +x "$ns_refuse_bin/python3"
set +e
env -i HOME="$ns_home" PATH="$ns_refuse_bin:$ns_diagnostic_bin:/usr/bin:/bin" \
  TMPDIR="$ns_refuse_scratch" NS_REAL_PYTHON="$NS_REAL_PYTHON" \
  NS_REAL_CARGO="$NS_REAL_CARGO" NS_REAL_HOME="$NS_REAL_HOME" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=1 \
  NS_DIAGNOSTIC_EVENTS="$ns_refuse_events" \
  "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" \
  >"$ns_fixture_root/refuse.out" 2>"$ns_fixture_root/refuse.err"
ns_refuse_status=$?
set -e
[[ "$ns_refuse_status" -eq 1 ]] || fail "Python 3.10 must refuse the applicable namespace path, got exit $ns_refuse_status"
grep -Fq "Python >= 3.11 is required" "$ns_fixture_root/refuse.err" \
  || fail "Python 3.10 refusal should name the required version, got: $(tr '\n' ' ' <"$ns_fixture_root/refuse.err")"
grep -Fq "found python3 3.10.0 at $ns_refuse_bin/python3" "$ns_fixture_root/refuse.err" \
  || fail "Python 3.10 refusal should name the interpreter, got: $(tr '\n' ' ' <"$ns_fixture_root/refuse.err")"
[[ ! -e "$ns_refuse_events" ]] || fail "a namespace participant started before the Python refusal"
[[ -z "$(ls -A "$ns_refuse_scratch")" ]] || fail "namespace WORKDIR was created before the Python refusal"

# Python 3.10 must not add a requirement to the not-applicable path: with
# namespaces refused, the probe still skips (exit 0) before any interpreter check.
rm -f "$NS_BWRAP_LOG"
run_live_ns "$ns_home" "$ns_refuse_bin:$ns_bwrap_dir:/usr/bin:/bin" "$ns_out" "$ns_err" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache"
assert_ns_skip "namespaces refused with Python 3.10"

# Model immediate PID/PGID reuse after reaping, without creating/signaling any
# process. Execute both embedded owners, including the independent watchdog.
# Failed anchor forks and preexec startup also exercise cleanup while the
# transport leader alone reserves its process group. The same entrypoint
# runs the port allocator's release and EXIT cleanup against an exited PID
# that has been reused: the model intercepts every signal.
"$NS_REAL_PYTHON" - "$ROOT" "$ns_fixture_root" "$ns_home" "$ns_diagnostic_bin" "$ns_sccache" <<'PYIDENTITY'
from pathlib import Path
import sys
sys.path.insert(0, str(Path(sys.argv[1]) / "scripts/build"))
from compiler_cache_process_regression import (
    allocator_identity_regression,
    group_lifetime_regression,
    hold_payload_regression,
    participant_identity_regression,
)
root = Path(sys.argv[1])
group_lifetime_regression(root)
participant_identity_regression(root, Path(sys.argv[2]), Path(sys.argv[3]),
                                Path(sys.argv[4]), Path(sys.argv[5]))
allocator_identity_regression(root)
hold_payload_regression(root, Path(sys.argv[2]), Path(sys.argv[3]))
PYIDENTITY

# Exercise the benchmark's actual namespace caller with checkout-local WORKDIR.
# Only lockfile generation is real; builds, cache and namespace transport are fixtures.
cat > "$ns_diagnostic_bin/git" <<'EOF'
#!/usr/bin/env bash
if [[ "$1" == archive ]]; then
  tar -cf - -C "$NS_BENCH_TREE" .
else
  printf 'fixture-head\n'
fi
EOF
chmod +x "$ns_diagnostic_bin/git"
ns_bench="$ns_fixture_root/ns-benchmark"
mkdir -p "$ns_bench/tree" "$ns_bench/work"
chmod 700 "$ns_bench/work" # the benchmark refuses a group/world-writable workdir
printf 'fixture\n' > "$ns_bench/tree/README.md"
# The pinned archive must carry the Cargo config and compiler wrapper that the
# benchmark reads from it, as a real archive of HEAD does.
mkdir -p "$ns_bench/tree/.cargo" "$ns_bench/tree/scripts/build"
cp "$ROOT/.cargo/config.toml" "$ns_bench/tree/.cargo/config.toml"
cp "$ROOT/scripts/build/rustc-compiler-cache.sh" "$ns_bench/tree/scripts/build/rustc-compiler-cache.sh"
env -i HOME="$ns_home" PATH="$ns_diagnostic_bin:/usr/bin:/bin" \
  NS_REAL_CARGO="$NS_REAL_CARGO" NS_REAL_HOME="$NS_REAL_HOME" NS_BENCH_TREE="$ns_bench/tree" \
  ORBIT_COMPILER_CACHE_BIN="$ns_sccache" ORBIT_COMPILER_CACHE_REQUIRE_NS=1 \
  ORBIT_COMPILER_CACHE_BENCH_DIR="$ns_bench/work" NS_DIAGNOSTIC_EVENTS="$ns_bench/events" \
  "$ROOT/scripts/build/bench-compiler-cache.sh" >"$ns_bench/out" 2>"$ns_bench/err" \
  || fail "checkout-local benchmark namespace caller failed: $(tail -c 2000 "$ns_bench/err")"
grep -Fq 'test-compiler-cache-namespaces: ok' "$ns_bench/out" \
  || fail "benchmark did not run its namespace fixture"

# Linux namespace supervision must adopt/reap escaped grandchildren. The outer
# fixture is itself a subreaper so even a broken candidate is fully cleaned up
# at the independent watchdog deadline; it never leaves a test process behind.
if [[ "$(uname -s)" == Linux ]]; then
  "$NS_REAL_PYTHON" - "$ROOT/scripts/build/test-compiler-cache-namespaces.sh" "$ns_fixture_root" \
    "$ns_home" "$ns_diagnostic_bin" "$ns_sccache" <<'PYTIMEOUT'
import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

script, tmp, home, fixture_bin, sccache = sys.argv[1:]
libc = ctypes.CDLL(None, use_errno=True)
assert libc.prctl(36, 1, 0, 0, 0) == 0, "fixture needs descendant reaping"

for scenario, stage, participants in [
    ("isolated-daemon", "isolated-daemon", "CD"),
    ("warm-identical-source", "warm-identical-source", "E"),
    ("client-side-shared-tcp", "client-side-shared-tcp", "CD"),
    ("owner-timeout", "server-side-shared-tcp", "C"),
    ("peer-timeout", "server-side-shared-tcp", "D"),
    ("failure-cleanup", "server-side-shared-tcp", "C"),
    ("success", "", ""),
]:
    fixture = Path(tmp) / ("ns-timeout-" + scenario)
    (fixture / "scratch").mkdir(parents=True)
    env = dict(HOME=home, PATH=fixture_bin + ":/usr/bin:/bin",
               TMPDIR=str(fixture / "scratch"), ORBIT_COMPILER_CACHE_BIN=sccache,
               ORBIT_COMPILER_CACHE_REQUIRE_NS="1", NS_SCENARIO=scenario,
               NS_REAL_CARGO=os.environ["NS_REAL_CARGO"], NS_REAL_HOME=os.environ["NS_REAL_HOME"],
               NS_DIAGNOSTIC_EVENTS=str(fixture / "events"),
               # Cleanup must finish before this longer participant deadline.
               ORBIT_COMPILER_CACHE_NS_WAIT_SECONDS="10" if scenario == "failure-cleanup" else "1")
    start = time.monotonic()
    with open(fixture / "out", "w") as out, open(fixture / "err", "w") as err:
        process = subprocess.Popen([script], env=env, stdout=out, stderr=err,
                                   start_new_session=True)
        try:
            # Observe without reaping so finally still owns the group identity.
            watch_end = start + 5
            while True:
                exited = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
                if exited is not None:
                    status = exited.si_status if exited.si_code == os.CLD_EXITED else -exited.si_status
                    break
                if time.monotonic() >= watch_end:
                    raise subprocess.TimeoutExpired([script], 5)
                time.sleep(0.01)
            elapsed = time.monotonic() - start
            output = (fixture / "err").read_text()
            assert status == (0 if scenario == "success" else 1), (scenario, status, output)
            assert elapsed < 5, (scenario, elapsed)
            if scenario == "success":
                assert "test-compiler-cache-namespaces: ok" in (fixture / "out").read_text()
            else:
                for participant in participants:
                    expected = 143 if scenario == "failure-cleanup" else 124
                    assert (f"stage={stage} participant={participant} exit_status={expected}") in output, output
                assert "stubborn transport ready" in output, output
                if stage in ("client-side-shared-tcp", "server-side-shared-tcp"):
                    assert f"stage={stage} sccache_server_log=" in output, output
                    assert "sccache-server-log bytes=" in output, output
                    assert f"sccache-server-{stage}-end" in output, output
            assert not list((fixture / "scratch").iterdir()), "namespace scratch leaked"
            events = (fixture / "events").read_text().splitlines()
            for line in events:
                pid, root = line.split(" ", 1)
                assert not Path(root).exists(), "fixture root survived cleanup"
                assert not Path(f"/proc/{pid}").exists(), f"{scenario}: child {pid} survived or was not reaped"
            print(f"namespace-supervision: {scenario} exit={status} elapsed={elapsed:.3f}s reaped={len(events)}", flush=True)
        finally:
            # Independent cleanup for assertion failures and the legacy hang.
            # As subreaper, this fixture owns all adopted descendants as well.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 3
            while True:
                children = [int(pid) for pid in Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children").read_text().split()
                            if int(pid) != process.pid]
                for pid in children:
                    try:
                        os.kill(int(pid), signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                for pid in children:
                    try:
                        os.waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        pass
                # The leader's exit reparents its descendants to this fixture.
                # Observe that exit while the leader stays unreaped, before the
                # child list is trusted; then reap the leader with no descendants.
                leader_exited = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
                remaining = Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children").read_text().split()
                if leader_exited and all(int(pid) == process.pid for pid in remaining):
                    break
                assert time.monotonic() < deadline, "fixture could not reap its children"
                time.sleep(0.01)
            process.wait(timeout=1)
PYTIMEOUT
fi

# Live mount-namespace compile lives in the sibling script and is invoked as
# a separate CI process after this unit process exits.

"$NS_REAL_PYTHON" "$ROOT/scripts/build/test-bench-compiler-cache.py"

printf 'test-compiler-cache: ok\n'
