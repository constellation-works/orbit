---
title: Human decision channel — Decisions
owner: claude
created_date: 2026-11-07
updated_date: 2026-12-20
last_validated: 2026-11-28
status: Draft
feature: human-decision-channel
doc_role: decisions
type: design
summary: "Decisions: a decision's effect runs on the host that owns its request, a plugin's effect is never written under the human's label, plugin-raised requests are human-only by construction, the channel's notice is the fleet notice, and a surface that shows past answers gives them no authority; approved with decision routing: one routing table for every gate, the asker never settles its own question, a reader settles only on an agent's kinds, a wait raises no request, and a session holds rights only as an attended shift; approved with landing stop requests: a stop Orbit assigns to the operator is raised, not only recorded"
tags: [human-decision-channel, plugins, distributions]
paths: ["crates/orbit-core/src/app/task/decision/**", "crates/orbit-types/src/task/decision/request/**", "crates/orbit-web/src/api/decisions.rs"]
related_features: [plugins, distributions, operator-attention, application-approvals, state-compatibility]
related_artifacts: [ORB-22824, ORB-33806, ORB-34192]
---

# Human decision channel — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

The three entries below govern plugin-raised decision requests
([2_design.md](./2_design.md) §12, originally drafted in [ORB-22824] and updated for
[distributions](../distributions/1_overview.md)). They bind once Daniel accepts that
design. All three are standing rules (Door 2): each governs every future gate, plugin,
distribution or host this channel gains.

## A decision effect runs on the host that owns its request

**Recorded:** 2026-11-07 · [ORB-22824] (updated 2026-11-28 for distributions)

### Context

A decision request is task history, so it lives on the host that owns the task's
workspace. Answering it is a coordination write that a replica checkout or claimed
worker is refused (`coordination_task_write_refusal`). A plugin's effect must run where
the plugin and its workspace data live. The alternative was a forwarded apply: the owner
host records the human's answer, then asks another host to run the effect over a
host-to-host route. That would move delegated-human authority across hosts and add a
cross-host write path with its own failure modes (partition, lost outcome, double
apply).

### Decision

Raise a request only on a task whose effect can run on the same host, and refuse the
raise when it cannot. Never forward an answer or an apply to another host. When work
needs a decision whose effect belongs on a specific host, raise the request on that
host, against a task in a workspace that host owns. Do not move the effect. This
applies to every future gate, plugin, distribution and channel.

### Consequences

- Every decision's authority record, apply and audit sit in one host's history. A
  partition delays a decision and never splits it.
- Distributions and Orbit-plane plugins align naturally with this rule: their
  workspace, plugin install, secrets, channel and data live on the same owner host.
- Cost: a host without a registered channel has no email reach. Federated `orbit
  attention` reads can discover an open request and display a command for each answer,
  but the read itself does not record an answer. The answer must be submitted on the
  owner host through its dashboard or CLI; if that host registers its own channel,
  `decision-mail` is another owner-host answer surface. One mailbox does not forward
  answers across different owner hosts.

## A plugin's effect is never written under the human's label

**Recorded:** 2026-11-07 · [ORB-22824]

### Context

When a human answers a plugin request, something must carry the answer into the
plugin's effect. The alternative was to mint the apply call's callback session with
the human's writer label, so the plugin's callback writes read as the human's (the
direction ORB-22824's brief first sketched). That would make plugin-authored history
entries indistinguishable from human ones, and it would pass every guard that keys off
a non-automation writer, `operator_resolution` among them. That is the gap §3.1
closed for transports. A plugin's callback sequence is plugin code: the human approved
an outcome, not each write the plugin chooses to make on the way.

### Decision

Core records the human's authority exactly once, on the `decision_answered` entry it
writes itself. The writer is the human, with channel provenance. Any effect a plugin
or other non-core code performs on that authority keeps its own provenance and runs at
a ceiling the operator consented to. It carries a `decision` provenance field naming
the request and the answerer, never the human's writer label. This applies to every
future mechanism that runs non-core code on a human's answer.

### Consequences

- Audit reads in two steps, "daniel answered on the dashboard, then plugin `<ns>`
  applied under dr-…", and a human-writer guard can never be satisfied by plugin code.
- The apply ceiling is a separate, explicit operator consent (the apply-tool allowlist),
  not something inherited from the answer or from a distribution preset.
- Cost: a plugin whose effect must itself satisfy a human-writer guard cannot be
  expressed as a plugin request. That effect needs a core gate (as `resident_authority`
  and `script_grant` are), which is more core code for each such case.

## Plugin-raised requests are human-only by construction

**Recorded:** 2026-11-07 · [ORB-22824] (generalized 2026-11-28)

### Context

A plugin's apply tool executes arbitrary mutating domain effects at operator ceiling
within the plugin's grant, and core does not understand what those effects do. Letting
a plugin self-declare a lower risk tier (`routine` or `reversible`) so curated precedent
rules or future automation could answer its requests would let a raiser grade its own
blast radius — and for any plugin touching agent-readable state, standing automation or
external systems, automated answering creates a self-approval loop. (Previously this
rule was framed around Scribe memory proposals; Scribe belongs to the live-session
plane and is not a consumer, while the underlying invariant applies to every
distribution and Orbit-plane plugin.)

### Decision

Core fixes every `plugin_request` answer at `authority` tier at raise, whatever the
raiser declares, and excludes `plugin_request` from precedent auto-answer and precedent
consolidation. Lowering a specific future gate out of human-only requires a dedicated
design and explicit operator opt-in for that gate. This applies to `plugin_request` now
and to any future generic extension gate whose effects core does not interpret.

### Consequences

- `plugin_request` joins `resident_authority` and `script_grant` as human-only gates,
  and its answers never become precedent rules.
- Dream skill and runbook PRs keep using `review_approval`, which is already
  `irreversible` and human-only.
- Cost: every plugin-raised decision waits for a human, however routine. Volume must be
  controlled at the producer (caps, deduplication, digest batching), not by automated
  delegation.

## The channel's notice is the fleet notice

**Recorded:** 2026-11-28 · [ORB-29992]

### Context

Two things need the channel to send a message that owes no answer: a `warn` notice that has
stood unread, and condition triggers' `notify` action. The condition-triggers design asked
for a no-answer record in the decision store. Fleet notices already are such a record, with
a dedupe key, an expiry, a close, a dashboard view and an attention kind.

### Decision

Anything the channel sends that owes no answer is a fleet notice, selected by a state
trigger over the notice store. The decision store holds only requests a human can answer. A
new producer of such messages posts a notice; it does not add a record type or a transport.

### Consequences

- A notice shows once in `orbit attention` (`notice_open`) and never as an unanswerable
  entry among open decision requests.
- Condition triggers' `notify` needs a poster and no store of its own.
- Cost: `StateTriggerKind` gains a second permanent variant, `NoticeStanding`, beside
  `DecisionRequested`; a producer that is neither an agent nor an operator needs a system
  author in notice authority; and no single listing shows everything the channel has sent.

## A surface that shows past answers gives them no authority

**Recorded:** 2026-11-28 · [ORB-30021]

### Context

Closed requests become listable and searchable
([decision history](./specs/decision-history.md)). The reviewed corpus already says raw
answer history is not a rule, and that only a current curated rule may be cited or answer
a request. The alternative was to make the history itself useful to automation: publish
every human answer into the corpus and render the corpus, or let a matching earlier answer
pre-select the option on a new request.

### Decision

Any surface that shows, lists or finds earlier answers reads task history and is
read-only. It never answers, pre-selects, injects or blocks a request. An agent that finds
an earlier answer cites it in a new question and still asks. Reuse without a human goes
through a curated rule the operator set to `auto`, and through nothing else. This applies
to every later surface that shows past answers, a digest section or a brief block
included.

### Consequences

- The history view needs no review step and no publication, so it is complete the moment
  an answer is recorded.
- Cost: the operator can be asked a question that was already answered, and the view can
  show an answer the corpus has never published or a rule has since replaced, with nothing
  marking which one stands.

The operator approved the five entries below with [decision routing](./specs/decision-routing.md)
on 2026-12-07 ([ORB-33806]). All five are standing rules
(Door 2): each governs every gate, asker, reader and session this channel gains later.

## Every request routes through one table, by the kind of its answers

**Recorded:** 2026-12-07 · [ORB-33806]
**Note (2026-12-20):** Resident consensus and the `[consensus.decisions]` table referenced below were removed at Orbit 1.0.0 ([ORB-38938], [ORB-38939]); this entry stays as historical reasoning.

### Context

Three mechanisms each decided who answers a slice of requests: the risk tier (which requests
an automation could answer), the `answer_triage` right (one gate, one raiser, the recommended
answer) and the consensus lists (a seat's own calls and decisions). A request raised by a run
matched none of them and went to the operator whatever it asked. The alternative was a fourth
mechanism: a general `answer` right with routing rules of its own.

### Decision

Who answers a request is the `[consensus.decisions]` list of the kind of its answers. A new
gate declares how its answers get a kind; a kind in no list is `operator_only`; the floor is
code. No gate, right or plugin adds another routing rule.

### Consequences

- Readers, shadow, agreement figures, dispute and reversal are built once and cover every gate.
- A new kind is one enum value and one default list.
- Cost: the table named for consensus now also routes requests no seat raised, so its name
  undersells it, and a mistake in one list misroutes every gate that uses the kind.

## The asker never settles its own question

**Recorded:** 2026-12-07 · [ORB-33806]

### Context

An asker states the kind of each option it offers and marks one recommended. If a weak kind
could settle with no reader, an asker could label an option `routine` and have its own
recommendation applied. The plugin-request rule already refuses to let a raiser grade its own
blast radius.

### Decision

A request raised by a run opens at no lower than one reader, and the reader is never the
mandate, run or session that raised it. `no_approval` applies only to a seat's own tagged
decision, which is recorded at once and listed for veto. This applies to every asker and gate
added later.

### Consequences

- A mislabelled option still meets a second reader before it takes effect.
- Cost: a question whose answer really is routine waits for a seat's next cycle, and with no
  live seat it waits an hour and then reaches the operator.

## A reader settles only on an agent's kinds, and passes up the rest

**Recorded:** 2026-12-07 · [ORB-33806]

### Context

A request often offers an ordinary option beside a waiver or a change of scope. Routing by the
strictest option would send nearly every such request to the operator. Routing by the
recommended option alone would let a reader choose the waiver.

### Decision

A request opens at the list of its recommended answer. A reader may choose only an option whose
kind sits on its own list or a weaker one. When it judges that a stricter option is right, or
that the request is mislabelled, it passes the request up with its reason. A request moves
toward the operator and never away. This applies to every reader: a seat, a panel, an attended
session.

### Consequences

- An agent's wrong answer is always one that can be undone.
- The operator's queue holds what an agent judged to be the operator's, with a reason.
- Cost: when the right answer was the stricter option and the reader settled on the recommended
  one, the operator never sees the request; the loss is rework, and only the digest's
  off-recommendation and repeat sections can show the pattern.

## A wait raises no request

**Recorded:** 2026-12-07 · [ORB-33806]

### Context

A block that only waits (a red base branch, a quota that resets, a task that must land first)
was raised as a request with one answer and a human action that said to come back later. One
red base produced eight such requests in two days. The alternative was to let a seat answer
them.

### Decision

Work that waits on a condition Orbit can observe is requeued under a hold that names the
condition, and is admitted again when the condition clears. It becomes a request only when its
bound is reached. A request is for a choice or an act, never for the passing of time. This
applies to every later lane that would park work on a condition.

### Consequences

- One cause no longer becomes one request per task.
- A held task is listed with its hold, not among decisions.
- Cost: every wait needs a condition a machine can read; a cause Orbit cannot observe still
  becomes a request, and a stale observation delays the return by its refresh interval.

## A session holds a seat's rights only as an attended shift

**Recorded:** 2026-12-07 · [ORB-33806]

### Context

Supervising sessions answered requests and moved tasks through the operator override. The
record then named the operator for an agent's choice, with no scope and no ledger. The only
caller binding a process cannot claim by setting a value is the broker of a host-started
sandbox, which a chat session does not have. The alternatives were to permit the override for
sessions, or a server flag naming a mandate.

### Decision

A session exercises a seat's rights only by attending the seat: an admission the operator
gives for that session id, recorded in the mandate's authority record, with every call checked
by the resident guard and written under the session's own key. No mechanism writes a session's
act under the operator's or a human's label. This applies to every later interactive surface.

### Consequences

- A session's decisions are scoped, ledgered and named as the session's.
- One seat has one holder: a cycle or a session, never both.
- Cost: one operator admission per session and shift; a restarted session asks again because
  the session id is not stored; and the binding is an accident guard, not a boundary, against a
  process running as the same OS user.

The operator approved the entry below with [landing stop requests](./specs/landing-stop.md) on
2026-12-09 ([ORB-34192]). It is a standing rule (Door 2): it governs every later pass that
records a next step as the operator's.

## A stop Orbit assigns to the operator is raised, not only recorded

**Recorded:** 2026-12-09 · [ORB-34192]

**Principles:** CP-3 over CP-4: everything that waits on the operator is in one queue, at the price of a holder task for each stop. CP-1: a stop Orbit names as the operator's is never left where only a search finds it.

### Context

The owner landing wrote why it left a review pull request unmerged into the task's history and
named the operator as owner of the next step. Nothing carried the entry further. One such stop
stood for seventeen hours beside a resident that could only restate it. The alternatives were to
leave the stop to the attention list, which is read only when someone asks for it, or to widen
what a resident may repair.

### Decision

When a system pass records that the next step is the operator's, and the stop still stands
after the stall that makes it an attention item, the pass raises one decision request for it.
The request sits on a holder task of its own, so it never holds the work it asks about. It
applies nothing. The pass closes it when the stop ends. A stop that only waits raises none, by
the rule above. This applies to every later pass that writes an operator-owned follow-up.

### Consequences

- The decision queue holds every stop Orbit has assigned to the operator, with what was read and
  one recommendation.
- The recorded answers show which act each kind of stop gets, which is the evidence for giving
  an act to a seat or to the answer itself.
- Cost: one short-lived human-crew task per stop, and an answer that still leaves the act to
  the answerer.
- Cost: the request adds no reader. With the operator away it waits as the history entry did.

## Task References

- [ORB-34192] — designed landing stop requests and the rule that an operator-owned stop is raised.
- [ORB-33806] — designed decision routing and its five routing rules.
- [ORB-30021] — proposed the decision history view and this rule.
- [ORB-29992] — proposed sending standing notices through the channel as fleet notices.
- [ORB-22824] — initially designed plugin-raised decision requests with an apply callback and proposed these rules.
- [ORB-38938] — removed resident consensus in favour of the act route.
- [ORB-38939] — retired the `[consensus]` configuration table.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
