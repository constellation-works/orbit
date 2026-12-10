---
id: RB-49-older-binary-newer-workspace
type: runbook
summary: Decide what an older `orbit` binary may still read or write in a newer workspace, and what it refuses.
reader: "an operator running an older `orbit` against a workspace a newer binary migrated"
question: "may this older binary still open the workspace, and what does it refuse?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**", "crates/orbit-common/src/storage/compatibility.rs"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Run an Older Binary Against a Newer Workspace

This part covers how an older binary classifies a newer workspace as additive, read-compatible or breaking, and what each case allows. It is part of [Upgrade Orbit Safely](./RB-20-upgrades.md); the ordinary procedure, with the backup and verification steps, stays there.

## Run an older binary against a newer workspace

A binary older than the workspace no longer fails every command on the version number
alone. Each migration declares what it means for a binary that does not have it, and
the binary that applies a migration records that classification beside the version it
stamps — `state/layout.compat` for the layout, the `migration.compat` row in
`schema_meta` for the database:

- **additive** — it only adds state an older binary can both read *and keep writing
  through its own code paths*: new tables no existing row depends on, nullable or
  defaulted columns, indexes an older writer cannot violate, files it never touches.
  Rows the older binary writes afterwards stay correct for the newer one.
- **read-compatible** — an older binary still reads the result correctly, but its
  writes would not be: a `NOT NULL` column without a default, a constraint or trigger
  its statements could trip, a projection or journal the newer binary keeps in step
  with rows an older writer would not update, or a backfill an older writer would write
  back in the old shape.
- **breaking** — it removes, renames, or reinterprets state older binaries use.

An older binary reads the record and takes one of three paths. The same
classification decides upgrade admission: only additive migrations let older processes
keep writing beside a newer one (see
[Upgrade admission](RB-45-upgrade-refusal-and-recovery.md#upgrade-admission-compatibility-generations)). The contract is
described in [docs/design/state-compatibility](../design/state-compatibility/2_design.md).

### Additive-newer: reads and writes

When every migration above the binary's supported version is additive, the workspace
opens normally and the older binary keeps reading and writing it. It never migrates or
restamps the newer state. `orbit migrate` reports the case as a successful inspection:

```text
forward-compatible: store schema version 33 is newer than this binary's supported
version 32, but only by migrations older writers keep; opened for reads and writes

This workspace is newer than this binary, by migrations older writers keep writing
through: commands read and write it as usual.
```

`--json` reports it under `forward_compatible` with `"writable": true`.

### v0.54.0 to v0.55.0 host store

The v0.54.0 host store supports schema 95. Opening it with v0.55.0 applies
schemas 96, 97 and 98, reaching schema 98. All three migrations are declared
additive: they add a derived cache table and nullable plugin digest and audit
provenance columns. The v0.55.0 compatibility record declares these changes
safe for older readers and writers; v0.54.0 evaluates that record when opening
the newer store and can read and write it without migrating it back. The frozen
v0.55.0 release note's “96 to 98” and “one-way for older builds” wording is
incorrect for this host-store schema upgrade.

This declaration covers the store schema only, not every shared release
surface. In v0.55.0, older binaries also reject new task history fields, task
envelopes carrying `context_creation_sealed_at`, source repair bindings carrying
`retained_patch`, host files with offline marks, and plugin manifests with pages.
Clear offline marks before a downgrade and keep hosts aligned before using the
other new records or plugin pages. See the v0.55.0 release notes for the full
set of independent compatibility limits.

### Read-compatible-newer: unaudited CLI reads

When nothing breaking sits above the binary's supported version but at least one
read-compatible migration does, the workspace opens **read-only**. `orbit task list`,
`orbit task show`, `orbit run history`, and `orbit search` work; every write is refused
with its own diagnostic, and the older binary never migrates, restamps, or otherwise
rewrites the newer state:

```text
error: schema migration failed: cannot open a write transaction: this orbit binary
supports store schema version 20 and the store records version 21, so it was opened
read-only; reads are served normally — upgrade orbit to write to this store
```

`orbit migrate` (and `--dry-run`) report this as a successful inspection and name it:

```text
forward-compatible: store schema version 21 is newer than this binary's supported
version 20, but only by read-compatible migrations; opened read-only

This workspace is newer than this binary, by read-compatible migrations: read-only
commands work and writes are refused. Upgrade orbit to write to it.
```

MCP `tools/call` is **not** an unaudited read: even `orbit.workspace.list` must write
its durable audit event. An old process with a read-only newer store is therefore not a
usable MCP authority, even when `orbit task show` works at the CLI. Audit events are
writes, so a read-only command records no audit row and prints a `failed to write audit
event` warning. This differs from a compatible foreign executable generation
whose store schema exactly matches the reader: native CLI and tool-dispatch
audit events can append to that existing database through a separate,
migration-free connection while operational state handles remain read-only.

The workspace layout has no single write choke point, so it cannot be held read-only:
a read-compatible layout migration the binary lacks refuses the workspace like a breaking
one. Records written by a binary from before writers were classified carry no
read-compatible list; an older binary then opens a newer store read-only and a newer
layout for writes, exactly as it did before.

### Feature schemas

Automation, review and local pull once kept their own ledgers in the
`feature_schema_meta` table, applied the first time each feature store opened. Store
migration v49 (`absorb_feature_ledgers`) runs each of them to its final version
(automation v5, review v4, local pull v1) when the store opens, and they are frozen
there: a later change to one of those tables is an ordinary store migration. v49 is
additive, so a binary from before it keeps opening the store for reads and writes.

The feature rows stay, and so does the `feature.compat.<feature>` row of `schema_meta`
that records each feature migration's class (additive, data-only or breaking), because
binaries from before v49 still run their own feature open. That open applies nothing
to a feature already at the version the binary supports. A binary older than a feature
schema keeps opening it when every newer migration is additive or data-only; otherwise
it refuses, naming the first breaking migration it lacks:

```text
error: feature schema 'automation' version 6 is newer than the newest version this binary
supports (5), and migration v6 (…) is a breaking change this binary does not have;
upgrade orbit to open this feature schema
```

A feature schema advanced by a binary from before these records refuses older binaries
as before.

### Breaking-newer, or unclassified: still refused

A breaking migration the binary lacks refuses the open, now naming that migration:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 4, newer
than the newest version this orbit binary ('~/.orbit/bin/orbit') supports (3); migration v4
(relocate-run-state) is a breaking change this binary does not have; layout version 4 was
written by '<checkout>/target/debug/orbit'; upgrade orbit to open this workspace
```

The `was written by` clause appears when the binary that advanced the layout recorded
itself in `.orbit/state/layout.writer`. When it names a build other than an installed
release, such as a candidate build in a run worktree, the refused binary was not missed by
a deploy: that build advanced the shared workspace ahead of it.

State written **before** this contract shipped carries no compatibility record, and so
does state whose record is stale (a crash between stamping the version and writing the
record) or unreadable. All three refuse with the reason named, exactly as every newer
version did previously:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 99, newer
than the newest version this orbit binary supports (3); it records no forward-compatibility
metadata, so this binary cannot tell whether the newer migrations are additive; upgrade
orbit to open this workspace
```

In every refusing case the remedy is the same as before: upgrade the binary that is
reporting it — through its own install channel — and re-run. Never hand-edit
`layout.version`, `layout.compat` or `layout.writer`, and never delete the record to force an open: that
converts a refusal into a binary operating on state it cannot interpret.
