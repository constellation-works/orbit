---
title: Report and triage friction
description: "Record what made work harder than it should have been, then find, triage, resolve and rehome the record."
reader: "an operator or agent recording, searching, triaging, or measuring friction"
question: "how do I report, find, triage, measure, and rehome friction records?"
---

A friction record says what made the work harder than it should have been: a
confusing error, a missing flag, a stale instruction, a tool you had to work
around. It is a ledger entry in one workspace, not a task. Recording it lets the
cause be found, counted and fixed.

Your agent records friction when it hits it. The commands below do the same
from a terminal, and the dashboard's
[Knowledge view](/how-to/dashboard/automation/#knowledge--frictions) shows the same ledger.

## Record it

```bash
orbit friction add \
  --title "Help text gives a 2h maximum the runtime does not enforce" \
  --body "What happened, what you expected, and what you did instead." \
  --tag docs,tooling \
  --model claude \
  --during-task <task-id>
```

| Option | Effect |
|---|---|
| `--body <BODY>` | Required. Markdown describing what happened and why it caused friction. |
| `--model <MODEL>` | Required. The agent family the record counts toward: `codex`, `claude`, `gemini`, `grok` or `muse`. |
| `--title <TITLE>` | One-line handle, at most 120 characters. Derived from the body when omitted. |
| `--tag <TAGS>` | Taxonomy tag. Repeat the flag or comma-separate several. See [Taxonomy](#taxonomy). |
| `--during-task <TASK>` | The task you were working on. An ID that names no task is refused. |

The record starts as `open`. The command prints its workspace ID, in the form
`FYYYY-MM-NNN`. Add `--json` for its `canonical_id`, in the form `FR-0001`.
`show`, `update`, `resolve` and `rehome` take either; see
[Refer to a record](#refer-to-a-record).

The record lands in the active workspace. Select another with the global
`--workspace <SELECTOR>` or `--root <DIR>`.

`--during-task` is context only. The dashboard links the record to the task, and
`orbit friction list --q <task-id>` and `orbit search` find the record by it.
Naming this record's ID in a task does not close it. A task in the same
workspace closes the record when that task reaches `done`, if it carries a
`resolves` relation whose target is the record's bare workspace ID, such as
`F2026-12-001`. Its canonical `FR-0001` ID does not close it through a
`resolves` relation, so use the bare monthly ID for that relation; canonical
IDs work with the direct `orbit friction` commands. See
[Closing frictions](/concepts/tasks/#closing-frictions). Until then, or when
no such task exists, resolve the record yourself once the fix lands.

What to record:

- A command, tool, error or policy rule cost you time, and the next person or
  agent would hit the same thing.
- Documentation, help text or a skill instruction was missing, stale or wrong.
- The same annoyance happened again. Each hit counts toward the rate.

What not to record:

- The work itself. A bug to fix or a feature to build is a task. Link the
  friction to it with `--during-task`.
- Secrets, tokens or private output. The body is stored as Markdown in the
  workspace. Name the credential or file, not its value.

Record one cause per record, when it happens, while the evidence is in front of
you.

## Taxonomy

Tags say what kind of friction it was, so `stats` can split rates by kind. List
the tags the active workspace accepts:

```bash
orbit friction tags
```

The shipped defaults:

| Tag | Covers |
|---|---|
| `automation` | Scheduler, auto-task or delivery-automation friction. |
| `build` | Make, format, lint, CI or test friction. |
| `docs` | Stale or missing documentation. |
| `history-diverged` | A rewritten branch history orphaned recorded automation state. |
| `lifecycle` | Task lifecycle confusion or transition issues. |
| `naming` | Naming drift or duplicated sources of truth. |
| `other` | Fallback when nothing else fits. |
| `policy` | Filesystem-profile or sandboxing surprises. |
| `skill-guidance` | Misleading or incorrect skill instructions. |
| `tooling` | Tool, CLI or MCP failures. |

A workspace can extend this list. A tag the workspace does not configure is
refused. These spellings are accepted and stored as the canonical tag:

| You pass | Stored as |
|---|---|
| `ci`, `test`, `tests`, `testing` | `build` |
| `cli`, `mcp`, `tool` | `tooling` |
| `auto-task`, `auto-tasks`, `scheduler`, `routine` | `automation` |
| `skill`, `prompt` | `skill-guidance` |

With `--json`, the command reports each substitution under `tag_normalizations`.

## Find records

```bash
orbit friction list
orbit friction show <friction-id>
```

`list` shows `open` and `triaged` records, newest first. Narrow it:

| Option | Effect |
|---|---|
| `--status <STATUS>` | `open`, `triaged` or `resolved`. Comma-separate several, or pass `all`. |
| `--model <MODEL>` | Only this agent family. |
| `--tag <TAG>` | Only records carrying this tag. |
| `--q <QUERY>` | Case-insensitive match over ID, model, tags, status, task and body. |
| `--month <YYYY-MM>` | Only records reported in that month. |
| `--from <RFC3339>` / `--to <RFC3339>` | Bounds on when records were reported. |
| `--limit <N>` / `--offset <N>` | Page through the result. |
| `--order oldest\|newest` | Creation-time order. Default `newest`. |

```bash
orbit friction list --status open --tag tooling
orbit friction list --status all --q "reservation" --order oldest
orbit friction list --month 2026-10 --model claude --json
```

For a script, add `--json`, `--format plain` or `--format ndjson` to any
`orbit friction` command.

### Refer to a record

Every record has a canonical ID such as `FR-0001` that is unique on this
machine. A monthly ID such as `F2026-12-001` is unique only inside its
workspace, so two workspaces can each hold a different `F2026-12-001`.
`show`, `update`, `resolve` and `rehome` accept these forms:

| Form | Selects |
|---|---|
| `FR-0001` | That record, whichever workspace it was filed in. |
| `<machine-id>/FR-0001` | That record when this machine is the named one; never a record from another machine. |
| `<workspace>:F2026-12-001` | The record filed in that workspace. Use a registered name, a `ws_*` ID or a checkout path. A stored `ws_*` ID still works after the workspace is removed. |
| `F2026-12-001` | The record in the active workspace, as before. |

When the active workspace has no record with a bare monthly ID but other
workspaces do, the command fails and lists their canonical IDs, so you can
choose one. A command never guesses which record you meant.

A canonical ID is permanent, and so is every monthly ID that was ever issued:
each `(workspace, monthly ID)` pair keeps naming its original record, so old
links, exports and task citations keep working. Both forms address the same
record, and an update or resolve through one shows through the other:

```bash
orbit friction show FR-0001                     # canonical
orbit friction show orbit:F2026-12-001          # legacy, qualified by workspace
orbit --workspace orbit friction show F2026-12-001   # legacy, scoped to a workspace
```

To open a friction a task cites as `F2026-12-001`, use the task's workspace:
`--workspace <task's workspace>` or the `<workspace>:` prefix. A citation
with no workspace context cannot be matched by guessing; look it up with
`orbit search` or ask the task's author for the `FR-` ID. A record moved by
`rehome` keeps both ends: the original ID still opens the resolved source, and
`rehomed_as` names the copy.

Inside an Orbit-managed run, a record in another workspace behaves as if it
does not exist. A record from a removed workspace stays readable, but `update`
and `resolve` refuse it. `rehome` moves only a record in the active workspace.
Every record in JSON output carries `canonical_id` and its `workspace_id`.

`orbit search` covers frictions together with tasks, and can reach other
workspaces. It matches frictions by case-insensitive substring and shows `open`
ones by default:

```bash
orbit search "reservation limit" --kind friction
orbit search "sandbox" --kind friction --all               # add triaged and resolved
orbit search "sandbox" --kind friction --status friction:resolved
orbit search "sandbox" --kind friction --scope shared      # authorized workspaces on this machine
```

## Read a shared view

Use shared scope to read the workspaces your Operator grant covers on this
machine. Without that grant, the view covers your current workspace.
The CLI uses its local Operator grant, MCP uses its session grant, and the
dashboard API uses the server's startup grant. Managed runs and claimed
workers stay in their own workspace.

```bash
orbit friction list --scope shared --origin orbit
orbit friction list --scope shared --applies-to orbit
orbit search "reservation limit" --kind friction --scope shared
orbit friction stats --scope shared --month 2026-12
```

Two filters answer different questions:

- **Origin** (`--origin`) is where the report was filed; it is set when the
  record is created and never changes. Use origin to see what one repository's
  agents hit.
- **Applicability** (`--applies-to`) is where the problem applies: add
  `--tag workspace:orbit` when a report is specific to another workspace. Use
  applicability to see what affects one repository, whoever reported it.

The applicability tag follows that workspace when its name changes. Editing or
clearing the tag leaves the original report and its origin in place. Existing
taxonomy tags remain available.

Each filing is its own report: a second agent hitting the same problem files a
second record, and the shared view lists both. Shared output carries each
report's `canonical_id`, `workspace_id` and, for display, the origin name.
A caller sees only what its own grant allows; naming a workspace or ID it
cannot read behaves as if the report did not exist.

`orbit_search` accepts `scope: "shared"`, `origin`, `applies_to`, `limit`
and `offset` for friction-only searches. Use `orbit_friction` with
`action: "stats"` for rates. The dashboard API accepts `scope=shared`,
`origin` and `applies_to` on `/api/frictions` and
`/api/frictions/stats`. Requests that omit scope keep their workspace default;
the dashboard's Knowledge view always asks for shared scope.

## Triage: open, triaged, resolved

| Status | Meaning |
|---|---|
| `open` | Reported, not yet looked at. Every record starts here. |
| `triaged` | Read and classified: the tags are right, the cause is understood, and someone has decided whether it earns a task. |
| `resolved` | The cause is fixed, or the record no longer applies. |

```bash
orbit friction update <friction-id> --status triaged
orbit friction update <friction-id> --status triaged --tag tooling,docs
orbit friction update <friction-id> --title "Shorter handle" --body "Updated evidence."
orbit friction resolve <friction-id>
```

`update` changes only the fields you pass:

| Option | Effect |
|---|---|
| `--status <STATUS>` | `open`, `triaged` or `resolved`. |
| `--tag <TAGS>` | Replaces the stored tag set. Repeat or comma-separate. |
| `--body <BODY>` | Replaces the Markdown body. |
| `--title <TITLE>` | Replaces the title, at most 120 characters. An empty value restores the derived title. |
| `--rehome-to <WORKSPACE>` | Moves the record to the workspace that owns it. See [Rehome](#rehome-a-record-filed-in-the-wrong-workspace). |

`resolve` is the shortcut for `--status resolved` and takes no other options.
There is no delete. Resolve a record filed by mistake and update its body to say
why.

## Read the rates

```bash
orbit friction stats
orbit friction stats --json
```

`stats` covers the active workspace and prints:

- totals: `total`, `open`, `triaged`, `resolved` and `resolved_this_month`
- `by_family`: per agent family, its friction count, `tasks_done` and
  `frictions_per_10_tasks`
- `by_tag`: the same rates split by tag within each family
- `coverage`: what `by_family`, `by_tag` and `tasks_done` each cover. `population`
  equals `counted` plus the `excluded` counts, given by reason, such as a report
  with no model or no tag

A report with several tags counts under each of them, so `by_tag` counts do not
add up to a total. `coverage.by_tag` marks this with `groups_overlap: true`.

A rate is frictions per 10 done tasks. Shared rates sum reports and
completions over the same origin workspaces. Use `--month` for a calendar
month or `--from` and `--to` for timestamp bounds. An applicability filter
shows raw counts because it has no matching task denominator.
When a date-filtered report has pending task completion history in any
selected origin, it still includes friction counts but omits task totals and
rates. It reports this as `incomplete period coverage`.

## Rehome a record filed in the wrong workspace

A record belongs to the workspace whose work caused it. Move one that landed
elsewhere:

```bash
orbit friction rehome <friction-id> --to-workspace <workspace>
```

`<workspace>` is a registered name or `ws_*` ID on this machine. The owning
workspace gets a copy under a new ID, with the original title, reporter,
creation time, task, status and body. The original is resolved with a pointer
to the copy, and the command returns the copy as `rehomed_as`. Tags the target
workspace does not configure are dropped and named in the result.

You can do the same while you triage:

```bash
orbit friction update <friction-id> --rehome-to <workspace> --status triaged
```

When the owning workspace is not registered on this machine, record where the
record belongs without moving it. Clear that later with an empty value:

```bash
orbit friction update <friction-id> --rehome-to <workspace> --move false
orbit friction update <friction-id> --rehome-to ""
```

## Related

- [Use the dashboard](/how-to/dashboard/automation/#knowledge--frictions): search, triage
  and resolve the same records in the browser.
- [CLI commands](/reference/cli/): every `orbit friction` verb.
