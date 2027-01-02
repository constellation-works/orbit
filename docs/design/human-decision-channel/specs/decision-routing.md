---
type: design
summary: "Spec: a decision request goes to whoever holds what the asker lacks — a wait raises no request and only operator-owned decisions reach the operator; the former resident-consensus routing table described in §3 was removed in v0.62.0"
last_validated: 2026-12-20
title: Spec — Decision routing
owner: claude
status: Accepted
feature: human-decision-channel
tags: [human-decision-channel, standing-residents, spec]
related_features: [standing-residents, resident-orchestrator, operator-attention, federated-mcp]
related_artifacts: [ORB-33806, ORB-34717, ORB-34718]
created_date: 2026-12-07
---

# Spec: Decision routing

A decision request goes to whoever holds what the asker lacks. An asker lacks one of three
things: a condition that is not yet true, a second reader with the workspace's context, or
something only the operator holds. The first raises no request. The second goes to a seat. Only
the third reaches the operator, and it is a closed list of kinds.

**Status.** The operator approved this design on 2026-12-07 ([ORB-33806]). Stage 1 implements
final-recovery waits and records the kind of act an escalation asks for. **Note (2026-12-20):**
resident consensus ([ORB-38938]) and the `[consensus]` configuration table ([ORB-38939]) were
removed in v0.62.0; nothing routes requests through `[consensus.decisions]`,
`consensus.shadow`, `orbit consensus stats`, or `resident:consensus` anymore. The §3 routing
table sections below stay as historical record of the approved design alongside the live
wait and answer-kind rules. Code
and documents were read at `397e90c18d` (agent-main, 2026-12-07). Figures are measured unless
marked as an estimate.

## Why This Exists

**The operator answers what the operator adds nothing to.** Read from the owner host: the latest
200 of the 315 decision requests in one workspace, raised 2026-11-15 to 2026-12-07.

| Measure | Count |
|---|---|
| By gate | `block_triage` 132, `agent_request` 50, `resident_authority` 18 |
| By state | answered 92, superseded 108 |
| Answered at `routine` or `reversible` | 66 of 92 |
| Of those 66, the recommended option taken | 59 (89%); `block_triage` 30 of 31 |
| Of those 66, answered with a note on the dashboard | 0 of 40 |
| Wait of those 40 dashboard answers | median 0.7 h, 90th percentile 9.4 h, 113 task-hours in all |
| `block_triage` answers that were "Done — requeue" | 19 of 31; 8 of them on two days had one cause, a red base branch |
| Answered at a higher tier, recommended option taken | 26 of 26 |

All 7 low-tier answers that went against the recommendation were one of two kinds: an exception
(two waived a QA criterion, one recorded a deviation from a standard, one allowed an exception
to the test rule, two accepted reduced coverage) or a change of scope. All 7 were tiered
`reversible`. The tier says how hard an answer is to undo. It does not say whose answer it is.

**The delegation that is built is not in use, and would not reach these requests.** On the owner
host `resident.seats` is `{}`, `resident.default_rights` is `[]`, `resident.keeper.enabled` is
`false`, and no resident mandate is live (the former `consensus.shadow` flag was removed with `[consensus]` in [ORB-38939]). If it were all on:

| Built path | Covers | Misses |
|---|---|---|
| `answer_triage` right ([mandate-and-authority](../../resident-orchestrator/specs/mandate-and-authority.md)) | A final-recovery `block_triage` request with no human action, low tiers, the recommended answer only | Every "Done — requeue" request (they carry a human action), every `agent_request`, any other answer. At most 12 of the 66 |
| Former consensus lists ([resident-consensus](../../_archived/resident-consensus/2_design.md#7-decisions-and-tags), removed in [ORB-38938]) | A call or a decision a seat itself raised (`consensus_call`, `consensus_decision`) | Every request a run raises. 182 of the 200 were `block_triage` or `agent_request` |

**The record does not say who decided.** 33 of the 92 answers are recorded as `operator` through
the CLI. Some were agent sessions using the operator override on the operator's word. The
resolution holds `answered_by` and `provenance` as free text (`DecisionResolution`,
`crates/orbit-types/src/task/decision/request/model/resolution.rs`), and neither marks the override. The
override's audit row names the operation and the process and carries no task or request id
(`crates/orbit-runtime/src/stored/authorization.rs`).

## 1. The rule

| The asker lacks | Who settles it | Mechanism |
|---|---|---|
| A condition: the base branch is red, a quota resets later, another task must land first | Nobody. The task waits and returns by itself | A requeue under a hold (§4) |
| A second reader: a choice between options an agent can weigh and undo | The seat of the task's workspace, never the asker | A routed request (§3) |
| Something only the operator holds | The operator | The decision queue, as today |

What only the operator holds is a closed list. Each line is a **kind**, and a kind is a value an
answer carries.

| Kind | An answer of this kind | Today |
|---|---|---|
| `irreversible` | Deletes, publishes, releases, tags, or archives, rejects or lands a task. Carve-out: a resident holding `archive_superseded` archives a queued task the base branch already resolved (§2) | Tier, exists |
| `spend` | Spends money or quota past a set budget | Tier, exists |
| `authority` | Changes who may decide or act: a grant, an allowlist entry, a credential, a sign-in | Tier, exists |
| `direction` | Sets or changes a design, a breaking change, scope, architecture or security posture | New |
| `exception` | Waives an acceptance criterion, or deviates from a standard or a rule the operator set. Carve-out: a resident holding `accept_shortfall` waives a partial criterion on a landed task (below) | New |
| `taste` | Turns on a preference of look, wording or naming that only the operator can state | New |
| `unknown` | Is not classified | Tier, exists |

The two kinds an agent may settle already exist: `routine` (no effect beyond the task, free to
undo) and `reversible` (undone at the cost of rework).

**The `accept_shortfall` carve-out.** A resident whose cycle holds the `accept_shortfall` right
may waive a criterion its implementer reported partial, on a task whose delivery has landed,
recording a reason and a follow-up for each
([mandate and authority](../../resident-orchestrator/specs/mandate-and-authority.md)). That
waiver is not an `exception` for the operator. A criterion reported unmet, a task not landed, a
task with an excluded tag and any wider waiver stay `exception`. The operator
approved this exception to the rule on 2026-12-10 ([ORB-34679]); [ORB-34717] built it.

`direction`, `exception` and `taste` are added to the per-answer `risk_tier` field
(`DecisionRiskTier`, `crates/orbit-types/src/task/decision/request/options.rs`). The field keeps
its name, because it is a persisted format; documents call its value the answer's kind. An
answer recorded before this reads as it does now.

## 2. Where a kind comes from

Core sets the kind wherever a machine can see it. An asker states it only where nothing else
can.

| Source | Rule |
|---|---|
| The option's action | As today for `block_triage`: `reject` and `land` are `irreversible`, `dismiss` is `routine`, a requeue, a rewrite or `archive` is `reversible` (`DecisionRequest::new`, `request/model/request.rs`); Stage 2 sets `archive` to `irreversible`, except a resident's archive under `archive_superseded` with recorded evidence (below) |
| The gate | As today: `review_approval` is `irreversible`; `proposed_approval`, `pilot_admission`, `resident_authority`, `script_grant`, `plugin_request` and retired `consensus_call` are `authority` |
| The task's tags | New. A request on a task tagged `design`, `breaking-change` or `security` is `direction` as a whole, whatever its answers say |
| The asker | For `agent_request`: one kind per option, as `risk_tier` is declared today. Omitted stays `unknown` |
| A reader | May raise a request's kind and never lower it (§3.3) |

**The `archive_superseded` carve-out.** Stage 2's `irreversible` archive stays operator-only
except for one case. A resident whose cycle holds the `archive_superseded` right may archive a
`proposed`, `backlog` or `blocked` task that no run owns and no open pull request is bound to,
when it names the superseding evidence (a commit on the workspace's base branch, or a `done`
task) and a one-line reason, and the task carries no hold, no human crew, none of
`no-auto-approve`, `breaking-change`, `security`, `design` and the tags
`workflow.approval_hold_tags` lists, and was not created by a human or
on an operator's request
([mandate and authority](../../resident-orchestrator/specs/mandate-and-authority.md#archiving-superseded-work)).
Core verifies the evidence and records it, the reason and the cycle's action key in the archive
note. That archive is not `irreversible` for the operator. Any other archive, every rejection and
every landing stay `irreversible`. The operator confirmed this carve-out on 2026-12-10
([ORB-34679]); [ORB-34718] built it.

An asker that marks a waiver `reversible` is the failure the sample shows seven times. Three
things stand against it: the raise guidance names the three new kinds with the sampled cases as
examples; a reader passes up what it recognises (§3.3); and until the lists go live the operator
still answers everything, with each reader's verdict recorded beside the operator's (§3.5).

## 3. One routing table (historical — retired in v0.62.0)

Resident consensus ([ORB-32037], removed in [ORB-38938] and [ORB-38939]) formerly routed a
seat's own decisions by tag through `[consensus.decisions]`, four lists from no reader to the
operator. This section preserves the approved design as history; no live runtime uses
`[consensus.decisions]`, `consensus.shadow`, `orbit consensus stats`, or `resident:consensus`.

### 3.1 The route

Every request records a route when it is raised: the existing `ConsensusCallRoute` (list,
deciding rule, reader, panel, leader term, `to_operator`). Today only the two consensus gates
carry one.

1. Each answer's kind, and each request-level kind (§2, task tags), is looked up in
   `[consensus.decisions]`. A kind in no list is `operator_only`.
2. A request-level kind sets a floor for the whole request.
3. Above that floor the request opens at the list of its **recommended** answer. With no
   recommendation it opens at the strictest list among its answers.
4. The asker never settles its own question. `no_approval` keeps its present meaning for a
   seat's own tagged decision: recorded at once and listed for veto. A request raised by a run
   opens no lower than one reader.

Shipped defaults for the kinds core defines, which the operator overrides in `[consensus]`:

| List | Kinds |
|---|---|
| `no_approval` | `routine` |
| `leader_approval` (one reader) | `reversible` |
| `quorum_approval` | none |
| `operator_only` | `irreversible`, `spend`, `authority`, `direction`, `exception`, `taste`, `unknown`. A partial criterion on a landed task is not `exception` for a resident holding `accept_shortfall` (§1), and an evidenced archive of superseded work is not `irreversible` for a resident holding `archive_superseded` (§2) |

The operator's own tags (`design`, `priority`, `release` and the rest) keep working as they do.

### 3.2 Who reads

| Request raised by | One-reader list | Quorum list |
|---|---|---|
| A seat (`consensus_call`, `consensus_decision`) | The leader, as today | The panel, as today |
| A run (`block_triage`, `agent_request`) | The seat of the task's workspace: it holds that workspace's rights and context | The operator. A panel for a run's request is not designed here |

- **No live seat.** The request waits one hour for the seat's next cycle, then goes to the
  operator. This is the existing reader window (`CONSENSUS_READER_TIMEOUT_HOURS`) and the
  existing rule for an empty seat.
- **An addressed wake.** A request waiting on a seat is already a wake item for that seat
  ([standing-residents §6](../../standing-residents/2_design.md#6-condition-wakes)).
- **Not the asker.** A seat does not read a request its own mandate raised, in this shift or a
  later one on the same seat. The existing refusal `consensus_self_answer` covers it. A request
  from a run the seat dispatched is not the seat's own: the worker asked, with the worker's
  context.
- **Same model family.** The route already records the asker's family and marks each verdict
  `same_family`. Nothing is refused on it; the figures show whether it matters.

### 3.3 What a reader may do

| Act | Rule |
|---|---|
| Answer | Any option whose kind sits on the reader's list or a weaker one. `checked` is required, as for every peer verdict today: the record ids it opened and what each confirmed |
| Pass up | When the right option is of a stricter kind, or the reader judges the request is mislabelled, it answers `pass_up` with the kind it sees and its reason. The request moves to that kind's list with the verdict attached. This generalises `add_tag`: a request moves toward the operator and never away |
| Nothing | After one hour the request goes to the operator, as today |

A reader's wrong answer is therefore always an option an agent may settle: it costs rework, not
loss. The operator's queue holds what a reader passed up, with one recommendation and the
reader's reason.

### 3.4 An answer is an act

A seat's answer has an effect, so two rights bound it.

- **`answer`**, a new right: the holder may answer a request routed to its seat. Without it the
  seat is not a reader and the request goes to the operator after the window.
- **The right that covers the option's action.** A requeue needs `dispatch`. A rewrite of the
  task's text is an ordinary task write. `dismiss` needs nothing more. An option whose action no
  right covers is not offered to the reader.

`answer_triage` is `answer` with its present narrower bounds. An authority record that holds it
reads as it does now. New defaults name `answer`, and `answer_triage` is removed once no live
record holds it; shifts last a day.

The answer applies as the seat, through the path a resident triage answer uses today
(`answer_final_recovery_triage_as_resident`, `decision/answering/record/entry.rs`), not through
`update_task_as_human`. For `agent_request` the effect is that the question's task completes
with the answer, which is what the retired model answer applied; that step returns as the
seat's.

| Recorded | Value |
|---|---|
| `answered_by` | `resident:consensus`, the existing peer actor. It is an automation actor: no guard that requires a human resolution accepts it |
| `provenance` | `resident <action key>`, where the key is `resident:<mandate>:<cycle>:<n>` |
| The verdict | The seat, the option, `checked`, `same_family`, and whether the option was the recommended one |
| The ledger | One `resident_action` row on the mandate, so a retried answer returns the recorded result |

| Refusal | When |
|---|---|
| `resident_right_refused` | The mandate lacks `answer` or the right the option's action needs, or its deadline has passed |
| `resident_scope_refused` | The task's workspace is outside the mandate's |
| `consensus_self_answer` | The mandate raised the request |
| `answer_above_list` (new) | The option's kind sits on a stricter list. The message names `pass_up` |
| An answer with no `checked` | As today |
| `resident_cycle_stale` | The cycle's lease has ended |
| `answer_not_applicable` | The gate is on the floor (§5) |

### 3.5 Shadow first

`consensus.shadow` already means: a reader records its verdict and the operator still decides.
It covers routed requests with no new setting. While it is on, nothing changes for the operator
except that each request shows the seat's verdict. `orbit consensus stats` gains a split by
gate.

Turning shadow off is the operator's act and the operator's bar. A starting bar, unmeasured:
at least 50 verdicts for each gate, agreement no lower than the operator's own rate of taking
the recommendation (89% in the sample), and no case where the reader settled on a weaker option
while the operator chose an option of an operator's kind.

## 4. A wait raises no request

Final recovery ends in a block and a request when it can do nothing more. Some of those blocks
only wait. Their request has one answer, "Done — requeue", and a human action that says to come
back later (`RaisedDecision::asking_action`, `app/task/final_recovery/plan.rs`).

Orbit already requeues one such class by itself: a block on a busy lock or store names its
condition, and the clock tick requeues the task when a probe passes, bounded per publication
(`app/task/transient_infra.rs`). It already holds work in the backlog on a condition in three
more places: a provider hold with an until-time, a `blocked_by` relation that gates admission,
and the `pr_auto_fix_base_red` hold on a landing.

The change: final recovery's `requeue` takes an optional `after`, and a wait uses it in place of
an escalation.

| `after` | The task returns to the backlog and is admitted when | Read from |
|---|---|---|
| `task: <id>` | That task is `done` | The `blocked_by` relation, as today |
| `base_green` | The base branch's required checks pass | The cached base state the attention projection keeps; no forge call on a tick |
| `provider: <name>` | The provider hold ends and no live gating usage limit holds that provider | The provider hold and the host's live provider-limit gate |

- **A machine names the wait where it can see it.** When the required check that failed on the
  candidate also fails on the base head, the block is `base_green` without asking the recovery
  agent. This is the cause of the 8 requests of 2026-12-05 and 2026-12-06.
- **Bounded.** A wait counts against the existing requeue bound for the task. Past the bound,
  or after a wait has stood 24 hours (a starting value), the block becomes a request to the
  seat with the wait's history.
- **Visible.** A held task shows its hold and what it waits on in `orbit attention`, as holds
  do today. It is not a decision and is not counted as one.
- **Asking for an act is still a request.** When final recovery needs an act and not a wait, it
  says whose: an Orbit operation a right covers goes to the seat as `reversible`; anything
  outside Orbit (a credential, a host, a bill) goes to the operator as `authority`. Escalations
  written in code set this in code: a refused step and a reached requeue bound are the seat's.

## 5. Every gate

| Gate | Kinds come from | Default holder | Reaches the operator when |
|---|---|---|---|
| `block_triage`, options | Each option's action, the task's tags | The workspace's seat | Passed up; the recommended option archives, rejects or lands; the task is tagged for `direction`; no seat in an hour |
| `block_triage`, asks an act | Final recovery says whose act (§4) | The seat, or nobody for a wait | The act is outside Orbit |
| `agent_request` | The asker, per option; the task's tags | The workspace's seat, never the asker | An operator's kind is recommended or passed up; `unknown`; no seat in an hour |
| `consensus_call`, `consensus_decision` | Retired ([ORB-38938]) | Read-only history only | — |
| `pilot_admission` | `authority` | The operator. A seat clears a hold by correcting the task and re-piloting under `dispatch`; approving against a hold is an `exception` | Always, for the verdict |
| `proposed_approval`, `review_approval` | `authority`, `irreversible` | The operator. The request is raised only by the channel's digest. The act itself (a move to `backlog`, a landing) is a call, bounded by `promote`, `promote_held` and `merge` | Always, for the request |
| `resident_authority` | `authority` | The operator: it is on the operator-only code floor | Always |
| `script_grant`, `plugin_request` | `authority` | The operator, by the recorded rule that plugin-raised requests are human-only | Always |
| `model_answer_review` | Retired | Refused `answer_not_applicable` | — |

The floor in `crates/orbit-common/src/governance/floor.rs` is unchanged. No
list can move a floor gate.

## 6. Who fills a seat

A seat is filled by a mandate. What makes a mandate's calls trustworthy is how Orbit knows a
call comes from it.

| Binding | How Orbit knows the caller | Exists | Strength |
|---|---|---|---|
| A resident cycle | The authenticated broker ([ORB-26169]) socket checks kernel peer credentials against the sandbox the host started (`cw_sandbox::broker`, anchored in `host/plugin/broker/mod.rs`); the run id comes from the host's dispatch record, never from the request | Yes | The caller cannot claim it by setting a value |
| An MCP session | A session id the server process mints at start and keeps in memory; capabilities fixed by the server's start flags; the client's own name recorded as a claim (`crates/orbit-mcp/src/adapter/`) | Yes | Whoever starts the server chooses its flags. No stored session record exists |
| The operator override | One environment variable | Yes | An accident guard by its own description, not a boundary |

**An interactive session cannot be bound to a mandate today.** The guard admits a right-gated
call only from the broker of a live `resident_cycle_pipeline` run
(`admit_resident_cycle_call`, `app/resident/guard/grant.rs`). A session has no host-started sandbox
and no run.

### 6.1 The resident shift is the default holder

Stages 0 to 4 (§9) need no binding for sessions. The reader is the seat's resident cycle, bound
by the broker. A supervising session keeps the manager's verbs it has now: relay the operator's
words, pause, wake, stop, take over.

### 6.2 An attended shift, if the residue calls for it

A supervising session that must answer under its own name does so by attending the seat. It is
designed here and built last, only if sessions still reach for the override after stage 4.

- **Asking.** `orbit.resident.control` `takeover` gains `attend`. Attending gives the calling
  session the mandate's rights, so it follows the widening rule: it applies at once only from
  the operator at a terminal naming the session; any other caller raises one
  `resident_authority` request ("let session S attend seat W until D"), which is on the floor.
  The operator answers once per session and shift. Rights are not chosen again: they are the
  seat's, from `resident.default_rights`.
- **Bound to.** The MCP session id the server minted, recorded in the authority record with the
  decision that admitted it and the session's own claim of crew and model, marked as a claim.
- **While attended.** The mandate is `taken_over`, so no cycle runs: one seat has one holder. A
  right-gated call from that session passes the same guard as a cycle's: scope, deadline,
  rights, the consensus lists, one ledger row. Its action key is
  `resident:<mandate>:attended:<n>`. It is never recorded as the operator or as a human.
- **Ends.** `release`, the deadline, a stop, or the end of the server process. The id is not
  stored, so a restarted session asks again.
- **Strength.** The session cannot choose its id through a tool call, and the admission comes
  from the operator through the dashboard's operator session. A process running as the same OS
  user can still forge an id on purpose. That is the strength of every Orbit caller check short
  of the broker (STD-05 §R5), and it is stated as such.

A stronger form exists for a terminal session and is not designed here: Orbit starts the
provider's interactive CLI inside the cycle's sandbox, so the broker binds it.

## 7. What the operator reads

| The operator wants | Reads |
|---|---|
| What waits on them | The decision queue. It holds the operator's kinds, what a reader passed up with its reason, and what no seat read in time |
| What seats settled | `orbit resident digest`, `consensus_settlements` (historical): formerly one line per routed answer with the gate, the seat, `checked` and `same_family` |
| Where a seat left the recommendation | A new digest section, `off_recommendation`, in full. In the sample this is where the operator's answers differed from an agent's |
| How much went where | A new digest block, `routing`: counts by gate and outcome (settled by a seat, passed up, timed out to the operator, waited and returned with no request) |
| What keeps being asked | A new digest section, `repeats`: a category answered the same way five times in the window (a starting value). It becomes a curated rule the operator sets to `auto`, or the ask is removed from the instruction that raises it |
| To overturn one | `orbit decision reverse`, the operator's command, as for a peer settlement today. A routed answer records the status it changed, so reversal reopens the request and restores that status if no run has started since. If one has, the reversal is a mark and a new order follows |
| Whether seats judge as the operator would | Former `orbit consensus stats` (removed in [ORB-38937]) |

A seat may dispute another seat's routed answer as it may dispute any peer settlement today.

The override is marked. An answer or a status move made through the operator override records
`override: true` on its resolution or history entry, with the id of the audit row the override
already writes. The caller's provenance is known at the call (`CallerProvenance`,
`crates/orbit-common/src/governance/authorization/caller.rs`).

## 8. Recorded rules this changes

| Record | Today | After |
|---|---|---|
| `answer_triage` ([mandate-and-authority](../../resident-orchestrator/specs/mandate-and-authority.md)) | A resident answers only a final-recovery triage with no human action, with the recommended answer | `answer`: any option at or below the seat's list, on any routed gate |
| [§11.1](../2_design.md#111-request-options-risk-tier-and-category) | Five tiers and `unknown`; only `routine` and `reversible` could be answered without a human | Three more kinds; who answers is the list of the kind |
| Final recovery | A wait is an escalation with a human action | A wait is a requeue under a hold |
| [The manager is a relay, not a delegate](../../_archived/resident-consensus/2_design.md#13-recorded-decisions-this-changes) | A seat may answer another seat's request | A seat may also answer a run's request in its own workspace |
| Unchanged | The operator-only code floor; plugin-raised requests are human-only; a surface that shows past answers gives them no authority; narrowing is free and widening needs the human | — |

## 9. Delivery

One stage at a time. Each shows something before the next starts.

| # | Stage | Shows |
|---|---|---|
| 0 | **Turn on what is built.** The operator's act, no code: seats, the keeper, default rights that include `answer_triage`. Shadow stays on | How many requests the built path settles. The sample's ceiling is 12 of 66 |
| 1 | **Waits.** `requeue` with `after`; the base-red check in code; whose act an escalation asks | The "Done — requeue" requests stop: 19 of 31 triage answers in the sample |
| 2 | **Kinds and routes, logged.** The three kinds, the task-tag rule, the raise guidance, a route on every request, the override mark. Nothing is routed | How many requests each list would take, and how askers label options |
| 3 | **Readers in shadow.** `answer`, the seat as reader for a run's request, `pass_up`, stats by gate | Agreement between seats and the operator, by gate and by `same_family` |
| 4 | **Live (superseded by removal).** Resident consensus and `[consensus]` were removed in [ORB-38938] and [ORB-38939]; this stage was not shipped | — |
| 5 | **Attended shifts** (§6.2), only if sessions still use the override | Override use falls to the operator's own |

**Cost.** A routed request wakes its seat at the cadence floor. The sample had about nine
requests a day and four answers a day in one workspace, so this is a handful of added cycles a
day at the measured 1 to 7 model minutes each (estimate). Each addressed request adds one entry
to the reader's brief. Proposed bound: the brief carries at most 20, oldest first, with a count
of the rest (STD-06 §R17).

**Outside Orbit.** A session-coordination layer may keep its own record of who may decide. Orbit
reads only its own authority records and never that layer's files. Such a layer can compare the
two and report a seat whose rights differ. Its entries that exist only to permit the operator
override can go once stage 5 is live.

## 10. Alternatives rejected

| Alternative | Why not |
|---|---|
| An `answer` right with its own routing rules | A second table beside the former `[consensus.decisions]` table (retired in [ORB-38939]). One table already had lists, readers, shadow, stats, dispute and reversal |
| Apply the recommended option to every low-tier request | The 7 cases where the operator's answer mattered would have been settled the other way, and the asker would grade its own request |
| Route by the strictest answer | A request with one waiver among its options would always reach the operator, though the recommended and usual answer is not the waiver. The reader's `pass_up` covers that case |
| Let agent sessions use the operator override | The record says `operator` for an agent's choice, with no scope and no ledger |
| A server flag that names a mandate (`orbit mcp serve --mandate`) | Whoever writes the client configuration chooses it, and one configuration serves every session of a project, so every session would hold the seat |
| Orbit reads a coordination layer's grants | Two authority records, and core would depend on a plugin's file |
| Bring back the model answerer | It predicted an answer from precedent and was removed with the configuration simplification of 2026-11-08 because no host had enabled it ([ORB-22808]); no result against it is recorded. A seat differs: it reads the workspace's records, holds rights for the option's act, and leaves `checked` |
| A faster queue for the operator | The operator took the recommendation 89% of the time and wrote no note. Reading is the cost |

## 11. Concerns & Honest Limitations

- **A mislabelled option is the main risk.** Core sees an action, a gate and a tag. It does not
  see that an `agent_request` option waives a criterion. That rests on the asker, then the
  reader. Shadow measures both before anything goes live.
- **After shadow is off, agreement is no longer measured.** The signals left are
  `off_recommendation`, disputes and reversals. Turning shadow back on for a week measures it
  again; no sampling mechanism is added.
- **A reader's comprehension becomes a boundary** for run-raised requests, as it already is for
  held calls. It is bounded by the lists, by rights, and by the rule that a reader settles only
  on an agent's kinds.
- **An empty seat adds an hour** before a request reaches the operator. With no seats
  configured, every routed request waits that hour. Stage 0 comes first for this reason.
- **`base_green` is as fresh as the cached base state.** That cache's refresh rate is not sized
  here.
- **The attended binding is not a security boundary.** See §6.2.
- **One owner host.** Seats, lists and the leader are one host's.
- **Every number called a starting value is unmeasured.**

**Not checked.**

- The other 115 requests of that workspace, and every other workspace.
- Which of the 33 `operator` answers were the operator's own.
- How many low-tier requests carried an option of an operator's kind that was not chosen.
- The admission code behind backlog holds, beyond its module documentation.
- Whether each client session starts its own MCP server process. If several sessions or
  subagents share one, they share its session id, and an attended binding would cover them all.
- Whether a provider's interactive CLI sets Orbit's agent identity variables. If it does not, a
  bare CLI call from a session is recorded as the OS user. That is a gap in the record today,
  outside this design.
- The human-crew completion gate that a seat's `agent_request` answer must pass.
- Statements about the caller, broker and guard code come from one read of the cited files. No
  test was run.

## Task References

- [ORB-33806] — this design.
- [ORB-22808] — removed decision assistance with the configuration simplification.
- [ORB-32037] — designed standing residents and the former resident consensus feature (removed in v0.62.0, [ORB-38938]).
- [ORB-38938] — removed resident consensus in favour of the act route.
- [ORB-38939] — retired the `[consensus]` configuration table.
- [ORB-38937] — removed the `orbit consensus` command and its app.
- [ORB-26169] — the authenticated resident broker.
- [ORB-34717] — carved a resident's `accept_shortfall` of a partial criterion on a landed task out of `exception`.
- [ORB-34718] — carved a resident's evidenced `archive_superseded` archive of superseded work out of `irreversible`.
- [ORB-34679] — records the operator's approval of both carve-outs.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
