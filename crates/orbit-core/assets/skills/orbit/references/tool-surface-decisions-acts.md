# Tools: acts on a decision option

Contents:

- [Raising](#raising)
- [What the operator reads](#what-the-operator-reads)
- [Approval and what it records](#approval-and-what-it-records)
- [Council approval](#council-approval)

Attach an act to ask the operator to approve an Orbit write you cannot make,
a workspace script only the operator can let run, or a command line. Orbit
binds the targets and previews the exact calls. The operator approves once
for the option.

Attach concrete `acts` on the **first** `orbit.decision` action `raise` when
the denied tool and targets are known. This includes rejecting
`pilot_already_landed` proposals with `orbit.task.update`, requeuing and
repiloting.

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
  `false`. A single act-bearing option is recommended automatically and gains
  a core-written `"Leave it"` option.
- An option carries one to eight acts, called in the order given.
- `kind` is `orbit`, `script` or `free_form`. For `orbit`, `tool` is a
  registered tool, `input` its JSON object, and `reason` one short line in your own words.
- Omit `workspace` from each act's `input`: an act runs in the workspace that
  holds the request.
- Pass `host` on `raise` for another registered host or an unbound MCP
  session. An `orbit` act on a task routes to its owner's workspace and host;
  a host-level or replica raise without a task uses the host's global
  `acts.host_workspace` setting (refused naming it if unset).
- Without an explicit workspace, all known task targets must share a host, and
  a requested host must match their owner; mixed hosts are refused before
  delivery.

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

- `command` is one line, at most 2,000 characters, with no control, invisible
  or text-reordering characters. It runs through `/bin/sh -c` (`&&` and pipes
  work). Orbit shows it to the operator whole and describes none of it.
- `cwd` is required, absolute, and — after symlink resolution — inside a
  checkout registered on the holding host, or a linked worktree of one.
- `timeout_seconds` is 1 to 3,600 and defaults to 120.
- `env` lists environment variable names to pass. Each must be in the host's
  global `acts.env_pass`; none may start with `ORBIT_`.
- `at_head` is optional: the full commit id the directory's checkout must be at
  when the line runs.
- On operator approval it runs once, as its own run, as the Orbit host
  process's OS user, with no sandbox profile, stdin or terminal. Its
  environment is `HOME`, `LANG`, `LC_ALL`, `LOGNAME`, `PATH`,
  `SHELL`, `TERM`, `TMPDIR`, `TZ` and `USER` plus the `env` names, and never
  an `ORBIT_*` variable. A line that prompts fails. An `orbit` command it
  starts is an unidentified local caller, not the operator.
- A council-approved line instead runs under the script profile at the host's
  `[acts.council_ceiling]` — directory read-only unless a ceiling write root
  holds it, the ceiling's write roots and network, and only the `env` names
  the ceiling passes — unless `acts.council_runs = "host"` runs it on the host
  like an operator press (see [Council approval](#council-approval)).
- It must be the option's last act. A line you would raise twice belongs in a
  script: raise a `script` act instead.

The request gets gate `act_request` and risk tier `authority`. An option with
acts is tiered `authority` whatever tier you declare, and so is the request:
a non-act option's declared tier does not change it. A plain agent decision
takes the highest tier among its options, with `unknown` ranking above
`spend`. So no precedent rule and no resident answers an act request.

It counts toward the per-workspace, per-filer and per-MCP-session caps, and needs
an identified filer.

A raise reuses an open request when filer, ordered act digests and bindings
match. Comparison follows option order and ignores the question and `topic`.

The bindings record, at the raise:

- For `orbit.task.update`, `orbit.task.repilot`, `orbit.task.reject`,
  `orbit.task.delete`, `orbit.task.artifact.put`, `orbit.task.review_reset`,
  `orbit.task.reconcile_review`, `orbit.task.requeue` and
  `orbit.task.resume_delivery`: the task's status and a revision covering
  its description and acceptance criteria.
- Use either `id` or `task_id` to name a target. Calls with both are refused.
  `orbit.task.block_triage`, `orbit.workflow.land` and
  `orbit.workflow.refresh` record no task binding.
- For `orbit.config.set`, the setting's `key` and old value. Other IDs, such as
  `dependencies` on `orbit.task.add`, stay unbound.

When the filer and act digests match an open request but its bindings have moved:

- With `task_id`, matching stays on that holder. Replacement requires every
  open agent request there to be a stale act request with matching filer and
  ordered digests.
- Without `task_id`, a current exact match leaves stale requests open. If no
  exact match exists, Orbit supersedes only matching requests on auto-filed
  holders. It archives holders with only superseded or expired requests
  before applying the caps and human-crew requirement for the new holder.

On a supplied `task_id`, a different open `agent_request` or `act_request`
blocks the raise until answered. `proposed_approval` and `review_approval`
can coexist with it.

Find open act requests across hosts in `orbit attention` as `act_open`.
Use `orbit decision show <id>` for a closed request's outcome.

The owner's pass supersedes an open request when each act-bearing option
has a call refused because its bound task changed to `done`, `archived` or
`rejected` after the raise. An option that can still apply keeps it open.
Unreadable targets, moves between open states, and transient refusals due
to a busy host, held lock or running worker leave it open too.

Read the task and status that caused withdrawal in `orbit decision show <id>`.
The request leaves For you, Attention and the open decision list. Withdrawal
runs no calls and records no answer.

A `free_form` line matching a live host `[[acts.allow]]` entry settles at the
raise with no press: the raise returns it `answered` by `act:allow`, with
`resolution.allowed` naming the entry and words, and its run already started.
It runs those words directly, with no shell.

Settling needs a lone act on the recommended option, no `ORBIT_*` in the line,
an `approval = "none"` entry, a clean checkout on its `branch` if set, and
the caller its `by` names: `resident` takes only a resident cycle's brokered
call in that checkout's workspace.

Anything else waits for its approval. `orbit act check '<line>' --cwd <dir>` shows what a line would match.
A failed run is an `act_failed` attention item.

The raise is refused, naming the act, when:

- the tool is not registered, is a read, or is `orbit.decision.answer`;
- the input fails the tool's own validation, or carries a field it does not take;
- a task the input names is not in this workspace's store;
- an `orbit.task.update` returning a `blocked`/`review` task to `backlog` is
  refused by its held delivery (e.g. an unauthenticated published candidate or
  a forge-held run);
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

Read Orbit’s effect, undo and quoted Why in the card or `orbit decision show
<id>`. Open **Exact call and instructions** for the input and digest. Commands
and unpreviewed calls stay open.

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

For the operator's own answer, the host also checks whether each call can still
be made as approved: a tool no longer admits it, changed script bytes or grant,
a checkout not at `at_head`, a gone directory, or an `env` name that left
`acts.env_pass`. If one cannot, the answer is refused the same way before it is
recorded, and the request stays open.

Council-approved and pre-approved answers use their own admission entries
instead of this call check. If their bindings still match, Orbit records the
answer; a call that then cannot run is recorded as a failed act row.

An accepted answer is final at once. Orbit calls each tool once, in order, as
the operator, stopping at the first refusal. `resolution.act_apply.rows`
holds one row per act:

| `state` | Meaning |
|---|---|
| `pending` | Not called yet |
| `applied` | The tool accepted the call |
| `failed` | The tool refused it; `code` and `message` are the tool's own |
| `not_run` | An earlier act did not apply |
| `pending` with `run_id` | A `script` or `free_form` act's run started and has not ended |
| `unknown` | The process making the calls ended first. Read the target before raising again |

A `script` act's row gains `run_id` at the press. When the run ends it reads
`applied` with the script's JSON `output`, or `failed` with the script step's
code — e.g. `grant_stale` when bytes changed after admission; then nothing ran.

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
