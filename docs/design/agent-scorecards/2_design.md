---
title: Agent Scorecards — Design
owner: claude
created_date: 2026-10-18
updated_date: 2026-12-31
last_validated: 2026-12-11
status: Draft
feature: agent-scorecards
doc_role: design
type: design
summary: Implemented Agents dashboard view under Analytics; covers problem attribution, the shared score, per-role terms, the API, CLI and MCP contract, scan budget and delivery tracks.
tags: [agent-scorecards, dashboard, analytics]
paths: ["crates/orbit-core/src/app/agent/**", "crates/orbit-web/src/api/agents.rs", "crates/orbit-web/src/runtime_memo.rs", "crates/orbit-common/src/governance/agents.rs", "crates/orbit-cli/src/command/agents/**", "crates/orbit-core/src/app/codebase/pilot/**", "crates/orbit-core/src/app/codebase/lock_wait.rs", "crates/orbit-core/src/app/codebase/fact/**", "crates/orbit-web/assets/dashboard/**"]
related_features: [user-interface, review-gate, finding-verification]
related_artifacts: []
---

# Agent Scorecards — Design

This document describes the implemented Agents view under Analytics: one scorecard per agent role, ranked by model and recorded reasoning effort. Its **Draft** status records the design's approval state, separately from the shipped delivery tracks in §10. It specifies attribution, the shared score, each role's terms and the API payload.

The core, dashboard and role tracks have landed. Sections marked **Current** describe the code: the destination and layout (§1), the ranking unit (§2), attribution (§3), the shared score (§4), the Implementers, Reviewers and Pilots roles (§5.2–5.4), the API (§6), the CLI and MCP (§7) and the scan and cache (§8). Everything else is the target. The view itself is described in [user-interface 2_design.md §5c](../user-interface/2_design.md#5c-analytics--agents).

## 1. Destination and Layout

**Current**.

**Agents** is an Analytics view, listed in the Analytics sub-nav beside Metrics, Reliability, Codebase, Resources, Forecast, Cost and Experiments; there is no standalone Agents rail destination. Its secondary tabs are **Rank** (`#analytics/agents/rank`, the default, the implementer model ranking of the [model ranking design](../model-ranking/2_design.md)) and then the roles: **Implementers** (`#analytics/agents/implementers`), **Reviewers** (`#analytics/agents/reviewers`) and **Pilots** (`#analytics/agents/pilots`). Each role tab shows its count of ranked rows. Reopening Analytics from the rail returns to the remembered Analytics view, including Agents with its remembered role. Navigation changes:

- Old `#agents/<role>` links open `#analytics/agents/<role>` in place, keeping the window, so Back is not trapped. The Orchestrators tab is retired: `#analytics/orchestrators`, `#analytics/agents/orchestrators` and `#agents/orchestrators` open Rank.
- The Task pilot tile and its section leave Analytics › Codebase. The Codebase view keeps its path rankings, change coupling and lock contention.

Every role tab has the same layout:

1. **Ranking.** One row per model and recorded reasoning effort, labelled `model @ effort`: rank, the row label with its contributing crews as secondary detail, support (the role's unit of work), four or five role-specific columns, and the score as a bar and number. Ranks are dense over the ranked rows: an unranked (below-support or unjudged) row never consumes a rank, and tied band ranks on the model-ranking board advance by one band, never by the band's size, so no rank number is skipped. A row is a button that selects it. Rows below the minimum support are greyed, tagged `below 10` and listed last. An unjudged row (§4.3) is greyed, tagged `unjudged`, shows `unjudged` instead of a score and listed after them.
2. **Detail** (right column) for the selected row: rank, score, raw score and the fleet average it was pulled toward, an **Agent profile** radar comparing each axis with its expected rate or the ranked fleet's median (§1.1), a **Score breakdown** (each term's weight, contribution and bar), and **Shown, not scored** (cost, time and other context). Under the row label, **Completed invocations** lists that row's `effort_breakdown`: completed invocations for the model across the crews that contributed its units, at every recorded effort, each entry naming its crew. An info hint states that these counts are not the row's scored units (each unit counts once, under its main invocation's effort), and that provider default and effort unknown stay distinct and are not read from current crew settings. The ranking button's title carries the same list. The same header is used for Implementers, Reviewers and Pilots.
3. **One role-specific panel**, for the roles that have one. Implementers show **Regression rate by change size**, a display-only view of regression rate by landed change size, one curve per crew reference as dispatched, served by the size-curves route (§6). Models recorded under one crew reference pool into that reference's single curve and appear as metadata, so the `opus@medium` and `opus@high` crew references stay separate curves; the ranking above stays one row per model and recorded effort. The score-against-cost chart and first-reviews tier comparison were removed as a product decision and stay removed, so cost appears only under **Shown, not scored**. Reviewers show how each reviewer's verdicts turned out, and flag an accept rate well above peers. Pilots show assessed tier against observed tier.
4. **How the score works.** A disclosure listing every term with its weight and definition, plus the smoothing formula.
5. **Who each problem counts against.** A collapsed disclosure: one bar across the window's problems, split by owning role plus a **Not scored** segment, with the current role highlighted and each role's legend entry linking to its tab. The retired **Orchestrators** owner has no tab and no link, and no problem counts against it now (§5.1 moves its problems to **Not scored**), so its segment and legend entry appear only if the payload counts a problem against it. This strip is how a reader sees the one-owner rule at work.

Reviewers also carry a **provisional** banner above the ranking while any PR review-gate settlement in the window is within the inclusive 14-day miss lookback measured from the scan (§4.4); a gate review exactly 14 days before the scan is still provisional. Only those gate settlements count toward the provisional total. Sweep review-job units are never provisional, even when they fall within the lookback. A reviewer whose accept rate is well above its peers' carries an `accepts often` tag under its name in the ranking (§5.3). A role module supplies the banner and the row tags through optional hooks beside its panel.

The view opens on a count window, `last 500`, and offers `last 1000` beside the calendar windows 7d and 30d. Other shared windows (1h, 24h and all) fall back to `last 500`, which stays selected while the panel follows its own count. A calendar tab hands the view back to the shared window. The panel header names the count, with the date it reaches back to behind its info hint. It is read-only and scoped to the selected workspace; the aggregate view shows the usual placeholder. It builds HTML with `el()` and the radar with inline SVG. The ranking table keeps its `overflow-x` box. Above 1800 px the detail column sits beside the ranking, and at 1800 px and below the ranking spans the full width and selecting a row opens the detail in a modal dialog.

### 1.1 Agent profile radar

Every role's detail column places an inline SVG radar between the score header
and **Score breakdown**. It compares the selected model-and-effort row with the fleet in
the same role and window. Each axis is one scored term or one shown-not-scored
context axis, and it is drawn against one of two references, chosen per axis:

- **Expectation-adjusted** axes have an expected count for the row's term, which
  the implementers' tier- and size-adjusted expectations supply (§5.2). The dashed
  middle ring is meeting expectation (zero excess), and the axis ranks the row's
  signed excess, `weight × (agent rate − expected rate)`, within the ranked fleet.
- **Fleet-median** axes have no expected count. The dashed middle ring is the
  ranked fleet's median rate, and the axis is the row's percentile in that fleet.
  Reviewers and Pilots carry no expected counts, so every one of their axes is
  fleet-median, and so is every shown-not-scored context axis.

On both kinds outward is better and the reference sits on the middle ring (radius
0.5). The per-axis weight and signed contribution (below) explain why a row with
some inward axes still ranks where it does. The chart does not reconstruct the
smoothed final score. On an expectation-adjusted axis the **Score breakdown**
beside it carries the same full-precision excess that the radar places.
Fleet-median axes place against the fleet median instead: their radar
disclosure gives the gap to that median, while the breakdown of a Reviewer or
Pilot row gives `weight × rate` for each scored term (§6), the raw-score term
with no median subtracted.

- Each `scorecard.terms` entry is an axis. The denominator is
  `row.term_units[key]` when present, otherwise `row.units`, labelled with the
  term's `unit` or the role's `unit`. Displayed rates use `row.per_100[key]`.
  Credit axes point out for higher rates; negative-weight axes invert and say
  **fewer is better**.
- Expectation-adjusted axes place the row by `row.contributions[key]`, the
  signed excess the score sums (`weight × (full-precision rate −
  full-precision expected rate)`) at full `f64` precision, with floating-point
  ULP noise around zero mapped to positive zero [ORB-26791]. It is not a difference of the
  two-decimal display rates. A positive or negative excess that those display
  rates would turn into zero still plots on that side of the middle ring. Exact
  zero excess, including a raw count equal to its expected count, sits at radius
  0.5. Positive excess (it helps the score: credit above expectation, or a
  penalty below it) ranks by percentile among the fleet's positive excesses and
  fills 0.5 to 1; negative excess ranks among the negatives and fills 0 to 0.5.
  The worst excess sits nearest the centre, and an outlier stretches only its
  own half. If the supported fleet has no excess of that sign on the axis, a
  positive value sits at 0.75 and a negative one at 0.25.
- On a fleet-median axis, the row's rate scales independently by its percentile
  among ranked rows with supported evidence for that term: the share of
  supported rates below the row's rate, plus half the share equal to it,
  inverted for a penalty.
  A rate equal to the fleet median uses radius 0.5. One extreme outlier
  occupies only the outer percentile steps, so it cannot stretch a span and
  squeeze every normal crew toward the good or bad end, and different rate
  magnitudes do not dominate. A constant fleet axis sits at 0.5 for every
  supported value. These are relative positions, not absolute quality
  targets.
- The contrasting dashed polygon is the reference on every axis. It sits on the
  middle ring (radius 0.5) wherever that axis has a supported fleet comparison,
  and an axis with none leaves a gap in it. On an expectation-adjusted axis it is
  zero excess, meaning the row's expected rate, not a fleet statistic. On a
  fleet-median axis it is the unweighted median of those same supported ranked
  rates, averaging the two middle rates when the population is even. Outliers do
  not move it off the ring. An agent with more units has no extra weight here.
  The selected polygon has a solid stroke and fill; medians, expected rates and
  scales refresh whenever the scorecard rows change.
- The legend's reference key names the chart's basis: **Expected (tier/size)**
  when every axis is expectation-adjusted, **Expected / fleet median** when the
  chart mixes the two kinds, and **Fleet median** when none is. The plot's
  accessible name says the same. When an axis has no data, the legend also
  shows **No data (no marker)** [ORB-29763]; a radar with every axis scored has no such key.
- Roles with fewer than five scored terms add count-valued **Shown, not
  scored** axes, stopping at five. The fixed preference order is unclassified
  rework/regressions, dropped initiative, unknown origin, infrastructure
  rework, no-cause rework, and unclassified regressions. Their rate is `100 × stat.value / row.units`, with fewer
  outward; dashed spokes, italic labels and **unscored** identify them. Hours,
  dollars, percentages, structured stats and already-scored keys are excluded.
- A row below `min_support` has a muted chart and **Too little evidence to
  compare** note. Unsupported terms (`provisional_terms`, zero units or an
  own denominator below `warning_min_support`) are gaps. An implementer
  row whose `reviewed_units` is 0 has no reviewed denominator, so its
  review-derived axes (`first_pass_accepts`, `review_rejects` and
  `reviewer_repairs`) are gaps with the reason **no reviewed deliveries**,
  never a centre (worst) or rim (best) zero. Their expected rate is
  **unavailable** in the vertex disclosure, accessible name and table: the
  zero expected count has no denominator, so it is not an expected rate of 0.
  A measured zero with reviewed deliveries keeps its zero rate. `reviewed_units` is a
  count of the row's tasks with a settled first review and the scoring
  denominator for those three terms. With none, API rates are null and contributions are zero. In the
  ranking, a review column that no row can score leaves the table and one note
  above it names the hidden terms and why; a column some rows can score keeps its
  values and marks the rest with a compact **—** (title **no reviewed
  deliveries**). Measured zeros stay values.
  A positive reviewed count below `review_min_support` (30) is rated and
  shown but provisional, so those axes are gaps too (§5.2); zero is
  unmeasured. For Reviewers, provisional reviews are context on the
  missed-regressions axis: a supported rate remains plotted, and its evidence
  gives the provisional review count. Other observed terms remain available.
  An explicitly unmeasured
  missed-scope-block source is also a gap. Unsupported rates never enter the
  fleet reference. If no fleet rate is supported, that axis has no comparison.
  Missing vertices have no marker, on the rim or the centre, so a gap never
  reads as a best or worst value. Their spoke is dotted, their numbered endpoint
  is the hover and focus target, and the reason sits in that disclosure. Lines
  connect only adjacent available vertices and incomplete polygons have no fill.
- Numbered spokes map to full axis labels beneath the plot at narrow widths.
  Hovering a vertex or its numbered endpoint, focusing or clicking it
  discloses one line for that axis: its term, the agent's rate per 100
  units, the reference rate with its basis, the axis weight, its signed
  contribution, raw count, denominator and evidence state. The reference is
  labelled `expected` on an expectation-adjusted axis and `fleet median` on a
  fleet-median axis. On an expectation-adjusted axis the contribution is the
  score's signed excess (`row.contributions`, full precision with exact zero for
  equal rates), labelled **contribution**, and the Score Breakdown uses that same
  excess. On a
  fleet-median axis it is `weight × (agent rate − median rate)`, labelled
  **contribution vs fleet median**; the Score Breakdown has no median gap there
  and shows `weight × rate` instead (§6). The count reads
  `N raw (E expected)` on expectation-adjusted axes, where E is the expected
  count, and `N raw` otherwise. Unscored axes show **unscored** for weight and
  contribution; gaps show **—** for the agent rate and contribution and name
  their reason.
  The SVG has an accessible name, and a visually hidden table carries the same
  numbers, one row per axis. Its headings follow the mix of bases:
  - All expectation-adjusted: Axis, Agent rate, Expected rate, Weight,
    Contribution, Raw and expected counts, Evidence.
  - Mixed: Axis, Agent rate, Reference rate, Weight, Contribution, Counts and
    units, Evidence. Each Reference rate cell names its basis in brackets,
    `(expected)` or `(fleet median)`, and that row's Contribution is measured
    against the same reference. The Contribution heading names no basis, so the
    reference cell is where a reader finds it.
  - All fleet-median: Axis, Agent rate, Fleet median rate, Weight, Contribution
    vs fleet median, Raw count and units, Evidence.

  The table caption says expectation-adjusted when any axis is, and ranked fleet
  otherwise. The Evidence column gives the gap reason or `supported`. No chart
  library is needed; the implementers' `reviewed_units` and `term_units` fields
  name the review denominator.

## 2. Ranking Unit

**Current.**

A row is a **model and recorded reasoning effort**, labelled `model @ effort`, for implementers, reviewers and pilots. The crews whose units the row groups are secondary detail (`crews`, with `crew` kept as the first of them so a detail selection by crew still resolves; `row_effort` / `--effort` / the `effort` query parameter narrows an ambiguous crew-and-model selection to one row). A bare crew name never implies an effort: bare crews set their own effort in configuration, that configuration changes over time, and `workflow.auto_effort` bands choose effort per task, so effort is read from recorded telemetry, never from crew configuration at scan time. The one exception is the last fallback below: a unit's own recorded crew label that is a `<crew>@<effort>` reference states its effort.

- **Grouping key.** The key is `(model, reasoning_effort)` in exactly the encoding `agent_effort_usage` uses for the model ranking's effort split, so the scorecards and the model ranking (model-ranking design) never disagree on what a model-and-effort population is: a rendered effort is its wire name (`low`, `medium`, `high`, `xhigh`, `max`); a present dispatch identity with no rendered effort is `null` and is labelled **provider default**; and a historical invocation with no dispatch identity is `unknown` in stored records unless the backfill below recovers one. Units that remain at unknown effort (with no recorded source and no explicit crew-label fallback below) form a separate **effort unknown** row per model and are never folded into a known effort. Dispatch identities have been recorded at launch since 2026-10-31T01:48Z. The model ranking still pools its board rows by model alone; its `effort_split` and these scorecard rows share this one key and encoding.
- **Per-unit attribution rule.** Effort is attributed per unit of work from that unit's own invocations: the invocations of the unit's job run whose activity matches the role (implementing for an implementation attempt, reviewing for a settled review, piloting for an assessed task), narrowed to the unit's own round by the model it recorded and, when the producing step or worker is known (a pilot receipt's worker, a review settlement's gate), by that exact activity id, and for a later review settlement by ending after the previous settlement on the task, preferring invocations linked to the unit's task. A run carrying several rounds (an initial and a repair pilot, a before-PR and a before-landing review) never lends one round's effort to another round's model. A review-job filing attempt — and its REJECTED-finding charge — is the exception: the filing task runs as a task executor, so its effort comes from the filing task's executor invocation (`implement_one` / `agent_implement`), never from a review (`*review*`) invocation in the same run, matching `MainActivity::ReviewJob` in `effort.rs`. A unit whose matching invocations ran at more than one effort counts under the effort of its **main invocation** — the matching invocation with the longest recorded duration, ties broken by the latest end time then the highest invocation id. When no completed invocation of the unit's run matches — the agent launched but its invocation never completed (the run failed, was interrupted, held or cancelled) — the unit counts under the effort of that run's launch record (`agent_executions`) for the same activity and model, narrowed to the unit's own round by the same activity-id and settlement bounds; when several launch records match, the latest one (by launch time, then launch id) decides. A launch record for another model or another activity in the same run is never used, and a unit with a completed matching invocation is attributed from that invocation exactly as before. A unit with neither a matching invocation nor a matching launch record (no recorded run, or a run that recorded neither of its own round) has no recorded effort and counts as `unknown` unless its recorded crew label states an effort under the crew-label fallback below; a unit with no recorded run never borrows a same-task invocation from another attempt or run. Charges and landed credit follow the row of the run they charge or credit, by the same rule.
- **Backfilled identities.** An invocation that completed before dispatch identities were recorded can get one from `orbit migrate --backfill-dispatch-effort`, an operator-run, one-shot store workflow (never run when a store opens) that each host runs against its own store [ORB-23823]. Every launch since about 2026-09-10 is audited as a `cli.invocation.started` event whose redacted argv carries the effort flag Orbit rendered (`--effort X` for Claude, `model_reasoning_effort="X"` for Codex, `--reasoning-effort X` for Grok and Muse); since 2026-10-29 the event also records the resolved effort directly. For an invocation with no identity, the workflow takes the events of the same workspace, run and model that started within a minute of the invocation's end minus its duration; where they all render one effort — from the recorded effort, the argv, or both agreeing — it records that effort (the provider default, `null`, when the argv carries no effort flag). An event with no argv but a recorded effort is evidence; an event with neither is none, never the provider default. The identity's crew is the run's resolved crew only for the run's executor invocation (`implement_one` / `agent_implement`) and is absent otherwise. A backfilled identity reads exactly like a dispatch-time one, so its units join the matching `model @ effort` row; its stored record also carries a `backfill` provenance (source event type, matched event ids, time recorded) that a dispatch-time identity lacks. Invocations that already have an identity are never changed, and a rerun changes nothing. The same workflow also records one launch record per `cli.invocation.started` event [ORB-23945] for a run whose invocation never completed (no invocation exists to carry an identity). Each launch is attributed to the step its causal links name — the launch's `parent_event_id` is the `activity.started` that launched it, whose parent is its `step.started`, and a run-level activity with no step (`final_recovery`) is named by its own `activity.started` — else to the one step whose `step.started`/`step.finished` audit interval contains it, and stamped with that event's time [ORB-24150]. The links tell nested steps (`implement_one` inside `implement_bundle`, `pilot` workers inside `pilots`) and parallel workers apart where their intervals overlap; before them, 1,726 launches on one follower and 260 on another were left unrecorded for overlapping or missing intervals; the scan's launch-record rule above then attributes the unit, and when several launch records match, the latest one decides. A rerun writes nothing. A dispatch-time record, which has no backfill provenance, already covers the closest launch of the same run, step, provider and model whose start is within a minute, including a sibling whose effort cannot be read, so the backfill does not write a second row for that launch. That unreadable sibling can own the dispatch-time row and is never assigned an inferred effort; a later readable launch of the same step is recorded from its own evidence. A launch neither its links nor a single step interval proves, a launch that names no provider, or a launch whose own effort sources disagree or cannot be read, is left unrecorded, and the report counts each cause on its own. What stays **effort unknown**, by population (unless the unit's recorded crew label supplies an explicit `@<effort>`): (1) invocations with no matching launch event, including launches that predate the 2026-09-10 argv audit and the 2026-10-29 recorded effort, so they carry no readable effort source; (2) invocations whose matching launches disagree on effort or carry an effort this binary cannot read, and launches whose own recorded effort and argv disagree or whose effort this binary cannot read; (3) launches neither causal links nor a single step interval proved, and cancelled or interrupted runs with no surviving `cli.invocation.started` event — `cli.invocation.activity` events carry only a provider, a byte count and a message excerpt, never an argv or an effort, so they cannot recover one; (4) attempts a follower ran whose follower reported no effort, neither at settlement nor later through its late effort report below (the owner holds no invocation, launch or audit for them; see Pulled attempts in §11), including runs absent from this store entirely; and (5) units with no recorded run. A `model unknown` row has the same shape: its model is recorded nowhere local (no local run's `crew_model`, no settlement model), which is why such rows usually share populations (3) and (4). Effort is never taken from bare crew configuration or a bare crew name (the crew-label fallback below reads only an explicit `@<effort>`), and never from a crew's current config for a run that predates a config change: no config history is recorded beside a run, so that source can never prove a historical effort.
- **Late effort reports from followers.** An attempt a follower settled before followers reported effort ([ORB-23825]) is unrecoverable from the owner's store alone, but the follower that ran it holds the implementing invocation and its dispatch identity. `orbit migrate --backfill-claimed-effort`, run on the follower, reads the effort of each claimed leaf it settled from its own store by the settlement's rule (the leaf run's main implementing invocation, else its latest matching launch record) and sends it to the owner over the drain's internal route as `orbit.drain.claim.effort` [ORB-24115]. The same report carries the model of that same record as `crew_model` when the record names one [ORB-24150]; it is never derived from a crew name or configuration. The report also carries the crew the leaf run used as `crew` [ORB-24206], read from the follower's run record and kept with the effort row (or a companion crew row when enriching an earlier crewless report), so an attempt settled without a settlement record is keyed to that crew and its model together. A report without `crew` (a follower that predates it) keeps the crew the task held when the attempt started, unless that crew has known models and none is the reported model; then the attempt is keyed to the one crew among the task's recorded crew assignments and current crew that is known to run that model, or to `crew unknown` when there is none or more than one (see the bullet that starts “An attempt that no local job run records”). The follower runs `--backfill-dispatch-effort` against its own store first when its invocations predate dispatch identity; this report does not change that matcher. The owner accepts a report only from the machine the claim ran on, for the leaf run bound to it, once the claim is settled. Both checks read the claim's own records (its executing machine and its bound run, written under that follower's session), not the settlement record, so a claim that settled before the owner kept settlement records is accepted too [ORB-24150], provided the task's history also names the claim as pulled. It keeps the effort and the model each in its own immutable row beside the claim (`distributed-late-leaf-effort-v1`, `distributed-late-leaf-model-v1`, and `distributed-late-leaf-crew-v1`), and claim inspection fills the settlement record's effort and model from them only while that record holds none; a claim with no settlement record has only these, and the scan reads them as that pulled attempt's reported effort and model. The scorecards read them through the same reported-effort fallback and settlement model as a settlement's report, with no new inference path. The owner never overwrites effort or model: a report of the value the claim already holds, on its settlement or from an earlier report, replays; if it newly carries a crew and the claim has none, the owner records that crew in the companion row; a different effort or model is refused as `effort_conflict` or `model_conflict`, the held value stands, that report writes neither values nor crew, and the follower counts it. A rerun records nothing. An owner whose build predates the report refuses it unread on its internal drain route, before any store write, and the follower counts it as `owner_unsupported`; a follower that predates it never sends one. An owner that knows the effort report but predates the model warns about the unknown `crew_model` field, ignores it and records the effort; its answer carries no `model_outcome`, so the follower counts the model as `models_owner_unsupported`. An owner that predates accepting claims without a settlement record refuses those reports as before, writing nothing; a follower that predates the model report sends the effort alone, which a newer owner records as before. What still stays **effort unknown** after this backfill (unless resolved by the crew-label fallback): leaves whose follower holds no matching invocation or launch record (including one that never ran `--backfill-dispatch-effort` where its invocations predate dispatch identity), which the report counts as `effort_unknown`; leaves whose run record the follower no longer holds (`no_leaf_run`); and every leaf of a follower that never runs the backfill. A model stays **model unknown** in the same cases, and when the follower's matching record names no model (a model rides only with a known effort).
- **Crew-label fallback.** Last, after the unit's main invocation, its run's latest matching launch record and its follower's reported effort, a unit none of those gives an effort counts under the `@<effort>` of its own recorded crew label when that label is a `<crew>@<effort>` reference (`opus@medium`, `grok@high`) [ORB-24150]. The label is the unit's own record: the local implementation run's `resolved_crew`, a pulled attempt's settlement crew (else, when neither its settlement nor its late report names a crew, the crew the attempt is keyed to: the crew task history had assigned when the attempt started, unless that crew has known models and none is the reported model, as the bullet that starts “An attempt that no local job run records” describes), a review settlement's reviewer crew, or a pilot run's crew. It is the reference the unit was dispatched under, so a row never reads `effort unknown` while the crew under it states the effort. A recorded source always wins, even when it names a different effort than the label. A bare label (`opus`, `sol`) names no effort, and no per-unit record keeps the effort a bare crew resolved to at dispatch: the job run stores only `resolved_crew` and `crew_model`, and crew-assignment history only the crew and its provenance. Such units stay **effort unknown** until a backfill above records their invocation or launch effort; today's crew configuration is never read back. Each row carries `effort_sources`, its units counted by the source that decided their effort (`invocation`, `launch_record`, `follower_report`, `crew_label`, `unrecorded`), and `orbit agent show` prints it as `Effort source: …`, so a crew-label effort is told apart from a recorded one. The model ranking's `effort_split` counts an implementing invocation with no dispatch identity under its run's crew-label effort when the scorecard resolved that run's attempt from the label; an implementer unit with no invocation at all is not in that invocation table, before or after.
- Two efforts of one model are two rows, however many crews ran them; one crew that ran a model at two recorded efforts contributes units to both rows and is listed under each.

- An implementation run with no `crew_model` is ranked as `model unknown` under its crew. It is never assigned a model guessed from the crew's configuration, because configuration changes over time and a guess would quietly merge different models into one row. The payload reports, per row, how many of its runs had no model.
- An attempt that no local job run records, such as one another machine pulled, is charged to the crew and model on the settlement record of the claim its `pulled_by` entry names (`claim_id`), under the reasoning effort that record keeps. Where that record names no crew, the late report's `crew` [ORB-24206] fills it, and it is taken with the late model rather than the assigned crew. The follower reports the leaf run's `resolved_crew` and `crew_model` with every settlement, handoff, failure or release, and the owner keeps them on that record. Since [ORB-23825] the follower also reports the leaf's effective reasoning effort: the effort of the leaf run's main implementing invocation, else its latest matching launch record, read from the follower's own store exactly as the per-unit attribution rule reads this host's. The record keeps it in the grouping key's encoding (the wire name, `null` for the provider default, absent when unreported); on the settle call the provider default travels as `provider_default`, because tool input drops a `null` parameter. The owner uses it only when it holds no matching invocation or launch record of its own for the attempt's run, and the attempt is effort-unknown when the follower reported none (it did not know it, or predates the report). The reported effort is never derived from the owner's crew configuration, which can name another effort for the same crew. Without a record, or for a field it lacks, the crew falls back to the one task history had assigned when the attempt started, and the model is `model unknown`. That fallback takes the crew and the model from different records, so it never pairs two that contradict each other [ORB-24967]. A crew's known models are the models the records show it running: every crew and model that one local implementation run, one claim settlement or one crew-naming late report names together. The crew definitions are not that evidence, because they give what a crew resolves to on this host now, not what it ran on the follower then. When a late report names a model and no crew, and the history crew has known models that do not include it, the attempt is keyed to the one crew among the task's recorded crew assignments (and its current crew) that is known to run that model; when none or more than one is, the attempt is `crew unknown` with the reported model. A history crew with no known model, or one known to run the reported model, is kept. The stored per-task facts are recomputed when the known models change. The run is the one the `pulled_by` entry names. An attempt with neither a run, a recorded crew nor an assignment is `crew unknown`.
- Task authorship is not ranked. The orchestrators role was removed [ORB-23582] (§5.1); a task's `orchestrator` and `orchestrator_model` attribution, introduced by [ORB-17291], is still recorded on the task, but no scorecard reads it.

## 3. Attribution: Each Problem Has One Owner

**Current** for every problem in §3.1.

Every problem counts against exactly one role, or against none (**Not scored**). Credit is separate: when one role's problem is caught or fixed by another, the catcher may earn credit (a reviewer's held finding), but the problem still counts once. The rule is recorded as [Each problem counts against exactly one role](./4_decisions.md#each-problem-counts-against-exactly-one-role).

### 3.1 Owner by problem

| Problem | Record | Owner | Charged to |
|---|---|---|---|
| Description or criteria edited after the first implementation run started | task-field history naming the document | Not scored (`spec`) | — |
| Agent blocker whose kind names a criterion, spec, requirement, scope or ambiguity | `task_blocked_by_agent` | Not scored (`spec`) | — |
| Final-recovery escalation citing the criteria | `final_recovery_escalated` | Not scored (`spec`) | — |
| Repeat run, `[BLOCKED]` PR, unmerged delivery PR or operator requeue with cause `spec` | history, failure handoff, PR refs | Not scored (`spec`) | — |
| The same rework with cause `crew` | same records | Implementer | the implementation run that ended the attempt |
| Review verdict `reject`, unless it is a false reject | review report | Implementer | the implementation run whose candidate was reviewed |
| Review verdict `accept_with_fixes` | review report | Implementer | the implementation run whose candidate was reviewed |
| Regression with escape `spec_ambiguous` | `regression_from` classification | Not scored (`spec`) | — |
| Regression with escape `review_missed` | `regression_from` classification | Reviewer | the review run that accepted the culprit's landed candidate |
| Regression with escape `no_test` | `regression_from` classification | Implementer | the culprit's final implementation run; scored as escaped regressions (§5.2) unless a pre-landing review already charged the same defect |
| Regression with escape `test_not_selected`, `platform_only`, `nondeterministic` or `unclassified` | `regression_from` classification | Not scored | — |
| Regression with nature `merge_reintroduced` or `contract_drift`, regardless of escape | `regression_from` classification | Not scored | — |
| Finding closed by an authorized decision (`Disposed`) | review report | Reviewer | the review run that raised it |
| False reject (§5.3), counted instead of the implementer's reject | typed review settlements in task history (settlement comments for older records), candidate commits | Reviewer | the review run that rejected |
| Reviewer fix that failed owner revalidation | gate escalation | Reviewer | the review run that made the fix |
| Finding filed as a task by a review job and REJECTED by finding verification | `finding_verified` history | Reviewer | the review job run that filed it |
| Review verdict `incomplete` | review report | Reviewer | the review run; Not scored (`infrastructure`) when run failure classification names the block that followed as infrastructure |
| Landed file outside every pilot selector that a base-conflict block or a refused lock request of the task named | codebase facts | Pilot | the pilot run behind the newest pilot receipt |
| Rework with cause `infrastructure`, `other` or no recorded cause | history | Not scored | — |

A rework's **cause** is the cause of the status change that ended the attempt (an operator's requeue is passed over for the change before it). A run failure is cause `crew` only while nothing judged it otherwise: when final recovery recorded a fault for the run that change names, the fault decides (`implementer` → `crew`, `specification` → `spec`, `infrastructure` → `infrastructure`; `review`, `orbit`, `external` and `unknown` → `other`), and a final-recovery escalation with no recorded fault is `other`, because an escalation hands the task to a person rather than judging the work. So an infrastructure interruption, a recovery refusal and a requeue of the unchanged candidate are never implementer rework, and in a mixed history each restart keeps the cause of its own run [ORB-23642]. Before its retirement, the crew-memory evidence builder mapped these same charges to `crew_rework`; the current implementer scorecard still uses these rules to attribute crew-caused rework [ORB-33030].

A regression's **escape** decides its owner, because the escape records which safeguard failed. Its **nature** takes precedence: `merge_reintroduced` and `contract_drift` go to Not scored regardless of escape. Every other nature follows the escape's owner. Ownership does not by itself make a problem a scored term; `no_test` regressions are scored for Implementers as escaped regressions (§5.2) [ORB-21789]. Two consequences follow:

- Spec regressions use escape `spec_ambiguous` only, and are Not scored. An incomplete delivery whose escape is not `spec_ambiguous` follows whichever owner its escape names.
- An implementer is not charged for a defect review should have seen (`review_missed`). The reviewer is.

### 3.2 Which run

A problem counts against the run responsible for it, not the task's latest crew, so a task that moved between crews charges each crew only for its own attempt.

- **Implementation run**: the activity job run that produced the candidate. A problem recorded on a task is charged to the implementation run whose span (the run's start to the next status change, as `run_spans` computes it today) contains the problem's timestamp. If none does, it goes to the most recent run before it.
- **Final implementation run**: the run whose candidate landed. Landed credit and `no_test` regressions go to it.
- **Review run**: the review gate's settlement for the attempt, read from its typed `review_settled` history event (the settlement comment for records written before that event). Its reviewer names that review's crew, provider and model — one settlement identity, not the row's aggregated contributing crews. The row's recorded effort comes from the matching review invocation (§2's main-invocation rule), never from the comment; a review with no matching invocation takes the effort of its run's matching launch record under §2's launch-record fallback, and stays effort unknown only when no launch record matches either. A re-review round settles through the same gate with the same comment lead, so a settlement matches the gate's own step or any `re_review*` step, narrowed to the invocations that ended after the previous settlement and by its own settlement time. The gate runs inside the implementation pipeline, so the charge names the implementation run whose span contains the settlement. A replayed settlement for the same attempt counts once.
- **Pilot run**: `pilot_run_id` on the newest task-pilot receipt. Older receipts without that field are matched as §5.4 describes (`codebase/pilot/`).

### 3.3 The attribution strip

`GET /api/agents/attribution` counts the window's problems by owner: `implementers`, `reviewers`, `pilots` and `not_scored`, with `not_scored` broken down by reason. Each problem contributes once to an owner total and, for a role owner, once to that role's charged rows (model, recorded effort, contributing crews, problems), including roles not yet computed. These are ownership counts, not score contributions: rankings use only their role's scored terms, weights and denominators, so a `no_test` escape that §5.2 counts once as a pre-landing review's verdict still adds one to the Implementers strip. The strip explains that ownership counts include unscored context and rankings use only each role's scored terms [ORB-19644].

The Not scored bucket covers problems without a role owner; it is not a total of every unscored stat. An Implementers-owned `no_test` escape is scored for Implementers as escaped regressions (§5.2) — weight −0.5 at severity weight against the same-tier, expected-size reference, counted once when a pre-landing review already charged the defect — not a Not scored reason (unless attribution is unavailable or the attempt is `no-diff-expected`, as below). Ownership counts and score contributions stay distinct: the strip still counts the escape once for Implementers even when §5.2 counts it once as that review's verdict instead.

The Not scored reasons are:
- `infrastructure`: infrastructure-caused rework or an infrastructure-caused incomplete review;
- `no_cause`: rework with cause `other` or no recorded cause;
- `test_not_selected`, `platform_only`, `nondeterministic` and `unclassified`: regressions with those escapes;
- `merge_reintroduced` and `contract_drift`: regressions with those natures, regardless of escape;
- `spec`: a problem the task's specification caused (the spec rows of §3.1): no role scores task authorship [ORB-23582];
- `no_run`: an implementer problem on a task with no implementation attempt;
- `no_diff_expected`: an implementer problem on an attempt admitted as `no-diff-expected` work, which is not implementation (§5.2);
- `no_implementer`: an implementer problem on an attempt whose run provably launched no implementer (§5.2);
- `no_review`: a reviewer problem with no settled review to charge, or a REJECTED finding whose filing review job is unknown.

A problem falls in the window of its owner's unit of work: the charged attempt's start for implementers, the settlement for reviewers (the filing attempt's start for a review job), and the problem's own time when Not scored. A regression against a task outside the 90-day scan is not counted.

## 4. The Shared Score

**Current.**

One module computes every role's score. A role supplies its unit of work, its terms and their weights, and optionally the expected counts for its task mix.

### 4.1 Rates and the raw score

Each term's count is converted to a rate per 100 units of the role's work (§5). A role may give a term its own denominator instead: the pilots' calibration term is rated per 100 placed tasks, and warning terms per 100 settled assessments (§5.4). Such a term also has its own minimum support; below it the term is **provisional**, rated and shown but left out of the raw score, so a handful of observations cannot swing a rank. The implementers' three review terms use reviewed deliveries (§5.2) and have the same provisional rule at `review_min_support` (30, matching the smoothing constant K): fewer reviewed deliveries leave them rated and shown but out of the raw score, and zero reviews is unmeasured and neutral. Every other term uses the role's units. For roles without expectations, the **raw score** is `Σ weight × rate` over the role's terms. Positive weights are credit; negative weights are problems. Weights live in one table per role, shown in the view and returned in the payload.

Implementers instead start at 100 and sum weighted actual-minus-expected rates for their tier mix (§5.2).

### 4.2 Smoothing toward the fleet average

The **fleet average** is the mean raw score over every judged row of the role in the window (§4.3), weighted by each row's units. A row's **score** is:

```
score = min(raw, (units × raw + K × fleet_average) ÷ (units + K)),   K = 30
```

Smoothing only lowers a score. A row above the fleet average is pulled down toward it, the more the less work backs it, so three lucky tasks cannot top a ranking: a 40-unit row keeps 57% of its lead over the average and a 450-unit row 94%. A row at or below the average keeps its raw score. Pulling it up would let a small row rise on the rest of the fleet's evidence; under two-sided smoothing, two rows with the same raw score below the average ranked the smaller one first. Now a row never outranks a larger one with the same raw score: the larger one is pulled down less, or both keep their raw score and the tie goes to the row with more units.

Shrinking toward the average can reverse the order of rows with different support: with a fleet average of 100, a 40-unit row with raw 106 scores about 103.43, below a 450-unit row with raw 105, which scores about 104.69. It does not remove a systematic raw advantage from what a row is credited for rather than how well its work turned out; §5.1 removes the orchestrators' complexity weighting for this reason.

### 4.3 Minimum support

Rows with fewer than 10 units (`min_support`, default 10, at least 1) are `below_support`. They are greyed, listed after every supported row, and have no rank. Their scores are still computed and shown.

A row with no supported outcome to score is `unjudged`: a reviewer row none of whose units has a verdict (§5.3), or a pilot row with zero assessed tasks and no term meeting its support (§5.4) [ORB-32022]. It has no rank and no score (`raw` and `score` are null), is greyed with an `unjudged` tag, is listed after every other row, and is left out of the fleet average. For pilots, settled warning assessments can exist even with no assessed tasks; their warning terms need 10 settled assessments (`warning_min_support`) and remain provisional below that threshold. With enough settled assessments, warning terms can score without assessed tasks, but the row remains below assessed-task `min_support` and unranked. Pilot calibration separately needs `min_support` placed tasks.

### 4.3a Score interval

Every ranked row carries `interval`: `p10` and `p90`, the 10th and 90th percentiles across 1,000 fixed-seed bootstrap draws, so the same facts always give the same interval. Each draw resamples the row's own units with replacement (the same unit-level resampling the model rank uses within tiers, [model ranking design §4.4](../model-ranking/2_design.md), without the ranking's tier strata). A unit with no tallied term count contributes zero, so the draws use the row's full `units`.

For implementers, each draw also resamples the other rows in the window as whole peer rows (with replacement, never single peer tasks) and recomputes the escaped-regression peer rates (§5.2) — including the 30-peer borrowing floor across bucket, tier and all-tiers pools — for the drawn units' `(tier, size)` buckets. Resampling whole peer rows captures uncertainty both when peer buckets are thin and when most peer escapes come from one or a few peer rows. For a row with no escaped regressions, that resample adds width only when the peer rows' escape rates differ: with one peer row, or peer rows that all carry the same rates, every draw has the same peer rates, and the escape term moves only with the row's own units. Every other fleet reference stays fixed in each draw: the non-escape tier expectations (§5.2), each term's own denominator threshold (§4.1), the smoothing constant `K`, and the fleet average (§4.2).

Reviewer and pilot rows have no peer expectation, so their draws vary only their own units (and settled-only warning tasks for pilots). A pilot row's warning terms are rated per settled assessment (§4.1), and warnings settle independently of the assessed cohort: an older assessment, a rejected, archived or unlanded task, or a task whose latest assessment belongs to another model or effort can settle in the window without being one of the row's assessed units. Those tasks are resampled as a second stratum beside the assessed units: each draw redraws the assessed units (`units` of them, as above) and then redraws the settled-only tasks (as many as the row has), each carrying its own warning counts and settled-assessment exposure. The settled tasks that are also assessed units stay in the first stratum with their exposure, so one task is never counted twice. The second stratum only adds warning counts and denominators; it never changes `units`, the point score or the minimum-support rule. Scores, ranks, expected counts, smoothing and minimum support are unchanged by the interval.

For implementers, the interval therefore covers sampling variation in the row's own units together with peer-row uncertainty in the escaped-regression peer rates (§5.2). It still does not cover uncertainty in the other tier expectations, the fleet diff-size medians that assign tasks to buckets, or the fleet average; for reviewers and pilots, it covers only how the row's own units (and settled-only warning tasks) could have fallen. Two rows, or one row in two windows, can still have intervals that differ on those fixed references.

`interval` is null on a row with no rank: below support, unjudged, or a row with no units. A tier view's row (the dashboard's tier ranking) carries no interval, because the all-tier interval describes the all-tier score.

### 4.4 Windows and late evidence

A role's **unit** decides window membership (§5). Problems count whenever they are recorded, so a regression filed after the window still counts against the work in it. For reviewers this is the expected case: a `review_missed` regression is usually filed days later. Only PR review-gate settlements within the inclusive 14-day **miss lookback** are **provisional**, measured from scan time rather than the review window's end. The cutoff is scan time minus 14 days and it is inclusive: a gate review exactly 14 days before scan time is provisional, and one older is not. Sweep review-job units are never provisional and cannot be charged `review_missed`. This marker does not limit attribution: a later-filed regression still counts whenever it is recorded against a gate review, including after that review leaves the lookback. The payload reports each row's provisional count and the window's total (`provisional` beside `rows`), and the view shows the banner from §1. Other roles report `provisional` as null.

### 4.5 Cost is shown, never scored

Dollar cost, tokens and wall time are never terms. Every role shows them under **Shown, not scored**. Implementers previously plotted score against cost in a role panel; that panel was removed as a product decision [ORB-17736], so cost now appears only under **Shown, not scored**. See [Cost is shown, never scored](./4_decisions.md#cost-is-shown-never-scored). An unavailable implementer cost still reports its counted-attempt coverage there (§5.2), so a null is never read as zero spend or as mostly priced work.

Today's per-8-active-hours rate toggle is dropped.

### 4.5a Proposed delivery-quality profile (not a score term)

The [decision-assistance grader proposal](../_archived/decision-assistance/specs/delivery-quality.md)
would have added an independently calibrated advisory profile of delivered code [ORB-20000]:
scope fit, robustness, structure, standards, verification and maintainability.
It never had a grader consumer or dashboard surface, and its shadow runtime was
removed with decision assistance in [ORB-22808]. This document's current terms,
rates, weights, attribution and crew-selection inputs never depended on it.

Keep grade evidence/version, coverage, uncertainty and actual contribution
attribution separate from observed outcomes. A high grade cannot offset a
regression or override a review. Any future crew comparison must account for
task mix, ungraded work and judge reliability; any ranked/composite or routing
use requires its own evaluated proposal and explicit adoption decision.

### 4.6 Severity

Review findings and `regression_from` links share one severity scale with constant weights: critical 8, high 4, medium 2, low 1, nit 0.25 ([ORB-19304]). A held finding adds its weight to **Findings that held**; a missed regression adds its severity weight to the reviewer term. Escaped regressions enter the implementer score at their severity weight (§5.2). Every other problem counts 1. The rubric with examples is in the orbit skill's task-fields reference.

A regression link records `severity_source`: `filer`, `verified`, `operator`, `backfill` or `default`. A new classified link must carry a severity. Finding verification ran as a different crew from the filer until [ORB-22844] removed it. When it confirmed a review-filed finding, its rating replaced the filer's on that finding's links as `verified`, and an `operator` rating stands. So a reviewer cannot earn more by inflating its own findings. Without verification the filer's value scores, and a link stored before severity existed counts as `medium` (`default`). Review gate findings are not verified and count at the reviewer's own severity; a value off the scale counts 1. A review-job finding that lands without a verification verdict (§5.3) counts at the highest severity rated on its own `regression_from` links, the only typed record of its severity at filing, and as `low` when it has none.

## 5. Roles

### 5.1 Orchestrators (removed)

**Current.**

The orchestrators role ranked task authorship by the tasks' `orchestrator` attribution: one point per landed task, less spec defects and spec-caused rework per 100 owned tasks. It was removed on 2026-11-09 because it proved of little use [ORB-23582], together with its CLI, MCP and HTTP surfaces (§6, §7). The problems it scored are now Not scored with reason `spec` (§3.3), and the one-per-task charge it added for a confirmed task-pilot scope hold is no longer produced. Tasks still record `orchestrator` and `orchestrator_model`.

### 5.2 Implementers

**Current.**

Unit: **implemented tasks**, meaning tasks with at least one implementation run by the row's model at the row's recorded effort that started in the window. Tasks tagged `no-diff-expected` are not implementer work and are left out entirely [ORB-18078]: no units, credit, charges or fleet expectation, in the headline rows and the by-type cells alike. The tag is judged per attempt, as of the attempt's start, replayed from the task's `tags_changed` history, so a tag added after work began does not exempt that attempt and removing it does not retroactively count one. The tag alone decides: an untagged task that ends with no diff (a verified no-diff or already-landed handoff) still counts with its normal credits and charges. Implementer problems on an excluded attempt are Not scored with reason `no_diff_expected`, so the attribution strip and the ranking still agree. Tag edits made before writes recorded `tags_changed` entries cannot be reconstructed independently; for an attempt before the first recorded change, replay uses that change's `previous` tags. Current tags apply only when no `tags_changed` entry is recorded. A configured by-type entry that matches only on `no-diff-expected` keeps its cells, all empty. The Pilots role's own `no-diff-expected` exclusion (§5.4) is unchanged, and both roles read the one `is_no_diff_expected` predicate.

An attempt that launched no implementer is not an implementer unit [ORB-24150]: no units, cost, charges or ranking presence, in the headline rows, the by-type cells, the ledger and the ranking's execution census alike. A run that only resumed a candidate, ran `final_recovery` and handed off a failure is the typical case. The absence must be provable from the run's own records on the scanning machine, so an attempt is dropped only when all of these hold: a local implementation run matched it; that run's audit trail holds both its `run.started` and `run.finished` events (retention prunes the oldest events first, so the trail is complete, and the run can launch nothing more); no `activity.started` in that trail names an implementing activity (`implement_one` / `agent_implement`), with every activity event read; and no invocation or launch record of the run is an implementing one, and none of its invocations lacks an activity. An attempt another machine ran (a pull this store holds no run for), or whose run has no audit trail, a truncated one or no `run.finished`, stays a unit, with whatever effort its records give. The landed attempt is never dropped, so landed credit stays where landing put it. Its implementer problems are Not scored with reason `no_implementer`. A count window (`last500`) still counts delivery attempts, dropped ones included, and a task's total implementation cost on the Pilots role still prices every attempt's run: both measure work done on the task, not implementer units.

**Execution split** [ORB-20391]. Tasks are also worked in interactive sessions (a desktop or terminal agent that moves the task and sets its `crew`) with no implementing job run, so no token, cost or run-time telemetry. Each scanned task's execution is derived from its attempts, never set by an agent: an attempt is a job's when a local implementation run matches it (§3.2) or a claim's `pulled_by` opened it (even without a recorded run id). The task is `managed` when its final attempt (the landed one, else the latest) is a job's, or when history records no attempt but an implementation run names it; `interactive` when it reached `review` or `done` otherwise; and `unclassified` when neither holds (not implemented yet, or interactive work not yet in review). Every implementer count (rows, detail, by-type cells, per-task export and size curves) reads the tasks the selection's `execution` scope admits: `managed` by default, `all` (managed and interactive) or `interactive` alone as a separate series. Unclassified tasks are in no scope. Cost, cost coverage and median run time count managed tasks whatever the scope, so an interactive task never reads as a missing run. The implementers header carries `execution_split`, one entry per row with a counted attempt in the window whatever the scope: `managed_tasks`, `interactive_tasks`, `unclassified_tasks`, and the interactive tasks' `interactive_landed` and `interactive_regressed` (named by any `regression_from` link). The other roles ignore the scope: they score review, authorship and assessment, not how a task was executed. The crew-performance snapshot read scope `all` until its removal in [ORB-22804] ([crew-performance scope](../_archived/crew-performance/1_scope.md#evidence-snapshot)).

| Term | Weight | Definition |
|---|---|---|
| Landed | +1 | Landed tasks whose final implementation run is the row's, one point each at every complexity. |
| First-pass accepts | +1 | Reviewed tasks whose first review verdict on the row's candidate was `accept`. |
| Review rejects | −1 | `reject` verdicts on the row's candidates. |
| Reviewer repairs | −0.5 | `accept_with_fixes` verdicts on the row's candidates. |
| Crew-caused rework | −1 | Repeat runs, `[BLOCKED]` or unmerged PRs, and operator requeues with cause `crew`, charged to the run that ended the attempt. Review verdicts are not counted again here. |
| Escaped regressions | −0.5 | `regression_from` links with escape `no_test` against the row's landed tasks (§3.1), mostly delivery-review findings, each at its severity weight (§4.6), so a `medium` one costs as much as a review reject. Expected counts are size-adjusted (below). A link whose defect site a pre-landing review already charged is not counted again [ORB-21789]. |

Every scored term uses a fleet expectation for the row's **same task mix** [ORB-17779]. First-pass accepts, review rejects and reviewer repairs use only **reviewed deliveries** for both the row and fleet populations. Escaped regressions refine their implemented-task reference to the same tier and expected change size (below):

```
term_units = reviewed tasks for the three review terms, implemented tasks otherwise
expected(row, term) = Σ tier [row_term_units(tier) × fleet_count(term, tier) / fleet_term_units(tier)]
contribution(row, term) = weight(term) × (actual(row, term) − expected(row, term)) × 100 / row_term_units
raw = 100 + Σ term contribution(row, term)
```

Positive credit above expectation raises the score; problems above expectation
lower it. A crew matching every reference rate has raw 100 whatever its tier
mix, including when tiers have different landing or first-pass acceptance
rates. The fleet includes the row itself and below-support and `model unknown`
rows. Its unit is a **row-task observation**: a task implemented by two model-and-effort
rows contributes once to each row and once to each corresponding fleet
observation. For review terms, only observations with a settled first review
enter the denominator or expectation; unreviewed work supplies neither credit
nor penalty. Zero reviewed deliveries gives a zero expected count and neutral
contribution, with a null rate rather than a measured zero.

**Review terms need minimum support [ORB-23838].** The three review terms are rated per 100 reviewed deliveries, so a few reviews could outweigh hundreds of tasks and decide the top of the board (a row with 31 reviewed of 394 tasks scored 144.3 on +42.7 review points; another scored −16.5 from 2 reviewed deliveries). A row with fewer than `review_min_support` reviewed deliveries (default 30, one named value that matches K) lists `first_pass_accepts`, `review_rejects` and `reviewer_repairs` in `provisional_terms`: counts, rates, expectations and `term_units` are still returned and shown, and each contributes 0 to the raw score. At or above the threshold nothing changes. Zero reviewed deliveries stays unmeasured, not provisional. The fleet expectation's population is unchanged: a provisional row's reviews still count in the fleet's rates. By-type and tier cells apply the same rule to their own reviewed count. The implementers header and the by-type payload return `review_min_support`, and the dashboard's "How the score works" states it. Repeated rejects
can exceed one per reviewed task. Other terms include unreviewed and unlanded
implemented tasks, not just tasks with the outcome.

**Sparse tiers [ORB-23071]:** below 30 fleet row-task observations, a tier retains its own observations and borrows evidence from the nearest supported assessed tier in
`low < medium < hard < xhard` order. Equal distances prefer the lower tier;
size does not choose the reference. If no assessed tier is supported, or the
sparse tier is unassessed, use the supported tiers together, weighted by their
term denominators. If no tier is supported, use a borrowing-weighted fleet
pool. A supported unassessed tier can participate in the supported pool but
has no position in the assessed order.

Borrowing is a **conservative exchange**, computed separately for each term's
population. Let `n_t` be that tier's denominator, `r_t` its observed count
per unit and `K = 30`. A sparse tier offers exchange mass
`b_t = n_t × K / (n_t + K)`. Against a supported reference tier `u`, its
unscaled exchange mass is `a_tu = b_t`; against a supported pool, distribute
`b_t` over its members in proportion to their denominators. With no supported
tiers, each unordered pair exchanges `a_tu = b_t × b_u / Σ b` instead. Zero
denominators contribute no exchange mass. If a selected reference has no
reviewed observations, review terms retain the sparse tier's observed rate.

Let `e_t = Σ_u a_tu`. Scale all exchanges for a term by
`q = min(1, min_t(b_t / e_t))`, ignoring zero `e_t`. Every tier, including
a supported reference, exchanges at most its own borrowing budget and retains
at least `n_t / (n_t + K)` of its own rate. Starting from observed counts,
each pair adds
`q × a_tu × (r_u − r_t)` to tier `t`'s expected count and subtracts the same
amount from tier `u`. Thus every expected rate is a convex combination of
observed rates, and expected fleet counts are conserved, up to floating-point
roundoff. With one supported reference and no exposure cap, the sparse tier's
rate is exactly `(count_t + K × r_u) / (n_t + K)`. Reference tiers receive the
balancing adjustment. When all tiers are supported there are no exchanges and
all existing rates and scores are unchanged. The escaped-regression term
continues to use its separate size-adjusted, leave-one-row-out expectation.

Each row's JSON `stats` includes `tier_adjustments`, an array for the sparse
tiers present on that row (empty when none). Every entry reports `tier`,
`adjusted: true`, `method: conservative_shrinkage`, `fleet_units`, `reference`
(a tier, `supported_pool` or `fleet_pool`), `reference_tiers`, and `terms`.
Each term reports its `units`, retained `own_weight` after exchange scaling,
and `expected_rate` before display rounding; these exclude escaped regressions.
This makes both the fallback and how much own evidence remains inspectable.

The 30-observation threshold counts all implemented tasks; review exchanges
and rates use only reviewed observations. Even a supported tier can have few
reviews; this adds no separate review-support threshold. Exact per-tier mix
invariance is approximate while borrowing is active. With different review
coverage, the implemented-task-weighted raw average need not be 100;
shrinkage still uses that actual fleet average. An empty fleet has no rows or
fleet average.

This replaces complexity-weighted landed credit and unadjusted problem rates.
Complexity pools choose a crew's tier mix, so the old ranking largely measured
pool membership; rejects and repairs also grow with difficulty. After a month
of data, the tier comparison previously shown only as context now supplies the
scored expectation for **every** term. This extends the unit-landed principle
introduced for the former orchestrators role by [ORB-17118] without changing other roles.
See [the decision](./4_decisions.md#compare-implementers-with-the-fleet-on-their-task-mix).

The public runtime scorecard and detail APIs return `status: ok`. Tasks count
once per model-and-effort row, even if that row ran them more than once in the
window. First-pass credit uses the first settled review of that row's
candidates; a later accept does not erase an earlier reject. Review verdicts
enter their own terms once and are not added to crew rework. The shared
attribution assigns `review_missed` to reviewers and `no_test` to the final
implementer. Shrinkage remains `min(raw, …)` with K = 30; minimum support and
model attribution are unchanged.

The historical payload keys `weighted_landed` and `cost_per_weighted_landed`
remain for compatibility; both now use **unit landings**, with labels **Landed**
and **Cost per landed task (USD)**. Each implementer row adds `reviewed_units`, the count of its tasks with a settled first review (§1.1), `term_units` naming
that denominator for each review term, `expected`, a map
of term keys to expected counts on the same term population, and `score_base: 100`.
`expected` and `per_100` stay rounded to two decimals. The same row adds
`contributions`, a map of term keys to the full-precision signed excesses the
raw score sums, unsnapped. The radar and Score Breakdown read that map on
expectation-adjusted axes, so a term whose displayed expected count rounds to
zero still plots and reads on the side the score used. Reviewers and Pilots
have no `expected` and omit `contributions`: their Score Breakdown shows
`weight × per_100` for each scored term (the §4.1 raw-score term at display
precision, with no median subtracted), and their radar disclosure shows the gap
to the fleet median (§1.1). The term metadata names
`unit: "reviewed deliveries"` for the three review terms; `per_100` is per 100
of that unit and `expected × 100 / term_units` is its expected rate. With zero
reviewed deliveries, those rates are null and each contribution is zero.
Actual `counts` remain counts. Detail term `contribution` stays the two-decimal
display of that excess. Adding `score_base` to the serialized `contributions`
reconstructs the unrounded raw score up to floating-point addition. The `raw`
field is itself rounded to two decimal places, so comparing a reconstruction
with that field also includes up to 0.005 points of display rounding. Other roles have
neither `expected` nor `score_base` and retain their formulas.
The former `tier_comparison` stat is removed: scored expectations supersede it.

**Escaped regressions are scored against a size-adjusted expectation [ORB-21789].**
[ORB-19629] left them unscored until roughly 100 linked regressions with sites
and another backtest. The 2026-11-03 rerun had 662 links with sites and found
that change size predicts regressions (cross-validated AUC 0.77) while crew adds
nothing beyond size and tier ([decision](./4_decisions.md#score-escaped-regressions-against-expected-change-size)).
Delivery review covers every landed task, so the term is the only review
evidence for crews whose work no pre-landing review sees. Routing larger work to
a crew must not penalize its score, and dividing regressions by the crew's own
diff size would reward bloat, so the expectation uses expected size, never
actual size:

- The term's **actual** is the severity-weighted count of `no_test` regressions
  against the row's final implementation runs (§4.6), including a measured zero.
- Its **expected** count is size-adjusted, unlike the other terms' tier pools.
  Expected size is the fleet median lines changed among unique landed tasks in
  the window with the same `(tier, type)`; type is classified by the configured
  by-type rules and admitted tags below. Fleet medians include all rows,
  including the row being compared. Tasks enter buckets by that **cell
  median**, never by their own lines changed: `[0, 2)`, `[2, 4)`, `[4, 8)`, and
  so on. For each row and bucket, the peers are the other rows'
  row-task observations in that bucket; the expected count sums the bucket's
  rate (below) over the row's tasks. Missing medians use an unknown-size bucket.
  Leave-one-out expectations need not conserve fleet totals. By-type cells
  (§5.2 below) use their `(tier, type)` cell rates for this term like every
  other.
- **Peer-support floor [ORB-40492].** A bucket with at least 30 peer
  observations (the K of §4.2 and the sparse tiers) uses its peers' rate alone.
  A thinner bucket fills the shortfall from a broader pool, so one or two peer
  tasks cannot set the expectation. With `n` peers carrying `c`
  severity-weighted escapes, its rate is `(c + (30 − n) × r) / 30`, where `r`
  is the rate of the broader pool: the other rows' work in the same tier, all
  sizes. A tier with fewer than 30 peers is filled the same way from the other
  rows' work in all tiers, which is used as it stands. A broader pool holding
  no more observations than the narrower one is the same evidence and is
  skipped. The rate is continuous at 30 and equals `r` with no bucket peers.
  With no peers anywhere it is zero (an explicit conservative prior, not an
  observed rate). Every pool leaves the whole row out.
- The reference stays inside the window, so a tier whose peers differ between
  two windows still moves the expectation, less the more of it is borrowed from
  wider work. A tier borrowing from all tiers is pulled toward a mix that may
  be easier or harder than its own work.
- Each row carries `escaped_regressions_support`: `peer_tasks` (peer
  observations in the row's buckets, each bucket once; borrowed evidence is not
  counted), `min_peer_tasks` (30), `thin_tasks` (the row's tasks in a bucket
  below it) and `adjusted` (whether any such rate borrowed from a broader
  pool). `escaped_regressions_fallback` remains true when any task's bucket had
  no peers. The dashboard marks a row with `thin_tasks` above zero as
  `thin peer support`, in the ranking and its detail. A tier view's ranking
  score comes from the by-type cells and is not marked.
- **Counted once across review layers.** A pre-landing review gate and delivery
  review can both see a task. A `no_test` link whose `sites` name a path that a
  finding of a `reject` (not a false reject) or `accept_with_fixes` on the row's
  candidate cited or changed is the defect that verdict already charged, so it
  adds nothing to escaped regressions. Precise sites require evidence of
  overlap: symbol identities must match, and recorded line ranges must
  intersect (endpoints included). File equality alone cannot match different
  symbols or disjoint ranges. A symbol and a line citation are incomparable
  without a source mapping in the stored facts, so that link still counts;
  a precise site also still counts when the review cites only the file.
  Coarse `file:` sites retain file-level matching, and a `dir:` site covers
  the paths under it on directory boundaries. A link without sites always
  counts. The charge stays in the attribution strip's Implementers ownership
  count.

The former `escaped_regressions` and `regression_residual` stats are removed:
the term's count, expected count and contribution carry them. Each row's
`stats` includes:

- `diff_economy`: the median, over the row's landed tasks with measured diffs
  and a positive fleet cell median, of `lines_changed / fleet_cell_median`.
  Above 1 means larger diffs for comparable work; twice each median gives 2.
  Missing size data and zero reference medians are excluded, and no usable
  ratios returns null (unavailable), never zero. A measured zero diff against a
  positive reference contributes a real zero. Both measures reuse the experiment
  `lines_changed` aggregate: added plus deleted code, test and other lines,
  summed over landed deliveries per task within the scan horizon. No new store
  format or backfill is introduced.

Other unscored context: cost per landed task, cost coverage, median completed
run duration, and tasks by tier. Cost sums recorded implementation invocations (`implement_one` and `agent_implement`)
for the row's delivery runs, excluding review and recovery activities, whatever
model name those invocations report (a provider may report a dated or aliased
name for the crew's model),
counting each distinct run once, using provider-reported cost when present and
derived pricing otherwise, from the same telemetry as `/cost`. When measured
attempts reach at least 80% of counted attempts — the Agents Rank
`min_cost_coverage` threshold — it divides the covered cohort's spend by its
covered landed tasks: a task is covered when it has at least one counted
attempt in the row and every such attempt has a priced run, and the covered
spend is each distinct priced run of the covered tasks (landed or not, so
this row's rework still counts) counted once. Dividing by covered landed
tasks, never by all landed tasks, keeps unmeasured landed tasks out of the
denominator so their missing spend cannot understate the average. Below 80%
measured coverage, with no covered landed task, or with no landed credit,
the cost returns null, never zero — a valid zero covered spend returns zero.
These are recorded costs as of the scan, not a final bill. Pulled work
without local implementation telemetry remains missing.

Cost coverage makes that null readable. Every row also carries, beside the
cost stat, `cost_coverage` (a summary string) and the counted-attempt counts
`cost_coverage_attempts` (the named denominator), `cost_measured_attempts`,
`cost_unpriced_attempts` and `cost_missing_run_attempts`. The population is
every counted attempt behind the cost calculation — an attempt started in
the window, not admitted as `no-diff-expected`, whose model and recorded effort match
the row — counted per attempt, not per distinct run: a run shared by two
attempts covers both, and the counts sum to the denominator. An attempt is
measured when its run has a priced cost (zero included), unpriced when its implementation telemetry is present but lacks a price, and missing-run when it has no run or no matching local implementation telemetry.
Coverage is display-only: it enters no tally, denominator or score, so
scores and ranks are unchanged by it or by pricing. The detail column shows
the coverage stats under **Shown, not scored** and, while the cost is null,
explains why — how many counted attempts have no run or local implementation telemetry, or have no priced cost,
measured of the denominator — instead of leaving an unexplained dash.
Coverage at or above the 80% threshold still shows the cost per landed task
over its covered cohort, with the coverage counts beside it.

Implementers' role panel is **Regression rate by change size**, display only and
served by the size-curves route (§6); its **Complexity** filter is separate from
**Rank within**. The score-against-cost plot and per-tier review table remain
removed. **Rank within** offers All tiers, low, medium, hard and xhard.
All tiers preserves the existing tier-mix score.
A tier ranks each model-and-effort row by the matrix's `crew_mean`, sums its cell `n` for
support, hides rows with no work there and leaves below-support rows unranked.
Ties use support, crew and model. This tier tie order differs from the general scorecard ordering, which uses support, model, effort and crew; the dashboard tier view follows the tier order, with no effort comparison. The detail explicitly labels the profile,
breakdown and unscored context **All tiers**, and shows the selected tier's score
and support separately. The existing **Score breakdown** shows the 100-point fleet reference
and each term's actual and expected counts beside its contribution. It adds no
new section or per-tier table.

**By-type matrix [ORB-17814].** `orbit agent scorecard --role implementers --by-type`
(and its `--json`) splits the same evidence into one cell per `(model, recorded effort,
tier, type)`, where the type comes from the ordered
`workflow.task_types` list (named `workflow.crew_performance_types` before [ORB-22804]): a task takes the first type whose
`tags` it carries or whose `paths` globs match its `context_files`, else
`other`. Each cell's raw score uses the formula above with the fleet
expectation taken from the same `(tier, type)` fleet cell; a `(tier, type)`
fleet cell under 30 observations falls back to the tier's rates. Review terms
use reviewed deliveries in both the cell and its reference, with neutral
contributions for cells without reviews and for cells with fewer than
`review_min_support` reviewed deliveries, just like headline scores. Cells are
small, so the matrix applies a two-sided, two-level shrinkage with K = 30:
`crew_mean = (n_tier × raw_tier + 30 × 100) / (n_tier + 30)`, then
`score = (n_cell × raw_cell + 30 × crew_mean) / (n_cell + 30)`. Each cell carries the row's `crews`, `model`, `reasoning_effort`, `effort_label` and `label`. A cell with
no evidence scores its row-tier mean (`crew_mean`), and a row with no tier evidence has
mean 100. The matrix is separate from the ranking: the ranking keeps its
one-sided `min(raw, …)` smoothing and is unchanged by `--by-type`, and the
dashboard reads `GET /api/agents/implementers/by-type` from the same cached scan
for its tier selector; it does not render a by-type table. Invalid windows
return 400 as on the other scorecard routes.

### 5.3 Reviewers

**Current.**

Unit: **settled reviews**, meaning review gate attempts by the row's model at the row's recorded effort whose verdict settled in the window. Review jobs that file findings as tasks count too: each attempt of a review job task that filed at least one finding (a bug tagged `code-review`, `delivery-code-review`, `qa-full-sweep`, `qa-sweep` or `security-review`, linked `spawned_from` the job) is one unit, in the window of the attempt's start, under the attempt's model and recorded effort [ORB-32058].

| Term | Weight | Definition |
|---|---|---|
| Findings that held | +1 | Findings repaired by the reviewer and validated, open findings on a `reject` that the next implementation run changed a cited path to address, and review-job findings finding verification CONFIRMED or, with no verdict, whose task landed [ORB-19633]; each weighted by severity (§4.6): critical 8, high 4, medium 2, low 1, nit 0.25. A CONFIRMED finding counts at the verifier's severity, an unverified landed one at the highest severity rated on its own `regression_from` links (else `low`), a review gate finding at the reviewer's own. |
| Fixes that held | +1 | `accept_with_fixes` verdicts whose fixes passed owner revalidation and whose task has no regression with escape `review_missed`. |
| Rejected findings | −1 | Findings closed by an authorized decision (`Disposed`), and findings a review job filed as tasks that finding verification REJECTED. A filed finding dropped without a verdict costs nothing (see below). |
| False rejects | −2 | `reject` verdicts where the next implementation run changed none of the rejected findings' cited paths and the next review accepted. |
| Failed fixes | −1 | Reviewer fixes that failed owner revalidation and were escalated. |
| Missed regressions | −2 | Regressions with escape `review_missed` against tasks the row's review accepted, whenever filed, each counted at its severity weight (§4.6), so one costs −16 (critical) to −0.5 (nit). |
| Incomplete reviews | −0.5 | `incomplete` verdicts not caused by infrastructure. |

An accept rate never enters the score. A reviewer earns only for verdicts that turned out right. See [Score accuracy, never the volume of objections](./4_decisions.md#score-accuracy-never-the-volume-of-objections). The reject rate, the number of findings and cost are not terms either.

How a review job's filed findings are judged:

- A recorded finding verification verdict wins: CONFIRMED holds, REJECTED counts as a rejected finding, whatever became of the task. Since the verification job was removed [ORB-22844], new verdicts are REJECTED ones from the task pilot's `finding_invalid` or an implementer's `finding-invalid.json`; CONFIRMED verdicts come only from history.
- Without a verdict, the finding's task outcome judges it. This is the common case. A task that landed (done, or archived after done) held. A task still open is not judged yet: it earns and costs nothing.
- A task rejected or archived without landing is judged but **neutral**. A drop should count against the reviewer only when the record shows the finding was wrong, not when it was a duplicate, won't-fix or superseded. Task history carries no typed drop reason: a rejection's note is free text and its `decision` field records no such reason. So every drop without a verdict is neutral, and only a REJECTED finding verdict, which carries a typed `rejection.reason`, costs the reviewer.
- A review job unit is judged when any of its findings has a verdict or a landed or dropped task. A row is **unjudged** (§4.3) when none of its units is judged: it has no review gate settlement, no charge, and no judged review job unit.

How a `reject` is judged:

- The typed settlement (`review_settled` history) lists each finding that stays open with the paths it cites, taken from the certificate's finding paths. For a record written before typed history, the settlement comment's `Cited:` line names those paths instead (`path` or `path:line`). The scan reads the rejected candidate (the settlement's final candidate, else its implementation commit) and the candidate the next settlement on the task reviewed.
- It compares each cited path's blob between those two commits in the workspace repository, without fetching. A path whose content differs, or that exists in only one of them, was changed.
- A cited finding whose path changed **held**. When no cited path changed and the next review passed (`accept` or `accept_with_fixes`), the reject is a **false reject**: it counts against the reviewer, and the implementer is not charged a review reject for it.
- A reject with no next settlement yet, no cited path, or a commit the repository cannot read is not judged. It earns nothing and costs the reviewer nothing; the implementer's review reject stands. Settlements written before the gate recorded `Cited:` lines are never judged.

Failed fixes and incomplete reviews:

- A reviewer fix failed when a review gate escalation with verdict `reject` follows the `accept_with_fixes` settlement. Its fixed findings then earn nothing.
- An `incomplete` verdict is the reviewer's unless run failure classification names the first block or status change after it as infrastructure. Then it is Not scored with reason `infrastructure`.

Shown, not scored (each row's `stats`):

- review gate settlements and review job runs that filed findings;
- accept rate, the share of gate settlements that passed (`accept` or `accept_with_fixes`); the accept rate on tiers any other reviewer also judged (`compared_accept_rate`); and the peers' accept rate on those same tiers. Tiers no peer reviewed are left out of both compared rates, so the compared rate can differ from the all-reviews accept rate. A row whose compared rate is 10 or more points above the peers' rate has `accepts_often` true and is tagged `accepts often`. The tag's tooltip quotes those two compared rates.
- the five verdict outcomes below;
- median review minutes, from the settlement's reviewer runtime;
- the row's provisional count (the row's `provisional` field).

Cost per review is not shown: no record ties a review gate attempt's cost to its settlement.

The role panel, **How verdicts turned out**, splits each reviewer's settled reviews into: accepted and held up, caught a real problem (a finding or fix that held, or a review-job finding CONFIRMED or, unverified, landed), false alarm (a false reject, or a review job none of whose findings held and at least one was REJECTED), missed a regression (a passed review a `review_missed` regression came back to), and unresolved (not judged yet, incomplete, fixes that failed, or a review job whose findings were dropped without a verdict). Unjudged rows are greyed there too. "How the score works" adds how filed findings are judged and what an unjudged row is.

### 5.4 Pilots

**Current.**

Unit: **assessed tasks**, meaning done tasks with a landed commit whose newest task-pilot receipt was written in the window. Bulk tasks (more than 12 landed files) and `no-diff-expected` tasks are left out. A row is the model and recorded effort of the pilot run the newest receipt names (`pilot_run_id`), with the contributing crews as detail; an older receipt without that field is matched to the one task-pilot run active when it was written, or among several, the one whose step outputs carry its operation id. The pilot crew comes from the run’s frozen `workflow.purpose_crews.task_pilot` draw, falling back to its `workflow.low_complexity_crews` draw for older runs. This is the same lookup readiness authentication failures and routine provider holds use. A missing draw or a receipt whose run is not found is ranked as `crew unknown`. The model comes from the invocation of the worker paired with the apply report carrying the receipt’s exact operation id. Task links distinguish fan-out invocations; a task-linked retry uses its latest recorded model, including an explicitly missing model. Without a matching report, only one recorded worker can identify the round; legacy invocations without task links must also be unique. Missing or ambiguous evidence is `model unknown`, never a different pilot or repair round. Neither field falls back to the run’s `resolved_crew` or `crew_model`, which describe the wrapper. Crew-draw and apply-report state is batch-read as a slim projection. One accounting-invocation read is grouped by run, preserving the per-run 1,000-record limit and model-selection semantics; failed or truncated evidence leaves the model unknown [ORB-24977]. The task detail’s **Handled by** pilot badges share this resolver, deriving historical identities on read while keeping the receipt’s original run and time. Linked task-detail receipts load only their named runs. No task history, settings or stored actor attribution is rewritten.

The pilot's selectors are the newest receipt's `context_files_after`; the filer's are the oldest receipt's `context_files_before`. Both are graded against the files the landed commit changed. Recall is landed files a selector covers ÷ landed files; precision is selectors that cover a landed file ÷ selectors; F1 is their harmonic mean. A `dir:` selector covers the files beneath it and a wildcard selector the files it matches. A mirrored or generated output counts as covered when a selector covers its source: `plugin/skills/**` through `crates/orbit-core/assets/skills/**`, the CLI help, output and MCP snapshot goldens through any CLI, MCP, tools or governance source, and `docs/INDEX.md` through any `docs/` file. These rules live in `crates/orbit-core/src/app/agent/role/pilot/`; Analytics › Codebase no longer grades pilots.

| Term | Weight | Definition |
|---|---|---|
| F1 lift | +1 | F1 points gained over the filer's own selectors from before any pilot ran, per task. A task's lift can be negative. |
| Tier calibration | +0.25 | Placed tasks whose assessed complexity matches their observed tier, beyond the number chance would match, per 100 placed tasks. Negative below chance; withheld when tier skill is not identifiable. |
| Costly misses | −1 | Landed files no pilot selector covered that a base-conflict block of the task, or a refused lock request of the task, named. |
| Confirmed warnings | +3 | Held assessments the records proved right (below), per 100 settled assessments. |
| Dismissed warnings | −1 | Held assessments overridden as harmless (below), per 100 settled assessments. |
| Missed scope blocks | −3 | Clean assessments whose task was promoted, then blocked on a decision block triage proposed, per 100 settled assessments. |

**Operational diagnostic.** The Pilots panel shows lock-wait hours on unused selectors under “Shown, not scored”. The API exposes `lock_wait_hours` in each row’s `stats`. Waits contribute to neither pilot problems nor the six score terms, ranking, fleet average or resampled intervals.

A denial starts a wait only while its task is in backlog. Retries on the same path share a wait until the first grant or backlog exit. A later return to backlog needs a fresh denial. Analytics › Codebase shows the episodes and their durations. For each assessed holder, the pilot diagnostic sums waits on paths reserved solely through selectors that covered no landed files. The assessment date selects the reporting window.

The **observed tier** ranks the window's assessed tasks that have an assessed tier (low, medium, hard or xhard), a priced total implementation cost (every attempt's run priced by its implementation invocations alone), a single recorded implementing model across all attempts (so cross-model retry spend and tasks with any attempt missing a model never enter or skew the landing model's distribution) [ORB-39132], and a model with at least two priced tasks and a positive median cost in the window by `cost ÷ model_median_cost`, cheapest relative ratio first, and cuts the ranking into tiers in the same proportions the pilots assigned. Normalizing each task against its own implementing model removes crew-routing price gaps between cheap and expensive models (low-assessed work routed to a cheap model and hard-assessed work routed to an expensive model no longer reproduce the pilot's own routing as 100% calibration) [ORB-39090]. Tied ratios that span a tier boundary are unplaced because cost cannot distinguish their tiers; ties wholly within a tier remain placed. Consequently, the placed matrix totals need not retain the original assessed proportions. Calibration measures whether a pilot orders work correctly within its model's difficulty distribution, not whether it guesses absolute cost (§11). Tasks without a tier, a priced implementation, a single recorded implementing model across all attempts (including mixed-model retries), or a model with at least two priced tasks and a positive median are not placed. Cost decides only the observed tier and is never a term.

**Agreement above chance** [ORB-40493]. Raw on-tier agreement is not credit: when the cost ranking is unrelated to the assessed tiers, a row still lands on tier as often as its tier counts make likely, and crediting that share paid every pilot for chance. Within each row the placed tasks are split by implementing model. For a model with `n` tasks, the chance-expected number on tier is `Σ_tier assessed_count × observed_count ÷ n`, the number that would match if assessed tiers were unrelated to observed tiers inside that model. The term counts `on tier − chance expected`, summed over the row's models, and is rated per 100 placed tasks, so it is the on-tier share minus the chance share in percentage points. It is signed, so a pilot guessing at random averages zero and one that orders work backwards loses score. Each task's part in the detail is its match (1 or 0), less the share of its model's tasks observed at its assessed tier, less the share assessed at its observed tier, plus the model's chance share; the parts sum to the row's count.

Comparing within the implementing model matters because a model's mix of tiers and the spread of its relative costs differ: a chance level taken from the row's totals would credit those differences. A model whose tasks all carry one assessed tier, or all one observed tier, or whose assessed and observed tiers share none, agrees exactly as often as chance, so it adds nothing to the count while its tasks stay in the denominator.

The term is **withheld** on a row where no implementing model carries two or more assessed tiers and two or more observed tiers, with one tier in both, among its placed tasks [ORB-40581]: a model whose tiers cannot pair differently agrees exactly as often as chance however its tasks pair, so tier skill cannot be told from chance there. The row's `tier_matrix.withheld` and `withheld_terms.tier_calibration` give the reason, `per_100` is null, and the term moves neither score nor rank.

The Pilots scorecard header carries `observed_tier`: `{basis: "cost_relative_to_model_median", min_model_tasks: 2, placed_tasks, unplaced_no_model_or_distribution, models_with_distribution, cost_ranking_model_explained}`. `unplaced_no_model_or_distribution` counts priced, assessed tasks without a single recorded implementing model (missing on any attempt or mixed across attempts) or without a qualifying model distribution. `cost_ranking_model_explained` is η² (between-model sum of squares ÷ total sum of squares, 0..=1, rounded to two decimal places) on the average 1-based ranks of raw implementation cost across implementing models, over the window's assessed tasks with a recorded tier, a priced implementation, and a single recorded implementing model. It is `null` when fewer than two such tasks are priced or all their costs tie. Placement additionally requires a model with at least two priced tasks and a positive median and leaves cut-spanning ratio ties unplaced, so the cohort also includes tasks placement leaves unplaced for those reasons. The value is the share of rank variance associated with the implementing model; using only model labels and cost ranks, it does not isolate any causal effect of complexity-based routing.

Tier calibration uses only **placed tasks** as its denominator and support (`term_units.tier_calibration`), leaving unplaced tasks out of both the credit and denominator. The tier matrix reports placement coverage as `placed` and `not_placed`. Below the query's `min_support` placed tasks, or when the term is withheld, calibration is provisional and contributes nothing to the score even if the row has enough assessed tasks to rank. Zero placements therefore mean unmeasured calibration: its displayed rate is 0 with support 0 and a provisional marker, never evidence of incorrect assessments. F1 lift and costly misses retain all assessed tasks as their denominator; warning terms retain settled assessments and their independent minimum of 10. The denominator change alone leaves calibration unchanged at full placement coverage with sufficient support, because no assessed task is left out of the placed denominator. The ranking basis is separate: ranking by `cost ÷ model_median_cost` instead of raw implementation cost can move a task to a different observed tier, so per-model normalization can change calibration and the score even when every task is placed and support is met [ORB-39090].

**Pilot warnings.** F1 lift, tier calibration and costly misses grade done tasks; the three warning terms grade every assessment, held or clean, by how it settled. They live in `crates/orbit-core/src/app/agent/role/pilot_warnings.rs`. An assessment is one task-pilot receipt: the receipt comment the apply step seals with the assessment artifact it persisted (legacy receipts contain the audit inline). It is **held** when that assessment has at least one finding that holds promotion (`blocked_by`, `adr_conflicts`, `contract_conflicts`, `utility_warnings`, `surface_warnings` or `validation_tool_warnings`), and **clean** otherwise. A finding marked `holds_promotion: false` is advisory and never counts. A `blocked_by`, `utility_warnings` or `surface_warnings` finding is judged against the task's current dependency edges, never against which prerequisites are done now: the done state at assessment time is not stored, and a prerequisite finishing later must not turn a past hold clean. The receipt says only whether the assessment held. How it settled comes from task history (edits and status transitions) and block-triage markers, never from agent output.

A **scope edit** is an `updated` history entry written by someone other than `task-pilot` or `system` whose note names `description` or `acceptance_criteria`. A **bare-note edit** is one whose note names no document. Every envelope-only write leaves that bare note: context files, dependencies and relations, but also tags, title, priority and crew. So history cannot tell a scope fix from bookkeeping there.

Only an assessment written while the task was `proposed` is graded. The **window** of an assessment runs until the next assessment of the same task or until the task leaves `proposed`, whichever comes first.

| Outcome | When |
|---|---|
| Confirmed | Within the window, a scope edit, or the task is rejected or archived. Or the task is approved with no scope edit and no bare-note edit in the window, and its delivery then blocks or the task is rejected. |
| Dismissed | Approved with no scope edit and no bare-note edit, then `done` with no block. |
| Missed scope block (clean assessments only) | Promoted, then a `blocked_task_triaged` marker records disposition `decision` (written only by the retired blocked-task triage, so it appears in old history). |
| Settled clean (clean assessments only) | Promoted, then `done`, rejected or archived with no such marker. Counts in the denominator only. |
| Excluded | Approved after a bare-note edit with no scope edit: neither credit nor charge, since it may be a dependency fix that answered the warning or only a tag change. Superseded by a later assessment with no scope edit in between (the later one is graded). Written outside `proposed`. Held and archived after approval. A clean assessment rejected or archived while still `proposed`. |
| Pending | Still `proposed`, or the delivery has not finished. Reported with the excluded ones. |

An outcome falls in the window in which the entry that settled it was written. The warning terms are rated per 100 **settled assessments**: confirmed, dismissed, missed and settled-clean ones. Excluded and pending assessments are not settled. A row with fewer than 10 settled assessments (`warning_min_support`) shows its three warning terms as provisional, outside the score (§4.1). With zero assessed tasks and fewer than 10 settled assessments, no term has enough support, so the row is `unjudged`; any settled warning evidence remains visible in its detail. With 10 or more settled assessments and zero assessed tasks, the warning terms can score, but the row remains below assessed-task `min_support` and unranked. At about 10 holds a day across crews, the warning terms of a 24-hour window are mostly provisional.

Why these weights: at 3 : 1 a crew's warnings are net positive above 25% precision, and the evidence that motivated the terms measured about 55%. A hold costs one operator read, while a confirmed warning saves a failed delivery run. A missed scope block mirrors the confirmed credit, so staying silent is never free.

Missed scope blocks have one source: block-triage markers, which only the retired blocked-task triage wrote ([ORB-20629]), so they survive in old history alone. When no `blocked_task_triaged` marker of any disposition falls in the window, the term reads 0 and the scorecard's `sources.missed_scope_blocks` reports `available: false`, with the reason. The view shows that as a banner, so the zero is not read as no misses.

Each assessment counts against the model and recorded effort of the pilot run its receipt names, through the same attribution as graded tasks (above), never the task's own crew. A row can therefore have settled assessments but no graded done task (`units` 0).

**Pilot modes** [ORB-21124]. The Pilots payload's `pilot_modes` separates full assessments from re-checks (an explicit re-pilot of a held assessment that re-judges only its holding findings). For each of `full` and `recheck` it reports the window's assessments, the distinct pilot runs behind them, their median and total wall seconds, and their total tokens with `runs_with_tokens` (summed from the run's recorded agent invocations). `rechecks_followed_by_full` counts re-checks a later full assessment of the same task replaced, `rechecks_escalated_to_full` counts re-check runs whose pilot returned a full assessment instead (`mode_reason: recheck_escalated`), and `recheck_full_rate` is their sum over all re-check attempts. These are shown, not scored.

The pilot warning terms are not problems in the attribution strip (§3.3). They grade the pilot's warnings and do not reassign the block or edit, which keeps its own owner.

Shown, not scored (`stats`): recall, precision and F1 pooled over the row's tasks, the filer's F1, landed files no pilot selector covered, unused selectors, selectors per task, the share of placed tasks assessed within one tier, cost per assessment (null when a pilot run is missing or unpriced), median pilot run duration, `tier_matrix`, warning precision (confirmed ÷ (confirmed + dismissed), null with neither), holds per 100 assessments written in the window, and the settled, excluded-or-pending and missed-scope-block counts.

`tier_matrix` is `{tiers, rows, placed, not_placed, on_tier, too_easy, too_hard, on_tier_percent, chance_percent, withheld}`: `tiers` lists the tiers present in the window, cheapest first; each of `rows` is `{assessed, observed}` with one count per tier in `tiers`. Too easy counts tasks assessed below their observed tier and too hard those assessed above it. `on_tier_percent` and `chance_percent` are the observed and chance-expected on-tier shares of `placed`, both null without placed tasks; `withheld` is the reason the term is withheld, or null.

The role panel (`js/agents-pilots.js`) is that assessed-by-observed tier matrix for every pilot, the diagonal highlighted, with the on-tier share and placed count beside the chance share, too-easy, too-hard and not-placed counts, and a line saying why calibration is not scored when it is withheld or below support. The detail column leaves structured stats to the panel. The ranking and detail column render the warning terms like any other. A term with its own unit names it in its header tooltip and detail line (`4 of 20 settled assessments`), and a provisional term is shown in italics and adds nothing to the breakdown. The panel adds the unmeasured-source banner and a "How the score works" paragraph on settlement.

A landed file outside the declared context on a task no pilot assessed is not charged to anyone in v1 (§11).

## 6. API Contract

**Current.**

All routes are GET, scoped by `workspace`, follow the host picker through `/api/on/<host>/…`, and answer only GET.

```
GET /api/agents/{role}/scorecard?window=&min_support=&execution=&reviews=&until=
GET /api/agents/{role}/detail?window=&min_support=&execution=&reviews=&crew=&model=&effort=&until=
GET /api/agents/attribution?window=&until=
GET /api/agents/implementers/by-type?window=&min_support=&execution=&until=
GET /api/agents/implementers/size-curves?window=&complexity=&execution=&until=
```

`execution` is `managed` (default), `all` or `interactive` (§5.2 Execution split); only implementer counts read it.

`reviews` is `all` (default), `gate` or `sweep`; only the Reviewers role reads it, and the CLI and MCP tools always count `all`. The two populations are not comparable: a gate settlement is a unit even when clean and can be charged missed regressions, false rejects, failed fixes and incomplete reviews, while a sweep review job is a unit only when it filed a finding and can be charged only a rejected finding. `gate` counts review gate settlements and the charges they carry, `sweep` counts review jobs that filed findings and their rejected-finding charges, and `all` counts both. Each scope has its own units, scores, ranks, `fleet_average` and peer accept rates, so a gate reviewer is benchmarked against gate reviewers alone. The Reviewers response reports the selection as `reviews`; the dashboard defaults to `gate` and offers a Gate, Sweep and All control. An unknown value is a 400.

`until` is optional. Set, it is an RFC 3339 instant or a duration ago (`30d`; units `m`/`min`/`minute`, `h`/`hour`, `d`/`day`, `w`/`week`, whitespace ignored, a trailing `s` trimmed). A calendar window is then `[until - window, until)`. A count window takes the newest N delivery attempts with `start < until`. A bare calendar date is not accepted, and a future instant is a 400. Omitted, behaviour is unchanged: nothing is excluded for falling at or after now. Reviewer provisional counts and the other lookbacks stay measured against the scan's `computed_at`, not `until`: a window whose `until` is 14 or more days before that scan time reports `provisional: 0` for reviewers. Cached HTTP reads may use scan facts up to `AGENT_SCAN_TTL` (300 seconds) old, or `AGENT_SCAN_TTL + AGENT_SCAN_STALE_LIMIT` (3900 seconds) old while refreshing, so an `until=14d` cutoff relative to request time can be newer than the scan's 14-day provisional cutoff.

`{role}` is `implementers`, `reviewers` or `pilots`; `orchestrators` is refused as an unknown role since [ORB-23582]. `model` is the literal `model unknown` for an unknown model. It may be omitted when the crew has one row, and is required when it has several. `effort` (a wire name, `provider_default` for a null effort, or `unknown`) narrows a crew-and-model selection that names several rows to one model-and-effort row.

**Scorecard** answers:

- `role`, `window`, `requested_window`, `since`, `until`, `min_support`, `execution`, `reviews` (Reviewers only), `computed_at`, `cache_ttl_seconds`, `tasks_scanned`. `window` is the window served: `all` is requested as `all` and served as `90d`; `window_attempts` is a count window's size (null for a calendar window). `since` and `until` are the served bounds as RFC 3339 UTC with second precision, after clamping `since` so it is not after a set `until`. When `until` was omitted, `until` is the instant used as now and it is not an exclusive filter;
- `status`: `ok`, or `not_computed` while a role's track has not landed. A `not_computed` role still returns its `terms`, with empty `rows`.
- `unit` (label of the role's unit);
- `fleet_average`, over the judged rows;
- `terms`: `key`, `label`, `weight`, `definition`, `group`, and `unit` on a term rated per 100 of its own unit (the pilots' calibration and warning terms);
- `provisional`: for reviewers, the rows' provisional reviews in total; null for the other roles;
- `rows`, best first; each ranked row has `interval` as `{p10, p90}` (§4.3a), or null when it has no rank;
- pilots only: `warning_min_support`, and `sources.missed_scope_blocks` as `{available, triage_records, detail}`;
- implementers only: `execution_split` (§5.2).

Each row carries `crew` (the first contributing crew), `crews`, `effort_sources` (units by effort source, §2), `model`, `reasoning_effort` (`null` for the provider default, `"unknown"` for unrecorded work), `effort_label`, `label` (`model @ effort`), `units`, `below_support`, `unjudged` (§4.3; true for reviewer rows with no judged units or pilot rows with no assessed tasks and no supported term), `rank` (null below support or unjudged), `counts` (term key to number) and `per_100` (term key to number, or null for an implementer review term with no reviewed deliveries), `raw` and `score` (null on an unjudged row), `runs_without_model`, `provisional` (reviewers), and `stats` (the not-scored context: key, label, value). An implementers row also carries `reviewed_units`, the count of its tasks with a settled first review: the scoring denominator for the three review terms and their expectations (§5.2). A row of a role with per-term denominators (implementers and pilots) also carries `term_units` (term key to its own units) and `provisional_terms` (the keys below their own minimum support, or withheld). A row with a withheld term also carries `withheld_terms` (term key to reason); that term's `per_100` is null, and its detail term carries `withheld`. Implementer review terms are provisional below `review_min_support` reviewed deliveries (returned in the implementers header and by-type payload, default 30); zero reviewed deliveries is unmeasured, not provisional. Calibration support counts placed tasks and uses `min_support`; warning support counts settled assessments and uses `warning_min_support`. A pilot row can score supported warning terms with zero assessed tasks, but remains below `min_support` and unranked.

**Detail** carries the scorecard header, `fleet_average`, `provisional`, the selected `row`, and `terms`. Each term carries its key, label, weight, group, count, `per_100`, contribution and `tasks`, largest count first, plus `units` and `provisional` when it has its own denominator. Each task carries `task_id`, `title`, `status`, `count` and `occurrences` (`at`, `detail`, `run_id`).

**Size curves** (implementers only, display only) slice the same cached scan into regression rate by landed change size. The cohort is the landed tasks whose final implementation attempt counts for implementers in the window (it started in the window and the task was not `no-diff-expected` work), with a recorded landed diff size and at least 7 days since completion. A task regressed when any `regression_from` link against it, whatever its nature or escape, was observed (its regressing task created) no later than 7 days after completion. Each series is one crew reference as the run dispatched it, so `opus@medium` and `opus@high` are separate. Models recorded under one crew reference pool into that reference's single series and are listed on the series as metadata; a run with no recorded model adds to the crew's curve without adding a model. `complexity` (`low`, `medium`, `hard`, `xhard` or `unassessed`) narrows the cohort to one tier; any other value is a 400. The response carries the selection header plus `role`, `complexity`, `complexities` (each tier's task count before the filter), `follow_up_days` (7), `mature_by`, `min_bucket_tasks` (10), `min_series_tasks` (30), `sparse_outcomes` (5), `excluded` (`immature`, landed too recently; `no_size`, no recorded diff size) and `series`, largest first. Each series carries `crew`, `models`, `tasks`, `regressed`, `default_selected` (at least `min_series_tasks` tasks and a drawn bucket) and `buckets`, each with `bucket` (`floor(log2(1 + lines))`), `lines_from`, `lines_to`, `tasks`, `regressed`, `rate`, the Wilson 95% `low` and `high`, `drawn` (at least `min_bucket_tasks` tasks) and `sparse` (fewer than `sparse_outcomes` regressed tasks).

**Attribution** answers `window`, `requested_window`, `since`, `until`, `computed_at`, `cache_ttl_seconds`, `total`, `owners` and `charged`. `owners` maps each of `implementers`, `reviewers` and `pilots` to a count, plus `not_scored` as `{count, reasons}`. `charged` maps each role to its rows, each with `crew` (the first contributing crew), `crews`, `model`, `reasoning_effort`, `effort_label`, `label` and `problems`.

Every response carries an `Age` header: the seconds since its scan.

The dashboard ages the displayed scan independently of requests: its qualification becomes stale as soon as the reported cache window expires, including while refresh is pending or has failed. The scan status is a polite live region; ranks and selected detail stay in place, and request errors remain visible. The displayed age updates at least once a minute while the view retains that response. A newer successful response replaces the qualification; role, window and workspace changes discard the old timer.

Errors are 400 for:
- an unknown role or window;
- a zero `min_support`;
- an `execution` other than `managed`, `all` or `interactive`;
- a `reviews` other than `all`, `gate` or `sweep`;
- a malformed `until`, or one in the future;
- a detail request without `crew`, naming a row the window does not contain, or naming several rows without the `model`/`effort` needed to pick one.

The dashboard reads only these routes. The `/api/orchestrators/*` routes were removed with Analytics › Orchestrators, and `/api/agents/orchestrators/*` with the orchestrators role [ORB-23582].

## 7. CLI and MCP

**Current.**

`orbit agent scorecard --role <role> [--window <w>] [--min-support <n>] [--execution <scope>] [--until <instant-or-duration>] [--by-type] [--per-task] [--json]` and `orbit agent show --role <role> --crew <crew> [--model <model>] [--effort <effort>] [--window <w>] [--min-support <n>] [--execution <scope>] [--until <instant-or-duration>] [--json]` print the same payloads as `/api/agents/<role>/scorecard` and `/api/agents/<role>/detail`. `--until` is the same optional window end as the API's `until`. `--by-type` and `--per-task` are implementers-only scorecard switches, and `--per-task` is not with `--by-type`. The table view lists each row's rank (`below` under the minimum support, `unjudged` for an unjudged row, whose score shows `-`), row (`model @ effort`), crews, units, score and term counts. Stdout carries only those rows, so plain and piped output is tab-separated records (with `--header`, the column header first); the selection line, the units footer and the empty-state line go to stderr, and a role with no row prints nothing on stdout. `show` names the row's effort sources (`Effort source: invocation 12, crew label 3`), then lists each term's weight, count, rate and contribution, then the tasks behind every nonzero count. Implementers also show the 100-point base and an expected-count column; their scorecard footer explains the same-tier reference. The read-only MCP tools `orbit.agents.scorecard` and `orbit.agents.show` take the same arguments as `role`, `window`, `min_support`, `execution`, `until` and, for `scorecard`, the implementers-only switches `by_type` and `per_task` (not with `by_type`), and, for `show`, `crew`, `row_model` and `row_effort`. The row's model travels as `row_model`; caller provenance is the session, not a tool argument, so there is no per-tool `model` argument. A role outside the three is refused, naming the choices. A crew with several rows in the window is refused without a model, naming the selector for each surface (`--model`, `row_model`, or the dashboard's `model` query parameter) and the candidate models. A crew-and-model selection that still names several rows takes an effort on each surface (`--effort`, `row_effort`, or the dashboard's `effort` query parameter) to narrow it to one model-and-effort row.

A missing row names only the caller's recovery controls: the CLI scorecard command and `--window`, the MCP `orbit_agents_scorecard` tool and `window` field, the `orbit.agents.scorecard` tool and `window` field for `orbit tool run`, or `/api/agents/<role>/scorecard` and the `window` query parameter for the dashboard API. Every refusal explains that a crew with no work in the window has no row.

Each of those scans once per call and reports `cache_ttl_seconds: 0`. The definitions live in `orbit-common`'s `governance::agents` registry; the tools call the runtime's role scorecard and detail methods, which scan and slice like the API without keeping the scan.

The deprecated `orbit orchestrator scorecard|show` command and `orbit.orchestrator.scorecard|show` tools were removed with the orchestrators role [ORB-23582], with no replacement; `orbit orchestrator` is now an unknown command.

## 8. Scan, Cache and Budget

**Current.**

One `AgentFacts` scan per workspace serves all three roles and the attribution strip. It reads:
- every task created or updated in the last 90 days, reusing terminal-task facts when their source stamps still match (below);
- the implementation job runs (owned and claimed PR and local delivery) active in that time, matched to the tasks their input names, read without their steps;
- the review gate's typed settlements in task history (settlement comments for records written before them) and escalation comments, and, for each judged `reject`, the cited paths' blobs in the rejected and next reviewed candidates, read from the workspace repository without fetching;
- the `finding_verified` history of review findings filed as tasks;
- the `regression_from` links and failed claim settlements;
- task-pilot receipts and the codebase facts the pilot scorecard needs (landed files, base-conflict blocks, lock denials with their holders, lock-wait episodes), from the incremental Analytics › Codebase scan (`codebase_scan`), whose stored per-task facts keep the pilot receipts. A failed codebase scan leaves the pilots role without rows and logs a warning rather than failing the other roles.

It reads at most 90 days back. `all` is served as 90 days, so the scan stays bounded however old the workspace gets.

Since [ORB-24423], per-task facts are also stored between scans in
`crates/orbit-core/src/app/agent/fact/stored.rs`. A terminal task with
no open attempt can reuse its row only when the format, batched history/comment
stamps, envelope, runs, failed settlements and its own pulled claims still match.
Open tasks and unreadable sources are recomputed; cross-task judgment still runs
on every scan. [ORB-24640] preserved the difference between unreported effort
and an explicit provider default through that stored representation.

[ORB-24977] bounded cold-scan work: independent task, telemetry and pilot-run
reads run concurrently; pilot attribution batches state projections and invocation
accounting; the agent and codebase scans share task metadata and history stamps.
A new claim settlement invalidates its task's facts, rather than every stored row.
These are read-cost changes; scoring and response shapes stay the same.

The scan keeps its invocation accounting records immutable, with an in-memory
index by job run introduced by [ORB-23728]. A unit's effort lookup visits only that run's records, then
applies the same activity, model, task-link and settlement-time filters and
duration/end-time/id tie-break. Aggregate readers retain the store's original
record order. The index belongs to this scan, so refreshing the scan replaces
both records and index; it introduces no additional cache or freshness window.

**Count windows.** `last50`, `last200`, `last500` and `last1000` select by delivery attempts rather than time: the window starts at the start of the `N`th newest implementation attempt in the scan (the oldest when the scan holds fewer, the scan's reach when it holds none) and ends now. With `until` set, those attempts are the newest N whose start is before `until`, and the window ends at `until`. Every role slices its own unit from that start as for a calendar window. Window membership, attribution and the shared score are unchanged. They reach no further than the scan's 90 days, so a workspace idle for longer still shows nothing.

The server keeps one scan per workspace runtime for five minutes, single-flight. When the cached scan is stale, the next request is answered from it while one background refresh runs. A scan more than an hour past its five minutes is not served; the request waits for a new one. Changing the role, window or minimum support, or opening a detail, only slices the cached facts.

The original budget was under 2 s for a warm request and under 15 s for a cold
scan. Later repairs tightened the measured paths: [ORB-23728] recorded cached
projection p95 of 5.225 ms over a 12-row fixture; [ORB-24977] recorded uncached
scan p95 falling from 11,040 ms to 1,571 ms on a disposable copy of dk-server-2
`ws_orbit` with 13,601 tasks. Its `perf-timings.txt` and `output-diff.txt` artifacts
hold the timing sets and behavior-equivalence checks. These are those tasks'
measurements, not a new benchmark of this checkout. The interval (§4.3a) still
adds 1,000 resamples per ranked row.

## 9. Testing

Tests follow the repository rules: behavior at public boundaries, no copy-matching, no pinned weights.

- **Core** (through the public runtime API, in the `orbit-web` HTTP fixture that also drives the routes): a seeded workspace with known tasks, runs, review reports, regressions and lock waits.
  - Each problem lands in exactly one owner or in Not scored.
  - A multi-crew task charges each crew for its own attempt.
  - Smoothing pulls a row above the fleet average down toward it and never raises one, and of two rows with the same raw score the larger ranks first.
  - Below-support rows sort last without a rank.
  - Regressions filed after the window still count.
  - A delivery-review finding lowers the score of an implementer no pre-landing review saw, and a defect both review layers report counts once.
  - Only PR review-gate settlements in the inclusive 14-day miss lookback from scan time count as provisional; sweep review-job units never do.
  - A reject the next run proved wrong is the reviewer's false reject, a reject whose cited path changed holds its finding, and rejecting more without being right never raises a reviewer's score.
  - A pilot hold settles from history alone: a description edit before approval confirms it, an unedited approval delivered clean dismisses it, an approval after a bare-note edit is excluded, advisory findings never hold, and a superseded assessment gives way to the next. Warning terms are rated per 100 settled assessments and provisional below 10, and the missed-scope-block source reads unavailable until a block-triage marker is in the window.
- **API** (`orbit-web` HTTP tests): the payload contract, `not_computed`, the 400 cases, and that one scan serves role and window changes.
- **Dashboard**: manual QA of ranking selection, detail, disclosure, empty states,
  the Reviewers banner, `accepts often` tags, outcome bars and retired-route
  redirects; screenshots at desktop and 375 px. The workspace guide prohibits
  browser and DOM-stub UI tests; this design adds no exception.
- **CLI and MCP**: goldens regenerated for the new commands, tools and the alias notes.

## 10. Delivery Plan

| Track | Scope | Delivery | Current seams |
|---|---|---|---|
| A | This design | Draft; no separate owner-approval record found | `docs/design/agent-scorecards/` |
| B | Core scan, one-owner attribution, shared score, role registry and API | Landed [ORB-16952]; Orchestrators later removed by [ORB-23582] | `crates/orbit-core/src/app/agent/`, `crates/orbit-web/src/api/agents.rs` |
| C | Agents destination, routing and shared dashboard renderer | Landed [ORB-16953] | `crates/orbit-web/assets/dashboard/js/agents.js`, `crates/orbit-web/assets/dashboard/css/agents.css` |
| D | Implementers role | Landed [ORB-16954]; original cost/tier panel removed by [ORB-17736] | `crates/orbit-core/src/app/agent/role/implementer/` |
| E | Reviewers role, false rejects, provisional banner and outcome panel | Landed [ORB-16955] | `crates/orbit-core/src/app/agent/role/reviewers.rs`, `crates/orbit-web/assets/dashboard/js/agents-reviewers.js` |
| F | Pilots role, pilot evidence and calibration panel | Landed [ORB-16956] | `crates/orbit-core/src/app/agent/role/pilot/`, `crates/orbit-core/src/app/codebase/pilot/**`, `crates/orbit-web/assets/dashboard/js/agents-pilots.js` |
| G | CLI and MCP scorecards | Landed [ORB-16957]; orchestrator aliases later removed by [ORB-23582] | `crates/orbit-cli/src/command/agents/` |

```
A ── B ── C ─┬─ D
             ├─ E
             ├─ F
             └─ G
```

The tracks shipped in the order B → C → {D, E, F, G}. C depended on B's API;
D–G depended on C's shared dashboard shell. B initially registered four roles,
with placeholders so C could render an empty state before D–F landed.
[ORB-23582] later removed Orchestrators, leaving the three implemented roles.

Task records: track B is [ORB-16952], C [ORB-16953], D [ORB-16954] (its cost and tier panel removed by [ORB-17736]), E [ORB-16955], F [ORB-16956] and G [ORB-16957]. All six are landed; track A is this design itself.

Each track updates the docs its change makes stale in the same PR. That includes this design (moving the sections it implements from target to current), [user-interface 2_design.md](../user-interface/2_design.md) and the dashboard how-to page.

## 11. Concerns & Honest Limitations

- **Reviewer false alarms are proxies.** The review gate records no verdict on whether its own findings were right. `Disposed` findings and the false-reject rule (§5.3) stand in for that. The rule compares file contents, not intent: a cited file the next run changed for an unrelated reason, or that changed on the base between the two candidates, counts as addressed, and a finding fixed in a file it did not cite is not credited. A dedicated record of an implementer disputing a finding would be exact, but would change the review flow to serve a dashboard. It is deferred until the proxies prove noisy.
- **Observed tier calibration normalizes cost within the implementing model, not across models.** Dividing each task's implementation cost by its implementing model's median cost removes level differences caused by complexity-based crew routing [ORB-39090], and `observed_tier.cost_ranking_model_explained` reports the share of raw-cost rank variance associated with the implementing model among priced, tiered, model-known assessed tasks (an association, not a routing effect). Within-model ratios still depend on how well relative cost tracks difficulty and cannot compare absolute difficulty across disjoint model pools; models with fewer than two priced tasks or a zero median stay unplaced, as do mixed-model retries and tasks where any attempt lacks a recorded model [ORB-39132].
- **Single-tier routing hides tier skill.** Where routing sends each implementing model one tier, its relative costs vary only inside that tier and cannot show what the pilot assessed [ORB-40493]. Calibration is then withheld, or, where a model has only a few tasks of a second tier, small and noisy: those tasks alone can earn or lose credit while every placed task stays in the denominator. A zero or withheld term does not show that a pilot lacks skill. Measuring it then needs routing that gives a model more than one tier. The chance level removes credit for agreement the tier counts would produce anyway; it does not remove other ways tiers and cost can be related inside a model, such as the pilot run affecting what the implementation costs.
- **Footprint misses without a pilot are not charged.** When no pilot assessed a task, a landed file outside the filer's selectors counts against no one in v1. It could be a spec defect, but nothing records whether the file was in scope.
- **Pilot warnings are graded per assessment, not per finding.** An edit cannot be tied to one finding, so a hold with one right and one wrong warning counts once, as confirmed. History names only body documents in a field-edit note, so a context, dependency or relation fix after a hold is excluded rather than credited. Naming envelope fields in that note would let them count as scope edits. Overridden holds that then blocked are confirmed whatever the block's cause, since the block's cause is not tied to the warning either.
- **The escape decides the owner.** An implementer whose visible defects pass a weak reviewer is not charged for them; the reviewer is. Reading the Implementers and Reviewers tabs together is part of the design, not an accident.
- **Weights are judgment.** They are shown with every score and kept in one table per role so they can be changed in one place. Tests check how scores behave, not the weight values.
- **Provisional scores move.** Reviewer scores can fall while reviews are in the 14-day provisional window as regressions are filed. The banner says so, but a ranking read on a given day is not final.
- **Scores steer crew pools.** Operators will tune complexity pools on these rankings, which rewards whatever the terms measure. The terms favour outcomes recorded by other roles (reviews, regressions, waits) over what an agent says about itself, and nothing reads a self-report.
- **Pulled attempts are attributed from what their follower reported.** A machine that pulls a task runs it outside this host's job runs, so its attempt's crew, model and reasoning effort are the ones its follower reported when it settled the claim, kept on the claim's settlement record (§2). Nothing on the owner checks them, and they change no validation, settlement outcome or review-crew selection. A follower that predates the effort report sends none, and an owner that predates it ignores the field, so in the 30-day compatibility window such attempts stay effort-unknown. A follower that predates the report, or an attempt whose claim has not settled yet, has no model on that record: its attempt is charged to the crew the record or task history names, under `model unknown`, and is `crew unknown` when neither names one. Attempts settled before the report existed stay effort-unknown, and those settled before the model report existed stay model-unknown, until their follower runs `orbit migrate --backfill-claimed-effort` (§2, Late effort reports from followers) [ORB-24150].

## Task References

- [ORB-20000] — proposed advisory delivery-quality profile; no current score or routing changes.
- [ORB-23823] — added `orbit migrate --backfill-dispatch-effort` for invocations predating dispatch identities.
- [ORB-24115] — added follower backfill of settled claimed-leaf effort.
- [ORB-24150] — added implementing-model late reports, legacy-claim recovery, explicit crew-label effort fallback and the no-implementer exclusion.
- [ORB-24206] — extended the late report to carry the crew the leaf ran as; a pulled attempt settled without a settlement record is keyed to that crew with its model, not to the crew assigned when it began.
- [ORB-24967] — prevented pairing crew-less late reports with a history crew known only to run other models.
- [ORB-23945] — recorded one backfilled row per audited launch while preserving dispatch-time records.
- [ORB-16952] — built track B: the core scan, one-owner attribution, shared score, role registry with Orchestrators computed, and the `/api/agents` routes and cache.
- [ORB-16953] — built track C: the Agents destination, its role tabs, the shared renderer and the orchestrators panel; retired Analytics › Orchestrators and `/api/orchestrators/*`.
- [ORB-16954] — built track D: the Implementers role (current) and cost/tier panel (removed by [ORB-17736]).
- [ORB-17779] — replaced implementer complexity weighting with unit landings and same-tier fleet expectations.
- [ORB-17736] — removed the Implementers score-against-cost and first-reviews role panel; the tab keeps its ranking, detail and disclosure.
- [ORB-16955] — built track E: the Reviewers role (current), its scan additions (false rejects judged from cited paths, incomplete reviews, findings rejected by finding verification), the provisional count, the banner, the `accepts often` tag and the outcomes panel.
- [ORB-16956] — built track F: the Pilots role, its lock-wait holders and calibration panel; removed the Task pilot ranking from Analytics › Codebase (current).
- [ORB-16957] — built track G: CLI and MCP (current).
- [ORB-17118] — introduced unit-landed orchestrator credit and one-sided score smoothing with K = 30.
- [ORB-17291] — keyed former orchestrator rows by the task's `orchestrator_model`, recorded at creation from an explicit input or the orchestrator crew's configured model.
- [ORB-19304] — unified the severity scale for findings and regression links (critical to nit, weights 8 to 0.25), verified severity scored, escaped and missed regressions weighted by it.
- [ORB-17814] — added the Implementers by-type matrix, scoring each model-and-effort row per complexity tier and type.
- [ORB-18078] — excluded `no-diff-expected` attempts from Implementers units, credit, charges and fleet expectations.
- [ORB-19629] — exposed unscored escaped regressions with the severity-weighted residual and diff economy shown beside the score (superseded by [ORB-21789]).
- [ORB-21789] — scored escaped regressions against expected size and deduplicated charges across review layers.
- [ORB-19644] — clarified strip ownership so that unscored `no_test` context still counts toward Implementers ownership.
- [ORB-19633] — scored unverified review-job findings by their tasks' outcomes (landed holds, open unjudged, drops neutral).
- [ORB-20391] — derived managed versus interactive execution per task, so token metrics count managed runs only.
- [ORB-20629] — made final recovery the single decider for blocked tasks and retired blocked-task triage, the only writer of the block-triage markers.
- [ORB-21124] — split pilot modes into full assessments and targeted re-checks, reported under `pilot_modes`.
- [ORB-23582] — removed the orchestrators role and its CLI, MCP and `/api/agents/orchestrators/*` surfaces; spec-caused problems became Not scored (`spec`).
- [ORB-23642] — used final-recovery fault evidence to classify rework and excluded unjudged escalations from implementer rework.
- [ORB-22804] — removed crew-performance weighting and renamed task-type configuration.
- [ORB-22808] — removed the decision-assistance shadow runtime.
- [ORB-22844] — retired finding verification and its routine.
- [ORB-23825] — reported follower leaf effort at claim settlement.
- [ORB-23838] — required minimum reviewed-delivery support for implementer review terms.
- [ORB-24423] — stored terminal-task facts between scans with source validation.
- [ORB-24640] — preserved explicit provider-default effort through stored-facts reuse.
- [ORB-23728] — indexed invocations by run to bound cached scorecard projections.
- [ORB-24977] — batched scan inputs and narrowed invalidation to cut uncached scan cost.
- [ORB-23071] — replaced largest-tier fallback with conservative exchange shrinkage for sparse tiers.
- [ORB-26791] — retained full `f64` precision for genuine expectation-adjusted excesses while snapping ULP noise around zero.
- [ORB-29763] — added the `No data (no marker)` radar legend key when an axis lacks data.
- [ORB-32022] — documented `unjudged` pilot rows when assessed tasks are zero and warning terms are below support.
- [ORB-32058] — documented `qa-full-sweep` findings as reviewer scorecard review-job units.
- [ORB-33030] — updated the crew-memory rework note after crew-memory evidence retirement.
- [ORB-39090] — replaced raw implementation-cost ranking in pilot tier calibration with cost relative to the implementing model's median cost and added the `observed_tier` header with basis and raw-cost-ranking η².
- [ORB-39133] — separated the placed-tasks denominator from the ranking basis in pilot tier calibration, so full placement coverage no longer reads as calibration unchanged under per-model normalization.
- [ORB-39132] — required one consistent recorded implementing model across all attempts for pilot tier calibration placement, leaving cross-model retry tasks and partially unattributed tasks explicitly unplaced.
- [ORB-40493] — scored pilot tier calibration as agreement above the chance level within each implementing model, and withheld it where no model carries two or more assessed tiers.
- [ORB-40581] — withheld pilot tier calibration unless an implementing model's assessed and observed tiers can pair differently, so a model whose placed tasks share one observed tier, or no tier with its assessed tiers, no longer scores its chance-level agreement as a measured zero.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
