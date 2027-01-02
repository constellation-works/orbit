#!/usr/bin/env bash
# Crate-boundary error-translation guardrail [ORB-10013].
#
# Enforces docs/design-patterns/error_translation.md: a typed error that
# crosses a crate boundary into `OrbitError` is translated by a single
# `*_error_to_orbit` function that lives in the crate that DEFINES the error,
# never by ad-hoc variant mapping at call sites and never by a translator
# defined in a caller crate. Runs in `make ci-fast` (local) and
# `scripts/ci/ci-guardrails.sh` (CI).
#
# Exception — target-crate placement: `orbit-types` cannot name `OrbitError`
# (`orbit-common` depends on it), so each of its boundary errors translates
# through one `impl From<Type> for OrbitError` in `orbit-common`, the crate
# that owns the target type. The `from_registry` below lists them; Checks 1
# and 3 apply to them with `orbit-common` as the translating crate.
#
# Mechanical approximation (three checks, tuned against false positives):
#
#   1. Registry completeness — every registered boundary error type has a
#      `pub fn <name>_error_to_orbit` translator defined in its owning crate.
#   2. Translator locality — every `fn *_error_to_orbit` definition in the
#      workspace is either a registered translator in its owning crate or an
#      entry in the explicit allowlist below. This blocks the historical
#      failure mode of a caller crate (e.g. orbit-mcp) growing a private
#      translator for another crate's error.
#   3. No ad-hoc boundary mapping — outside the owning crate, a registered
#      error type's name must not appear on the same source line as an
#      `OrbitError::` constructor (the `FooError::X(..) => OrbitError::Y(..)`
#      match-arm shape). Nor may a caller define a helper that takes a
#      registered error and returns `OrbitError`, however many lines it spans.
#      Multi-line closures that never name the type can still evade this; these
#      rules are the widest net that stays false-positive-free on this tree.
#
# What this deliberately does NOT flag: one-line stringify conversions
# (`.map_err(|e| OrbitError::Execution(e.to_string()))`) of errors without a
# registered translator — the pattern doc explicitly allows those when no
# kind→variant mapping exists ("When NOT to", bullet 3).
set -euo pipefail

repo_root="${1:-${ORBIT_REPO_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}}"
crates_dir="$repo_root/crates"

if ! command -v rg >/dev/null 2>&1; then
  echo "check-error-translation: ripgrep (rg) is required; install it before running" >&2
  exit 1
fi

fail=0

if [[ ! -d "$crates_dir" ]]; then
  echo "error-translation: crates directory '$crates_dir' is missing; cannot scan" >&2
  exit 1
fi

scan_err="$(mktemp)"
scan_paths="$(mktemp)"
scan_output=""
trap 'rm -f "$scan_err" "$scan_paths"' EXIT

# Run one ripgrep scan over every Rust source. Filenames travel in an
# argument array, never through whitespace-splitting consumers, so roots
# and filenames containing spaces or quotes are scanned intact. A scan
# error (exit status above 1) fails closed instead of yielding success.
# Arguments after the pattern are extra ripgrep options.
run_rg_scan() {
  local pattern="$1"
  shift
  scan_output=""
  local scan_files=()
  local file
  if ! rust_sources "" >"$scan_paths"; then
    echo "error-translation: failed to discover Rust sources for pattern '$pattern'" >&2
    fail=1
    return 1
  fi
  while IFS= read -r -d '' file; do
    scan_files+=("$file")
  done < "$scan_paths"
  if [[ "${#scan_files[@]}" -eq 0 ]]; then
    return 0
  fi
  local status=0
  scan_output="$(rg -n -H "$@" -- "$pattern" "${scan_files[@]}" 2>"$scan_err")" || status=$?
  if [[ "$status" -gt 1 ]]; then
    echo "error-translation: scan failed for pattern '$pattern':" >&2
    cat "$scan_err" >&2
    fail=1
    scan_output=""
    return 1
  fi
  return 0
}

# --- Registry: boundary error type -> owning crate -> translator name. ---
# Add a line when a typed error starts crossing into OrbitError; the owning
# crate is where the type (and therefore the translator) must be defined.
registry=(
  "AutomationError:orbit-automation:automation_error_to_orbit"
  "SelectorParseError:orbit-common:selector_error_to_orbit"
  "CatalogError:orbit-engine:catalog_error_to_orbit"
  "DispatchError:orbit-engine:dispatch_error_to_orbit"
)

# --- Target-crate registry: boundary error type -> owning crate. Each is
# translated by `impl From<Type> for OrbitError` in `$from_translation_crate`;
# callers convert with `?` or `OrbitError::from`.
from_translation_crate="orbit-common"
from_registry=(
  "ArchiveDigestError:orbit-types"
  "ConventionTemplateError:orbit-types"
  "FinalRecoveryError:orbit-types"
  "IdentityError:orbit-types"
  "JobRunStateError:orbit-types"
  "McpToolDefinitionError:orbit-types"
  "PluginGrantError:orbit-types"
  "PluginPinError:orbit-types"
  "PolicyError:orbit-types"
  "PrLedgerError:orbit-types"
  "ProviderModelError:orbit-types"
  "RecordError:orbit-types"
  "ResidentCommentError:orbit-types"
  "ResourceError:orbit-types"
  "RetiredBackendError:orbit-types"
  "ReviewAdmissionError:orbit-types"
  "ReviewHistoryError:orbit-types"
  "ReviewReportError:orbit-types"
  "TaskError:orbit-types"
  "WorkerBindingError:orbit-types"
  "WorkflowError:orbit-types"
  "WorkspaceError:orbit-types"
)

# --- Allowlist: fn names matching *_error_to_orbit that are NOT crate-boundary
# translators. Each entry needs a justifying comment.
#
allowlist=()

is_allowlisted() {
  local name="$1"
  # `${arr[@]+...}` keeps an empty array from tripping `set -u` on Bash 3.2.
  for entry in ${allowlist[@]+"${allowlist[@]}"}; do
    if [[ "$entry" == "$name" ]]; then
      return 0
    fi
  done
  return 1
}

registered_translator_crate() {
  local name="$1"
  for entry in "${registry[@]}"; do
    IFS=':' read -r _type crate translator <<<"$entry"
    if [[ "$translator" == "$name" ]]; then
      echo "$crate"
      return 0
    fi
  done
  return 1
}

# Rust sources to scan: crate src/ trees, excluding test code (sibling
# `tests/` modules, crate-root `tests/`, examples, benches).
rust_sources() {
  local crate_filter="$1" # crate name, or "" for all crates
  (cd "$crates_dir" && find . -name '*.rs' -path '*/src/*' \
    ! -path '*/tests/*' ! -path '*/examples/*' ! -path '*/benches/*' -print0) |
    while IFS= read -r -d '' file; do
      local rel="${file#./}"
      file="$crates_dir/$rel"
      local crate="${rel%%/*}"
      if [[ -z "$crate_filter" || "$crate" == "$crate_filter" ]]; then
        printf '%s\0' "$file"
      fi
    done
}

crate_of() {
  local rel="${1#"$crates_dir"/}"
  echo "${rel%%/*}"
}

# --- Check 1: every registered error type has its translator in its crate. ---
for entry in "${registry[@]}"; do
  IFS=':' read -r err_type crate translator <<<"$entry"
  if [[ ! -d "$crates_dir/$crate/src" ]]; then
    echo "error-translation: registry names missing crate '$crate' (entry: $entry)"
    fail=1
    continue
  fi
  if ! rg -q "pub fn ${translator}\\(" "$crates_dir/$crate/src"; then
    echo "error-translation: crate '$crate' defines boundary error '$err_type' but exports no 'pub fn ${translator}(...)'"
    echo "  define the translator next to the error per docs/design-patterns/error_translation.md"
    fail=1
  fi
done

# --- Check 1b: every target-crate entry is defined in its owning crate and
# has its `From` translator in the translating crate. ---
for entry in "${from_registry[@]}"; do
  IFS=':' read -r err_type crate <<<"$entry"
  if [[ ! -d "$crates_dir/$crate/src" ]]; then
    echo "error-translation: from_registry names missing crate '$crate' (entry: $entry)"
    fail=1
    continue
  fi
  if ! rg -q "pub (enum|struct) ${err_type}\\b" "$crates_dir/$crate/src"; then
    echo "error-translation: from_registry entry '$err_type' is not defined in crate '$crate'"
    fail=1
  fi
  if ! rg -q "impl From<${err_type}> for OrbitError" "$crates_dir/$from_translation_crate/src"; then
    echo "error-translation: crate '$from_translation_crate' has no 'impl From<${err_type}> for OrbitError'"
    echo "  '$crate' cannot name OrbitError; translate it beside OrbitError per docs/design-patterns/error_translation.md"
    fail=1
  fi
done

# --- Check 2: no translator definitions outside the registry/allowlist. ---
run_rg_scan "fn [a-z0-9_]+_error_to_orbit\\(" || true
while IFS=: read -r file line text; do
  [[ -n "$file" ]] || continue
  name="$(sed -E 's/.*fn ([a-z0-9_]+_error_to_orbit)\(.*/\1/' <<<"$text")"
  crate="$(crate_of "$file")"
  if is_allowlisted "$name"; then
    continue
  fi
  if expected_crate="$(registered_translator_crate "$name")"; then
    if [[ "$crate" != "$expected_crate" ]]; then
      echo "error-translation: ${file#"$repo_root"/}:$line defines '$name' but the registry places it in '$expected_crate'"
      echo "  translators live in the crate that defines the error, not in callers"
      fail=1
    fi
  else
    echo "error-translation: ${file#"$repo_root"/}:$line defines unregistered translator '$name'"
    echo "  add it to the registry in scripts/architecture/check-error-translation.sh (owning crate = crate defining the error type),"
    echo "  or to the allowlist with a justifying comment if it is not a crate-boundary translator"
    fail=1
  fi
done <<< "$scan_output"

# --- Check 3: no same-line ad-hoc ErrorType -> OrbitError mapping outside the
# owning crate. ---
for entry in "${registry[@]}"; do
  IFS=':' read -r err_type crate translator <<<"$entry"
  run_rg_scan "\\b${err_type}\\b.*OrbitError::|OrbitError::.*\\b${err_type}\\b" || true
  while IFS=: read -r file line text; do
    [[ -n "$file" ]] || continue
    if [[ "$(crate_of "$file")" == "$crate" ]]; then
      continue # the owning crate's translator is the one legitimate site
    fi
    echo "error-translation: ${file#"$repo_root"/}:$line maps '$err_type' to OrbitError ad hoc:"
    echo "    ${text#"${text%%[![:space:]]*}"}"
    echo "  use .map_err(${translator}) from '$crate' instead"
    fail=1
  done <<< "$scan_output"
done

for entry in "${from_registry[@]}"; do
  IFS=':' read -r err_type _crate <<<"$entry"
  run_rg_scan "\\b${err_type}\\b.*OrbitError::|OrbitError::.*\\b${err_type}\\b" || true
  while IFS=: read -r file line text; do
    [[ -n "$file" ]] || continue
    if [[ "$(crate_of "$file")" == "$from_translation_crate" ]]; then
      continue # the From impl beside OrbitError is the one legitimate site
    fi
    # An enum variant may share the type's name (`OrbitError::WorkspaceError`);
    # only a mention outside such a variant path names the error type.
    named="$(sed -E "s/[A-Z][A-Za-z0-9_]*::${err_type}([^A-Za-z0-9_]|\$)/OrbitError::\\1/g" <<<"$text")"
    if ! grep -Eq "(^|[^A-Za-z0-9_])${err_type}([^A-Za-z0-9_]|\$)" <<<"$named"; then
      continue
    fi
    echo "error-translation: ${file#"$repo_root"/}:$line maps '$err_type' to OrbitError ad hoc:"
    echo "    ${text#"${text%%[![:space:]]*}"}"
    echo "  convert with '?' or OrbitError::from (impl in '$from_translation_crate') instead"
    fail=1
  done <<< "$scan_output"
done

# --- Check 3b: no `fn helper(<registered error>) -> OrbitError` outside the
# translating crate, on one line or several. One scan covers every registered
# type; the replacement prints each match as `<type>:<fn name>`. ---
type_pattern=""
for entry in "${registry[@]}" "${from_registry[@]}"; do
  type_pattern="${type_pattern:+$type_pattern|}${entry%%:*}"
done

translating_crate() {
  local name="$1" entry err_type crate _translator
  for entry in "${registry[@]}"; do
    IFS=':' read -r err_type crate _translator <<<"$entry"
    if [[ "$err_type" == "$name" ]]; then
      echo "$crate"
      return 0
    fi
  done
  echo "$from_translation_crate"
}

run_rg_scan "fn\\s+(\\w+)\\s*(?:<[^(]*>)?\\s*\\([^)]*\\b(${type_pattern})\\b[^)]*\\)\\s*->\\s*(?:\\w+::)*OrbitError\\b" \
  --multiline --only-matching --replace '$2:$1' || true
while IFS=: read -r file line err_type name; do
  [[ -n "$file" ]] || continue
  owner="$(translating_crate "$err_type")"
  if [[ "$(crate_of "$file")" == "$owner" ]]; then
    continue
  fi
  echo "error-translation: ${file#"$repo_root"/}:$line defines helper '$name' translating '$err_type' to OrbitError"
  echo "  delete it and use the translator in '$owner' (registry in scripts/architecture/check-error-translation.sh)"
  fail=1
done <<< "$scan_output"

if [[ "$fail" -ne 0 ]]; then
  exit 1
fi

echo "error translation guard passed"
