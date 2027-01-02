---
title: Operator Acts — Decisions
owner: claude
created_date: 2026-12-10
updated_date: 2027-01-01
last_validated: 2026-12-10
status: Accepted
feature: operator-act
doc_role: decisions
type: design
summary: "Standing rules for acts: an approval supplies the caller and never a second path, the approver reads Orbit's rendering before the raiser's, act approval is separate from question routing and has one switch and one rule, a machine approval is never a person's, and code runs unconfined only on the operator's consent and never from a glob through a shell."
tags: [operator-act, human-decision-channel]
related_features: [human-decision-channel, script-steps]
related_artifacts: [ORB-34865, ORB-33806, ORB-22824]
---

# Operator Acts — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

Every entry below was approved with the design on 2026-12-10 ([ORB-34865]). Each is a standing rule (the second door of the admission test), written
before anything was built.

## An approval supplies the caller, never a second path

**Recorded:** 2026-12-10 · [ORB-34865]
**Principles:** CP-3 over CP-4: one guarded entry point for each effect, at the cost of an act that can fail after it was approved.

### Context

An answer that performs an effect can do it two ways. It can carry its own implementation of
the effect, or it can call the entry point the command line and the dashboard already call.
Landing stop requests apply nothing for fear of the first: an applying answer would be a second
path through each guard. Two answered requests then waited 18 and 19 hours for a hand
([2_design.md §3.4](./2_design.md#34-what-an-approval-does)).

### Decision

Whatever Orbit runs on an approval, it runs by calling the registered tool or the recorded run
step that anyone else would call, with the approver as the caller. No mechanism that applies an
approval implements the effect itself or skips a guard in the entry point. This holds for every
future kind of act and every future gate that applies an answer.

### Consequences

- A guard added to an entry point covers acts on the day it lands.
- A refusal reaches the approver while the card is open.
- Cost: an approved act can still fail, and the request then holds an answer that did not take
  effect. The holder stays open for it, which is one more task to close.

## The approver reads Orbit's rendering before the raiser's

**Recorded:** 2026-12-10 · [ORB-34865]
**Principles:** CP-1 over CP-4: a card that cannot misstate the call, at the cost of cards that sometimes say only what will be called.

### Context

An agent writes the label, the consequence and the reason of its own request. It could also
have been asked to describe what its call does. A person or a council approving from that text
approves what the raiser said, not what will run.

### Decision

Any surface that asks for approval of an act shows first what core derived: the exact call or
line, what the registry declares about it, and the targets as they read now. The raiser's words
come after, marked as the raiser's. Where core has nothing to say about an effect, the card says
that. No surface fills the gap with generated or raiser-supplied description. This holds for the
dashboard, the command line, mail and a council's brief.

### Consequences

- A label cannot hide a call.
- A tool earns a readable card by implementing a preview, which is work for each operation.
- Cost: for a tool without a preview, and for every command line, the card is the raw call. The
  approver must read it.

On December 30, 2026, the operator chose “A, summary card.” The summary leads
with Orbit’s effect and undo guidance. Why is quoted, attributed and marked
unchecked. The exact call and the raiser’s full instructions can fold only when
Orbit supplied a complete preview. A command line and any call without that
preview stay open. Approval still binds the exact stored call and digest.

## Act approval has its own table

**Recorded:** 2026-12-10 · [ORB-34865]
**Note (2026-12-20):** The `[consensus.decisions]` routing table referenced in the context below was subsequently retired in v0.62.0 ([ORB-38938], [ORB-38939]); `[acts]` remained the sole act approval table.
**Superseded in part (2027-01-01):** acts still keep their own approval, apart from every routing list, but the table is gone: [One switch, one rule, and standing acts in a store](#one-switch-one-rule-and-standing-acts-in-a-store).
**Principles:** CP-9 over CP-3: the operator set approval per kind of act, at the cost of a second table beside the routing lists.

### Context

A recorded rule says every request routes through one table, by the kind of its answers
([human-decision-channel](../human-decision-channel/4_decisions.md#every-request-routes-through-one-table-by-the-kind-of-its-answers)).
That table, `[consensus.decisions]`, sends a question to a seat that can weigh it: its lists name
seat readers, and its quorum rule and its shadow switch are global. An act is a different
thing. It is a call the raiser has no right to make. The operator set its approval per kind,
with a stricter threshold for a command line than for a typed call, and with a council as the
voters.

### Decision

A request whose options carry acts is not routed by the routing table. Its approval comes from
`[acts]`, keyed by the kind of act, in the host's global configuration only. The routing table
keeps routing questions. A future kind of held call that the raiser has no right to make takes
a key in `[acts]`, not a tag in the routing lists. The change that builds the table adds this
narrowing to the routing entry.

### Consequences

- The operator reads two tables. One command prints the effective act table.
- An act request never reaches a seat.
- Cost: the same word, quorum, means a count of seats in one table and of council members in
  the other.

## A machine approval is never a person's

**Recorded:** 2026-12-10 · [ORB-34865]
**Principles:** CP-1 over CP-9: the record never shows a person where a model decided, at the cost of acts the operator delegated and that still fail.

### Context

With machine approval on, a council releases a call that only the operator could make. Either
the call runs as the operator, and the record then says a person did what a model approved, or
it runs as an automation actor with a delegated capability, and some guards refuse it.

### Decision

An act a machine approved is written by an automation actor, with a capability whose provenance
names the request and the table revision that delegated it. It satisfies no guard that asks for
a human. No configuration changes this. This holds for
any future approver that is not a person.

### Consequences

- The audit reads in two steps: the council approved, then core ran the call under that
  approval.
- Through `orbit` acts, no approver can approve its way to wider approval. A command line run
  unconfined is outside this rule, and the next entry covers it.
- Cost: some acts the operator meant to delegate come back `failed`.

## Unconfined code runs on the operator's consent, and a pre-approved line never meets a shell

**Recorded:** 2026-12-10 · [ORB-34865]
**Principles:** CP-9 over CP-1: the operator may hand out his own authority ahead of time, and the design says what that puts beyond the other rules' reach.

### Context

A command line that runs with no sandbox can change anything its OS user can, the approval
table and the store included. The first draft allowed that only on the operator's own press.
The operator wants it available without a press: for lines he lists ahead of time, and for
council-approved lines as a mode he may turn on.

### Decision

Code runs outside the script sandbox only when the operator consented, in one of three ways:
his press on that act, an entry he wrote in the pre-approved list, or a setting that lets a
council's approval run unconfined. The first is per act and the other two are standing, in the
host's global configuration, off by default. One part is not configurable: a line matched
against a pre-approved pattern is read into words and run directly, never given to a shell.

### Consequences

- A script grant stays confined. The unconfined standing consent is a list entry, not a grant.
- With either standing consent in use, the floor on `orbit` acts no longer bounds what a
  command line can do. The operator chooses that knowingly; the default leaves it off.
- Cost: a compound command cannot be pre-approved as written. It becomes a script or a
  Makefile target, or it waits for an approval.

## An approved act passes its input unchanged, with nothing as `request_id`

**Recorded:** 2026-12-11 · [ORB-35161] (decision request `dr-3aafe5750def1464`, option 1)
**Paths:** `crates/orbit-core/src/app/task/decision/act/`

### Context

[2_design.md §3.4](./2_design.md#34-what-an-approval-does) said the apply step passes each act's
digest as `request_id` where the tool takes one, so a repeated call would not be a second
write. Stage 1 found no registered tool takes `request_id` with that meaning: on
`orbit.task.add` it selects guarded creation, which needs a workspace and a valid request
ID plus the creation fields, and on `orbit.task.update` it selects the guarded update,
which also needs an expected revision; a guarded creation refuses an `expected_revision`
as an unknown field, and either refuses a `sha256:v2:` value, and elsewhere `request_id`
names the request being answered. Injecting the digest would change the approved call or
get it refused, so stage 1 passes every act's input unchanged.

### Decision

An approved act's tool is called with the act's input exactly as approved, and nothing extra
is passed as `request_id`. The digest still binds the approval to those bytes (§3.3), but it
never enters the call.

### Consequences

- The card shows the whole call: what the approver reads is what runs.
- A re-raise that would create the same thing twice is not stopped by the tool; stopping it
  needs a mechanism that does not rewrite the approved input.
- Cost: Orbit gives up tool-level deduplication of approved acts, so a repeated raise of the
  same act runs twice unless something outside the call notices.

## The council's twelve open points stand as built

**Recorded:** 2026-12-12 · [ORB-35808] (decision request `dr-bd7a74f738623069`, option 1)

### Context

Stage 7 built the approving council on twelve points [2_design.md §6.2 to
§6.4](./2_design.md#62-where-each-part-belongs) left open or that the build stands short of:
the recommended option only, `single` and a decline, sealing while open, blindness by
projection, no run reads, the ballot as the one write, member identity by provider and model,
no council where its approval could release nothing, no hold on the task, a refused approval
leaving the request open, no council on the cards, and the untested sandboxed line. The build
took the narrowest reading of each and recorded all twelve in [2_design.md
§9](./2_design.md#9-delivery) instead of guessing.

### Decision

All twelve stand as built. The design states them as decided; no code changes, and the
council may be turned on.

### Consequences

- Shadow comparison and `machine_approval = "on"` run against the recorded twelve, so what
  the council does is what the design says.
- Cost: the narrowest reading is now the contract. Revisiting any of the twelve needs a new
  decision, and where the build already runs under it, a migration of the behaviour in
  flight.

## One switch, one rule, and standing acts in a store

**Recorded:** 2027-01-01 · [ORB-44845]
**Principles:** CP-3 over CP-7: one switch and one rule in place of a table of choices, at the cost of thresholds and a trial mode an operator could have used.
**Paths:** `crates/orbit-core/src/app/task/decision/approval.rs`, `crates/orbit-store/src/repository/standing_act.rs`

### Context

The `[acts]` table had two switches for one council, `machine_approval` and the routine. Either
could be on while the other was off, and a card could not show which. It had a threshold per kind
of act that nothing measured a need for, a shadow mode, and a network key on the sandbox. The
pre-approved lines were tables in the same file: an operator edited TOML by hand to add one, and
could not turn one off without deleting it.

### Decision

- The act council is on while its routine is enabled and `[decision.council] crews` is not empty.
  Every check reads that one state.
- Every member that sits must approve. No threshold is set anywhere.
- A council-approved command line in the sandbox has no network, and no key gives it one.
- Standing acts are rows in a database in the host's decision store directory, which the agent
  sandbox masks. Only the operator changes them, with `orbit decision act`, which is not an MCP
  tool.
- `[acts]`, `[[acts.allow]]`, `orbit act` and `orbit decision council-report` are accepted for
  one release, with a warning, and removed at 1.0. The old table turns nothing on by itself: a
  host whose old settings left the council off still has it off. The old list applies only until
  the first standing act is added on the host, so a removed line cannot return from the file.

### Consequences

- One command, `orbit decision council show`, answers whether the council may release an act.
- A council record written under a threshold or in shadow still reads, and an old shadow council
  can never approve.
- Cost: there is no trial mode. An operator who wants to watch the council first compares it with
  his own answers on requests both judged, and has no way to seat it without letting it approve.
- Cost: the routine is a workspace file, so the switch is less protected than the crews list,
  which only the global file holds.

## Task References

- [ORB-34865] — asked for the design these decisions belong to.
- [ORB-33806] — recorded the rule that every request routes through one table, which the third entry narrows.
- [ORB-22824] — recorded that a plugin's effect is never written under the human's label, which the fourth entry extends to a council.
- [ORB-35161] — answered what an approved act passes as `request_id`: nothing extra.
- [ORB-35808] — confirmed the council's twelve points stand as built.
- [ORB-44845] — replaced the `[acts]` table and its pre-approved list.
- [ORB-38938] — removed resident consensus in favour of the act route.
- [ORB-38939] — retired the `[consensus]` configuration table.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
