# Friction

Contents:

- [Record shape](#record-shape)
- [Listing and JSON response contract](#listing-and-json-response-contract)
- [Tags](#tags)
- [Lifecycle](#lifecycle)
  - [Closing legacy records on a replica](#closing-legacy-records-on-a-replica)
- [Re-homing a friction to its owning workspace](#re-homing-a-friction-to-its-owning-workspace)
- [Reading the corpus](#reading-the-corpus)
- [Rules](#rules)

Friction is a record of **something that made the work harder than it should
have been**. A confusing error, a missing flag, a build step that fails for
undocumented reasons, an API that behaves unlike its docs, a misleading prompt,
a dependency that breaks silently, a convention nobody wrote down.

The subject is not restricted to Orbit. Orbit's own tooling is the case the
default vocabulary is tuned for, because that is what Orbit seeds — but the
store constrains nothing about what a record is about, and the tag vocabulary is
yours to change.

**Friction is a report about the experience of doing the work. A task is the
work.** That is the line:

- "The test harness fails on a clean checkout with no useful error" → friction.
- "Fix the test harness so it works on a clean checkout" → task.

File the friction when you hit it. File a task when you're ready to fix it. Often
both, linked.

Not friction: ordinary user-requested work, a product bug you'd file anyway, or
a task whose content is merely vague — re-author that task instead.

Search the corpus first. The point of filing is a record someone finds *before*
re-diagnosing the same problem.

## Record shape

Records live in Orbit's store. Each has a permanent canonical ID (`FR-0001`,
unique on the owner hub) and a legacy monthly ID (`F<YYYY>-<MM>-<NNN>`) that is
unique only inside the workspace that filed it, so the same monthly ID in two
workspaces names two unrelated records. Prefer the canonical ID in links,
comments and handoffs; quote a legacy ID with its workspace
(`<workspace>:<monthly-id>`). Every issued monthly ID stays a permanent alias
of its canonical ID. Agents write them through
`orbit.friction` (actions `add` and `update`) and read them through
`orbit.search` (kind `friction`); the `orbit friction` CLI serves people.

Any
`.orbit/frictions/` markdown tree is legacy evidence, and editing a file there
cannot change what a read returns. Creation is durable; `update` can replace the body and triage metadata. New records start `open` and may become `triaged` or `resolved`.

```bash
orbit tool run orbit.friction --input '{"action":"add",
  "title": "<the surface and the failure, max 120 chars>",
  "body": "<what happened, where, and why it caused friction>",
  "tags": ["<tag>"], "during_task": "<optional task id>",
}'
```

`during_task` must name an existing task; an id that names none is refused as not
found instead of being recorded.

When an MCP session has no execution model, friction creation records the
receiving host's resolved process actor in `model`, matching task-write
attribution. This also applies to federated routes: no per-call model is
needed. Updating a friction preserves its original attribution.

A claimed worker's friction is attributed from its claim on the owner, not
from the call: the claim's bound run crew model when it recorded one, else
the claimed task's crew model, else the owner's own resolved process actor.
The record is filed during the claimed task, and the call's own `model`
field never supplies the attribution.

**Write the `title` yourself.** It is the record's handle everywhere the corpus
is scanned — `friction list`, the dashboard, and the search someone runs before
filing a duplicate. A handle that doesn't name its subject is invisible to that
search, which is how the same bug gets diagnosed twice. Name the surface and the
failure (`config loader rejects a value its own docs recommend`), not the shape
of your report.

Omitting `title` is allowed and derives one from the body: the opening line,
minus a leading section label, clamped to 120 characters. Derivation cannot
invent a subject the opening line doesn't state, so a body opening with a
section heading gets whatever that section's first sentence says.
`orbit friction update <ID> --title <title>` retitles an existing record
without replacing its body.

## Listing and JSON response contract

Over MCP or `orbit tool run`, list frictions with `orbit.search`, `kind:
"friction"`, and no `query`:

```bash
orbit tool run orbit.search --input '{"kind":"friction","status":"friction:open"}'
```

A listing covers every status unless a `friction:<open|triaged|resolved>`
status narrows it, can be filtered by `tag`, and is ordered by creation time
then ID. It returns up to 1000 hits by default (also the maximum `limit`); each
hit carries the full friction `record` (tags, model, `during_task`,
`rehome_to`), and a `notes` entry reports a listing cut off at `limit`.

Origin and applicability are different filters. `origin` is the workspace that
filed the report and never changes; `applies_to` is the workspace a
`workspace:<name>` tag says the report is specific to, wherever it was filed.
Use `origin` for what one repository's agents hit and `applies_to` for what
affects one repository. Filing a second report for a problem someone else
already filed is correct: each occurrence stays its own record.

To search across origins, include `"scope":"shared"` with a host Operator
grant; only that combination extends the query beyond the bound workspace.
An ordinary workspace-local friction call without `scope`, `origin`,
`applies_to`, a positive `offset`, or a federated workspace selector
(`workspaces` / `all_workspaces`) reads only the bound workspace and omits
`workspace`. A hub-filtered friction call (one that sets `scope`,
`origin`, `applies_to`, or a positive offset (`offset > 0`)) returns hits
with `workspace` populated (`workspace.workspace_id` names the origin), even
when the read stays within the bound workspace. A federated search
(`workspaces` or
`all_workspaces: true`) with a host Operator grant likewise returns hits from
other workspaces with `workspace` populated. `offset: 0` alone does not select
the hub path; without another hub filter, ordinary first-page hits omit
`workspace`. Shared listings (without
`query`) also include the origin at `record.workspace_id`. Use
`origin` to filter where a report was filed and `applies_to` to filter its
workspace applicability. Both accept a workspace name or stable ID. Use
`offset` with `limit` to page through authorized matches. The CLI list and
dashboard API provide the same filters.

A hit carries its workspace-scoped monthly `id` and, when one exists, its
`canonical_id`. Scope never grants access: a record outside the caller's
visibility is absent from results and counts, and answers a lookup as if it
did not exist, so never copy a record's details into a workspace the reader
cannot see.

`orbit_friction` action `stats` accepts the same scope and workspace filters.
Use `month`, `from`, or `to` to bound the report and completion period.
Applicability filters return counts without rates.
With a date filter, pending task completion history in any selected origin
leaves friction counts available but omits task totals and rates. The report
includes an `incomplete period coverage` note.

The human `orbit friction list` command and the dashboard show search guidance
notes. `orbit friction list --json` remains a bare record array for
compatibility.

`orbit friction list` lists open and triaged records, newest first, in every
output format. `--status` takes one status, several comma-separated, or `all`
for the whole corpus; `--order oldest` restores creation order. The dashboard's
status filter also starts on open and triaged records, and its `all` choice
lists every status. Over a pipe, `--header` labels the plain columns.

## Tags

```bash
orbit friction tags      # the vocabulary this workspace actually accepts
```

Every tag on a friction add or update must come from that vocabulary.
`orbit friction add --tag <tag>` (repeatable), `orbit.friction` action `add`, and
`orbit.friction` action `update` with `tags` refuse a tag outside the workspace
taxonomy.

The refusal names each unknown tag and lists the valid tags, and nothing
is recorded. Run `orbit friction tags` to see the accepted vocabulary before filing.
To record applicability, include a tag such as `workspace:orbit`. The owner
resolves it to a workspace ID. It follows renames and leaves the report's
origin and permissions intact.
Re-homing is the exception: a tag the owning taxonomy does not define is dropped,
not refused (see [Re-homing](#re-homing-a-friction-to-its-owning-workspace)).

The seeded defaults:

| Tag | Use for |
| --- | --- |
| `automation` | Scheduler, auto-task, or delivery-automation friction |
| `build` | Build, format, and lint friction |
| `docs` | Stale or missing instruction and design docs |
| `history-diverged` | A rewritten branch history orphaned recorded automation state |
| `lifecycle` | Task lifecycle confusion or transition issues |
| `naming` | Naming drift or duplicated sources of truth |
| `policy` | Sandboxing and filesystem-profile surprises |
| `skill-guidance` | Misleading or incorrect agent instructions |
| `tooling` | Tool, CLI, or MCP failures |
| `other` | Fallback |

This list is seeded into the workspace's own tag file, not hard-coded. If your
workspace trips over things these don't describe — flaky infrastructure, data
quality, a specific subsystem — edit the vocabulary to match. A taxonomy that
sends everything to `other` is telling you it's the wrong taxonomy.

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
refusal above does not apply to a re-home. The move is refused when the record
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
`query`, the origin is also available at `record.workspace_id`. Over the CLI,
a canonical or qualified legacy ID selects one record directly, and an update
or resolve through either form changes the same record:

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

## Rules

Never silently work around a problem worth recording. Never implement a large
design change inline — track it first. Name the concrete command, file, or
workflow that broke.
