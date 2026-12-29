# Tools: acts on a decision option

Contents:

- [Raising](#raising)
- [What the operator reads](#what-the-operator-reads)
- [Approval and what it records](#approval-and-what-it-records)
- [Council approval](#council-approval)

An act is one Orbit tool call, one run of a workspace script, or one command
line, that an option of a decision request carries. The operator approves the
option once and Orbit makes its calls. Use one whenever you need an Orbit write
you may not make, a script only the operator may let run, or a command line,
rather than asking the operator to copy and run a command.

When the denied tool and targets are already known at first escalation (such as
rejecting `pilot_already_landed` proposals with `orbit.task.update`, or
requeuing/repiloting a task), attach concrete `acts` on the **first**
`orbit.decision` action `raise` request rather than opening a plain question
first and a second act request later.

Orbit binds each act's targets, previews the exact call, and preserves the
human approval gate.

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

- Pass two to four options, or a single option carrying `acts`. With several
  options, exactly one has `recommended: true`; omitted flags default to
  `false`. A single act-bearing option is recommended automatically, and it
  gains a core-written `"Leave it"` option beside it.
- An option carries one to eight acts, called in the order given.
- `kind` is `orbit`, `script` or `free_form`. For `orbit`, `tool` is a
  registered tool, `input` the JSON object it takes, and `reason` one line in
  your own words.
- Omit `workspace` from each act's `input`: an act runs in the workspace that
  holds the request.
- Pass `host` on `raise` when addressing another registered host or an unbound
  MCP session. An `orbit` act on a task routes to that task's owning workspace
  and host; a host-level or replica raise without a task uses that host's
  global `acts.host_workspace` setting (refused naming `acts.host_workspace` if
  unset).
- Without an explicit workspace, all known task targets must have the same
  host, and a requested host must match their owner. Mixed hosts are refused
  before delivery.

A `script` act names a script in the workspace's catalogue instead of a tool:

```json
{"kind": "script", "script": "<name>", "input": {"<field>": "<value>"},
 "reason": "Rotate the stale report."}
```

- `input` is the JSON object the script's manifest takes, checked against its
  input schema at the raise.
- A script act must be the option's last act: it runs once, as its own run,
  after the press.

A `free_form` act carries one command line and the directory it runs in:

```json
{"kind": "free_form", "command": "git push origin release-2026-12",
 "cwd": "/home/me/work/site", "timeout_seconds": 300, "env": ["GH_TOKEN"],
 "at_head": "<full commit id>", "reason": "Publish the release branch."}
```

- `command` is one line of at most 2,000 characters with no control, invisible
  or text-reordering characters. It runs through `/bin/sh -c`, so `&&` and pipes work. Orbit shows
  it to the operator whole and describes none of it.
- `cwd` is required and absolute. After symlinks are resolved it must be inside
  a checkout registered on the host that holds the request, or one of its
  linked worktrees.
- `timeout_seconds` is 1 to 3,600 and defaults to 120.
- `env` lists environment variable names to pass. Each must be in the host's
  global `acts.env_pass`; none may start with `ORBIT_`.
- `at_head` is optional: the full commit id the directory's checkout must be at
  when the line runs.
- When the operator approves it, it runs once, as its own run, as the OS user
  of the Orbit host process, with no sandbox profile, no stdin and no
  terminal. Its environment is `HOME`, `LANG`, `LC_ALL`, `LOGNAME`, `PATH`,
  `SHELL`, `TERM`, `TMPDIR`, `TZ` and `USER` plus the `env` names, and never
  an `ORBIT_*` variable. A line that prompts fails. An `orbit` command it
  starts is an unidentified local caller, not the operator.
- A council-approved line instead runs under the script profile at the host's
  `[acts.council_ceiling]` — its directory read-only unless a ceiling write
  root holds it, the ceiling's write roots, the ceiling's network, and only
  the `env` names the ceiling passes — unless the host sets
  `acts.council_runs = "host"`, which runs it on the host like an operator
  press (see [Council approval](#council-approval)).
- It must be the option's last act. A line you would raise twice belongs in a
  script: raise a `script` act instead.

The request gets gate `act_request` and risk tier `authority`. An option with
acts is tiered `authority` whatever tier you declare, and so is the request
itself: a non-act option's declared tier, `spend` or omitted, does not change
it. A plain agent decision instead takes the highest tier among its options,
with `unknown` ranking above `spend`. So no precedent rule and no resident
answers an act request.

It counts toward the per-workspace, per-filer and per-MCP-session caps, and needs
an identified filer.

A raise returns the open request only when the filer, the ordered act digests
and the target bindings all match. Acts are compared answer by answer, in answer
order; the question wording and `topic` are ignored.

The bindings record, at the raise, each task a call targets by `id` (revision and
status), and for `orbit.config.set` the setting's `key` and the value it replaces.
Other task IDs in the input, such as `dependencies` on `orbit.task.add`, are not
bound. With `task_id`, the match is limited to that holder.

Without `task_id`, Orbit returns a current exact match before scanning for
stale requests. Any stale request with the same filer and ordered act digests
stays open when that match is reused.

When the filer and act digests match an open request but its bindings have moved:

- With `task_id` naming its holder, the new request replaces it on that holder,
  only when every open agent-raised request there is a stale act request from
  the same filer with the same ordered act digests.
- Without `task_id`, Orbit supersedes the stale requests on holders it filed
  itself, archives each of those holders whose requests have all been superseded
  or have expired, and then checks admission for a new holder. Caps and the
  requirement for a configured human crew can refuse that holder after the
  stale requests have been superseded. A stale request on any other task stays
  open.

Otherwise, a supplied `task_id` that already holds a different open
`agent_request` or `act_request` refuses the raise until it is answered. An open
digest approval (`proposed_approval` or `review_approval`) on that holder does
not refuse it.

Open act requests appear in `orbit attention` as `act_open` across every
registered host, naming the request id and linking to `orbit decision show
<id>`, and drop once answered.

A `free_form` line that matches a live `[[acts.allow]]` entry on the host
settles at the raise with no press: the raise returns the request `answered`
by `act:allow`, with `resolution.allowed` naming the entry and the words, and
the act's run already started. It runs those words directly, with no shell.

Settling needs a lone act on the recommended option, no `ORBIT_*` in the line, an
entry with `approval = "none"`, a clean checkout on the entry's `branch` when
it sets one, and the caller its `by` names: `resident` takes only a resident
cycle's brokered call in that checkout's workspace.

Anything else waits for its approval. `orbit act check '<line>' --cwd <dir>` shows what a line would match.
A failed run is an `act_failed` attention item.

The raise is refused, naming the act, when:

- the tool is not registered, is a read, or is `orbit.decision.answer`;
- the input fails the tool's own validation, or carries a field it does not take;
- a task the input names is not in this workspace's store;
- an `orbit.task.update` call returning a `blocked` or `review` task to `backlog`
  is refused by the task's held delivery (for example, an unauthenticated
  published candidate or a run held on a forge observation);
- the act repeats another act of the same option;
- a `script` act's script is not in the catalogue, its input fails the
  manifest's input schema, its granted interpreter changed
  (`interpreter_changed`), this host has no script sandbox
  (`script_sandbox_unavailable`), or another act follows it;
- a `free_form` act's `cwd` is outside every registered checkout, an `env`
  name is not in `acts.env_pass`, its `command`, `timeout_seconds` or `at_head`
  is out of the bounds above, or another act follows it;
- the kind is not `orbit`, `script` or `free_form`, or the act carries a field
  this page does not list for its kind.

## What the operator reads

`orbit decision show <id>` prints Orbit's own account of each call first: the
tool and its command-line form, the input field by field, what the registry
declares about the tool, each target task as it reads now, a one-sentence
preview where the tool has one, and whether a dry run would admit the call.

Each call's `approval` line says who may release it under the host's `[acts]`
table. It reads the kind's threshold (`single`, `quorum` or `all`) only when
`acts.machine_approval` is `on` and no floor applies. Otherwise it reads
`operator`, with a reason; under `shadow` the reason names the threshold a
council's ballots are recorded against.

An `orbit` act is off the floor only as a plain `orbit.auto_task` `add` or
`update`: one without `granted_tools`, `expected_enabled` or `waive_batch`, and
doing nothing to a review Orbit ships except setting `enabled` to `true`.

The line gives the configured threshold, not whether a council sits. A council
seats only while the `act-council` routine is enabled in the workspace holding
the request ([Council approval](#council-approval)). Until then, only the
operator's press releases the act.

Your label, consequence and reason come last, marked as the raiser's. Write
them to match the calls, because the operator sees both.

For a `script` act the card shows the script, its description, the input field
by field, the rendered arguments and the grant's state: grantor, when, and the
capabilities it holds. When the grant is missing, stale or short, it also shows
the diff against the granted bytes and the requested against the granted
capabilities, and the press reads "Grant and run": approving writes the grant,
with the operator as grantor, then runs the script once. An act never widens a
grant without that press.

For a `free_form` act the card shows the line whole, then the host, the OS
user, the directory with its workspace, branch and head commit as they read
now, the `env` names, the timeout and that it runs with the `host` capability
for that one run. A line whose digest was approved before says how many times.
Your reason comes last.

## Approval and what it records

The operator approves with `orbit decision answer <id> <answer>` from their own
terminal, or with one press on the request's card on a dashboard served with
`--operator`, which shows the same account. An agent session, or a dashboard
without the operator session, is refused. The only other approver is a
[council](#council-approval), and only under `on`, for an act the host's
`[acts]` table gives to a council, in a workspace that enables the `act-council`
routine.

Each act stores its call's digest and these bindings. A moved binding refuses
the answer as `request_superseded`, naming what changed; nothing is called.
Raise the acts again.

The operator's answer is refused the same way, and the request stays open, when
a call can no longer be made as approved: a tool that no longer admits it, script bytes or a
grant that changed, a checkout not at `at_head`, a directory that is gone, or an
`env` name that left `acts.env_pass`.

An accepted answer is final at once. Orbit then calls each tool once, in order,
as the operator, and stops at the first call a tool refuses. The request's
`resolution.act_apply.rows` holds one row for each act:

| `state` | Meaning |
|---|---|
| `pending` | Not called yet |
| `applied` | The tool accepted the call |
| `failed` | The tool refused it; `code` and `message` are the tool's own |
| `not_run` | An earlier act did not apply |
| `pending` with `run_id` | A `script` or `free_form` act's run started and has not ended |
| `unknown` | The process making the calls ended first. Read the target before raising again |

A `script` act's row gains the run's `run_id` at the press. When the run ends,
the row reads `applied` with the script's JSON `output`, or `failed` with the
script step's code, such as `grant_stale` when the script's bytes changed after
the answer was admitted, in which case nothing ran.

A `free_form` act's row gains its `run_id` the same way. When the run ends it
reads `applied` with `output` `{"exit_code": 0, …}`, or `failed` with
`script_exited`, `script_signaled` or `script_timeout` and the exit code or
signal in `output`. `orbit run show <run_id>` lists the line, its directory,
head commit, exit and log.

A refused line ran nothing:

| `failed` code | Cause |
| --- | --- |
| `script_act_head_moved` | The checkout is not at `at_head` |
| `script_root_unavailable` | The directory is gone or no longer registered |
| `script_act_unavailable` | An `env` name left `acts.env_pass` |

If the host or its worker died first, the row reads `unknown`: the line may
have run in part, and nothing runs it again.

The task holding the request completes only when every act applied. Nothing
retries an act. Read the rows with `orbit.decision` action `show`.

## Council approval

While the host's `acts.machine_approval` is `off`, the default, no council
exists. The `act-council` routine ships disabled, so under `shadow` or `on` no
council sits in a workspace until that workspace enables it. Once enabled, the
routine starts one `act_council_pipeline` run for each open act request whose
recommended option carries only acts the `[acts]` table gives to a council:

- One member sits for each crew in `acts.council`, except a crew the raiser
  runs on. Each reads the request and the checkout with read tools only and
  casts one ballot: `approve`, `decline` or `pass_up`, each with `checked`.
- The council judges your recommended option only. Recommend the option whose
  acts you want run.
- The threshold (`single`, `quorum` or `all`) is counted against the members
  who sat. A `pass_up`, a split that cannot reach it, or two hours hands the
  request to the operator with the tally.
- Under `shadow` the ballots are only recorded and the operator decides.
  Under `on`, reaching the threshold answers the request:
  `resolution.answered_by` reads `act:council` and `provenance` names the
  council run.
- A council-approved `free_form` line runs under the script profile at
  `[acts.council_ceiling]`, not on the host, unless `acts.council_runs` is
  `host`. In sandbox mode, a line that asks for an `env` name outside
  `acts.council_ceiling.env_pass` gets no council. In host mode this ceiling
  does not limit eligibility, but each requested name must still be listed in
  `acts.env_pass`, which is checked when the request is raised and again when
  the line runs.

Ballots stay sealed until the request closes. You cannot vote on, or read the
ballots of, a request while it is open.
