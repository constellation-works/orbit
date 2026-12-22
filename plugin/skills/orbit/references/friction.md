# Friction

Contents:

- [Record shape](#record-shape)
- [Listing and JSON response contract](#listing-and-json-response-contract)
- [Tags](#tags)
- [Lifecycle](friction-lifecycle.md#lifecycle)
  - [Closing legacy records on a replica](friction-lifecycle.md#closing-legacy-records-on-a-replica)
- [Re-homing a friction to its owning workspace](friction-lifecycle.md#re-homing-a-friction-to-its-owning-workspace)
- [Reading the corpus](friction-lifecycle.md#reading-the-corpus)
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
(`<workspace>:<monthly-id>`).

Every issued monthly ID stays a permanent alias of its canonical ID. Agents
write them through `orbit.friction` (actions `add` and `update`), read them
through `orbit.search` (kind `friction`), and get rates from `orbit.friction`
action `stats`; the `orbit friction` CLI serves people.

Any
`.orbit/frictions/` markdown tree is legacy evidence, and editing a file there
cannot change what a read returns. Creation is durable; `update` can replace the body and triage metadata. New records start `open` and may become `triaged` or `resolved`.

```bash
orbit tool run orbit.friction --input '{"action":"add",
  "title": "<the surface and the failure, max 120 chars>",
  "body": "<what happened, where, and why it caused friction>",
  "tags": ["<tag>"], "during_task": "<optional task id>"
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
`orbit.friction` action `update` with `title` retitles an existing record
without replacing its body (`orbit friction update <ID> --title <title>` on
the operator's CLI).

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

To search across origins, include `"scope":"shared"` with a host Operator grant;
only that combination extends the query beyond the bound workspace. An ordinary
workspace-local friction call without `scope`, `origin`, `applies_to`, a
positive `offset`, or a federated workspace selector (`workspaces` /
`all_workspaces`) reads only the bound workspace and omits `workspace`.

A hub-filtered friction call (one that sets `scope`, `origin`, `applies_to`, or
a positive offset (`offset > 0`)) returns hits with `workspace` populated
(`workspace.workspace_id` names the origin), even when the read stays within the
bound workspace.

A federated search (`workspaces` or `all_workspaces: true`) with a host Operator
grant likewise returns hits from other workspaces with `workspace` populated.
`offset: 0` alone does not select the hub path; without another hub filter,
ordinary first-page hits omit `workspace`. Shared listings (without `query`)
also include the origin at `record.workspace_id`.

Use `origin` to filter where a report was filed and `applies_to` to filter its
workspace applicability. Both accept a workspace name or stable ID. Use `offset`
with `limit` to page through authorized matches. The CLI list and dashboard API
provide the same filters.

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
not refused (see [Re-homing](friction-lifecycle.md#re-homing-a-friction-to-its-owning-workspace)).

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

## Rules

Never silently work around a problem worth recording. Never implement a large
design change inline — track it first. Name the concrete command, file, or
workflow that broke.

Lifecycle, re-homing and reading the corpus are in [friction-lifecycle.md](friction-lifecycle.md).
