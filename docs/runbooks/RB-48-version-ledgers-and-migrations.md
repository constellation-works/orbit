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
last_validated: 2026-12-22
created_date: 2026-12-10
---

# Review Migrations and Recover Version Ledgers

Inspect pending workspace-layout and store-schema migrations with bare `orbit migrate` or `orbit migrate --dry-run`; apply them with `--confirm` or a backfill command below, and open a version 6 task registry with a repaired binary to restore it. Use this before or after an upgrade, or when an older reader rejects a version 6 registry; the ordinary upgrade procedure stays in [Upgrade Orbit safely](./RB-20-upgrades.md).

```sh
orbit migrate --dry-run
```

**On this page**

- [Review and apply migrations](#review-and-apply-migrations)
- [Recover a task registry marked version 6](#recover-a-task-registry-marked-version-6)
- [How the version ledgers work](#how-the-version-ledgers-work)

<a id="review-and-apply-migrations"></a>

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

Bare `orbit migrate` and `orbit migrate --dry-run` inspect without opening the runtime (the workspace and database handles); they do not apply pending migrations. `--confirm` opens the runtime and applies pending migrations. Each backfill command documented below also opens the runtime and applies pending migrations before performing its backfill, without requiring `--confirm`. The command never prompts or reads stdin.

> **Before applying layout v3:** pause admissions and stop every older Orbit process that can write tasks. Install the new binary, apply or trigger the workspace upgrade, and only then restart workers. Older binaries still contain the retired projection writer and can recreate links while they remain running.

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

### Backfill landed diff stats (`--backfill-diff-stats`)

`--backfill-diff-stats` applies pending migrations like `--confirm`. It then records lines added and deleted for done tasks that landed before Orbit recorded them, newest first, up to `--limit` tasks (default 500, at most 5000).

It diffs each landed commit against its first parent in the local checkout and never fetches. A task whose landed commit is unavailable locally is counted as unresolvable and skipped. Tasks without a recorded landing are counted separately.

A rerun records only what is still missing. The report says how many tasks remain past the limit. These rows feed **Analytics › Metrics › Lines changed**.

### Backfill task crews (`--backfill-task-crews`)

`--backfill-task-crews` applies pending migrations like `--confirm`. It then sets each task's `crew` from its latest delivery: the newer of its latest local delivery run and its latest claimed-leaf settlement (work settled by a [pull follower](./RB-37-follower-drain.md)). A tie uses the run.

A run's crew comes from its `crew_selection`, or from the selection frozen in pipeline state for claimed-leaf work. A settlement uses its recorded crew. Terminal tasks are included.

A newer assignment is kept. The backfill does not copy an older delivery's crew over either of these, both recorded after the delivery ran: a `crew_redrawn` entry that redrew the task's next assignment, while the task still has the crew and source that redraw chose; or a `crew_assigned` entry, while the task's `crew_source` is still `explicit`. Unattributed drift is still repaired.

Each change records `crew_source: backfill:admission` and a `crew_assigned` history entry. The report names the workspace, how many tasks had a selection, and which changed. Run it once on the owner after upgrading to a build that writes admission crews back; a rerun changes nothing.

### Backfill dispatch effort (`--backfill-dispatch-effort`)

`--backfill-dispatch-effort` applies pending migrations like `--confirm`. It then gives each completed workspace invocation without a dispatch identity (before 2026-10-31) the reasoning effort its launch rendered. A dispatch identity is the crew, provider, model, and effort recorded when an invocation launches.

It reads the effort from the redacted argv of the run's `cli.invocation.started` audit event for the same model, launched within a minute of the invocation's end minus its duration:

- `--effort X`, `--reasoning-effort X`, or `model_reasoning_effort="X"`; or
- the provider default when the argv carries no effort flag.

An invocation stays unrecorded (`unknown` in the store) when no launch matches, matching launches disagree, or an effort is unreadable. On scorecards, effort never comes from bare crew configuration. An explicit crew label (`<crew>@<effort>`) serves as a final read-time fallback when no identity exists.

The crew recorded is the run's resolved crew for the run's executor invocation, and absent otherwise. Each backfilled identity stores `backfill` provenance (source event type, matched event ids, time recorded). Existing identities never change, so a rerun changes nothing.

Run it on any host, owner or follower, against its own store. Attempts a follower ran have no invocation on the owner.

#### Uncompleted runs

A run whose invocation never completed has no invocation to carry an identity. The same command records one row per `cli.invocation.started` event of that run, stamped with the event's time, when the event names a provider and either:

- the launch's causal links name its step (parent `activity.started`, whose parent is `step.started`; a run-level activity such as `final_recovery` by its own name); or
- without causal links, exactly one `step.started`/`step.finished` interval contains the launch.

Each launch is its own row. A dispatch-time row already covering that launch (same run, step, provider, and model, within a minute of the closest launch, even if unreadable) stays untouched so dispatch records are not duplicated.

An unreadable launch can own that row and never receives an inferred effort. A later readable launch of the same step records from its own evidence. A rerun records nothing new.

The report counts launch records written and launches left unrecorded because:

- neither causal links nor a single step interval proved the step;
- the launch named no provider; or
- the launch's recorded effort and argv disagreed, or its effort could not be read.

`orbit migrate --backfill-dispatch-effort --json` prints the same counts. Run it on each host against that host's own store after upgrading.

### Backfill claimed-leaf effort (`--backfill-claimed-effort`)

`--backfill-claimed-effort` runs on a pull follower. It applies pending migrations like `--confirm`, then reports the reasoning effort and implementing model of each settled claimed leaf to the owner. This stops owner agent scorecards from counting prior attempts as `effort unknown` or `model unknown`.

It reads each leaf's effort and model from this host's own store by the settlement rule: the leaf run's main implementing invocation, else its latest matching launch record. Run `--backfill-dispatch-effort` on the follower first when its invocations predate dispatch identities.

The owner records a report only for a claim this machine ran and its bound leaf run, including claims settled before the owner kept settlement records. It never overwrites an effort or model it holds: matching values replay, and differing values are refused as a conflict. Nothing changes on the follower, and a rerun records nothing new.

The report counts each claim by outcome. `--json` prints them under `claimed_effort_backfill` with a row per claim, plus `models_recorded`, `models_replayed`, and `models_owner_unsupported`.

| Outcome | Meaning | Action |
|---|---|---|
| `recorded` | Owner recorded the effort | None |
| `replayed` | Owner already held the same value | None |
| `conflict` | Owner held a different value; report refused | None; owner record stands |
| `effort_unknown` | Follower has no matching invocation or launch record | Run `--backfill-dispatch-effort` first if needed |
| `no_leaf_run` | Follower no longer holds the leaf run record | Cannot backfill from this follower |
| `owner_unsupported` | Owner build predates late effort reports | Upgrade owner and rerun |
| `refused` | Owner refused the report for another reason | Check row detail |
| `owner_unreachable` | Owner could not be reached | Retry when owner is reachable |

An owner that predates the model report records the effort and ignores the model (`models_owner_unsupported`); upgrade the owner and run again. Attempts stay `effort unknown` on the owner when the follower lacks a matching record or run, or never runs this backfill (unless `<crew>@<effort>` supplies the effort on scorecards).

<a id="recover-a-task-registry-marked-version-6"></a>

## Recover a task registry marked version 6

A previous build marked the additive action-keys table (`task_action_keys`) as registry v6, causing v5 readers to fail on ordinary workspace and task access. A build with the repair recognizes the shipped compatible v6 columns, keys, indexes, and allocation constraints, then restores the v5 marker in a transaction.

In a ledger-aware build, recovery happens during adoption: the recognized v6 adopts the ledger through registry v1, which sets the marker back to 5. Existing task data, allocator state, and permanent action reservations remain intact.

Repeated or concurrent recovery is safe. Unknown schema versions or unrecognized v6 shapes remain refused; recovery never means discarding tables or task data.

Executable upgrade and database recovery are separate steps. An already-installed old executable does not learn a future migration. Install a repaired build through its owning install channel, then invoke **that exact executable** to open the registry. No manual SQL or registry reset is needed.

Note that `orbit migrate` reports workspace layout and store-schema migrations only. Its dry-run report is not an inventory of task-registry migrations.

### 1. Check for mixed installations

On macOS or any host with multiple installs, inspect which `orbit` binary runs first:

```sh
type -a orbit
command -v orbit
ls -l /opt/homebrew/bin/orbit
/opt/homebrew/bin/orbit --version
~/.cargo/bin/orbit --version
```

For example, `/opt/homebrew/bin/orbit` may still point to `Cellar/orbit/0.19.0` while `~/.cargo/bin/orbit` is a different checkout build. Building the latter does not upgrade Homebrew or change shell command selection.

A version string alone may not distinguish two checkout builds. Confirm the selected executable was built from a revision containing the repair. Upgrade Homebrew through Homebrew when a fixed release is available, or use an explicitly selected, validated repaired build under the rollout owner's direction.

### 2. Stop v6 writers and back up state

> **Warning:** Do not keep the defective v6 writer running, because it can raise the marker again.

Quiesce the build that writes v6, then take a consistent backup of the registry and canonical bundles using [the state inventory](./RB-17-state-and-backup.md).

### 3. Open the registry with the repaired binary

Invoke the repaired executable to open and recover the registry:

```sh
/path/to/repaired/orbit workspace list
/path/to/repaired/orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
```

After this supported open recovers a compatible v6 registry, a v5 reader can again read its existing workspaces and tasks. Before that open, an old v5 executable still refuses v6.

### 4. Align paths and verify compatibility

Align `PATH`, any explicit `ORBIT_BIN`, MCP and service launch paths, and restarted workers with the intended executable. Other host store, layout, and host-config compatibility guards still apply; registry recovery does not guarantee every older release can read every other store.

> **Warning:** Never lower `user_version` manually.

If recovery is refused, use the reported database and executable paths to check which installation is running. Upgrade the selected executable or escalate the unrecognized format to the rollout owner.

Automated fixtures for this repair run on Linux. macOS Homebrew and `PATH` behavior and live host rollout require verification on the affected Mac by the rollout owner.

<a id="understand-the-version-ledgers"></a>

## How the version ledgers work

Three ledgers version Orbit's on-disk state.

| Ledger | Location | Code registry | Auto-applies on | `orbit migrate` |
|---|---|---|---|---|
| Workspace layout | `.orbit/state/layout.version` (lock `state/layout.lock`) | `crates/orbit-store/src/migrate/layout/` | Runtime pre-flight | Reports and applies |
| Store schema | `schema_meta` in `orbit.db` (`~/.orbit/orbit.db` or global root) | `crates/orbit-store/src/driver/sqlite/host/schema/` | `Store::open` | Reports and applies |
| Task registry | `schema_meta` in `~/.orbit/tasks/index.sqlite` | `crates/orbit-store/src/driver/sqlite/task_index/` | Writable open | Not covered |

A missing `.orbit/state/layout.version` marker means a pre-versioning workspace, which is adopted as v1. Both the store-schema ledger and the task registry ledger use the shared engine in `crates/orbit-common/src/storage/sqlite/ledger/`, committing each migration and its ledger row in one transaction.

Opening a runtime therefore applies pending entries in both the workspace layout and store schema ledgers. The `orbit migrate` inspection path avoids opening the runtime so it can report pending entries before `--confirm` applies them.

Reporting commands are the other exception: `orbit config show|get|keys|path`, `orbit job list|show`, `orbit tool list|show|doctor|call-state`, `orbit audit list|show|export|stats`, `orbit log tail`, `orbit run trace`, `orbit run history|show|logs|events|settlements` with `--no-reconcile`, `orbit task export`, `orbit task locks contention`, `orbit task publication status|inspect` and `orbit workspace source-remote|publication show`. While a layout, task-registry or store-schema migration is pending they apply none of it and report from the state as it is, and a report that succeeds prints a warning naming the command that does. A report that cannot read that state fails and names the same setup step in its error; in a machine mode that error object is all it writes to stderr. This includes a pre-versioning workspace: one with no layout marker that already holds state, such as run records, including state in the directories older binaries used (for example `.orbit/audit/`). A root that `orbit workspace init` prepared but nothing has used yet has no migration pending, so the first report stamps its layout without a warning.

Each ledger also carries a compatibility record written by the binary that applied the last migration: `.orbit/state/layout.compat` for layout, and the `migration.compat` row in `schema_meta` for SQLite databases. That record lets an older binary decide whether it may read a newer workspace; see [Run an older binary against a newer workspace](./RB-49-older-binary-newer-workspace.md#run-an-older-binary-against-a-newer-workspace).

> **Warning:** Both compatibility files are Orbit-owned state. Read them for diagnosis, never edit them.

### Coordinated workspace layout and store schema upgrades

| Ledger & version | What it guards | Rollout rule |
|---|---|---|
| Store schema v116 (`remove_consensus_lease`) | Breaking: drops the retired `consensus_lease` table after resident consensus removal (ephemeral lease state only; historical `consensus_call` and `consensus_decision` records stay readable read-only) | Upgrade every host together before opening with the new binary; older binaries refuse the migrated store |
| Layout v10 (`resident-consensus-checkpoints`) | Retained historical floor for resident consensus checkpoints (resident consensus was removed; stored checkpoints carrying `consensus_decisions` remain readable) | Upgrade every host with access before opening with the new binary; records floor and preserves records |
| Layout v9 (`skipped-step-checkpoints`) | Skipped-step checkpoint markers (older writers drop the marker; older readers restore null as output on resume) | Update every host and stop older clients before opening or migrating to v9 |

For layout v9, the layout fence protects the workspace even though the marker field itself is not always rejected by older binaries. Follow the coordinated rollout in [Workspaces on multiple hosts](../../crates/orbit-core/assets/skills/orbit-setup/references/multi-host-operations.md#upgrading-a-workspace-together).

<a id="the-task-registry-ledger"></a>

### How the task registry ledger works

The host task registry (`~/.orbit/tasks/index.sqlite`, or the configured global root) is a separate SQLite file with its own `schema_meta` ledger rows, `migration.compat` record, and append-only registry (`schema/mod.rs`) in `crates/orbit-store/src/driver/sqlite/task_index/`. A writable open applies pending registry migrations.

When a binary meets a newer task registry, it decides access from `migration.compat` just like the store database:

| Registry state | Binary behavior |
|---|---|
| Additive-newer | Stays writable |
| Read-compatible-newer | Opens read-only (`query_only` on the writer connection) |
| Breaking-newer | Refused, naming the migration this binary lacks |

Registry v1 (`registry_baseline`) combines the pre-ledger v5 format with `task_action_keys` and the `task_envelope_stamps` cache. That cache records which `task.yaml` files already match the index; a stale or missing stamp costs one re-parse, and `orbit task reindex` leaves stamps to the next listing.

Before the ledger, the registry used only `PRAGMA user_version` 5 plus additive setup on every writable open, creating envelope stamps on the first listing. A registry at `user_version` 5 or below, or a recognized v6, **adopts** the ledger on its first writable open: v1 is idempotent over every shipped shape, keeps every row, and records in the same transaction.

A registry still without a ledger stays readable read-only when it is at version 5 with action keys. Missing action keys require one writable open first.

#### The `user_version` fence for pre-ledger binaries

`user_version` remains as a fence for binaries from before the ledger, which read nothing else and accept version 5 with the `task_action_keys` column:

| Registry migrations applied | `user_version` set to | Effect on pre-ledger binaries |
|---|---|---|
| All additive | `5` | Keep reading and writing the adopted registry |
| First non-additive migration | `7` | Refuse outright (they cannot read `migration.compat`, so even read-compatible changes lock them out; never `6`, which they may recover) |

Ledger-aware binaries ignore `user_version` once a registry has a ledger. [Upgrade admission](./RB-45-upgrade-refusal-and-recovery.md#upgrade-admission-compatibility-generations) compares the registry ledger like the store schema (`task_registry` in `orbit update --contract`). A process from a pre-ledger binary counts as knowing no registry migration, so a newcomer carrying a non-additive registry migration is refused beside it.

Related: [Upgrade Orbit safely](./RB-20-upgrades.md) · [Run an older binary against a newer workspace](./RB-49-older-binary-newer-workspace.md) · [Read the notes on individual schema migrations](./RB-50-schema-migration-notes.md)
