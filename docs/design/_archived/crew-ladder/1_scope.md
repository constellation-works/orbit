---
title: "Scope: crew ladder"
id: DS-54
owner: claude
created_date: 2026-10-29
updated_date: 2026-12-23
last_validated: 2026-11-07
status: Deprecated
feature: crew-ladder
doc_role: scope
type: design
summary: "Scope: an opt-in, operator-ordered ladder of crews (model and effort) per workspace; each complexity tier continuously trials the next cheaper rung on a small share of its tasks as a system-run experiment, promotes it on a sequential non-inferiority test and keeps going until a rung fails, so each tier settles at the cheapest crew that holds its quality, with demotion on evidence and, once the delivery-quality grader is adopted, a per-dimension code-quality guardrail"
tags: [crew-ladder, crew-pools, experiments, crew-performance, agent-scorecards, effort, decision-assistance]
---

# Scope: crew ladder

Retired in [ORB-22803] (2026-11-07): the owner removed the crew ladder while simplifying Orbit's
configuration. Its keys load with a deprecation warning and are ignored; tiers route through
`workflow.<tier>_complexity_crews`, and crews are compared with operator experiments.

Status: phase 1 shipped in [ORB-19999]: off/shadow ladder configuration, trials and reporting.
Promotion/demotion and delivery-quality integration below remain proposed; the offline
grader contract does not implement them. The whole feature is opt-in: nothing runs until
an operator sets a mode and names the tiers, and the code-quality guardrail is a second,
separate opt-in. The owner, 2026-10-30: crew complexity assignment was based
on feel and the experiment feature was manual, so assignment should be auto-adjusted,
with a "randomness" rate at which a crew is tried above its level, its level moving up when
it does well until it settles at its optimal level, or perhaps the same should be done for
the 'effort' level instead.

Bearing: which crews may run a tier is the operator's pool configuration
(`workflow.<tier>_complexity_crews`, `workflow.type_complexity_crews.<type>.<tier>`,
[crew pools](../../../config/06-crews.md#automatic-crew-pools-by-complexity)). Inside a pool,
[usage pressure](../../usage-pressure/1_overview.md) and
[crew performance](../crew-performance/1_scope.md) scale member weights, and admission writes
the drawn crew and its `crew_source` back to the task. A crew is a model, a provider and an
optional reasoning `effort`. The
[agent scorecards](../../agent-scorecards/2_design.md) score implementers per tier.
[Experiments](../../experiments/1_overview.md) randomise tasks between arms, one of which can be a
crew pool, read outcomes per arm (done rate, first-pass acceptance, repairs, recoveries,
escaped regressions, `cost_usd`) and file a proposed promotion task on an operator's
conclusion. `exp-4e3e0399` (half of medium to luna, haiku and muse-spark) is the first crew
experiment, run by hand, with a verdict expected around 2026-11-18. The proposed
[delivery-quality grader](../decision-assistance/specs/delivery-quality.md) ([ORB-20000],
design only) would grade each delivered code
change on six anchored dimensions (scope fit, robustness, structure, standards, verification,
maintainability), with abstention and coverage. It forbids any ranking or routing use until a
separate evaluated proposal and an explicit adoption decision; §
[Code quality](#code-quality-opt-in-gated) is that consumer's side.

## Monthly evidence review

`crew-ladder-review` shipped in [ORB-20118] and was demoted for unproven
yield in [ORB-20704] ([auto-task promotion](../../auto-tasks/1_overview.md#promotion-to-the-shipped-defaults)).
Orbit no longer seeds it; a workspace that already had a copy keeps it as a
workspace-local definition, with its settings and schedule. Its `0 9 1 * *` schedule means the first day at 09:00 host-local; enabling the
review does not enable the ladder. It mints a medium, backlog, no-diff chore
with `skip_if_open` deduplication through the existing scheduler.

The review reads the actual ladder configuration/report, complete standing and
applicable operator experiment readouts, newly settled evidence since the previous
review, at least 30 days of context and full trial denominators. It separates task
complexity, exact execution model, effort and configuration digest, assignments,
actual execution, settlement and horizon maturity. It reports quality and label
coverage, failures/repairs/recoveries, mature escaped regressions, supported total
delivery cost/tokens/time, exclusions, SRM, drift, guardrails and unknowns. Effort
comparisons require actual same-model, same-tier experiment support. Shadow
would-be assignments never measure candidate quality. Grading applies only when
independently enabled and adopted, and missing grades never become passes.

Every run attaches `crew-ladder-review.json` with configuration/trial digests,
cutoff/window/timezone, coverage/maturity, per-tier/model/effort comparisons,
evidence references, prior-review delta,
proposals/overflow and no-change reasons. Prior completed review artifacts are
fetched through artifact tools; absent evidence makes a baseline. Off,
unconfigured, shadow-only and insufficient-history runs can succeed as evidenced
no-ops. At most three duplicate-checked proposed revision/evaluation tasks name
exact settings/crews, before/after, evidence/verdicts, benefit/risks, AC, verified
modification targets and `spawned_from` to the chore, with filed-task readback.

This analysis cycle never rewrites configured pools/effort/order, enables
modes/tiers/grading, promotes/demotes, concludes system trials or launches
paid/live experiments. Existing operator precedence and off/shadow phase-1 policy
remain authoritative. Revisions follow supported task/configuration/operator
approval paths; this review does not implement the future promotion machinery.

## Problem

- **Pool membership is set by feel.** "Haiku is a low crew", "hard needs opus" are
  judgements made once and revisited when someone notices. Crew performance re-weights
  within a pool but never changes who is in it, so a cheaper crew that could handle a tier
  never gets the chance to show it, and a member that got worse stays.
- **Experiments answer one question at a time, by hand.** Each one needs a definition, a
  start, someone to read the verdict and a promotion. The question "what is the cheapest crew
  that can do medium?" is really a sequence of experiments (can luna? then can haiku?), and
  the answer changes whenever a model is updated, which is monthly.
- **Outcomes miss code quality.** Done, first-pass acceptance and escaped regressions say how
  work turned out, not whether the code is well structured, follows conventions or is
  properly verified. A cheaper crew can pass review and still leave weaker code, which a
  ladder that only reads outcomes would happily promote.
- **The real unit is model plus effort.** `opus·xhigh` and `opus·high` differ in cost and
  latency much as two models do. Pools name crews, so effort is already part of a crew, but
  nobody tests whether a tier needs the higher effort.

The current code shapes the fix: the experiment machinery already does the hard parts
(deterministic sticky assignment, claim capture, surface conflicts, per-arm outcomes with
cost, sample-ratio checks), and crews already carry effort. What is missing is something that
chooses the next question, decides it without an operator reading a forest plot, and acts on
the answer.

## Goal

The operator orders the workspace's crews into a ladder, cheapest to most capable. For each
complexity tier, Orbit keeps one trial running: a small share of the tier's tasks (the
exploration rate) goes to the next rung below the tier's current floor. A sequential
non-inferiority test on task quality decides the trial. A rung that holds the tier's quality
within a margin is promoted into the tier, and the next rung down is trialled. A rung that
falls short ends the descent, and the tier has settled. Promotions are proposed to the
operator by default, or applied automatically when the workspace opts in. Evidence keeps
being read after promotion, and a promoted rung that starts doing worse is demoted. Failed
rungs are retried after a while, because models change.

Opt-in: `mode` defaults to `off` and `tiers` to none, so a workspace runs trials only after
the operator sets both. Code-quality grading adds paid model requests, so it is a separate
switch (`delivery_quality`), and it can only gate promotion once the grader has passed its
own evaluation and the operator has adopted it for this use.

Unchanged: the configured pools stay the operator's and are never rewritten. Explicit crews,
purpose pools, run overrides, usage pressure, crew performance and manual experiments work as
today. A workspace without a ladder behaves exactly as now.

## Shape

### The ladder

```toml
[workflow.crew_ladder]
mode = "shadow"             # implemented: off | shadow; proposed: propose | auto
rungs = ["haiku", "luna", "sol@medium", "sol", "opus@high", "opus"]   # cheapest first
tiers = ["low", "medium", "hard"]   # default: none
explore_rate = 0.10
delivery_quality = "off"   # only off is currently admitted; shadow/guardrail are proposed
```

- **A rung is a crew reference.** Effort rungs are `<crew>@<effort>` references, for example
  `opus@high` beside `opus` (`effort = "xhigh"`), so no near-duplicate crew tables are
  needed and each effort keeps its own scorecard and trial evidence. One ladder covers
  models and effort levels together, so there is no second mechanism for effort.
- **The order is the operator's.** It is the cost and capability order the operator believes;
  Orbit does not infer it. A rung missing from the ladder is never trialled.
- **A tier's floor** is its cheapest rung in the effective pool (configured members plus
  learned ones, below). A tier whose pool has no ladder rung is not trialled.

Exploring "a crew above its level" and "a tier below its floor" are the same act seen from
the two ends. This design takes the tier's view because the decision (is this tier's quality
held?) and the evidence (that tier's outcomes) belong to the tier.

### Trials

One trial per tier at a time, for the rung directly below the tier's floor:

- **A trial is a standing system experiment.** The owner agreed on 2026-10-30 that a
  standing experiment is a good idea. It is created, started and concluded by
  `system:crew-ladder` through the experiment lifecycle, so assignment, claim capture,
  `surface_conflict` exclusion, outcomes, cost and the dashboard readout are reused
  unchanged. Arms: `control` with no overlay (the tier's effective pool) and `candidate` with
  a crew overlay of the single rung, at weights `1 − explore_rate` and `explore_rate`.
  Population: the tier, minus `exclude_types` and anything an operator experiment already
  covers on the crew surface.
- **Operator experiments come first.** A tier with a running operator crew experiment gets no
  trial; its tasks are excluded through the existing one-experiment-per-surface rule. Until
  `exp-4e3e0399` concludes, medium is not trialled.
- **Current controls stay coherent.** [ORB-20221] repaired reload handling so trial
  planning and lifecycle admission use the current ladder, pools and experiment controls
  together. An unreadable reload keeps ordinary admission's last-known-good settings
  but skips shared trial reconciliation rather than retiring another runtime's valid trial.
- **One rung, one tier.** A trial never skips a rung and never runs on two tiers for the same
  rung at once, so a bad rung costs at most `explore_rate` of one tier.

### The decision

A fixed-horizon verdict, which manual experiments use so that repeated looks do not inflate
false wins, would leave every trial waiting for an operator-chosen sample. A trial instead
uses a **sequential non-inferiority test**:

- **Quality per task.** A task scores 1 when it reached `done` with first-pass acceptance and
  no escaped regression of severity `medium` or worse within 14 days of landing; 0.5 when it
  reached `done` after review repairs or recoveries with no such regression; 0 otherwise.
  Tasks are counted only once their regression window has closed. The score is computed from
  the experiment's existing outcome records.
- **Margin.** `margin` (default 5 points) is how much quality the operator will trade for
  cost. The candidate is non-inferior when the control's quality exceeds the candidate's by
  less than the margin.
- **Looks.** The test looks after every `look_every` (default 10) settled candidate tasks,
  with alpha spent across looks (O'Brien–Fleming bounds, overall one-sided α = 0.05), up to
  `max_sample` (default 60) candidate tasks:
  - **promote** when the upper confidence bound of (control − candidate) is below the
    margin;
  - **stop** when the lower bound is above the margin, or at `max_sample` without promotion;
  - otherwise keep collecting.
- **Guardrails.** Any confirmed `critical` escaped regression on a candidate task, or a
  candidate done rate more than 15 points under control at any look, stops the trial at once,
  whatever the test says.
- **Cost is recorded, not tested.** The ladder's order already says the candidate is cheaper;
  the readout reports the measured cost difference so the operator can see it was.

Quality is compared within the tier, post-stratified by type where the tier mixes types, as
the experiment readout does by complexity.

### Code quality (opt-in, gated)

The outcome score above cannot see code quality. When the workspace opts in, trials also
read the [delivery-quality profile](../decision-assistance/specs/delivery-quality.md) of
their tasks, as a **guardrail**, never as a score term:

- **Per dimension, no composite.** For each of the six dimensions, the share of the arm's
  graded tasks at `weak` or `deficient`. The candidate fails the guardrail when, on any
  applicable dimension, the lower confidence bound of (candidate share − control share)
  exceeds `quality_grade_margin` (default 10 points). Grades are never averaged into one
  number, never added to the outcome score, and never offset a regression or a review
  finding; a high grade cannot rescue a candidate that failed on outcomes.
- **Why a trial is the right place.** The grader proposal warns against comparing crews that
  received different work. A trial's arms are randomised from one tier's population, so task
  mix is comparable by construction, and the comparison is arm against arm over the same
  period, not a crew's all-time distribution.
- **Coverage counts.** Show full enrollment, eligibility, frozen preselection and unsampled
  counts per arm. `min_grade_coverage` (default 80%) and the inter-arm gap (10 percentage
  points) use the **preselected grading frame per applicable dimension**, not full control
  enrollment. The denominator is selected eligible tasks minus host-approved N/A with
  available attribution and admission capture; unknown applicability, selected missing,
  partial/unattributed results, insufficient evidence, abstention, outage and budget gaps
  remain coverage gaps. Forced/excluded/hypothetical and non-code cohorts stay separate.
  Ten candidates and 90 controls with all candidates plus 10 seeded controls selected and
  valid have 100% sample coverage in both arms, with 80 controls visibly unsampled; this
  is not 11% failed coverage. One missing selected control gives 90% control coverage.
  An arm below the threshold or a gap over 10 points makes an adopted guardrail
  inconclusive, blocks promotion and stops at `max_sample` without promotion. The
  [offline evaluator protocol](../decision-assistance/2_evaluation.md#frozen-sampling-and-ladder-joins)
  defines exact denominators and join/capture identities; it authorizes no routing action.
- **Attribution.** Grades follow the implementation attempt the grader attributes, not the
  task's later crew. A task the reviewer repaired is graded on the implementer's attempt; a
  unit whose attribution is unavailable is excluded from the comparison and counted in
  coverage.
- **Bounded spend.** Preselect every eligible candidate and a seeded control sample of
  the intended same size before answers, retaining seed/algorithm, cohort/eligibility
  watermark, epoch, sampling probabilities and selected task IDs. Retries/restarts reuse
  that frame and never redraw favorable controls. Unsampled controls are visible population
  records, not failed grading calls. Requested calls are about twice the candidate count
  under a separately granted service budget; selected budget/outage gaps reduce sample
  coverage. No paid requests are authorized by the offline contract.
- **Gate.** `delivery_quality = "guardrail"` is refused at load until the grader consumer is
  enabled and its adoption for this use is recorded (the grader proposal's phase 5 and the
  separate decision it requires). The later proposed `shadow` integration would record grades for trial tasks when the
  grader runs and affect nothing. The landed phase-1 implementation currently refuses
  both `delivery_quality = "shadow"` and `"guardrail"`; only `"off"` is admitted.
  The versioned offline export does not implement that consumer integration.
- **What grades never do.** They do not change learned-member weights, crew performance,
  scorecard rankings or review authority. A demotion check (below) may read the same
  guardrail for learned members once it is adopted, and only for them.

### Acting on a decision

| Mode | On promote | On stop |
|---|---|---|
| `shadow` | Nothing is assigned: the system experiment runs in experiment `shadow` mode, recording which tasks would have gone to the candidate. The ladder report shows what would be trialled. | — |
| `propose` | The trial concludes with the candidate as winner, which files the experiment's usual proposed promotion task (add the rung to the tier's pool) and a decision request. The next rung is trialled only after the operator accepts. | The trial concludes with no winner; the rung is marked `failed` for the tier. |
| `auto` | The rung joins the tier's **learned pool** at once, and the next rung down is trialled. | As `propose`. |

- **The learned pool is a store record, not configuration.** It lists, per tier, the rungs
  the ladder promoted, each with the trial that promoted it. Draws read the configured pool
  plus the learned members. Orbit still never rewrites configuration or repository files.
  An operator who wants a promotion permanent adds the rung to the configured pool, and the
  learned entry becomes redundant.
- **Weight.** A learned member's weight is the weight of the tier's cheapest configured
  member, so promotion adds a peer, not a takeover. Crew performance and usage pressure then
  scale it like any member.
- **Provenance.** A draw that picks a learned member writes `crew_source:
  ladder:<tier>/<rung>`, and a trial arm writes the experiment's
  `experiment:<id>/candidate`, so the task's crew fields always say why a crew ran.
- **Reversing the experiments non-goal.** Experiments list automatic promotion and adaptive
  allocation as non-goals. `auto` reverses the first for this one case: the candidates are
  rungs the operator ordered, the change is an additive pool member held in the store, and
  it is reversible by demotion or by removing the rung. Allocation stays fixed per trial.

### Demotion

- **Learned members** are watched after promotion: their quality over the last
  `watch_window` (default 30) settled tasks in the tier, against the configured members',
  with the same margin, and the code-quality guardrail when it is adopted. A member that falls
  below it, fails the guardrail, or has a confirmed `high` or worse escaped regression, is
  demoted: removed from the learned pool in `auto`, proposed for
  removal in `propose`. A demotion marks the rung `failed` for the tier.
- **Configured members are never removed.** The ladder reports a configured member that
  fails the same check and files a decision request; changing the configuration stays the
  operator's.

### Re-trial

A `failed` rung is trialled again after `retry_after_days` (default 30), or at once when its
crew's model or effort changes (the crew's configuration digest moves). Evidence from an
earlier model never carries over, as in crew performance.

### Configuration

| Key | Default | Meaning |
|---|---|---|
| `workflow.crew_ladder.mode` | `"off"` | `off`, `shadow`, `propose` or `auto`. |
| `workflow.crew_ladder.rungs` | `[]` | Crew names, cheapest first. Unknown or disabled crews fail at load. |
| `workflow.crew_ladder.tiers` | `[]` | Tiers that run trials; none until the operator names them. `xhard` is allowed only by naming it. |
| `workflow.crew_ladder.explore_rate` | `0.10` | Candidate arm weight, between 0.02 and 0.25. |
| `workflow.crew_ladder.margin` | `5` | Non-inferiority margin in quality points. |
| `workflow.crew_ladder.look_every` | `10` | Settled candidate tasks between looks. |
| `workflow.crew_ladder.max_sample` | `60` | Candidate tasks before a trial stops without promotion. |
| `workflow.crew_ladder.exclude_types` | `[]` | Task types never trialled, for example `["security", "ui"]`. |
| `workflow.crew_ladder.watch_window` | `30` | Settled tasks per learned member for the demotion check. |
| `workflow.crew_ladder.retry_after_days` | `30` | Days before a failed rung is trialled again. |
| `workflow.crew_ladder.delivery_quality` | `"off"` | Current code admits only `off`. Proposed: `shadow` records trial grades without effect; `guardrail` gates promotion after separate adoption. Both later values are currently refused. |
| `workflow.crew_ladder.quality_grade_margin` | `10` | Points by which the candidate's `weak`/`deficient` share may exceed control's on any dimension. |
| `workflow.crew_ladder.min_grade_coverage` | `0.8` | Per-dimension graded share of the frozen preselected applicable grading frame each arm needs; unsampled controls remain separate enrollment counts. |

Ladder trials count toward `experiments.max_running`, and need `experiments.enabled`.

### Surfaces

- **`orbit crew ladder [--json]`** and `orbit.crew.ladder`: per tier, the configured pool, the
  learned members with the trials that promoted them, the floor, the active trial with its
  progress to the next look and its bounds, failed rungs with retry dates, and in `shadow`
  what would be trialled.
- **Experiments page.** Trials appear as experiments owned by `system:crew-ladder`, with the
  usual readout plus the sequential bounds and, with `delivery_quality` on, the per-dimension
  grade shares, coverage and guardrail state per arm.
- **Analytics › Crews.** A ladder panel: rungs down the side, tiers across, each cell
  configured, learned, trialling, failed or untried.
- **Decision channel.** Promotions in `propose`, demotions, and configured members failing the
  check.
- **Run and task.** `crew_source` as above; `orbit run show` names the trial for a candidate
  run.

## Non-goals

- **Adaptive allocation within a trial.** Weights are fixed per trial; the ladder adapts by
  choosing the next trial, not by shifting traffic mid-trial.
- **Upward strengthening.** Raising a tier's floor because its quality is poor (trialling a
  stronger rung) is not covered; demotion only removes learned members. A later phase may
  add it.
- **Learning the ladder order.** Orbit does not infer which crew is cheaper or stronger; the
  operator orders the rungs.
- **Rewriting configuration.** Learned members live in the store; configured pools never
  change.
- **Purpose pools.** Pilot, review, recovery and auto-fix pools are not trialled.
- **A code-quality score.** Delivery-quality grades gate promotion as a per-dimension
  guardrail only; there is no composite, ranking or routing multiplier from them.
- **On by default.** No mode, tier or grading is enabled by default, in any workspace.

## Concerns and honest limitations

- **Hard tiers learn slowly.** At 10% of a tier with tens of tasks a week, a hard trial
  collects a few candidate tasks a week, plus the 14-day regression lag. A hard promotion
  takes one to three months; low and medium settle in weeks. Raising `explore_rate` trades
  risk for speed.
- **Exploration costs real work.** A candidate that cannot do the tier produces failed or
  repaired tasks until the test stops it. The one-rung limit, `exclude_types`, the guardrail
  stop and the rate cap bound the damage; they do not remove it.
- **The quality score is a choice.** Weighting repairs at 0.5 and counting only `medium`+
  regressions are judgement calls, and the margin is the operator's price for cost. Both are
  explicit so they can be argued with.
- **Reviewer effects.** First-pass acceptance is another crew's verdict, as in crew
  performance; a strict reviewer drawn more often for one arm reads as worse implementation.
  Randomisation makes this noise, not bias, but it widens the bounds.
- **Model changes.** A provider updating a model mid-trial invalidates the evidence. The
  crew's configuration digest catches a changed model name; a silent provider-side change is
  not detected.
- **The grader is unvalidated.** The delivery-quality grader is design only, and the
  decision-assistance screens so far were negative. Until it passes its own calibration and
  holdout, the ladder decides on outcomes alone, and outcomes miss code quality. That gap is
  why the guardrail exists and why it waits.
- **Grading cost and coverage.** Each graded task is a paid request; budget or outage gaps
  make the guardrail inconclusive rather than permissive, which can stall promotions.
- **Interaction with crew performance.** A newly learned member starts at neutral
  performance, so it gets its configured-peer weight until evidence moves it.

## Phasing

1. **Ladder config, report and shadow — done in [ORB-19999].** The `workflow.crew_ladder` keys and validation,
   `orbit crew ladder`, and `shadow` mode: system experiments in experiment shadow mode, so
   the report shows which rung each tier would trial and which tasks would have gone to it.
   Nothing changes for any task.
2. **Trials with `propose` — not filed.** Live system experiments, the quality score, the sequential test
   with its looks and guardrail stops, promotion and stop handling, failed rungs and re-trial,
   and decision requests. Promotion goes through the existing promotion task.
   `delivery_quality = "shadow"` records trial tasks' grades when the grader runs.
3. **`auto` and demotion — not filed.** The learned pool record, draws that include learned members with
   `ladder:` provenance, the demotion watch, and the Analytics › Crews ladder panel.
4. **Code-quality guardrail.** Filed only after the delivery-quality grader is adopted for
   this use: `delivery_quality = "guardrail"`, per-dimension shares with intervals,
   coverage rules, seeded control sampling, and the guardrail in the demotion check.
5. **Later.** Each filed only when needed: upward strengthening, per-type ladders (trials per
   type pool), `xhard` trials by default, and purpose pools.

## Open questions

1. **Quality score.** Is 1 / 0.5 / 0 the right scale, and should a `low` regression count?
2. **First slice: effort or models?** Starting with effort rungs only (`opus@high` under
   `opus` in hard, `sol@medium` under `sol` in medium) is the safest first trial: same model,
   lower cost, quick evidence. Should phase 2 start there before cross-model rungs?
3. **Learned weight.** Should a learned member start at its peers' weight, or ramp up over
   its first watch window?
4. **Guardrail dimensions.** Should every dimension gate promotion, or only robustness,
   verification and scope fit, with structure, standards and maintainability shown but not
   gating?
5. **`xhard`.** The pilot never demotes out of `xhard`. Should the ladder ever trial there,
   or is `xhard` always the operator's?

## Acceptance (feature level)

- A ladder naming an unknown or disabled crew fails to load naming it; a workspace without a
  ladder, with `mode = "off"` or with no tiers listed, draws exactly as before and creates
  no trial.
- In `shadow`, `orbit crew ladder` shows for each tier its floor and the rung it would trial,
  and no task's crew changes.
- In `propose` or `auto`, each listed tier runs at most one trial, for the rung directly below
  its floor, at `explore_rate`, and excludes tasks of `exclude_types` and tasks an operator
  crew experiment covers.
- A trial promotes only when the sequential bound is inside the margin at a look, and stops on
  the bound, at `max_sample`, or at once on a guardrail breach; every look's bounds are
  recorded.
- In `propose`, a promotion files a proposed promotion task and a decision request and does
  not change any draw; in `auto`, it adds the rung to the tier's learned pool, later draws can
  pick it with `crew_source: ladder:<tier>/<rung>`, and the next rung is trialled.
- A learned member that falls below the margin over its watch window, or has a confirmed
  high-severity escaped regression, is demoted and its rung marked failed; a configured member
  is only reported.
- A failed rung is trialled again after `retry_after_days`, or when its crew's model or effort
  changes.
- `delivery_quality = "guardrail"` is refused at load until the grader is adopted for this
  use. Once on, a candidate whose `weak`/`deficient` share exceeds control's by more than the
  margin on any dimension is not promoted, and an arm under `min_grade_coverage` on its frozen preselected applicable dimension
  frame, or an inter-arm sample-coverage gap over 10 percentage points, makes the guardrail
  inconclusive, never a pass. Full enrollment, selection and unsampled counts stay visible;
  unsampled controls do not count as grading failures. Grades never change
  weights, rankings or review outcomes.

## Task References

- [ORB-19999] — shipped phase 1: ladder config, report and shadow trials
- [ORB-20000] — proposes the advisory delivery-quality grader the guardrail would consume
- [ORB-20118] — shipped the monthly evidence review without enabling ladder modes or routing
- [ORB-20221] — repaired trial reconciliation across runtime configuration reloads
- [ORB-20704] — demoted the unproven monthly review default while preserving workspace copies

The reused machinery is in the [experiments](../../experiments/1_overview.md) and
[crew performance](../crew-performance/1_scope.md) designs.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
