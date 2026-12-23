---
title: Resident Consensus — Overview
id: DS-78
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-23
status: Deprecated
feature: resident-consensus
doc_role: overview
type: design
summary: "Lists that say which resident acts and decisions need a second reader, a leader seat or a quorum of seats that answers the held request, and seats that know each other by seat and never by model"
tags: [resident-consensus, resident-orchestrator, standing-residents, human-decision-channel]
related_features: [resident-orchestrator, standing-residents, human-decision-channel, operations-as-data, operator-attention]
related_artifacts: [ORB-32037, ORB-32072, ORB-32073, ORB-32074, ORB-32076]
---

# Resident Consensus — Overview

Removed in v0.62.0 by the admiral's order of 2026-12-19 ([retirement decision](./4_decisions.md#retire-resident-consensus-at-100)); Polity's planned replacement ([ORB-35544]) was archived as not planned on 2026-12-19, so nothing replaces peer review. Residents act within their rights, irreversible and spend decisions go to the operator, and residents reach config set, auto-task add/update and store GC through act requests to the act council or operator ([operator act](../../operator-act/1_overview.md)). The following sections describe the former design.

Resident consensus lets the residents of one owner host check each other. The operator lists which Orbit operations and which kinds of decision need a second reader. A resident that makes a listed call is held, and the held call becomes a decision request that the **leader** seat, or a **quorum** of seats, answers. What only the operator may settle stays with the operator. This is the design deliverable of [ORB-32037]. Its decisions are settled ([§4](#4-decisions)) and the build is filed as tasks. The guard classifies and holds listed calls as `consensus_call` requests. Leader and quorum readers answer through addressed wakes, and tags route `consensus_decision` requests. A seat can dispute a peer settlement and call an election of the leader.

## 1. Motivation

The operator's direction (2026-12-04) is that residents should do the routine work of a workspace without a grant for each act, that a configurable set of acts should be checked case by case, and that the check should come from another resident and not from a supervising session. The stated reason is attention: a human approval that is given without reading is ceremony, and the operator wants to set policy once and read a log.

Orbit has most of the parts and lacks one.

| Need | Orbit today |
|---|---|
| A resident bounded in what it can do | The mandate's rights, checked by core on every write ([mandate-and-authority](../../resident-orchestrator/specs/mandate-and-authority.md)) |
| A record of a question with options, a stale guard and an expiry | Decision requests ([human-decision-channel](../../human-decision-channel/2_design.md)) |
| A risk class on each answer | `risk_tier`: `routine`, `reversible`, `irreversible`, `authority`, `spend` |
| A log of what a resident did | The action ledger and `orbit resident digest` |
| A resident answering a low-risk question alone | The `answer_triage` right |
| **A resident answering another resident's request** | A leader reader records a verdict, or panel voters cast sealed ballots. In shadow, the operator settles the request |

A mandate's rights determine the operations it may request through the resident broker; the cycle activity's tool policy must also admit each call. Consensus lists can hold particular calls for approval. The `jobs` right lets a resident invoke catalog jobs and cancel runs in covered workspaces. The `config` right lets a resident set one configuration key under a held request, never a key on the floor. The recognized `auto_task` right covers `orbit.auto_task.add` and `orbit.auto_task.update` in covered workspaces. These operations create or update a definition; the scheduler or the separate `mint` operation creates a task from it. Both definition writes default to leader approval. See [§12 of the design](./2_design.md#12-reach-four-new-rights).

An earlier draft of this idea placed the gate outside Orbit, as a wrapper around the commands a resident runs. That cannot work for a resident. A resident runs no commands: it calls Orbit tools from a read-only sandbox, and core decides each write from the run's own binding. The gate has to be where the decision is made.

## 2. Core Concepts

| Term | Meaning |
|---|---|
| Seat | A workspace's standing place for a resident ([standing-residents](../../standing-residents/1_overview.md)). Consensus knows residents by seat |
| Group | The seats of one owner host |
| List | One of `no_approval`, `leader_approval`, `quorum_approval`, `operator_only`. An operation selector or a decision tag sits in exactly one |
| Hold | Core's refusal of a listed call, with the request that would release it |
| Request | The decision request a hold opens: the exact call, the reason, the evidence, how to undo it |
| Reader | The seat that answers a leader-list request. Never the requester |
| Leader | The seat holding the leader lease. It reads requests and holds no other authority |
| Term | A number that goes up each time the lease changes hands. An answer carries the term it was written under |
| Panel | Every seat in the group except the requester, fixed when the quorum request opens |
| Floor | The acts that are operator-only in code, whatever the lists say |
| Shadow | A rollout mode: peers record their verdict and the operator still decides |
| Blind seat | A seat is shown to other seats by its seat name only, with no crew, model or provider |

## 3. At a Glance

Slices 1 and 2 (lists, classification, and held calls to the operator) are built. Slice 3 has delivered the `jobs`, `config` and `auto_task` rights. A right does not override the cycle activity's tool policy: that policy must admit `auto_task` calls before they reach the broker. Slice 4 has delivered blind seat views for resident cycles. Slices 5 and 6 add the leader lease, addressed wakes and peer settlements. Slice 7 adds the quorum panel, sealed ballots and decision tags. Slice 8 adds disputes, which move an unrun settlement up one list, and elections, whose winner holds the lease to the end of its shift. Shadow is on by default. It is one setting, `consensus.shadow`, for the leader and quorum lists together; elections are never shadowed.

| Concern | Designed in | Task |
|---|---|---|
| The three layers and the configuration | [2_design.md §1 and §2](./2_design.md#1-three-layers) | [ORB-32072] |
| Classifying a call | [2_design.md §3](./2_design.md#3-classifying-a-call) | [ORB-32072] |
| Holds, requests and their lifecycle | [2_design.md §4](./2_design.md#4-holds-and-requests) | [ORB-32073] |
| The reader and the quorum panel | [2_design.md §5 and §6](./2_design.md#5-the-reader) | [ORB-32078], [ORB-32079] |
| Decisions and tags | [2_design.md §7](./2_design.md#7-decisions-and-tags) | [ORB-32079] |
| The leader lease, dispute and election | [2_design.md §8 and §9](./2_design.md#8-the-leader-lease) | [ORB-32078], [ORB-32080] |
| Blind seats | [2_design.md §10](./2_design.md#10-blind-seats) | [ORB-32077] |
| The floor, and what the operator reads | [2_design.md §11](./2_design.md#11-the-floor-and-the-operators-view) | [ORB-32072], the floor, leader settlements and shadow agreement |
| New rights for residents | [2_design.md §12](./2_design.md#12-reach-four-new-rights) | [ORB-32074], [ORB-32075], [ORB-32076] |
| Recorded decisions this changes | [2_design.md §13](./2_design.md#13-recorded-decisions-this-changes) | — |
| The evidence for hiding models | [3_vision.md §2](./3_vision.md#2-prior-work) | — |

## 4. Decisions

Settled 2026-12-05 [ORB-32037]. The operator delegated these decisions to the design's author, who settled each on the option the design recommended. The operator may reverse any of them.

| # | Decision | Options | Settled |
|---|---|---|---|
| 1 | Where it lives | a. In Orbit. b. An outside tool decides and Orbit enforces through a new pre-call seam. c. A wrapper outside Orbit | a |
| 2 | An unlisted call or tag | a. Leader approval for both. b. Quorum. c. Leader for a call; an unknown tag is refused when raised; no tag means leader | c |
| 3 | No second seat is live, or a group of fewer than three | a. The request waits for a seat, then goes to the operator. b. A one-shot review run on another model family stands in. c. Proceed and log | a |
| 4 | Shadow first | a. Yes, until the agreement figures satisfy the operator. b. Live from the start | a |
| 5 | Re-election | a. Its own commands and ballots. b. On the quorum ballot, built last. c. Not now | b |
| 6 | New reach for residents | a. `jobs`, `auto_task` and `config` rights; drains stay the operator's. b. Those and deploys. c. None yet | a |
| 7 | What a seat may know about another | a. The seat name only. b. The provider, not the model. c. Everything, as today | a |

## Task References

- [ORB-32037] — wrote this design and the standing-residents design, and settled the decisions in §4
- [ORB-32072] — built slice 1: the lists, `orbit consensus show` and `explain`, and the logged classification
- [ORB-32073] — built slice 2: holds listed calls as `consensus_call` decision requests to the operator, with undo, bindings, run-once, lapse and `in_doubt`
- [ORB-32074] — built the `jobs` right
- [ORB-32075] — built the `auto_task` right
- [ORB-32076] — built the `config` right
- [ORB-32077] — built blind seats for resident cycle reads and consensus text checks
- [ORB-32078] — built the leader lease and the reader, in shadow
- [ORB-32079] — built the quorum panel, sealed ballots and decision tags
- [ORB-32080] — built dispute and election
- [ORB-32069] — builds the seats this feature is keyed by (standing residents)
- [ORB-35544] — Polity replacement epic, archived as not planned on 2026-12-19
- [ORB-38938] — removed the resident consensus runtime and archived this design folder
- [ORB-38942] — recorded the retirement decision and swept remaining design references

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
