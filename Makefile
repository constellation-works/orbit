.PHONY: help build release run check test fmt fmt-check clippy clean install uninstall dev watch audit tree ci check-ci-macos ci-guards ci-fast ci-test-affected ci-lint ci-lint-affected goldens stability release-check docs-index cleanup-branches build-budget-test build-budget-bench compiler-cache-status compiler-cache-setup compiler-cache-bench cross-revision-check-test web-memory-soak

# ------------------------------------------------------------
# Config
# ------------------------------------------------------------
CARGO ?= cargo
MSRV ?= 1.89
BUILD_BUDGET ?= ./scripts/build-budget.py
BINARY := orbit
BIN_CRATE := orbit-cli
# Crate sources live under crates/ (see root Cargo.toml workspace members).
WORKSPACE := --workspace
INSTALL_PROFILE ?= release
# Same location as install.sh (ORBIT_INSTALL_DIR) so a source build and a
# release install never shadow each other on PATH.
INSTALL_BIN_DIR ?= $(HOME)/.orbit/bin
# `make cleanup-branches CONFIRM=1` passes `--confirm` to remove selected
# worktrees and branches; default is a dry run.
CONFIRM ?=

# Detect profile
PROFILE ?= debug
ifeq ($(PROFILE),release)
	CARGO_PROFILE := --release
else
	CARGO_PROFILE :=
endif

ifeq ($(INSTALL_PROFILE),release)
	INSTALL_CARGO_PROFILE := --release
else
	INSTALL_CARGO_PROFILE :=
endif

GOLDENS_FLAGS :=
ifeq ($(UPDATE),1)
	GOLDENS_FLAGS := --update
endif

# ------------------------------------------------------------
# Help
# ------------------------------------------------------------
help:
	@echo "Orbit Workspace Make Targets"
	@echo ""
	@echo "  make build        Build workspace (PROFILE=release optional)"
	@echo "  make release      Build optimized release binary"
	@echo "  make run ARGS=... Run CLI binary"
	@echo "  make dev ARGS=... Run debug binary directly"
	@echo "  make check        Type-check entire workspace"
	@echo "  make test         Run all tests"
	@echo "  make fmt          Format code"
	@echo "  make fmt-check    Check formatting"
	@echo "  make clippy       Lint with clippy (deny warnings)"
	@echo "  make audit        Supply-chain audit (cargo-deny: advisories + licenses)"
	@echo "  make tree         Print dependency tree"
	@echo "  make ci           Full CI pass (clippy + tests + doc + guardrails; also runs on PRs)"
	@echo "  make ci-guards    Static repository guards; no build or network"
	@echo "  make ci-fast      Format, repository guardrails, and the MSRV check; runs no Rust tests"
	@echo "  make ci-test-affected  Full tests for changed crates and workspace dependents; also checks ci-macos.yml when tests or the workflow change (CI_TEST_BASE=<commit> pins the base)"
	@echo "  make check-ci-macos  Verify native macOS CI filters still select compiled tests"
	@echo "  make ci-lint      Pre-handoff clippy gate for agents (compiles all workspace targets)"
	@echo "  make ci-lint-affected  Clippy (production + all-targets) and rustdoc for changed crates (CI_TEST_BASE=<commit> pins the base)"
	@echo "  make goldens      Pre-handoff golden gate (CLI/MCP, CI logs, and sandbox profiles; UPDATE=1 regenerates)"
	@echo "  make docs-index   Regenerate docs/INDEX.md and docs/design/FEATURES.md"
	@echo "  make stability    Verify per-crate stability tier markers"
	@echo "  make release-check  Verify Cargo/npm/release version lockstep (see docs/runbooks/RB-15-release.md)"
	@echo "  make install      Install CLI locally (INSTALL_PROFILE=debug optional)"
	@echo "  make uninstall    Remove installed binary"
	@echo "  make clean        Clean build artifacts"
	@echo "  make cleanup-branches  List every worktree and local branch except the primary and invoking checkouts, main, agent-main and their checked-out branches; CONFIRM=1 saves uncommitted and ignored files, build output excepted, and force-removes them; do not run on a host where an Orbit drain is in progress (DESTRUCTIVE)"
	@echo "  make build-budget-test   Test cross-worktree build admission and bench workdir ownership without compiling"
	@echo "  make build-budget-bench  Compare current and budgeted concurrent Cargo checks"
	@echo "  make compiler-cache-status  Show whether the opt-in rustc cache would enable"
	@echo "  make compiler-cache-setup   Create ~/.orbit/cache/compiler (SETUP_FLAGS=--install to fetch sccache)"
	@echo "  make compiler-cache-bench   Two-worktree cold/warm/concurrent compiler-cache timings"
	@echo "  make cross-revision-check-test  Test the provenance-safe before/after validation helper"
	@echo "  make web-memory-soak  Linux dashboard RSS soak on a large fixture (SOAK_FLAGS=... optional)"
	@echo "  make watch        Continuous check + test"

# ------------------------------------------------------------
# Build
# ------------------------------------------------------------
build:
	$(BUILD_BUDGET) -- $(CARGO) build $(WORKSPACE) $(CARGO_PROFILE)

release:
	$(BUILD_BUDGET) -- $(CARGO) build -p $(BIN_CRATE) --bin $(BINARY) --release

# ------------------------------------------------------------
# Run
# ------------------------------------------------------------
# Resolve the built executable from Cargo JSON artifact messages. `cargo run`
# is compilation-capable and must not run after the slot is released.
define CARGO_EXECUTABLE_FROM_JSON
import json, sys
caller = sys.argv[1] if len(sys.argv) > 1 else "run"
path = None
for raw in sys.stdin:
    raw = raw.strip()
    if not raw.startswith("{"):
        continue
    try:
        message = json.loads(raw)
    except json.JSONDecodeError:
        continue
    executable = message.get("executable")
    if message.get("reason") == "compiler-artifact" and executable:
        path = executable
if not path:
    sys.stderr.write(f"make {caller}: cargo did not report an executable\n")
    raise SystemExit(1)
print(path)
endef
export CARGO_EXECUTABLE_FROM_JSON

# Admit compilation only, then launch the resolved binary without a build slot.
run:
	@set -eu; \
	json="$$(mktemp)"; \
	trap 'rm -f "$$json"' EXIT; \
	$(BUILD_BUDGET) -- $(CARGO) build -p $(BIN_CRATE) --bin $(BINARY) --message-format=json-render-diagnostics >"$$json"; \
	bin="$$(python3 -c "$$CARGO_EXECUTABLE_FROM_JSON" run <"$$json")"; \
	rm -f "$$json"; \
	"$$bin" $(ARGS)

# Direct execution (after build)
dev:
	@set -eu; \
	json="$$(mktemp)"; \
	trap 'rm -f "$$json"' EXIT; \
	$(BUILD_BUDGET) -- $(CARGO) build -p $(BIN_CRATE) --bin $(BINARY) $(CARGO_PROFILE) --message-format=json-render-diagnostics >"$$json"; \
	bin="$$(python3 -c "$$CARGO_EXECUTABLE_FROM_JSON" dev <"$$json")"; \
	rm -f "$$json"; \
	"$$bin" $(ARGS)

# ------------------------------------------------------------
# Quality
# ------------------------------------------------------------
check:
	$(BUILD_BUDGET) -- $(CARGO) check $(WORKSPACE)

test:
	$(BUILD_BUDGET) -- $(CARGO) test $(WORKSPACE)

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

clippy: ci-lint

# Supply-chain audit: advisories + license allow-list via cargo-deny (deny.toml).
# Canonical command; CI runs the same check via scripts/ci/ci-guardrails.sh. [ORB-11983]
audit:
	./scripts/release/cargo-deny.sh check

# Dependency tree inspection
tree:
	$(CARGO) tree -e features

# Full CI pass
ci:
	$(BUILD_BUDGET) -- ./scripts/ci/ci-guardrails.sh

# Verify that every native macOS CI filter still selects a real test.
check-ci-macos:
	$(BUILD_BUDGET) -- ./scripts/ci/check-ci-macos.sh --workspace-build

# File and metadata-only repository guards: no Cargo build or network.
ci-guards:
	./scripts/ci/ci-guardrails.sh --static

# Format and shared guardrails plus the MSRV compile check: no Rust tests.
# The MSRV check's wall time is its own line, separate from each guardrail.
# Full make ci runs on PRs.
ci-fast:
	./scripts/ci/require-python.sh
	./scripts/ci/ci-guardrails.sh --fast
	@bash -c 'TIMEFORMAT="ci-fast: MSRV check %3R s"; time "$$@"' bash $(BUILD_BUDGET) -- $(CARGO) +$(MSRV) check --workspace --locked

# Full test targets of changed crates and all reverse workspace dependents.
# The selector includes committed and working-tree changes against the base.
ci-test-affected:
	CARGO="$(CARGO)" BUILD_BUDGET="$(BUILD_BUDGET)" ORBIT_VALIDATION_GATE="make ci-test-affected" python3 ./scripts/ci/ci-test-affected.py

# Compile-time pre-handoff gate for agents. Every pass runs under the one
# folded-build lint environment, with warnings checked against the source-order
# baseline, so all three reuse the same checked units
# instead of invalidating each other through CLIPPY_ARGS. Production code
# still denies clippy::disallowed_methods (unbounded channels) through the
# crate-root `deny` attributes, which override the command-line `-A`;
# test and test-feature code stays exempt, and item-level `allow`s still
# apply. Both clippy passes stay: the lib/bins pass covers the
# `not(feature = "test-support")` sites the all-targets build cfg's out.
# This gate does not build test binaries, so it cannot fold the
# all-targets lint into a test build. The CI job does that fold inside
# scripts/ci/check-ci-macos.sh --workspace-build and no longer runs a second
# clippy-all-targets phase (scripts/ci/ci-guardrails.sh). Rustdoc then denies
# warnings (private intra-doc links turned agent-main red twice on
# 2026-10-07 because no agent gate built docs), under the same lint
# environment so it reuses Clippy's check instead of re-checking with
# plain rustc.
ci-lint:
	./scripts/ci/require-python.sh
	./scripts/architecture/check-dependency-direction.sh
	./scripts/architecture/check-architecture-ratchet.py
	$(BUILD_BUDGET) -- ./scripts/ci/with-test-build-lint.sh --check $(CARGO) check $(WORKSPACE) --lib --bins --message-format=json
	$(BUILD_BUDGET) -- ./scripts/ci/with-test-build-lint.sh --check $(CARGO) check $(WORKSPACE) --all-targets --message-format=json
	RUSTDOCFLAGS="-D warnings" $(BUILD_BUDGET) -- ./scripts/ci/with-test-build-lint.sh --check $(CARGO) doc --no-deps $(WORKSPACE) --message-format=json

# Diff-scoped pre-handoff lint gate: runs the production, all-targets and
# warnings-denied rustdoc wrapper checks sequentially under build-budget
# admission for each workspace crate changed against CI_TEST_BASE (or the merge
# base with origin/agent-main). Exits 0 without compiling when no crate changed.
ci-lint-affected:
	./scripts/ci/require-python.sh
	CARGO="$(CARGO)" BUILD_BUDGET="$(BUILD_BUDGET)" python3 ./scripts/ci/ci-lint-affected.py

# Focused pre-review golden gate: CLI long-help text, output_goldens, the
# MCP tools/list snapshot, per-role surface budgets and CLI/MCP length bounds,
# CI/GitHub log fixtures, sandbox profiles, and store and task-registry ledger
# schema prefixes. Compiles orbit-cli tests plus the tools, exec, core, mcp and
# store golden binaries. UPDATE=1 regenerates goldens; the length-bound legs
# have no regeneration mode and still run as checks.
goldens:
	$(BUILD_BUDGET) -- ./scripts/test-guards/check-goldens.sh $(GOLDENS_FLAGS)

# Verify every workspace crate declares its stability tier
stability:
	./scripts/architecture/check-stability.sh

# Verify Cargo/npm/plugin/release version invariant before cutting a release
release-check:
	./scripts/release/release-check.sh

# Regenerate human-authored documentation indexes from source frontmatter.
docs-index:
	./scripts/docs/generate-doc-indexes.sh

# ------------------------------------------------------------
# Install
# ------------------------------------------------------------
install:
	@set -eu; \
	json="$$(mktemp)"; \
	trap 'rm -f "$$json"' EXIT; \
	$(BUILD_BUDGET) -- $(CARGO) build -p $(BIN_CRATE) --bin $(BINARY) $(INSTALL_CARGO_PROFILE) --message-format=json-render-diagnostics >"$$json"; \
	bin="$$(python3 -c "$$CARGO_EXECUTABLE_FROM_JSON" install <"$$json")"; \
	rm -f "$$json"; \
	install -d "$(INSTALL_BIN_DIR)"; \
	install -m 755 "$$bin" "$(INSTALL_BIN_DIR)/$(BINARY)"

uninstall:
	rm -f "$(INSTALL_BIN_DIR)/$(BINARY)"

# ------------------------------------------------------------
# Clean
# ------------------------------------------------------------
clean:
	$(CARGO) clean

# Destructive with CONFIRM=1: discards in-progress task branches and worktrees (uncommitted work is saved as patches, ignored files except build output are archived, and unmerged tips are pinned under refs/cleanup-backups/ first).
cleanup-branches:
ifeq ($(CONFIRM),1)
	./scripts/dev/cleanup-branches.sh --confirm
else
	./scripts/dev/cleanup-branches.sh
endif

# Cooperative host-wide build admission. See docs/runbooks/RB-02-build-budget.md.
build-budget-test:
	./scripts/build/test-build-budget.sh
	./scripts/build/test-bench-build-budget.py

build-budget-bench:
	./scripts/build/bench-build-budget.sh

# Opt-in compiler cache shared across worker sandboxes (sccache). Falls back to
# ordinary rustc outside a sandbox and when the cache is missing or unwritable. See
# docs/runbooks/RB-05-compiler-cache.md. [ORB-11259]
compiler-cache-status:
	./scripts/build/compiler-cache.sh status

compiler-cache-setup:
	./scripts/build/compiler-cache.sh setup $(SETUP_FLAGS)

compiler-cache-bench:
	./scripts/build/bench-compiler-cache.sh

# Provenance-safe before/after validation across two revisions. See
# docs/runbooks/RB-05-compiler-cache.md. [ORB-11981]
cross-revision-check-test:
	./scripts/dev/test-cross-revision-check.sh

# Dashboard resident-memory soak on a large disposable store (Linux only). See
# docs/runbooks/RB-21-web-memory-soak.md. [ORB-14723]
web-memory-soak:
	@set -eu; \
	json="$$(mktemp)"; \
	trap 'rm -f "$$json"' EXIT; \
	$(BUILD_BUDGET) -- $(CARGO) build -p $(BIN_CRATE) --bin $(BINARY) --release --message-format=json-render-diagnostics >"$$json"; \
	bin="$$(python3 -c "$$CARGO_EXECUTABLE_FROM_JSON" web-memory-soak <"$$json")"; \
	rm -f "$$json"; \
	python3 scripts/dashboard/web-memory-soak.py --bin "$$bin" $(SOAK_FLAGS)

# ------------------------------------------------------------
# Dev Loop
# ------------------------------------------------------------
# Idle watcher lifetime stays outside the budget; each check/test iteration is admitted.
watch:
	$(CARGO) watch -s "$(BUILD_BUDGET) -- $(CARGO) check" -s "$(BUILD_BUDGET) -- $(CARGO) test"
