---
type: context
summary: "How to configure final recovery when a task exhausts retries: the final-recovery crew pool, what a resume carries, and when a task stays blocked."
created_date: 2026-12-10
reader: "an operator configuring final recovery or answering a blocked task's decision request"
question: "how do I configure final recovery when a task exhausts retries?"
---

# Final recovery

Configure final recovery by setting the weighted crew pool in `workflow.purpose_crews.final_recovery` and the wait timeout in `workflow.final_recovery_wait_hours`. A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

Final recovery runs when a task fails after step-failure recovery is exhausted, and either resumes the run, requeues it, or parks it in `blocked` behind a decision card.

**On this page**

- [Choose the final-recovery crews](#choose-the-final-recovery-crews)
- [What a final-recovery resume carries](#what-a-final-recovery-resume-carries)
- [When final recovery keeps a task blocked](#when-final-recovery-keeps-a-task-blocked)

<a id="final-recovery-pool"></a>

## Choose the final-recovery crews

Final recovery runs when a task fails after step-failure recovery is exhausted. Its crew
evaluates the failure and attempts a final typed decision and fix.
`workflow.purpose_crews.final_recovery` is the final-recovery
[purpose pool](16-crew-purposes.md#purpose-crew-pools). The `final_recovery` activity draws one
crew from that weighted pool, once per run.

The default gives each eligible crew the same chance. The numbers are relative
weights. `orbit init` writes the same list filtered to enabled crews. For example,
a host with only Antigravity gets `["neon:100"]`. Existing explicit pools keep
their configured members and weights.

```toml
[workflow.purpose_crews]
final_recovery = ["sol:100", "opus:100", "neon:100"]
```

| Value | Effect |
|---|---|
| Unset | `["sol:100", "opus:100", "neon:100"]`, filtered to crews defined in `[crews.*]`. With none defined, the pool is empty and final recovery is off, without a validation error |
| Explicit | Standard pool grammar, `crew[@effort]` or `crew[@effort]:weight`. Every named crew must exist in `[crews.*]` |
| `[]` | Disables final recovery |

### Which members the draw skips

1. The activity filters out disabled crews and applies the run's crew allowlist.
2. It drops crews whose exact model
   [the provider refused](07-crew-recovery.md#in-the-final-recovery-draw) on this host and
   account in the last 12 hours. With none left, the draw fails and names the models.
3. While another member is left, it skips crews at one of this host's
   [provider limits](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit),
   and crews under a [provider failure hold](07-crew-recovery.md#provider-failure-holds), as the other purpose draws do.
4. When every member is limited or held, it draws from all of them. The draw's source
   names the limit or hold.
5. With usage pressure enabled, the members it keeps weigh by
   [usage pressure](20-provider-limits.md#usage-pressure-draws).

## What a final-recovery resume carries

Final recovery keeps task-write tools closed. A repair that will `resume` may hand back
evidence beside its typed decision, and the resume carries the failure to the next run.

### Hand back evidence with a resume

The repair can return an optional `repair_evidence` object:

- `execution_summary`, up to 65536 characters;
- `task_artifacts`, as `[{path, source_path}]`, up to 32 files, each at most 1 MiB.

Sources must be regular files under the assigned worktree's `.orbit/tmp/`. Names must be
unique and cannot overwrite reserved artifacts, including `review-*`, `validation/` and
`no-diff-handoff/`.

1. The handoff runs only for a decision with its required `fault` and `fault_evidence`.
   A resume without them escalates and writes nothing.
2. The engine writes the evidence only after the resume's step, and any repair commit,
   are admitted.
3. The host validates the entire batch before writing its summary and artifacts to the
   admitted task.

A resume refused at either gate escalates. It leaves the task's prior summary and
artifacts unchanged.

- On a claimed run, the bytes go through the authenticated owner route.
- The handoff accepts no task selector or lifecycle edits.
- Invalid evidence refuses the decision and leaves the candidate for inspection.
- The blocked-task backstop excludes `resume` and does not accept this handoff.

### What the resumed phase receives

A final-recovery `resume` records its rationale and the failed step's refusal and output
before discarding stale checkpoints. The refusal and output are bounded the way final
recovery's own input is: 64 KiB, keeping head and tail. So the resumed agent's turn stays
within provider limits.

- The resumed top-level phase and its nested activities receive this typed
  `final_recovery_resume` input. That holds in claimed pipelines and after a process
  restart.
- `agent_implement` addresses that repair mandate first.
- The saved context is passed unchanged, including any literal template tokens in its
  text.
- Later phases do not inherit it.
- Run-show recovery attempts include the resume rationale in their detail.

How a resume treats a candidate that was already published, and how completion retries
before final recovery, are under [Completion and final recovery](28-crew-recovery-details.md#completion-and-final-recovery).

## When final recovery keeps a task blocked

### How many requeues final recovery may make

A final-recovery `requeue` is bounded to two per task in 24 hours. Past that, the decision
is refused and the task stays blocked. The bound has no configuration key.

A completion retry can inherit a pull request while the task still names the original
publisher. If the recovering run and the latest delivery do not both match the bound
publisher, final recovery keeps the task blocked and preserves the existing pull request.
After the runs stop and claims clear, verify the pull request and its head. If only the
base needs updating, use `orbit.workflow` action `refresh` on the blocked task.

Before it escalates, final recovery runs bounded mechanical steps: resume the run, rerun
CI, requeue. A deterministic recheck settles a block whose pull request merged outside
Orbit, whose base check went green, or whose infrastructure cleared. It also archives a
blocked delivery-automation attempt superseded by a scheduled or minted retry, or by a
settled coverage receipt.

What remains waits in `blocked` behind a decision card. The card has a summary, two or
three options with consequences, and a recommendation. An operator answers it. The answer
applies the option and moves the task out of `blocked` in one operation.

### Requeue once a condition clears

A final-recovery `requeue` can carry an `after` condition. The task goes to backlog and
spends one retry from the same bound. Admission then waits for one of these:

| Condition | Admission waits for |
|---|---|
| `task: <id>` | That task, named in `blocked_by`, to reach `done` |
| `provider: <name>` | That provider's hold or live usage limit to expire |
| `base_green` | Passing required checks on the base branch |

Completion recovery selects `base_green` itself when a required check failed on both the
candidate and the current base tip. A detached baseline refresh updates the cached check
observation. Attention, admission and the clock tick read that cache.

### See and answer a waiting task

`orbit attention --kind final_recovery_wait` shows each standing wait, with its
condition, reason and expiry.

A wait opens a decision only when the shared retry bound is spent, or when it reaches
`workflow.final_recovery_wait_hours` with its condition still outstanding. That key
defaults to 24 and allows 1–720. The request carries the recent wait history.

A seat with `answer_triage` can answer a final-recovery wait request only when all of
these hold:

- the request has no human action;
- the request risk tier (the highest risk across offered answers) and the recommended answer's risk are routine or reversible;
- the recommended answer does not archive, reject or land the task.

A non-recommended archive is reversible and does not block the answer. A non-recommended reject or land is irreversible, so it raises the request risk tier and blocks the answer.

The resident may choose only the recommended answer.

### A wait on a published pull request

A published-PR wait review carries a human action, so an operator must answer it. A
resident grant alone cannot settle either option.

| Option | Effect |
|---|---|
| **Keep blocked** (recommended) | Leaves the task blocked and keeps its pull request |
| **Requeue — resume the pull request** | Returns the task to backlog, so its next run resumes that pull request. Refused until every required check on the pull request's recorded head has passed |

Across read surfaces (the dashboard, CLI `orbit decision show`, MCP `orbit.decision`, and attention), Orbit displays these open final-recovery answers as **Leave it stopped** and **Try again**; stored records retain the underlying labels (**Keep blocked** and **Requeue — resume the pull request**).

The recommendation to keep the task blocked holds only while the requeue cannot go
through. Orbit checks again when **Keep blocked** is pressed. Once the requeue can go
through, it refuses that answer, records nothing and leaves the request open. To keep
the task blocked then, leave the request unanswered.

To requeue once the base is green:

1. Rerun the pull request's failed required checks.
2. Have the operator answer `done`, or run
   `orbit task requeue <id> --reason '<why the candidate can continue>'`.

To start over instead, discard the candidate with
`orbit task requeue <id> --discard-candidate --reason '<why the candidate should be discarded>'`.

### A run that pushed without a pull request

A run that pushed without an authenticated pull request, for example when `pr_open`
failed, gets a different review. It also needs an operator. It offers only **Keep
blocked**. Once the run stops, if the read-only resume check permits it,
`orbit job resume <run>` creates a new run in the stopped run's retry lineage,
using the named run's checkpoints. If the check is unavailable or refuses resume,
inspect the run first.

Ordinary publication requeue always needs a successful `pr_open` checkpoint, so it
cannot adopt this publication. The failed-open exception applies only to explicit
source repair: the failed source run must already carry operator source-repair input
and an authenticated failed `pr_open` attempt.

To start over instead, discard the candidate with
`orbit task requeue <id> --discard-candidate --reason '<why the candidate should be discarded>'`.
That route does not resume the stopped run; the next run implements fresh.

### An interrupted run

When final recovery parks an interrupted run, its decision keeps the task blocked. It
offers no answer that returns the task to `backlog` without a rewrite: a requeue, a crew
change, a re-pilot or a split. None of those can adopt an interrupted source.

When every answer is stripped, `dismiss` (keep blocked) is the only answer. The decision
names `orbit job resume <run>` for after the original worker stops. The resume admission
checks still apply.

### What an escalation records

An escalation records `act = "reversible"` for an Orbit operation within the workspace
seat's rights, or `act = "authority"` for an act outside Orbit. Code records refused
recovery steps and exhausted retry bounds as reversible.

### The retired triage routine

The seeded `blocked_task_triage` routine and its `block_escalated` trigger are retired. A
`blocked-task-triage-*` routine file loads inert, and `orbit workspace sync` retires a
seeded copy. See
[final recovery](../../plugin/skills/orbit-setup/references/automation-built-in.md#built-in-final-recovery-of-blocked-tasks).

