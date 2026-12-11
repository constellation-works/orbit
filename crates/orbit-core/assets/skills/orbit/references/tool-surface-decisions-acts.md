# Tools: acts on a decision option

Contents:

- [Raising](#raising)
- [What the operator reads](#what-the-operator-reads)
- [Approval and what it records](#approval-and-what-it-records)

An act is one Orbit tool call, or one run of a workspace script, that an option
of a decision request carries. The operator approves the option once and Orbit
makes its calls. Use one when the answer you need is itself a write you may not
make, such as rejecting tasks, or a script only the operator may let run.

## Raising

Raise with `orbit.decision` action `raise` on an existing human-crew task, or
omit `task_id` when raising acts with no task (Orbit files a human-crew holder
tagged `act-request`, related to the tasks your acts name, and completes or
archives it when the request ends):

```json
{"question": "Withdraw the design tasks?",
 "options": [
   {"label": "Reject both tasks", "consequence": "The design is withdrawn.",
    "recommended": true,
    "acts": [{"kind": "orbit", "tool": "orbit.task.update",
              "input": {"id": "<task-id>", "status": "rejected"},
              "reason": "Withdrawn after review."}]}]}
```

- Pass two to four options, or a single option carrying `acts` (which gains a
  core-written `"Leave it"` option beside it).
- An option carries one to eight acts, called in the order given.
- `kind` is `orbit`. `tool` is a registered tool, `input` the JSON object it
  takes, and `reason` one line in your own words.
- Omit `workspace` from each act's `input`: an act runs in the workspace that
  holds the request.
- Pass `host` on `raise` when addressing another registered host or an unbound
  MCP session. An `orbit` act on a task routes to that task's owning workspace
  and host; a host-level or replica raise without a task uses that host's
  global `acts.host_workspace` setting (refused naming `acts.host_workspace` if
  unset).

A `script` act names a script in the workspace's catalogue instead of a tool:

```json
{"kind": "script", "script": "<name>", "input": {"<field>": "<value>"},
 "reason": "Rotate the stale report."}
```

- `input` is the JSON object the script's manifest takes, checked against its
  input schema at the raise.
- A script act must be the option's last act: it runs once, as its own run,
  after the press.

The request gets gate `act_request`. An option with acts is tiered `authority`
whatever tier you declare, so no precedent rule and no resident answers it. It
counts toward the per-workspace, per-filer and per-MCP-session caps, and needs
an identified filer. The same acts raised again by the same filer return the
open request.

The raise is refused, naming the act, when:

- the tool is not registered, is a read, or is `orbit.decision.answer`;
- the input fails the tool's own validation, or carries a field it does not take;
- a task the input names is not in this workspace's store;
- the act repeats another act of the same option;
- a `script` act's script is not in the catalogue, its input fails the
  manifest's input schema, its granted interpreter changed
  (`interpreter_changed`), this host has no script sandbox
  (`script_sandbox_unavailable`), or another act follows it;
- the kind is not `orbit` or `script`, or the act carries a field this page
  does not list.

## What the operator reads

`orbit decision show <id>` prints Orbit's own account of each call first: the
tool and its command-line form, the input field by field, what the registry
declares about the tool, each target task as it reads now, a one-sentence
preview where the tool has one, and whether a dry run would admit the call.
Your label, consequence and reason come last, marked as the raiser's. Write
them to match the calls, because the operator sees both.

For a `script` act the card shows the script, its description, the input field
by field, the rendered arguments and the grant's state: grantor, when, and the
capabilities it holds. When the grant is missing, stale or short, it also shows
the diff against the granted bytes and the requested against the granted
capabilities, and the press reads "Grant and run": approving writes the grant,
with the operator as grantor, then runs the script once. An act never widens a
grant without that press.

## Approval and what it records

Only the operator approves: with `orbit decision answer <id> <answer>` from
their own terminal, or with one press on the request's card on a dashboard
served with `--operator`, which shows the same account. An agent session, or
a dashboard without the operator session, is refused.

Each act stores a digest of its call and, for a task it names, the task's
description, acceptance criteria and status at the raise. If any of those has
changed when the operator answers, the answer is refused `request_superseded`,
naming what changed, and nothing is called. Raise the acts again.

An accepted answer is final at once. Orbit then calls each tool once, in order,
as the operator, and stops at the first call a tool refuses. The request's
`resolution.act_apply.rows` holds one row for each act:

| `state` | Meaning |
|---|---|
| `pending` | Not called yet |
| `applied` | The tool accepted the call |
| `failed` | The tool refused it; `code` and `message` are the tool's own |
| `not_run` | An earlier act did not apply |
| `pending` with `run_id` | A `script` act's run started and has not ended |
| `unknown` | The process making the calls ended first. Read the target before raising again |

A `script` act's row gains the run's `run_id` at the press. When the run ends,
the row reads `applied` with the script's JSON `output`, or `failed` with the
script step's code, such as `grant_stale` when the script's bytes changed after
the raise, in which case nothing ran.

The task holding the request completes only when every act applied. Nothing
retries an act. Read the rows with `orbit.decision` action `show`.
