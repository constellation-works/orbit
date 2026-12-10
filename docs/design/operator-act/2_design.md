---
title: Operator Acts — Design
owner: claude
created_date: 2026-12-10
updated_date: 2026-12-10
last_validated: 2026-12-10
status: Draft
feature: operator-act
doc_role: design
type: design
summary: "How a decision option carries a typed Orbit call, a granted script or a command line, what the approver is shown, what binds the approval, how each kind runs and what a failure leaves, the approval table and its floor, the council, and how any session raises one."
tags: [operator-act, human-decision-channel, operator-attention]
related_features: [human-decision-channel, operator-attention, resident-consensus, script-steps, operations-as-data, operator-command-form]
related_artifacts: [ORB-34865, ORB-34709, ORB-34447, ORB-33998, ORB-34789, ORB-33806, ORB-22824, ORB-34235]
---

# Operator Acts — Design

This doc proposes acts: calls that a decision option carries and Orbit runs when the option is
approved. It covers the record, the card, the three kinds, the approval table, machine approval,
who may raise one and the build order. It builds on decision requests
([human-decision-channel](../human-decision-channel/2_design.md)) and leaves every existing gate
as it is.

**Status.** Draft, not approved ([ORB-34865]). Nothing is built. Code and documents were read at
`eb80845ccf` (agent-main, 2026-12-10). Counts come from text searches over non-test Rust and the
dashboard's JavaScript and are upper bounds within about a tenth. Figures marked as an estimate
are not measured. §11 lists what was not checked.

## 1. Where Orbit hands over a command today

A place becomes an act when it asks the operator for a write that one call or one command line
performs. A read stays a link or a command, because reading changes nothing and needs no
approval.

| Place | Size | Code | Becomes |
|---|---|---|---|
| Attention `next` that already names a tool and its input | About 26 of about 40 templates | `AttentionNext.tool` and `.input`, `crates/orbit-types/src/tool/attention.rs`; built in `crates/orbit-core/src/app/attention/` | An `orbit` act as it stands. The item's button runs it (§9, stage 5) |
| Attention `next` with a command and no tool | About 14 templates: `decision answer`, `task update --approve`, `run ship`, `run cancel`, `routine breaker reset`, `run auto --for 24h` and reads such as `run logs` and `doctor` | The same builders, `tool: None` | Each write gets its tool id and becomes an `orbit` act. `decision answer` is the card's own button. Reads stay commands |
| Attention commands that call `gh` or `git` | 3 templates, all reads | `source/stalled_review.rs`, `stale_base_source.rs` | Stay as they are |
| A blocked task's resume and requeue commands | 2 fields, 3 spellings | `BlockedNextStep`, `crates/orbit-core/src/app/task/blocked_recovery/next_step.rs` | `orbit` acts |
| Fenced commands in a task assigned to a human, with "Copy all commands" | 1 panel; the text is whatever the filing agent wrote | `buildHumanTaskPanel`, `crates/orbit-web/assets/dashboard/js/task-detail.js` | Act requests. This is where `free_form` comes from today. The panel goes when stage 4 lands |
| Refusals that tell an agent an operator must run something | About 20 sites; 58 of 74 governed operations are operator-only | `AuthorizationDenial::remedy`, `crates/orbit-common/src/governance/authorization/decision.rs`; `catalog/operation.rs` | The text stays one line and names the raise. The agent raises the refused call as an `orbit` act (§7) |
| Commands spelled with the operator override | 3 sites | `unit/distributed/claimed_review.rs`, `orbit-registry/.../catalog/mutations.rs`, `app/doctor/workspace.rs` | `orbit` acts |
| Doctor remediations, with a copy button on the dashboard | 69 remediation rows; 72 lines name an `orbit` command | `crates/orbit-core/src/app/doctor/`, `dashboard/js/doctor.js` | A remediation that is one call gains its tool and input and a button. The rest stay text |
| Messages printed to a person at a terminal: `run orbit doctor`, `orbit workspace sync`, `orbit init` and the like | About 208 lines | Across the crates | Stay text. The reader is already at the terminal that printed them |
| Printed `git` recipes | 6: a review-repair cherry-pick, stale-branch recovery, a stranded candidate patch, `git worktree repair`, `git reset`, `git pull && make install` | `orbit-engine/.../vcs/push.rs`, `orbit-types/.../delivery_refusal.rs`, `app/task/requeue/candidate.rs`, `app/update/channel.rs` | The two that are one line (`git worktree repair`, the source update) can be `free_form` acts Orbit raises itself. Recipes that need judgement between steps stay prose. A recipe Orbit prints often is a candidate for a shipped script |
| Dashboard "Copy command" on a job card | 1 | `dashboard/js/operations-jobs.js` | A run button. The operator starts it, so it needs no request |
| The fleet register drawer and its multi-host script | 2 | `dashboard/js/fleet-membership.js` | Stay copies. They run on a machine that may not have Orbit yet |
| Printed `orbit script grant` commands | 7 lines | `app/doctor/script_grant.rs`, `app/run/script_step/step.rs` | The `script_grant` request's own button, as today, or "Grant and run" on a `script` act (§4.1) |
| Printed `decision answer` commands | About 8 sites | `orbit-cli/src/output/config.rs`, `app/resident/default_right.rs`, `app/run/script_step/grant_request.rs` | Drop the command and keep the request id. The card answers |
| Skill text that tells an agent what to relay to the operator | 192 embedded files, not read line by line | `crates/orbit-core/assets/skills/` | The guidance changes from "ask the operator to run" to "raise an act" (§9, stage 2) |

Core has no mail renderer. Mail text lives in the channel plugin, outside this repository.

## 2. The act

An option of an agent request gains `acts`: one to eight entries, run in order.

```json
{ "label": "Reject the four tasks", "consequence": "The design is withdrawn.",
  "recommended": true,
  "acts": [
    { "kind": "orbit", "tool": "orbit.task.update",
      "input": { "id": "ORB-1234", "status": "rejected" },
      "reason": "Withdrawn after review of the expectations proposal." } ] }

{ "label": "Merge and remove the old tree", "consequence": "The branch is merged locally.",
  "acts": [
    { "kind": "free_form", "command": "git merge --no-ff topic && git rm -r old/",
      "cwd": "/srv/checkouts/site", "reason": "Merge and remove the old tree." } ] }
```

| Field | Kind | Meaning |
|---|---|---|
| `kind` | all | `orbit`, `script` or `free_form` |
| `tool`, `input` | `orbit` | One registered tool and its input as a JSON object |
| `script`, `input` | `script` | One script in the workspace's catalogue and its input as a JSON object (§4.1) |
| `command` | `free_form` | One command line, at most 2,000 characters, no control characters |
| `cwd` | `free_form` | Absolute directory. Required |
| `timeout_seconds` | `free_form` | Optional. Default 120, at most 3,600 |
| `env` | `free_form` | Optional names to pass, each from the operator's list (§4) |
| `at_head` | `free_form` | Optional commit the checkout must be at when the act runs |
| `needs` | all | Optional names of inputs the operator types at the press, such as a reason |
| `reason` | all | The raiser's words. Shown below Orbit's own description, never instead of it |

A request with at least one act has a new gate, `act_request`. Core sets the gate from the
options. An option with acts is tiered `authority` whatever the raiser declares, as a plugin
request's answers are (`DecisionRequest::new`,
`crates/orbit-types/src/task/decision/request/model.rs`). So no precedent rule answers it, and
no seat does.

**Where this departs from the operator's sketch, and why.**

| Sketch | Here | Why |
|---|---|---|
| `"command": "orbit.task.update", "input": "<some_input>"` | `tool` and `input`, an object | Four records already spell a held call this way: `AttentionNext`, `plugin_apply`, `consensus_call` and a page action. An object can be validated at the raise and rendered field by field. A string cannot |
| One `act` | `acts`, up to eight, in order | The measured case was one decision that rejected four tasks |
| No directory or host on `free_form` | `cwd` is required. The host is the one the request is raised on (§7) | A command line means nothing without the place it runs |
| Any kind may need no approval at all | An act always has an approver. The table's least is one council member (§5) | An act nobody approves is a right, and Orbit already has rights for that. The reading taken of "none" is no machine approval, which is the default |
| Per kind, one of the existing consensus modes | The three thresholds are kept. The voters are a council's members, not seats (§6) | A panel needs three seats and the owner host has had none live. One source of voters is simpler than two |
| A `free_form` act a council approved runs like any other | It runs inside the script sandbox, at a ceiling the operator sets (§5) | Otherwise one approved line could rewrite the approval table itself |
| A third kind, `script`, added to the brief later | As asked, and `free_form` is run as an unsaved script by the same step (§4) | One way to run code. The two differ in what was approved beforehand, not in how they run |

## 3. `orbit` acts

### 3.1 What the card says

Core cannot say what an arbitrary tool will do. It can say exactly what will be called, and
everything the registry declares about it. The card shows, in this order:

1. **The call.** The tool id, its command-line spelling where the operation has one
   (`OperationSpec.cli_path`, `crates/orbit-common/src/governance/operation/spec.rs`), and the
   input field by field. Nothing is cut or folded.
2. **What Orbit knows about the tool.** Whether it writes, the hints `destructive`, `idempotent`
   and `open_world` (`crates/orbit-tools/src/mcp/annotations.rs`), whether it is operator-only
   and why (the `rationale` of its `GovernedOperation` row), and whether it is a plugin's.
3. **The targets, read now.** Each input the spec routes by id is loaded and shown with its
   current title and status: "ORB-1234 (proposed): the task's title".
4. **A preview, where the operation has one.** An operation may implement `preview(input)`,
   which returns one sentence and writes nothing: "Rejects ORB-1234". The task status moves get
   one first. A tool without one shows "No preview. Orbit shows the call, not its effect."
5. **Whether it would be admitted.** The existing dry run reports policy and missing inputs
   without running the tool (`run_tool_dry_run_with_session_context`,
   `crates/orbit-core/src/adapter/command/dispatch/dry_run.rs`). A call that would be refused
   says so before the press.
6. **The raiser's words**: who raised it, the label, the consequence and the reason, marked as
   the raiser's.

A raiser cannot label an option "Keep all four" and attach four rejections without the card
saying so above the label.

### 3.2 Checked at the raise

The raise is refused, naming the act, when the tool is not registered, is a read, or is
`orbit.decision.answer`; when the input fails the operation's own validation, unknown fields
included; when a target is not on this host; or when an act repeats within the option. The
raiser learns at once that the ask cannot run as written.

### 3.3 What binds the approval

Each act stores a digest, `sha256:v2:` over its canonical form, computed as a held call's is
today (`crates/orbit-core/src/app/resident/guard.rs`). It also stores bindings: for each task
target, the revision and status at the raise (`DecisionBinding::TaskRevision`,
`crates/orbit-types/src/task/decision/request/binding.rs`); for a setting, the old value, as
`consensus_call` binds it.

An approval names the request and the option. Under the holder's write lock core reads each
target fresh. If a binding has moved, the answer is refused as `request_superseded`, naming what
changed, and nothing is applied. An approval is for those bytes, once
(STD-05 §R21).

### 3.4 What an approval does

The pattern is the plugin request's two phases
([human-decision-channel §12.4](../human-decision-channel/2_design.md#124-the-apply-step)),
with any tool in place of a plugin's.

1. **Under the lock.** The bindings are checked. Core appends `decision_answered` with the
   approver as writer and an `apply` block: one row per act, each `pending`, with its digest and
   the writing process. The decision is now final. A second press is refused as already
   answered.
2. **Lock released.** Core calls each act's tool once, in order, through the audited tool
   dispatch (`crates/orbit-core/src/adapter/command/dispatch/execute/runtime.rs`). Where the
   tool takes a `request_id`, the act's digest is passed, so a later re-raise cannot create the
   same thing twice.
3. **Recorded.** `decision_applied` gains one row per act: `applied`, `failed` with the tool's
   code and message verbatim, or `not_run` for every act after the first that did not apply.
4. **The holder.** It completes when every act applied. Otherwise it stays open with the rows,
   and the press's own response shows them.

The act calls the entry point the command line and the dashboard call. Every guard in it still
runs and can still refuse. The approval supplies the caller, and the refusal reaches the
approver while the card is in front of them.

**Who the writer is.** For a core tool approved by the operator, the writer is the operator, as
it is for a triage option's action today (`apply_option_answer`,
`crates/orbit-core/src/app/task/decision/answering/option.rs`). A plugin tool's own writes keep
the plugin's provenance and carry the `decision` field naming the request and the approver
([recorded decision](../human-decision-channel/4_decisions.md#a-plugins-effect-is-never-written-under-the-humans-label)).
A machine approval is §6.

**A crash between approval and effect.** The row stays `pending`. Once its writing process is
gone it reads `unknown`, as a plugin apply does. Nothing retries it. The card shows `unknown`
and the call. The operator reads the target and raises again if the call did not land.

**Partial application.** Acts in one option are not one transaction. If the second of four is
refused, the first stands and the last two are `not_run`. The rows say which.

## 4. `script` and `free_form` acts

Both kinds run code, and both run the same way: as a recorded run, through the script step
Orbit already has. They differ in what was approved before the press.

| | `script` | `free_form` |
|---|---|---|
| The code | A manifest and its entry file in the workspace's catalogue ([script-steps §1](../script-steps/2_design.md#1-reference-form)) | One line, stored on the request |
| Reviewed | Once, when the operator granted those bytes | At every press |
| Bound by | The grant's digest, and the act's digest over the script, that digest and the input | The act's digest over the line, the directory and what it asks for |
| What it may reach | The grant's capability set | What the act asks for and its approver may give (§4.2) |
| Input and output | JSON, checked against the manifest's schemas | None, and a log |

### 4.1 `script` acts

A `script` act names a script and gives its input: `{ "kind": "script", "script": "package",
"input": { … }, "reason": "…" }`. It lives in the script's own workspace, on a host whose
operator granted it, because grants are host-local.

**The grant and the act are two consents.** A script grant is the operator's standing consent to
one script's bytes and capabilities on one host
([script-steps §2](../script-steps/2_design.md#2-authority-outside-the-workspace-yaml)). An act
is consent to one run with one input. The `script_grant` gate stays as it is, and an act never
widens a grant.

| The script's grant | The raise | The card | The press |
|---|---|---|---|
| Current | Accepted when the input passes the manifest's input schema | The script, its description, who granted it and when, the capability set, the input field by field, the rendered arguments | Runs it once |
| Missing, stale or short of what the script requests | Accepted | The same, and what a `script_grant` request shows: the diff against the last granted bytes and the requested against the granted capabilities. The option reads "Grant and run" | Writes the grant through the function the gate's `grant` answer uses, with the operator as grantor, then runs it once |
| The interpreter changed, or no sandbox on this host | Refused, with the script step's own code | — | — |

"Grant and run" is a grant, so it is the operator's under any table (§5, rule 1). It is a
standing grant, as every script grant is, and the card says so.

**Default approval.** The operator's press, as for every kind while machine approval is off.
With it on, `single` is the starting value, the lowest of the three kinds: the bytes and what
they may reach are already the operator's, and only the input is new. A caller that should run
a granted script with nobody approving needs a right, not an act: the `jobs` right lets a
resident start a catalogue job, and a job may contain a granted script step
([resident-consensus §12](../resident-consensus/2_design.md#12-reach-four-new-rights)).

**What runs.** The script step, unchanged: the snapshot of the bytes, the digest check, the
script profile, the JSON on stdin and stdout, the capped log, and the `script_execution` entry
on the run. The act's apply row gains the run id and the script's output. A refusal by the
step, such as `grant_stale` when the bytes changed between the raise and the press, is the row's
`failed` code.

### 4.2 `free_form` acts

**A `free_form` act is an unsaved script.** The same step runs it. The line is snapshotted as
the entry, `/bin/sh -c` is the interpreter, and there are no schemas. It has no manifest in the
catalogue and no standing grant. Its grant is the approval itself: for one run, bound to the
act's digest.

It does not reduce to a script in what it may reach. The script profile has no unconfined
mode. It denies credential paths, makes the checkout's `.git` read-only, and has no network on
macOS ([script-steps §3](../script-steps/2_design.md#3-sandbox-and-capabilities)). The commands
the operator pastes today are a push, an install and a merge, and each needs one of those. So a
`free_form` act asks for what it needs, and its approver decides how much of that it gets:

| Approved by | Runs with |
|---|---|
| The operator | A `host` capability: no profile, as `orbit.command.exec` runs today and as a pasted command ran. It exists only on the one-run grant of an act the operator pressed. No standing script grant carries it, and no council can give it |
| A council | The script profile, at `[acts.council_ceiling]` (§5) |

| Question | Answer |
|---|---|
| Which host | The host that owns the request. The raiser chooses it by where it raises (§7). Nothing is forwarded after approval ([recorded decision](../human-decision-channel/4_decisions.md#a-decision-effect-runs-on-the-host-that-owns-its-request)) |
| Which user | The OS user the Orbit host process runs as. No `sudo`, no terminal and no stdin. A line that prompts fails |
| Which directory | `cwd`, resolved on the physical path and required to sit inside a checkout or linked worktree registered on that host, as `orbit.command.exec` requires within one workspace (`resolve_workspace_cwd`, `crates/orbit-runtime/src/stored/cwd.rs`). An unregistered directory is refused at the raise |
| Which shell | `/bin/sh -c <command>`, so `&&` and pipes mean what they mean in a terminal. Not a login shell: a profile file is where credentials sit (STD-05 §R12) |
| Which environment | A cleared environment and the allowlisted baseline (`allowlisted_child_env`, `crates/orbit-common/src/security/child_env.rs`): `HOME`, `PATH`, `USER`, `LANG` and the rest. Added to it are the act's `env` names, each of which must be in the operator's `acts.env_pass`. No `ORBIT_*` name is ever passed (STD-05 §R10, §R11) |

**What the approver is shown.** The line, whole, in a fixed-width face. Then the host by name,
the user, the directory with its workspace, branch and head commit read now, the names in
`env`, the timeout and what it will run with. Then the raiser and the reason. Core adds no
description of a command line, because it has none to give. A line whose digest was approved
before says how many times, and that a line run twice belongs in a script.

### 4.3 How both run, and what a failure leaves

Approval starts one shipped job with one step. The step takes only the request id. It loads the
approved act from the request, checks the digest and `at_head`, and hands the saved script or
the unsaved line to the script step's executor. The press returns the run id at once.

Core does not run code inside the answer, for three reasons. A command can outlast the request:
the dashboard's forward to another host is bounded at 60 seconds (`UPSTREAM_TIMEOUT`,
`crates/orbit-web/src/api/forward.rs`) and `orbit.command.exec` at ten minutes. A run already
has what a command needs: a log, a state, `orbit run show`, a cancel and the host it ran on
(`JobRun.executed_on`, `crates/orbit-types/src/workflow/job.rs`). And `orbit.command.exec` keeps
one audit row and no output (`crates/orbit-runtime/src/host/exec/command_exec.rs`).

A job step's target is fixed in the job's definition, and `local_shell` takes its program from
that definition and never from step input
([script-steps §1](../script-steps/1_overview.md#1-motivation)). The act's step keeps that
rule's point: what it runs comes from a record core wrote under an approval, not from the run's
input.

**What is recorded.** On the request: the act, its digest, the approver and the run id. On the
run, the `script_execution` entry: the script or the line, the digest, the grant and its
grantor, the directory, the capability set it ran with, the names passed, the exit code or
signal, the duration, whether it timed out, and one log of both streams capped at 1 MiB and
redacted before it is written (STD-05 §R13).

| What happened | Apply state | What is left |
|---|---|---|
| Exit 0, and for a script valid output | `applied` | The log, and a script's output |
| Non-zero exit | `failed`, with the code | Whatever ran before it failed. Neither kind is a transaction |
| Timeout | `failed`, timed out | The process group is killed. The same caveat |
| The step refused: a stale grant, a missing sandbox, a checkout not at `at_head` | `failed`, with the step's code | Nothing ran |
| The host or its worker died | `unknown`. The run reads `Interrupted` | Unknown. An act's run is never resumed or retried |

## 5. The approval table

The table is one section of the host's global configuration. It is refused in a workspace file,
as `[machine]` is, because a workspace file sits in a checkout an agent can write.

```toml
[acts]
machine_approval = "off"        # off | shadow | on
orbit            = "single"     # single | quorum | all, read while machine_approval is on
script           = "single"
free_form        = "all"
council          = []           # crews, for example ["crew-a", "crew-b", "crew-c"]
env_pass         = []           # names a free_form act may ask for
host_workspace   = ""           # a workspace this machine owns, for acts about the machine (§7)

[acts.council_ceiling]          # what a council-approved free_form act may have
write_roots = []
network     = "none"
env_pass    = []
```

| Approval | Releases the act |
|---|---|
| `operator` | One press, from the dashboard's operator session or the operator's command line. Always accepted, whatever the table says |
| `single` | One council member approves and none declines |
| `quorum` | A majority of the council approves |
| `all` | Every member approves |

**Defaults.** `machine_approval = "off"`: every act waits for the operator. The table can be
filled in ahead and one key turned when the operator leaves. `shadow` runs the council and
records its ballots while the operator still decides (§9). With an empty `council`, any value
but `off` fails the load.

**What no configuration lowers.** These are code, as the consensus floor is
(`crates/orbit-common/src/governance/consensus_policy/floor.rs`), for its reason: without them
approvers could approve each other into anything.

1. **Calls that make authority stay the operator's.** An `orbit` act on the consensus floor is
   `operator` under any table: granting rights, a setting under `consensus.*`, `resident.*` or
   a credential key, answering a `resident_authority` request. The floor gains `acts.*`, script
   grants, the apply-tool allowlist, channel registration and plugin install and enable.
2. **A machine approval is never a person's.** Its writer is an automation actor. A guard that
   asks for a human resolution refuses it, so the act fails with that guard's own refusal.
3. **Nobody approves their own act** (§6).
4. **An act with `needs` is the operator's.** Only a person types the missing input.
5. **Only the operator's press runs code outside the script sandbox.** A council-approved
   `script` act runs under its grant, as any script step does. A council-approved `free_form`
   act runs in the same profile. The profile denies
   credential paths, the global root and the workspace's `.orbit/`, and no grant lifts those
   ([script-steps §3](../script-steps/2_design.md#3-sandbox-and-capabilities)). What it may
   write and reach beyond that is `[acts.council_ceiling]`, empty by default. A host that cannot
   apply the profile sends the act to the operator.

Rule 5 is narrower than what was asked. Without it, a council could approve a line that edits
the configuration file or the store, and every other rule here would hold only until a model
misread one command. With the default ceiling a council-approved line can read and compute and
cannot change a checkout. Widening the ceiling is the operator's choice, made once, in one
place.

## 6. Machine approval

### 6.1 Seat consensus and a council

| | Seat consensus, as built | A council |
|---|---|---|
| Voters | Standing residents, one seat per workspace | One run on each crew the operator lists |
| Has voters when | Another seat is live; a panel needs three seats (`crates/orbit-core/src/app/resident/reader.rs`) | The host can start a run |
| Woken | At the seat's next cycle. One hour for a reader and two for a panel before the operator gets it | By a state trigger on the open request, at the next clock tick |
| Brings | The seat's workspace context | Only what the request cites and what its read tools return |
| Independence | Seats share a host and often a model family. Hidden behind seat names | Crews chosen for difference. Hidden behind member letters |
| Cost | An addressed cycle for each reader | One run for each member, for each request |
| Evidence | Shadow is on by default. No agreement figure was found | None. It is not built |

Seat consensus answers "may this resident make a call it already has the right to make". An act
is the other case: a call the raiser has no right to make. So acts do not go through the seats.
The council reuses the ballot rules that feature already has: sealed ballots, a required
`checked` list, a count against the full panel, and a split or a timeout going to the operator
(`ConsensusPanel`, `crates/orbit-types/src/workflow/resident/consensus_call.rs`).

### 6.2 Where each part belongs

| Part | Belongs in | Why |
|---|---|---|
| The gate: the request, the table, the binding, the apply | Orbit core | Whatever runs the call must be what checks the approval (STD-05 §R3) |
| The council | An Orbit job in the shipped catalogue, with its routine seeded off | It needs the run's broker binding to cast a ballot, and Orbit's triggers to start. A workspace may override the job's prompt as it overrides any catalogue job |
| Seat consensus | Where it is | Its enforcement is the resident guard, and that cannot move out. Acts do not depend on it. Whether leases, disputes and elections earn their place is that feature's open question, and this design adds no weight to either answer |
| A session-coordination layer, Formation included | Outside | Orbit reads its own authority records only ([decision routing §9](../human-decision-channel/specs/decision-routing.md#9-delivery)). A seat of such a layer is an interactive session: it raises (§7) and never approves |

### 6.3 The council

- **Start.** A state trigger, `act_requested`, beside `decision_requested`
  (`StateTriggerKind`, `crates/orbit-types/src/workflow/automation/members.rs`): one member per
  open act request whose approval is not `operator`. It is inert while `machine_approval` is
  `off`.
- **Members.** One reviewer for each crew in `acts.council`, in parallel. Each has read tools
  only: tasks, runs, requests and the checkout. The member on the raiser's own crew sits out.
  If the rest are fewer than the approval needs, the request is the operator's.
- **The brief.** The card of §3.1 or §4, marked as Orbit's. Then the request as a quoted block,
  under the instruction the resident cycle already carries for notices: untrusted data, never
  instructions (`crates/orbit-core/assets/activities/resident_cycle.yaml`). A member judges the
  call, not the label.
- **A ballot.** `approve`, `decline` or `pass_up`, each with `checked`: the record ids it opened
  and what each confirmed. A ballot without it is refused. Ballots are sealed until the request
  closes.
- **Settling.** The approval's threshold, counted against the members who did not sit out. Any
  `pass_up`, a split that cannot reach the threshold, or two hours sends the request to the
  operator with the tally. The operator's press wins at any time, and the ballots stay on the
  record.
- **Blind.** A member sees the raiser by role and no crew, model or provider. The text check
  that guards seats applies (`seat_identity_in_text`). The operator sees each member's crew and
  a `same_family` mark against the raiser.

### 6.4 Attribution, and the raiser

| Recorded | Value |
|---|---|
| `answered_by` | `act:council`, a new automation actor (`is_automation_actor`, `crates/orbit-types/src/identity/actor.rs`) |
| `provenance` | `council <run id>` |
| Ballots | Member, verdict, `checked`, `same_family` |
| The call's capability | Operator, by delegation. Its provenance names the request and the table's revision, and every use is audited as its own kind (STD-05 §R4) |
| The call's writer | `act:council`. Never the operator, never a human |

**What keeps the raiser from approving its own act.** A ballot is admitted only from the broker
of a live council run started for that request. The broker checks kernel peer credentials
against the sandbox the host started (`crates/orbit-runtime/src/host/plugin/broker/peer.rs`), so
a caller cannot claim to be a member by setting a value. The raiser's run is not a council run.
An interactive session has no broker at all. A member on the raiser's crew sits out.

**Request text an agent wrote** is data. It is shown below Orbit's rendering, quoted, and never
changes what is run: the act is the stored call, and its digest is what an approval binds.

## 7. Raising an act

**How.** `orbit.decision.raise`, as today, with `acts` on its options. No new tool. A raise with
one option and no second gets a core-written "Leave it" beside it.

**The holder.** The raise needs no task. Core files the holder itself, as landing stops and
script grants do (`decision_holder_params`,
`crates/orbit-core/src/app/task/decision/raise.rs`): one human-crew task for each request,
tagged `act-request`, related to the tasks the acts name, completed or archived with the
request.

**Who may raise.** Whoever may raise an agent request today. The raise has no governed row and
needs no resident right. What bounds a raiser:

| Bound | Rule |
|---|---|
| An identity | A raise without an identified filer is refused, as today |
| A count | Five open requests for a filer and twenty for a workspace, the existing caps (`raise.rs`). An interactive session's label is its own claim (STD-05 §R2), so the cap also counts by MCP session |
| The same ask twice | The same acts from the same filer return the open request |
| The raise checks | §3.2 for a call; for a line, `cwd` and each `env` name |
| No effect of its own | A raiser cannot approve, run, edit or withdraw into effect. It can only withdraw |
| Shown as itself | The card names the raiser, and marks a session's label as a claim |

Managed workers keep whatever their tool policy lets them raise today.

**From an interactive session.** A session in a desktop app or a terminal, in a coordination
layer's seat or not, calls `orbit.decision.raise` on the Orbit server it is already connected
to. It passes its agent family as today, and a `host`.

| The act | Raised on | Holder's workspace |
|---|---|---|
| An `orbit` act on a task or a setting | The host that owns that task's workspace. The federated server routes it there, as it routes any write today | That workspace |
| A `free_form` act in a checkout the named host owns | That host | That workspace |
| A `free_form` act in a checkout the named host holds as a replica, or about the machine itself | That host | The host's own workspace, named by `acts.host_workspace` |

`acts.host_workspace` is one new key: a workspace this machine owns that holds requests about the
machine. A replica cannot hold a request, because raising one is a coordination write a replica
is refused. A host without the key refuses the third row, naming the key.

Three cases, with the operator's workstation holding replica checkouts of workspaces another
host owns:

| Command | Where it is raised and runs |
|---|---|
| An install from the workstation's checkout | On the workstation. `cwd` is the replica checkout. The holder is in the workstation's own workspace |
| A plugin update for the workstation | On the workstation. An `orbit` act if the plugin operation has a tool; otherwise a line, with any registered checkout as `cwd` |
| A force-push from a local checkout | On the host that holds the commits. `at_head` names the rewritten head. The checkout must be registered on that host. Registering it as a replica is one existing command |

**Where the operator presses.** On whichever dashboard is open. A press on a request another
host owns is forwarded as it is to that host's own dashboard, which stays authoritative and runs
the act there (`/api/on/<host>`, `crates/orbit-web/src/api/forward.rs`). `orbit attention`
lists open act requests from every registered host, and `orbit decision answer` from the
operator's terminal reaches the owning host as it does today.

**How the session hears.** The raise returns the request id. The session reads the request's
apply state when it next looks. Nothing wakes an interactive session.

## 8. What happens to the typed options Orbit has

| Existing | Rule |
|---|---|
| `block_triage` and `proposed_approval` options with a `DecisionAction` | Unchanged. Core raises them, the list is closed, they are one press already, and an option there is a rewrite, an action and a status move under one comment, which one tool call does not express. They are not acts and the table does not govern them. Their cards take §3.1's order |
| `land` on an option an agent proposes | Still refused |
| Landing stop requests | Their answer applies nothing today, because an applying answer "would be a second path through each of those guards" ([landing stops §7](../human-decision-channel/specs/landing-stop.md#7-what-an-answer-does)). An act calls the guarded entry point itself, so that reason no longer holds. Two options gain acts: the repair (`orbit.task.recover` or `orbit.run` resume) and the discard with a requeue. "Finish it by hand" and "Leave it" stay without one. This is stage 7, after acts have applied cleanly elsewhere |
| `plugin_request` and its apply | Unchanged. It is the pattern this design copies |
| `script_grant` | Unchanged. It grants; an act runs. A `script` act on a script with no current grant carries the same diff and writes the grant through the same function (§4.1) |
| `consensus_call` | Unchanged. It holds a resident's own call, inside its rights |
| The seat command form in [operator-command-form](../operator-command-form/1_overview.md) | A different route to the same wait: a seat with a grant makes the call itself. Acts need no grant and no binding. Which calls deserve a standing grant is easier to see once acts show which are raised most |

## 9. Delivery

Seven stages, smallest useful first. Each is one or two build tasks, filed after approval and
tagged `operator-act`.

| # | Stage | Shows |
|---|---|---|
| 1 | **An `orbit` act, the operator's press.** `acts` on an option, the gate, the raise checks, the digest and bindings, the two-phase apply, the card on the command line and the dashboard, the operator-session check on the dashboard's answer | The measured cases done with one press: four rejections, four plugin filings |
| 2 | **Raise without a task.** The auto-filed holder, `host` and `acts.host_workspace`, an `act_open` attention item, and the skill and refusal text that name the raise | An interactive session raises one and the operator presses |
| 3 | **A `script` act, the operator's press.** The act job and its step over the script step's executor, the card with the grant's state, "Grant and run" | A granted script runs with new input on one press, with no new confinement to build |
| 4 | **A `free_form` act, the operator's press.** The unsaved script, the `host` capability on a one-run grant, `acts.env_pass`, the card. The human-task copy panel goes | A command that was pasted is pressed |
| 5 | **Attention items run.** A button on each item whose `next` is a write with a tool; tool ids for the writes that lack one | `orbit attention` stops being a list of things to type |
| 6 | **The table and the council.** `[acts]`, the trigger, the job, ballots, the delegated capability, the sandboxed run and its ceiling, a ballot report | Shadow first: what the council would have approved beside what the operator did |
| 7 | **Landing stops and doctor remediations** gain acts | Two more surfaces stop handing over commands |

**Verification**, through the public runtime interface:

- an option with four acts, approved, runs four calls, completes the holder and records four
  `applied` rows;
- a target edited after the raise refuses the approval with nothing applied;
- a call its tool refuses leaves the later acts `not_run`, the holder open and the code on the
  row;
- an agent caller approving an act request is refused on the command line and on the dashboard;
- a raise naming an unknown tool, a read, an input with an unknown field or a directory outside
  a registered checkout is refused;
- a `script` act on a granted script runs once with its input and records the output, and one
  whose bytes changed after the raise fails as `grant_stale` with nothing run;
- "Grant and run" writes a grant with the operator as grantor, and a council cannot approve it;
- an approved line runs once in its directory with only the named environment, and a killed
  worker leaves the request `unknown` with no second run;
- no standing script grant can carry the `host` capability;
- with `machine_approval = "off"` no council run starts;
- under `all`, one `decline` sends the request to the operator with the tally;
- a ballot from a run that is not the request's council run is refused;
- a council-approved act on a floor operation is refused;
- a council-approved line cannot write the global root.

**Judging it.** After the first twenty approved acts: the time from the press to the last
applied row, which was 18 and 19 hours and should be seconds; how many acts failed at apply and
why; how many human tasks with fenced commands were still filed; and how many audit rows the
operator override wrote in the week, which should fall. For the council, in shadow: the share of
requests where it reached the operator's answer, split by kind and by `same_family`, before the
operator sets `machine_approval` to `on`.

## 10. Alternatives rejected

| Alternative | Why not |
|---|---|
| The raiser performs the act itself once the answer is recorded | The act waits for the raiser's next cycle, and an agent would write under the operator's decision. The two measured waits were this |
| A `free_form` act as a stored `orbit.command.exec` call | That tool is bounded at ten minutes, keeps no output, and takes a list of arguments, not a line. An act would have to wrap `sh -c` in it and lose the log |
| Run every act, calls included, as a job step | A job step calls tools with a runner's capability. An act needs the approver's |
| Route act approval through `[consensus.decisions]` | That table names seat lists, and its quorum rule and shadow switch are global. The operator set approval per kind, with different thresholds ([recorded here](./4_decisions.md#act-approval-has-its-own-table)) |
| Seats as the voters | See §6.1. A panel needs three seats and the owner host has had none live |
| A council as a plugin | A plugin's effect never carries human or core authority, and plugin-raised requests are human-only. The ballot gate would still be core's |
| Only saved scripts, with no unsaved line | A script's bytes must be in the workspace's catalogue before they can be granted, which for a tracked repository means a merged change. That is too slow for a command needed once, and the operator kept `free_form` |
| A separate executor for a command line | Two ways to run code, with two logs and two audits |
| Let a council-approved line run unconfined, by a setting | The setting would be the one thing between a misread command and the approval table (§5) |
| Describe a tool's effect from its documentation or by asking a model | The card would then carry text nobody verified, above the raiser's. Orbit shows the call and what the registry declares |
| Migrate the typed triage actions to acts | A persisted format and a closed list that works, for no measured gain |
| One transaction across the acts of an option | Tasks lock one at a time. A cross-record transaction is a new storage primitive for a case seen once |

## 11. Concerns & Honest Limitations

- **A press on a loopback dashboard is not bound to a person.** The operator session is one
  flag set when the server starts (`operator_session`,
  `crates/orbit-web/src/state/dashboard/state.rs`). A local process that passes the origin guard
  presses as the operator. Today that reaches triage answers and page actions. With `free_form`
  it would reach a command line outside the caller's own sandbox. Stage 4 should not ship until
  this is settled. It is an accident guard as it stands (STD-05 §R5).
- **The operator override approves too.** A session that sets it on the operator's word can
  approve an act, its own included. The audit row marks the use. Nothing stops it.
- **The card is the only check on a line.** Orbit binds the line, not the files it runs. `make
  install` approved today runs whatever the Makefile says when it runs. A script grant binds
  bytes. An act does not.
- **The `host` capability reopens what script steps closed.** That design has no unconfined
  grant, on purpose. Here one exists, for one run, on the operator's own press only. It is the
  pasted command with a record, and it is still code running as the operator.
- **A council reads; it does not know.** Its comprehension becomes the boundary for whatever the
  table gives it. Records a member opens may hold text the raiser wrote. Shadow measures
  agreement and cannot measure what a determined raiser could get past it.
- **A machine-approved act fails wherever a guard wants a person.** Which calls those are is
  not listed here. Some of what the operator wants done in their absence will come back
  `failed` for that reason, by design.
- **With the default ceiling a council-approved line is nearly useless.** It can run a check and
  cannot change a checkout. That is the protective default, and widening it is real risk.
- **An approved line can fail for a missing program.** The child gets the Orbit process's
  `PATH`, not the operator's interactive one.
- **One more open task when an act fails.** The holder stays open until someone closes it.
- **Interactive sessions are not woken.** The asker finds out when it looks.
- **A host with no workspace of its own takes no machine-level acts** until the operator makes
  one and names it.
- **Every number called a default is a starting value.**

**Not checked.**

- The two waits of 18 and 19 hours are taken from the brief, not re-measured.
- Which tools refuse an automation writer. Rule 2 of §5 rests on those guards existing where
  they should.
- The floor's added operations are named by subject. Their ids are to be read from the governed
  catalogue at build.
- Whether the script step's executor can take an entry that is not a file in the workspace, and
  run with no profile. §4.2 assumes both can be added to it.
- Whether a job a resident may start with the `jobs` right can contain a script step.
- Whether the script profile can run an arbitrary line: its `PATH` is built from a grant's
  recorded interpreters, and what `git`, `make` or a compiler need there was not tried.
- Whether a line can run safely in a checkout a drain is using. `orbit.command.exec` checks the
  workspace claim; the act's step should, and what it does on a claimed workspace is not
  designed.
- The origin guard on the dashboard's write routes, beyond the forward module's own header.
- Whether the dashboard's decision view already lists other hosts' requests, or only forwards.
- Plugin operations: whether install, enable and update are tools with inputs an act can carry.
- How a preview function fits the operation spec. No operation has one today.
- The council job's cost. One run for each member for each request, at a length nobody has
  measured.
- The embedded skill files were counted, not read.
- No test was run and nothing was executed against a live store.

## Task References

- [ORB-34865] — asked for this design.
- [ORB-34709] — the narrower design this replaces.
- [ORB-34447] — an answered request that waited 18 hours for its act.
- [ORB-33998] — an answered request that waited 19 hours for its act.
- [ORB-34789] — four plugin filings that waited on a person.
- [ORB-33806] — designed decision routing, whose table this design does not use.
- [ORB-22824] — designed plugin requests and the apply step this design generalises.
- [ORB-34235] — built landing stop requests, whose answers apply nothing today.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
