---
title: Orbit — Design
owner: claude
created_date: 2026-12-06
updated_date: 2026-12-23
last_validated: 2026-12-07
status: Draft
feature: 0-orbit
doc_role: design
type: design
summary: "How Orbit's parts fit: the delivery loop, the stances that hold at every step, how the feature areas depend on each other, the order they began in, and the lessons that shaped them."
tags: [orbit, project-design]
related_artifacts: [ORB-33383]
---

# Orbit — Design

This doc covers the shape of Orbit as it is built today: the loop, what holds at every step of it, how the areas in the [overview's map](./1_overview.md#3-at-a-glance) depend on each other, and how the project got here. It names mechanisms and links to the design that owns each one. Where Orbit is going is in [`3_vision.md`](./3_vision.md); which file holds which code is in [`docs/architecture/`](../../architecture/README.md).

## 1. The loop

Everything Orbit does serves one loop. A feature either is a step of it, guards a step, or makes the loop run without a person, on more machines, or with better choices.

1. **File.** Work enters as a task with acceptance criteria and a declared footprint. An agent may file it; it starts `proposed`.
2. **Pilot.** The task is checked against the current code. A brief that contradicts the tree is held, not queued ([`task-pilot`](../task-pilot/1_overview.md)).
3. **Admit.** The operator, or a drain the operator authorized, promotes the task and dispatch reserves its footprint. Nothing starts without admission.
4. **Run.** A crew plans, executes and reviews in a sandboxed worktree of its own, as a supervised provider CLI process ([`activity-job`](../activity-job/1_overview.md), [`policy-sandbox`](../policy-sandbox/1_overview.md)).
5. **Land and review.** Required checks gate the merge, and the host that owns the store lands the change. An independent review covers the exact tree, before the pull request or after landing as the workspace is set up; after landing, its findings become follow-up tasks and do not hold the queue ([optimistic merging](../../principles/03-optimistic-merging.md), [`review-gate`](../review-gate/1_overview.md), [`distributed-drain`](../distributed-drain/1_overview.md)).
6. **Record.** The prompt, plan, trace, review and outcome stay on the task, and every command and run leaves an audit event ([`auditability`](../auditability/1_overview.md)).

The code path for each step is the [end-to-end data flow](../../architecture/README.md#end-to-end-data-flow).

## 2. What holds at every step

Seven stances apply across features. Each has its own page with the reason and the cost; a feature design cites them instead of arguing them again.

| Stance | In one line |
|---|---|
| [Positioning](../../principles/01-positioning.md) | One engineer, many agents, real code. Auditability wins when it conflicts with speed, ergonomics or surface. |
| [Data handling](../../principles/02-data-handling.md) | State stays on the operator's machines. Orbit sends no telemetry and holds no provider keys. |
| [Optimistic merging](../../principles/03-optimistic-merging.md) | Merge fast, review after landing, keep the queue draining. |
| [Declared footprints](../../principles/04-declared-footprints.md) | Parallel work is kept apart by the files each task declares. |
| [Operator admission](../../principles/05-operator-admission.md) | Agents propose; the operator controls what is admitted and with what authority. |
| [Pilot before promote](../../principles/06-pilot-before-promote.md) | A task is checked against the code before it enters the backlog. |
| [Refuse, not degrade](../../principles/07-refuse-not-degrade.md) | When Orbit cannot verify a fact a step depends on, it refuses with a remedy and takes no weaker path. |

## 3. How the areas depend on each other

```text
              Surfaces: terminal · MCP · dashboard
                             │
   Admission ───► Execution ───► Delivery
       ▲              │              │
       └───────── The record ◄───────┘

   Unattended operation   starts and restarts the loop, and calls the operator back
   Many hosts             runs the same loop across machines under one owner
   Measurement            reads the record to choose crews and judge changes to Orbit
   Extension              adds tools, pages and routines at the edges
```

- **The record is the base.** Admission reads it, execution and delivery write to it, and measurement is only as good as it is. A feature that produces an outcome with no record is incomplete.
- **The loop does not change with scale.** Unattended operation and many hosts add ways to start the loop and places to run it. They add no second path to a landed change: followers never merge, and a resident coordinates but does not implement.
- **Surfaces share operations.** A person at the terminal and an agent over MCP reach the same operation with the same rules ([`operations-as-data`](../operations-as-data/1_overview.md)). A rule enforced on one surface only is a defect.
- **Extension stays outside.** A plugin reads and acts through granted tools. What every feature links to, such as the task record and friction, stays in the core; what interprets it can live in a plugin.

## 4. How Orbit got here

The order the feature designs began in, by when each design's first doc entered the repository. It shows what the project needed next at each point. The table groups designs by period; the [feature board](../FEATURES.md#by-id) lists every design in id order, those under [`_archived/`](../_archived/) included.

| When | What was being built | Designs begun |
|---|---|---|
| April to May 2026 | One host, done properly: a job model, a sandbox, an audit trail, a dashboard, search, artifacts that survive, more than one provider | `activity-job`, `auditability`, `policy-sandbox`, `user-interface`, `orbit-search`, `task-artifacts`, `agent-families`, `mcp-session-context` |
| June to September 2026 | Past one session and one machine: external executors, recurring work, a host registry, one MCP namespace over several machines, followers that pull work, plugins, automatic review | `executors`, `remote-access`, `routines`, `orbit-core`, `task-migration`, `auto-tasks`, `host-registry`, `mcp-bridge`, `resident-orchestrator`, `operations-as-data`, `terminal-interface`, `federated-mcp`, `task-publication`, `automation-triggers`, `state-compatibility`, `distributed-drain`, `plugins`, `review-gate`, `cloud-dispatch` |
| October 2026 | Volume without supervision: admission by forecast load, one process supervisor, steering a live run, scoring crews, spending provider capacity well, a channel for the operator's decisions | `auto-concurrency`, `process-supervision`, `mid-run-steering`, `agent-scorecards`, `crew-credentials`, `usage-pressure`, `human-decision-channel`, `backlog-forecast`, `experiments`, `conflict-budget`, `path-leases`, `granted-tools`, `condition-triggers`, `script-steps`, `symbol-risk-index`, `distributions`, `scheduled-tasks`, `task-risk`, `owner-failover` |
| November to December 2026 | The operator's attention and Orbit's knowledge of itself: one view of what waits on a person, ranking models, residents with standing seats, a restructured core, a layout for the docs | `fleet-notices`, `operator-attention`, `model-ranking`, `task-pilot`, `context-index`, `eval-harness`, `standing-drain`, `signal-acknowledgement`, `architecture-restructure`, `claude-code-mod`, `pilot-notes`, `doc-layout`, `plugin-pages`, `host-onboarding`, `friction`, `orbit-hook`, `task-store-sqlite`, `performance-admission`, `process-inventory`, `resident-consensus`, `standing-residents` |

Each feature design carries a permanent id, `DS-nn`, assigned in this order from `DS-01`; this folder is `DS-00`. An archived design keeps its id.

## 5. Lessons

What building Orbit taught, one file each. Some come from one incident and some from a pattern across the work. They may not apply to everyone, but each shaped a decision here.

| Lesson | What it taught | What it changed |
|---|---|---|
| [L01. Tool surface decides which fight your tool has to win](./references/lessons/L01-tool-surface-decides-which-fight-your-tool-has-to-win.md) | A specialized tool is used only where it does not compete with a familiar primitive. The access surface decides, not the backend. | Orbit's tools are exposed to agents through MCP, each with a terminal twin. |
| [L02. The May 2026 artifact loss incident](./references/lessons/L02-may-2026-artifact-loss-incident.md) | Backup and recovery are not optional for long-lived artifacts. | Task export and import, and task publication to a Git repository. |
| [L03. The September 2026 test fixture fork storm](./references/lessons/L03-september-2026-test-fixture-fork-storm.md) | Bound test synchronization, reap every spawned child on every exit path, and contain descendants at the sandbox as a separate layer. | One kill-on-drop process supervisor, and the rule that a run's descendants end when the run ends. |
| [L04. A measurement protocol can make a task impossible](./references/lessons/L04-a-measurement-protocol-can-make-a-task-impossible.md) | Price a task's measurement protocol before dispatch, and give the implementer a way out when the harness, not the change, is what fails. | How measurement tasks are written. The parked `performance-admission` design argues for a bounded measurement lane. |
| [L05. Many painters, one canvas](./references/lessons/L05-many-painters-one-canvas.md) | Each model has its own tendencies. Parts stay coherent while the whole becomes a patchwork. | Enforceable standards, conventions and principles that every agent's change is held to. |
| [L06. Audits and metrics pay off at unexpected moments](./references/lessons/L06-audits-and-metrics-pay-off-at-unexpected-moments.md) | What looked unnecessary saved the project at moments nobody planned for. | Auditability as the primary focus, and measurement built on the record. |
| [L07. The codebase is living documentation](./references/lessons/L07-the-codebase-is-living-documentation.md) | Agents consolidate knowledge in written artifacts, so maintained docs are what they stand on. | Docs change with the code, stale docs block review, and indexes are generated and checked. |
| [L08. You do not need a detailed blueprint](./references/lessons/L08-you-do-not-need-a-detailed-blueprint.md) | Explore, adjust, shed and repeat until the shape is right. | Features are parked or removed when they do not earn their place, and the vision fixes a direction, not a shape. |
| [L09. A rule that keeps being broken needs a gate](./references/lessons/L09-a-rule-that-keeps-being-broken-needs-a-gate.md) | The crews' most repeated mistakes were already forbidden by a MUST. A second rule changes nothing. | Static guards and generated indexes that fail the change, instead of more prose. |
| [L10. An agent's report is a claim, not evidence](./references/lessons/L10-an-agents-report-is-a-claim-not-evidence.md) | Checks pass while exercising nothing, and summaries drop what the source held. | Handoffs that say passed, failed or not run; gates that fail on zero tests; review by a crew that did not implement. |
| [L11. Agents fix the case, not the class](./references/lessons/L11-agents-fix-the-case-not-the-class.md) | A fix covers the input shown and misses the near variant and the sibling path. | One definition per rule on the shared path, and briefs checked against the code before they are queued. |
| [L12. Measure what seems obviously helpful](./references/lessons/L12-measure-what-seems-obviously-helpful.md) | Crew memory looked certain to help; a randomised experiment found no benefit at higher cost. | Additions ship behind an experiment and are removed when the readout does not favour them. |
| [L13. The operator's attention is the scarce resource](./references/lessons/L13-the-operators-attention-is-the-scarce-resource.md) | Agents write faster than a person can decide. | One attention view, a decision channel, and residents that supervise. |

## 6. Concerns & Honest Limitations

- **The map is kept by hand.** Nothing yet checks that every feature folder appears once in the overview's table, so a new design can be missing from it. The [feature board](../FEATURES.md) is generated and is the list to trust.
- **The areas are one reading.** Several features serve two areas: `experiments` is execution and measurement, `granted-tools` is admission and execution. The table places each once so that it can be found, not because the code is divided that way.
- **A design begins with its first doc.** Some designs were written after the code they describe, so section 4 and the ids show when a design began, not always when the work did.
- **This folder can go stale without failing a check.** It summarizes other docs. When a principle, the loop or an area changes, this folder changes in the same pull request, and nothing enforces that.
- **The vision is a proposal.** [`3_vision.md`](./3_vision.md) is a draft for the owner's review. Nothing in it is approved to build.

## Task References

- [ORB-33383] — wrote the project design.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
