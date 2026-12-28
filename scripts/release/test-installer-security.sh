#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

# Isolate host HOME, TMPDIR, ORBIT_* and proxy settings from installer fixtures.
mkdir -p "$TMP_ROOT/home" "$TMP_ROOT/tmp"
export HOME="$TMP_ROOT/home"
export TMPDIR="$TMP_ROOT/tmp"
for var in $(compgen -v ORBIT_ 2>/dev/null || true); do
  unset "$var"
done
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY http_proxy https_proxy all_proxy no_proxy

require_bin() {
  local bin="$1"
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "test-installer-security: required binary '$bin' not on PATH" >&2
    exit 2
  fi
}

require_bin node
require_bin openssl
require_bin python3
require_bin tar

target_name() {
  local os arch
  os="$(uname -s 2>/dev/null || true)"
  arch="$(uname -m 2>/dev/null || true)"

  case "${os}/${arch}" in
    Darwin/arm64 | Darwin/aarch64) echo "aarch64-apple-darwin" ;;
    Darwin/x86_64 | Darwin/amd64) echo "x86_64-apple-darwin" ;;
    Linux/x86_64 | Linux/amd64) echo "x86_64-unknown-linux-gnu" ;;
    Linux/arm64 | Linux/aarch64) echo "aarch64-unknown-linux-gnu" ;;
    *)
      echo "test-installer-security: unsupported platform ${os:-unknown}/${arch:-unknown}" >&2
      exit 2
      ;;
  esac
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  else
    openssl dgst -sha256 "$file" | awk '{print $NF}'
  fi
}

write_test_binary() {
  local dir="$1"
  cat > "$dir/orbit" <<'BIN'
#!/bin/sh
if [ -n "${ORBIT_TEST_EXEC_MARKER:-}" ]; then
  printf '%s\n' executed > "$ORBIT_TEST_EXEC_MARKER"
fi
if [ -n "${ORBIT_TEST_CALLS:-}" ]; then
  printf '%s\n' "$*" >> "$ORBIT_TEST_CALLS"
fi
if [ -n "${ORBIT_TEST_MIRROR_LISTING:-}" ] && [ "${1:-}" = init ]; then
  (cd "$ORBIT_UPDATE_RELEASE_DIR" && find . -type f | sort) > "$ORBIT_TEST_MIRROR_LISTING"
fi
if [ "${ORBIT_TEST_FAIL_HOST_PREP:-0}" = 1 ] && [ "${1:-}" = init ]; then
  exit 1
fi
if [ -n "${ORBIT_TEST_CLOCK_STARTED:-}" ] && [ "${1:-}" = clock ] && [ "${2:-}" = repair ]; then
  printf '%s\n' started > "$ORBIT_TEST_CLOCK_STARTED"
  waited=0
  while [ ! -e "$ORBIT_TEST_CLOCK_RELEASE" ] && [ "$waited" -lt 200 ]; do
    sleep 0.05
    waited=$((waited + 1))
  done
fi
printf '%s\n' "orbit test 0.0.0"
if [ "${ORBIT_TEST_BUILD_LINE:-0}" = 1 ]; then
  printf '%s\n' "0123456789abcdef (checkout)"
fi
BIN
  sed "s/orbit test 0\.0\.0/orbit test ${FIXTURE_PROGRAM_VERSION:-0.0.0}/" "$dir/orbit" > "$dir/orbit.versioned"
  mv "$dir/orbit.versioned" "$dir/orbit"
  chmod 755 "$dir/orbit"
}

sign_checksums() {
  local private_key="$1"
  local checksums="$2"
  local signature="$3"
  openssl dgst -sha256 -sign "$private_key" -out "$signature" "$checksums"
}

make_regular_archive() {
  local archive="$1"
  local build_dir="$TMP_ROOT/build-regular"
  rm -rf "$build_dir"
  mkdir -p "$build_dir"
  write_test_binary "$build_dir"
  tar -czf "$archive" -C "$build_dir" orbit
}

make_symlink_archive() {
  local archive="$1"
  local build_dir="$TMP_ROOT/build-symlink"
  rm -rf "$build_dir"
  mkdir -p "$build_dir"
  ln -s /etc/passwd "$build_dir/orbit"
  tar -czf "$archive" -C "$build_dir" orbit
}

make_traversal_archive() {
  local archive="$1"
  local build_dir="$TMP_ROOT/build-traversal"
  rm -rf "$build_dir"
  mkdir -p "$build_dir/nested"
  printf '%s\n' "not orbit" > "$build_dir/evil"
  # GNU tar strips leading "../" from archive member names unless absolute-name
  # preservation is enabled, which would turn this fixture into a harmless
  # unexpected-member case instead of the traversal case it is meant to cover.
  tar -czPf "$archive" -C "$build_dir/nested" ../evil
}

prepare_release_dir() {
  local name="$1"
  local archive_kind="$2"
  local checksum_kind="$3"
  local signing_key="$4"
  local release_dir="$TMP_ROOT/$name"
  local asset="orbit-${TARGET}.tar.gz"
  local archive="$release_dir/$asset"
  mkdir -p "$release_dir"

  case "$archive_kind" in
    regular) make_regular_archive "$archive" ;;
    symlink) make_symlink_archive "$archive" ;;
    traversal) make_traversal_archive "$archive" ;;
    *)
      echo "unknown archive kind: $archive_kind" >&2
      exit 2
      ;;
  esac

  case "$checksum_kind" in
    correct) printf '%s  %s\n' "$(sha256_file "$archive")" "$asset" > "$release_dir/orbit-checksums.txt" ;;
    wrong) printf '%064d  %s\n' 0 "$asset" > "$release_dir/orbit-checksums.txt" ;;
    *)
      echo "unknown checksum kind: $checksum_kind" >&2
      exit 2
      ;;
  esac

  # The list names this release's version unless the case leaves it out.
  if [ "${FIXTURE_LISTED_VERSION:-0.0.0}" != none ]; then
    printf '%s\n' "${FIXTURE_LISTED_VERSION:-0.0.0}" > "$release_dir/orbit-version.txt"
    printf '%s  %s\n' "$(sha256_file "$release_dir/orbit-version.txt")" orbit-version.txt >> "$release_dir/orbit-checksums.txt"
  fi

  sign_checksums "$signing_key" "$release_dir/orbit-checksums.txt" "$release_dir/orbit-checksums.txt.sig"
  echo "$release_dir"
}

run_shell_install() {
  local release_dir="$1"
  local install_dir="$2"
  local marker="$3"
  env -u ORBIT_RELEASE_PUBLIC_KEY_FILE \
    -u ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE \
    -u ORBIT_INSTALL_REPO \
    ORBIT_VERSION="${FIXTURE_REQUESTED_VERSION:-}" \
    ORBIT_INSTALL_BASE_URL="file://$release_dir" \
    ORBIT_INSTALL_DIR="$install_dir" \
    ORBIT_RELEASE_TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" \
    ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1 \
    ORBIT_TEST_EXEC_MARKER="$marker" \
    ORBIT_TEST_CALLS="$marker.calls" \
    sh "$ROOT/install.sh"
}

expect_shell_failure() {
  local release_dir="$1"
  local label="$2"
  local expected_error="$3"
  local install_dir="$TMP_ROOT/install-$label"
  local marker="$TMP_ROOT/marker-$label"
  local log_file="$TMP_ROOT/$label.log"

  if [ -z "$expected_error" ]; then
    echo "FAIL: expect_shell_failure for $label must assert an expected error" >&2
    exit 1
  fi
  if run_shell_install "$release_dir" "$install_dir" "$marker" > "$log_file" 2>&1; then
    echo "FAIL: shell installer accepted $label" >&2
    cat "$log_file" >&2
    exit 1
  fi
  if [ -e "$marker" ]; then
    echo "FAIL: shell installer executed binary for $label" >&2
    exit 1
  fi
  if [ -e "$install_dir/orbit" ] || [ -L "$install_dir/orbit" ]; then
    echo "FAIL: shell installer installed binary for $label" >&2
    exit 1
  fi
  if ! grep -q "$expected_error" "$log_file"; then
    echo "FAIL: shell installer rejected $label for an unexpected reason" >&2
    cat "$log_file" >&2
    exit 1
  fi
}

# Run the installer over an Orbit $3 for the requested version $2 (empty for
# none). With an expected error $5 the installed program must stay as it was;
# without one it must be replaced by the program reporting $4.
expect_version_check() {
  local release_dir="$1" requested="$2" installed="$3" program="$4" expected_error="${5:-}"
  local label="version-$((version_case += 1))"
  local install_dir="$TMP_ROOT/install-$label" log_file="$TMP_ROOT/$label.log" status=0

  mkdir -p "$install_dir"
  printf '#!/bin/sh\necho "orbit %s"\n' "$installed" > "$install_dir/orbit"
  chmod 755 "$install_dir/orbit"
  cp "$install_dir/orbit" "$TMP_ROOT/$label.before"

  FIXTURE_REQUESTED_VERSION="$requested" \
    run_shell_install "$release_dir" "$install_dir" "$TMP_ROOT/marker-$label" > "$log_file" 2>&1 || status=$?

  if [ -n "$expected_error" ]; then
    if [ "$status" -ne 0 ] && grep -qF "$expected_error" "$log_file" \
      && cmp -s "$install_dir/orbit" "$TMP_ROOT/$label.before"; then
      return
    fi
  elif [ "$status" -eq 0 ] && [ "$("$install_dir/orbit" --version | awk 'NR == 1 { print $NF }')" = "$program" ]; then
    return
  fi
  echo "FAIL: shell installer $label: requested '$requested' over $installed from $release_dir, expected '${expected_error:-success}', exit $status" >&2
  cat "$log_file" >&2
  exit 1
}

# A release whose signed list names version $2 (or `none`) and whose program
# reports $3.
versioned_release() {
  FIXTURE_LISTED_VERSION="$2" FIXTURE_PROGRAM_VERSION="$3" \
    prepare_release_dir "$1" regular correct "$CURRENT_PRIVATE_KEY"
}

# Deliver a signal while the installed binary is in best-effort `clock repair`.
# The installer must stop with the signal's status and must not run on to the
# PATH advice, and its EXIT cleanup must still remove its temporary directory.
expect_shell_signal_exit() {
  local release_dir="$1"
  local signal="$2"
  local expected_status="$3"
  local label="signal-$signal"
  local install_dir="$TMP_ROOT/install-$label"
  local clock_started="$TMP_ROOT/clock-started-$label"
  local clock_release="$TMP_ROOT/clock-release-$label"
  local tmp_dir="$TMP_ROOT/tmp-$label"
  local log_file="$TMP_ROOT/$label.log"
  local pid status=0 polls=0

  mkdir -p "$tmp_dir"
  # ci-guardrails starts self-tests as background jobs, so SIGINT can reach
  # this test ignored. Reset signal dispositions before exec: a shell cannot
  # trap a signal that was ignored when it started.
  env ORBIT_INSTALL_BASE_URL="file://$release_dir" \
    ORBIT_INSTALL_DIR="$install_dir" \
    ORBIT_RELEASE_TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" \
    ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1 \
    ORBIT_TEST_CLOCK_STARTED="$clock_started" \
    ORBIT_TEST_CLOCK_RELEASE="$clock_release" \
    TMPDIR="$tmp_dir" \
    python3 -c 'import os, signal, sys
for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
    signal.signal(sig, signal.SIG_DFL)
os.execv("/bin/sh", ["/bin/sh", sys.argv[1]])' "$ROOT/install.sh" \
    > "$log_file" 2>&1 &
  pid=$!

  while [ ! -e "$clock_started" ]; do
    polls=$((polls + 1))
    if [ "$polls" -gt 200 ]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      echo "FAIL: shell installer never reached clock repair for SIG$signal" >&2
      cat "$log_file" >&2
      exit 1
    fi
    sleep 0.05
  done

  kill "-$signal" "$pid"
  # Releasing the repair only after the signal is queued makes delivery land
  # inside the still-running command substitution, not after it returns.
  : > "$clock_release"
  wait "$pid" || status=$?

  if [ "$status" -ne "$expected_status" ]; then
    echo "FAIL: shell installer exited $status after SIG$signal, expected $expected_status" >&2
    cat "$log_file" >&2
    exit 1
  fi
  if grep -q 'Add Orbit to your PATH' "$log_file"; then
    echo "FAIL: shell installer continued after SIG$signal" >&2
    cat "$log_file" >&2
    exit 1
  fi
  if compgen -G "$tmp_dir/orbit-install.*" > /dev/null; then
    echo "FAIL: shell installer left its temporary directory after SIG$signal" >&2
    exit 1
  fi
}

CURRENT_PRIVATE_KEY="$TMP_ROOT/current-release-signing.key"
CURRENT_PUBLIC_KEY="$TMP_ROOT/current-release-signing.pub"
EXPIRED_PRIVATE_KEY="$TMP_ROOT/expired-release-signing.key"
EXPIRED_PUBLIC_KEY="$TMP_ROOT/expired-release-signing.pub"
REVOKED_PRIVATE_KEY="$TMP_ROOT/revoked-release-signing.key"
REVOKED_PUBLIC_KEY="$TMP_ROOT/revoked-release-signing.pub"
UNTRUSTED_PRIVATE_KEY="$TMP_ROOT/untrusted-release-signing.key"
UNTRUSTED_PUBLIC_KEY="$TMP_ROOT/untrusted-release-signing.pub"
TRUSTED_KEYS_FILE="$TMP_ROOT/trusted-release-keys.txt"

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$CURRENT_PRIVATE_KEY" >/dev/null 2>&1
openssl rsa -pubout -in "$CURRENT_PRIVATE_KEY" -out "$CURRENT_PUBLIC_KEY" >/dev/null 2>&1
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$EXPIRED_PRIVATE_KEY" >/dev/null 2>&1
openssl rsa -pubout -in "$EXPIRED_PRIVATE_KEY" -out "$EXPIRED_PUBLIC_KEY" >/dev/null 2>&1
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$REVOKED_PRIVATE_KEY" >/dev/null 2>&1
openssl rsa -pubout -in "$REVOKED_PRIVATE_KEY" -out "$REVOKED_PUBLIC_KEY" >/dev/null 2>&1
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$UNTRUSTED_PRIVATE_KEY" >/dev/null 2>&1
openssl rsa -pubout -in "$UNTRUSTED_PRIVATE_KEY" -out "$UNTRUSTED_PUBLIC_KEY" >/dev/null 2>&1

printf 'current|2099-12-31||%s\n' "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
printf 'expired|2000-01-01||%s\n' "$EXPIRED_PUBLIC_KEY" >> "$TRUSTED_KEYS_FILE"
printf 'revoked|2099-12-31|2026-05-23|%s\n' "$REVOKED_PUBLIC_KEY" >> "$TRUSTED_KEYS_FILE"

PRIVATE_KEY="$CURRENT_PRIVATE_KEY"
PUBLIC_KEY="$CURRENT_PUBLIC_KEY"

TARGET="$(target_name)"

good_release="$(prepare_release_dir good regular correct "$CURRENT_PRIVATE_KEY")"
# Exercise the public installer against a release whose archive keeps moving for
# more than 30 seconds. A retry receives 404 so a regression fails promptly.
ROOT="$ROOT" RELEASE_DIR="$good_release" TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" \
  INSTALL_DIR="$TMP_ROOT/install-slow" TARGET="$TARGET" node <<'NODE'
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');

const archive = `orbit-${process.env.TARGET}.tar.gz`;
let archiveRequests = 0;
let timer;
const server = http.createServer((req, res) => {
  const name = req.url.slice(1);
  if (![archive, 'orbit-checksums.txt', 'orbit-checksums.txt.sig', 'orbit-version.txt'].includes(name)) {
    res.writeHead(404).end();
    return;
  }
  const data = fs.readFileSync(path.join(process.env.RELEASE_DIR, name));
  if (name !== archive) {
    res.writeHead(200, { 'Content-Length': data.length }).end(data);
    return;
  }
  if (++archiveRequests !== 1) {
    res.writeHead(404).end();
    return;
  }
  res.writeHead(200, { 'Content-Length': data.length });
  let part = 0;
  const send = () => {
    const start = Math.floor(part * data.length / 33);
    part += 1;
    res.write(data.subarray(start, Math.floor(part * data.length / 33)));
    if (part === 33) {
      clearInterval(timer);
      res.end();
    }
  };
  send();
  timer = setInterval(send, 1000);
  res.on('close', () => clearInterval(timer));
});
server.listen(0, '127.0.0.1', () => {
  const started = Date.now();
  // The Python anchor remains the group leader until streams close or the
  // watchdog cancels it. It ignores TERM and can therefore reserve the group
  // identity until the final KILL. The installer itself uses normal signals.
  const anchor = String.raw`
import os, signal, subprocess, sys
signal.signal(signal.SIGTERM, signal.SIG_IGN)
def reset(): signal.signal(signal.SIGTERM, signal.SIG_DFL)
child = subprocess.Popen(['sh', sys.argv[1]], preexec_fn=reset)
os.close(1); os.close(2)
code = child.wait()
os.write(3, (str(code) + '\n').encode())
os.read(0, 1)
`;
  const child = spawn('python3', ['-c', anchor, path.join(process.env.ROOT, 'install.sh')], {
    detached: true,
    env: { ...process.env, ORBIT_INSTALL_BASE_URL: `http://127.0.0.1:${server.address().port}`,
      ORBIT_INSTALL_DIR: process.env.INSTALL_DIR,
      ORBIT_RELEASE_TRUSTED_KEYS_FILE: process.env.TRUSTED_KEYS_FILE,
      ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE: '1' },
    stdio: ['pipe', 'pipe', 'pipe', 'pipe'],
  });
  // The signal policy is checked against a reaped leader and a pending
  // teardown without signalling any unrelated operating-system process.
  const maySignal = state => !state.released && !state.exited;
  const assert = require('node:assert/strict');
  assert.equal(maySignal({ released: true, exited: true }), false);
  assert.equal(maySignal({ released: false, exited: true }), false);
  assert.equal(maySignal({ released: false, exited: false }), true);
  let output = '', installerStatus = '', ended = 0, cancelling = false;
  const identity = { released: false, exited: false };
  child.stdout.on('data', chunk => { output += chunk; });
  child.stderr.on('data', chunk => { output += chunk; });
  const maybeRelease = () => {
    if (!cancelling && !identity.released && installerStatus.includes('\n') && ended === 2) {
      identity.released = true;
      clearTimeout(deadline);
      child.stdin.end('x');
    }
  };
  child.stdout.on('end', () => { ended++; maybeRelease(); });
  child.stderr.on('end', () => { ended++; maybeRelease(); });
  child.stdio[3].on('data', chunk => { installerStatus += chunk; maybeRelease(); });
  child.on('exit', () => { identity.exited = true; });
  const signalOwnedGroup = sig => {
    if (maySignal(identity) && child.pid) {
      try { process.kill(-child.pid, sig); }
      catch (err) { if (err.code !== 'ESRCH') throw err; }
    }
  };
  let killEscalation;
  const deadline = setTimeout(() => {
    cancelling = true;
    signalOwnedGroup('SIGTERM');
    killEscalation = setTimeout(() => signalOwnedGroup('SIGKILL'), 2000);
  }, 50000);
  child.on('error', err => {
    clearTimeout(deadline);
    clearTimeout(killEscalation);
    clearInterval(timer);
    server.close();
    console.error(`FAIL: slow progressing archive spawn error: ${err}`);
    process.exitCode = 1;
  });
  child.on('close', code => {
    clearTimeout(deadline);
    clearTimeout(killEscalation);
    clearInterval(timer);
    server.close();
    const installerCode = Number(installerStatus.trim());
    if (cancelling || code !== 0 || !installerStatus.includes('\n') || installerCode !== 0 ||
        archiveRequests !== 1 || Date.now() - started <= 30000 ||
        !fs.existsSync(path.join(process.env.INSTALL_DIR, 'orbit'))) {
      console.error(`FAIL: slow progressing archive: exit=${installerStatus.trim()}, requests=${archiveRequests}\n${output}`);
      process.exitCode = 1;
    }
  });
});
NODE
bad_checksum_release="$(prepare_release_dir bad-checksum regular wrong "$CURRENT_PRIVATE_KEY")"
expired_key_release="$(prepare_release_dir expired-key regular correct "$EXPIRED_PRIVATE_KEY")"
revoked_key_release="$(prepare_release_dir revoked-key regular correct "$REVOKED_PRIVATE_KEY")"
untrusted_key_release="$(prepare_release_dir untrusted-key regular correct "$UNTRUSTED_PRIVATE_KEY")"
symlink_release="$(prepare_release_dir symlink symlink correct "$CURRENT_PRIVATE_KEY")"
traversal_release="$(prepare_release_dir traversal traversal correct "$CURRENT_PRIVATE_KEY")"

expect_shell_failure "$bad_checksum_release" "checksum-mismatch" 'checksum verification failed'
expect_shell_failure "$expired_key_release" "expired-key" 'expired release signing key expired'
expect_shell_failure "$revoked_key_release" "revoked-key" 'revoked release signing key revoked'
expect_shell_failure "$untrusted_key_release" "untrusted-key" 'no trusted release signing key matched'
expect_shell_failure "$symlink_release" "symlink-member" 'release archive member is a symlink'
expect_shell_failure "$traversal_release" "traversal-member" 'unsafe release archive member'

expect_shell_signal_exit "$good_release" HUP 129
expect_shell_signal_exit "$good_release" INT 130
expect_shell_signal_exit "$good_release" TERM 143

# Use the same malformed dates for both installers and both optional fields.
malformed_dates=('next-month' '2026-1-01' '2026-01-1' '26-01-01'
  '20260101' ' 2026-01-01' '2026-01-01 ' '2026-01-01extra')
MALFORMED_DATES_FILE="$TMP_ROOT/malformed-release-dates.json"
node -e 'process.stdout.write(JSON.stringify(process.argv.slice(1)))' \
  "${malformed_dates[@]}" > "$MALFORMED_DATES_FILE"
VALID_TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE"
TRUSTED_KEYS_FILE="$TMP_ROOT/malformed-trusted-release-keys.txt"
date_case=0
for malformed_date in "${malformed_dates[@]}"; do
  date_case=$((date_case + 1))
  printf 'current|%s||%s\n' "$malformed_date" "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
  expect_shell_failure "$good_release" "malformed-not-after-$date_case" 'invalid release signing key date'
  printf 'current|2099-12-31|%s|%s\n' "$malformed_date" "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
  expect_shell_failure "$good_release" "malformed-revoked-at-$date_case" 'invalid release signing key date'
done
printf 'current|next-month||%s' "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
expect_shell_failure "$good_release" 'malformed-not-after-no-final-newline' 'invalid release signing key date'
# A matching valid key must not hide malformed metadata later in the trust set.
for field in not_after revoked_at; do
  printf 'current|2099-12-31||%s\n' "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
  if [ "$field" = not_after ]; then
    printf 'unused|next-month||%s' "$EXPIRED_PUBLIC_KEY" >> "$TRUSTED_KEYS_FILE"
  else
    printf 'unused|2099-12-31|next-month|%s' "$EXPIRED_PUBLIC_KEY" >> "$TRUSTED_KEYS_FILE"
  fi
  expect_shell_failure "$good_release" "malformed-unused-$field" 'invalid release signing key date'
done
printf 'current|||%s' "$CURRENT_PUBLIC_KEY" > "$TRUSTED_KEYS_FILE"
run_shell_install "$good_release" "$TMP_ROOT/install-empty-dates" "$TMP_ROOT/marker-empty-dates" \
  > "$TMP_ROOT/empty-dates.log" 2>&1
test -x "$TMP_ROOT/install-empty-dates/orbit"
test -f "$TMP_ROOT/marker-empty-dates"
TRUSTED_KEYS_FILE="$VALID_TRUSTED_KEYS_FILE"

good_install_dir="$TMP_ROOT/install-good"
good_marker="$TMP_ROOT/marker-good"
run_shell_install "$good_release" "$good_install_dir" "$good_marker" > "$TMP_ROOT/good.log" 2>&1
test -x "$good_install_dir/orbit"
test -f "$good_marker"
if [[ "$TARGET" == *-unknown-linux-gnu ]]; then
  if ! grep -Fxq 'init --host-prerequisites-only --non-interactive' "$good_marker.calls"; then
    echo "FAIL: shell installer did not invoke Linux onboarding" >&2
    exit 1
  fi
  # A custom base URL is mirrored for preparation, carrying the bundled
  # Bubblewrap the signed manifest lists for this architecture.
  case "$TARGET" in
    x86_64-*) bwrap_asset=orbit-bwrap-x86_64-linux ;;
    *) bwrap_asset=orbit-bwrap-aarch64-linux ;;
  esac
  bwrap_release="$TMP_ROOT/bwrap-release"
  cp -R "$good_release" "$bwrap_release"
  printf '%s\n' "not really bwrap" > "$bwrap_release/$bwrap_asset"
  printf '%s  %s\n' "$(sha256_file "$bwrap_release/$bwrap_asset")" "$bwrap_asset" >> "$bwrap_release/orbit-checksums.txt"
  sign_checksums "$CURRENT_PRIVATE_KEY" "$bwrap_release/orbit-checksums.txt" "$bwrap_release/orbit-checksums.txt.sig"
  ORBIT_TEST_MIRROR_LISTING="$TMP_ROOT/mirror-listing" \
    run_shell_install "$bwrap_release" "$TMP_ROOT/install-bwrap" "$TMP_ROOT/marker-bwrap" > "$TMP_ROOT/bwrap.log" 2>&1
  expected_listing="$(printf './v0.0.0/%s\n' "$bwrap_asset" orbit-checksums.txt orbit-checksums.txt.sig | sort)"
  if [ "$(cat "$TMP_ROOT/mirror-listing")" != "$expected_listing" ]; then
    echo "FAIL: shell installer did not mirror the bundled Bubblewrap for Linux onboarding" >&2
    cat "$TMP_ROOT/mirror-listing" >&2
    exit 1
  fi
  # A binary whose --version adds a build-identity line still names the
  # mirror directory from the first line only.
  ORBIT_TEST_BUILD_LINE=1 ORBIT_TEST_MIRROR_LISTING="$TMP_ROOT/mirror-listing-build" \
    run_shell_install "$bwrap_release" "$TMP_ROOT/install-bwrap-build" "$TMP_ROOT/marker-bwrap-build" > "$TMP_ROOT/bwrap-build.log" 2>&1
  if [ "$(cat "$TMP_ROOT/mirror-listing-build")" != "$expected_listing" ]; then
    echo "FAIL: shell installer mis-named the mirror directory for a two-line --version" >&2
    cat "$TMP_ROOT/mirror-listing-build" >&2
    exit 1
  fi
  if ORBIT_TEST_FAIL_HOST_PREP=1 run_shell_install "$good_release" "$TMP_ROOT/install-prep-failure" "$TMP_ROOT/marker-prep-failure" > "$TMP_ROOT/prep-failure.log" 2>&1; then
    echo "FAIL: shell installer claimed success after Linux onboarding failed" >&2
    exit 1
  fi
fi

version_case=0
new_release="$(versioned_release named-0.63.0 0.63.0 0.63.0)"
unnamed_new_release="$(versioned_release unnamed-0.63.0 none 0.63.0)"
old_release="$(versioned_release unnamed-0.62.0 none 0.62.0)"
repeated_release="$(versioned_release repeated 0.63.0 0.63.0)"
printf '%064d  dist/orbit-%s.tar.gz\n' 0 "$TARGET" >> "$repeated_release/orbit-checksums.txt"
sign_checksums "$CURRENT_PRIVATE_KEY" "$repeated_release/orbit-checksums.txt" "$repeated_release/orbit-checksums.txt.sig"
changed_release="$(versioned_release changed-version-file 0.63.0 0.63.0)"
echo 0.64.0 > "$changed_release/orbit-version.txt"

expect_version_check "$new_release" 0.64.0 0.61.0 '' 'belongs to another release than the requested Orbit 0.64.0'
expect_version_check "$new_release" 0.62.0 0.61.0 '' 'belongs to another release than the requested Orbit 0.62.0'
expect_version_check "$unnamed_new_release" v0.63.0 0.61.0 '' 'does not list orbit-version.txt'
expect_version_check "$unnamed_new_release" '' 0.61.0 '' 'does not list orbit-version.txt'
expect_version_check "$old_release" 0.61.0 0.60.0 '' 'reports version 0.62.0, not the requested Orbit 0.61.0'
expect_version_check "$new_release" '' 0.64.0 '' 'refusing to replace Orbit 0.64.0 with the older release 0.63.0'
expect_version_check "$new_release" '' 0.63.1-rc.1 '' 'refusing to replace Orbit 0.63.1-rc.1'
expect_version_check "$repeated_release" 0.63.0 0.61.0 '' "lists orbit-$TARGET.tar.gz more than once"
expect_version_check "$changed_release" '' 0.61.0 '' 'checksum verification failed for orbit-version.txt'
expect_version_check "$new_release" latest 0.61.0 '' 'ORBIT_VERSION must be a release version'

expect_version_check "$new_release" v0.63.0 0.64.0 0.63.0
expect_version_check "$old_release" 0.62.0 0.64.0 0.62.0
expect_version_check "$new_release" '' 0.62.0 0.63.0
expect_version_check "$new_release" '' 0.63.0-rc.1 0.63.0
expect_version_check "$new_release" '' unreadable 0.63.0

# A download that starts on https may be redirected to https, never to http.
# Runs with curl, with the host's wget where it is installed, and with stand-ins
# for wget2 and BusyBox wget.
https_dir="$TMP_ROOT/https"
mkdir -p "$https_dir/wget-only" "$https_dir/wget2-only" "$https_dir/busybox-only"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=127.0.0.1 -addext 'subjectAltName=IP:127.0.0.1' \
  -keyout "$https_dir/key.pem" -out "$https_dir/cert.pem" >/dev/null 2>&1
printf 'ca_certificate = %s\n' "$https_dir/cert.pem" > "$https_dir/wgetrc"
for tool in sh awk cat chmod cp date find grep install mkdir mktemp openssl rm sed sleep sort tar tr uname gzip; do
  if tool_path="$(command -v "$tool")"; then
    for downloader_dir in wget-only wget2-only busybox-only; do
      ln -s "$tool_path" "$https_dir/$downloader_dir/$tool"
    done
  fi
done
if tool_path="$(command -v wget)"; then
  ln -s "$tool_path" "$https_dir/wget-only/wget"
fi
# wget2 exits 0 and saves nothing for a redirect it does not follow and for a
# 429, and exits 8 for other HTTP errors. BusyBox wget has no --max-redirect and
# follows every redirect, http ones included.
{
  printf '#!%s\n' "$(command -v node)"
  cat <<'NODE'
const fs = require('node:fs');
const path = require('node:path');

const args = process.argv.slice(2);
const busybox = path.basename(__dirname) === 'busybox-only';
if (busybox) {
  const unknown = args.find((arg) => /^--(max-redirect|version|help)/.test(arg));
  if (unknown) {
    console.error(`wget: unrecognized option '${unknown}'\nUsage: wget [-cqS] [-O FILE] [-T SEC] URL...`);
    process.exit(1);
  }
} else if (args.includes('--version')) {
  console.log('GNU Wget2 2.2.0');
  process.exit(0);
}

const get = (url) => require(`node:${url.protocol.slice(0, -1)}`).get(url, (res) => {
  console.log(`HTTP ${res.statusCode >= 400 ? 'ERROR ' : ''}response ${res.statusCode} [${url}]`);
  res.resume();
  if (res.headers.location) {
    const next = new URL(res.headers.location, url);
    const refused = args.includes('--max-redirect=0')
      || (args.includes('--https-only') && next.protocol !== 'https:');
    return refused ? process.exit(0) : get(next);
  }
  if (res.statusCode !== 200) process.exit(res.statusCode === 429 && !busybox ? 0 : 8);
  res.pipe(fs.createWriteStream(args[args.indexOf('-O') + 1]));
});
get(new URL(args.at(-1)));
NODE
} > "$https_dir/wget2-only/wget"
cp "$https_dir/wget2-only/wget" "$https_dir/busybox-only/wget"
chmod 755 "$https_dir/wget2-only/wget" "$https_dir/busybox-only/wget"
# Record the retry delays instead of waiting them out.
mkdir -p "$https_dir/sleep-stub"
printf '#!/bin/sh\nprintf "%%s\\n" "$1" >> "$ORBIT_TEST_SLEEPS"\n' > "$https_dir/sleep-stub/sleep"
chmod 755 "$https_dir/sleep-stub/sleep"
ROOT="$ROOT" RELEASE_DIR="$new_release" TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" HTTPS_DIR="$https_dir" node <<'NODE'
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const https = require('node:https');
const path = require('node:path');

const dir = process.env.HTTPS_DIR;
const serve = (res, name) => {
  const file = path.join(process.env.RELEASE_DIR, path.basename(name));
  if (!fs.existsSync(file)) return res.writeHead(404).end();
  return res.end(fs.readFileSync(file));
};
let plainRequests = 0;
// Requests received over https during one install, counted per file.
const requests = new Map();
const plain = http.createServer((req, res) => { plainRequests += 1; serve(res, req.url); });
const secure = https.createServer({
  key: fs.readFileSync(path.join(dir, 'key.pem')), cert: fs.readFileSync(path.join(dir, 'cert.pem')),
}, (req, res) => {
  const [, route, name] = req.url.split('/');
  const seen = (requests.get(name) || 0) + 1;
  requests.set(name, seen);
  // flaky-N answers N once for each file; always-N never stops.
  const [, mode, code] = route.match(/^(flaky|always)-(\d+)$/) || [];
  if (mode === 'always' || (mode === 'flaky' && seen === 1)) return res.writeHead(Number(code)).end();
  if (mode) return serve(res, name);
  const target = {
    'to-http': `http://127.0.0.1:${plain.address().port}/${name}`,
    'to-https': `https://127.0.0.1:${secure.address().port}/to-path/${name}`,
    'to-path': `/files/${name}`,
  }[route];
  if (!target) return serve(res, req.url);
  return res.writeHead(302, { location: target }).end();
});
const listen = (server) => new Promise((resolve) => { server.listen(0, '127.0.0.1', resolve); });

async function install(downloader, route) {
  const installDir = path.join(dir, `install-${downloader}-${route}`);
  const sleepLog = `${installDir}.sleeps`;
  const toolPath = downloader === 'curl' ? process.env.PATH : path.join(dir, `${downloader}-only`);
  requests.clear();
  const child = spawn('/bin/sh', [path.join(process.env.ROOT, 'install.sh')], {
    env: {
      ...process.env,
      PATH: `${path.join(dir, 'sleep-stub')}${path.delimiter}${toolPath}`,
      ORBIT_TEST_SLEEPS: sleepLog,
      CURL_CA_BUNDLE: path.join(dir, 'cert.pem'), WGETRC: path.join(dir, 'wgetrc'),
      SYSTEM_WGET2RC: path.join(dir, 'wgetrc'),
      NODE_EXTRA_CA_CERTS: path.join(dir, 'cert.pem'),
      ORBIT_INSTALL_BASE_URL: `https://127.0.0.1:${secure.address().port}/${route}`,
      ORBIT_INSTALL_DIR: installDir,
      ORBIT_RELEASE_TRUSTED_KEYS_FILE: process.env.TRUSTED_KEYS_FILE,
      ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE: '1',
    },
    stdio: ['ignore', 'pipe', 'pipe'], timeout: 60000,
  });
  let output = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', (chunk) => { output += chunk; });
  const status = await new Promise((resolve) => { child.on('close', resolve); });
  const sleeps = fs.existsSync(sleepLog) ? fs.readFileSync(sleepLog, 'utf8').trim().split('\n') : [];
  return { status, output, sleeps, counts: [...requests.values()],
    installed: fs.existsSync(path.join(installDir, 'orbit')) };
}

(async () => {
  await Promise.all([listen(plain), listen(secure)]);
  const hostWget = fs.existsSync(path.join(dir, 'wget-only/wget')) ? ['wget'] : [];
  for (const downloader of ['curl', ...hostWget, 'wget2']) {
    const allowed = await install(downloader, 'to-https');
    if (allowed.status !== 0 || !allowed.installed) {
      throw new Error(`${downloader} did not follow an https redirect: ${allowed.output}`);
    }
    const refused = await install(downloader, 'to-http');
    if (refused.status === 0 || refused.installed || plainRequests !== 0) {
      throw new Error(`${downloader} followed a redirect from https to http: ${refused.output}`);
    }
    if (refused.sleeps.length !== 0 || refused.counts.join() !== '1'
      || (downloader === 'wget2' && !/redirects are followed only to https/.test(refused.output))) {
      throw new Error(`${downloader} did not refuse an http redirect at once: ${refused.output}`);
    }
    for (const code of [429, 503]) {
      const recovered = await install(downloader, `flaky-${code}`);
      if (recovered.status !== 0 || !recovered.installed || recovered.counts.some((count) => count !== 2)
        || recovered.sleeps.some((delay) => delay !== '4') || recovered.sleeps.length !== recovered.counts.length) {
        throw new Error(`${downloader} did not retry one ${code} and install: ${recovered.output}`);
      }
      const exhausted = await install(downloader, `always-${code}`);
      if (exhausted.status === 0 || exhausted.installed || exhausted.counts.join() !== '4'
        || exhausted.sleeps.join() !== '4,8,16' || /redirect/i.test(exhausted.output)) {
        throw new Error(`${downloader} did not give up on a lasting ${code} after four attempts: ${exhausted.output}`);
      }
    }
  }
  for (const route of ['to-https', 'to-http']) {
    const unsupported = await install('busybox', route);
    if (unsupported.status === 0 || unsupported.installed || plainRequests !== 0
      || !/unsupported downloader.*Install curl/.test(unsupported.output)) {
      throw new Error(`a wget without --max-redirect was not refused: ${unsupported.output}`);
    }
  }
})().catch((error) => {
  console.error(`FAIL: ${error.message}`);
  process.exitCode = 1;
}).finally(() => { plain.close(); secure.close(); secure.closeAllConnections(); plain.closeAllConnections(); });
NODE

npm_checksums="$TMP_ROOT/npm-checksums.txt"
npm_signature="$TMP_ROOT/npm-checksums.txt.sig"
good_archive="$good_release/orbit-${TARGET}.tar.gz"
printf '%s  %s\n' "$(sha256_file "$good_archive")" "orbit-${TARGET}.tar.gz" > "$npm_checksums"
sign_checksums "$CURRENT_PRIVATE_KEY" "$npm_checksums" "$npm_signature"

npm_expired_signature="$TMP_ROOT/npm-checksums-expired.sig"
npm_revoked_signature="$TMP_ROOT/npm-checksums-revoked.sig"
npm_untrusted_signature="$TMP_ROOT/npm-checksums-untrusted.sig"
sign_checksums "$EXPIRED_PRIVATE_KEY" "$npm_checksums" "$npm_expired_signature"
sign_checksums "$REVOKED_PRIVATE_KEY" "$npm_checksums" "$npm_revoked_signature"
sign_checksums "$UNTRUSTED_PRIVATE_KEY" "$npm_checksums" "$npm_untrusted_signature"

ROOT="$ROOT" \
  TMP_ROOT="$TMP_ROOT" \
  PUBLIC_KEY="$PUBLIC_KEY" \
  EXPIRED_PUBLIC_KEY="$EXPIRED_PUBLIC_KEY" \
  REVOKED_PUBLIC_KEY="$REVOKED_PUBLIC_KEY" \
  CHECKSUMS="$npm_checksums" \
  SIGNATURE="$npm_signature" \
  EXPIRED_SIGNATURE="$npm_expired_signature" \
  REVOKED_SIGNATURE="$npm_revoked_signature" \
  UNTRUSTED_SIGNATURE="$npm_untrusted_signature" \
  GOOD_ARCHIVE="$good_archive" \
  SYMLINK_ARCHIVE="$symlink_release/orbit-${TARGET}.tar.gz" \
  TRAVERSAL_ARCHIVE="$traversal_release/orbit-${TARGET}.tar.gz" \
  MALFORMED_DATES_FILE="$MALFORMED_DATES_FILE" \
  TARGET="$TARGET" \
  node <<'NODE'
const fs = require('node:fs');
const path = require('node:path');
const installer = require(path.join(process.env.ROOT, 'npm/scripts/install-binary.js'));

function expectThrow(fn, pattern, label) {
  try {
    fn();
  } catch (err) {
    if (!pattern.test(err.message)) {
      throw new Error(`${label}: expected ${pattern}, got ${err.message}`);
    }
    return;
  }
  throw new Error(`${label}: expected failure`);
}

function withTempDir(label, fn) {
  const safeLabel = label.replace(/[^a-z0-9_-]/gi, '-');
  const dir = fs.mkdtempSync(path.join(process.env.TMP_ROOT, `${safeLabel}-`));
  try {
    return fn(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function expectExtractFailure(archivePath, pattern, label) {
  withTempDir(label, (dir) => {
    expectThrow(
      () => installer.extractTarGz(archivePath, dir),
      pattern,
      label
    );
  });
}

const publicKey = fs.readFileSync(process.env.PUBLIC_KEY, 'utf8');
const expiredPublicKey = fs.readFileSync(process.env.EXPIRED_PUBLIC_KEY, 'utf8');
const revokedPublicKey = fs.readFileSync(process.env.REVOKED_PUBLIC_KEY, 'utf8');
const checksumText = fs.readFileSync(process.env.CHECKSUMS, 'utf8');
const signature = fs.readFileSync(process.env.SIGNATURE);
const expiredSignature = fs.readFileSync(process.env.EXPIRED_SIGNATURE);
const revokedSignature = fs.readFileSync(process.env.REVOKED_SIGNATURE);
const untrustedSignature = fs.readFileSync(process.env.UNTRUSTED_SIGNATURE);
const goodArchive = fs.readFileSync(process.env.GOOD_ARCHIVE);
const asset = `orbit-${process.env.TARGET}.tar.gz`;
const trustedKeys = [
  { id: 'current', notAfter: '2099-12-31', revokedAt: null, publicKeyPem: publicKey },
  { id: 'expired', notAfter: '2000-01-01', revokedAt: null, publicKeyPem: expiredPublicKey },
  { id: 'revoked', notAfter: '2099-12-31', revokedAt: '2026-05-23', publicKeyPem: revokedPublicKey },
];

installer.verifyChecksumSignature(checksumText, signature, trustedKeys);
installer.verifyArchiveChecksum(asset, goodArchive, checksumText);
installer.validateArchiveMembers(process.env.GOOD_ARCHIVE);
withTempDir('npm-good-archive-extract', (dir) => {
  installer.extractTarGz(process.env.GOOD_ARCHIVE, dir);
  const extracted = path.join(dir, 'orbit');
  if (!fs.statSync(extracted).isFile()) {
    throw new Error('npm good archive extraction did not create a regular orbit file');
  }
});

const tamperedSignature = Buffer.from(signature);
tamperedSignature[0] = tamperedSignature[0] ^ 0xff;
expectThrow(
  () => installer.verifyChecksumSignature(checksumText, tamperedSignature, trustedKeys),
  /signature verification failed/,
  'npm signature failure'
);
expectThrow(
  () => installer.verifyChecksumSignature(checksumText, expiredSignature, trustedKeys),
  /expired release signing key expired/,
  'npm expired key rejection'
);
expectThrow(
  () => installer.verifyChecksumSignature(checksumText, revokedSignature, trustedKeys),
  /revoked release signing key revoked/,
  'npm revoked key rejection'
);
expectThrow(
  () => installer.verifyChecksumSignature(checksumText, untrustedSignature, trustedKeys),
  /no trusted release signing key matched/,
  'npm untrusted key rejection'
);
installer.verifyChecksumSignature(checksumText, signature, publicKey);
const malformedDates = JSON.parse(fs.readFileSync(process.env.MALFORMED_DATES_FILE, 'utf8'));
// Object inputs can preserve newlines that a line-based manifest cannot.
malformedDates.push('2099-12-31\n', '2099-12-31\r', '2099-12-31\nnext-month');
for (const malformedDate of malformedDates) {
  for (const field of ['notAfter', 'revokedAt']) {
    expectThrow(
      () => installer.verifyChecksumSignature(checksumText, signature, [
        { ...trustedKeys[0], [field]: malformedDate },
      ]),
      new RegExp(`invalid ${field}`),
      `npm malformed ${field}: ${JSON.stringify(malformedDate)}`
    );
    expectThrow(
      () => installer.verifyChecksumSignature(checksumText, signature, [
        trustedKeys[0], { ...trustedKeys[1], [field]: malformedDate },
      ]),
      new RegExp(`invalid ${field}`),
      `npm malformed unused ${field}: ${JSON.stringify(malformedDate)}`
    );
  }
}
if (
  !Array.isArray(installer.TRUSTED_RELEASE_KEYS) ||
  installer.TRUSTED_RELEASE_KEYS.length !== 1 ||
  installer.TRUSTED_RELEASE_KEYS[0].id !== 'orbit-release-key-3'
) {
  throw new Error('npm installer must expose only the current release signing key');
}
expectThrow(
  () => installer.verifyArchiveChecksum(asset, goodArchive, `0000000000000000000000000000000000000000000000000000000000000000  ${asset}\n`),
  /checksum mismatch/,
  'npm checksum failure'
);
expectExtractFailure(
  process.env.SYMLINK_ARCHIVE,
  /symlink/,
  'npm symlink archive rejection'
);
expectExtractFailure(
  process.env.TRAVERSAL_ARCHIVE,
  /unsafe release archive member/,
  'npm traversal archive rejection'
);
NODE

if env -u ORBIT_RELEASE_TRUSTED_KEYS_FILE \
  -u ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  -u ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  ORBIT_RELEASE_PUBLIC_KEY_FILE="$PUBLIC_KEY" \
  ROOT="$ROOT" \
  node -e 'const path = require("node:path"); const installer = require(path.join(process.env.ROOT, "npm/scripts/install-binary.js")); installer.acknowledgeTrustedPublicKeyOverride();' \
  > "$TMP_ROOT/npm-key-override-missing-ack.log" 2>&1; then
  echo "FAIL: npm installer accepted ORBIT_RELEASE_PUBLIC_KEY_FILE without acknowledgement" >&2
  exit 1
fi

env -u ORBIT_RELEASE_TRUSTED_KEYS_FILE \
  -u ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  ORBIT_RELEASE_PUBLIC_KEY_FILE="$PUBLIC_KEY" \
  ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE=1 \
  ROOT="$ROOT" \
  node -e 'const path = require("node:path"); const installer = require(path.join(process.env.ROOT, "npm/scripts/install-binary.js")); installer.acknowledgeTrustedPublicKeyOverride();' \
  > "$TMP_ROOT/npm-key-override-ack.log" 2>&1
grep -q "trusting replacement release signing key" "$TMP_ROOT/npm-key-override-ack.log"

if env -u ORBIT_RELEASE_PUBLIC_KEY_FILE \
  -u ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  -u ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  ORBIT_RELEASE_TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" \
  ROOT="$ROOT" \
  node -e 'const path = require("node:path"); const installer = require(path.join(process.env.ROOT, "npm/scripts/install-binary.js")); installer.acknowledgeTrustedKeysOverride();' \
  > "$TMP_ROOT/npm-keys-override-missing-ack.log" 2>&1; then
  echo "FAIL: npm installer accepted ORBIT_RELEASE_TRUSTED_KEYS_FILE without acknowledgement" >&2
  exit 1
fi

env -u ORBIT_RELEASE_PUBLIC_KEY_FILE \
  -u ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE \
  ORBIT_RELEASE_TRUSTED_KEYS_FILE="$TRUSTED_KEYS_FILE" \
  ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1 \
  ROOT="$ROOT" \
  node -e 'const path = require("node:path"); const installer = require(path.join(process.env.ROOT, "npm/scripts/install-binary.js")); installer.acknowledgeTrustedKeysOverride();' \
  > "$TMP_ROOT/npm-keys-override-ack.log" 2>&1
grep -q "trusting replacement release signing key set" "$TMP_ROOT/npm-keys-override-ack.log"

node --test "$ROOT/npm/tests/install-binary.test.js"

echo "test-installer-security: ok"
