"""Scratch layout every `check-dependency-direction.sh` fixture needs.

The guard fails closed when a scan path is absent, so each fixture tree must
hold the guard's mandatory roots (empty directories and empty files, which
ripgrep scans without a match or an IO error). Two suites run the guard against
a scratch tree: `test-check-dependency-direction.py` and
`test-ci-fast-guards.py`. Both build that tree here. A new mandatory scan root
in `check-dependency-direction.sh` is then added once, in this file, instead of
in each suite, which broke hosted CI when only one was updated (ORB-25492).

Each suite keeps its own temporary root and its suite-specific files (the guard
copy, the cargo stub, the metadata document). Besides the empty scan roots,
this copies the app-order helpers the guard runs and writes an empty order
table. Nothing here touches the guard:
a test that removes one of these paths still observes the production guard
failing closed. Every builder is idempotent and never overwrites an existing
file, so a case may rebuild the layout after it parked or removed a path.
"""

import json
import os
from pathlib import Path
import shutil

SCRIPTS = Path(__file__).resolve().parent
# The guard runs app_order.py, which imports rust_source.py, against the
# declared app order. A fixture gets copies of both and an order table with no
# rows, so no app's names are checked unless a case adds its row.
APP_ORDER_HELPERS = ("app_order.py", "rust_source.py")
APP_ORDER_PAGE = "docs/architecture/orbit-core.md"
EMPTY_APP_ORDER = "# orbit-core\n\n## App order\n\n| App | Tier | Names |\n|---|---|---|\n"

VCS = "crates/orbit-engine/src/executor/automation/vcs"

# Every subject of the VCS dependency table has a row, so each must exist.
VCS_SUBJECTS = (
    "candidate", "checks", "commit", "delivery", "git", "operations", "pr", "review",
    "validation", "worktree",
)
# The modules beside them that wire subjects together. No subject may use one.
VCS_ENTRY_POINTS = (
    "admission", "cleanup", "deferral_probe", "deferred_sandbox", "owed_criteria",
    "review_gate", "review_skip",
)

# Directories the architecture scan walks, even in a small manifest fixture.
SCAN_DIRECTORIES = (
    *(f"{VCS}/{subject}" for subject in VCS_SUBJECTS),
    # The orbit-common error-to-fs and security-to-test_env guards.
    "crates/orbit-common/src/error",
    "crates/orbit-common/src/security",
    "crates/orbit-core/src/app/agent",
    "crates/orbit-core/src/app/experiment",
    "crates/orbit-core/src/app/review/gate",
    "crates/orbit-core/src/app/task/pilot",
    "crates/orbit-core/src/app/task/decision",
    "crates/orbit-core/src/app/task/decision_channel",
    "crates/orbit-core/src/app/task/blocked_recovery",
    "crates/orbit-core/src/app/task/final_recovery",
    "crates/orbit-core/src/app/task/requeue",
    "crates/orbit-core/src/app/task/provider_limit",
    "crates/orbit-core/src/app/task/escalation_triage_step",
    "crates/orbit-core/src/app/task/external_merge",
    "crates/orbit-core/src/app/task/desktop",
    "crates/orbit-core/src/app/task/transition",
    "crates/orbit-core/src/app/task/update",
    "crates/orbit-core/src/app/auto_task",
    # [ORB-31699] The app/skill-to-bootstrap guard fails closed without this root.
    "crates/orbit-core/src/app/skill",
    # [ORB-31663] The adapter-free app loop of check-dependency-direction.sh
    # requires these roots to exist, as it does for task and auto_task above.
    "crates/orbit-core/src/app/workspace",
    "crates/orbit-core/src/app/attention",
    "crates/orbit-core/src/app/exec",
    "crates/orbit-core/src/app/automation",
    # The migrate layer names no adapter or joiner.
    "crates/orbit-core/src/migrate",
    "crates/orbit-core/src/unit/crew_pool",
    "crates/orbit-core/src/unit/distributed",
    "crates/orbit-core/src/unit/pull_drain",
    "crates/orbit-core/src/unit/admission",
    "crates/orbit-core/src/unit/workspace_auto",
    "crates/orbit-core/src/unit/backlog_forecast",
    "crates/orbit-core/src/app/codebase",
    "crates/orbit-core/src/app/resident",
    "crates/orbit-core/src/app/gc",
    # `app/update` has a dedicated forbidden-upcall check for adapter, bootstrap and composition.
    "crates/orbit-core/src/app/update",
    "crates/orbit-core/src/unit/landing",
    "crates/orbit-core/src/unit/managed_asset",
    "crates/orbit-core/src/unit/sweep_filing",
    "crates/orbit-core/src/app/routine",
    "crates/orbit-core/src/app/run/pipeline",
    "crates/orbit-core/src/app/run/pipeline/pipeline_action",
    "crates/orbit-core/src/app/run/catalog",
    "crates/orbit-core/src/app/run/record",
    "crates/orbit-core/src/app/run/resume",
    "crates/orbit-core/src/app/run/resume/pr_repair",
    "crates/orbit-core/src/app/notice",
    "crates/orbit-core/src/app/search",
    "crates/orbit-core/src/app/host",
    "crates/orbit-core/src/app/doctor",
    "crates/orbit-core/src/composition",
    "crates/orbit-core/src/runtime",
    "crates/orbit-core/src/adapter",
    "crates/orbit-core/src/bootstrap",
    "crates/orbit-runtime/src",
    "crates/orbit-runtime/src/base",
    "crates/orbit-runtime/src/stored",
    "crates/orbit-runtime/src/host",
    "crates/orbit-automation/src",
    "crates/orbit-store/src/boundary",
    "crates/orbit-store/src/claim",
    "crates/orbit-store/src/contract",
    # [ORB-39287] The task-to-migrate guard fails closed without this root.
    "crates/orbit-store/src/task",
    "crates/orbit-store/src/driver/file",
    "crates/orbit-store/src/driver/sqlite",
    "crates/orbit-store/src/repository/task_bundle",
    # VCS scan roots and representative siblings of PR and worktree.
    f"{VCS}/candidate/claim",
    f"{VCS}/validation/baseline",
    f"{VCS}/validation/command",
    f"{VCS}/validation/evidence",
    # candidate/resume must not path-name delivery [ORB-25493].
    f"{VCS}/candidate/resume",
    # The engine dispatch-contract leaf directory [ORB-25491].
    "crates/orbit-engine/src/context",
    # The engine activity_job children the ORB-26097 DECLARED_FAILURE_EVIDENCE_KEY
    # guard scans for a root re-import.
    "crates/orbit-engine/src/activity_job/cli_runner",
    "crates/orbit-engine/src/activity_job/job_executor",
)

# Single-file modules scanned directly. tag_instruction is
# named without the .rs suffix in the upper-module list [ORB-23019].
SCAN_FILES = (
    # The orbit-common crate-root re-export check reads this file.
    "crates/orbit-common/src/lib.rs",
    "crates/orbit-core/src/app/task/add.rs",
    "crates/orbit-core/src/app/task/mutation_audit.rs",
    "crates/orbit-core/src/app/task/mutation_proposal.rs",
    "crates/orbit-core/src/app/task/screened.rs",
    "crates/orbit-core/src/app/task/write_response.rs",
    # The Store facade's claim-direction check scans this file directly.
    "crates/orbit-store/src/store.rs",
    # The FileStore facade's direction check scans this file directly.
    "crates/orbit-store/src/file_store.rs",
    # The final-recovery sibling DAG guard scans these files directly [STD-02 §R39].
    *(f"crates/orbit-core/src/app/task/final_recovery/{module}.rs" for module in (
        "requeue_count", "publication", "mechanical", "planning",
    )),
    "crates/orbit-core/src/unit/tag_instruction.rs",
    # The run app's re-exports name what `job::run` may not reach [ORB-24781].
    "crates/orbit-core/src/app/run/mod.rs",
    # The Core files the engine calls back while a run is recovering.
    *(f"crates/orbit-core/src/adapter/engine_host/runtime_host/{module}.rs" for module in (
        "host/recovery", "activity_tools", "auto_task", "checkpoints", "crew",
        "invocation", "recovery", "recovery_evidence",
    )),
    # The VCS rows resolve names these three files re-export to their subject.
    "crates/orbit-engine/src/lib.rs",
    "crates/orbit-engine/src/executor/automation/mod.rs",
    f"{VCS}/mod.rs",
    # The vcs conventions guard scans these engine files directly [ORB-24097].
    f"{VCS}/validation/mod.rs",
    f"{VCS}/commit/convention.rs",
    f"{VCS}/commit/handoff.rs",
    f"{VCS}/commit/delivery_marker.rs",
    # Siblings no subject may use. One shares its name with worktree::cleanup.
    *(f"{VCS}/{entry}.rs" for entry in VCS_ENTRY_POINTS),
    f"{VCS}/candidate/commit_action.rs",
    f"{VCS}/commit/summary.rs",
    f"{VCS}/commit/already/resolved.rs",
    f"{VCS}/candidate/publication.rs",
    f"{VCS}/candidate/claim/published.rs",
    # The hosted-check module order scans these files and their parent directories.
    *(f"{VCS}/checks/{module}.rs" for module in (
        "annotations", "base_tip", "base_update", "changed_path", "classify",
        "dependency_excerpt", "failure", "failure_ledger", "head", "history",
        "inherited", "jobs", "log", "log_cache", "read_wait", "rerun_diagnostic",
        "rerun_request", "review_watch", "suspect",
        "recovery/act", "recovery/classify", "recovery/dependency", "recovery/state",
        "rerun/classification", "rerun/conclusion", "rerun/plan", "rerun/send",
        "rerun/step", "rerun/unreadable_log",
    )),
    "crates/orbit-engine/src/context/dispatch_contract.rs",
    # The sandboxed spawn leaf the ORB-26097 executor/automation and
    # sandbox_spawn guards scan directly.
    "crates/orbit-engine/src/sandbox_spawn.rs",
)

CONFIG_FILES = (
    "alias.rs", "seeding.rs", "document/paths.rs", "plugin_enablement.rs",
    "unknown.rs", "document/io.rs", "crew_defaults.rs", "resolved/compatibility.rs",
)
CONFIG_DIRECTORIES = ("crew", "operation", "provider_limit", "layering", "registry")

# The orbit-web module-direction scan [ORB-25492].
WEB_DIRECTORIES = ("state", "lease", "api/workspaces")
WEB_FILES = (
    "projections.rs", "connect.rs", "host_api_error.rs", "host_tunnels.rs",
    "health.rs", "assets.rs", "shutdown.rs", "runtime_memo.rs", "api/helpers.rs",
)

# The orbit-tools guard enumerates consumers of builtin, checks mcp and
# plugin for registry edges and context.rs for plugin edges. All are mandatory.
TOOLS_DIRECTORIES = ("builtin", "github_auth", "mcp", "plugin")

# The orbit-mcp module-direction scan: the shared name_map leaf and the error
# renderer are both mandatory roots, so each fixture tree must hold them.
MCP_SRC = "crates/orbit-mcp/src"
MCP_FILES = ("error.rs", "name_map.rs")


def _touch(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists():
        path.write_text("")


def create_core_paths(root: Path) -> None:
    """Create the orbit-core, engine, store and runtime scan roots."""
    for relative in SCAN_DIRECTORIES:
        (root / relative).mkdir(parents=True, exist_ok=True)
    for relative in SCAN_FILES:
        _touch(root / relative)


def create_config_paths(root: Path) -> None:
    """Create the orbit-config scan roots; safe to call again after a case edits them."""
    src = root / "crates/orbit-config/src"
    for relative in CONFIG_FILES:
        _touch(src / relative)
    for relative in CONFIG_DIRECTORIES:
        (src / relative).mkdir(parents=True, exist_ok=True)


def create_web_paths(root: Path) -> None:
    """Create the orbit-web scan roots."""
    src = root / "crates/orbit-web/src"
    for relative in WEB_DIRECTORIES:
        (src / relative).mkdir(parents=True, exist_ok=True)
    for relative in WEB_FILES:
        _touch(src / relative)


def create_tools_paths(root: Path) -> None:
    """Create the orbit-tools scan roots."""
    src = root / "crates/orbit-tools/src"
    for relative in TOOLS_DIRECTORIES:
        (src / relative).mkdir(parents=True, exist_ok=True)
    _touch(src / "plugin/mcp_result.rs")
    _touch(src / "gh_budget.rs")
    _touch(src / "context.rs")


def create_mcp_paths(root: Path) -> None:
    """Create the orbit-mcp scan roots."""
    src = root / MCP_SRC
    for relative in MCP_FILES:
        _touch(src / relative)


def create_app_order(root: Path) -> None:
    """Copy the app-order helpers the guard runs and write an empty order table."""
    scripts = root / "scripts/architecture"
    scripts.mkdir(parents=True, exist_ok=True)
    for name in APP_ORDER_HELPERS:
        if not (scripts / name).exists():
            shutil.copy2(SCRIPTS / name, scripts / name)
    page = root / APP_ORDER_PAGE
    if not page.exists():
        page.parent.mkdir(parents=True, exist_ok=True)
        page.write_text(EMPTY_APP_ORDER)


def create_scan_layout(root: Path) -> None:
    """Create every mandatory scan root of the guard under `root`."""
    create_core_paths(root)
    create_app_order(root)
    create_config_paths(root)
    create_web_paths(root)
    create_tools_paths(root)
    create_mcp_paths(root)


def prepare_guard_workspace(
    root: Path,
    guard_source: Path | None = None,
) -> tuple[Path, dict[str, str]]:
    """Populate `root` with a minimal workspace, cargo metadata stub, and scan roots."""
    scripts = root / "scripts/architecture"
    scripts.mkdir(parents=True, exist_ok=True)
    source = guard_source if guard_source is not None else SCRIPTS / "check-dependency-direction.sh"
    guard = scripts / "check-dependency-direction.sh"
    shutil.copy2(source, guard)
    (root / "Cargo.toml").write_text("[workspace.dependencies]\n")
    manifest = root / "crates/orbit-core/Cargo.toml"
    manifest.parent.mkdir(parents=True, exist_ok=True)
    manifest.write_text('[package]\nname = "orbit-core"\n')
    metadata = root / "metadata.json"
    metadata.write_text(json.dumps({
        "workspace_members": ["orbit-core"],
        "packages": [{
            "id": "orbit-core",
            "name": "orbit-core",
            "manifest_path": str(manifest),
            "dependencies": [],
        }],
    }))
    bin_dir = root / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    cargo = bin_dir / "cargo"
    cargo.write_text('#!/bin/sh\nexec cat "$GUARD_TEST_METADATA"\n')
    cargo.chmod(0o755)
    create_scan_layout(root)
    path_env = os.environ.get("PATH", "")
    env_updates = {
        "PATH": f"{bin_dir}:{path_env}" if path_env else str(bin_dir),
        "GUARD_TEST_METADATA": str(metadata),
    }
    return guard, env_updates
