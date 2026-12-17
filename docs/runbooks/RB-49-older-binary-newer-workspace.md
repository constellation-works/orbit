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
created_date: 2026-12-10
---

# Run an Older Binary Against a Newer Workspace

Check the recorded migrations to see whether an older `orbit` can open a newer workspace. Follow [Upgrade Orbit Safely](./RB-20-upgrades.md) for the normal procedure, backup and verification.

```sh
orbit migrate
```

**Contents**

- [Run an older binary against a newer workspace](#run-an-older-binary-against-a-newer-workspace)
- [Additive-newer: reads and writes](#additive-newer-reads-and-writes)
- [v0.54.0 to v0.55.0 host store](#v0540-to-v0550-host-store)
- [Read-compatible-newer: unaudited CLI reads](#read-compatible-newer-unaudited-cli-reads)
- [Feature schemas](#feature-schemas)
- [Breaking-newer, or unclassified: still refused](#breaking-newer-or-unclassified-still-refused)

## Run an older binary against a newer workspace

A migration is a versioned change to workspace or database state. The newer binary records its compatibility beside the stamped version. The workspace layout record is `.orbit/state/layout.compat`; the host store's `schema_meta` table holds the `migration.compat` row.

| Classification | What an older binary may do |
|---|---|
| **Additive** | Read and write. Adds tables no existing row depends on, nullable/defaulted columns, indexes older writers cannot violate, or untouched files. Later writes stay correct; newer readers use documented defaults; no derived state goes stale or is reinterpreted. |
| **Read-compatible** | Read only. Older reads stay correct, but writes can fail: omitting a `NOT NULL` value without a default, tripping a constraint or trigger, leaving a projection or journal stale, or writing a backfilled row in its old shape. |
| **Breaking** | Refuse to open. The migration removes, renames, or reinterprets state that older binaries use. |

Upgrade admission uses the same classification: only additive migrations let older processes keep writing beside a newer one. See [Upgrade admission](./RB-45-upgrade-refusal-and-recovery.md#upgrade-admission-compatibility-generations). The contract is described in [state compatibility](../design/state-compatibility/2_design.md).

## Additive-newer: reads and writes

When every migration above the binary's supported version is additive, the workspace opens normally for reads and writes. The older binary does not migrate or restamp the newer state. `orbit migrate` reports this case as a successful inspection:

```text
forward-compatible: store schema version 33 is newer than this binary's supported
version 32, but only by migrations older writers keep; opened for reads and writes

This workspace is newer than this binary, by migrations older binaries keep writing
through: commands read and write it as usual.
```

The `--json` report has `forward_compatible.writable: true`.

## v0.54.0 to v0.55.0 host store

The v0.54.0 host store supports schema 95. Opening it with v0.55.0 applies schemas 96, 97 and 98, reaching schema 98. All three migrations are additive: they add a derived cache table, a nullable plugin digest, and audit provenance columns. The v0.55.0 compatibility record declares them safe for older readers and writers. A v0.54.0 binary evaluates that record, then reads and writes the newer store without migrating it back.

> **Before downgrading:** This declaration covers the store schema only, not every shared release surface. In v0.55.0, older binaries also reject new task history fields, task envelopes carrying `context_creation_sealed_at`, source repair bindings carrying `retained_patch`, host files with offline marks, and plugin manifests with pages.

Clear offline marks before a downgrade and keep hosts aligned before using the other new records or plugin pages. See the v0.55.0 release notes for the full set of independent compatibility limits.

The frozen v0.55.0 release note's “96 to 98” and “one-way for older builds” wording is incorrect for this host-store schema upgrade.

## Read-compatible-newer: unaudited CLI reads

When no breaking migration sits above the binary's supported version but at least one is read-compatible, the workspace opens **read-only**. `orbit task list`, `orbit task show`, `orbit run history`, and `orbit search` work. Writes are refused with operation-specific diagnostics; the older binary does not migrate, restamp, or otherwise rewrite newer state.

For example, a refused write reports:

```text
error: schema migration failed: cannot open a write transaction: this orbit binary
supports store schema version 20 and the store records version 21, so it was opened
read-only; reads are served normally — upgrade orbit to write to this store
```

`orbit migrate` and `orbit migrate --dry-run` report this as a successful inspection and name the read-only state:

```text
forward-compatible: store schema version 21 is newer than this binary's supported
version 20, but only by read-compatible migrations; opened read-only

This workspace is newer than this binary, by read-compatible migrations: read-only
commands work and writes are refused. Upgrade orbit to write to it.
```

An MCP `tools/call` is not an unaudited read. Every call writes a durable audit event, so even `orbit.workspace.list` needs a writable store. An older process with a read-only newer store is therefore not a usable MCP authority, even when CLI `orbit task show` works.

Audit events are writes. A read-only command records no audit row and prints a `failed to write audit event` warning. This differs for a compatible foreign executable generation: its store schema exactly matches the reader. Native CLI and tool-dispatch audit events can append to the existing database through a separate, migration-free connection, while operational state handles stay read-only.

The workspace layout has no single write choke point, so it cannot be held read-only. A read-compatible layout migration the binary lacks therefore refuses the workspace like a breaking migration.

Records written before writers were classified have no read-compatible list. An older binary then opens a newer store read-only and a newer layout for writes, as it did before.

## Feature schemas

Automation, review, and local pull once kept independent ledgers in `feature_schema_meta`, applied when each feature store first opened. When the host store opens, migration v49 (`absorb_feature_ledgers`) runs each registry to completion and freezes them there. Later changes to those feature tables are ordinary store migrations.

| Feature | Version reached by v49 |
|---|---|
| Automation | v5 |
| Review | v4 |
| Local pull | v1 |

Here, a data-only migration rewrites existing rows once without changing tables or columns. Older writes must leave the rewritten data valid.

Migration v49 is additive, so a binary from before it keeps opening the store for reads and writes. Feature rows and each `feature.compat.<feature>` row in `schema_meta` remain. Each record stores the feature migrations' classes: additive, data-only, or breaking. Pre-v49 binaries still run their own feature open, which applies nothing when a feature is already at the version that binary supports.

An older binary opens a newer feature schema only when every newer migration is additive or data-only. Otherwise it refuses and names the first breaking migration it lacks:

```text
error: feature schema 'automation' version 6 is newer than the newest version this binary
supports (5), and migration v6 (…) is a breaking change this binary does not have;
upgrade orbit to open this feature schema
```

A feature schema advanced by a binary from before these compatibility records still refuses older binaries, as before.

## Breaking-newer, or unclassified: still refused

A breaking migration the binary lacks refuses the open and names that migration:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 4, newer
than the newest version this orbit binary ('~/.orbit/bin/orbit') supports (3); migration v4
(relocate-run-state) is a breaking change this binary does not have; layout version 4 was
written by '<checkout>/target/debug/orbit'; upgrade orbit to open this workspace
```

The `was written by` clause appears when the binary that advanced the layout recorded itself in `.orbit/state/layout.writer`. If it names a build other than an installed release, such as a candidate build in a run worktree, that build advanced the shared workspace ahead of the older binary; the older binary was not missed by a deploy.

State written before this contract shipped has no compatibility record. A stale record (for example, after a crash between stamping the version and writing the record) or an unreadable record also refuses. Each diagnostic names the reason, as every newer version did previously:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 99, newer
than the newest version this orbit binary supports (3); it records no forward-compatibility
metadata, so this binary cannot tell whether the newer migrations are additive; upgrade
orbit to open this workspace
```

In every refusing case, upgrade the binary that reported the refusal through its own install channel, then try again. Never hand-edit `layout.version`, `layout.compat`, or `layout.writer`, and never delete a record to force an open. That would make a binary operate on state it cannot interpret.
