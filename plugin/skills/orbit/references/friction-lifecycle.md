# Friction: lifecycle, re-homing and the corpus

## Contents

- [Lifecycle](#lifecycle)
- [Closing legacy records on a replica](#closing-legacy-records-on-a-replica)
- [Re-homing a friction to its owning workspace](#re-homing-a-friction-to-its-owning-workspace)
- [Reading the corpus](#reading-the-corpus)

Settling a friction, re-homing it to its owning workspace and reading the corpus. Recording and listing are in [friction.md](friction.md).

## Lifecycle

```bash
orbit tool run orbit.friction --input '{"action":"update","id":"<ID>","status":"triaged"}'
orbit tool run orbit.friction --input '{"action":"update","id":"<ID>","status":"resolved"}'
```

`update` also accepts `tags`, `body`, `title`, and `rehome_to`. Over MCP, use `orbit_friction` action `update`
with `status: resolved`; the separate CLI resolve operation is not an advertised
MCP tool. Include the selected `workspace` in every MCP example here.

When a task in the **same workspace** as the friction fixes the underlying
cause, give that task
`relations: [{"type":"resolves","target":"<friction-id>"}]`. Unqualified
friction IDs are workspace-local: auto-resolve looks up that ID only in the
task's workspace and records `resolved_by_task` when the task reaches `done`.

Relations and description citations use the monthly ID in the task's own
workspace; IDs without a workspace stay local. Filing the task does not itself resolve anything — the
record stays open until the fix lands. Owner-side landing also recognizes
valid friction IDs in the task description and acceptance criteria, deduplicated
with its `resolves` relations. This includes background citations: keep
unrelated friction references in comments instead.

It resolves open or triaged
records transactionally, preserving the entire body and appending the task,
delivered commit, PR number and time. Already-resolved records stay untouched,
and the task history names each record this landing resolved. The ordinary
owner PR completion path uses its verified merge evidence too.

The implementer never has to close a record with a future merge SHA: a
"resolved with the merge sha" criterion is fulfilled by owner-side landing.
Local and already-landed handoffs name the candidate or covering commit;
verified no-diff handoffs name the synchronized base, with PR `none`. A final
recovery's completion names the covering commit it verified, also with PR `none`.

Auto-resolve runs on the transition into `done`, not on later writes to the
done task: a friction reopened afterwards stays open. The transition commits
each named target as owed in the task's history.

A resolution that failed or
never ran, because of a failed write, an unreadable history or a crash, is
retried by the task's next write, retaining the original delivery evidence.
A target named only in text, on a completion with no delivered commit, is
closed out in the task's history and the friction stays open.

A target that does not exist in this workspace and is not known to belong
elsewhere is dangling: audit-visible, and it does not block completion. A
target that exists only in another workspace on this host is **not**
dangling — completing the task is rejected with `friction_not_local`.

Resolve
that friction from its owning workspace — `orbit friction resolve <id>` is the
operator CLI path; an agent instead runs `orbit tool run orbit.friction
--input '{"action":"update","id":"<id>","status":"resolved"}'`, which stamps the same resolution
metadata — or land a covering task there. Do not count a foreign `resolves`
edge as coverage.

### Closing legacy records on a replica

A checkout re-registered as a replica keeps its host-local friction corpus.
Its friction reads still show those records, including reports authored before
the role change. They are separate from the owner's corpus: identical IDs on
the two hosts can name unrelated reports.

Close a local legacy report from that replica using the normal audited path:

```bash
orbit --workspace <replica-workspace> friction resolve <ID>
orbit tool run orbit.friction --input '{"action":"update","workspace":"<replica-workspace>","id":"<ID>","status":"resolved","body":"<original report plus disposition evidence>"}'
```

The update must explicitly set `status: resolved`; it may include body, title,
tags, and a `rehome_to` disposition with `move: false`. Preserve the original
report when adding evidence, since `body` replaces it. Resolution keeps the
local ID, attribution, creation time, task reference, and first `resolved_at`
timestamp. It records the normal command audit and requires no connection to
the owner. Select the replica host and workspace explicitly over federated MCP.

This exception only closes existing records in the local workspace partition.
Additions, reopening, triage-only or metadata-only updates, and actual moves
remain refused on replicas, even with operator authority. Claimed workers
continue to use the owner route for friction writes.

## Re-homing a friction to its owning workspace

A friction is sometimes filed in the wrong workspace: a product workspace's
agent hits an Orbit or tooling defect, and the fix belongs to the workspace that
owns that code. A task filed in the reporting workspace would be wrong-lane, and
a `resolves` edge from the owning workspace cannot reach the record.

**Move it.** When the owning workspace is registered on this host, set
`rehome_to` on an update:

```bash
orbit tool run orbit.friction --input '{"action":"update","id":"<ID>","rehome_to":"<name-or-ws-id>"}'
orbit friction rehome <ID> --to-workspace <name-or-ws-id>   # CLI spelling of the same move
```

Over MCP, use `orbit_friction` action `update` with the source `workspace`. Any other
edits in the same call apply first, then the move runs as one transaction:

- The owning workspace gets a copy under an ID it allocates, returned as
  `rehomed_as`. The copy keeps the title, reporter, creation time, task, triage
  status, and body, and adds a note naming the source record.
- The source is resolved. Its `rehome_to` names the owner, and a note in its
  body gives the new ID.

Tags the owning taxonomy does not define are dropped and listed in
`dropped_tags`; the move itself is not refused for them, so the add and update
refusal for tags in [friction.md](friction.md#tags) does not apply to a re-home. The move is refused when the record
is already resolved, when the same call also sets `status: resolved`, when the
target is the current workspace or is not registered, or when either checkout is
a replica that refuses coordination writes. A refused move writes nothing.

**Record the owner.** When you know which workspace owns the fix but it is not
registered here, add `"move": false`. That records only the `rehome_required`
disposition: the record stays open, and curation counts it as dispositioned,
not as uncovered. `"rehome_to": ""` clears a recorded disposition.

```bash
orbit tool run orbit.friction --input '{"action":"update","id":"<ID>","rehome_to":"<owning-workspace>","move":false}'
```

## Reading the corpus

```bash
orbit friction list                           # open and triaged, newest first
orbit friction list --status all              # every status
orbit friction show <ID>
orbit friction stats                          # friction rates over time
orbit search "<terms>" --kind friction        # lexical friction search
```

The `orbit friction` commands above are for people at a terminal. They are not
`orbit.friction` actions, and that tool refuses `show`, `list` and `comment`. An
MCP session or `orbit tool run` caller reads and lists only through
`orbit.search`. `{"kind":"friction","query":"<ID>","all":true,"scope":"shared"}`
searches for matching friction records across visible origins.

The query is a substring match over several fields, so take the hit whose
`canonical_id` or `id` equals `<ID>`. A legacy ID shared by several workspaces
can return one hit per origin; with shared scope, choose the hit by
`workspace.workspace_id`. Query hits omit `record`; on a shared listing without
`query`, the origin is also available at `record.workspace_id`.

Over the CLI, a canonical or qualified legacy ID selects one record directly,
and an update or resolve through either form changes the same record:

```bash
orbit friction show FR-0001
orbit friction show <workspace>:<monthly-id>   # legacy, qualified
orbit friction resolve FR-0001
```

A bare legacy ID means the caller's own workspace; when that workspace has no
such record, the command lists the qualified addresses instead of guessing. `all` is required to reach a triaged or resolved record, since a
query otherwise defaults to open records. Omit `query` to list them, across every
status.

Frictions use lexical matching. Search by the words someone would actually have used.
→ [search.md](search.md)

Left alone, the corpus rots into duplicates. The seeded `friction-curation`
auto-task deduplicates it, verifies whether each survivor still reproduces, and
files fix tasks for the ones that do. → [auto-tasks-authoring.md](../../orbit-setup/references/auto-tasks-authoring.md)
