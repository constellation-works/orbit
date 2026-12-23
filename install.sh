#!/bin/sh

set -eu

REPO="${ORBIT_INSTALL_REPO:-constellation-works/orbit}"
BINARY_NAME="orbit"
CHECKSUM_FILE="orbit-checksums.txt"
CHECKSUM_SIGNATURE_FILE="orbit-checksums.txt.sig"
# Holds the release's own version and a newline. The signed checksum list names
# it, which ties the list to one release.
VERSION_FILE="orbit-version.txt"
# The newest release whose checksum list does not name VERSION_FILE.
LAST_UNNAMED_VERSION="0.62.0"
INSTALL_DIR="${ORBIT_INSTALL_DIR:-$HOME/.orbit/bin}"

log() {
  printf '%s\n' "$*"
}

fail() {
  printf 'orbit installer: %s\n' "$*" >&2
  exit 1
}

warn() {
  printf 'orbit installer: %s\n' "$*" >&2
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || fail "required command not found: $1"
}

# Print where a redirect from the https address $1 leads, read from the response
# headers wget saved in $2. Anything but https is refused.
https_redirect() {
  next="$(awk 'tolower($1) == "location:" { next_url = $2 } END { print next_url }' "$2" | tr -d '\r')"
  case "$next" in
    [Hh][Tt][Tt][Pp][Ss]://*) printf '%s\n' "$next" ;;
    //*) printf 'https:%s\n' "$next" ;;
    /*) printf '%s%s\n' "$(printf '%s\n' "$1" | awk -F/ '{ print $1 "//" $3 }')" "$next" ;;
    *) fail "refusing a redirect from https to ${next:-an unnamed address}" ;;
  esac
}

download() (
  url="$1"
  destination="$2"

  # A download that starts on https may only be redirected to https.
  case "$url" in
    [Hh][Tt][Tt][Pp][Ss]://*) https_only=true ;;
    *) https_only=false ;;
  esac

  if command -v curl >/dev/null 2>&1; then
    downloader=curl
  elif command -v wget >/dev/null 2>&1; then
    downloader=wget
    # Each wget limits redirects to https differently, or not at all.
    if [ "$https_only" = true ]; then
      case "$(wget --version 2>&1)" in
        *"GNU Wget2 "*) downloader=wget2 ;;
        *)
          case "$(wget --help 2>&1)" in
            *--max-redirect*) ;;
            *) fail "this wget (such as BusyBox wget) is an unsupported downloader: it cannot limit redirects to https. Install curl and run the installer again" ;;
          esac
          ;;
      esac
    fi
  else
    fail "curl or wget is required to download Orbit releases"
  fi

  attempt=1
  delay=4
  while :; do
    rc=0
    retry=false
    set --
    if [ "$downloader" = curl ]; then
      [ "$https_only" = false ] || set -- --proto-redir '=https'
      status="$(curl -fsSL "$@" --connect-timeout 10 --speed-time 30 --speed-limit 1 \
        -w '%{http_code}' "$url" -o "$destination")" || rc=$?
      [ "$rc" -ne 0 ] || return 0
      case "$status" in
        429 | 5[0-9][0-9]) retry=true ;;
        4[0-9][0-9]) retry=false ;;
        *)
          case "$rc" in
            5 | 6 | 7 | 18 | 28 | 35 | 52 | 55 | 56 | 92) retry=true ;;
          esac
          ;;
      esac
    else
      # Wget's exit 8 covers every HTTP error: inspect the final status so
      # permanent 4xx failures do not get retried. Disable its own retries.
      # GNU Wget 1.x cannot limit redirects to https, so those are followed
      # here. wget2 reports no redirect this could follow, but it limits the
      # ones it follows itself with --https-only.
      case "$https_only/$downloader" in
        true/wget) set -- --max-redirect=0 ;;
        true/wget2) set -- --https-only ;;
      esac
      current_url="$url"
      redirects=0
      while :; do
        rc=0
        rm -f "$destination"
        # wget2 reports on stdout, wget on stderr.
        wget --tries=1 --timeout=30 "$@" --server-response -O "$destination" "$current_url" \
          >"$destination.download.err" 2>&1 || rc=$?
        if [ "$downloader" = wget2 ]; then
          [ "$rc" -ne 0 ] || [ ! -f "$destination" ] || return 0
          status="$(awk '/^HTTP ERROR response [0-9]+/ { code=$4 } END { print code }' "$destination.download.err")"
          [ "$rc" -eq 0 ] || break
          # wget2 exits 0 with no file for a redirect it does not follow, and
          # also for an HTTP error such as 429, which it reports as one.
          if [ -z "$status" ]; then
            cat "$destination.download.err" >&2
            fail "nothing was downloaded from ${url}: redirects are followed only to https"
          fi
          rc=8
          break
        fi
        [ "$rc" -ne 0 ] || return 0
        status="$(awk '/HTTP\/[0-9.]+ [0-9]+/ { code=$2 } END { print code }' "$destination.download.err")"
        case "$https_only/$status" in
          true/30[12378]) ;;
          *) break ;;
        esac
        [ "$redirects" -lt 10 ] || fail "too many redirects for ${url}"
        redirects=$((redirects + 1))
        current_url="$(https_redirect "$current_url" "$destination.download.err")" || return 1
      done
      cat "$destination.download.err" >&2
      case "$status" in
        429 | 5[0-9][0-9]) retry=true ;;
        4[0-9][0-9]) retry=false ;;
        *) [ "$rc" -ne 4 ] || retry=true ;;
      esac
    fi

    [ "$retry" = true ] && [ "$attempt" -lt 4 ] || return "$rc"
    warn "download failed; retrying in ${delay}s (attempt $((attempt + 1))/4)"
    sleep "$delay"
    delay=$((delay * 2))
    attempt=$((attempt + 1))
  done
)

# Key IDs are stable labels carried alongside the public key blocks below.
# The numeric suffix is a generation counter, not a date — IDs survive rotation
# so a key that has been the "successor" for a year is still readable by ID.
#
write_release_key_orbit_release_key_3() {
  destination="$1"

  cat > "$destination" <<'EOF'
-----BEGIN PUBLIC KEY-----
MIIBojANBgkqhkiG9w0BAQEFAAOCAY8AMIIBigKCAYEAoQGLKOvvsvXriGIQ0oxA
PcDyVHLM1iqXBCYXg+blQU41haEkG1eYabvDfeGcyGaC4awW7Q2uCZK05+/Hdjpe
cRUVxP+QWKCAHyretQwOsoXzutZjJgId/ZRiUJPS/FeJOSv0xrayaol0tmfeJ4mH
gFseCLq+mIIWIPRvXmYiKaUB//bjF79w/m4VXlyBhfi6n+f6x2UPG+gjjsjwG6mn
Orec31AAFCIIX69YAd21D3MBc4S89/LoYZCq3neDscZ09Y+e6Jg2HpoBstvqSnq/
3s34unLuIRlyB8jyK8CrdzT1E6YVB7+riAjycE9XMlLOQ2xA4tl6CKIx5YTKHyeW
npMLlbzNaVfFT7p3IPTxsoEI0SB3ZtO7/XhzuOvOpklYcqjW2DGw/yzr2epAqHE/
y4rLO3hkxWhxfgF5KPSR2iftc3LMONRGWELK6jpD5KB7No5vwIvjpVPUc5xA45Xw
tT/bo0mm4TvrumxYr1xyEHrdum+ej/WYz/0BZQlwDOtXAgMBAAE=
-----END PUBLIC KEY-----
EOF
}

release_date_number() {
  value="$1"

  case "$value" in
    "")
      return
      ;;
    [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9])
      printf '%s\n' "$value" | awk '{ gsub("-", ""); print }'
      ;;
    *)
      fail "invalid release signing key date: $value"
      ;;
  esac
}

write_builtin_trusted_key_records() {
  key_dir="${TMP_DIR}/trusted-release-keys"
  mkdir -p "$key_dir"

  current_key_path="${key_dir}/orbit-release-key-3.pub"
  write_release_key_orbit_release_key_3 "$current_key_path"

  printf 'orbit-release-key-3|2029-12-31||%s\n' "$current_key_path"
}

trusted_key_records() {
  if [ -n "${ORBIT_RELEASE_PUBLIC_KEY_FILE:-}" ] && [ -n "${ORBIT_RELEASE_TRUSTED_KEYS_FILE:-}" ]; then
    fail "ORBIT_RELEASE_PUBLIC_KEY_FILE and ORBIT_RELEASE_TRUSTED_KEYS_FILE cannot both be set"
  fi

  if [ -n "${ORBIT_RELEASE_TRUSTED_KEYS_FILE:-}" ]; then
    [ "${ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE:-}" = "1" ] \
      || fail "ORBIT_RELEASE_TRUSTED_KEYS_FILE requires ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1"
    [ -f "$ORBIT_RELEASE_TRUSTED_KEYS_FILE" ] || fail "ORBIT_RELEASE_TRUSTED_KEYS_FILE does not exist: $ORBIT_RELEASE_TRUSTED_KEYS_FILE"
    warn "ORBIT_RELEASE_TRUSTED_KEYS_FILE=$ORBIT_RELEASE_TRUSTED_KEYS_FILE set; trusting replacement release signing key set"
    cat "$ORBIT_RELEASE_TRUSTED_KEYS_FILE"
    return
  fi

  if [ -n "${ORBIT_RELEASE_PUBLIC_KEY_FILE:-}" ]; then
    [ "${ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE:-}" = "1" ] \
      || fail "ORBIT_RELEASE_PUBLIC_KEY_FILE requires ORBIT_RELEASE_PUBLIC_KEY_FILE_ACKNOWLEDGE_TRUST_CHANGE=1"
    [ -f "$ORBIT_RELEASE_PUBLIC_KEY_FILE" ] || fail "ORBIT_RELEASE_PUBLIC_KEY_FILE does not exist: $ORBIT_RELEASE_PUBLIC_KEY_FILE"
    warn "ORBIT_RELEASE_PUBLIC_KEY_FILE=$ORBIT_RELEASE_PUBLIC_KEY_FILE set; trusting replacement release signing key"
    warn "ORBIT_RELEASE_PUBLIC_KEY_FILE is deprecated; prefer ORBIT_RELEASE_TRUSTED_KEYS_FILE for the full trust set (key IDs, not_after, revoked_at)"
    printf 'override|||%s\n' "$ORBIT_RELEASE_PUBLIC_KEY_FILE"
    return
  fi

  write_builtin_trusted_key_records
}

verify_checksum_signature() {
  checksum_path="$1"
  signature_path="$2"
  records_path="${TMP_DIR}/trusted-release-key-records.txt"
  today_number="$(release_date_number "$(date -u '+%Y-%m-%d')")"

  trusted_key_records > "$records_path"

  # Validate every record before accepting a signature, including unused keys.
  # Keep validation out of conditional predicates: a subshell failure there
  # would not abort the installer under set -e.
  while IFS='|' read -r key_id not_after revoked_at public_key_path || [ -n "$key_id" ]; do
    case "$key_id" in
      "" | \#*) continue ;;
    esac
    release_date_number "$not_after" >/dev/null
    release_date_number "$revoked_at" >/dev/null
  done < "$records_path"

  while IFS='|' read -r key_id not_after revoked_at public_key_path || [ -n "$key_id" ]; do
    case "$key_id" in
      "" | \#*)
        continue
        ;;
    esac

    [ -n "$public_key_path" ] || fail "trusted release signing key ${key_id} has no public key path"
    [ -f "$public_key_path" ] || fail "trusted release signing key ${key_id} public key does not exist: $public_key_path"

    not_after_number="$(release_date_number "$not_after")" || exit 1
    if openssl dgst -sha256 -verify "$public_key_path" -signature "$signature_path" "$checksum_path" >/dev/null 2>&1; then
      if [ -n "$revoked_at" ]; then
        fail "release checksum signature was made by revoked release signing key ${key_id} (revoked ${revoked_at})"
      fi
      if [ -n "$not_after_number" ] && [ "$today_number" -gt "$not_after_number" ]; then
        fail "release checksum signature was made by expired release signing key ${key_id} (not_after ${not_after})"
      fi
      log "Authenticated ${CHECKSUM_FILE} with release signing key ${key_id}"
      return
    fi
  done < "$records_path"

  fail "release checksum signature verification failed for ${CHECKSUM_FILE}: no trusted release signing key matched"
}

compute_sha256() {
  file="$1"

  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
    return
  fi

  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
    return
  fi

  if command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$file" | awk '{print $NF}'
    return
  fi

  fail "sha256sum, shasum, or openssl is required to verify downloads"
}

# A release version such as 0.63.0 or 0.63.0-rc.1, on one line.
is_version() {
  printf '%s\n' "$1" | awk '
    NR == 1 { valid = /^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$/ }
    NR > 1 { valid = 0 }
    END { exit !valid }'
}

# Succeed when version $1 is newer than version $2, ordered as `orbit update`
# orders them: a pre-release comes before the release it leads to.
version_newer() {
  LC_ALL=C awk -v left="$1" -v right="$2" '
    BEGIN {
      left_pre = right_pre = ""
      if (cut = index(left, "-")) { left_pre = substr(left, cut + 1); left = substr(left, 1, cut - 1) }
      if (cut = index(right, "-")) { right_pre = substr(right, cut + 1); right = substr(right, 1, cut - 1) }
      split(left, l, "."); split(right, r, ".")
      for (i = 1; i <= 3; i++) if (l[i] + 0 != r[i] + 0) exit !(l[i] + 0 > r[i] + 0)
      if (left_pre == "" || right_pre == "") exit !(left_pre == "" && right_pre != "")
      left_count = split(left_pre, l, "."); right_count = split(right_pre, r, ".")
      for (i = 1; i <= left_count && i <= right_count; i++) {
        left_number = l[i] ~ /^[0-9]+$/; right_number = r[i] ~ /^[0-9]+$/
        if (left_number != right_number) exit !right_number
        if (left_number && l[i] + 0 != r[i] + 0) exit !(l[i] + 0 > r[i] + 0)
        if (!left_number && l[i] "" != r[i] "") exit !(l[i] "" > r[i] "")
      }
      exit !(left_count > right_count)
    }'
}

# The version an Orbit program reports. Only its first line is
# `orbit <version>`; later lines carry build identity. Every line is read so the
# program never meets a closed pipe.
program_version() {
  "$1" --version 2>/dev/null | awk 'NR == 1 { print $NF }'
}

# Tie the signed checksum list to the release that was asked for, before
# anything it lists is unpacked, run or installed. Sets PROGRAM_VERSION_REQUIRED
# when only the unpacked program can show its version.
verify_release_version() {
  PROGRAM_VERSION_REQUIRED=""
  repeated="$(awk 'NF > 1 { name = $2; sub(/^.*\//, "", name); sub(/^\*/, "", name); if (seen[name]++) { print name; exit } }' "$CHECKSUM_PATH")"
  [ -z "$repeated" ] || fail "${CHECKSUM_FILE} lists ${repeated} more than once"

  version_path="${TMP_DIR}/${VERSION_FILE}"
  listed_sha="$(awk -v asset="$VERSION_FILE" '$2 == asset { print $1 }' "$CHECKSUM_PATH")"

  if [ -n "$REQUESTED_VERSION" ]; then
    if [ -z "$listed_sha" ]; then
      if version_newer "$REQUESTED_VERSION" "$LAST_UNNAMED_VERSION"; then
        fail "${CHECKSUM_FILE} for Orbit ${REQUESTED_VERSION} does not list ${VERSION_FILE}, so its release cannot be confirmed"
      fi
      PROGRAM_VERSION_REQUIRED="$REQUESTED_VERSION"
      return
    fi
    printf '%s\n' "$REQUESTED_VERSION" > "$version_path"
    [ "$(compute_sha256 "$version_path")" = "$listed_sha" ] \
      || fail "${CHECKSUM_FILE} belongs to another release than the requested Orbit ${REQUESTED_VERSION}"
    return
  fi

  [ -n "$listed_sha" ] \
    || fail "${CHECKSUM_FILE} does not list ${VERSION_FILE}, so its release cannot be confirmed. Set ORBIT_VERSION to install ${LAST_UNNAMED_VERSION} or older"
  download "${BASE_URL}/${VERSION_FILE}" "$version_path"
  [ "$(compute_sha256 "$version_path")" = "$listed_sha" ] || fail "checksum verification failed for ${VERSION_FILE}"
  release_version="$(cat "$version_path")"
  is_version "$release_version" || fail "${VERSION_FILE} does not hold a release version"

  installed="${INSTALL_DIR}/${BINARY_NAME}"
  [ -x "$installed" ] || return 0
  installed_version="$(program_version "$installed")" || installed_version=""
  if ! is_version "$installed_version"; then
    warn "could not read the version of ${installed}; installing Orbit ${release_version} over it"
  elif version_newer "$installed_version" "$release_version"; then
    fail "refusing to replace Orbit ${installed_version} with the older release ${release_version}. Set ORBIT_VERSION=${release_version} to install it anyway"
  fi
}

validate_archive_members() {
  archive_path="$1"
  member_list="${TMP_DIR}/archive-members.txt"
  member=""
  member_count=0

  tar -tzf "$archive_path" > "$member_list" || fail "could not inspect release archive"
  while IFS= read -r archive_member; do
    member_count=$((member_count + 1))
    if [ "$member_count" -eq 1 ]; then
      member="$archive_member"
    fi
  done < "$member_list"
  [ "$member_count" = "1" ] || fail "release archive must contain only ${BINARY_NAME}"

  case "$member" in
    "$BINARY_NAME")
      ;;
    "" | /* | *"/.."* | "../"* | *"/../"* | *".."* )
      fail "unsafe release archive member: ${member:-<empty>}"
      ;;
    *)
      fail "unexpected release archive member: $member"
      ;;
  esac
}

normalize_tag() {
  version="$1"

  case "$version" in
    v*)
      printf '%s' "$version"
      ;;
    *)
      printf 'v%s' "$version"
      ;;
  esac
}

resolve_target() {
  os="$(uname -s 2>/dev/null || true)"
  arch="$(uname -m 2>/dev/null || true)"

  case "${os}/${arch}" in
    Darwin/arm64 | Darwin/aarch64)
      printf 'aarch64-apple-darwin'
      ;;
    Darwin/x86_64 | Darwin/amd64)
      printf 'x86_64-apple-darwin'
      ;;
    Linux/x86_64 | Linux/amd64)
      printf 'x86_64-unknown-linux-gnu'
      ;;
    Linux/arm64 | Linux/aarch64)
      printf 'aarch64-unknown-linux-gnu'
      ;;
    *)
      fail "unsupported platform: ${os:-unknown}/${arch:-unknown}"
      ;;
  esac
}

# The bundled Bubblewrap published for this Linux architecture, if any.
resolve_bwrap_asset() {
  case "$(uname -m 2>/dev/null || true)" in
    x86_64 | amd64) printf 'orbit-bwrap-x86_64-linux' ;;
    aarch64 | arm64) printf 'orbit-bwrap-aarch64-linux' ;;
  esac
}

need_cmd awk
need_cmd date
need_cmd install
need_cmd mktemp
need_cmd openssl
need_cmd tar

TARGET="$(resolve_target)"
ARCHIVE_NAME="orbit-${TARGET}.tar.gz"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/orbit-install.XXXXXX")"

cleanup() {
  rm -rf "$TMP_DIR"
}

# Signal traps exit rather than return: a handler that returned would let the
# installer run on after cleanup had already deleted $TMP_DIR.
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

REQUESTED_VERSION="${ORBIT_VERSION:-}"
REQUESTED_VERSION="${REQUESTED_VERSION#v}"
if [ -n "${ORBIT_VERSION:-}" ] && ! is_version "$REQUESTED_VERSION"; then
  fail "ORBIT_VERSION must be a release version such as 0.63.0, not '${ORBIT_VERSION}'"
fi

if [ -n "${ORBIT_INSTALL_BASE_URL:-}" ]; then
  BASE_URL="${ORBIT_INSTALL_BASE_URL%/}"
  VERSION_LABEL="${ORBIT_VERSION:-custom}"
elif [ -n "${ORBIT_VERSION:-}" ]; then
  RELEASE_TAG="$(normalize_tag "$ORBIT_VERSION")"
  BASE_URL="https://github.com/${REPO}/releases/download/${RELEASE_TAG}"
  VERSION_LABEL="$RELEASE_TAG"
else
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
  VERSION_LABEL="latest"
fi

ARCHIVE_PATH="${TMP_DIR}/${ARCHIVE_NAME}"
CHECKSUM_PATH="${TMP_DIR}/${CHECKSUM_FILE}"
SIGNATURE_PATH="${TMP_DIR}/${CHECKSUM_SIGNATURE_FILE}"

log "Downloading Orbit ${VERSION_LABEL} for ${TARGET}..."
download "${BASE_URL}/${CHECKSUM_FILE}" "$CHECKSUM_PATH"
download "${BASE_URL}/${CHECKSUM_SIGNATURE_FILE}" "$SIGNATURE_PATH"
verify_checksum_signature "$CHECKSUM_PATH" "$SIGNATURE_PATH"
verify_release_version
download "${BASE_URL}/${ARCHIVE_NAME}" "$ARCHIVE_PATH"

EXPECTED_SHA="$(awk -v asset="$ARCHIVE_NAME" '$2 == asset { print $1 }' "$CHECKSUM_PATH")"
[ -n "$EXPECTED_SHA" ] || fail "checksum entry for ${ARCHIVE_NAME} was not found in ${CHECKSUM_FILE}"

ACTUAL_SHA="$(compute_sha256 "$ARCHIVE_PATH")"

if [ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]; then
  fail "checksum verification failed for ${ARCHIVE_NAME} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"
fi

mkdir -p "$INSTALL_DIR"
validate_archive_members "$ARCHIVE_PATH"
tar -xzf "$ARCHIVE_PATH" -C "$TMP_DIR" "$BINARY_NAME"
[ ! -L "${TMP_DIR}/${BINARY_NAME}" ] || fail "release archive member is a symlink: ${BINARY_NAME}"
[ -f "${TMP_DIR}/${BINARY_NAME}" ] || fail "release archive did not contain ${BINARY_NAME}"
if [ -n "$PROGRAM_VERSION_REQUIRED" ]; then
  unpacked_version="$(program_version "${TMP_DIR}/${BINARY_NAME}")" || unpacked_version=""
  [ "$unpacked_version" = "$PROGRAM_VERSION_REQUIRED" ] \
    || fail "the downloaded program reports version ${unpacked_version:-(none)}, not the requested Orbit ${PROGRAM_VERSION_REQUIRED}; nothing was replaced"
fi

install -m 755 "${TMP_DIR}/${BINARY_NAME}" "${INSTALL_DIR}/${BINARY_NAME}"

log "Installed Orbit to ${INSTALL_DIR}/${BINARY_NAME}"
"${INSTALL_DIR}/${BINARY_NAME}" --version

# The signed binary owns distro detection and the exact Bubblewrap probe, so
# shell installation and later `orbit init` follow one preparation path. A
# piped/nonterminal install must never wait for a sudo password.
case "$TARGET" in
  *-unknown-linux-gnu)
    log "Preparing Linux sandbox prerequisites..."
    if [ -t 2 ]; then
      prepare_flags=""
    else
      prepare_flags="--non-interactive"
    fi
    # When the host's Bubblewrap is missing or lacks --bind-fd, preparation
    # installs the signed bundled one from the release Orbit was installed
    # from. A custom base URL is mirrored for it here; the binary re-verifies
    # the manifest signature and digest itself before installing anything.
    if [ -n "${ORBIT_INSTALL_BASE_URL:-}" ] && [ -z "${ORBIT_UPDATE_RELEASE_DIR:-}" ]; then
      BWRAP_ASSET="$(resolve_bwrap_asset)"
      INSTALLED_VERSION="$(program_version "${INSTALL_DIR}/${BINARY_NAME}")"
      MIRROR_DIR="${TMP_DIR}/release-mirror/v${INSTALLED_VERSION#v}"
      mkdir -p "$MIRROR_DIR"
      cp "$CHECKSUM_PATH" "$SIGNATURE_PATH" "$MIRROR_DIR/"
      if [ -n "$BWRAP_ASSET" ] && awk -v asset="$BWRAP_ASSET" '$2 == asset { found = 1 } END { exit !found }' "$CHECKSUM_PATH"; then
        download "${BASE_URL}/${BWRAP_ASSET}" "${MIRROR_DIR}/${BWRAP_ASSET}"
      fi
      ORBIT_UPDATE_RELEASE_DIR="${TMP_DIR}/release-mirror"
      export ORBIT_UPDATE_RELEASE_DIR
    fi
    # A failed preparation still fails the install, but the binary is already
    # in place, so say how to finish instead of leaving only the raw error.
    # shellcheck disable=SC2086
    "${INSTALL_DIR}/${BINARY_NAME}" init --host-prerequisites-only $prepare_flags \
      || fail "Orbit is installed at ${INSTALL_DIR}/${BINARY_NAME}, but Linux sandbox preparation failed (see above). Fix the reported cause and run 'orbit init', or rerun with ORBIT_SKIP_HOST_PREREQUISITES=1 when an image build or administrator owns the sandbox packages"
    ;;
esac

# The installed sweep clock unit names an orbit binary by absolute path, so an
# install at a different location than the one the unit was written for leaves
# launchd/systemd invoking a binary that may no longer exist — and it fails
# every wake-up silently. Repointing it is best-effort: a host with no unit has
# nothing to converge, and an install must not fail over the repair.
if clock_report="$("${INSTALL_DIR}/${BINARY_NAME}" clock repair 2>&1)"; then
  log "$clock_report"
else
  warn "could not converge the sweep clock unit: ${clock_report}"
fi

case ":$PATH:" in
  *:"$INSTALL_DIR":*)
    ;;
  *)
    log
    log "Add Orbit to your PATH by adding this line to your shell profile:"
    log "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac
