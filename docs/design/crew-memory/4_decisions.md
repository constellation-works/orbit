---
title: Crew Memory — Decisions
owner: claude
created_date: 2026-11-08
updated_date: 2026-12-06
last_validated: 2026-11-09
status: Accepted
feature: crew-memory
doc_role: decisions
type: design
summary: "Why crew memory is experimental until a randomised readout favours it, score-blind, own-space-only, keyed by model, and held in the owner store rather than host files."
tags: [crew-memory]
paths: ["crates/orbit-core/src/app/crew_memory/**"]
related_features: [experiments, project-learnings, agent-scorecards]
related_artifacts: [ORB-23105, ORB-10736, ORB-23644, ORB-26501, ORB-32885]
---

# Crew Memory — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

## Experimental until a randomised readout favours it

**Recorded:** 2026-11 · [ORB-23105]

### Context

Orbit retired native project learnings ([ORB-10736]) because their value was asserted rather than measured, and the machinery to deliver them cost more than they returned. Memory that agents write about themselves can also make things worse: it can bloat prompts, harden into one-off habits, or teach a model to avoid risk. A before-and-after comparison can't separate any of that from the week-to-week noise in the scorecards.

### Decision

A mechanism that changes what an agent is told about its own past work ships **off by default**. It reaches prompts only as an experiment overlay, and it becomes default behaviour only when a concluded experiment's readout favours it on the primary metric with no guardrail breached. When the readout doesn't, the mechanism is removed rather than left dormant, following the [ORB-10736] precedent. Until then, a workspace setting can't turn memory on outside an experiment arm.

How this differs from project learnings:
1. Value is measured before adoption, by randomised assignment of tasks.
2. Content is written by the model it serves, from scorecard evidence, not curated by hand.
3. Delivery reuses the experiment overlay and admission receipt. There is no new search corpus, dashboard, hook installer or context-matching engine.

**Superseded in part (2026-11-21):** after the no-difference readout the code was kept dormant, not removed; see [Keep the machinery dormant after the no-difference readout](#keep-the-machinery-dormant-after-the-no-difference-readout).

### Consequences

- Every memory delivery has an assignment row and an overlay digest, so a readout can say exactly what each task received.
- A failed readout ends with code removed, not with a disabled feature left behind.
- Cost: the experiment needs weeks of throughput before any operator benefit, and the weekly dreaming runs spend tokens throughout, all of which are charged to the memory arm's cost.
- Cost: the feature can't be tried informally on one workspace "just to see". Every trial is a formal experiment.

## Reflection is score-blind

**Recorded:** 2026-11 · [ORB-23105]
**Code anchors:** `crates/orbit-core/src/app/crew_memory/evidence.rs::build_pack` (planned)

### Context

The dreaming run exists because of the scorecards, but the scores are a proxy. A model that learns how its scorecard is computed has cheap ways to raise it that make the work worse. A reviewer can reject more and wave through less. An implementer can take smaller, safer diffs and avoid the risky changes the task needs.

### Decision

A reflection or memory-writing run receives the work behind each problem, never the measurement of it:

- **Included:** the tasks, review findings, regression fixes, rework and pilot misjudgements behind each nonzero problem count.
- **Excluded:** scores, ranks, rates, weights, fleet averages, expected counts and the other models' rows.

Memory content is linted on write and refused when it refers to the scorecard itself. This applies to any future agent-facing feedback loop built on the scorecards.

### Consequences

- The model can't tell which shortfall costs the most points, so it weighs lessons by the work, not by the score.
- The experiment's `lines_changed` and `escaped_regressions` guardrails catch the risk-avoidance failure the lint can't see.
- Cost: the lint is lexical and produces false positives on legitimate words ("rank" in a ranking feature). A refused write must be rephrased.
- Cost: hiding the weights throws away a real signal about which problems the operator cares about most.

## A model reads only its own space and the reviewed global memory

**Recorded:** 2026-11 · [ORB-23105]

### Context

Memory written by one model and delivered into another's prompt is an injection channel. One model's mistake or adversarial phrasing would become another model's instruction, with no human in the loop.

### Decision

A run receives exactly two spaces: its own model's space and the global memory. Text written by one model reaches another model's prompt only after an operator accepts it into the global memory. Every delivered block is framed as data, below the task's instructions and the repository guidance, and the framing says those take precedence over it.

### Consequences

- Peer learning between models goes only through promotion proposals, so the operator sees every cross-model note.
- Cost: lessons that apply across models spread at the speed of operator review, and an unattended week promotes nothing.

## Memory is keyed by model, not crew

**Recorded:** 2026-11 · [ORB-23105]
**Code anchors:** `crates/orbit-core/src/app/crew_memory/key.rs::memory_key`

### Context

Crews are model lanes with an effort setting: `opus`, `opus@medium` and `opus@high` are one model. Per-crew spaces would split one model's evidence three ways, and each third would often fall below the scorecard's minimum support. The weekly ranking already pools crews by model for the same reason.

### Decision

The memory key is the model that the scorecard row reports. Every crew of that model reads and writes one space, and one dreaming run per model writes it from the pooled evidence of all its crews. When a crew's configured model changes, a new key starts empty. Carrying a space over to a new model is an operator action.

### Consequences

- Cost: lessons that only apply at one effort level are mixed with the rest, and the note has to say which effort level it is about.
- Cost: a model upgrade starts from an empty space unless the operator copies the old space across.

## Memory lives in the owner store and reaches followers through the admission receipt

**Recorded:** 2026-11 · [ORB-23105]
**Code anchors:** `AdmissionReceipt` memory capture (planned, next to `tag_instructions`)

### Context

The obvious layout is a directory of Markdown files (`.orbit/memory/global.md`, `.orbit/memory/<model>/…`). But `.orbit/` is per host and untracked ([ORB-12718]). A follower's worker would read a stale copy or none at all, and edits leave no revision, digest or provenance.

### Decision

Spaces, revisions and proposals are rows in the owner's store (`~/.orbit/orbit.db`, keyed by workspace). The owner resolves memory at admission and captures the rendered block and its digest in the admission receipt. A follower applies what the claim carries, and a claim in a memory arm that lacks the capture is refused. Files on disk are only an export (`orbit memory export`), never read back.

### Consequences

- Every host's workers see the same memory, and a readout can tie each run to the exact revision it got.
- Cost: an operator can't fix a note by editing a file. Every change goes through the CLI or MCP and is validated and recorded.

## The dashboard reads memory and proposals but never decides or expires them

**Recorded:** 2026-11 · [ORB-23644]
**Code anchors:** `crates/orbit-core/src/app/crew_memory/proposal.rs::crew_memory_proposal_board`, `crates/orbit-web/src/api/crew_memory.rs`

### Context

The Knowledge › Memory sub-tab needs the open global proposals and the recently closed ones. The CLI listing is operator-only, refuses while memory is off and expires lapsed proposals before it lists, so a read would write.

### Decision

The dashboard uses a separate read-only board. It lists open proposals still inside four weeks, and shows those past four weeks as `expired` without withdrawing them. The recently closed group merges those virtual expiries (effective close `expires_at`, which is `created_at` plus four weeks) with decided proposals (effective close `decided_at`), newest close first, proposal id descending when the times tie, and keeps the twenty most recent. A decision therefore stays ahead of older expiries even when twenty or more open proposals have already lapsed ([ORB-23687]). Any dashboard session can read it. The space, history and board routes only read; accepting, rejecting and expiring stay in the operator CLI (§8 of the design). The list also shows configured crews' models that have no revision yet, so an empty space is visible.

On a narrow screen the sub-tab uses the Frictions inline accordion instead of the approved mock's separate detail view with a Back button. The task asks for the Frictions list + detail layout and shared components, and STD-07@1 §R30 asks for one component per element kind.

**Superseded (2026-11-21):** the dashboard view and its routes were removed; the board projection stays for a future surface.

### Consequences

- Viewing the dashboard never changes proposal state or adds history events.
- Cost: until a CLI list or decision runs, a lapsed proposal shows as expired on the dashboard while its stored status is still open.

## Keep the machinery dormant after the no-difference readout

**Recorded:** 2026-11-21 · [ORB-26501] · supersedes in part [Experimental until a randomised readout favours it](#experimental-until-a-randomised-readout-favours-it) and [The dashboard reads memory and proposals but never decides or expires them](#the-dashboard-reads-memory-and-proposals-but-never-decides-or-expires-them)
**Code anchors:** `crates/orbit-core/src/app/experiment/memory_arm.rs::crew_memory_experiment_running`, `crates/orbit-types/src/tool/mcp_toolset.rs::McpToolset::RunBound`

### Context

The live experiment exp-5342a4d6 (crew-memory-implementers-live) read out on 2026-11-21T17:41Z, over 419 tasks, with the verdict "no difference" ([ORB-26494]). First-pass acceptance went from 66.9% to 59.0%. Cost rose by $0.38 per task (interval −0.09 to +0.85) and implement tokens by 1.07M per task. Fewer recoveries and failed checks won back under 10% of that cost. Daniel decided to "conclude it with no winner and file the removal". The first decision above says a failed readout ends with the code removed, not left dormant. Daniel then narrowed the removal: "let's keep the machinery internally, and just cleanup anything external, e.g. config properties, memory knowledge in UI, tools, mcps, skill, website, etc. I want to keep it around to test other variations of it later on."

### Decision

Remove everything an operator or agent sees and keep the machinery dormant:

- **Removed:** the `orbit memory` CLI, the `crew_memory.enabled` key (it now loads with a deprecation warning), the web routes and the dashboard Knowledge › Memory view, the operator-only verbs, the grant-based reader, and the skill, website and listed-tool mentions.
- **Kept:** the store and its tables with their data, the write rules, the `memory` overlay with its capture and delivery, the readout fields and dreaming overhead, the dreaming routine, job and activity, and the run-bound `show`, `write` and `propose` operations with their admission rules.
- **One switch.** The machinery runs only while a running `shadow` or `live` experiment has a memory arm, read from the store at each use. That was half of the old two-part gate.
- **Run-bound tools.** The three tools sit in a toolset that no role, selection or `all` serves. Only a managed run whose dispatch stamp names a tool gets it. `orbit tool list` omits them, a grant or requirement naming one is refused unless Orbit mints the task itself, and core refuses the operator.

**Superseded (2026-12-06):** the machinery is now converted and then removed rather than kept for variations; see [Convert the capture and envelope path into plugin context blocks](#convert-the-capture-and-envelope-path-into-plugin-context-blocks).

### Consequences

- A variant, such as the consolidation redesign in [specs/consolidation.md](./specs/consolidation.md), can run as a new experiment without restoring plumbing. A variant that wins needs its own design change for any operator surface.
- Stored memory and the concluded experiments' readouts are unchanged; no migration drops a table.
- Cost: dormant code still has to compile, pass tests and follow refactors, contrary to the [ORB-10736] precedent the first decision cited.
- Cost: while a memory experiment runs, no operator command reads, resets or reviews memory, and a dreaming run's global proposals lapse unreviewed after four weeks. Inspecting memory means reading the store or the readout.

## Convert the capture and envelope path into plugin context blocks

**Recorded:** 2026-12-06 · [ORB-32885] · supersedes [Keep the machinery dormant after the no-difference readout](#keep-the-machinery-dormant-after-the-no-difference-readout)
**Code anchors:** `crates/orbit-core/src/app/plugin/context.rs::capture_plugin_context`, `crates/orbit-types/src/workflow/plugin_context.rs::CapturedPluginContext`

### Context

The dormant decision kept the machinery so variations of crew memory could run as new
experiments. Daniel has since approved the boson design (constellation-works/boson PR #2 at
669fa26, §§5, 7 and 14) through Formation req-g-11-1f5471f5768995990710e9b3c5671ca6. It
phases crew memory out and replaces it with an index a plugin keeps on the owner host. Boson
needs one seam from Orbit: an owner-side, bounded data block captured at admission and
delivered in the envelope, which is crew memory's capture and delivery path with a declared
plugin tool as its source. The cross-workspace research and the removal footprint are on the
boson task ORB-32870.

### Decision

Crew memory is no longer kept for later variations; it is being converted and then removed.
The first step is the general seam ([plugins §4.10](../plugins/2_design.md#410-context-blocks-at-admission)):
an enabled plugin declaring `spec.context` is called by the owner at admission, its block is
captured with the admission next to the experiment capture, and every worker envelope of that
admission carries it in a `plugin_context` field below a fixed precedence sentence. The same
seam is an experiment surface (`plugin_context`), so the boson index can be measured against
a control before it is on by default.

This slice changes nothing in the memory arm: its overlay field, capture, `crew_memory`
envelope field, readout strata, tables and stored experiment records stay readable and
working. Removing them follows in later tasks, in the order the boson design §7 lists, with
overlay parsing kept tolerant of the concluded memory arms.

**Active-arm check (2026-12-06).** The memory arm's capture and delivery are left untouched,
so no running arm loses a dependency in this slice. This task ran as a claimed worker, whose
replica lists no experiments (`orbit.experiment.list` returned none) and which may not read
another workspace's records, so it could not read the owner's experiment table itself. The
last recorded memory experiment, exp-5342a4d6, concluded on 2026-11-21 ([ORB-26494]). The
removal tasks must repeat this check against the owner's `orbit experiment list` before they
change the memory arm, and surface any running or paused experiment with a memory arm first.

### Consequences

- A plugin, not Orbit, owns what a worker is told about its model's past work, and Orbit only
  bounds, frames and delivers it.
- The two blocks can coexist until the removal: a memory arm still delivers `crew_memory`,
  and a context plugin delivers `plugin_context`.
- Cost: the claimed capture runs inside the owner's admission section, so a slow plugin holds
  that section for up to Orbit's 5 s deadline on each claim.
- Cost: until the removal tasks land, the dormant memory code and the new seam both have to
  compile and pass tests.

## Task References

- [ORB-23105] — designs crew memory (this folder)
- [ORB-10736] — retired the native project-learning subsystem
- [ORB-23644] — adds the read-only Knowledge › Memory dashboard sub-tab
- [ORB-12718] — kept `.orbit/` untracked, including leftover learnings
- [ORB-23687] — orders the recent proposal board so decided proposals stay ahead of expiries
- [ORB-26494] — analyses the 2026-11-21 live readout
- [ORB-26501] — removes the external surface and keeps the machinery dormant
- [ORB-32885] — converts the capture and envelope path into plugin context blocks

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
