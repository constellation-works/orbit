---
type: design
summary: "Spec: who may post, update and close fleet notices (operator, orchestrator, managed agent), and the size, rate and open-count limits"
last_validated: 2026-11-15
title: Spec — Notice authority and limits
owner: claude
status: Draft
feature: fleet-notices
tags: [fleet-notices, spec, security]
related_features: [fleet-notices, policy-sandbox, federated-mcp]
related_artifacts: [ORB-21207]
created_date: 2026-11-01
---

# Spec: Notice authority and limits

Managed agent activities that opt into brief delivery read notices, so posting one can place a
fleet-wide message in other agents' prompts. The rules below decide who may post, in which scope
and kind, for how long, and who may close what.
The poster class is derived by the owner from the caller's session; a caller cannot choose it.
Reading is open to every caller that can reach the workspace. Holding a notice tool never grants
anything else: a notice cannot authorize a tool, a path, a status change or a skipped gate.

## Why This Exists

Without these rules a single confused or prompt-injected agent could broadcast instructions to the
whole fleet, impersonate the operator, close the operator's incident notice, or flood the board.
The guardrails bound each of those: agents post only about their own task with evidence, only in
their workspace, for at most a day; nothing but the operator can close the operator's notices; and
every class has size, rate and open-count limits.

## Poster classes

The owner resolves the class once per call, from the same caller resolution every governed
operation uses (`CallerEnvelope`, `crates/orbit-common/src/governance/authorization/caller.rs`):

| Class | Resolved when | Recorded `author` |
|---|---|---|
| `operator` | the caller holds the `Operator` capability and is not bound to a managed run (interactive CLI, an `orbit mcp serve --operator` session, the dashboard's operator session) | `class: operator`, `machine_id` |
| `agent` | the caller has a validated worker binding (`WorkerInvocation`) or a host-attested activity binding. The bound task is the only task it may act for | `class: agent`, the bound `task_id` and `run_id`, the run's crew and model |
| `orchestrator` | an `Agent`-capability session **not** bound to a managed run that carries orchestrator attribution: `orbit mcp serve --orchestrator <crew>`, or a per-call `orchestrator` naming a configured crew | `class: orchestrator`, `crew`, `model` |
| refused | anything else: an unbound agent session without orchestrator attribution, an unknown caller | — (`notice_poster_unidentified`) |

Order matters: a run-bound session is `agent` even if it also carries orchestrator attribution.
Managed worker sessions have `Operator` removed when the binding is installed; an unbound session
with `Operator` capability resolves as `operator` before orchestrator attribution. The `by` field
of the original direction is this `author.class`; the input has no field that sets it.

Nested CLI and MCP notice mutations use the run's peer-authenticated broker. The broker
checks the activity's tool policy and supplies its own job-run and task binding. A resident
cycle may resolve its single mandate from an attested run alone. Worker calls use the
validated owner route. Managed invocations without one of these trusted associations
refuse the write. This includes unsandboxed nested calls without a validated worker binding.
Process metadata can identify a managed route for refusal or routing. The host binding
decides the run and task that may act.

**Honest limit.** Orchestrator attribution is self-declared today ([ORB-11313] made it
attribution, not a grant). So `orchestrator` is "an unmanaged agent session that says which crew
it is", the same trust the task-filing surface already extends. The operator-only rights below do
not depend on it; the orchestrator rights are deliberately the ones a mistaken unmanaged session
could exercise without lasting harm (everything expires within the orchestrator caps).

## Rights

| Action | `operator` | `orchestrator` | `agent` |
|---|---|---|---|
| Post `scope: workspace` | yes | yes | yes, home workspace = the bound task's workspace only |
| Post `scope: global` | yes | yes | no (`notice_scope_refused`) |
| Post `kind: incident` / `info` | yes | yes | yes |
| Post `kind: maintenance` | yes | yes | no (`notice_kind_refused`) |
| Post `kind: warn` | yes | yes | only a resident cycle ([below](#resident-mandates)) |
| Expiry cap | [notice-record](./notice-record.md#expiry) | same | same (24 h) |
| Must carry `linked_task` or ≥1 `evidence` | no | no | yes (`notice_evidence_required`) |
| Update an open notice it authored | yes | yes | yes, same bound task |
| Update another's open notice | yes | yes, when the author is `orchestrator` or `agent` | no (corroborates) |
| Close a notice it authored | yes | yes | yes, same bound task |
| Close another's notice | yes | yes, when the author is `orchestrator` or `agent` | no (`notice_close_refused`) |
| Close an `operator` notice | yes | no | no |

An agent's `linked_task` may be its own bound task or any task held by the same owner host,
typically the fix it found or filed; its `evidence` may cite its run. An agent may not post on behalf
of another task, and the input has no field to name one.

## Resident mandates

A resident cycle posts as the `agent` of its mandate's assignment task, so every cycle of one
mandate is the same author and may replace and close what an earlier cycle posted. The trusted
run binding (a resident cycle run naming that assignment) marks the poster as a resident, never
input. A resident differs from other managed agents in these ways only:

- **Status line.** The key `resident:<mandate id, lowercase>:status` holds the mandate's one live
  `info` notice. Each cycle posts it again and the post replaces it in place. Orbit sets its
  expiry to twice the mandate's heartbeat from that post, and refuses an expiry in the request,
  so a mandate that stops cycling lapses instead of looking alive. A control action replaces the
  line too: `pause` and `takeover` leave an open line saying so for 7 days. `stop` (including a
  deadline stop) posts a stopped line and immediately closes it. `resume` and `release` leave a
  line that lapses like a cycle's.
  While paused, taken over or stopped, a still-admitted cycle's status post returns the existing
  line unchanged, including its expiry; the cycle may still checkpoint and finalize. After
  `resume` or `release`, cycle posts replace and refresh the line normally again.
- **Warn.** A resident may post `warn`, one per blocker. Without a `dedupe_key` the key is
  `resident:<mandate>:` followed by the usual derived key (`task:<linked task>` or the slugged
  title). It lasts 72 hours from each post that renews it, at most 7 days. Within 24 hours of its
  last update, the same warn is suppressed only when its expiry request also matches the latest
  write. The request is compared as sent, so the same relative `expires_in_hours` value or absolute
  `expires_at` value is unchanged; changing the relative duration, absolute instant or request form
  applies a valid new expiry and counts another report. A suppressed restatement leaves expiry,
  update time and reports unchanged ([notice-record](./notice-record.md#expiry)). After 24 hours, a
  valid restatement follows the ordinary update path and counts another report. The cycle closes the
  warning when the blocker clears. A choice between options is raised as a decision request and
  cited as `decision` evidence.
- **Reserved keys.** Keys under `resident:` may be written only by the mandate they name; any
  other poster is refused with `notice_invalid_field`.
- **Limits.** No linked task or evidence is required. A mandate can hold 10 open non-status
  asks: a warn and the `resident:<mandate>:escalated:*` incident it escalated into count as one.
  Its mandatory status line is exempt from that per-mandate count. All open notices,
  including the status line, still count toward the 20-per-workspace limit. The rate is 30 posts
  an hour per mandate.
- **Close.** The cycle guard admits `orbit.notice.close`; the close still admits only notices the
  mandate's own cycles posted, and no agent can post `maintenance`, so a cycle cannot lift the
  maintenance notice that narrows it.

The resident wake digest leaves out every notice under `resident:` and every notice the mandate's
own cycles posted. A status line changes every cycle and lapses by design, and a cycle's own warn
is not news to it; counting either would wake the mandate at its cadence floor. An answered
decision request still wakes it.

The workspace owner can close a PR warning on its sweep with the system cause
`linked_pull_request_task_finished`. The warning must link a task that the owner can read and
cite that task's recorded PR as evidence. See the [record rules](./notice-record.md#materializing-closure)
for eligibility. System closure does not grant another caller permission to close a notice by hand.

## Re-posting an open subject

A post whose dedupe key matches an open notice ([notice-record](./notice-record.md#dedupe)):

- **updates** when the poster has "update" right on the matched notice per the table above;
- otherwise **corroborates**: the content is untouched and only `reports` changes.

A [repeat](./notice-record.md#retries) of the notice's latest write is handled before these rules and
changes nothing they would change: for an editor and a corroborator alike it leaves content,
`expires_at` and `updated_at` unchanged, applies no expiry request, and is checked before expiry
validation, so it is never refused with `notice_expiry_invalid` — including a lost-reply retry
whose absolute `expires_at` is now less than 5 minutes ahead; it still returns `updated` or
`corroborated`.

An update may widen `scope` from `workspace` to `global` only if the updater may post global; it
may never narrow a `global` notice another class authored. An update may change `kind` only within
the updater's allowed kinds. This is how an orchestrator promotes an agent-reported incident to a
fleet-wide one: it re-posts the same key with `scope: global`, which updates the agent's notice
(the author stays the agent; the audit row names the orchestrator).

## Limits

All values are fixed (`app/notice/limit.rs`); exceeding one refuses the post with
`notice_limit_exceeded` naming the limit, and writes nothing.

| Limit | Value | Applies to |
|---|---|---|
| `max_title_chars` | 120 | every post |
| `max_body_bytes` | 4096 | every post |
| `max_evidence` | 8 | every post |
| `max_open_per_workspace` | 20 | effective-open notices with this home workspace, all classes |
| `max_open_global_per_owner` | 10 | effective-open `global` notices across one owner host's workspaces |
| `max_open_per_agent_task` | 2 | effective-open notices authored by one bound task |
| `agent_posts_per_task_per_day` | 5 | posts (including corroborations, excluding [repeats](./notice-record.md#retries)) by one bound task in 24 h |
| `orchestrator_posts_per_hour` | 30 | posts by one orchestrator crew per owner host, excluding [repeats](./notice-record.md#retries) |

Operators are bounded by the open counts and sizes but have no post rate. Counts are computed in the
posting transaction against effective state, so an expired notice frees its slot without a write.
A repeat counts against no limit and is never refused by one. Closing is not rate-limited.

## Refusals

Refusals from the core post and close use cases are typed errors with stable codes and leave an
audit row with target type `notice`. Input parsing or argument-conversion refusals can occur before
those use cases run, so they do not leave a notice-use-case audit row. The target id is present when
the use case can resolve or create one. These core refusals do not partially apply:

`notice_poster_unidentified`, `notice_scope_refused`, `notice_kind_refused`,
`notice_evidence_required`, `notice_expiry_exceeds_cap`, `notice_expiry_invalid`,
`notice_limit_exceeded`, `notice_close_refused`, `notice_not_found`, `notice_invalid_field`,
and the federated `capability_refused` when a replica receives a write
([notice-federation](./notice-federation.md#writes)).

## Invariants

- The poster class is never read from input.
- No notice field is consulted by any authorization, admission, review or validation decision in
  v1. The only planned reader that acts on a notice is the dispatch-hold extension, which reads
  only `operator`- and `orchestrator`-authored `maintenance` notices
  ([2_design.md §7](../2_design.md#7-extension-point-maintenance-dispatch-hold)).
- A managed agent's notice always names its bound task and run, so every agent-authored word in
  another agent's brief traces to one run.

## Agent Signature

claude (claude-opus-5-5), 2026-11-02, [ORB-21207].
