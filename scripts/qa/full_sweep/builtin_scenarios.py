"""Builtin scenarios driven through the public orbit binary and dashboard."""

from __future__ import annotations

import json
import shlex
import socket
import sys
from dataclasses import dataclass, field
from pathlib import Path

from .process import observe_local_command, run
from .evidence import finalize_result, parse_json
from .capabilities import add_result, sandbox_capability_gate, scenario_sandbox_probe


@dataclass
class _Sweep:
    """State the built-in scenarios share, and the helpers that record their rows."""

    repo: Path
    orbit_bin: str
    temp: Path
    env: dict
    candidate_id: str
    root: Path
    work: Path
    other: Path
    task_id: str | None = None
    results: list = field(default_factory=list)
    sandbox_probes: dict = field(default_factory=dict)

    def command(self, workspace: Path) -> list:
        """The orbit command prefix that selects the isolated root and `workspace`."""
        return [self.orbit_bin, "--root", str(self.root), "--workspace", str(workspace)]

    def checked(self, scenario, argv, cwd, assertions, validator, *, accept_nonzero=False):
        """Run one command and record its row; return its evidence only if it passed."""
        probe = scenario_sandbox_probe(scenario, self.temp, self.env, self.repo, self.sandbox_probes)
        gated = sandbox_capability_gate(scenario, argv, self.candidate_id, probe)
        if gated is not None:
            self.results.append(gated)
            return None
        evidence = observe_local_command(run(argv, cwd=cwd, env=self.env))
        if probe is not None:
            evidence["capability_probe"] = probe
        failure = None
        try:
            validator(evidence)
        except (AssertionError, AttributeError, KeyError, OSError, TypeError, ValueError) as error:
            failure = str(error)
        add_result(self.results, scenario, finalize_result(evidence, assertions, self.candidate_id, failure,
                                                           accept_nonzero=accept_nonzero))
        return evidence if failure is None else None

    def snapshot(self, path, scenario):
        """Bytes of a file the candidate must already have written, or None.

        A missing or unreadable file is a FAIL row for `scenario` that names it. A
        negative control compares its later bytes against this snapshot, and no
        bytes equal None, so that control fails too instead of passing."""
        try:
            return path.read_bytes()
        except OSError as error:
            evidence = {"command": [], "exit_code": None, "stdout": "", "stderr": "",
                        "cleanup_verified": True}
            failure = (f"expected candidate-written file is missing or unreadable: {path} "
                       f"({error.strerror or error})")
            add_result(self.results, scenario, finalize_result(evidence, [], self.candidate_id, failure))
            return None


def run_builtins(repo: Path, orbit_bin: str, temp: Path, env: dict, candidate_id: str):
    """Run the local built-in scenarios; return (results, halt_reason).

    A prerequisite step that fails stops the run with a reason, which the caller
    records on every scenario that was not reached.
    """
    sweep = _Sweep(repo, orbit_bin, temp, env, candidate_id,
                   root=temp / "home/.orbit", work=temp / "workspace", other=temp / "other-workspace")
    # Order matters: later scenarios read what earlier ones wrote.
    for scenario in (
        _create_fixture_repositories,
        _initialize_workspaces,
        _write_auto_task_definition,
        _task_lifecycle,
        _cross_workspace_read,
        _config_transaction,
        _machine_identity,
        _unified_log,
        _migration_lifecycle,
        _auto_task_registration,
        _workflow_definitions,
        _search_observability,
        _definition_inventories,
        _plugin_command_group,
        _doctor_policy,
        _mcp_wire_boundary,
        _dashboard_boundary,
    ):
        halt = scenario(sweep)
        if halt is not None:
            return sweep.results, halt
    return sweep.results, None


def _create_fixture_repositories(sweep: _Sweep):
    """Commit one disposable git repository per workspace."""

    def fixture_halt(command, label, evidence):
        halt = f"fixture setup failed: {label} exited {evidence.get('exit_code')} ({shlex.join(command)})"
        detail = str(evidence.get("stderr") or "").strip()
        if detail:
            halt += f": {detail}"
        return halt + "; later built-in scenarios depend on disposable workspace fixtures"

    for path in (sweep.work, sweep.other):
        path.mkdir()
        for argv in (["git", "init", "-q", "-b", "main"], ["git", "add", "README.md"]):
            if argv[1] == "add":
                (path / "README.md").write_text("fixture\n")
            evidence = observe_local_command(run(argv, cwd=path, env=sweep.env))
            if evidence["exit_code"] != 0:
                return fixture_halt(argv, f"git {argv[1]}", evidence)
        commit = ["git", "-c", "user.name=Orbit QA", "-c", "user.email=qa@example.invalid",
                  "commit", "-qm", "fixture"]
        evidence = observe_local_command(run(commit, cwd=path, env=sweep.env))
        if evidence["exit_code"] != 0:
            return fixture_halt(commit, "git commit", evidence)


def _initialize_workspaces(sweep: _Sweep):
    """Initialize the isolated root and both workspaces, then select one by flag."""
    initialized = sweep.checked("isolated-cli-lifecycle",
            [sweep.orbit_bin, "init", "--non-interactive", "--skip-host-prerequisites",
             "--machine-name", "qa-machine", "--task-prefix", "QAF"],
            sweep.temp, ["global-init-persists-isolated-root"], _succeeds)
    if initialized is None:
        return "disposable global init failed; later built-in scenarios depend on its isolated root"
    sweep.checked("isolated-cli-lifecycle", [sweep.orbit_bin, "workspace", "init", "--name", "qa-primary"],
            sweep.work, ["workspace-init-registers-primary"], _succeeds)
    sweep.checked("workspace-boundary", [sweep.orbit_bin, "workspace", "init", "--name", "qa-other"],
            sweep.other, ["second-workspace-isolated"], _succeeds)

    def primary_workspace(evidence):
        body = parse_json(evidence, "workspace show")
        observed = Path(body["checkout"]["repo_root"]).resolve()
        if observed != sweep.work.resolve():
            raise ValueError(f"wrong workspace: expected {sweep.work.resolve()}, got {observed}")

    sweep.checked("workspace-boundary",
            [*sweep.command(sweep.work), "workspace", "show", "--format", "json"],
            sweep.other, ["explicit-selector-wins-over-cwd"], primary_workspace)


def _succeeds(evidence):
    if evidence["exit_code"] != 0:
        raise ValueError(f"command exited {evidence['exit_code']}")


def _write_auto_task_definition(sweep: _Sweep):
    """Seed the disabled definition that the registration scenario reads and mints."""
    destination = sweep.work / ".orbit/auto_tasks/qa-full-sweep.yaml"
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Exercise auto-task registration without requiring the operator's ignored,
    # workspace-local sign-off definition to exist on the testing machine.
    destination.write_text("""schemaVersion: 1
name: qa-full-sweep
description: Disposable registration and manual mint fixture
enabled: false
schedule:
  cron: 0 0 * * *
template:
  title: Perform complete pre-release Orbit QA sign-off
  description: Verify disposable fixture registration and manual minting.
  acceptance_criteria: [Fixture task persists]
  task_type: chore
  complexity: low
  priority: low
  status: backlog
dedupe: skip_if_open
created_by: human
created_at: 2026-01-01T00:00:00Z
updated_by: human
updated_at: 2026-01-01T00:00:00Z
""")


def _task_lifecycle(sweep: _Sweep):
    """Add a task, then read it, its artifact and the task list back."""

    def task_added(evidence):
        body = parse_json(evidence, "task add")
        if body.get("title") != "QA behavioral fixture" or not body.get("id", "").startswith("QAF-"):
            raise ValueError("task add did not return the requested persisted task")

    task = sweep.checked("isolated-cli-lifecycle",
            [*sweep.command(sweep.work), "task", "add",
             "--title", "QA behavioral fixture", "--description", "unique qa search marker",
             "--complexity", "low", "--status", "backlog",
             "--acceptance-criteria", "fixture round trip", "--json"], sweep.work,
            ["task-add-returns-requested-fields"], task_added)
    if task is None:
        return "disposable task add failed; later built-in scenarios depend on the fixture task"

    sweep.task_id = json.loads(task["stdout"])["id"]
    payload = sweep.work / "qa-artifact.txt"
    payload.write_text("qa evidence payload\n")

    def shown(evidence):
        body = parse_json(evidence, "task show")
        if body.get("id") != sweep.task_id or body.get("title") != "QA behavioral fixture":
            raise ValueError("task show did not read back the created task")
        if body.get("acceptance_criteria") != ["fixture round trip"]:
            raise ValueError("task acceptance criteria changed during round trip")

    sweep.checked("isolated-cli-lifecycle",
            [*sweep.command(sweep.work), "task", "show", sweep.task_id, "--json"],
            sweep.work, ["task-show-round-trips-payload"], shown)
    sweep.checked("isolated-cli-lifecycle",
            [*sweep.command(sweep.work), "task", "artifact", "put",
             sweep.task_id, str(payload), "--path", "qa/evidence.txt", "--model", "codex", "--json"],
            sweep.work, ["artifact-put-mutates-task"], lambda evidence: parse_json(evidence, "artifact put"))

    def artifact_read(evidence):
        if evidence["exit_code"] != 0 or evidence["stdout"] != "qa evidence payload\n":
            raise ValueError("artifact get did not return exact persisted bytes")

    sweep.checked("isolated-cli-lifecycle",
            [*sweep.command(sweep.work), "task", "artifact", "get",
             sweep.task_id, "qa/evidence.txt"], sweep.work,
            ["artifact-get-round-trips-exact-content"], artifact_read)

    def listed(evidence):
        body = parse_json(evidence, "task list")
        rows = body if isinstance(body, list) else body.get("items", body.get("tasks", []))
        if sweep.task_id not in {row.get("id") for row in rows}:
            raise ValueError("task list omitted the created task")

    sweep.checked("isolated-cli-lifecycle",
            [*sweep.command(sweep.work), "task", "list", "--limit", "20", "--json"],
            sweep.work, ["task-list-contains-created-task"], listed)


def _cross_workspace_read(sweep: _Sweep):
    """The other workspace must not read the fixture task."""
    sweep.checked("workspace-boundary",
            [*sweep.command(sweep.other), "task", "show", sweep.task_id, "--json"],
            sweep.other, ["cross-workspace-task-read-refused"], _refused, accept_nonzero=True)


def _refused(evidence):
    if type(evidence["exit_code"]) is not int or evidence["exit_code"] == 0:
        raise ValueError("command did not complete with a nonzero refusal status")


def _config_transaction(sweep: _Sweep):
    """A supported setting persists; a refused one changes no byte."""
    config_path = sweep.work / ".orbit/config.toml"
    config_set = sweep.checked("config-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "workflow.base_branch", "qa-candidate", "--fresh"], sweep.work,
            ["supported-setting-persists"], _succeeds)
    if config_set is None:
        return "disposable config set failed; later built-in scenarios depend on the persisted setting"

    def config_readback(evidence):
        body = parse_json(evidence, "config get")
        if body.get("key") != "workflow.base_branch" or body.get("value") != "qa-candidate":
            raise ValueError("config get did not return the exact persisted value")
        if body.get("scope") != "workspace" or Path(body.get("path", "")).resolve() != config_path.resolve():
            raise ValueError("config get read from the wrong scope or path")

    sweep.checked("config-transaction",
            [*sweep.command(sweep.work), "config", "get",
             "workflow.base_branch", "--scope", "workspace", "--format", "json"], sweep.work,
            ["exact-setting-readback"], config_readback)
    config_before_invalid = sweep.snapshot(config_path, "config-transaction")

    def invalid_config_refused(evidence):
        _refused(evidence)
        if config_path.read_bytes() != config_before_invalid:
            raise ValueError("invalid config write changed config.toml bytes")

    sweep.checked("config-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "execution.codex.sandbox", "not-a-real-mode"], sweep.work,
            ["invalid-setting-refused-without-byte-change"], invalid_config_refused,
            accept_nonzero=True)


def _machine_identity(sweep: _Sweep):
    """A rename keeps the machine ID; refused edits change no byte."""
    identity_path = sweep.root / "config.toml"
    registry_path = sweep.root / "workspaces.json"

    def machine_identity(evidence):
        body = parse_json(evidence, "config show")
        settings = body.get("settings", {})
        if settings.get("machine.name") != "qa-machine" or settings.get("machine.task_prefix") != "QAF":
            raise ValueError("config show did not return the initialized identity")
        machine_id = settings.get("machine.id")
        if not isinstance(machine_id, str) or not machine_id.startswith("hm_"):
            raise ValueError("config show returned an invalid stable machine.id")

    initial_machine = sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "show", "--scope", "global", "--format", "json"],
            sweep.work, ["initialized-identity-readback"], machine_identity)
    initial_machine_id = (
        json.loads(initial_machine["stdout"])["settings"]["machine.id"] if initial_machine else None
    )
    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "--global", "machine.name", "qa-renamed"], sweep.work,
            ["supported-rename-updates-the-machine-name"], _succeeds)

    def renamed_identity(evidence):
        body = parse_json(evidence, "renamed config show")
        settings = body.get("settings", {})
        if settings.get("machine.id") != initial_machine_id or settings.get("machine.name") != "qa-renamed":
            raise ValueError("rename changed stable identity or failed machine.name readback")

    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "show", "--scope", "global", "--format", "json"], sweep.work,
            ["rename-preserves-machine-id-and-reads-back"], renamed_identity)
    identity_before_invalid = sweep.snapshot(identity_path, "machine-identity-transaction")
    registry_before_invalid = sweep.snapshot(registry_path, "machine-identity-transaction")

    def invalid_identity_refused(evidence):
        _refused(evidence)
        if (identity_path.read_bytes() != identity_before_invalid
                or registry_path.read_bytes() != registry_before_invalid):
            raise ValueError("refused machine edit changed identity or registry bytes")

    # `machine.id` and `machine.task_prefix` are read-only, a workspace layer
    # may not carry `[machine]` at all, and a malformed name is refused — each
    # without touching a byte of either file.
    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "--global", "machine.id", "hm_forged"], sweep.work,
            ["immutable-machine-id-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "--global", "machine.task_prefix", "ZZ"], sweep.work,
            ["immutable-task-prefix-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "machine.name", "workspace-scoped"], sweep.work,
            ["workspace-scoped-machine-key-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)
    sweep.checked("machine-identity-transaction",
            [*sweep.command(sweep.work), "config", "set",
             "--global", "machine.name", "invalid/name"], sweep.work,
            ["invalid-rename-refused-without-mutation"],
            invalid_identity_refused, accept_nonzero=True)


def _unified_log(sweep: _Sweep):
    """The log filter selects exactly the matching record."""
    log_path = sweep.temp / "qa-unified-log.jsonl"
    selected_event = {
        "timestamp": "2026-09-10T01:02:03.000000000Z", "level": "INFO",
        "target": "orbit.qa.selected", "fields": {"message": "qa exact record", "case": 12062},
    }
    ignored_event = {
        "timestamp": "2026-09-10T01:02:04.000000000Z", "level": "DEBUG",
        "target": "orbit.qa.ignored", "fields": {"message": "must not be selected"},
    }
    log_path.write_text("\n".join([json.dumps(ignored_event), "not-json", json.dumps(selected_event)]) + "\n")

    def exact_log_record(evidence):
        _succeeds(evidence)
        lines = [json.loads(line) for line in evidence["stdout"].splitlines() if line.strip()]
        if lines != [selected_event]:
            raise ValueError(f"log tail selected the wrong records: {lines!r}")

    sweep.checked("unified-log-selection",
            [sweep.orbit_bin, "--root", str(sweep.root), "log", "-n", "10", "--target",
             "orbit.qa.selected", "--level", "info", "--path", str(log_path), "--format", "ndjson"],
            sweep.work, ["exact-filtered-unified-record"], exact_log_record)

    def empty_log_selection(evidence):
        _succeeds(evidence)
        if evidence["stdout"] != "":
            raise ValueError("negative log filter returned a record")

    sweep.checked("unified-log-selection",
            [sweep.orbit_bin, "--root", str(sweep.root), "log", "-n", "10", "--target",
             "orbit.qa.absent", "--path", str(log_path), "--format", "ndjson"], sweep.work,
            ["nonmatching-and-malformed-records-are-excluded"], empty_log_selection)


def _migration_lifecycle(sweep: _Sweep):
    """Dry-run, adopt, apply, repeat and refuse newer state on a separate root."""
    migration_root = sweep.temp / "migration-root"
    migration_init = sweep.checked(
        "migration-lifecycle",
        [sweep.orbit_bin, "--root", str(migration_root), "init", "--non-interactive",
         "--skip-host-prerequisites", "--machine-name", "qa-migration", "--task-prefix", "QAM"],
        sweep.temp, ["disposable-migration-fixture-initialized"], _succeeds,
    )
    if migration_init is None:
        return "disposable migration-root init failed; later built-in scenarios depend on it"
    migration_marker = migration_root / "state/layout.version"
    migration_marker.parent.mkdir(parents=True, exist_ok=True)
    migration_marker.write_text("1\n")
    migration_before = migration_marker.read_bytes()

    def pending_migration(evidence):
        _refused(evidence)
        if "migration(s) pending" not in evidence.get("stderr", ""):
            raise ValueError("dry-run did not report pending migrations")
        if migration_marker.read_bytes() != migration_before:
            raise ValueError("migration dry-run changed the legacy marker")

    sweep.checked("migration-lifecycle",
            [sweep.orbit_bin, "--root", str(migration_root), "migrate", "--dry-run", "--json"],
            sweep.temp, ["legacy-dry-run-reports-pending-without-mutation"], pending_migration,
            accept_nonzero=True)

    def adopted_isolated_authority(evidence):
        # An explicit-root data directory records no authority on init. Adoption
        # is the supported way to name the isolated root; it must not migrate.
        body = parse_json(evidence, "authority adoption")
        record = body.get("workspace_authority")
        if not isinstance(record, dict):
            raise ValueError("authority adoption returned no workspace_authority record")
        if record.get("recorded") is not True or record.get("evidence") != "explicit_root":
            raise ValueError("migration fixture did not record its isolated explicit-root authority")
        authority = record.get("authority")
        orbit_dir = record.get("orbit_dir")
        isolated = migration_root.resolve()
        if (not isinstance(authority, str) or not isinstance(orbit_dir, str)
                or Path(authority).resolve() != isolated or Path(orbit_dir).resolve() != isolated):
            raise ValueError("adoption recorded a workspace or authority other than the isolated root")
        if record.get("layout_version") != 1 or migration_marker.read_bytes() != migration_before:
            raise ValueError("authority adoption migrated or changed the legacy marker")

    sweep.checked("migration-lifecycle",
            [sweep.orbit_bin, "--root", str(migration_root), "migrate", "--adopt-authority",
             str(migration_root), "--json"],
            sweep.temp, ["isolated-explicit-root-authority-adopted"], adopted_isolated_authority)

    def applied_migration(evidence):
        body = parse_json(evidence, "confirmed migration")
        layout = body.get("layout", {})
        if body.get("up_to_date") is not True or layout.get("current") != layout.get("supported"):
            raise ValueError("confirmed migration did not reach the supported layout")
        applied = body.get("applied_layout", [])
        if not applied or applied[0].get("version") != 2:
            raise ValueError("confirmed migration did not report the known legacy transition")

    sweep.checked("migration-lifecycle",
            [sweep.orbit_bin, "--root", str(migration_root), "migrate", "--confirm", "--json"],
            sweep.temp, ["confirmed-migration-applies-known-legacy-state"], applied_migration)

    def idempotent_migration(evidence):
        body = parse_json(evidence, "repeated migration")
        if body.get("up_to_date") is not True or body.get("applied_layout") != []:
            raise ValueError("repeated migration was not idempotent")

    sweep.checked("migration-lifecycle",
            [sweep.orbit_bin, "--root", str(migration_root), "migrate", "--confirm", "--json"],
            sweep.temp, ["repeated-migration-is-idempotent"], idempotent_migration)
    migration_marker.write_text("99\n")
    newer_before = migration_marker.read_bytes()
    migration_identity_path = migration_root / "config.toml"
    migration_identity_before = sweep.snapshot(migration_identity_path, "migration-lifecycle")

    def newer_migration_refused(evidence):
        _refused(evidence)
        if "newer" not in evidence.get("stderr", ""):
            raise ValueError("newer migration refusal did not explain the incompatibility")
        if (migration_marker.read_bytes() != newer_before
                or migration_identity_path.read_bytes() != migration_identity_before):
            raise ValueError("newer migration refusal changed marker or machine identity bytes")

    sweep.checked("migration-lifecycle",
            [sweep.orbit_bin, "--root", str(migration_root), "migrate", "--dry-run", "--json"],
            sweep.temp, ["newer-state-refused-without-mutation"], newer_migration_refused,
            accept_nonzero=True)


def _auto_task_registration(sweep: _Sweep):
    """The seeded definition is listed as disabled and mints its task."""

    def auto_task_show(evidence):
        body = parse_json(evidence, "auto-task show")
        if body.get("name") != "qa-full-sweep":
            raise ValueError(f"manual full sweep registration name is {body.get('name')!r}, "
                             f"expected 'qa-full-sweep'")
        if body.get("enabled") is not False:
            raise ValueError(f"manual full sweep registration enabled={body.get('enabled')!r}, expected False")

    sweep.checked("auto-task-registration-mint",
            [*sweep.command(sweep.work), "auto-task", "show",
             "qa-full-sweep", "--format", "json"], sweep.work,
            ["definition-is-present-and-disabled"], auto_task_show)

    def minted(evidence):
        body = parse_json(evidence, "auto-task mint")
        if not body.get("id") or body.get("title") != "[auto-task] Perform complete pre-release Orbit QA sign-off":
            raise ValueError("manual mint did not create the declared task")

    sweep.checked("auto-task-registration-mint",
            [*sweep.command(sweep.work), "auto-task", "mint",
             "qa-full-sweep", "--json"], sweep.work, ["manual-mint-persists-declared-task"], minted)


def _workflow_definitions(sweep: _Sweep):
    """Installed job definitions are listed and name their activities."""

    def catalog(evidence):
        body = parse_json(evidence, "job list")
        rows = body if isinstance(body, list) else body.get("items", [])
        names = {row.get("name") or row.get("id") or row.get("job_id") for row in rows}
        expected = {"task_pilot_pipeline", "worktree_gc_pipeline", "task_publication_pipeline"}
        if not expected.issubset(names):
            raise ValueError(f"job catalog missing {sorted(expected-names)}")
    sweep.checked("workflow-definition-boundary",
            [*sweep.command(sweep.work), "job", "list", "--format", "json"],
            sweep.work, ["job-catalog-returns-structured-installed-definitions"], catalog)

    def step_activities(evidence):
        body = parse_json(evidence, "job show")
        if "activity:prepare_task_pilot" not in json.dumps(body.get("steps")):
            raise ValueError("job show does not name the activity its steps run")
    sweep.checked("workflow-definition-boundary",
            [*sweep.command(sweep.work), "job", "show",
             "task_pilot_pipeline", "--format", "json"],
            sweep.work, ["job-show-names-step-activities"], step_activities)

    def publication_activity(evidence):
        body = parse_json(evidence, "publication job show")
        if "activity:task_publication" not in json.dumps(body.get("steps")):
            raise ValueError("publication job does not name its deterministic activity")
    sweep.checked("workflow-definition-boundary",
            [*sweep.command(sweep.work), "job", "show",
             "task_publication_pipeline", "--format", "json"],
            sweep.work, ["publication-job-names-task-publication-activity"], publication_activity)


def _search_observability(sweep: _Sweep):
    """Search, friction, reindex and doctor see the fixture records."""

    def search_result(evidence):
        body = parse_json(evidence, "search")
        encoded = json.dumps(body)
        if sweep.task_id not in encoded or "QA behavioral fixture" not in encoded:
            raise ValueError("lexical search did not return the created task")

    sweep.checked("search-observability-boundary",
            [*sweep.command(sweep.work), "search",
             "unique qa search marker", "--kind", "task", "--json"], sweep.work,
            ["search-returns-created-task"], search_result)

    def friction_added(evidence):
        body = parse_json(evidence, "friction add")
        if "qa isolated friction marker" not in json.dumps(body):
            raise ValueError("friction add did not return persisted marker")

    sweep.checked("search-observability-boundary",
            [*sweep.command(sweep.work), "friction", "add",
             "--title", "QA friction", "--body", "qa isolated friction marker", "--model", "codex", "--json"],
            sweep.work, ["friction-add-persists-record"], friction_added)
    sweep.checked("search-observability-boundary",
            [*sweep.command(sweep.work), "tool", "run", "orbit.task.show",
             "--input", json.dumps({"id":sweep.task_id,"model":"codex"}), "--format", "json"],
            sweep.work, [], lambda evidence: parse_json(evidence, "tool task.show"))

    def reindex_stats(evidence):
        body = parse_json(evidence, "search reindex")
        # The isolated workspace contains the seeded task with nonempty text.
        # Counts are usize fields, so booleans and coercible strings are invalid.
        if (not isinstance(body, dict)
                or any(type(body.get(key)) is not int for key in ("tasks", "chunks"))
                or body["tasks"] < 1 or body["chunks"] < body["tasks"]):
            raise ValueError("search reindex did not report positive task/chunk statistics for seeded data")

    sweep.checked("search-observability-boundary",
            [*sweep.command(sweep.work), "search", "reindex", "--json"],
            sweep.work, ["search-reindex-reports-chunks"], reindex_stats)
    sweep.checked("search-observability-boundary",
            [*sweep.command(sweep.work), "doctor", "--json"],
            sweep.work, ["doctor-reports-isolated-workspace-health"],
            lambda evidence: parse_json(evidence, "doctor"))


def _definition_inventories(sweep: _Sweep):
    """Tool and plugin listings are structured."""
    for command, assertion in ((["tool", "list", "--format", "json"], "tool-definitions-are-structured"),
                               (["plugin", "list", "--format", "json"], "plugin-inventory-is-structured")):
        sweep.checked("definition-policy-boundary",
                [*sweep.command(sweep.work), *command], sweep.work,
                [assertion], lambda evidence, assertion=assertion: parse_json(evidence, assertion))


def _plugin_command_group(sweep: _Sweep):
    """An installed plugin behaves the same as a command group and a tool."""
    plugin_source = sweep.temp / "qa-plugin"
    # A plugin source keeps its plugin in `.orbit-plugin/`, the only tree installed.
    plugin_root = plugin_source / ".orbit-plugin"
    (plugin_root / "bin").mkdir(parents=True)
    backend = plugin_root / "bin/backend.sh"
    backend.write_text("#!/bin/sh\ninput=$(cat)\nprintf '{\"ok\":true,\"output\":{\"echo\":%s}}\\n' \"$input\"\n")
    backend.chmod(0o755)
    (plugin_root / "plugin.yaml").write_text("""schemaVersion: 2
kind: Plugin
metadata:
  name: qashapes
  version: 0.1.0
  description: Isolated QA command group.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: recommend
      description: Echo schema-derived input.
      execution_kind: read_only
      mcp_scope: workspace
      input_schema:
        type: object
        properties:
          query: { type: string }
          max_depth: { type: integer }
          tags: { type: array, items: { type: string } }
      cli:
        positional: [query]
""")

    added = sweep.checked("definition-policy-boundary",
            [*sweep.command(sweep.work), "plugin", "add", str(plugin_source)], sweep.work, [], _succeeds)
    enabled = (sweep.checked("definition-policy-boundary",
            [*sweep.command(sweep.work), "plugin", "enable", "qashapes"], sweep.work, [], _succeeds)
               if added else None)
    if enabled:
        plugin_input = {"query": "leakage", "max_depth": 3, "tags": ["rust", "cli"]}
        operator_env = {**sweep.env, "ORBIT_OPERATOR": "1"}
        group = observe_local_command(run(
            [*sweep.command(sweep.work), "qashapes", "recommend", "leakage", "--max-depth", "3",
             "--tags", "rust", "--tags", "cli", "--format", "json"],
            cwd=sweep.work, env=operator_env))
        tool = observe_local_command(run(
            [*sweep.command(sweep.work), "tool", "run", "qashapes.recommend", "--input",
             json.dumps(plugin_input), "--format", "json"], cwd=sweep.work, env=operator_env))
        probe = scenario_sandbox_probe("definition-policy-boundary", sweep.temp, sweep.env, sweep.repo,
                                       sweep.sandbox_probes)
        if probe is not None:
            group["capability_probe"] = tool["capability_probe"] = probe
        failure = None
        try:
            group_body = parse_json(group, "plugin command group")
            tool_body = parse_json(tool, "plugin tool run")
            if group_body != tool_body or group_body.get("echo", {}).get("input") != plugin_input:
                raise ValueError("plugin command group and tool run returned different behavior")
        except (AttributeError, TypeError, ValueError) as error:
            failure = str(error)
        add_result(sweep.results, "definition-policy-boundary",
                   finalize_result(tool, [], sweep.candidate_id))
        add_result(sweep.results, "definition-policy-boundary",
                   finalize_result(group,
                                   ["plugin-derived-command-groups-match-tool-run"] if failure is None else [],
                                   sweep.candidate_id, failure))


def _doctor_policy(sweep: _Sweep):
    """Doctor dry-runs a filesystem profile and reports executor sandboxes."""

    def fs_access(evidence):
        body = parse_json(evidence, "doctor fs-access")
        if body.get("read", {}).get("allowed") is not True or body.get("modify", {}).get("allowed") is not False:
            raise ValueError("implementer must read but not modify the workspace task store")
    sweep.checked("definition-policy-boundary",
            [*sweep.command(sweep.work), "doctor", "fs-access",
             "implementer", ".orbit/tasks/x", "--json"], sweep.work,
            ["doctor-fs-access-dry-runs-profile"], fs_access)

    def providers(evidence):
        rows = parse_json(evidence, "doctor providers")
        if not rows or any("sandbox" not in row or "cli_available" not in row for row in rows):
            raise ValueError("doctor providers must report each executor's CLI and sandbox")
    sweep.checked("definition-policy-boundary",
            [*sweep.command(sweep.work), "doctor", "providers",
             "--format", "json"], sweep.work,
            ["doctor-providers-report-executor-sandbox"], providers)


def _mcp_wire_boundary(sweep: _Sweep):
    """Serve MCP over stdio and judge the answers to one batch of requests."""
    initialize = {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"qa","version":"1"}}}
    requests = [initialize,
        {"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}},
        {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"orbit_workspace_list","arguments":{}}},
        {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"orbit_task_show",
            "arguments":{"id":sweep.task_id,"workspace":str(sweep.work),"model":"codex"}}},
        {"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"orbit_task_show",
            "arguments":{"id":sweep.task_id,"workspace":str(sweep.other),"model":"codex"}}}]
    mcp_evidence = observe_local_command(run(
        [sweep.orbit_bin, "mcp", "serve", "--workspace", str(sweep.work)], cwd=sweep.work,
        env=sweep.env, input_text="".join(json.dumps(item)+"\n" for item in requests),
        timeout=30))
    failure = None
    try:
        check_mcp_responses(mcp_evidence["stdout"], initialize["params"]["protocolVersion"], sweep.task_id)
    except (AttributeError, KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
        failure = str(error)
    add_result(sweep.results, "mcp-wire-boundary", finalize_result(mcp_evidence,
        ["initialize-negotiates-jsonrpc", "tools-list-is-structured", "workspace-list-returns-bound-checkout",
         "task-show-round-trips-over-mcp", "cross-workspace-mcp-read-refused"], sweep.candidate_id, failure))


def _dashboard_boundary(sweep: _Sweep):
    """Read the fixture task and workspace back through the dashboard API."""
    add_result(sweep.results, "dashboard-api-boundary",
               dashboard_api_boundary(sweep.orbit_bin, sweep.root, sweep.work, sweep.env,
                                      sweep.task_id, sweep.candidate_id))


# The dashboard builtin's client. It runs as one supervised command, so the
# server, any descendant and both output pipes get the same bounded wait,
# group sweep and descendant settlement as every other command (run()). The
# server inherits the command's output; the responses come back on one
# marked line.
_DASHBOARD_PROBE = r"""import http.client, json, subprocess, sys, time, urllib.request
orbit, root, port, ready_seconds = sys.argv[1:5]
base = f"http://127.0.0.1:{port}"
web = subprocess.Popen([orbit, "--root", root, "web", "serve", "--host", "127.0.0.1",
                        "--port", port, "--no-open"], stdin=subprocess.DEVNULL)
answer = None
last_error = None
server_exit_status = None
try:
    deadline = time.monotonic() + float(ready_seconds)
    while answer is None and web.poll() is None and time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(base + "/healthz", timeout=1) as reply:
                health = {"status": reply.status, "body": reply.read().decode()}
            workspaces = json.loads(urllib.request.urlopen(base + "/api/workspaces", timeout=1).read())
            tasks = json.loads(urllib.request.urlopen(base + "/api/tasks", timeout=1).read())
            answer = {"health": health, "workspaces": workspaces, "tasks": tasks}
        except (OSError, ValueError, http.client.HTTPException) as error:
            last_error = f"{type(error).__name__}: {error}"
            time.sleep(.1)
    server_exit_status = web.poll()
finally:
    web.terminate()
    try:
        web.wait(timeout=5)
    except subprocess.TimeoutExpired:
        web.kill()
        web.wait(timeout=5)
print("qa-dashboard-responses: " + json.dumps(answer), flush=True)
if answer is None:
    diagnostics = {"last_error": last_error, "server_exit_status": server_exit_status}
    print("qa-dashboard-diagnostics: " + json.dumps(diagnostics), flush=True)
raise SystemExit(0 if answer is not None else 1)
"""
_DASHBOARD_READY_SECONDS = 20


def check_mcp_responses(stdout, protocol_version, task_id):
    """Judge the answers to the five MCP requests; raise ValueError on the first fault.

    Requests 1 to 4 must succeed and return their own contract's payload.
    Request 5 reads the task from the other workspace and must be refused."""
    responses = {}
    for line in stdout.splitlines():
        if not line.strip():
            continue
        body = json.loads(line)
        if not isinstance(body, dict) or body.get("jsonrpc") != "2.0":
            raise ValueError("MCP response is not a JSON-RPC 2.0 envelope")
        response_id = body.get("id")
        if type(response_id) is not int:
            raise ValueError(f"MCP response id {response_id!r} is not an integer")
        if response_id not in range(1, 6):
            raise ValueError(f"MCP response id {response_id} is not one of the requested ids 1..5")
        if response_id in responses:
            raise ValueError(f"MCP response id {response_id} duplicates an earlier response")
        if ("result" in body) == ("error" in body):
            raise ValueError(f"MCP response {response_id} must carry exactly one of result/error: "
                             f"has_result={'result' in body}, has_error={'error' in body}")
        responses[response_id] = body
    if set(responses) != set(range(1, 6)):
        raise ValueError("MCP did not respond to every request")
    for response_id in range(1, 5):
        body = responses[response_id]
        if "error" in body or not isinstance(body["result"], dict) or body["result"].get("isError"):
            raise ValueError(f"MCP request {response_id} failed")
    negotiated = responses[1]["result"]
    capabilities = negotiated.get("capabilities")
    if (negotiated.get("protocolVersion") != protocol_version
            or not isinstance(capabilities, dict)
            or not isinstance(capabilities.get("tools"), dict)):
        raise ValueError("MCP initialize did not negotiate the supported protocol and tools capability")
    tool_names = {tool["name"] for tool in responses[2]["result"]["tools"]}
    if "orbit_task_show" not in tool_names:
        raise ValueError("tools/list omitted orbit_task_show")
    task_payload = responses[4]["result"].get("structuredContent")
    if (not isinstance(task_payload, dict) or task_payload.get("id") != task_id
            or task_payload.get("title") != "QA behavioral fixture"
            or task_payload.get("acceptance_criteria") != ["fixture round trip"]):
        raise ValueError("MCP task.show did not return the bound task payload")
    refusal = responses[5]
    if "error" in refusal:
        error = refusal["error"]
        if (not isinstance(error, dict) or type(error.get("code")) is not int
                or not isinstance(error.get("message"), str) or not error["message"]):
            raise ValueError("MCP cross-workspace response is not an RPC refusal")
    else:
        refusal_payload = refusal["result"].get("structuredContent")
        if (refusal["result"].get("isError") is not True
                or not isinstance(refusal_payload, dict)
                or not isinstance(refusal_payload.get("code"), str) or not refusal_payload["code"]
                or not isinstance(refusal_payload.get("message"), str) or not refusal_payload["message"]):
            raise ValueError("MCP cross-workspace task.show was not a structured refusal")
    workspace_names = {item.get("name") for item in responses[3]["result"]["structuredContent"]["workspaces"]}
    if "qa-primary" not in workspace_names:
        raise ValueError("MCP workspace.list omitted the bound workspace")


def check_dashboard_answer(answer, work, task_id, home=None):
    """Judge each dashboard response against its own contract.

    Readiness is a 200 whose body is exactly `ok`. The workspace listing is an
    array of rows and one row's `root` is the bound checkout, as the server
    renders it (home-abbreviated to `~`). The task listing is an envelope whose
    `items` holds a row with the persisted task ID. An identifier that appears
    only in some other field earns nothing."""
    health = answer.get("health")
    if not isinstance(health, dict) or health.get("status") != 200 or health.get("body") != "ok":
        raise ValueError("dashboard /healthz is not a 200 ready response")
    accepted = {str(work)}
    if home:
        home_path = Path(home).resolve()
        if work == home_path:
            accepted.add("~")
        elif home_path in work.parents:
            accepted.add(f"~/{work.relative_to(home_path)}")
    workspaces = answer.get("workspaces")
    if (not isinstance(workspaces, list)
            or not any(isinstance(row, dict) and row.get("root") in accepted for row in workspaces)):
        raise ValueError("workspace API has no row rooted at the bound checkout")
    tasks = answer.get("tasks")
    items = tasks.get("items") if isinstance(tasks, dict) else None
    if (not isinstance(items, list)
            or not any(isinstance(row, dict) and row.get("id") == task_id for row in items)):
        raise ValueError("task API has no row for the persisted task")


def dashboard_api_boundary(orbit_bin, root, work, env, task_id, candidate_id, *, port=None):
    """Serve the candidate dashboard and read its health, workspace and task APIs.

    Returns the dashboard-api-boundary row. Teardown is the shared bounded
    supervision: a server or descendant that keeps an output pipe, survives
    the group sweep or cannot be observed leaves cleanup unverified, and the
    row cannot pass."""
    web_assertions = ["healthz-is-ready", "workspace-api-identifies-bound-checkout",
                      "task-api-reads-persisted-task"]
    if port is None:
        try:
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
        except OSError as error:
            evidence = {"command": ["bind", "127.0.0.1"], "exit_code": None,
                        "stdout": "", "stderr": str(error), "cleanup_verified": True}
            return finalize_result(evidence, web_assertions, candidate_id, "loopback listener unavailable")
    evidence = observe_local_command(run(
        [sys.executable, "-c", _DASHBOARD_PROBE, orbit_bin, str(root), str(port),
         str(_DASHBOARD_READY_SECONDS)],
        cwd=work, env=env, timeout=_DASHBOARD_READY_SECONDS + 40))
    evidence["requests"] = ["GET", "/healthz", "GET", "/api/workspaces", "GET", "/api/tasks"]
    failure = None
    try:
        marked = [line for line in evidence["stdout"].splitlines()
                  if line.startswith("qa-dashboard-responses: ")]
        answer = json.loads(marked[-1].split(": ", 1)[1]) if marked else None
        if not isinstance(answer, dict):
            diagnostics = None
            diag_lines = [line for line in evidence["stdout"].splitlines()
                          if line.startswith("qa-dashboard-diagnostics: ")]
            if diag_lines:
                try:
                    parsed = json.loads(diag_lines[-1].split(": ", 1)[1])
                    if (isinstance(parsed, dict) and "last_error" in parsed
                            and "server_exit_status" in parsed):
                        diagnostics = parsed
                except (ValueError, json.JSONDecodeError):
                    diagnostics = None
            if diagnostics is None:
                raise ValueError("dashboard probe did not report diagnostics "
                                 "(it may have crashed, been killed, or never started the server)")
            raise ValueError("dashboard request round never succeeded: "
                             f"last request error={diagnostics.get('last_error')!r}, "
                             f"server exit status={diagnostics.get('server_exit_status')!r}")
        check_dashboard_answer(answer, Path(work).resolve(), task_id, env.get("HOME"))
    except (ValueError, json.JSONDecodeError) as error:
        failure = str(error)
    return finalize_result(evidence, web_assertions, candidate_id, failure)
