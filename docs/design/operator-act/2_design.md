---
title: Operator Acts — Design
owner: claude
created_date: 2026-12-10
updated_date: 2026-12-30
last_validated: 2026-12-13
status: Accepted
feature: operator-act
doc_role: design
type: design
summary: "How a decision option carries a typed Orbit call, a granted script or a command line, what the approver is shown, what binds the approval, how each kind runs and what a failure leaves, who approves each act and the floor under that, the council, and how any session raises one."
tags: [operator-act, human-decision-channel, operator-attention]
related_features: [human-decision-channel, operator-attention, script-steps, operations-as-data, operator-command-form]
related_artifacts: [ORB-34865, ORB-34709, ORB-34447, ORB-33998, ORB-34789, ORB-33806, ORB-22824, ORB-34235]
---

# Operator Acts — Design

This doc proposes acts: calls that a decision option carries and Orbit runs when the option is
approved. It covers the record, the card, the three kinds, who approves them, machine approval,
who may raise one and the build order. It builds on decision requests
([human-decision-channel](../human-decision-channel/2_design.md)) and leaves every existing gate
as it is.

**Status.** Accepted. The owner approved this design on 2026-12-10, recorded in the task record ([ORB-34865]). Stage 1 is built in core and on the command line ([ORB-34921]) and on the dashboard ([ORB-34926]), stage 2 is built ([ORB-34927] no-task raise and `acts.host_workspace` routing; [ORB-34928] `act_open` attention items, one-line act-raise refusals and embedded skill updates), stage 3's `script` acts are built ([ORB-34929]), stage 4's `free_form` acts are built in core, on the command line and on the dashboard ([ORB-34930], [ORB-34931]), stage 5's pre-approved lines are built: the list, its matcher and `orbit act check` ([ORB-34932]), and the settled raise and its run with no shell ([ORB-34933]), stage 7's approval table and floor ([ORB-34937]) and its council ([ORB-34938]) are built, stage 6's "why stuck" buttons are built ([ORB-34939]), and stage 8's Doctor page buttons are built ([ORB-34940]); §9 says what stands and where the build stops short of this text. Code and documents were read at
`eb80845ccf` (agent-main, 2026-12-10). Counts come from text searches over non-test Rust and the
dashboard's JavaScript and are upper bounds within about a tenth. Figures marked as an estimate
are not measured. §11 lists what was not checked.

## 1. Where Orbit hands over a command today

A place becomes an act when it asks the operator for a write that one call or one command line
performs. A read stays a link or a command, because reading changes nothing and needs no
approval.

| Place | Size | Code | Becomes |
|---|---|---|---|
| Attention `next` that already names a tool and its input | About 26 of about 40 templates | `AttentionNext.tool` and `.input`, `crates/orbit-types/src/tool/attention.rs`; built in `crates/orbit-core/src/app/attention/` | An `orbit` act as it stands. The item's button runs it (§9, stage 6) |
| Attention `next` with a command and no tool | About 14 templates: `decision answer`, `task update --approve`, `run ship`, `run cancel`, `routine breaker reset`, `run auto --for 24h` and reads such as `run logs` and `doctor` | The same builders, `tool: None` | Each write gets its tool id and becomes an `orbit` act. `decision answer` is the card's own button. Reads stay commands |
| Attention commands that call `gh` or `git` | 3 templates, all reads | `source/stalled_review.rs`, `stale_base_source.rs` | Stay as they are |
| A blocked task's resume and requeue commands | 2 fields, 3 spellings | `BlockedNextStep`, `crates/orbit-core/src/app/task/blocked_recovery/next_step.rs` | `orbit` acts |
| Fenced commands in a task assigned to a human, with "Copy all commands" | 1 panel; the text is whatever the filing agent wrote | `buildHumanTaskPanel`, `crates/orbit-web/assets/dashboard/js/task-detail.js` | Act requests. This is where `free_form` comes from today. The panel went when stage 4 landed ([ORB-34931]) |
| Refusals that tell an agent an operator must run something | About 20 sites; 58 of 74 governed operations are operator-only | `AuthorizationDenial::remedy`, `crates/orbit-common/src/governance/authorization/decision.rs`; `catalog/operation.rs` | The text stays one line and names the raise. The agent raises the refused call as an `orbit` act (§7) |
| Commands spelled with the operator override | 3 sites | `unit/distributed/claimed_review.rs`, `orbit-registry/.../catalog/mutations.rs`, `app/doctor/workspace.rs` | `orbit` acts |
| Doctor remediations, with a copy button on the dashboard | 69 remediation rows; 72 lines name an `orbit` command | `crates/orbit-core/src/app/doctor/`, `dashboard/js/doctor.js` | A remediation that is one call gains its tool and input and a button. The rest stay text |
| Messages printed to a person at a terminal: `run orbit doctor`, `orbit workspace sync`, `orbit init` and the like | About 208 lines | Across the crates | Stay text. The reader is already at the terminal that printed them |
| Printed `git` recipes | 6: a review-repair cherry-pick, stale-branch recovery, a stranded candidate patch, `git worktree repair`, `git reset`, `git pull && make install` | `orbit-engine/.../vcs/candidate/publication.rs`, `orbit-types/.../delivery_refusal.rs`, `app/task/requeue/candidate.rs`, `app/update/channel.rs` | The two that are one line (`git worktree repair`, the source update) can be `free_form` acts Orbit raises itself. Recipes that need judgement between steps stay prose. A recipe Orbit prints often is a candidate for a shipped script |
| Dashboard "Copy command" on a job card | 1 | `dashboard/js/operations-jobs.js` | A run button. The operator starts it, so it needs no request |
| The fleet register drawer and its multi-host script | 2 | `dashboard/js/fleet-membership.js` | Stay copies. They run on a machine that may not have Orbit yet |
| Printed `orbit script grant` commands | 7 lines | `app/doctor/script_grant.rs`, `app/run/pipeline/script_step/step.rs` | The `script_grant` request's own button, as today, or "Grant and run" on a `script` act (§4.1) |
| Printed `decision answer` commands | About 8 sites | `orbit-cli/src/output/config/payload.rs`, `app/resident/default_right.rs`, `app/run/pipeline/script_step/grant_request.rs` | Drop the command and keep the request id. The card answers |
| Skill text that tells an agent what to relay to the operator | 192 embedded files, not read line by line | `crates/orbit-core/assets/skills/` | The guidance changes from "ask the operator to run" to "raise an act" (§9, stage 2) |

Core has no mail renderer. Mail text lives in the channel plugin, outside this repository.

## 2. The act

An option of an agent request gains `acts`: one to eight entries, run in order.

```json
{ "label": "Reject the four tasks", "consequence": "The design is withdrawn.",
  "recommended": true,
  "acts": [
    { "kind": "orbit", "tool": "orbit.task.update",
      "input": { "id": "<task-id>", "status": "rejected" },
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
| `command` | `free_form` | One command line, at most 2,000 characters, no control characters and none that is invisible or reorders text |
| `cwd` | `free_form` | Absolute directory. Required |
| `timeout_seconds` | `free_form` | Optional. Default 120, at most 3,600 |
| `env` | `free_form` | Optional names to pass, each from the operator's list (§4) |
| `at_head` | `free_form` | Optional commit the checkout must be at when the act runs |
| `needs` | all | Optional names of inputs the operator types at the press, such as a reason |
| `reason` | all | The raiser's words. Shown below Orbit's own description, never instead of it |

A request with at least one act has a new gate, `act_request`. Core sets the gate from the
options. An option with acts is tiered `authority` whatever the raiser declares, as a plugin
request's answers are (`DecisionRequest::new`,
`crates/orbit-types/src/task/decision/request/model/request.rs`). So no precedent rule answers it, and
no seat does.

**Where this departs from the operator's sketch, and why.**

| Sketch | Here | Why |
|---|---|---|
| `"command": "orbit.task.update", "input": "<some_input>"` | `tool` and `input`, an object | Four records already spelled a held call this way: `AttentionNext`, `plugin_apply`, retired `consensus_call` ([ORB-38938]) and a page action. An object can be validated at the raise and rendered field by field. A string cannot |
| One `act` | `acts`, up to eight, in order | The measured case was one decision that rejected four tasks |
| No directory or host on `free_form` | `cwd` is required. The host is the one the request is raised on (§7) | A command line means nothing without the place it runs |
| Any kind may need no approval at all | An act always has an approver. The least is a council of one crew (§5) | An act nobody approves is a right, and Orbit already has rights for that. The reading taken of "none" is no machine approval, which is the default |
| Per kind, one of the former consensus modes | The kinds no longer differ: a council is unanimous for all three (§5). The voters are the act council's members (§6) | A single council of configured crews is simpler and works without live resident seats |
| A `free_form` act a council approved runs like any other | By default it runs inside the script sandbox, with the directories and names the operator lists. `decision.council.sandbox = false` turns that off (§5) | The protective default. Running such a line unconfined is the operator's opt-in |
| A list of pre-approved command lines, added to the brief after the pick | A list under `free_form`, matched as words and run with no shell (§5.1) | A text glob over a line a shell will read matches far more than it shows |
| A third kind, `script`, added to the brief later | As asked, and `free_form` is run as an unsaved script by the same step (§4) | One way to run code. The two differ in what was approved beforehand, not in how they run |

## 3. `orbit` acts

### 3.1 What the card says

The summary card starts with Orbit’s question, the requester, when they asked and,
while the request is open, when it expires. The requester is shown as claimed; a
name that is not a known agent family is quoted and cut at 40 characters with an
ellipsis. Its rows read **What happens**, **Task**, **Undo**, **Why** and
**Recorded as**. Orbit writes the effect and the undo guidance. Why is a short
quotation attributed to the raiser and marked as unchecked. **Recorded as** stands outside the fold on every card (folded or open): its first line shows the
asker’s full quoted question (`Question: “…”`), followed by each option the asker wrote with its
button label and full quoted option label and consequence (omitting Orbit’s own auto-added
`"Leave it"` option), sharing one unchecked-words attribution line with Why. Double quotation
marks, look-alike quote marks and consecutive single quotes are normalized to one single quote,
every run of whitespace collapses to one space, and hidden or text-reordering characters are
replaced the same way as task titles. A missing reason on an older request
leaves the rest of the card readable. The decision CLI shows the same facts in
the same order.

An operation can provide a preview of the target and effect without making a
write. A requeue that discards work says that it throws away saved work and
closes any open delivery pull request. A comment preview names the target task
and leaves the comment text in the call. A setting preview shows a non-sensitive
boolean, number, or declared choice when the observed old value matches. A
repair preview describes the published delivery recorded on the source run.
The repair checks whether the pull request is still open when approved.
Landing has no preview because the approval names the task only. Tag, crew
and dependency edits keep the full call open.

The dashboard may put the **Exact call and instructions** in a closed fold
when Orbit marks every call complete and the current checks admit them. A
status change that names its new value can fold. Edits with text or lists
stay open so the approver can read their full values. Delivery repair is
the sole exception for a text input. On 2026-12-30 the operator chose
“A, summary card”, with the diagnosis inside **Exact call and repair
instructions** and “Includes repair instructions.” visible under **Why**.
The repair sends the task back to review and has no authority to merge.
A named workspace or a publication from a different run keeps the call open.

The full account includes the tool, each input, its digest, the registry’s
declarations, the current targets, the dry run, and the raiser’s complete
instructions. The account stays open when a preview is incomplete or admission
would be refused.
A command line always appears whole above its summary rows. The CLI prints the
complete account after its summary.

The buttons name the act. An approval retains its confirmation and binds
the exact stored call. The raiser’s label can never supply the title, effect,
or an approval label.

### 3.2 Checked at the raise

The raise is refused, naming the act, when the tool is not registered, is a read, or is
`orbit.decision.answer`; when the input fails the operation's own validation, unknown fields
included; when a target is not on this host; when an act repeats within the option; or when an
`orbit.task.update` act returns a blocked or review task to the backlog that its delivery would
refuse, such as a run held on the forge. That refusal carries the route that keeps the candidate:
for a held forge observation, `orbit.run` action `resume`, with the dependencies the readmission
still waits on. The raiser learns at once that the ask cannot run as written.

### 3.3 What binds the approval

Each act stores a digest, `sha256:v2:` over its canonical form, computed as a held call's is
today (`crates/orbit-core/src/app/resident/guard/action.rs`). It also stores bindings: for each task
target, the revision and status at the raise (`DecisionBinding::TaskRevision`,
`crates/orbit-types/src/task/decision/request/binding.rs`); for a setting, the old value, as a
retired `consensus_call` bound it.

An approval names the request and the option. Under the holder's write lock core reads each
target fresh. If a binding has moved, the answer is refused as `request_superseded`, naming what
changed, and nothing is applied. A backlog return is judged again the same way, on the task as it
stands then, since no binding records what held it at the raise. A hold that arrived after the
raise supersedes the request before any act is called, so no earlier act applies alone. For the
operator's own answer, core also asks whether each call can still be made as approved, just before
the lock: the tool admits it, and a script's or line's card (§4) names no refusal. If one cannot,
the answer is refused the same way, with the reason, and the request stays open. An approval
is for those bytes, once (STD-05 §R21).

### 3.4 What an approval does

The pattern is the plugin request's two phases
([human-decision-channel §12.4](../human-decision-channel/2_design.md#124-the-apply-step)),
with any tool in place of a plugin's.

1. **Under the lock.** The bindings are checked. Core appends `decision_answered` with the
   approver as writer and an `apply` block: one row per act, each `pending`, with its digest and
   the writing process. The decision is now final. A second press is refused as already
   answered.
2. **Lock released.** Core calls each act's tool once, in order, through the audited tool
   dispatch (`crates/orbit-core/src/adapter/command/dispatch/execute/runtime.rs`), with each
   act's input exactly as approved. Nothing extra is passed as `request_id`: every tool that
   takes one today gives it another meaning, so injecting the act's digest would change the
   approved call or get it refused. A re-raise that would create the same thing twice is not
   stopped by the tool (decided in [ORB-35161], decision request `dr-3aafe5750def1464`,
   option 1).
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
standing grant, as every script grant is, and the card says so. The raise binds that offer
into the act digest. The card and the press both check whether the script still needs a
grant. If that answer changes, including through revocation or expiry, the operator's answer is
refused; a change after that check makes the act report `grant_changed`. It writes no grant and starts no run. Raise a new request to review the
current offer. Older requests retain their run-only digest and cannot write a grant.

**Approval.** The operator's press, or every member of the council while it is on, as for the
other kinds. The bytes and what they may reach are already the operator's, and only the input is
new. A caller that should run
a granted script with nobody approving needs a right, not an act: the `jobs` right lets a
resident start a catalogue job other than `store_gc_pipeline` (which goes through an `orbit`
act after [ORB-38938]), and a job may contain a granted script step
(formerly [resident-consensus §12](../_archived/resident-consensus/2_design.md#12-reach-four-new-rights)).

**What runs.** The script step, unchanged: the snapshot of the bytes, the digest check, the
script profile, the JSON on stdin and stdout, the capped log, and the `script_execution` entry
on the run. The act's apply row gains the run id and the script's output. A refusal by the
step, such as `grant_stale` when the bytes changed after the press was checked, is the row's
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
| The operator's press | A `host` capability: no profile, as `orbit.command.exec` runs today and as a pasted command ran. It is on the one-run grant of that act. No standing script grant carries it |
| A pre-approved entry (§5.1) | The same, and no shell |
| A council | The script profile, with what `[decision.council]` lists and no network. With `sandbox = false`, the same as the operator's press (§5) |

| Question | Answer |
|---|---|
| Which host | The host that owns the request. The raiser chooses it by where it raises (§7). Nothing is forwarded after approval ([recorded decision](../human-decision-channel/4_decisions.md#a-decision-effect-runs-on-the-host-that-owns-its-request)) |
| Which user | The OS user the Orbit host process runs as. No `sudo`, no terminal and no stdin. A line that prompts fails |
| Which directory | `cwd`, resolved on the physical path and required to sit inside a checkout or linked worktree registered on that host, as `orbit.command.exec` requires within one workspace (`resolve_workspace_cwd`, `crates/orbit-runtime/src/stored/cwd.rs`). An unregistered directory is refused at the raise |
| Which shell | `/bin/sh -c <command>`, so `&&` and pipes mean what they mean in a terminal. Not a login shell: a profile file is where credentials sit (STD-05 §R12) |
| Which environment | A cleared environment and the allowlisted baseline (`allowlisted_child_env`, `crates/orbit-common/src/security/child_env.rs`): `HOME`, `PATH`, `USER`, `LANG` and the rest. Added to it are the act's `env` names, each of which must be in the operator's `decision.env_pass`. No `ORBIT_*` name is ever passed (STD-05 §R10, §R11) |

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

## 5. Who approves an act

Every act waits for the operator's press unless he handed the approval on ahead of time. He can
do that in two ways: a standing act (§5.1), or the act council (§6). The settings are one
section of the host's global configuration. It is refused in a workspace file, as `[machine]`
is, because a workspace file sits in a checkout an agent can write.

```toml
[decision]
host_workspace = "ws_machine"   # a workspace this machine owns, for acts about the machine (§7)
env_pass       = []             # names a free_form act may ask for

[decision.council]
crews       = []                # for example ["crew-a", "crew-b"]; every one must approve
sandbox     = true              # false: a council-approved free_form act runs unconfined
write_roots = []                # what such a line may write in the sandbox
env_pass    = []                # names it may be passed there
```

| Approval | Releases the act |
|---|---|
| `operator` | One press, from the dashboard's operator session or the operator's command line. Always accepted |
| `all` | Every council member that sits approves |

**One rule for the council.** Each crew listed is one member, and all of them must agree. One
listed crew decides alone. There is no threshold to set.

**One switch.** The council is on while the workspace's `act-council` routine is enabled and
`crews` is not empty. `orbit decision council on` and `off` set the routine, as the operator
only, and `on` is refused while `crews` is empty. Nothing in the configuration turns it on. The
approval, the ballot and the trigger each read that one state (`HostCouncil`,
`crates/orbit-core/src/app/task/decision/approval.rs`), so they cannot disagree.

**Defaults.** The routine ships disabled, `crews` is empty and no standing act exists: every act
waits for the operator. The crews can be filled in ahead and the council turned on when he
leaves.

**No network.** A council-approved `free_form` act in the sandbox never has one
(`ScriptNetwork::None`), and no key gives it one.

**What no configuration lowers.** Rules 1 to 4 are code
(`crates/orbit-common/src/governance/floor.rs`): without them
approvers could approve each other into anything.

1. **A council releases only the `orbit` calls on a short list.** The list,
   `COUNCIL_RELEASES`, holds `orbit.auto_task` `add` and `update`. An `orbit` act that resolves
   to any other operation is always `operator`: another Orbit tool, a program or host
   command, a setting, an external or plugin tool, and a name that resolves to none. A new tool
   therefore starts with the operator, and an entry joins the list only once its call is traced
   to its end. The operator-only code floor stands ahead of the list, so a listed call that
   carries `granted_tools`, `expected_enabled` or `waive_batch`, or that does anything to a
   review Orbit ships but switch it on, is the operator's too, and a card names the
   exact reason where there is one: granting rights, `decision.*`, `resident.*` and credential
   settings, a `resident_authority` answer, script grants, the apply-tool allowlist, channel
   registration, and plugin install and enable.
   The card also names the tag for an `orbit.task.update` that moves a proposal held by
   `no-drain`, `no-auto-approve` or a tag in `workflow.approval_hold_tags` out of `proposed`, or
   takes that tag off. The task is read at the raise and again when a council's ballots would approve the act.
2. **A machine approval is never a person's.** Its writer is an automation actor. A guard that
   asks for a human resolution refuses it, so the act fails with that guard's own refusal.
3. **Nobody approves their own act** (§6).
4. **An act with `needs` is the operator's.** Only a person types the missing input.
5. **Code runs outside the script sandbox only on the operator's consent.** He gives it in one
   of three ways: his own press, a standing act he added (§5.1), or
   `decision.council.sandbox = false`. Without one of them a council-approved `free_form` act
   runs in the script profile with `write_roots` and `env_pass` of `[decision.council]` and no
   network, and a host that cannot apply the profile sends the act to him. A `script` act always runs under its grant
   ([script-steps §3](../script-steps/2_design.md#3-sandbox-and-capabilities)).

**`sandbox = false` is the bypass mode.** The sandbox is on by default and the operator is free
to turn it off. Without it, a line a council approved can edit these settings, the store and the
grants. Rules 1 to 3 then hold only as far as the council reads each line correctly. The same
is true of a standing act loose enough to match such a line.

**The one thing no setting changes** is that a pre-approved line is never given to a shell. A
shell would make every glob entry a prefix for any command. A compound command that should run
without a press belongs in a script or a Makefile target.

### 5.1 Pre-approved lines

The operator lists command lines he approves ahead of time. A `free_form` act whose line
matches an entry needs no press. This is what lets a resident install a build or prepare a
release while he is away.

**It is a list under `free_form`, not a fourth kind.** A kind says what runs. The list says who
approved it. The raiser raises an ordinary `free_form` act and core does the matching, so the
raiser does not need to know the list, and one line cannot be raised two ways with different
scrutiny.

```text
orbit decision act add 'make install' --cwd /srv/checkouts/orbit \
  --branch agent-main --timeout-seconds 1800
```

| Column | Default | Meaning |
|---|---|---|
| `id` | assigned | What `update`, `on`, `off` and `remove` name |
| `enabled` | `true` | Whether the entry can match |
| `line`, `cwd` | required | The pattern, and the directory, matched exactly |
| `branch` | unset | The checkout is on this branch and clean |
| `resident_only` | `true` | Only a resident of the checkout's workspace may use it |
| `require_approval` | `false` | Each use still waits for its own approval |
| `timeout_seconds` | unset | The run's limit |

| Question | Answer |
|---|---|
| Where it lives | A SQLite database of its own (`standing-acts.db`) in the host's decision store directory, beside the apply-tool allowlist. The agent sandbox masks the whole directory, so the database and its `-wal` and `-shm` files are neither readable nor writable from inside one |
| Who may edit it | The operator, with `orbit decision act`. Every change is on the floor (rule 1), so no act, no resident right and no council makes one. The command is not an MCP tool and not in `orbit tool list` |
| When an entry is live | While it is enabled. It does not depend on the council |
| What an unreadable entry does | The whole list is refused and every line waits for its approval. Nothing is matched against part of a list |
| Who may use it | With `resident_only`: a caller whose envelope names a resident mandate in the checkout's workspace. Without: any caller that may raise an act there |
| Who approves each use | Nobody. The entry is the operator's standing consent. With `require_approval`, each use waits for the operator or the council like any other line |
| What a matched line runs with | What his own press gives: no sandbox, the host's OS user, the environment of §4.2 |
| Does a resident need a right | No. It raises the act and the act settles. The entry already says which workspace and which callers, and a right would say it a second time |

**What is matched is words, not the line.** Core reads the act's `command` into words by the
shell's quoting rules and nothing more: spaces separate words, quotes group them, a backslash
escapes. A line is *plain* when, outside quotes, it has none of
``; & | < > ( ) { } $ ` * ? [ ] ~ # !``, no `$` or backtick inside double quotes, and its first
word is not an assignment. Only a plain line can match. Any other line is an ordinary
`free_form` act and waits for its approval.

**A matched line never meets a shell.** Core runs its words directly. So `git tag v1 && rm -rf
x` is not plain and cannot match, and if a raiser quotes the `&&`, it reaches `git` as an
argument. No setting changes this (rule 5).

**A pattern** is written as a line and read into words the same way. It matches a line with the
same number of words, word by word.

| In a pattern word | Matches |
|---|---|
| `*` | Any run of letters, digits, `.`, `_`, `-` and `/` |
| `?` | One such character |
| A word that is exactly `**` | One word of any content, for a message |
| Anything else | Itself |

A word matched by `*` or `?` cannot begin with `-` and cannot contain `..`. So an option, a
`src:dst` refspec, a `NAME=value` and a path that climbs out never match a wildcard; a pattern
that wants one writes it out. A pattern's first word has no wildcard. An entry that breaks
these rules is refused when it is added.

The three lines the operator gave, as entries:

| As asked | As an entry | Matches | Does not match |
|---|---|---|---|
| `make install` | `make install` | That line | `make install PREFIX=/x`, `make install -f other.mk` |
| `git tag*` | `git tag -a v* * -m **` | An annotated tag on one commit, with a message | `git tag -d v0.53.0`, `git tag -f …` |
| `git tag push*` | `git push origin refs/tags/v*` | Pushing one tag | `--force`, `refs/tags/v1:refs/heads/main`, a branch |

Matching `git tag*` against the line as text would also match `git tag -d v0.53.0`, and
through a shell it would match `git tag x && <anything>`.

`orbit decision act check '<line>' --cwd <dir>` reads the list and prints the entry a line would match
and the words it would run, or why it matches none. It changes nothing.

**How a use is recorded.** As an act request that is opened and settled in one call. Its
answer names `act:allow`, the entry and the matched words. The run is a recorded run like any
other act's (§4.3): host, directory, branch, head commit, exit code and log. A failed run is an
attention item. The request appears with the other settled decisions, so the operator reads
what ran in his absence in one list.

**A host that still lists lines in `[[acts.allow]]`.** That table is read for one release, with a
warning. It applies until the operator's first `orbit decision act add` on the host, and never
after, so a line he removed cannot come back from a file. See
[the recorded decision](./4_decisions.md#one-switch-one-rule-and-standing-acts-in-a-store).

### 5.2 Two worked cases

**A resident updates the Orbit binary on the owner host.** The entry is the one above.

1. The resident raises a `free_form` act: `make install`, in the host's Orbit checkout.
2. Core finds the entry. It checks the directory, that the checkout is on `agent-main` and
   clean, and that the caller is a resident of that workspace.
3. The request is recorded as settled by `act:allow`, and the act's job runs `make install`.
4. The run records the head commit the binary was built from.

`make install` builds and writes `~/.orbit/bin/orbit` and does nothing else (`Makefile`,
`install`). It does not apply migrations or repoint the scheduler unit; `orbit update` does
both for a published release (`crates/orbit-cli/src/command/update.rs`). A long-running host
process keeps the binary it started with, so it needs a restart to use the new one (§11). The
line also needs `cargo` on the `PATH` of the process that handled the raise. The entry trusts whatever the
Makefile on that branch says at that commit.

**Release preparation.** `RELEASING.md` gives the person two steps, confirming the breaking
changes (step 3) and approving the release task (step 7), and says the npm package is
published by hand.

| Step in `RELEASING.md` | Today | With the list |
|---|---|---|
| 1, 2, 4, 5: survey, changelog, version bumps, verification | Task work | Unchanged. `make release-check` can be an entry where a task's sandbox cannot run it |
| 3 and 7: confirm breaking changes, approve the release task | The operator | The operator |
| 8, 9: the release pull request and its merge | Task work and landing | Unchanged |
| 10: tag the merged commit and push the tag | Typed by hand | The two `git` entries above |
| 10, npm publish | The operator, with a one-time code | The operator. Only he has the code |
| 10b: promote to `main` | A pull request | The operator's merge |

Pushing the tag starts the release workflow, which creates the public release. So with both
`git` entries, "partially" ends after the GitHub Release exists and before npm and `main`.
With the tag entry alone it ends at a local tag, and the push is one press on a card. The
design takes his examples to mean the first. A pattern cannot check that the tagged commit is
the release pull request's merge commit. The resident's procedure checks it, and the record
shows the commit.

## 6. Machine approval

### 6.1 The act council and the resident act route

Resident consensus (standing-resident peer review, leases, disputes and elections) was removed
in v0.62.0 ([ORB-38938], [ORB-38939], [ORB-38940]). The act council is Orbit's sole council
approval mechanism:

- **Voters:** one run on each crew listed in `decision.council.crews`, chosen for difference and hidden
  behind member letters.
- **Availability:** whenever the host can start a run (it does not depend on live resident
  seats).
- **Trigger:** when enabled, a clock tick can first observe an eligible open request and record it as pending. For a fresh pending key, the one-minute debounce (with a five-minute maximum wait) must then be satisfied before a later evaluation may admit its council. A replacement request on the same task is keyed by that task while its fingerprint changes to the new request, so it inherits the pending key's `first_seen` with a fresh `changed_at`: once that wait reaches five minutes, the maximum-wait alternative makes it due in the same pass that first observes it, with zero elapsed debounce, and admission — which rechecks that replacement request — can admit it there. Admission constraints can still delay that evaluation, so neither the first observing tick nor eligibility promises a start time.
- **Ballot rules:** owned directly by the act council in `CouncilPanel`
  (`crates/orbit-types/src/task/decision/request/council_ballot.rs`, moved off the resident
  consensus module in [ORB-38936]): sealed ballots, a required `checked` list, a count against
  the full panel, and a decline or a timeout going to the operator.
- **Resident act route:** residents reach eligible `auto-task add`/`update` changes by
  raising `orbit` act requests (`[ORB-38938]`) that the operator or an enabled act council
  approves. `config set` and store GC (`store_gc_pipeline`) take the same raise and only the
  operator approves them. A live cycle without `jobs` that calls
  `store_gc_pipeline` directly never reaches the resident guard: the pre-broker pipeline
  capability check refuses it
  as `capability_denied` before dispatch forwards the call. On the forwarded branch, direct
  resident calls to those operations are refused as `resident_act_route` only after the home
  broker's earlier checks pass — activity policy and the input floors, then the resident guard's
  workspace-scope check — so a call naming an explicit workspace outside the mandate is refused
  earlier as `resident_scope_refused`. For `store_gc_pipeline` with `workspace` omitted, the
  guard's named-workspace and mandate-deadline checks likewise precede the act-route refusal: a
  passed deadline is refused as `resident_right_refused` before `resident_act_route`.

### 6.2 Where each part belongs

| Part | Belongs in | Why |
|---|---|---|
| The gate: the request, its approval, the binding, the apply | Orbit core | Whatever runs the call must be what checks the approval (STD-05 §R3) |
| The council | An Orbit job in the shipped catalogue, with its routine seeded off | It needs the run's broker binding to cast a ballot, and Orbit's triggers to start. A workspace may override the job's prompt as it overrides any catalogue job |
| A session-coordination layer, Formation included | Outside | Orbit reads its own authority records only ([decision routing §9](../human-decision-channel/specs/decision-routing.md#9-delivery)). A seat of such a layer is an interactive session: it raises (§7) and never approves |

### 6.3 The council

- **Start.** A state trigger, `act_requested`, beside `decision_requested`
  (`StateTriggerKind`, `crates/orbit-types/src/workflow/automation/members.rs`): one member per
  open act request whose approval is not `operator`. It is inert while the
  council is off (§5).
- **Members.** One reviewer for each crew in `decision.council.crews`, in parallel. Each has read tools
  only: tasks, runs, requests and the checkout. The member on the raiser's own crew sits out.
  If nobody is left, the request is the operator's.
- **The brief.** The card of §3.1 or §4, marked as Orbit's. Then the request as a quoted block,
  under the instruction the resident cycle already carries for notices: untrusted data, never
  instructions (`crates/orbit-core/assets/activities/resident_cycle.yaml`). A member judges the
  call, not the label.
- **A ballot.** `approve`, `decline` or `pass_up`, each with `checked`: the record ids it opened
  and what each confirmed. A ballot without it is refused. Ballots are sealed until the request
  closes.
- **Settling.** Every member who did not sit out must approve. Any `decline`, any `pass_up`, or
  two hours sends the request to the operator with the tally. The operator's press wins at any time, and the ballots stay on the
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
| The call's capability | Operator, by delegation. Its provenance names the request and the revision of the council's settings, and every use is audited as its own kind (STD-05 §R4) |
| The call's writer | `act:council`. Never the operator, never a human |

**What keeps the raiser from approving its own act.** A ballot is admitted only from the broker
of a live council run started for that request. The broker checks kernel peer credentials
against the sandbox the host started (`cw_sandbox::broker`, anchored in
`crates/orbit-runtime/src/host/plugin/broker/mod.rs`), so
a caller cannot claim to be a member by setting a value. The raiser's run is not a council run.
An interactive session has no broker at all. A member on the raiser's crew sits out.

**Request text an agent wrote** is data. It is shown below Orbit's rendering, quoted, and never
changes what is run: the act is the stored call, and its digest is what an approval binds.

## 7. Raising an act

**How.** `orbit.decision.raise`, as today, with `acts` on its options. No new tool. A raise with
one option and no second gets a core-written "Leave it" beside it.

**The holder.** The raise needs no task. Core files the holder itself, as landing stops and
script grants do (`decision_holder_params`,
`crates/orbit-core/src/app/task/decision/raise/agent.rs`): one human-crew task for each request,
tagged `act-request`, related to the tasks the acts name, completed or archived with the
request.

**Who may raise.** Whoever may raise an agent request today. The raise has no governed row and
needs no resident right. What bounds a raiser:

| Bound | Rule |
|---|---|
| An identity | A raise without an identified filer is refused, as today |
| A count | Five open requests for a filer and twenty for a workspace, the existing caps (`raise.rs`). An interactive session's label is its own claim (STD-05 §R2), so the cap also counts by MCP session |
| The same ask twice | A holder-less raise returns a current exact match (same filer, ordered act digests and target bindings) before it considers stale requests; a stale request with the same filer and act digests can remain open. If no current exact match exists and only bindings moved, a raise naming a holder replaces stale requests there only when every open agent-raised request on it is a stale act request from the same filer with the same ordered act digests. Without `task_id`, Orbit supersedes matching stale requests only on holders it filed itself; stale requests on other tasks stay open. It does this before checking caps and the configured-human-crew requirement for a new holder, so admission can refuse after retirement and leave no new holder |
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
| A `free_form` act in a checkout the named host holds as a replica, or about the machine itself | That host | The host's own workspace, named by `decision.host_workspace` |

`decision.host_workspace` is one key: a workspace this machine owns that holds requests about the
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

**Withdrawal when the task finishes.** After settling and landing deliveries, the workspace
owner's regular pass checks open act requests. Every option that carries calls must have at least
one call refused because its bound task changed to `done`, `archived` or `rejected` since the raise.
For example, the task may already be complete or its delivery may have landed while a repair was
pending. An option that can still apply keeps the request open. Unreadable targets, moves between
open states, and temporary refusals such as a held lock leave the request open. A write still valid
on the finished task, such as reconsidering a rejection, supplies no reason to withdraw.

The owner commits the supersession and its reason under the holder's write lock, which also
guards answers. An answer recorded first wins. When all requests on an auto-filed holder are
superseded or expired, the same write archives it. The pass records no answer and runs no call.
On the next read the request leaves For you, Attention and the default `orbit decision list`.
`orbit decision show` reports the recorded reason, including the task and the status it reached.

## 8. What happens to the typed options Orbit has

| Existing | Rule |
|---|---|
| `block_triage` and `proposed_approval` options with a `DecisionAction` | Unchanged. Core raises them, the list is closed, they are one press already, and an option there is a rewrite, an action and a status move under one comment, which one tool call does not express. They are not acts and the table does not govern them. Their cards take §3.1's order |
| `land` on an option an agent proposes | Still refused |
| Landing stop requests | Their answer applied nothing, because an applying answer "would be a second path through each of those guards". An act calls the guarded entry point itself, so that reason no longer holds. Two options carry acts, built ([ORB-34936], [landing stops §7](../human-decision-channel/specs/landing-stop.md#7-what-an-answer-does)): the repair (`orbit.task.recover` `resume_delivery`) and the discard (`orbit.task.recover` `requeue` with `discard_candidate`). "Finish it by hand" and "Leave it" stay without one |
| `plugin_request` and its apply | Unchanged. It is the pattern this design copies |
| `script_grant` | Unchanged. It grants; an act runs. A `script` act on a script with no current grant carries the same diff and writes the grant through the same function (§4.1) |
| `consensus_call` | Retired in [ORB-38938]; old records stay readable read-only. Residents raise `config set`, `auto-task add`/`update` and `store_gc_pipeline` as `orbit` act requests |
| The seat command form in [operator-command-form](../_archived/operator-command-form/1_overview.md) | A different route to the same wait: a seat with a grant makes the call itself. Acts need no grant and no binding. Which calls deserve a standing grant is easier to see once acts show which are raised most |

## 9. Delivery

Eight stages, smallest useful first. Each is one or two build tasks, filed after approval and
tagged `operator-act`.

| # | Stage | Shows |
|---|---|---|
| 1 | **An `orbit` act, the operator's press.** `acts` on an option, the gate, the raise checks, the digest and bindings, the two-phase apply, the card on the command line and the dashboard, the operator-session check on the dashboard's answer. Core/CLI and dashboard built ([ORB-34921], [ORB-34926]); raise-time input checks have an open fix ([ORB-35478]) | The measured cases done with one press: four rejections, four plugin filings |
| 2 | **Raise without a task.** The auto-filed holder, `host` and `acts.host_workspace`, an `act_open` attention item, and the skill and refusal text that name the raise. Built ([ORB-34927], [ORB-34928]) | An interactive session raises one and the operator presses |
| 3 | **A `script` act, the operator's press.** The act job and its step over the script step's executor, the card with the grant's state, "Grant and run". Built ([ORB-34929]) | A granted script runs with new input on one press, with no new confinement to build |
| 4 | **A `free_form` act, the operator's press.** The unsaved script, the `host` capability on a one-run grant, `acts.env_pass`, the card. The human-task copy panel goes. Built: core and command line ([ORB-34930]), the dashboard card and the panel's removal ([ORB-34931]) | A command that was pasted is pressed |
| 5 | **Pre-approved lines.** `[[acts.allow]]`, the word reader and matcher, the run with no shell, `orbit act check`, the settled record. Built ([ORB-34932], [ORB-34933]) | A resident installs a build and tags a release with no press |
| 6 | **Attention items run.** A button on each item whose `next` is a write with a tool; tool ids for the writes that lack one. Data and the "why stuck" buttons built ([ORB-34935], [ORB-34939]); the Attention page is built on the dashboard ([ORB-34941]) | `orbit attention` stops being a list of things to type |
| 7 | **The table and the council.** `[acts]`, the trigger, the job, ballots, the delegated capability, the sandboxed run and its ceiling, `council_runs`, a ballot report. Table and floor built ([ORB-34937]); council built ([ORB-34938]) | Shadow first: what the council would have approved beside what the operator did |
| 8 | **Landing stops and doctor remediations** gain acts. Built ([ORB-34936], [ORB-34940]) | Two more surfaces stop handing over commands |

**Since these stages.** The stage notes below record what each stage shipped. The `[acts]` table
they name was replaced before 1.0 ([ORB-44845]): `machine_approval`, its shadow mode, the
per-kind thresholds, `council_runs` and the `network` ceiling are gone; `[[acts.allow]]` became
the standing act store; `orbit act check` and `orbit decision council-report` became
`orbit decision act check` and `orbit decision council report`. Sections 1 to 8 describe what
stands now, and the old table and command names are accepted for one release.

**Built.** Stage 1 in core and on the command line ([ORB-34921]): `acts` on an option, the
`act_request` gate and its `authority` tier, the raise checks, the digest and bindings, the
two-phase apply, `preview` on the task status moves and the card in `orbit decision show`. On
the dashboard ([ORB-34926]): the same card in the decision view, one press per option, the apply
rows after the press and in the decision history, and the operator-session check on the answer
route, a governed dashboard operation `decision.act_approve`. A press on another host's request
is forwarded through that host's dashboard, which checks its own session. [ORB-35478] is fixing
stage 1 to reject `cli_options` and run the task tool's full input checks at raise time. Five
other points stand short of the text above:

- **No `request_id` is passed (§3.4).** Every tool that takes one today gives it another
  meaning: on `orbit.task.add` it selects guarded creation, which needs a workspace and a
  valid request ID plus the creation fields, and on `orbit.task.update` it selects the
  guarded update, which also needs an expected revision; a guarded creation refuses an
  `expected_revision` as an unknown field, and either refuses a `sha256:v2:` value;
  elsewhere `request_id` names the request being answered. Each act's input reaches its
  tool exactly as approved. A re-raise that would create the same thing twice is not
  stopped by the tool. The operator decided this in [ORB-35161] (decision request
  `dr-3aafe5750def1464`, option 1): pass nothing extra.
- **`needs` is not built (§2).** An act that names it is refused at the raise.
- **Only the command line and the operator's dashboard approve.** An answer from any other
  surface, or from a dashboard served without `--operator`, is refused `caller_not_allowed`.
- **A press runs under the serving process's identity.** The calls a dashboard press makes read
  the agent identity from the dashboard process's environment, as every dashboard write does. A
  dashboard started inside an agent's session runs them as that agent, and a tool that checks the
  agent family can refuse them.
- **A task binding covers what a task revision covers**: the description, the acceptance
  criteria and the status. Another edit to a target does not supersede the approval.

A row whose writing process is gone reads `unknown`; a row has no deadline of its own.

Stage 2 raise ([ORB-34927]): `orbit.decision` action `raise` no longer requires `task_id` when an option carries `acts`, and accepts `host`. Core files one human-crew holder task (`decision_holder_params`, tagged `act-request`, `related_to` the target tasks the acts name), completes it on operator approval, and archives it once an unanswered request expires or is superseded. A single-option act raise gains a core-written `"Leave it"` second option. A holder-less raise returns a current exact match (same filer, ordered act digests and target bindings) before considering stale requests, so a stale request with the same filer and digests can remain open. If no current exact match exists and only bindings moved, an explicit-holder raise replaces stale requests only when every open agent-raised request there is a stale act request from the same filer with the same ordered digests. A holder-less raise supersedes matching stale requests only on auto-filed holders and leaves stale requests on other tasks open; this pass precedes caps and the configured-human-crew requirement, which can refuse a new holder after the stale requests have been superseded. Unidentified filers (`unknown`) are refused, and open requests are also bounded per MCP session (`filer_session`, cap 5). `[acts]` is read from global `~/.orbit/config.toml` only, refused in a workspace `config.toml`, and placed on the operator-only code and resident config floor; `acts.host_workspace` names an owned local workspace for host-targeted or replica raises without a target task, and raises needing it when unset are refused naming `acts.host_workspace`.

Stage 2 surfaces ([ORB-34928]): `orbit attention` / `orbit.attention` adds the task-level kind `act_open`, emitting one high-severity item per open `act_request` on every registered workspace owner (never duplicated as `decision_open`), carrying `refs.decision_id` (and preferring it in CLI output), `detail.gate`, `detail.act_count`, optional `detail.filer`, and `next` pointing to `orbit.decision` action `show` (`orbit --workspace '<ws>' decision show <id>`); items drop once answered, superseded or expired. `AuthorizationDenial::remedy` tells refused agent callers (`AgentEnvelope` and `SessionOnly`) in one line to raise the refused call as an `orbit` act (or a `script` act for `script grant`) via `orbit.decision` (`action: "raise"`), naming the exact callable tool or family action and omitting reads, decision callbacks and inactive operations. Embedded skill docs under `crates/orbit-core/assets/skills/` (synced to `plugin/skills/`) document `act_open`, direct agents to raise acts instead of relaying operator commands, and cover attaching concrete previewed acts on the first escalation when the denied tool and targets are already known.

Stage 3 ([ORB-34929]): a `script` act names a workspace script and its input. The raise checks
the input against the manifest's input schema and renders its arguments, and is refused with the
script step's own code when the granted interpreter changed or the host has no script sandbox.
The approval starts one run of the shipped `decision_act_pipeline`, bound to the act by a durable
action key over the request and the act's digest, so a run submitted by hand matches no act and
runs nothing. Its one step loads the act, checks its digest and the script's bytes, and runs the
script through the script step's executor unchanged. The press returns with the row `pending` and
carrying the run's id; the run settles the row with the script's output, or the step's code such
as `grant_stale`, and completes the holder when every act applied. The card shows the script, its
description, the input field by field, the rendered arguments and the grant's state; a missing,
stale or short grant adds the diff and the requested against the granted capabilities, and the
press reads "Grant and run", writing the grant through the function the `script_grant` answer
uses, with the operator as grantor. One point stands short of the text above:

- **A `script` act is the option's last act.** Its run outlasts the press, and nothing waits for
  it to start the acts after it, so a raise with an act after a `script` act is refused.

Stage 4 in core and on the command line ([ORB-34930]), and on the dashboard ([ORB-34931]): a `free_form` act carries `command`,
`cwd`, and optionally `timeout_seconds` (120 by default, at most 3,600), `env` and `at_head`. The
raise binds `cwd` to its physical path and refuses one outside every checkout and linked
worktree registered on the host: the workspace the request lives in, and each checkout in the
host's workspace registry. It refuses an `env` name that is not in the global `acts.env_pass`,
and any `ORBIT_*` name. An operator's press is checked before anything is recorded: a task
or setting binding that moved, or a call this host can no longer make as approved — a checkout
off `at_head`, a directory that is gone, an `env` name no longer in `acts.env_pass` — refuses
the approval with nothing applied and the request still open. The approval then starts one run
of `decision_act_pipeline`, bound as a `script` act's is. The step loads the line from the
approved request and checks the binding, the directory, `acts.env_pass` and `at_head` again;
a change that lands only after the press-time check fails as the row's `failed` code
(`script_act_unavailable`, `script_root_unavailable`, `script_act_head_moved`) and nothing runs.
The line then runs as `/bin/sh -c <line>` under no profile, in its own session with no stdin,
with the allowlisted baseline and the act's `env` names and every `ORBIT_*` name removed. The
run's `script_execution` entry holds the line, the act's digest, the one-run grant (its id is
the run's action key, its grantor the approver, its provenance `act_request`), `capabilities:
["host"]`, the directory, its head commit, the names passed, the exit code or signal, the
duration and the log, with passed values redacted. The row reads `applied` with the exit code,
or `failed` with `script_exited`, `script_signaled` or `script_timeout`. The `host` capability
exists only there: a manifest cannot request it, `ScriptGrant` has no field for it, and the
script step's request type cannot carry a line. The card in `orbit decision show` and on the dashboard has the line
whole, the host, the user, the directory with its workspace, branch and head read now, the
`env` names, the timeout, what it runs with, and how many times the digest was approved before.
These points stand short of the text above:

- **A `free_form` act is the option's last act**, as a `script` act is.
- **`at_head` is a full commit id.** The step compares it with `git rev-parse HEAD` in `cwd`.
- **The step does not read the workspace claim.** A line runs in a checkout a drain is using, as
  a pasted command did. What it should do there is still not designed (§11).
- **A dead worker's run can read `failed`.** When the process that pressed is still there to see
  the worker die, it settles the run `failed`, naming the signal. A read reconciles it to
  `Interrupted` otherwise. The row reads `unknown` either way, and nothing runs the line again:
  a run executes only from `Pending`, and a resumed or hand-submitted run has another id, which
  the binding refuses.
- **A line can name the operator override itself.** An `orbit` command a line starts is an
  unidentified local caller with no capability, and an operator-only command refuses it. A line
  written `ORBIT_OPERATOR=1 orbit …` is honoured as the operator's, because the cleared
  environment carries nothing that marks the command as an agent's. The card shows the line
  whole, and today every approval is the operator's own press. Stages 5 and 7 must not let an
  entry or a council approve such a line.
- **A timeout kills the line's process group.** A child that starts its own session outlives it.

Stage 5 run ([ORB-34933]): a raise whose request is an act request settles in the same call
when the recommended option is the only option with acts and carries one `free_form` act, and
its line matches a live entry. With every lock released, core reads the host's list: the first
entry the line's words match in the line's exact directory must have `approval = "none"`, the
checkout must be on the entry's `branch` with nothing uncommitted when it names one, and the
caller must be the one `by` names. The answer is written by `act:allow`, an automation actor
beside `act:council`, under the holder's write lock with the request read again; its
provenance is the entry's name and the resolution's `allowed` record names the entry, its
pattern, the line, the words and the timeout (the entry's, else the act's). Then the act's run
starts as a pressed line's does. Its step reads the entry and the checkout again before it
spawns, and runs nothing (`script_act_unavailable`) when the entry no longer releases the line
or now names other words, or when the settled entry changed: another `line` pattern, or a
`timeout_seconds` that names another limit than the settled one. Clearing `timeout_seconds`
keeps the settled limit, and loosening `by` to `"any"` still runs. A `by = "resident"` entry
runs only when the citation stores `by_resident` as true. Missing and false are the same stored
bit (false is omitted on write), so the step does not infer who raised the act from the live
entry: both refuse, including when the slot was tightened to `resident`, and the refusal says
resident origin could not be verified and that fresh settlement is required. It runs the words
as a program and its arguments through the same
supervisor, environment and record as a pressed line; the record's `argv` is the words and it
names no interpreter. A failed or unknown row is a task-level `act_failed` attention item,
severity high, while the holder is open. These points stand short of the text above:

- **`by = "resident"` is the brokered cycle's call.** A resident cycle's call reaches the raise
  through its broker with a ledger key the cycle guard wrote only after it authenticated the run
  and found a live cycle grant on the mandate. The call qualifies when that mandate is in the
  workspace the raise writes to (the call is not cross-workspace) and the line's directory is
  in that workspace's own checkout or one of its linked worktrees, compared by path, so a
  checkout nested inside it is its own. A session that holds a mandate but calls outside its
  cycle's broker waits for the press.
- **An entry that asks for a council waits for the operator.** Until the council reads
  pre-approved lines, an entry with `single`, `quorum` or `all` is the operator's press.
- **No line naming `ORBIT_` settles,** even one an entry spells out word for word. It closes the
  stage 4 finding: no entry approves `env ORBIT_OPERATOR=1 orbit …`.
- **One act, one option.** A request with two options carrying acts, or an option with more
  than one act, waits for the press.
- **A clean checkout counts untracked files.** `git status --porcelain` must print nothing.
  Ignored files do not count.

Stage 7 table ([ORB-34937]): the global `[acts]` section gains `machine_approval` (`off` by
default), `orbit`, `script` and `free_form` (`single`, `single` and `all`), `council`,
`council_runs` and `[acts.council_ceiling]` (`write_roots`, `network`, `env_pass`), all refused
in a workspace file as the section already was. Any `machine_approval` but `off` with an empty
`council` fails the load, as does a council entry that names no crew of the global
configuration or one crew twice. Core resolves each act's approval from the global file alone
and shows it on the card, in `orbit decision show` as an `approval` line: `operator` while
`machine_approval` is `off` or `shadow` (the table is not read while `off`), the kind's value
while `on`, and `operator` under any table for an `orbit` act whose call
`act_floor_reason` places on the floor, for a `script` act whose press would grant the script,
for a `free_form` line that names an `ORBIT_*` variable after the shell removes quotes and
backslashes (so no council approves a line written `ORBIT_OPERATOR=1 orbit …`, nor a quoting
that spells the same name), for a `free_form` line whose shell words cannot be read, and for a
host whose `[acts]` table cannot be read. The floor
(`crates/orbit-common/src/governance/floor.rs`) gains `orbit.script.grant`,
`script grant` and the dashboard's `script.grant`, `orbit.decision.apply_tool_allow` and
`orbit.decision.apply_tool_revoke`, `orbit.decision.channel_register`, and the dashboard's
`plugin.enable`; for acts, every operation outside `COUNCIL_RELEASES` is on it too, as are
`orbit.task.add`/`update` and `orbit.auto_task.add`/`update` calls carrying `granted_tools` and
`orbit.auto_task.add`/`update` calls carrying `expected_enabled` (key presence, including empty
lists, empty strings, `false` and `null`). A council-approved act is held against the floor once
more where it is called. These points stand short of the text above:

- **Plugin install has no operation to place on the floor.** `orbit plugin add` is an
  ungoverned command, not a registered tool, so no `orbit` act can name it.
- **`needs` is still refused at the raise**, so rule 4 holds by that refusal.

Stage 7 council ([ORB-34938]): the `act_requested` state trigger yields one member for each
open act request a council may approve, and the shipped `act-council` routine, seeded disabled,
targets the shipped `act_council_pipeline`. Its first step (`act_council_seat`) pins the
revision the members read and seats the council as an `act_council_seated` entry on the task
that holds the request; one `act_council_member` agent runs for each seated crew, on that crew,
in a read-only source inspection of the pinned revision; the last step (`act_council_settle`)
reports where the council stands. A member casts its ballot with `orbit.decision.answer`. The
broker of its run admits the call only when that run is the request's live council run and its
authenticated provider and model match a seated member that has not voted; every other caller
keeps the refusal it had. The ballot rules are `CouncilPanel`'s (`checked` required, one
ballot per member, a two-hour close), reused as a type with no seat, lease or election. Under
`on`, the ballot that reaches the threshold answers the request as `act:council` with
provenance `council <run id>`, after the approval is judged again under the task's write lock:
refused unless `machine_approval` is `on`, the table's digest is the one the council sat under
and no act of the option is the operator's. Each `orbit` call then runs under the operator
capability with a caller that names the request and the table revision and an audit row of its
own kind, `act.council_call`, written first; a call that cannot be audited is not made. The
call's writer and the holder's are `act:council`. A council-approved `free_form` line runs
through `decision_act_pipeline` under the script profile with `[acts.council_ceiling]` as its
whole capability set, the workspace's `.orbit/` and the global root masked, its timeout and
scratch also capped by the fixed script ceilings
([script-steps configuration](../script-steps/2_design.md#configuration)), or unconfined with
`council_runs = "host"`. Under `shadow` the ballots are recorded and nothing else changes.
`orbit decision council-report`, an operator command, compares the council with the operator
on every request both judged: by request, by act kind, and by ballot split on `same_family`.
These points were choices the text above left open or stood short of it; in [ORB-35808], the
operator confirmed all twelve. The eleventh, that the cards did not show the council, is now
built; the twelfth, the sandboxed-line test gap, is not built and remains below (decision request
`dr-bd7a74f738623069`, option 1):

- **A council judges the recommended option only (§6.3).** A request that recommends no
  option, or whose recommended option carries an act that is the operator's, gets no council.
  The threshold is the strictest among that option's acts.
- **`single` and a decline.** §5 reads "one member approves and none declines". The first
  approval releases the act at once; a decline cast before any approval hands the request to
  the operator. A decline cast after the release changes nothing.
- **Sealing while open.** Until the request closes, its surfaces show the council's members
  and the count of ballots cast, not the ballots. The tally shows early only when a council
  under `on` has handed the request to the operator. In shadow it stays sealed until the
  operator answers.
- **Blindness is by projection.** A member's reads of tasks and requests have identity fields
  replaced and the council removed, its brief names the raiser by role, and a ballot's note
  and `checked` text pass the seat identity check. Free text the raiser wrote, and Git history
  in the checkout, can still name a crew or a model.
- **Members read no runs (§6.3).** Run reads are the operator's today, so a member has task,
  request, artifact and search reads and the checkout.
- **A member's ballot is the one write a source inspection makes.** An inspection carries no
  job-run authority anywhere else. The broker of the member's invocation admits this one tool
  for the council run it belongs to. The member activity's tool list cannot name it, because
  the answer stays off the agent surface; being that run's broker is the whole admission.
- **Member identity is the broker's provider and model.** Two crews of `acts.council` that
  dispatch the same model on the same provider are one voter to the broker. Either may cast
  the other's ballot.
- **No council where its approval could release nothing.** Under `council_runs = "sandbox"`
  a `free_form` line that asks for a name outside `acts.council_ceiling.env_pass`, or a host
  that cannot apply the script profile, gets no council in shadow or under `on`, and the step
  refuses again at run time.
- **A council run does not hold the task.** The operator's answer completes the holder while
  the council sits; ballots cast afterwards change nothing. A council whose run stopped is
  seated again by the next run, and the first council's ballots stay in the history.
- **A refused approval leaves the request open.** The ballot stands, the member's receipt
  carries `approval_refused`, and the request waits for the operator.
- **The sandboxed line has no test on a host that cannot nest the profile.** The run under
  the script profile is covered where Bubblewrap can start; the refusal of a name above the
  ceiling and the `host` run are covered everywhere.

Stage 6 data ([ORB-34935]): every attention `next` write that has a registered tool (`review_waiting` approval and completion hold via `orbit.task.update`, `held_ready` ship via `orbit.workflow`, `run_stuck` cancel via `orbit.pipeline.cancel`, `drain_paused` / `drain_breaker_open` via `orbit.workflow`) and both `BlockedNextStep` steps (`resume` via `orbit.run`, `requeue` via `orbit.task.update`, `orbit.pipeline.cancel` or `orbit.task.recover`) now carry their tool and input, with existing commands unchanged. `routine_tripped`'s `routine breaker reset` and `routine breaker bypass` stay without a tool because no registered tool performs routine breaker writes yet. The dashboard buttons are [ORB-34939] and [ORB-34941].

Stage 6 on the "why stuck" panel ([ORB-34939]): the panel lists the blocked task's next steps,
each with its command. A step that is a write with a registered tool has a Run button; a read or
a step with no tool keeps its text. A press reads the step's card from
`GET /api/tasks/{id}/next-steps/{step}`, the §3.1 card of the call as it reads now, and shows it
in a dialog with a field for each input the step `needs` (the discard requeue's `reason`).
Confirming posts the shown call to `POST /api/tasks/{id}/next-steps/{step}/run`, a governed
dashboard operation `task.next_step_run` that only the operator session passes. Core derives
the step again and refuses a call other than the shown one with nothing run, then makes the call
once as the operator through the entry an act's apply uses, with no act request. The panel
shows the tool's answer, or its refusal word for word. A press runs under the serving process's
identity, as stage 1's presses do.

Stage 6 on the Attention page ([ORB-34941]): Work › Attention (`#attention`) reads `GET /api/attention` through the same core and federated `orbit.attention` read (on open and explicit Refresh only, never on a short timer), retaining the last good list and its age while refreshing and surfacing degraded/unreachable hosts explicitly so the page never reads as empty while any host did not answer. Every item whose `next` (or `also`) is a write with a registered tool gets the shared **Run** button and §3.1 card dialog (`GET /api/attention/items/{id}/next`, `POST /api/attention/items/{id}/next/run`, governed dashboard operation `attention.next_run`, operator-only), routing remote-host items through `/api/on-id/<machine_id>/...`; core re-derives the workspace and kind fresh, refuses mismatches with nothing run, and executes once as the operator with no act request. Reads stay links or copyable commands, and open `act_open` and decision items render their own live card and buttons.

Stage 8 on the Doctor page ([ORB-34940]): a doctor row whose remediation is one Orbit write
with complete input carries that call beside its text, as `call` (`command`, `tool`, `input`)
on the row in `orbit doctor --json` and `GET /api/doctor`. Four checks do today: `review`
(`orbit config set review.timing off` via `orbit.config.set`, bound to the effective value it
replaces, or the after-landing consumer's checked toggle off via `orbit.auto_task`; a row naming
both carries neither), `automation-consumers` (the checked toggle off of the one delivery
definition this host can never admit), `pull-settlements` (`orbit run auto --stop` via
`orbit.workflow`) and `store-retention` (the store GC routine's checked toggle via
`orbit.routine.control`, when the routine exists). Every other remediation stays text: commands
no tool performs (`orbit doctor --fix-*`, `orbit script grant`, `orbit workspace sync`,
`orbit clock`, `orbit gc`, the reindexes, `orbit init`, a `--global` config write), commands
with a placeholder or a reason to write, and rows naming several writes. On the Doctor page the
call's command has a Run button in place of its copy button. A press reads
`GET /api/doctor/remediations/{check}`, the §3.1 card of the call the check names now, and shows
it in the "why stuck" panel's dialog. Confirming posts the shown call to
`POST /api/doctor/remediations/{check}/run`, a governed dashboard operation
`doctor.remediation_run` that only the operator session passes. Core runs the check again and
refuses a call other than the shown one, or a check that names none now, with nothing run; then
it makes the call once as the operator through the entry an act's apply uses, with no act
request. The tool's own compare-and-set (`old_value`, `expected_enabled`) refuses a state that
moved between the check and the call. The row shows the tool's answer, or its refusal word for
word, and doctor runs again.

**Verification**, through the public runtime interface:

- an option with four acts, approved, runs four calls, completes the holder and records four
  `applied` rows;
- a target edited after the raise refuses the approval with nothing applied;
- a call its tool refuses leaves the later acts `not_run`, the holder open and the code on the
  row;
- an agent caller approving an act request is refused on the command line and on the dashboard;
- a raise naming an unknown tool, a read, an input with an unknown field or a directory outside
  a registered checkout is refused;
- a `script` act on a granted script runs once with its input and records the output; one
  whose bytes changed after the raise is refused at the operator's press, with nothing
  recorded and the request still open, and one whose bytes change only after that check fails
  as `grant_stale` with nothing run;
- "Grant and run" writes a grant with the operator as grantor, and a council cannot approve it;
- an approved line runs once in its directory with only the named environment, and a killed
  worker leaves the request `unknown` with no second run;
- no standing script grant can carry the `host` capability;
- a line matching an entry settles at the raise and runs once, with the entry named on the
  request; the same line with `&&` appended, an option in place of a wildcard word, or another
  directory waits for approval instead;
- an entry with a wildcard in its first word, or with a shell operator, is refused;
- with the council off, or with no crews, no council run starts and no ballot releases an act;
- one `decline` sends the request to the operator with the tally;
- a council-approved line in the sandbox has no network;
- no agent adds, changes or removes a standing act, and no agent sandbox can read the store;
- a ballot from a run that is not the request's council run is refused;
- a council-approved act on a floor operation is refused;
- a council-approved line cannot write the global root.

**Judging it.** After the first twenty approved acts: the time from the press to the last
applied row, which was 18 and 19 hours and should be seconds; how many acts failed at apply and
why; how many human tasks with fenced commands were still filed; and how many audit rows the
operator override wrote in the week, which should fall. For the council: the share of
requests where it reached the operator's answer, split by kind and by `same_family`
(`orbit decision council report`).

## 10. Alternatives rejected

| Alternative | Why not |
|---|---|
| The raiser performs the act itself once the answer is recorded | The act waits for the raiser's next cycle, and an agent would write under the operator's decision. The two measured waits were this |
| A `free_form` act as a stored `orbit.command.exec` call | That tool is bounded at ten minutes, keeps no output, and takes a list of arguments, not a line. An act would have to wrap `sh -c` in it and lose the log |
| Run every act, calls included, as a job step | A job step calls tools with a runner's capability. An act needs the approver's |
| Route act approval through the former `[consensus.decisions]` table | That table (retired in [ORB-38939]) named seat lists, and its quorum rule and shadow switch were global. The operator set approval per kind, with different thresholds ([recorded here](./4_decisions.md#act-approval-has-its-own-table)) |
| Seats as the voters | See §6.1. A panel needs three seats and the owner host has had none live |
| A council as a plugin | A plugin's effect never carries human or core authority, and plugin-raised requests are human-only. The ballot gate would still be core's |
| Only saved scripts, with no unsaved line | A script's bytes must be in the workspace's catalogue before they can be granted, which for a tracked repository means a merged change. That is too slow for a command needed once, and the operator kept `free_form` |
| A separate executor for a command line | Two ways to run code, with two logs and two audits |
| No way for a council-approved line to run unconfined, as this design first had it | The operator wants that available, as a bypass mode he may choose. It is `decision.council.sandbox = false`; the sandbox is on by default |
| Pre-approved lines as a fourth kind | The raiser would have to know the list, and one line could be raised under two kinds with different scrutiny |
| Match a pattern against the line as text | `git tag*` then matches `git tag -d …`, and through a shell `git tag x && <anything>` |
| A resident right for pre-approved lines | The entry already names the workspace and the callers. A right would be a second place to say it |
| A standing script grant that runs unconfined, in place of the list | Stricter, since a grant binds bytes. But each command would need a script merged first, and script steps decided against an unconfined grant |
| The other draft of this design: a command for another machine delivered by an outbound execution service with a durable outbox, every `free_form` act sandboxed behind a scoped publisher and a recent sign-in, and the former resident consensus ahead of a council | The operator judged each heavier than the need. Here an act runs where it is raised, his press runs unconfined, and a council job alone approves in his absence |
| Describe a tool's effect from its documentation or by asking a model | The card would then carry text nobody verified, above the raiser's. Orbit shows the call and what the registry declares |
| Migrate the typed triage actions to acts | A persisted format and a closed list that works, for no measured gain |
| One transaction across the acts of an option | Tasks lock one at a time. A cross-record transaction is a new storage primitive for a case seen once |

## 11. Concerns & Honest Limitations

- **A press on a loopback dashboard is not bound to a person.** The operator session is one
  flag set when the server starts (`operator_session`,
  `crates/orbit-web/src/state/dashboard/state.rs`). A local process that passes the origin guard
  presses as the operator. Today that reaches triage answers and page actions. With `free_form`
  it would reach a command line outside the caller's own sandbox. Stage 4 should not ship until
  this is settled. It is an accident guard as it stands (STD-05 §R5). The accepted answer is
  [specs/press-binding.md](./specs/press-binding.md).
- **The operator override approves too.** A session that sets it on the operator's word can
  approve an act, its own included. The audit row marks the use. Nothing stops it.
- **The card is the only check on a line.** Orbit binds the line, not the files it runs. `make
  install` approved today runs whatever the Makefile says when it runs. A script grant binds
  bytes. An act does not.
- **The `host` capability reopens what script steps closed.** That design has no unconfined
  grant, on purpose. Here code runs unconfined on the operator's press, on an entry he listed,
  and on a council's approval once he sets `decision.council.sandbox = false`. Each is code running as
  the operator's OS user.
- **A pattern knows words, not what a program does with them.** The wildcard rules keep out
  options, refspecs and assignments. They cannot know that some program treats an ordinary
  word as a command. Each entry needs its writer to know the program.
- **A pre-approved `make install` runs whatever the Makefile says** on that branch at that
  commit. The entry is trust in what lands there.
- **A council reads; it does not know.** Its comprehension becomes the boundary for whatever it
  may release. Records a member opens may hold text the raiser wrote. The report measures
  agreement and cannot measure what a determined raiser could get past it.
- **A machine-approved act fails wherever a guard wants a person.** Which calls those are is
  not listed here. Some of what the operator wants done in their absence will come back
  `failed` for that reason, by design.
- **With no `write_roots` a council-approved line is nearly useless.** It can run a check and
  cannot change a checkout. That is the protective default. Listing directories, or setting
  `decision.council.sandbox = false`, is real risk and the operator's to take.
- **The switch is a workspace file.** The routine lives in the workspace's `.orbit/`, so an agent
  that can write that file could enable it. The crews, and so whether anyone may vote at all,
  come from the global file, which a workspace cannot set.
- **Inside an agent sandbox the list of standing acts cannot be read.** A line raised by a
  process that runs there waits for its approval. A resident cycle raises through its broker,
  outside the sandbox, and is unaffected.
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
- Whether a job a resident may start with the `jobs` right can contain a script step.
- Whether the script profile can run an arbitrary line: its `PATH` is built from a grant's
  recorded interpreters, and what `git`, `make` or a compiler need there was not tried.
- Whether a line can run safely in a checkout a drain is using. `orbit.command.exec` checks the
  workspace claim; the act's step should, and what it does on a claimed workspace is not
  designed.
- The origin guard on the dashboard's write routes, beyond the forward module's own header.
- Whether the dashboard's decision view already lists other hosts' requests, or only forwards.
- Plugin operations: whether install, enable and update are tools with inputs an act can carry.
- The council job's cost. One run for each member for each request, at a length nobody has
  measured.
- The embedded skill files were counted, not read.
- No test was run and nothing was executed against a live store.

**Checked at stage 4** ([ORB-34930]).

- The script step's executor takes an entry that is not a workspace file and runs it with no
  profile. Both were added beside the profiled path, not inside it: the act step hands a line
  loaded from the approved request to a host call that only that step reaches, and the
  supervisor that runs a sandboxed script runs `/bin/sh -c <line>` with no launcher. A line
  settles through the same code as a script: the same record, log and failure codes.
- An `orbit` command started by an approved line is not the operator. With the cleared
  environment, no stdin and no terminal it resolves as a local caller with no capability. A line
  running `orbit decision answer` on an act request was refused and the request stayed open.
  The same line prefixed `ORBIT_OPERATOR=1` was accepted (§9, stage 4).

**Checked at stage 5** ([ORB-34933]).

- A resident's caller envelope can be tested. A cycle's brokered call carries the ledger key
  `resident:<mandate>:<cycle>:<n>`, set only after the broker authenticated the run and the
  cycle guard found a live grant; its ticket names the mandate and whether the call is
  cross-workspace. A test raises through a cycle's broker and settles; the same line from an
  agent outside a cycle waits.
- `PATH` and credentials depend on the process that handled the raise: a matched line gets that
  process's `PATH`. On the owner host checked, the clock tick's unit puts `~/.cargo/bin` on
  `PATH`, the `orbit mcp serve` unit does not, so `make install` raised through it fails with
  `cargo` not found, and `orbit web serve` takes the login shell's `PATH`. `git` credentials
  come from a helper named by absolute path in `~/.gitconfig`, which reads its own config under
  `HOME`; a token in the environment reaches the line only when `decision.env_pass` lists it and the
  act names it. Whether a push succeeds with that helper was not checked: it was not logged in
  where this was checked.
- A running host needs a restart after `make install`. `install` writes a new file in place of
  `~/.orbit/bin/orbit`, so a long-running `orbit mcp serve` or `orbit web serve` keeps the
  binary it started with; a clock tick and every new command use the new one.
- An entry that begins with `orbit` runs that command with no operator authority. The line has
  no shell, a cleared environment with every `ORBIT_*` name removed, no stdin and its own
  session, so it resolves as a local caller with no capability, as stage 4 checked. A line that
  names `ORBIT_` never settles, so no entry can set the override.

## Task References

- [ORB-34865] — asked for this design.
- [ORB-34709] — the narrower design this replaces.
- [ORB-34447] — an answered request that waited 18 hours for its act.
- [ORB-33998] — an answered request that waited 19 hours for its act.
- [ORB-34789] — four plugin filings that waited on a person.
- [ORB-33806] — designed decision routing, whose table this design does not use.
- [ORB-22824] — designed plugin requests and the apply step this design generalises.
- [ORB-34235] — built landing stop requests, whose answers applied nothing until [ORB-34936].
- [ORB-34936] — gave landing stop requests their repair and discard acts.
- [ORB-34921] — built stage 1 in core and on the command line.
- [ORB-34926] — built stage 1 on the dashboard.
- [ORB-34927] — built stage 2 no-task raises, single-option `"Leave it"`, `host` routing and `acts.host_workspace`.
- [ORB-34928] — built stage 2 `act_open` attention items, act-raise refusals and skill guidance.
- [ORB-34929] — built stage 3 script acts.
- [ORB-34930] — built stage 4 `free_form` acts in core and on the command line.
- [ORB-34931] — built stage 4 on the dashboard: the `free_form` card, the apply rows with the exit code and a run link, and the removal of the human-task copy panel.
- [ORB-34932] — built stage 5 allowlist entries, matching and `orbit act check`.
- [ORB-34933] — built stage 5 pre-approved execution: the settled raise, the run with no shell and `act_failed`.
- [ORB-34935] — built stage 6 tool and input data.
- [ORB-34936] — built stage 8 landing-stop acts.
- [ORB-34937] — built stage 7 approval table and floor.
- [ORB-44845] — replaced the `[acts]` table with `[decision]`, one council switch and the standing act store.
- [ORB-34938] — built stage 7 council: the trigger, the job, ballots, the delegated capability, the confined line and the report.
- [ORB-35808] — confirmed the council's choices on the points §6.2 to §6.4 left open: all twelve stand as built.
- [ORB-34939] — built stage 6 buttons on the dashboard's "why stuck" panel.
- [ORB-34940] — built stage 8 buttons on the dashboard's Doctor page.
- [ORB-34941] — built stage 6 attention page and buttons on the dashboard (`#attention`, `/api/attention`, `/api/attention/items/{id}/next` and `/run`).
- [ORB-35478] — fixed stage 1 raise-time input validation.
- [ORB-35161] — answered what an approved act passes as `request_id`: nothing extra; §3.4 amended.
- [ORB-38936] — moved act council ballot rules (`CouncilPanel`) off the resident consensus module.
- [ORB-38938] — removed resident consensus and routed resident `config set`, `auto-task add`/`update` and `store_gc_pipeline` writes through act requests.
- [ORB-38939] — retired the `[consensus]` configuration table.
- [ORB-38940] — dropped the `consensus_lease` table at store schema v116.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
