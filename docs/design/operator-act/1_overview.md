---
title: Operator Acts — Overview
id: DS-84
owner: claude
created_date: 2026-12-10
updated_date: 2027-01-01
last_validated: 2026-12-11
status: Accepted
stage: building
next: "Pre-approved lines (ORB-34932, ORB-34933); then the attention page (ORB-34941)."
feature: operator-act
doc_role: overview
type: design
summary: "A decision option carries an act, a typed Orbit call, a granted script or a free-form command, that one press by the operator executes on the host that owns the request; every act waits for the operator unless he approved its command line ahead of time or turned the act council on, which ships off."
tags: [operator-act, human-decision-channel, operator-attention]
related_features: [human-decision-channel, operator-attention, script-steps, operations-as-data, operator-command-form]
related_artifacts: [ORB-34865, ORB-34709, ORB-34447, ORB-33998, ORB-34789, ORB-34921, ORB-34926, ORB-34927, ORB-34929, ORB-34930, ORB-34937, ORB-34939, ORB-34940]
---

# Operator Acts — Overview

An act is a call Orbit holds until somebody with the authority approves it, and then runs itself.
A decision option may carry one: a typed Orbit call (`orbit`), a run of a granted script
(`script`) or a command line (`free_form`).
The operator presses the option once and Orbit executes the act on the host that owns the
request. Nothing is copied into a terminal. Every act waits for the operator's own
press. He may approve a command line ahead of time, and he may hand approval to a council of
models for the hours nobody is there.

The owner approved this design on 2026-12-10, recorded in the task record ([ORB-34865]). After resident consensus was removed in v0.62.0 ([ORB-38938]), residents also reach eligible `auto-task add`/`update` changes by raising `orbit` act requests approved by the act council or the operator, `config set` by raising one that only the operator approves, and store GC (`store_gc_pipeline`) the same way, on the operator's approval alone. Stage 1 is built: `orbit` acts in core and on the command line ([ORB-34921]) and on the dashboard ([ORB-34926]); [ORB-35478] fixed the remaining raise-time input-validation gap. Stage 2 is built: raising acts with no task, single-option `"Leave it"`, `host` routing and `acts.host_workspace` ([ORB-34927]). Stage 3 is built: `script` acts and "Grant and run" ([ORB-34929]). Stage 4 is built: `free_form` acts and `acts.env_pass` in core and on the command line ([ORB-34930]), and the dashboard card, with the human-task copy panel removed ([ORB-34931]). Stage 7's approval table and its floor are built: the `[acts]` keys, read only while `machine_approval` is `shadow` or `on`, and each act's approval on its card ([ORB-34937]); the council that reads them is built ([ORB-34938]). [ORB-44845] then replaced that table: the `[decision]` and `[decision.council]` settings, one switch (the council's routine), a unanimous council, and pre-approved lines in a store only the operator can change ([2_design.md §5](./2_design.md#5-who-approves-an-act)). Stage 6's "why stuck" buttons ([ORB-34939]) and stage 8's Doctor page buttons ([ORB-34940]) are also built. [2_design.md §9](./2_design.md#9-delivery) says what stands. Two questions §9 left open are decided: an approved act passes its input exactly as approved and nothing as `request_id` ([ORB-35161]), and the council's twelve points all stand as built ([ORB-35808]).

[Design](./2_design.md) · [Decisions](./4_decisions.md)

## 1. Motivation

**Orbit hands the operator commands to carry.** Read from the code at `eb80845ccf`
(agent-main, 2026-12-10):

- `orbit attention` builds a copyable command for every item. About 40 command templates come
  from 37 construction sites (`AttentionNext`, `crates/orbit-types/src/tool/attention.rs`).
- The dashboard parses fenced code blocks out of a task assigned to a human and offers "Copy all
  commands" (`buildHumanTaskPanel`, `crates/orbit-web/assets/dashboard/js/task-detail.js`).
- About 20 refusals tell an agent that an operator must run a named command. 58 of the 74
  governed operations admit the operator only
  (`crates/orbit-common/src/governance/authorization/catalog/operation.rs`).

[2_design.md §1](./2_design.md#1-where-orbit-hands-over-a-command-today) holds the full list.

**The operator's answer does not reach the act.** Two answered requests waited 18 and 19 hours
for a hand to do what the answer had already decided ([ORB-34447], [ORB-33998]). In one shift on
2026-12-10 the operator ran the same answer command three times by hand, four plugin calls
waited on a person because agent callers are refused ([ORB-34789]), and a history rewrite with a
force-push needed the operator's words in a second session.

**The parts already exist, one case at a time.** Orbit holds a call or code for a person in four
places today. Each binds what was approved to its exact bytes and records what ran:

| Record | Holds | Built for |
|---|---|---|
| `plugin_apply` on a `plugin_request` ([human-decision-channel §12.4](../human-decision-channel/2_design.md#124-the-apply-step)) | One plugin tool and its pinned input | A plugin's own effect |
| `consensus_call` (retired in [ORB-38938]; formerly [resident-consensus §4](../_archived/resident-consensus/2_design.md#4-holds-and-requests)) | One operation, its exact input and a digest | Former resident write hold; old records remain readable read-only |
| A plugin page action ([plugin-pages](../plugin-pages/2_design.md)) | One tool and input, confirmed once | A button on a plugin page |
| A script grant ([script-steps](../script-steps/2_design.md)) | One script's bytes and capabilities, by digest | A script step in a job |

None of them lets an agent that lacks the authority for a call put that call in front of the
operator as something to press. This design adds that, as one more use of the same pattern.

## 2. Core Concepts

| Term | Meaning |
|---|---|
| **Act** | A stored call on a decision option. Kind `orbit` is one Orbit tool with its exact input. Kind `script` is one granted script with its input. Kind `free_form` is one command line with its directory, run as an unsaved script |
| **Act request** | A decision request with at least one option that carries acts. It lives on the host where its acts run |
| **Raiser** | Whoever asked: a run, a resident cycle, an interactive session or Orbit itself. A raiser never approves or runs its own act |
| **Approval** | What releases an act: `operator` (one press), or `all`: every member of the act council that sits |
| **Council** | A job that starts when an act request stands open, runs one reviewer on each crew the operator listed, and casts sealed ballots on the request |
| **Card** | What the approver reads: the call in Orbit's words first, the raiser's words below it |
| **Pre-approved line** | A command line the operator listed ahead of time, as a pattern of words. A `free_form` act that matches it needs no press |
| **Apply state** | `pending`, `running`, `applied`, `failed` or `unknown`, recorded on the request after approval |

## 3. At a Glance

| Concern | Designed in | Task |
|---|---|---|
| Every place Orbit hands over a command, and what each becomes | [2_design.md §1](./2_design.md#1-where-orbit-hands-over-a-command-today) | [ORB-34865] |
| The act record and where it departs from the operator's sketch | [2_design.md §2](./2_design.md#2-the-act) | [ORB-34865] |
| `orbit` acts: the card, the binding, the apply | [2_design.md §3](./2_design.md#3-orbit-acts) | [ORB-34865] |
| `script` and `free_form` acts: the grant, host, user, directory, environment, run | [2_design.md §4](./2_design.md#4-script-and-free_form-acts) | [ORB-34865] |
| Pre-approved lines: the list, matching, two worked cases | [2_design.md §5.1](./2_design.md#51-pre-approved-lines) | [ORB-34865] |
| Who approves an act, and the floor under that | [2_design.md §5](./2_design.md#5-who-approves-an-act) | [ORB-34865], [ORB-44845] |
| The act council | [2_design.md §6](./2_design.md#6-machine-approval) | [ORB-34865] |
| Who may raise, and from an interactive session | [2_design.md §7](./2_design.md#7-raising-an-act) | [ORB-34865] |
| Existing typed options and landing stops | [2_design.md §8](./2_design.md#8-what-happens-to-the-typed-options-orbit-has) | [ORB-34865] |
| Build stages and how it is judged | [2_design.md §9](./2_design.md#9-delivery) | [ORB-34865] |

## Task References

- [ORB-34865] — asked for this design and set its nine questions.
- [ORB-34709] — asked for the narrower design, rejection only, that this replaces.
- [ORB-34447] — an answered request that waited 18 hours for its act.
- [ORB-33998] — an answered request that waited 19 hours for its act.
- [ORB-34789] — four plugin filings that waited on a person because agent callers are refused.
- [ORB-34921] — builds stage 1 in core and on the command line.
- [ORB-34926] — builds stage 1 on the dashboard.
- [ORB-34929] — built stage 3 script acts.
- [ORB-34930] — built stage 4 `free_form` acts in core and on the command line.
- [ORB-34931] — built stage 4 dashboard card and removed the human-task copy panel.
- [ORB-34937] — built stage 7 approval table and floor.
- [ORB-34938] — built stage 7 council execution.
- [ORB-34939] — built stage 6 buttons on the "why stuck" panel.
- [ORB-34940] — built stage 8 Doctor page buttons.
- [ORB-34927] — built stage 2 no-task raises, single-option `"Leave it"`, `host` routing and `acts.host_workspace`.
- [ORB-44845] — replaced the `[acts]` table with `[decision]`, one council switch and the standing act store.
- [ORB-35478] — fixed stage 1 act input validation.
- [ORB-35161] — answered what an approved act passes as `request_id`: nothing extra.
- [ORB-35808] — confirmed the council's twelve points stand as built.
- [ORB-38938] — removed resident consensus and routed resident `config set`, `auto-task add`/`update` and `store_gc_pipeline` writes through act requests.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
