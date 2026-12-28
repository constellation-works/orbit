#!/usr/bin/env bash
set -euo pipefail

# Verify (or, with --update, regenerate) checked-in CLI/MCP, CI log, sandbox
# profile, and SQLite ledger schema goldens without running the full workspace
# test suite.
#
# Covers:
#   - sanitized CI signature and GitHub log fixture goldens
#   - builtin MCP definition and annotation conformance
#   - CLI long-help text under crates/orbit-cli/tests/help_goldens/
#   - CLI environment reference in docs/config/01-environment.md
#   - crates/orbit-cli/tests/output_goldens/ (including tool_list.json)
#   - crates/orbit-cli/tests/snapshots/mcp_tools_list.json
#   - the per-role MCP surface budgets (orbit-mcp boundary role_surface_budget)
#   - the CLI help row and MCP description length bounds (help_row,
#     property_description and mcp_roundtrip role_tools legs)
#   - crates/orbit-exec/tests/sandbox_profile_goldens/ (compiled SBPL on every
#     platform, Bubblewrap/Landlock on Linux)
#   - crates/orbit-core/tests/sandbox_profile_goldens/ (resolved Linux sandbox)
#   - store-ledger and task-registry-ledger sqlite_schema prefixes under
#     orbit-store host/schema/tests/ and task_index/schema/tests/
#
# Regeneration env vars (also printed by the failing tests):
#   ORBIT_UPDATE_STORE_SCHEMA_GOLDENS=1
#   ORBIT_UPDATE_LOG_GOLDENS=1
#   ORBIT_UPDATE_HELP_GOLDENS=1
#   ORBIT_UPDATE_OUTPUT_GOLDENS=1
#   ORBIT_MCP_UPDATE_SNAPSHOT=1
#   ORBIT_UPDATE_SANDBOX_GOLDENS=1

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"

update=false
case "${1:-}" in
  "") ;;
  --update) update=true ;;
  *)
    echo "usage: check-goldens.sh [--update]" >&2
    exit 2
    ;;
esac

if [[ "$update" == true ]]; then
  export ORBIT_UPDATE_STORE_SCHEMA_GOLDENS=1
  export ORBIT_UPDATE_LOG_GOLDENS=1
  export ORBIT_UPDATE_HELP_GOLDENS=1
  export ORBIT_UPDATE_OUTPUT_GOLDENS=1
  export ORBIT_MCP_UPDATE_SNAPSHOT=1
  export ORBIT_UPDATE_SANDBOX_GOLDENS=1
fi

# Gates always cover the full corpus, even after an individual fixture replay.
unset ORBIT_LOG_GOLDEN_CASE

cargo="${CARGO:-cargo}"

# A filtered cargo test exits 0 when its filter matches zero tests, so a
# renamed or deleted golden target would pass vacuously. Capture each run,
# relay it, and fail when the harness reports zero executed tests. Every
# invocation below carries at most one filter: libtest runs the union of its
# filters and prints one aggregate summary per binary, so a multi-filter run
# cannot tell a dead filter from a live one (ORB-24436).
run_golden_test() {
  local output status count
  set +e
  output="$("$@" 2>&1)"
  status=$?
  set -e
  printf '%s\n' "$output"
  if [[ "$status" -ne 0 ]]; then
    return "$status"
  fi
  # Sum every "N passed" harness summary: one cargo invocation can run the
  # test binaries of several selected packages, each printing its own. With
  # a single filter per invocation the sum is that filter's matched count;
  # a filter matching nothing reports a summary with 0 passed. No summary
  # means no harness evidence to judge.
  count="$(printf '%s\n' "$output" | awk '/test result:/ { for (i=1; i<=NF; i++) if ($i == "passed;" && i>1) total += $(i-1); summaries++ } END { print (summaries ? total+0 : -1) }')"
  if [[ "$count" -eq -1 ]]; then
    echo "check-goldens: cargo test produced no test-result summary (no harness execution evidence): $*" >&2
    return 1
  fi
  if [[ "$count" -eq 0 ]]; then
    echo "check-goldens: cargo test matched zero tests: $*" >&2
    return 1
  fi
}

# Only the golden fixture: the binary's behavioural tests belong to the
# affected-test gate, and beside it they multiply the store writes that slow
# the fixture on a loaded host (ORB-15293).
# Every invocation selects `-p orbit-cli` as the feature anchor so they all
# resolve one workspace feature set (resolver v2 unifies over the selected
# packages). The explicit `--test` / `--lib` selector keeps each run to its
# golden target: Cargo only errors when no selected package has it, so the
# two sandbox golden targets are separate invocations. One combined `-p`
# list would still pass after either target was deleted.
run_golden_test "$cargo" test -p orbit-core -p orbit-cli --test ci_failure_goldens \
  ci_failure_fixture_goldens -- --exact
# One filter per invocation: libtest runs the union of its filters, so a
# second filter would mask a dead first one in the aggregate summary.
run_golden_test "$cargo" test -p orbit-tools -p orbit-cli --test tools -- \
  public_tool_surface::github_log_goldens::
run_golden_test "$cargo" test -p orbit-tools -p orbit-cli --test tools -- \
  mcp_definitions::
run_golden_test "$cargo" test -p orbit-cli --test output -- help_goldens::
run_golden_test "$cargo" test -p orbit-cli --test output -- output_goldens::
run_golden_test "$cargo" test -p orbit-cli --test mcp \
  mcp_roundtrip::mcp_serve_tools_list_matches_production_snapshot -- --exact
# The per-role surface ceilings in crates/orbit-mcp/tests/boundary/mcp_role_budgets.json.
# A tool text change can overrun a ceiling, which this catches before handoff.
run_golden_test "$cargo" test -p orbit-mcp -p orbit-cli --test boundary \
  role_surface::role_surface_budget -- --exact
# Length bounds have no regeneration mode: --update still runs these as checks.
# A CLI help row or MCP text change that breaks a bound fails here, before
# handoff, instead of in PR CI (F2026-12-361).
run_golden_test "$cargo" test -p orbit-cli --bin orbit \
  entry::tests::help_row::every_short_help_row_fits_one_short_line -- --exact
run_golden_test "$cargo" test -p orbit-cli --bin orbit \
  entry::tests::help_row::every_option_shares_one_line_with_its_text -- --exact
run_golden_test "$cargo" test -p orbit-mcp -p orbit-cli --test boundary \
  property_description::advertised_property_descriptions_stay_within_length_bound -- --exact
run_golden_test "$cargo" test -p orbit-cli --test mcp \
  mcp_roundtrip::role_tools_list_descriptions_and_byte_budgets -- --exact
run_golden_test "$cargo" test -p orbit-exec -p orbit-cli --test sandbox_profile_goldens
# The orbit-core target is `#![cfg(target_os = "linux")]`, so it has no tests
# on macOS and run_golden_test would fail it as a zero-match target, stopping
# the store schema goldens below. Skip it only on a recognised non-Linux host
# (Darwin, the other supported goldens host); Linux and any unrecognised or
# unreadable host OS run it, so a zero-test result there still fails.
host_os="$(uname -s 2>/dev/null || true)"
if [[ "$host_os" == Darwin ]]; then
  echo "check-goldens: skipping orbit-core sandbox_profile_goldens on $host_os: Linux-only target has no tests on this host"
else
  run_golden_test "$cargo" test -p orbit-core -p orbit-cli --test sandbox_profile_goldens
fi

run_golden_test "$cargo" test -p orbit-store -p orbit-cli --lib \
  driver::sqlite::host::schema::tests::ledger::registry::store_schema_prefix_goldens -- --exact
run_golden_test "$cargo" test -p orbit-store -p orbit-cli --lib \
  driver::sqlite::host::schema::tests::ledger::registry::task_registry_schema_prefix_goldens -- --exact
