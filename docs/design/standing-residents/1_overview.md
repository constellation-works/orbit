---
title: Standing Residents — Overview
id: DS-79
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-23
status: Accepted
stage: shipped
next: "—"
feature: standing-residents
doc_role: overview
type: design
summary: "A seat per workspace filled by a daily resident mandate that a keeper opens, and a wake rule that starts a cycle when attention the resident can act on appears, with a short floor and a long sweep"
tags: [standing-residents, resident-orchestrator, standing-drain, operator-attention, routines]
related_features: [resident-orchestrator, standing-drain, operator-attention, routines]
related_artifacts: [ORB-32037, ORB-32065, ORB-32066, ORB-32067, ORB-32068, ORB-32069, ORB-32070, ORB-32071]
---

# Standing Residents — Overview

A standing resident is a [resident orchestrator](../resident-orchestrator/1_overview.md) that a workspace always has. The workspace holds a **seat**. A **shift**, one resident mandate lasting a day, fills it, and a keeper opens the next shift when the last one ends. A resident on a seat is woken when something it has the right to act on appears in its workspaces, not on a fixed hour. This is the design deliverable of [ORB-32037]. Its decisions are settled ([§4](#4-decisions)), and every slice is built: the would-wake log ([ORB-32065]), condition wakes and the 10-minute hold ([ORB-32066]), `cadence.sweep_minutes` ([ORB-32067]), default rights ([ORB-32068]), seats and the shift keeper ([ORB-32069]), shift handoff ([ORB-32070]), and the dashboard seats view ([ORB-32071]).

## 1. Motivation

The operator's plan (2026-12-05) is a standing drain and a standing resident in three to five workspaces of one owner host, with each resident replaced every 24 hours. Residents today were built for one supervised night at a time. Three things do not carry over.

**Hand-opened mandates wait for review.** A person or a managing session opens it ([resident-orchestrator/2_design.md §4.1](../resident-orchestrator/2_design.md#41-creation)). Its rights arrive through one recorded decision. It ends in a handoff that moves the assignment to `review` and waits for the human ([§4.5](../resident-orchestrator/2_design.md#45-handoff-to-the-human)). The shift keeper and routine handoff remove those daily actions for a configured seat.

**The hourly wake reacts late and looks blind.** Read from the run store on the owner host:

| Mandate | Floor, heartbeat | Cycle runs | Started a model | Model minutes | Median model cycle | Between model cycles |
|---|---|---|---|---|---|---|
| [ORB-31616], 2026-12-04 | 60, 60 min | 16 | 12 | 73 | 6.8 min | 60 to 61 min |
| [ORB-29871], 2026-11-28 | not read | 13 | 13 | 25 | 1.8 min | 60 to 61 min |
| [ORB-29874], 2026-11-28 | not read | 13 | 13 | 16 | 1.0 min | 60 to 61 min |

The hour did two jobs under one number. As the cadence floor it capped reaction: no model cycle started less than an hour after the one before. As the heartbeat it polled: on 2026-11-28 every hourly check started a model, and half of those cycles ran under two minutes. What the short cycles did was not read.

**The wake digest does not see the drain's work.** A mandate is due when an item in its wake digest changed ([§4.2](../resident-orchestrator/2_design.md#42-fires)). The digest holds the mandate, its authority, answers to its own requests, notices, comments on the assignment, and the tasks the resident dispatched, filed or was told to watch. With a standing drain, almost every task in the workspace is the drain's. A task the drain blocked, a failed run, red CI on the base branch and a pull request waiting to land are in no digest. The heartbeat was covering that gap.

## 2. Core Concepts

| Term | Meaning |
|---|---|
| Seat | A workspace's standing place for a resident, with the crew that workspace's shifts run on. One live mandate at most |
| Shift | The mandate that fills a seat, for 24 hours by default |
| Keeper | The clock-tick check that opens the next shift when a seat has none. It grants nothing |
| Default rights | A configuration key, set by the operator, naming the rights a keeper-opened shift starts with |
| Addressed wake | A wake for something sent to this seat: an answer, a relay, a request it must read |
| Condition wake | A wake for an [attention item](../operator-attention/specs/attention-item.md) in a covered workspace that one of the seat's rights can act on |
| Hold | How long a condition must stand before it wakes anyone |
| Sweep | A model cycle on a long period, for what no signal covers |

## 3. At a Glance

All slices are built: the would-wake log ([ORB-32065]), condition wakes and the hold ([ORB-32066]), the sweep field ([ORB-32067]), default rights ([ORB-32068]), seats and the shift keeper ([ORB-32069]), shift handoff ([ORB-32070]), and the dashboard seats view ([ORB-32071]). The table maps each concern to where it is designed.

| Concern | Designed in | Task |
|---|---|---|
| Seats, the keeper and succession | [2_design.md §1 to §3](./2_design.md#1-seats) | [ORB-32069] (built), [ORB-32070] (built), [ORB-32071] (built) |
| Default rights | [2_design.md §4](./2_design.md#4-default-rights) | [ORB-32068] (built) |
| Condition wakes, the hold and the cursor | [2_design.md §5 and §6](./2_design.md#5-what-wakes-a-resident-today) | [ORB-32066] (built) |
| Heartbeat and sweep | [2_design.md §7](./2_design.md#7-floor-heartbeat-and-sweep) | [ORB-32067] (built) |
| The would-wake log | [2_design.md §8](./2_design.md#8-measure-first-the-would-wake-log) | [ORB-32065] (built) |
| Other homes for the wake trigger | [2_design.md §9](./2_design.md#9-other-homes-for-the-trigger) | — |

## 4. Decisions

Settled 2026-12-05 [ORB-32037]. The operator delegated these decisions to the design's author, who settled each on the option the design recommended. The operator may reverse any of them.

| # | Decision | Options | Settled |
|---|---|---|---|
| 1 | Where the wake trigger lives | a. Orbit's due check reads attention items. b. An external watch process calls `orbit resident control wake`. c. Condition-triggered routines | a |
| 2 | How a shift opens and ends | a. A keeper opens it, with default rights, and the handoff goes to the next shift and the digest. b. Default rights only; the operator opens and reviews each shift. c. As today | a |
| 3 | Starting cadence | A 10-minute floor, a 10-minute hold, a 60-minute heartbeat and a 6-hour sweep | Adopted 2026-12-13 (delegated on [ORB-32066]) after 128 `ws_orbit` `resident.wake.would` records across eight shifts (Dec 6–13): 10-minute floor, 10-minute hold (`since + hold`), 60-minute heartbeat, 360-minute sweep |
| 4 | Order | a. This feature before [resident consensus](../_archived/resident-consensus/1_overview.md) (since removed in v0.62.0, [ORB-38938]). b. After. c. Side by side | a |

## Task References

- [ORB-32037] — wrote this design and the former resident-consensus design, and settled the decisions in §4
- [ORB-32065] — builds the would-wake log
- [ORB-32066] — built condition wakes, the 10-minute hold and the 50-item severity-ordered brief projection
- [ORB-32067] — builds the sweep
- [ORB-32068] — built `resident.default_rights`
- [ORB-32069] — built seats and the shift keeper
- [ORB-32070] — built the handoff to the next shift
- [ORB-32071] — built the dashboard's seats view
- [ORB-31616] — the resident mandate of 2026-12-04 whose cycles are counted above
- [ORB-29871] — a resident mandate of 2026-11-28 whose cycles are counted above
- [ORB-29874] — a resident mandate of 2026-11-28 whose cycles are counted above
- [ORB-38938] — removed resident consensus in favour of the act route

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
