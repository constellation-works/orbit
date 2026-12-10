---
id: RB-48-version-ledgers-and-migrations
type: runbook
summary: Understand the layout, store-schema and task registry version ledgers, recover a task registry marked version 6, and review or apply pending migrations with `orbit migrate`.
reader: "an operator reviewing or applying migrations, or whose task registry is marked version 6"
question: "what is pending in each version ledger, how do I apply it, and how do I recover a version 6 registry?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**", "crates/orbit-common/src/storage/compatibility.rs"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Review Migrations and Recover Version Ledgers

This part covers the version ledgers that guard `.orbit/` state, recovering a task registry marked version 6, and reviewing and applying pending migrations. It is part of [Upgrade Orbit Safely](./RB-20-upgrades.md); the ordinary procedure, with the backup and verification steps, stays there.

## Understand the version ledgers

Workspace layout version 10 adds the resident consensus checkpoint format.
Older binaries cannot read checkpoints carrying no-approval decisions or
interpret quorum requests reliably. Upgrade every host that can access a
shared workspace before opening it with the new binary. The migration
records the compatibility floor and preserves existing records.

Workspace layout version 9 fences older clients because they cannot preserve
skipped-step checkpoint markers. Older writers drop the marker, and older
readers restore a skipped step's null as an output on resume, changing
downstream template behavior. The layout fence protects the workspace; the
marker field itself is not necessarily rejected by older binaries. Before any
host opens or migrates a shared workspace to version 9, update every host that
can access it and keep older clients stopped. Follow the coordinated rollout
in [Workspaces on multiple hosts](../../crates/orbit-core/assets/skills/orbit-setup/references/multi-host-operations.md#upgrading-a-workspace-together).

Two ledgers guard `.orbit/` state and auto-apply on workspace open:

At the implementation level, the store-schema ledger applies inside
`Store::open`, while the workspace-layout registry applies during runtime
pre-flight. Opening a runtime therefore applies pending entries in both
ledgers. The `orbit migrate` inspection path avoids opening the runtime so it
can report pending entries before `--confirm` applies them.

- **Workspace layout:** `.orbit/state/layout.version` plus an ordered migration registry in
  `crates/orbit-store/src/migrate/layout/`. A missing marker means a pre-versioning workspace and is adopted
  as v1. Upgraders serialize on `state/layout.lock`.
- **Store schema:** the `schema_meta` ledger table inside `orbit.db`, backed by
  `crates/orbit-store/src/driver/sqlite/host/schema/` and the shared engine in
  `crates/orbit-common/src/storage/sqlite/ledger/`. Each migration and its ledger
  row commit in one transaction.

Each ledger also carries a compatibility record written by whichever binary applied the
last migration — `.orbit/state/layout.compat` and the `migration.compat` row in
`schema_meta`. That record is what lets a binary older than the workspace decide whether
it may still read it; see
[Run an older binary against a newer workspace](RB-49-older-binary-newer-workspace.md#run-an-older-binary-against-a-newer-workspace).
Both files are Orbit-owned state: read them for diagnosis, never edit them.

### The task registry ledger

The host task registry, `~/.orbit/tasks/index.sqlite` (or the configured global
root), is a separate SQLite file with a ledger of its own, run by the same engine
as the store schema: its own `schema_meta` ledger rows and `migration.compat`
record, and an append-only registry (`schema/mod.rs`) in
`crates/orbit-store/src/driver/sqlite/task_index/`. A writable open
applies pending registry migrations; a newer registry is decided from its record
exactly like the store — additive-newer stays writable, read-compatible-newer opens
read-only (the writer connection is held `query_only`), and breaking-newer is
refused, naming the migration this binary lacks.

Registry v1, `registry_baseline`, is the pre-ledger v5 format together with the
`task_action_keys` table and the `task_envelope_stamps` cache (which records which
`task.yaml` files already match the index; a stale or missing stamp costs one
re-parse, and `orbit task reindex` leaves stamps to the next listing). Before the
ledger, the registry was versioned only by `PRAGMA user_version` 5 plus additive
setup on every writable open, and envelope stamps were created the first time a
listing recorded one. A registry at `user_version` 5 or below, or a recognized v6
(see below), **adopts** the ledger on its first writable open: v1 is idempotent over
every shipped shape, keeps every row, and is recorded in the same transaction. A
registry still without a ledger stays readable read-only when it is at version 5
with action keys; missing action keys need one writable open first.

`user_version` stays as a fence for binaries from before the ledger, which read
nothing else (they accept version 5 with the action-keys column):

- it stays **5** while every registry migration is additive, so those binaries keep
  reading and writing an adopted registry;
- the first registry migration that is not additive sets it to **7**, so those
  binaries refuse the registry outright — they cannot read the record, so even a
  read-compatible change locks them out rather than holding them read-only. It is
  never set to 6, which they may recover.

Ledger-aware binaries ignore `user_version` once a registry has a ledger. Upgrade
admission compares the registry ledger like the store schema (`task_registry` in
`orbit update --contract`); a process recorded by a binary from before the ledger
counts as knowing no registry migration, so a newcomer that carries a non-additive
registry migration is refused beside it. `orbit migrate` reports workspace layout and
store-schema migrations only, not the task registry.

### Recover a task registry marked version 6

A previous build marked the additive action-keys table as registry v6, causing v5
readers to fail even on ordinary workspace/task access. A build containing the repair
recognizes the shipped compatible v6 columns, keys, indexes, and allocation
constraints, then restores the v5 marker in a transaction. In a ledger-aware build
this recovery is part of adoption: the recognized v6 adopts the ledger through
registry v1, which sets the marker back to 5. Existing task data, allocator state,
and permanent action reservations remain intact. Repeated or concurrent recovery is
safe. Unknown schema versions or unrecognized v6 shapes remain refused; recovery
never means discarding tables or task data.

Executable upgrade and database recovery are separate steps. An already-installed
old executable does not learn a future migration. Install a build containing this
repair through its owning install channel, then invoke **that exact executable**
to open the registry. No manual SQL or registry reset is needed. `orbit migrate`
reports workspace layout and store-schema migrations; its dry-run report is not
an inventory of task-registry migrations.

For mixed macOS installations, inspect the paths before rollout:

```sh
type -a orbit
command -v orbit
ls -l /opt/homebrew/bin/orbit
/opt/homebrew/bin/orbit --version
~/.cargo/bin/orbit --version
```

For example, `/opt/homebrew/bin/orbit` may still point to
`Cellar/orbit/0.19.0` while `~/.cargo/bin/orbit` is a different checkout build.
Building the latter does not upgrade Homebrew or change shell command selection.
A version string alone may not distinguish two checkout builds; confirm the
selected executable was built from a revision containing the repair. Upgrade
Homebrew through Homebrew when a release containing the fix is available, or use
an explicitly selected, validated repaired build under the rollout owner's direction.

Quiesce the build that writes v6 and take a consistent backup of the registry
and canonical bundles using [the state inventory](./RB-17-state-and-backup.md). Then
open through the repaired build on that host, for example:

```sh
/path/to/repaired/orbit workspace list
/path/to/repaired/orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
```

After this supported open has recovered a compatible v6 registry, a v5 reader
can again read its existing workspaces and tasks. Before that open, an old v5
executable still refuses v6. Do not keep the defective v6 writer running: it can
raise the marker again. Align `PATH`, any explicit `ORBIT_BIN`, MCP/service
launch paths, and restarted workers with the intended executable. Other host
store/layout/host-config compatibility guards still apply; registry recovery is
not a guarantee that every older release can read every other store.

If recovery is refused, use the reported database and executable paths to check
which installation is running. Upgrade the selected executable or escalate the
unrecognized format to the rollout owner; never lower `user_version` manually.
This repair's automated fixtures run on Linux. macOS Homebrew/PATH behavior and
live host rollout require verification on the affected Mac by the rollout owner.

## Review and apply migrations

```sh
orbit migrate --dry-run    # list pending without applying; exit 1 when any are pending
orbit migrate              # same safe inspection default
orbit migrate --confirm    # open the workspace, auto-apply, and report
orbit migrate --json       # machine-readable inspection report
orbit migrate --backfill-diff-stats [--limit N]  # apply, then record landed diff stats
orbit migrate --backfill-task-crews  # apply, then set task.crew from each task's latest delivery (run or claimed-leaf settlement)
orbit migrate --backfill-dispatch-effort  # apply, then record the launch effort of agent invocations that predate dispatch identities
orbit migrate --backfill-claimed-effort  # on a pull follower: apply, then report to the owner the effort and model of claimed leaves it settled without them
```

Example dry run on a pre-upgrade workspace:

```text
$ orbit migrate --dry-run
│ COMPONENT          CURRENT   SUPPORTED │
│ workspace layout   0         3         │
│ store schema       0         17        │
Pending migrations:
  layout v1 (baseline) — adopt the versioned .orbit/ layout (records the current shape; changes nothing)
  layout v2 (archive-friction-tasks) — rewrite removed friction statuses as archived
  layout v3 (remove-task-checkout-projections) — remove verified legacy .orbit/tasks symlinks without following them or touching canonical task bundles
  schema v1 (baseline) through schema v20 (invocations_ts_index)
error: execution failed: 3 migration(s) pending; run `orbit migrate --confirm` to apply
```

Bare `orbit migrate` and the compatibility-explicit `--dry-run` form inspect without opening
the runtime. Applying pending migrations always requires `--confirm`; the command never prompts
or reads stdin.

`--backfill-diff-stats` applies pending migrations like `--confirm`, then records the
lines added and deleted for done tasks that landed before Orbit recorded them, newest
first, until it has recorded `--limit` tasks (default 500, at most 5000). It diffs each
landed commit against its first parent in the local checkout and never fetches: a task
whose landed commit is not available locally is counted as unresolvable and skipped, and
one with no recorded landing is counted separately. A rerun records only what is still
missing, and the report says how many tasks remain past the limit. The rows feed
Analytics › Metrics › Lines changed.

`--backfill-task-crews` applies pending migrations like `--confirm`, then sets each task's
crew from its latest delivery: the newer of its latest local delivery run and its latest
claimed-leaf settlement (a tie uses the run). A run's crew comes from its `crew_selection`,
or, for claimed-leaf work, the selection frozen in pipeline state; a settlement uses its
recorded crew. Terminal tasks are included. Each change records
`crew_source: backfill:admission` and a `crew_assigned` history entry; the report names the
workspace, how many tasks had a selection and which changed. Run it on the owner, once,
after upgrading to a build that writes admission crews back. A rerun changes nothing.

`--backfill-dispatch-effort` applies pending migrations like `--confirm`, then gives each agent
invocation of the workspace that has no dispatch identity (those that completed before Orbit
recorded one at dispatch, 2026-10-31) the reasoning effort its launch rendered. It reads the
effort from the redacted argv of the run's `cli.invocation.started` audit event for the same
model, launched within a minute of the invocation's end minus its duration: `--effort X`,
`--reasoning-effort X` or `model_reasoning_effort="X"`, and the provider default when the argv
carries no effort flag. An invocation with no matching launch, or whose matching launches
disagree or carry an unreadable effort, leaves its stored identity unrecorded (stays `unknown`
in the store). On scorecards, effort is never taken from bare crew configuration, but an explicit
crew label (`<crew>@<effort>`) serves as a final read-time fallback when no recorded identity
exists. The crew recorded is the run's resolved crew for the run's executor invocation
and absent otherwise. Each backfilled identity carries a `backfill` provenance (source event
type, matched event ids, time recorded) in its stored record. Existing identities are never
changed, so a rerun changes nothing. Run it on any host, owner or follower, against its own
store; attempts a follower ran have no invocation on the owner.

A run whose invocation never completed has no invocation to carry an identity. The same command records one row per `cli.invocation.started` event of that run, stamped with the event's time, when the launch's causal links name its step (its parent `activity.started`, whose parent is the `step.started`; a run-level activity such as `final_recovery` by its own name) or, without them, exactly one `step.started`/`step.finished` interval contains the launch, and the event names a provider. Each launch is its own row. A dispatch-time row already covering that launch — the same run, step, provider and model, within a minute of the closest launch, including one whose effort cannot be read — is left as it is, so a record written at dispatch is not duplicated. An unreadable launch can own that row and is never given an inferred effort; a later readable launch of the same step is recorded from its own evidence. A rerun records nothing new. The report says how many launch records it wrote and how many launches it left unrecorded because neither causal links nor a single step interval proved them, because the launch named no provider, or because that launch's recorded effort and argv disagreed or its effort could not be read. `orbit migrate --backfill-dispatch-effort --json` prints the same counts. Run it on each host against that host's own store after upgrading.

`--backfill-claimed-effort` runs on a pull follower. It applies pending migrations like
`--confirm`, then reports to the owner the reasoning effort and implementing model of each
claimed leaf this host settled, so the owner's agent scorecards stop counting attempts settled
before followers reported them as `effort unknown` or `model unknown`. It reads each leaf's
effort, and the model of the same record, from this host's own store by the rule a settlement
reports: the leaf run's main implementing invocation, else its latest matching launch record. Run `--backfill-dispatch-effort` on the follower first when its
invocations predate dispatch identities. The owner records a report only for a claim this
machine ran, for the leaf run bound to it, including a claim that settled before the owner
kept settlement records, and never overwrites an effort or model it holds: the same value is
already held, and a different one is refused and counted as a conflict. Nothing
changes on the follower, and a rerun records nothing new. The report counts each claim by
outcome (`recorded`, `replayed`, `conflict`, `effort_unknown`, `no_leaf_run`,
`owner_unsupported`, `refused`, `owner_unreachable`); `--json` prints them under
`claimed_effort_backfill` with a row per claim, plus `models_recorded`, `models_replayed` and
`models_owner_unsupported`. An owner on a build without the report refuses it unread
(`owner_unsupported`): upgrade the owner and run it again. An owner that predates the model
report records the effort and ignores the model (`models_owner_unsupported`); upgrade it and run
again. Attempts stay `effort unknown` on the owner when this follower holds no matching
invocation or launch record of the leaf, no longer holds its run record, or the follower never
runs this backfill (unless an explicit `<crew>@<effort>` label supplies the effort on scorecards).

Before applying layout v3, pause admissions and stop every older Orbit process
that can write tasks. Install the new binary, apply or trigger the workspace
upgrade, and only then restart workers. Older binaries still contain the
retired projection writer and can recreate links while they remain running.
