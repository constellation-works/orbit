---
title: Backlog Forecast — Design
owner: claude
created_date: 2026-10-25
updated_date: 2027-01-02
last_validated: 2026-11-25
status: Accepted
feature: backlog-forecast
doc_role: design
type: design
summary: "Design: simulate real drain admission, review modes, retry outcomes, host resource fit and regression rework; expose task riskiness, score each forecast model version separately, and correct per-metric quantiles from scored residuals"
tags: [backlog-forecast, backlog-forecast-v2, analytics-metrics]
---

# Backlog Forecast — Design

This doc holds the mechanisms behind [1_overview.md](./1_overview.md), which states the problem and the goal.

## Shipped so far

Model **19** separates drain completion from spending estimates. Pending tasks
whose effective `not_before` is in the future and tasks admission excludes with
`no-drain` stay outside the drain simulation. The admission exclusion rule is
shared, and frozen schedule overrides still apply. Already-running work stays
in the drain. Held tasks retain standalone full-script work-hour, token and
USD estimates in task rows, complexity rows and spending totals; their future
regression follow-up is outside this drain. `drain_tasks` counts the time-to-drain
population; `tasks` still counts the spending population. `drain_hold` records
each held task's scheduled start or admission exclusion reason and detail in
predictions and stored task rows. The Forecast tab lists these holds separately
and the drain card summarizes them. A dependency on held work remains
unforecastable, so it cannot silently run before its prerequisite. Stored holds
also exclude that work and its future regressions from drain-time actuals;
its own spending remains in cost and token actuals. Earlier versions retain
their original population and are calibrated separately.

Riskiness estimator 2 [ORB-19361] is model version **12**: regression rework
draws from the size-based estimate (below) with no other forecast change.

Nearby-size fits [ORB-19376] are model version **13**: the size fit centers
its log-size covariate and detects separation by size threshold instead of
capping parameter magnitudes, so finite fits at nearby sizes estimate rather
than collapsing to the fallback prior, with no other forecast change.

Fix-history recovery [ORB-19961] is model version **14**, regression rework
factor revision **2**. Before it, one global count of fixes without usable
evidence nulled every regression-adjusted forecast, so a single legacy fix
with empty selectors made the whole workspace unavailable.

- **Recovery.** A completed fix whose current `context_files` are empty or
  no longer resolve takes its footprint from durable task history: the
  `file:` selectors `context_files_widened` recorded up to its durable done
  event, and declarations a `context_files_pruned` entry dropped. The
  footprint lives only in the forecast's donor copy; no task is rewritten,
  and nothing is inferred when neither entry survives. Current selectors
  that are usable still win.
- **Classification.** Every fix completed in the lookback is sorted by its
  `regression_from` links. A link to a target with no record in the
  workspace (`origin_absent`) or one that never completed
  (`origin_not_completed`) is not a sample, since the model only draws
  regressions of completed work; it is counted under `excluded` and a fix
  with only such links contributes nothing. Every other fix is real rework.
  It is drawable, or it is a gap: `unmeasured_delivery` (no linked
  invocation, so no measured cost), `footprint_unrecoverable` (neither
  current selectors nor history give a footprint) or
  `origin_completion_missing` (the origin is done but its durable done
  event is gone, so the detection lag is unknown; counted per link).
- **Support policy.** Revised by [ORB-25806] as model **21**, regression
  rework factor revision **3**. Under model 14 to 20 any gap in a sampled
  pool withheld that scenario's adjusted totals. Every gap also joins every
  workspace pool, so in a large workspace, steady hand repairs kept the
  adjusted totals null in every stored snapshot, and whole-backlog
  calibration never scored one.
  - *In-origin review repairs are recovered, not gaps.* A fix tagged
    `defect-record` that has no measured delivery of its own is a record of
    a defect repaired inside its origin's delivery, typically by that
    origin's landing review in the origin's worktree. It is recovered when
    every simulating origin is a task it was `spawned_from` and each of
    those origins has a measured delivery. Its repair spend is then already
    inside that origin's history sample, which the forecast draws as
    ordinary initial work, so it is not drawn again as follow-up.
    Otherwise it is an `unmeasured_delivery` gap like any other. The
    support report counts it as `recovered_in_origin_review`. Scoring
    applies the same rule to a model 21 or later snapshot's actuals: the
    repair is counted as a follow-up but adds no spend of its own, so the
    origin's measured tokens and USD are reported once and stay scorable.
    A hand repair with no invocation keeps its missing actuals, and earlier
    models keep their original scoring.
  - *Gaps are bounded or withheld, never zero.* Every other gap (an
    unmeasured hand or operator repair, an unrecoverable footprint, a
    missing origin completion) still counts against the pools its origins
    would join: the complexity × crew pool of an origin with that
    complexity and crew, and every workspace pool. A gap is never dropped
    from a pool it belongs to and never drawn as a zero-cost fix. A pool
    holding gaps is *bounded* when it has at least five bundles and its
    gaps are at most 10% (`max_bounded_gap_share`) of its fix observations
    (gaps plus its distinct drawn fixes). A bounded pool reports adjusted
    totals drawn from its measured bundles. The scenario's
    `regression_rework.bounded_gap` then discloses the bounded members'
    distinct `gaps`, `drawn_fixes`, `gap_share` (the fraction of those fix
    observations that are gaps), `max_gap_share`, `by_reason` and `tasks`.
    An unbounded pool with any gap still withholds the scenario's adjusted
    totals with `pre_regression_baseline`.
  - *Honest limitation.* A bounded forecast assumes the unmeasured fixes
    cost what the measured bundles cost. Bundles of an origin with both
    measured and hand-repaired fixes are drawn without the hand repairs. The
    disclosed `gap_share` reports how many fix observations are unmeasured
    (each bounded pool holds at most 10%), not how far their costs may differ
    from the measured ones; that error is neither bounded nor estimated. No
    proxy cost is invented for a hand repair.
  - An item's rework is supported when it has a risk probability, a
    nonempty pool, and either no gap in it or bounded gaps. A gap outside
    the pool an item samples does not affect it. No completed fix at all,
    or a pool whose every fix is unmeasured, leaves the pool empty and the
    rework unavailable (`regression_history_missing`), never zero.
- **Response.** `inputs.regression_rework` (and each scenario's
  `regression_rework.support`) keeps `missing_fix_history`, the count of all
  recorded gaps with bounded ones included (not only the unsupported ones),
  and adds `missing_by_reason`, `recovered_footprints` and `excluded`. Each
  task prediction and stored task adds `regression_history_gaps`, the gaps in
  its pool.
  `unavailable.regression_history_missing` is true only when a member's
  `history_supported` is false: its pool is empty or holds a gap that is not
  bounded. A bounded gap pool leaves it false. The new
  `unavailable.regression_history_gaps` counts the gaps relevant to the
  scenario's members by reason.
  `coverage.regression_history_missing` counts those tasks. Model 21 adds
  `coverage.regression_history_bounded`, the tasks reported over bounded
  gaps, along with `support.recovered_in_origin_review`,
  `support.max_bounded_gap_share` and the scenario's
  `regression_rework.bounded_gap`. It is null whenever any included member's
  rework is unsupported (`regression_rework.available` is false), even when
  another pool is bounded. It is present only when every included member's
  rework is supported (a risk probability and a supported pool) and at least
  one of those pools is bounded. [ORB-25886] aligned this contract with that rule.
- **Storage.** Stored model-13 rows stay readable and scored under their
  own version. While 14 was current, the default read served only a
  model-14 snapshot, so a fresh model-13 row was recomputed live, under
  the unchanged hourly write rule. Model 17 keeps that rule for its own
  snapshot.

Stored read path [ORB-19615], with no model version change: the default
read serves the newest stored forecast instead of recomputing it.

- **Persisted fields.** A row the owner clock's forecast run or a canonical
  live read stores keeps its `result_json` quantiles, which scoring reads, and adds
  `result_json.snapshot`: the whole response as computed at store time,
  including `calibration`, `coverage`, `proposed_coverage`, `assumptions`,
  `arrivals`, `backlog`, `if_approved` and `forecast.task_predictions`. Its
  calibration scores the stored rows plus the new one, as the following
  read would. The field is additive in the existing TEXT column, with no
  SQL migration; scoring ignores it, and older rows without it are scored
  as before but never served.
- **Read path.** The canonical query (no `history_tasks`, the default
  lookback, no `concurrency`, arrivals off, no `refresh`) serves the newest
  row's snapshot when that row is from the current `model_version`, carries
  the snapshot and is no older than two store intervals (120 minutes). The
  response is the snapshot with `served_from: "stored"`, its own
  `generated_at`, `stored.latest_at` set to the row's time and
  `stored.recorded: null`; serving writes nothing. Otherwise, and for every
  non-canonical query, it computes live as before, with `served_from:
  "live"`; a live canonical read still fills a free hourly slot.
- **Calibration freshness.** A served snapshot's calibration is frozen at
  store time, so it can be up to two store intervals (120 minutes) behind
  tasks that finished since. A live read shows current calibration.
- **Refresh.** `refresh=1` computes live and returns that result. It stores
  a row only when the existing 60-minute check would accept one anyway,
  through the same transaction, so it never replaces or bypasses the newest
  row and the hourly cadence calibration relies on is unchanged. The hourly
  refresh is the owner clock's write; there is no second writer.
- **Scheduled write** [ORB-40855]. The scheduler pass computes no forecast. It
  submits one detached `backlog_forecast_pipeline` run for a due workspace,
  which computes and stores it ([when a run is
  submitted](../../architecture/orbit-clock.md#hourly-forecast-run)).
- **Dashboard.** Analytics › Forecast's header shows the forecast's source and
  age (`Stored 23 min ago` or `Live`) beside a Refresh control that sends
  `refresh=1`. The Accuracy tab's Stored forecasts section, under Details,
  keeps the absolute latest stored time and notes when its scores are the
  stored ones.

Residual correction [ORB-20673] counts one residual per distinct task as
model version **16** [ORB-20728], applies to the full script as model
version **17** [ORB-20729], reads one documented forecast per task with
a held-out p90 check as model version **18** [ORB-21949], and shifts by
the fitted p50 adjustment only, with a held-out p50 check, as model
version **20** [ORB-25278]. Model **22** can widen the range from each
task's own p50 to its p90. Model **26** [ORB-35104] revises the held-out
p50 gate so a correction that removes signed bias and improves p50
coverage is not withheld for a small skewness-induced rise in median
absolute error. The simulation still resamples delivery
history. Before a script is scheduled, the map learned from scored
per-task residuals is applied once per metric to the script's
uncorrected full-script total, and its steps are scaled so their
corrected sum equals that corrected total. Model 16 applied the map to
each attempt step instead, so the corrected steps did not sum to the
correction of the total the residuals were trained on. Models 15–19
also stretched each draw by `spread * (ln(x) - ln(center))`, where
`center` was the cohort's median base p50 across tasks: a task whose
own base p50 sat far from that center was shifted as if its median
were a tail draw, up to the `±ln(10)` clamp, and small tasks were
shrunk the other way. Model 20 drops that term. Model 22 uses only
within-task quantiles to set the tail adjustment. Drain time, cost and
tokens inherit the correction, including generated rework and arrivals,
because the schedule charges the corrected attempts.

- **Fit.** For each metric (work hours, tokens, USD) and complexity, training
  uses only stored forecasts of the current model version. A residual is
  `ln(actual / base p50)`. Each distinct task contributes one forecast, and
  so one residual per metric, from the **task population**
  `first_not_started_forecast_per_task`: the earliest stored forecast of
  this version that is eligible for the task (see No leakage) and was taken
  while the task was not in progress (its stored `in_progress` is not
  `true`). A forecast taken after work started predicts only the work left,
  so its residual reads the remainder as the whole task; it is not a
  sample. A later copy of the same task is not a second sample, and the
  same timestamp keeps the first read. A task seen only in progress is not
  a residual. Model 15 counted every stored copy, so one task that sat
  through enough hourly snapshots could meet the minimum by itself and was
  weighted once per snapshot. Models 16 and 17 kept the latest eligible
  forecast per task, which on live data was disproportionately an
  in-progress one and moved the work-hours p50 below the base. The bias is the exponentially
  weighted mean of the kept residuals. The p50 adjustment is their weighted
  0.5 quantile. The p90 adjustment is a weighted quantile of
  `ln(actual / base p90)`, at probability `min(1, 0.9 * (n90 + 1) / n90)`
  for `n90` positive base p90 residuals. With equal weights this targets
  the finite-sample rank `ceil(0.9 * (n90 + 1))`, capped at `n90`. With
  no p90 residuals the p90 adjustment equals the p50 adjustment. Weight is
  `0.5` raised to `age_days / 14`, with a **14-day** half-life and a **90-day**
  window. Both log adjustments are clamped to `±ln(10)`.
- **Apply.** Draws at or below a task's own base p50 use the fitted p50 log
  shift. At and above its base p90 the shift is the larger of the two fitted
  shifts. Between the anchors the log shift is interpolated linearly by
  the uncorrected draw value, preserving the ordering of draws. A missing
  or collapsed anchor pair uses the p50 shift throughout. The simulation
  samples the uncorrected full-script quantiles when an applied cohort can
  widen the tail and replays that sample for initial tasks. Generated work
  uses a separate reference sample for each donor. The payload keeps
  `spread` at `0` and reports the cohort `center` and `scale_ratio` as
  diagnostics.
- **Minimum n.** `n` is the number of distinct tasks in the cohort. A cohort
  with fewer than **8** is reported and not applied (`withheld:
  "below_min_n"`), even when those tasks appear in many stored forecasts.
  Those draws stay uncorrected. `weight` is the sum of the kept residuals'
  weights, one per task.
- **Held-out p90 and p50.** A cohort that meets the minimum is checked out
  of sample before it is applied. Each kept task with a positive base p90
  is held out in turn: the cohort is refitted without it, and the task
  counts as a base hit when its actual is at or under its base p90 and as
  a corrected hit when it is at or under that base p90 mapped by the
  refitted terms. The same held-out task is also scored at the p50: its
  base and corrected `ln(actual / p50)` errors are collected over the
  cohort, giving unweighted hit shares, unweighted signed and absolute
  error medians, and unweighted mean p50 pinball loss
  `0.5 * |ln(actual / p50)|`.
  When the corrected p90 coverage is below both the base coverage and the
  **90%** target, the cohort is not applied (`withheld: "p90_holdout"`)
  and its draws stay uncorrected. Otherwise, the p50 check withholds the
  cohort (`withheld: "p50_holdout"`) when:
  - `|median ln(actual / corrected p50)|` exceeds the base's (signed bias
    worsens), or
  - `median |ln(actual / corrected p50)|` exceeds the base's, **unless**
    both signed bias (`|median ln(actual / p50)|`) and held-out p50
    coverage (`|under_p50 - 0.5|`) strictly improve **and** either the
    median absolute error rise is at most **0.06**
    (`p50_abs_error_tolerance`) or mean p50 pinball loss does not worsen.
  This keeps cohorts whose correction degrades held-out error without
  improving calibration withheld while allowing bias- and
  coverage-improving shifts on skewed cohorts where median absolute error
  rises slightly. The p90 check is reported first when both fail. A
  correction that narrows an over-wide base toward 90% still applies; its
  `holdout` shows the lower coverage and the p50 figures.
- **No leakage.** A task trains a forecast only when it is done, its
  complexity still matches the stored bucket, and its durable done time is
  strictly after that forecast's `forecast_at`, within 90 days, and not
  after the forecast being computed. Tasks in the forecast being computed
  are excluded, so its own outcome cannot train it. Whole-forecast totals
  are evaluation only and are never training inputs.
- **Base quantiles.** Each stored task keeps the served quantiles, which
  hit rates read, and `forecast.base`, the uncorrected full-script
  quantiles. The next fit reads `base` when that object is present, so it
  does not treat an already-corrected quantile as the raw prediction. A
  row with no `base` object is an uncorrected prediction, and its stored
  quantiles are the base.
- **Forgetting.** The 14-day half-life and the 90-day window are the
  memory. The fit is one pass over the forecasts scoring already loaded:
  the newest 60 rows (`SCORED_FORECASTS`), up to 240 additional
  current-model rows (`SCORED_WINDOW_FORECASTS`) inside the 90-day window
  that hold each `(task_id, complexity)` pair's earliest not-started
  forecast before those 60 rows (newest first), and up to 60 mature
  snapshots per version (`forecast_at` at least 90 days old). Its
  effective memory is therefore the full 90-day window whenever at most
  240 pre-recent snapshots introduce a new task's first not-started
  forecast, and otherwise the newest 240 such snapshots before the
  latest 60 hours. It is recomputed for each forecast. There is no
  incremental table and no migration. Each model version starts with no
  correction and builds its own residual history as forecasts settle.
- **Earlier versions.** Scoring branches are unchanged apart from the task
  population below. Versions before 15 keep their own hour measure and hit
  rates under `calibration.by_model_version`. Previous versions' rows keep
  their scores and do not train the current model.
- **Payload.** `inputs.correction` reports `half_life_days`, `window_days`,
  `min_n`, `max_abs_log_adjust`, `population`
  (`first_not_started_forecast_per_task`), `p90_holdout_target`,
  `p50_abs_error_tolerance` and one
  cohort per complexity and metric (`n`, `weight`, `applied`, `withheld`
  (`null`, `below_min_n`, `p90_holdout` or `p50_holdout`), `holdout`
  (`method: "leave_one_out"`, `n`, `base_under_p90`,
  `corrected_under_p90`, `base_under_p50`, `corrected_under_p50`,
  `base_median_log_p50_error`, `corrected_median_log_p50_error`,
  `base_median_abs_log_p50_error`, `corrected_median_abs_log_p50_error`
  (each also under its `*_p50_median_*` alias), `base_p50_pinball_loss`
  and `corrected_p50_pinball_loss`, or `null` below the minimum), and the
  terms when `n > 0`). `n` counts distinct tasks. `timing.correction_ms` is
  how long that pass took.
  `assumptions.residual_correction` retains the
  `per_metric_complexity_log_affine` identifier for this correction family.
- **Survivorship.** Training uses only tasks that reached done inside the
  window. Work still in progress, rejected, or censored past the window is
  not a residual, so the correction does not see effort that never settled.
- **Calibration population.** `calibration.task_level` counts each task
  once per model version, on the same population: its first stored forecast
  of that version taken while it was not in progress, among the forecasts
  that score it, and not taken after its done time. `calibration.task_population`
  and each `by_model_version` row name it. `task_level_by_complexity` is a
  list, in complexity order, of `{complexity, hours, tokens, usd}` with the
  same `n`, `under_p50` and `under_p90`. This applies to every version's
  task-level rates, so versions compare on one population; each version
  keeps its own hour measure and exclusions. Each forecast row's per-task
  `residual` series (`hours`, `tokens`, `usd`) reads the same deduplicated
  `first_not_started_forecast_per_task` population: each scored task
  contributes its `ln(actual / p50)` only to its first not-started
  snapshot for that model version (excluding `in_progress` snapshots and
  repeated hourly copies), so the `Actual vs forecast` trend agrees with
  `task_level` instead of double-counting long-waiting or in-progress
  tasks. Analytics › Forecast's
  Accuracy tab names the population and shows the per-complexity rates in
  its Calibration detail section.

Scheduled starts [ORB-19215] are model version **11**, admission factor revision
**2**. Each pending task waits until its `not_before` instant before entering
an admission pass. The event loop advances to that instant even with no running
work; dependency and capacity waits can delay it further. `wait_hours.scheduled`
counts the hold in models 11–18; model 19 instead reports future-scheduled
initial tasks outside the drain as described above. An operator override for that exact schedule removes the hold;
a task already running keeps its observed start. Synthetic arrivals and follow-ups
do not inherit their historical donor's schedule. Calibration remains separate
from earlier model versions.

[ORB-18686] (`MODEL_VERSION` 3, `inputs.admission_factors` `admission: 1`, the other four factors `null`) replaced v1's list scheduling with an event-driven drain:

- **Adapter.** `crates/orbit-core/src/unit/admission/forecast/snapshot.rs` freezes the drain's inputs once per forecast: dispatch order from `owner_dispatch_order` over the live executor host limits with `sort_tasks_for_automatic_dispatch` and the expiring batches; pairwise conflict bitsets from `active_task_lock_holders`, `lock_holder_index`, `task_lock_overlaps` and `lock_context_files_for_task` (what each task holds once running, with `no-diff-expected` holding nothing, and its declared surface, which a `no-diff-expected` task contributes to no wave or reservation row and does not count as an edit, as `select_admissions` inserts no selectors for it; the selectors still feed the stored footprint digest); root groups from `task_root_id`; and pilot deadlines from `footprint_waits`. The pass in `crates/orbit-core/src/unit/admission/forecast/pass.rs` runs the drain's gates in order: a held-lock conflict excludes the task's root group, at most `MAX_SURFACE_RESERVATIONS` lock-blocked `reserves_surface` tasks withhold lower-ranked overlapping work through `withhold_reserved_by` (the reservation body `withhold_reserved_surfaces` now delegates to, with its overlap lookup as a parameter), then unknown-footprint candidates still awaiting a pilot result are deferred, candidates without a free slot wait behind capacity, remaining candidates pass through `FootprintWave`, which decides unknown-footprint work through `defers` (the rule body `check` now delegates to), and same-wave conflicts are checked last. The drain passes again at the same instant while a pass admits something.
- **Dependencies.** `backlog_forecast/dependencies.rs` resolves each `blocked_by` edge through `dependency_status_index` and `TaskReferenceIndex` once: an edge inside the scenario is simulated, `done` is satisfied, an unverifiable reference keeps the drain's permissive treatment and is counted, and any other target (review, blocked, someday, unapproved proposed, rejected, archived, another workspace's open work, missing) or a cycle makes the dependent unforecastable, along with everything behind it. Since [ORB-18688] a workspace blocked task is in the cohort, so an edge to it is simulated; review support phases remain unshipped.
- **Simulation.** `backlog_forecast/schedule.rs` seeds the in-progress tasks at t=0, then advances to the next completion, pilot deadline or arrival up to the 90-day horizon (100,000 events; past that the run counts as `simulation_truncated`). Each event walks the pending queue in dispatch order through the adapter's pass.
- **Response.** `forecast` (and `if_approved`) add `effective_parallelism`, `critical_path_hours`, `wait_hours` (summed task-hours, `basis: "summed_task_hours"`, by first failing gate: `dependency`, `lock`, `reservation`, `footprint`, `capacity`), `completion_probability`, `drain_probability`, `not_expected_to_drain`, `horizon_hours`, `simulation_truncated`, `schedulable_subset` and `task_predictions` (start hours and rank, started and completion probability, `unforecastable` reason). An unforecastable task nulls the full totals; `schedulable_subset` carries the rest with its numerator and denominator. `coverage` adds `dependency_unforecastable` (with `dependency_unforecastable_reasons`), `unverifiable_dependencies` and `review_lock_overlaps`. Stored snapshots add each task's dependencies, footprint hash, unforecastable reason, start quantiles and completion probability; `task_predictions` is response-only.
- **Scoring.** The top-level hit rates are the current model version's; `calibration.by_model_version` holds each version's own. With one factor revision per version, `by_factor_revision` is not added yet.
- **Regression detection lag.** Each synthetic regression follow-up is queued at its donor's detection lag after its origin finishes, and that lag is on the critical path. The response reports `critical_path_without_filing_hours` (the longest chain with regression-origin filing lag removed, keeping ordinary arrival timestamps) and `wait_hours.regression_detection` (summed lag of filed regression follow-ups). Removing filing lag can switch which chain is longest, so comparing the two critical-path figures shows how filing lag changes the longest-path estimate rather than measuring lag on the original longest path. Adjusted `time_to_drain_hours` and `critical_path_hours` keep the lag by design.
- **Analytics › Forecast** shows effective parallelism and the critical path (the longest chain including return waits, arrival times and regression follow-up filing, with the comparison path without regression filing lag beside it) in the Time to drain info icon, drain and completion probabilities (that icon, and each task's Finishes column), the schedulable-subset note, a collapsed wait breakdown, the predicted schedule in dispatch order (task titles linking to the task) and per-version calibration on the Accuracy tab.
- **Latency.** On dk-server-1, release build, a 200-task backlog (10% without context files, 10% directory selectors, every fifth depending on an earlier task, mixed priorities, 5 slots, 40 history deliveries) at 1000 iterations: HTTP p50 0.280 s, p95 0.310 s; simulation about 0.27 s and preparation about 6 ms; peak RSS +12.8 MB. At 400 tasks p95 is 1.21 s (pairwise passes grow quadratically), so 200 is the measured limit for the 1-second target.

Interim limits until the remaining factors land: review lock holders are counted in coverage, not simulated (`assumptions.review_lock_holders: "not_modelled"`); arrivals and rework use historical donor locks (model 9, below); static eligibility (complexity, pilot, route, crew, OS and label gates), published resumes and leaf-occupancy lineage are not replayed (`static_eligibility: "not_modelled"`), and the census and expiry inputs are frozen at forecast time.

[ORB-18687] (`MODEL_VERSION` 4, `inputs.admission_factors.review_modes: 1`, admission remains 1) adds review-conditioned delivery sampling:

- Historical rows carry `none`, `before_pr`, `before_landing`, `mixed` or `unknown`. The accounting projection now retains workspace-scoped run and activity IDs without hydrating tool traces. Each distinct linked delivery run is read once and joined to its captured admission and executed reviewer steps. Missing or contradictory evidence stays unknown; coordinator/pilot work and after-landing review tasks do not add a review layer to the delivery.
- Pending and proposed tasks resolve the current review snapshot through the review admission authority, with delivery-route conflicts and unsupported custom routes reported as unknown. In-progress tasks retain their run's captured admission. Pending `no-diff-expected` tasks assume the no-diff exemption; `skip-review` alone cannot prove a future candidate stays inside light-delivery paths, so the forecast conservatively retains policy until a run records a verified exemption. The prediction and stored task carry `review_mode`, `review_mode_source`, `review_mode_fallback` and `cell_samples`.
- At five rows per pool, resolution tries complexity/crew/mode, complexity/mode, then workspace/mode, before dropping mode and trying the original complexity/crew, complexity and workspace pools. An unassessed task has no complexity to match, so it samples workspace/mode first and every delivery only once that mode is thin. The response's basis values are `cell`, `review_complexity`, `review_workspace`, `mode_pooled_cell`, `complexity`, `workspace` and `none`. Metric redraws stay inside that same resolved pool. Unknown mode is missing evidence and always uses the explicit mode-pooled fallback.
- Backlog and proposed coverage add `review_mode_fallbacks` (tasks whose resolution dropped mode, including no history), `review_mode_unknown` (tasks with an unknown assumption) and `history_review_mode_unknown` (history deliveries with unknown evidence). `inputs.history_review_modes` reports the historical mode counts. Existing thin-cell, complexity and workspace counts include the corresponding mode-preserving fallback levels.
- A historical checkpoint the strict decoder rejects (`invalid pipeline_state_json`, including an empty value) does not fail the forecast. That run's review evidence is `unknown`, distinct from a missing checkpoint row. `inputs.review_evidence_gaps` lists each affected run with its store reason and `coverage_gap: review_checkpoint_unreadable`; `coverage.review_checkpoint_unreadable` (and the same count on `proposed_coverage`) is the number of those runs. The delivery keeps its recorded spend. The gap is not classified as no review, a verified exemption, a completed review, or zero cost, including when a step row looks exempt, a selective receipt would have been not-required, or a running task captured another admission. Direct checkpoint reads still reject the invalid JSON and leave the stored bytes unchanged. The sampling model version stays 17: valid history is selected as before. The forecast page shows the partial-history note and the remaining quantiles together. A stored snapshot from before this field omits the key, and the page does not invent a zero row for it.

This factor retains v1's completed-delivery sampling unit, invocation union hours and in-progress spent subtraction. It changes sample selection, not event scheduling.

[ORB-18688] (`MODEL_VERSION` 5, `inputs.admission_factors.outcomes: 1`) samples attempt outcomes and returns from blocked work (`backlog_forecast/outcomes.rs`):

- **Episodes.** An admission episode runs from a task's entry into `in-progress` to the next status recorded in its task history. `review` or `done` is a delivery. `blocked`, `someday` or `proposed` is blocked: the task left the queue. `backlog` is failed and requeues at once; it covers failed, cancelled or interrupted runs and provider holds. `rejected` or `archived` is abandoned. Every task whose history the forecast reads contributes its episodes admitted in the lookback, whether or not the task ever reached done. A still-running episode is counted as `live_episodes` and not sampled. The episode's slot hold is its wall hours. A non-delivery's tokens and USD are the invocations overlapping it, and missing metrics are redrawn within the same pool. Outcome frequencies use the review-mode fallback chain above; the task's level is `outcome_basis`.
- **Returns.** A wait out of the queue starts when the task enters `blocked`, or when an `in-progress` task moves to `someday`/`proposed`. Re-entering `backlog` or `in-progress` is a return. `review` or `done` resolves the task outside the drain. `rejected` or `archived` absorbs it. A wait with no event yet is right-censored, as is a wait past 90 days. An Aalen–Johansen cumulative incidence over those competing events gives the return probability and the wait. Waits come from the same fallback chain (`return_basis`) and start up to `lookback_days + 90` days back (`inputs.outcomes.return_window_days`). Each draw is conditioned on the wait's elapsed age. Mass that the risk set cannot reach before the horizon is drawn as no return and counted (`return_tail_unsupported`); it is never filled with zero wait.
- **Delivery measure.** A delivery sample, and an in-progress task's subtracted usage, count only invocations since the task's last non-delivered episode. A redone attempt therefore does not inflate the delivery, and earlier attempts are never subtracted from a new one.
- **Simulation.** Each iteration scripts every task's attempts before the drain, and both scenarios share the scripts. A blocked step frees its slot and locks at its sampled hold time; its spend is charged when it starts. The task then re-enters the pending queue at its dispatch rank after the drawn return wait, resolves outside the drain, or never returns. A failed step requeues at once. An abandoned step stays unfinished and does not satisfy dependents. Return waits hold no slot and are summed in `wait_hours.return`. At most `MAX_ATTEMPTS` (25) attempts run per task. `outcomes.attempt_limited` is the mean number of tasks per simulated drain whose 25th attempt actually started while that script was still retrying. Steps generated out to 25 that the horizon never starts are not cap hits. A task that reaches the cap stays unfinished.
- **Currently blocked tasks.** These now join the initial cohort, and a blocked task inside the workspace is an in-forecast dependency target. A blocked task starts in the return wait, conditioned on how long it has been blocked, and its sunk usage is excluded. Without return history it is unforecastable (`return_unsupported`), along with its dependents. An in-progress task's first outcome is drawn unconditionally. A setback draw subtracts the episode's elapsed wall age and the usage of the running attempt, floored at zero.
- **Response.** `not_expected_to_drain` is the mean count of initial tasks unfinished per simulated drain; the card had been rendering it as a percentage. `forecast.outcomes` adds the means per drain of `blocked_attempts`, `failed_attempts`, `abandoned_attempts`, `no_return` and `attempt_limited`, with `max_attempts`. `task_predictions` adds status `blocked`, `outcome_basis`, `return_basis` and `return_support` (`waits`, `censored`, `tail_unsupported`). `inputs.outcomes` reports episodes by outcome, `live_episodes`, the return window and horizon, and the return counts (`waits`, `returned`, `resolved`, `absorbed`, `censored`). Coverage adds `blocked`, `outcome_fallbacks`, `outcome_no_history`, `return_unsupported`, `return_tail_unsupported` and `phase_age_unknown`, the last for running or blocked tasks with no recorded entry time. Stored tasks add `status`, `outcome_basis`, `setback_probability`, `return_basis` and `return_probability`. `assumptions.excluded_statuses` is now `review` and `someday`, with `blocked_tasks: "age_conditioned_return"` and `attempt_outcomes: "sampled_episodes"`.
- **Scoring.** From model version 5 onward, a rejected or archived initial task is an `abandoned` outcome, not an exclusion, and its post-forecast spend still counts. Before model version 9, a cohort settles when nothing is pending and at least one task is done or abandoned; a blocked task stays pending. A settled cohort with an abandoned task is scored as not drained and has no time-to-drain actual, which avoids rewarding survivorship. Versions below 5 keep their original exclusion. From model version 9 onward, per-task hits can accrue earlier, but whole-forecast scoring stays provisional until 90 days after the forecast so regression follow-ups observed during that window can be included. At the cutoff, the cohort settles regardless of pending tasks; when no tasks were excluded, its whole actual is scored. Unfinished work, including an abandoned task, means the actual is not drained and has no time-to-drain value. The forecast-level calibration reports `settled` and `not_drained`.

Not yet shipped from the outcomes rules below:

- **Review phases.** Review residual phases and review-task support nodes are not modelled, so review tasks stay outside the cohort and dependents on review work stay unforecastable.
- **Evidence source.** Outcomes come from task status history, not `JobRun` lineage or the `block_cause` classifications.
- **Provider holds.** The `not_before` time of a provider hold is not replayed.
- **Locks.** Locks are released with the slot; an evidence hold does not retain them.
- **Arrivals.** Model 9 adds donor-conditioned attempt scripts and conflict surfaces, described below.
- **Scoring.** Completion Brier scores remain deferred. Model 9 adds bounded mature snapshot reads and aggregate rework scoring, described below.
- **Latency.** No latency was measured. The wider return window reads roughly a third more task histories on a busy registry.

[ORB-18689] (`MODEL_VERSION` 6, `inputs.admission_factors.resource_fit: 1`) holds work below the leaf ceiling where the drain's gap fit would. It replaces v1's limit that real admission can admit fewer than N under enforce-mode gap fit while the forecast assumed every free slot fills:

- **Where it applies.** `inputs.resource_fit.status` says whether it applied and why not. It is `applied` only when the live local drain's effective auto-concurrency mode (its input override, else the host's configured mode; `mode_source` is `live_drain` or `configured`) is `enforce`. `off` and `shadow` schedule by slots and locks alone, as those modes admit. `host_capacity_unknown` means the host's core count or memory could not be read, and `profiles_unreadable` means its profile set could not be loaded. Both keep the real rule's permissive admission. `pull_drain_not_modelled` marks a pull-drain ceiling: the owner picks a pull drain's leaves from the kinds of work it says fit, not by gap fit. The report also carries `admit_cpu_percent`, `admit_memory_percent`, `head_max_wait_minutes`, `head_stuck_passes`, `horizon_cap_minutes`, `recheck_minutes`, the profile count, `host` (`cpu_count`, `memory_total_bytes`, `source: "live"`) and `baseline`.
- **Evidence.** Fit is captured once per forecast from this host, which is where an owner-local drain runs: its size as the live forecast reads it, and its cached `ProfileSet`. The baseline is the non-delivery load recorded by the newest admission pass within 15 minutes (`baseline.source: "admission_forecast"`, with its time). Without such a pass, `source` is `none` and the baseline counts as zero, as an unreadable baseline does in the live forecast. Each task is priced once through `task_lookup` and `ProfileSet::lookup` with gap fit's fallbacks; `task_predictions[].profile_source` and stored tasks' `profile_source` record the level used. Coverage adds `resource_profile_fallbacks` (any level below exact) and `resource_profile_missing` (no profile, admitted permissively).
- **Simulation.** At each pass the simulated running set is priced by runtime `simulated_forecast`, as `build_forecast` prices a live delivery: each profile at the delivery's age, survival-weighted, plus the baseline. An in-progress task starts at its elapsed age. Past its profile's last alive minute, a delivery that is still running is held at that minute's load until it ends. The adapter's pass then runs `GapFit::admits_priced` (the body of `GapFit::admits`, minus the live reservation) after every earlier gate, in dispatch order. That covers `ForecastGap::fit`, the same-pass `add`, the idle-host exception and head protection, with head wait and stuck passes counted in simulated time. N stays the outer bound. A held task counts in `wait_hours.resource`. While work is held and a running profile's curve still changes, the drain re-checks every 5 simulated minutes, not only at the next completion.
- **Assumptions.** `assumptions.resource_fit` is `enforce_mode_gap_fit`; `assumptions.arrival_resources` was `not_modelled` in model 6; model 9 uses each synthetic donor’s profile (`donor_profile`).

Not yet shipped from the resource-fit rules below:

- **Shadow counterfactual.** `shadow` is reported and scheduled as `off`; no counterfactual fit is recorded.
- **Follower capacity.** A pull or follower drain is not priced with that follower's capacity, profiles or baseline; `unavailable_remote_host` is not reported.
- **Live reservations.** Admissions in flight at the snapshot, the live forecast's reservations, are not carried into the simulation.
- **UI.** Analytics › Forecast does not yet show the resource row of `wait_hours` or `inputs.resource_fit`.
- **Latency.** No latency was measured.

[ORB-18853] (`MODEL_VERSION` 7; `inputs.admission_factors.outcomes` stays `1`) keeps a recorded sub-second or same-instant return drawable for a newly blocked attempt. A pool of observed returns no longer becomes no-return mass for a fresh block.

- **Timing.** Episode holds, return waits and phase ages keep the fractional hours between the recorded timestamps. A return half a second after the block is a short wait, not a zero-time atom.
- **Fresh draws.** A wait of age 0 has elapsed no atom, including one recorded at the same instant the block began. The same elapsed rule decides `return_tail_unsupported`: a fresh block is not past an observation at age 0. A wait that has already lasted still treats every atom at or before its age as elapsed.
- **Left as conditioned.** A wait already older than every observed return, with no probability mass left, still draws no return and does not gain a new `return_tail_unsupported` flag. That draw is the conditional distribution of a completed incidence curve, not mass invented from a zero-time atom.

[ORB-18856] (`MODEL_VERSION` 8; `inputs.admission_factors.outcomes` stays `1`) counts a censored blocked wait in `wait_hours.return` for the whole stretch from when the task leaves the queue until the horizon. That wait holds no slot. A finite return or an outside resolution is summed only until that event, then the task requeues or finishes. Absorption is summed only until the absorbing event and then stops, leaving the task unfinished. Abandonment and the attempt cap stop with no return wait, so a terminal task is not blocked for the rest of the horizon. The hold that occupied the slot is not added again as return time.

[ORB-28343] (`MODEL_VERSION` 24; `inputs.admission_factors.outcomes` stays `1`) stops a blocked task's unsupported return tail from nulling the whole backlog forecast and being mislabelled as 90-day horizon censoring:

- **Decision.** Combine return-basis fallback with explicit unforecastable reporting rather than choosing only one. Falling back along the existing return-basis chain recovers a real forecast whenever wider workspace history reaches past the blocked task's wait age (for example, a 5-wait cell with two censored waits inside a workspace holding over a thousand waits). When even the widest (`workspace`) pool has no supported observation past the task's wait age, fallback alone cannot produce a draw; marking the task unforecastable (`return_tail_unsupported`) withholds full totals cleanly and exposes the remaining backlog under `schedulable_subset`, matching `return_unsupported` for zero return history.
- **Return-basis fallback.** For a currently blocked task, return resolution walks the same fallback chain (`cell` → `review_complexity` → `review_workspace` → `mode_pooled_cell` → `complexity` → `workspace`). If the count-selected pool has an unsupported tail at the task's elapsed age (`ReturnCurve::unsupported_at(age)`: `tail_unsupported` is true and no event atom remains unelapsed at `age`), resolution continues along wider bases in the chain and selects the first pool that supports draws past `age` (at least one unelapsed event atom, or observations reaching the 90-day horizon). Completed curves with no surviving mass (`tail_unsupported: false`) keep their [ORB-18853] conditioning.
- **Unforecastable terminal fallback.** If no pool in the chain supports the blocked task's elapsed age, the initial pool is retained so its unsupported tail stays visible, the task is marked `unforecastable: "return_tail_unsupported"` (propagating `"upstream"` to dependents), `coverage.return_tail_unsupported` counts it without miscounting it under `dependency_unforecastable`, full totals and whole-scenario probabilities stay null, and `schedulable_subset` reports the remaining schedulable work.
- **UI classification.** The explicit signals are `task_predictions[].unforecastable` (`return_tail_unsupported`) and `coverage.return_tail_unsupported`, not the `unavailable` object. The legacy fallback runs only after both explicit checks fail: no `task_predictions[].unforecastable` row is `return_tail_unsupported`, and `coverage.return_tail_unsupported` is not above zero (absent or zero; a zero counter does not count as present). `hasUnsupportedReturnTail` then still reads an unsupported tail from a nonzero `outcomes.no_return` together with a task row that is not unforecastable or a drain hold, has `return_support.tail_unsupported` true, a completion probability below 1, and status `blocked` or `blocked_attempts` above zero. The drain reason names that tail when no earlier reason applies, and never reports `"Beyond the 90-day horizon"` for it. On the Tasks drain card, the default `fetchBacklogForecast()` request carries no arrivals option (`backlogForecastPath` omits the parameter, `parse_options` treats its absence as off, and `Options::canonical` excludes arrivals), and a fresh calculation passes an arrival stream only for arrivals on, so the arrivals-enabled reasons cannot win there: a simulation cut and unknown arrival conflicts need arrivals (the `simulation` cutoff and unknown-conflict logic need the stream). `backlogForecastSummary` returns the `forecastUnavailableInfo` reason first — on this card only missing regression history or unestimated risk — before it classifies the tail, so the card can show that reason while a detectable unsupported return tail goes unnamed; without quantiles, the empty and no-history reasons also come before the tail. On Analytics › Forecast, `forecastDrainReason` runs on adjusted totals only (`totalsNodes` takes the separate empty, zero-global-history and withheld paths) and checks in order: a known p90 returns null, then the schedulable-subset reason, then the p50-only reason, and only then `coverage.no_history` (`Some tasks have no history.`) before the tail/horizon fallback, so a subset or p50-only tail reason wins over the no-history message. `hasHorizonCensoringEvidence` returns false for it. The task status label (`blocked, return tail unsupported`) and `subsetNote` read only the explicit row signal, `task_predictions[].unforecastable`; `subsetNote` names the tail only inside a schedulable subset. Data gaps counts it from `coverage.return_tail_unsupported`. Inside a schedulable subset, `forecastSubsetReason` is the one explanation for the totals tiles, the subset note, the Data gaps sentence and the Tasks drain card: it names every excluded kind from the rows (`N tasks depend on work the drain cannot start`, `N blocked tasks have an unsupported return tail`, `N blocked tasks have no return history`) and, when the subset has no quantiles, says why from the included work only: `the arrivals simulation was cut short` when the scenario carries `simulation_cut`, else `a task that may be blocked outlasts every recorded return wait` when an included row (no `unforecastable` reason) shows the legacy unsupported tail, else `some blocked tasks may not return within the 90-day horizon` when an included row with a supported return wait has a completion probability below 1 under nonzero `outcomes.no_return` (supported draws past the horizon), else `the simulated backlog may not drain within the 90-day horizon` when `hasHorizonCensoringEvidence` holds, else that the forecast did not report why. Data gaps outside an exclusion uses the same missing reason. An excluded blocked task's tail, or `coverage.return_tail_unsupported`, explains the exclusion and is never cited for the other tasks' missing figures. The legacy fallback therefore explains missing subset figures, never the exclusion. Time to drain shows no effective parallelism while it has no quantiles. Cost and Tokens (`forecastMetricReason`) outside a subset they report the coverage, regression follow-up or arrival reason, or `Not enough costed history.` / `Not enough token history.`, even when the tail is present. Horizon wording is reserved for runs where supported draws exceed 90 days.

[ORB-31383] (`MODEL_VERSION` 25; factor revisions unchanged) widens scoring and the residual correction from the newest 60 hourly rows (~60 hours) across the 90-day observation window by loading up to 240 (`SCORED_WINDOW_FORECASTS`) additional current-model rows inside `(now - 90 days, oldest_recent)` that hold each `(task_id, complexity)` pair's earliest not-started forecast (`list_first_not_started_window`), stripping `result_json.snapshot` during that windowed read.

## Shape

### Retained contracts and changed measures

Keep the endpoint, 30-day default history (`lookback_days` 7–180), seeded 1000 iterations, nearest-rank p50/p90, no point estimate for time/cost/tokens, `if_approved`, and explicit missing-metric coverage. Normalize tokens with the versioned pricing used by `GET /api/cost`; USD uses provider cost when available, otherwise cost derived from model pricing; it remains null if any included invocation has neither. Model 27 separates this change in sampling and calibration from prior models.

The default history never empties after a break. When the 30 days hold fewer than 50 completed tasks (`MIN_HISTORY_TASKS`), it reaches back to the 50th newest completion, so the lookback's start is the earlier of the two; `inputs.min_history_tasks` and `inputs.lookback_days` report what was used. `history_tasks` (1–5000) instead selects the newest `N` completed tasks, whatever their age, and cannot be combined with `lookback_days`. The return window extends 90 days before the effective lookback start. Only the default selection is stored and scored, so calibration compares like with like.

V1's sampling unit was a task that reached `done` in the lookback, with all its linked invocations, recoveries and reviews included. It measured the union of invocation intervals, bridging gaps shorter than two hours. V2 keeps that measure only for interpreting old snapshots. New forecasts distinguish **slot work hours**, **queue/return wait hours**, **review completion delay** and total **elapsed hours**. A two-hour gap is no longer a boundary between attempts: durable run lineage and admission/settlement timestamps are. This counts long waits without pretending they occupy a leaf slot.

History membership and scoring use durable status/run events, never mutable `updated_at`. Read the needed history once per snapshot, bounded by the lookback, the return model's additional 90-day observation window below, and the oldest forecast being scored. A done task without invocations remains `history_without_invocations`; missing run lineage/timestamps are separate coverage gaps, never inferred successes. All new probabilistic totals describe work/spend **from forecast time through completion or the 90-day horizon**, whichever comes first.

### Population and dependency decisions

The initial forecast cohort is workspace `backlog`, `in-progress`, `review` and `blocked` tasks. Review and blocked tasks become explicit residual phases rather than disappearing. `someday`, `rejected`, `archived` and `done` are not new work; `proposed` enters only the separate `if_approved` scenario. Coverage denominators include every initial cohort task, including those that cannot be forecast. The approved scenario interleaves proposed work in real dispatch order; it does not append it after backlog.

Build one dependency graph, resolving identifiers through the same registry-global status projection and `TaskReferenceIndex` used by `task_dependencies_ready_with_index` in `crates/orbit-types/src/task/model/task.rs` and `admission/backlog_exclusion/snapshot.rs`. After each simulated transition update that projection and call the shared readiness predicate. Only `done` satisfies a verified edge; review is not approval.

| Dependency outside the scheduled set | Decision |
|---|---|
| `done` | Already satisfied; zero delay and no future spend. |
| `review` | A support node samples remaining review-to-done delay, conditional on elapsed review age, and retains its lock until release. It does not acquire a leaf slot merely because its status is review. If no usable residual history exists, mark the dependent unforecastable. |
| `blocked` | A support node uses the age-conditioned return model below, then its remaining work. A no-return draw leaves its dependents incomplete. A workspace blocked task is already in the initial cohort, so do not add or charge it twice. |
| `someday`, or unapproved `proposed` | No authorized start time: dependent is unforecastable, counted as `dependency_unforecastable`. Proposed dependencies enter normally in `if_approved`. |
| `rejected`, `archived`, missing known-registry ID, dependency cycle | Unsatisfied and unforecastable; count and name the reason. Do not silently drop the edge. |
| Other out-of-workspace backlog/in-progress work | Model only if its remaining-phase history and execution location are available; otherwise unforecastable. Never simulate dispatching remote work on the selected host. |
| Reference the shared index declares unverifiable here | Preserve the drain predicate's permissive treatment; count `unverifiable_dependencies` and disclose it. Do not invent a stricter local rule. |

Shared support nodes are deduplicated. External work delays the workspace cohort and contributes any known lock/resource contention, but its own spend is not charged to workspace totals. Its uncertainty propagates to dependents. An unforecastable initial task makes the full-cohort time/cost/token totals unavailable; a separately labelled `schedulable_subset` may show a partial estimate with numerator and denominator, never masquerading as the full backlog. When regression follow-up is unsupported, the adjusted scenario's subset quantiles are null and that partial estimate remains only on `pre_regression_baseline`.

### One shared admission pass

At t=0 seed actual running phases, claims/reservations and lock holders. Thereafter advance an event heap to the next completion, lock release, return, arrival, footprint deadline, resource-profile minute or head-wait deadline. At each event process simultaneous transitions together, then walk the pending queue in the drain's order. An empty runnable queue does not mean drained while blocked/returning work, dependencies or locks remain. The horizon is 90 days for every scenario, including arrivals off.

Reuse the following rules, rather than implementing forecast-specific copies:

| Decision | Existing authority and v2 use |
|---|---|
| Eligibility and dependencies | `admission/backlog_exclusion/snapshot.rs`: consume its observed, read-only population/exclusion inputs, including complexity, pilot, route, crew, OS/browser and label restrictions. Dynamic dependency/lock exclusions are recomputed on simulated state, not frozen forever. Unsupported static eligibility remains visible in coverage. |
| Dispatch | `owner_dispatch_order` / `DispatchOrder::sort` in `admission/executor_order.rs`, delegating to `census_dispatch_order` in `crates/orbit-store/src/contract/task/coordination/census.rs`. Preserve critical, corrective/expiring, priority, expiry, age and ID rules, plus the configured executor-affinity reach. Freeze census/crew inputs; evaluate known expiry deadlines at simulated time. For a follower use that requester's same census comparator, including declared usage pressure. |
| Lock conflicts | `lock_context_files_for_task`, `active_task_lock_holders` and `task_lock_overlaps` in `crates/orbit-runtime/src/stored/locks/index.rs`. Preserve canonical selectors, directory/symbol overlap, `workflow.unlocked_context_paths` and its docs-only fallback. Parents never inherit child locks. `in-progress` and `review` hold their declared surfaces; `no-diff-expected` neither holds nor waits on task locks, but still waits on dependencies and explicit reservations. |
| Unknown footprint | `footprint_waits`, `whole_tree_holder` and `FootprintWave` in `admission/unknown_footprint.rs`. In a multi-slot automatic drain a real task with no selectors and no `no-diff-expected` tag waits for its pilot until the captured deadline, then runs exclusively if still unknown. Preserve first-waiter tree reservation and the no-diff exception, including which work may coexist. Single-slot and explicitly selected ship exemptions remain the shared rule. Do not invent pilot-produced selectors; absent an observed footprint update, keep the conservative exclusive result. |
| Surface reservations | `reserves_surface`, `MAX_SURFACE_RESERVATIONS` and `withhold_reserved_surfaces` in `admission/surface_reservation.rs`: at most two critical/high tasks blocked **only** by held locks reserve per pass. Only lower-ranked overlapping work is withheld; withheld tasks never reserve in turn; published resumes keep their exemption. Recompute each pass from each task's index in the dispatch-ordered candidate sequence, so a reservation follows census affinity instead of a second pre-census comparison. |
| Slot occupancy | `admission/leaf_occupancy.rs` and the store's `DrainLeafOccupancy`: a wrapper/descendant lineage consumes one slot, and unsettled admissions count once. A task in review can hold a lock after it stops occupying a leaf. Preserve observed occupants at t=0; if already above a reduced N, admit nothing until occupancy drops below N. |
| Resource fit | `admission/gap_fit.rs` and runtime `host/resource/forecast/fit.rs`, detailed below. Fit only candidates that passed every preceding gate. |

Paths beginning `admission/` above are under `crates/orbit-core/src/unit/`.

**Reuse boundary.** Add a narrow `pub(crate)` forecast adapter in the admission module, exposing frozen inputs and pass decisions to `unit/backlog_forecast`. It calls the existing `pub(super)` reservation and footprint helpers inside their current parent boundary; do not widen those helper visibilities or extract another reservation implementation. Where helpers currently expand selectors internally, parameterize their overlap input so the drain supplies live conflict lookups and the simulator supplies precomputed rows; keep the policy conditional bodies shared. Wrap the existing gap-fit logic the same way. This bounded adapter belongs to the admission implementation task; a broader refactor would require separate scope. Collection may read stores; the iteration loop has no store, network, filesystem, clock or mutation calls. Use simulated time explicitly and exercise parity through public admission/forecast boundaries.

### Review-mode cells

The cell becomes **complexity × effective crew pool × actual enforced review mode**, with modes `none`, `before_pr`, `before_landing`, `mixed` and `unknown`. `mixed` means attempts in one delivery used different enforced modes; it is history, not a pending policy choice. After-landing `delivery-code-review` tasks are separate work, not a before-landing mode on their originating delivery.

`InvocationRecord` (`crates/orbit-store/src/contract/invocation.rs`) carries `job_run_id`, `activity_id` and task linkage, but **no review-timing flag**. The accounting fact and `InvocationSpend` projections retain the run/activity IDs without hydrating tool traces. Join those workspace-scoped projections to the run's captured `ReviewAdmission` (`crates/orbit-types/src/workflow/review/admission.rs`) and actual step execution. `agent_review_repair` is used by both the `review` and `landing_review` steps in `crates/orbit-core/assets/jobs/task_pr_pipeline.yaml`; its activity name alone cannot distinguish timing. A linked reviewer invocation plus the captured timing/step evidence classifies the layer actually run. Use verified no-diff/light-delivery exemptions as `none`; absence of an invocation alone proves neither exemption nor no-review. Missing or contradictory joins yield `unknown`, counted in coverage. No new historical flag is assumed.

For pending work resolve current effective review admission with `crates/orbit-core/src/app/review/admission.rs`, including route, host-specific before-landing policy and applicable exemptions. A running task retains its captured admission even if configuration changed. Returns capture the current snapshot policy for a new attempt; prior spend retains its historical mode. Record the assumed mode and source per task.

Use a cell at five samples. If thin, drop crew, then complexity **while preserving mode** (five samples at each step); only then borrow the mode-pooled complexity/crew history with the existing complexity/workspace fallback. Count `review_mode_fallbacks` whenever mode is dropped, and `review_mode_unknown` separately. A mode with zero support must never be presented as a measured reviewed duration; show the fallback. Joint sample rows keep duration, outcome and spend together; missing metric draws use only the same resolved cell/outcome/phase pool. With no usable metric sample the total stays null.

### Outcomes, retries and currently blocked work

Sample **admission episodes**, not only successful deliveries. An episode groups the local auto/gate/PR run chain or one claimed leaf and its exact retry/recovery lineage until its slot is released. Source evidence is `JobRun`/step start and finish times, terminal run outcomes and retry lineage (`crates/orbit-store/src/contract/job_run.rs`), task transition history, and claim settlements. `app/codebase/fact/history.rs` and `fact/block_cause.rs` already distinguish blocks, infrastructure failures, manual actions and review holds; reuse those classifications. A successful handoff to review is a review phase, not done. Do not infer attempts by two-hour invocation gaps or count coordinator wrappers as work.

Include successful, blocked, failed and cancelled episodes admitted in the lookback, even when their tasks never reached done. Record the joint tuple `(outcome, slot_hold_hours, lock_release_delay, review_to_done_delay, tokens, usd)` and the following observed transition. Use the review/complexity/crew fallback chain above for outcome frequencies and conditional tuples. Live episodes are right-censored, counted as such; old invocations with no episode boundary remain unknown rather than being assigned a success. Weight every admitted episode once, not once per child run or invocation.

A blocked/failed/cancelled episode releases its slot at the sampled time. Locks follow the sampled resulting status: blocked releases them; an evidence hold still in progress/review may retain them. Estimate the probability of return within **90 days** and the conditional wait from episode settlement to next admission with a competing-risk cumulative-incidence estimate: return and terminal rejected/archived are competing events, and still-waiting follow-up is right-censored. The return pool includes episodes settled in the effective lookback-length window ending 90 days before the snapshot, plus younger episodes with their observed censoring. Return evidence starts at `lookback_start - RETURN_WINDOW_DAYS`, 90 days before the effective history start; it avoids asking a default 30-day recent-only cohort to prove a 90-day tail. The requested `lookback_days` option is bounded to 7–180 days, but the completion-count floor or `history_tasks` can reach older completions, extending return evidence accordingly without a fixed maximum age. Keep the same review/crew/complexity grouping and disclose this older return cohort separately from recent duration samples. This is an operational probability of “no return within horizon,” not a claim about never returning. Do not count young unreturned tasks as permanent failures. If the risk set runs out before a needed age/horizon, the unsupported tail is unknown and is reported, not filled with zero wait or success. Count support and censoring for each resolved pool.

At a return event requeue with original priority/footprint, current dependency state and snapshot review policy, and sample another episode. Return waits occupy no slot. If no return is drawn, that task and its verified dependents remain incomplete. Rejected/archived outcomes absorb; they consume their already incurred spend and do not satisfy dependencies. No-return tasks prevent a full drain even if the active queue empties.

A currently blocked task starts in the waiting phase, conditional on how long it has already been blocked; its sunk usage is excluded. A review task samples age-conditioned remaining review time/spend and preserves any actual live leaf occupancy. For an in-progress task, condition residual episode duration on elapsed age; subtract only that episode's already recorded usage, floored at zero. Missing elapsed/phase evidence is counted, with the disclosed fallback to an unconditional phase draw; never subtract all earlier attempts from one new attempt. Retry wait and review delay are separately visible from slot work.

Report expected initial tasks not done by the horizon, probability that all initial tasks finish, and probability that the full scenario (including synthetic work) drains. A time-to-drain draw is null when it does not drain; nulls sort after finite values for nearest-rank quantiles. USD/tokens still include all observed/simulated attempts through the horizon, including abandoned work. Missing usage is null, not free. A fixture with more blocking history must reveal additional waits/incompletion, rather than an earlier “drain” caused by dropping failures.

### Resource fit and execution host

N remains the **outer leaf ceiling**: the effective live local drain value (run-control adjustment before submitted value), else live pull drain, else job default (5); `concurrency=1..64` remains a what-if override. Record `concurrency_source`. It does not multiply capacity by the number of census rows.

For the selected drain's **execution host**, capture CPU count, total memory, non-delivery baseline, live deliveries/reservations, effective auto-concurrency mode, `admit_cpu_percent`, `admit_memory_percent`, `head_max_wait_minutes` and `head_stuck_passes`. Load its cached `ProfileSet` through `crates/orbit-runtime/src/host/resource/profile/`: host-local, workspace × work class × complexity, template keys without complexity. Reuse `task_lookup` and `ProfileSet::lookup` including without-complexity, template base-class, heaviest-of-class and heaviest-on-host fallbacks. Profiles use their own count-based window of retained deliveries (the last `profile_window` of each key, or of each key and the task's crew model when that has enough, no age cap) and configured support, independent of the delivery lookback.

In `enforce`, use `GapFit::admits` with simulated `HostLoadForecast`/`ForecastGap::fit` and `add`: per-minute CPU and the shared calibrated memory tail estimate (the profiled deliveries' summed mean plus 2.6 standard deviations, floored by their largest survival-weighted profile p90, with flat memory added afterward), cumulative same-pass reservations, idle-host exception, head starvation protection and stuck-head reporting. No separate CPU/memory arithmetic or fixed “effective slots” multiplier. Rebuild/advance the curve at resource-minute events even if no task finishes then; evaluate head deadlines in simulated time. In `shadow`, record the counterfactual fit but schedule as `off` (shipped: scheduled as `off`, with no counterfactual yet); in `off`, do not constrain by profiles. Missing profiles/host size preserve the real rule's permissive admission and expose `resource_profile_missing`/`host_capacity_unknown`, never claim measured resource fit. Keep sampled slot duration and the profile's native minute shape distinct; no arbitrary stretching to fit the sampled duration. Release a simulated delivery's contribution when it ends; profile tails/uncertainty remain a disclosed approximation.

An owner-local forecast uses the owner's execution data. A live pull/follower drain must use **that follower's** capacity, profiles, baseline and requester ordering, not the owner's resources. Use locally available captured host evidence; never poll a follower inside an iteration. The current executor census carries capability, not CPU/memory profiles. If a fresh follower resource snapshot is unavailable, report `resource_fit.status = unavailable_remote_host` and leave the resource-constrained estimate unavailable (shipped: a pull-drain ceiling reports `pull_drain_not_modelled` and schedules by slots and locks); an explicitly labelled slot/lock-only subset may still be shown. Multi-host pooled scheduling and transporting new remote telemetry are deferred: current records do not supply a consistent cluster resource snapshot. Existing remote claims still contribute known workspace locks and completion waits. This prevents pretending N owner slots describe extra follower capacity.

### Per-task riskiness estimator

Riskiness is its own task API/UI feature, consumed unchanged by the forecast. It estimates the chance that a completed task is later named by at least one `regression_from` relation. It is an observed, windowed probability, not a causal assessment or a replacement for admission. Reuse the shared `CodebaseFacts` and `RegressionFilter` of `app/codebase/`, and the landed-delivery diff rows of `app/codebase/diff_stat.rs`; do not scrape rendered prompt marks or rebuild a competing regression ledger.

Use a 30-day window and a minimum support of 5 (fixed defaults since [ORB-22806] removed the `workflow.regression_risk.*` keys), not the mark threshold/max-files truncation. Each completed task is one denominator observation, and one numerator observation if any regression link names it, however many fixes/files it has. Retain the existing durable done-time/window semantics. Expose support/window and the observation cutoff: recent deliveries have had less time to reveal defects, and unfiled regressions are invisible.

Estimator **2** ([ORB-19361]) fits risk on task size alone. Backtests over eleven weekly folds of Orbit's own history (about 4,550 test tasks, 13.8% regressed) gave AUC 0.64 for estimator 1 (the maximum shrunk per-file rate plus a crew × complexity odds shift, with a Brier score worse than the constant base rate), 0.704 for the declared file count, 0.714 for the diff's file count and 0.737 for lines changed; a crew term added +0.004, within noise, and per-file attribution added nothing over size.

1. **Size.** Before a diff exists (proposed, backlog, in progress) the size is the declared path count: the distinct `file:`/`symbol:` paths and `dir:` directories of `context_files`, canonicalized with the shared codebase anchor rules and each counted once. Module and command selectors carry no path and are reported as `unsupported_selectors`. A task in review or done whose diff resolves is sized by lines changed (insertions plus deletions): a done task's latest landed-delivery row, written once per landing (or by the bounded backfill), or a review task's candidate commit against the base its delivery run started from, diffed once per commit pair per process. A review or done task without a resolvable diff is sized by declared files and says so in `basis_fallback` (`no_resolvable_diff`); so is one whose lines-changed fit is unavailable (`diff_history_insufficient`).
2. **Fit.** Each basis has its own `p = 1 - exp(-exp(a + b·ln(1 + size)))`, with `a` and `b` refitted by maximum likelihood (Fisher scoring with step halving) over the window's done tasks that have a size on that basis, at every model build. Free-slope fits gave the best calibration in the backtest (log loss 0.377 against 0.397 for a fixed slope). When every observation has one size the slope is not identified, and the fit is the intercept alone.
3. **No estimate.** A fit needs at least `min_support` observations, regressed and clean ones, and a finite optimum (a size threshold separating regressed from clean tasks has none). Large coefficients alone are not separation: nearby sizes can need a steep but finite slope, which the mean-centered fit keeps. Without a fit the state is `insufficient_history` and `probability` is null. A task with **no context_files** and no resolvable diff returns `state = no_footprint`; a non-path footprint returns `unsupported_footprint`. No-estimate states never display as “low” or as zero.
4. **Calibration evidence.** Each estimate carries `size_band`: the window's done tasks on the same basis at least this size, how many regressed, and their rate.

Task row: an estimated row shows a percentage, with a `~` marker when some selectors name no path; a row without an estimate has no risk part. Task detail and the estimated row's tooltip: probability, basis and size, size-band evidence, any basis fallback, fit support, window/cutoff and the workspace base rate; no file or crew attribution. The detail's Risk chip shows the same value, or “No estimate” with the reason in its tooltip; only an estimated task shows the collapsible breakdown. Task list/detail APIs expose the same `riskiness` object and estimator version; it is derived, not a persisted task policy field. Batch/cache shared facts for task lists so scores do not introduce per-row history scans or delay task mutations. Hotspot prompt marks kept their own threshold and purpose until [ORB-22806] removed them.

Shipped in [ORB-18690] as estimator version 1, replaced in [ORB-19361] by estimator version **2**, and in [ORB-19376] by estimator version **3**, which keeps finite fits at nearby sizes (`TASK_RISKINESS_ESTIMATOR_VERSION`), in `crates/orbit-core/src/app/codebase/risk.rs`. `app::codebase::task_riskiness_model` reads the windowed regression facts (`scan_regressions`), the landed-delivery diff rows and the review candidates' diffs once, fits both bases, and `TaskRiskinessModel::estimate` scores any number of tasks from that model without another history read. It observes the trailing `RISKINESS_WINDOW_DAYS` (30) and needs `RISKINESS_MIN_SUPPORT` (5) observations to fit; both were `workflow.regression_risk` keys until [ORB-22806] removed prompt marks and fixed them at their defaults. The `riskiness` object carries:

- `estimator_version`, `state` (`estimated`, `no_footprint`, `unsupported_footprint`, `insufficient_history`), `probability` (null without an estimate), and `support_state` (`full`, or `partial` when a declared count omits pathless selectors).
- `basis` (`declared_files` or `diff_lines`), `basis_fallback` (`no_resolvable_diff`, `diff_history_insufficient` or null), `size`, `fit` `{observations, regressed, intercept, slope}` and `size_band` `{tasks, regressed, rate}`; `basis`, `size` and `fit` are present for `estimated` and `insufficient_history`, and `size_band` only for `estimated`.
- `window_days`, `min_support`, `since` and `observed_through` (the scan's time), and `workspace` `{tasks, regressed, base_rate}`.
- `supporting_tasks` and `supporting_regressed` (the fit's observations), `anchors` and `unsupported_selectors`.
- Deprecated for the 30-day compatibility window and constant since version 2: `unadjusted_probability`, `crew`, `complexity` and `adjustment` (null), `uncovered_anchors` (0) and `driving_files` (empty).

The dashboard's `GET /api/tasks`, `GET /api/tasks/all` and `GET /api/tasks/:id` attach the same object. They share one model per runtime, cached for five minutes and served stale (up to a day) while one background refresh replaces it, so only the first read after start waits for the scan. A failed scan serves `{estimator_version, state: "unavailable", probability: null}` instead of failing the task read. The forecast's [ORB-18691] work consumes `TaskRiskinessModel` directly: `probability` unchanged, and, for a task without one, the forecast-only crew × complexity or workspace prior (`forecast_regression_prior`), which estimator 2 leaves as it was.

### Regression follow-up work

After a simulated initial task reaches done, draw Bernoulli(p) using its riskiness probability. For a task with no estimate, use the supported crew/complexity regression base rate, else workspace p0 (same minimum support), **only as a forecast prior**, count `risk_prior_fallbacks`, and leave the task UI estimate null. With no supported prior mark regression-adjusted totals unavailable (`risk_unestimated`); a labelled pre-regression baseline may remain. Never assume no footprint means no rework.

On a regression draw, sample a joint follow-up bundle from historical distinct fix tasks carrying `regression_from`: detection lag from original done to fix filing (non-negative), multiplicity of fixes per originating task, fix complexity/crew/review mode, phase/outcome samples, footprint and hours/tokens/USD. Count a fix with several culprit links only once per scenario; known initial fix tasks/relations suppress a second synthetic copy of that same observed work. Prefer matching complexity/crew, then all regression fixes at five samples; below five mark the regression history thin, and with none leave adjusted totals unavailable rather than borrowing ordinary feature work at zero cost.

Queue each synthetic fix at its sampled detection/filing time, after its origin completes, using the donor's corrective priority/tags and latent footprint through the same admission pass. These are forecast-only tasks. For initial task j, expected added work is `p_j * E(bundle slot hours/tokens/USD)`; the simulation draws whole bundles, not deterministic mean delays. Response `regression_rework` reports expected follow-up count, hours and cost/token quantiles separately and includes them in scenario totals. Unknown bundle costs propagate null. A detection lag beyond 90 days is outside the bounded spend forecast and counted, not charged early.

Model one generation of new regressions in v2; do not recursively spawn fixes of synthetic fixes. This explicit deferral bounds cost and avoids unstable branching estimates from sparse history. Real initial tasks that happen to be fixes still receive their normal risk estimate. Report the generation limit with the rework figures.

### Arrivals without invented whole-tree locks

Default remains **no exogenous arrivals**. Always show seven-day filing and done rates, filings split into auto-task, sweep and other. `arrivals=on` generates Poisson filings at the measured rate until the scenario first drains, subject to the 90-day horizon and the [cost bounds](#cost-bounds-and-optional-surface-isolation): filings are drawn in growing batches, so a run that drains early never generates what it would not consume. Regression follow-ups already scheduled by the model are future work: a gap before their detection is not a final drain. Exclude explicitly modelled regression-fix filings from the exogenous rate to avoid counting them twice; report gross and adjusted rates.

An arrival has no known future selectors. Sample its source class and a **latent historical footprint donor**, jointly with work class/complexity/crew, from filings with recorded footprints; precompute each donor's conflict row against initial tasks and other donors with the real lock predicates. This bootstraps the empirical conflict rate and correlated surfaces, rather than assigning every arrival a literal whole-tree lock. No fabricated selectors are persisted. Choose donors with at least five samples per source class, else the workspace donor pool; report the fallback. If no usable footprint donors exist, the arrivals scenario's admission estimate is unavailable and counted as `arrival_conflict_unknown`; do not treat arrivals as conflict-free. Preserve observed no-diff frequency as a separate donor class.

Apply real unknown-footprint exclusivity to **known initial tasks**; synthetic arrivals use the disclosed historical conflict model instead of pretending their missing future metadata is an actual no-footprint admission decision. Regression fixes likewise use their historical fix-footprint donors. Real no-footprint work's pilot/exclusive delays are represented in its episode history, not imposed on every synthetic filing. Duration, outcome and metrics come from the donor's resolved review/complexity/crew pool. Arrival missing tokens/USD continue to propagate null independently; `assumptions.arrival_missing_metrics = "propagate_null"` remains.

`coverage` and `proposed_coverage` count initial tasks only. Retain `arrivals.coverage.deliveries`, `missing_tokens` and `missing_usd` as history-pool counts, including when arrivals are off; add conflict-donor support and fallback separately. Per-complexity rows describe initial tasks only, with synthetic arrivals/rework broken out alongside totals.

### Additive response contract

Retain existing fields and document changed semantics with the new model version. In particular, retain the existing `forecast.tasks` count and `calibration` object; update `assumptions.excluded_statuses` to match the new cohort. Add the following to both base and approved scenarios where applicable (`forecast.*` has an `if_approved.*` counterpart); expose unsupported states explicitly instead of emitting a zero estimate.

| Field | Meaning |
|---|---|
| `inputs.admission_factors`, `inputs.execution_host`, `inputs.capacity_as_of` | Enabled factor revisions, stable execution location and evidence age/source. Retain `concurrency_source` and `auto_concurrency_mode`. |
| `inputs.correction`, `timing.correction_ms` | The residual correction in use: half-life, window, minimum n, clamp, and each cohort's terms, weight, distinct-task count and whether it was applied. `correction_ms` is the fit. Cohorts below the minimum stay in the payload and leave draws unchanged. |
| `inputs.resource_fit` | Applied/shadow/off/unavailable status, thresholds, profile support/fallbacks, host capacity source; no claim of enforce fit with unknown host data. |
| `forecast.effective_parallelism` | p50/p90 of integrated occupied leaf slots divided by elapsed simulated scenario time (to drain or horizon). At most N except explicitly recorded initial oversubscription; zero for no work. It is not a new admission setting. |
| `forecast.critical_path_hours` | p50/p90 of longest path duration, including sampled return/review waits, ordinary arrival timestamps and the detection lag before each regression follow-up is filed (origin done to fix created), ignoring contention between independent paths. A lower bound on elapsed drain time, null for an unresolved path. Not a pure dependency chain: with a long lag the path is set by regression detection, not by the backlog's work. |
| `forecast.critical_path_without_filing_hours` | p50/p90 of the longest path with every regression-origin follow-up treated as filed the moment its origin finishes, while keeping ordinary arrival timestamps. Removing regression-origin filing lag can change which chain is longest, so `critical_path_hours` less this describes the change in the longest-path estimate rather than measuring lag on the original longest path. Additive; `MODEL_VERSION` is unchanged, and a stored response from before it omits the field. Totals (`time_to_drain_hours`, `critical_path_hours`) still include filing time and are not replaced by a baseline. |
| `forecast.wait_hours` | p50/p90 by dependency, lock, footprint, reservation, resource, return and review reason, plus `regression_detection`: the summed detection lag of the regression follow-ups filed within the horizon (task-hours, not a gate; exogenous arrivals excluded). The `regression_detection` quantiles are null when adjusted totals are withheld for unsupported regression inputs or a simulation cut, including in `pre_regression_baseline`; a supported draw with no filed follow-up reports zero. A draw cut by the regression-generation bound without arrivals contributes no schedule sample for critical path, parallelism, return waits or filing lag. Attribute overlapping gate waits once using admission's first failing gate; distinguish summed task waits from elapsed wall time. |
| `forecast.completion_probability`, `forecast.drain_probability`, `forecast.not_expected_to_drain` | Initial-cohort completion probability, full-scenario drain probability, and expected initial incomplete count at 90 days; include horizon and censored/unsupported counts. |
| `forecast.task_predictions[].predicted_start_hours`, `forecast.task_predictions[].predicted_start_rank` | p50/p90 first-start delay and ordinal in simulated dispatches, with p(started by horizon); simultaneous starts break ties by shared dispatch order. Running tasks start at 0/rank 0; tasks that never start contribute null mass. |
| `forecast.task_predictions[].completion_probability`, `forecast.task_predictions[].basis`, `forecast.task_predictions[].complexity`, `forecast.task_predictions[].riskiness` | Per-task outcome probability; the complexity bucket it samples under; duration/review/outcome/profile support and fallbacks; the shared riskiness object. Internal task identifiers remain API linkage, never display copy. |
| `forecast.regression_rework` | Expected new follow-ups, work/cost/token quantiles, generation limit, detection-outside-horizon count and prior/bundle support. |
| `coverage`, `proposed_coverage` additions | `dependency_unforecastable`, `unverifiable_dependencies`, `review_mode_fallbacks`, `review_mode_unknown`, outcome/censoring/return-tail gaps, profile/host gaps, `risk_prior_fallbacks`, `risk_unestimated` and arrival conflict gaps. Retain v1 coverage keys and their definitions. |
| `calibration.by_model_version`, `calibration.by_factor_revision` | Coverage/calibration with actual sample counts for comparable versions and factor configurations; never one blended v1/v2 accuracy percentage. |

A null time quantile can mean a non-draining tail, absent history or unavailable inputs: show the explicit reason and completion probability beside it. Probabilities and expected incomplete counts are themselves null when required evidence is unsupported; missing evidence is not a sampled failure. Do not render any as “0 hours.” Expected counts/probabilities are allowed point statistics; duration and spend remain quantiles.

### Storage, version policy and scoring

Retain `backlog_forecasts` (introduced by store migration v62) behind `BacklogForecastRepository` (`Snapshot::backlog_forecast()` / `Tx::backlog_forecast()`). Store canonical snapshots only: default lookback, no concurrency override, exogenous arrivals off, selected live execution-host evidence. Non-canonical reads, empty cohorts or absent history do not write. Owner sweep-clock forecast runs and canonical reads share the immediate transaction's at-most-one-row/workspace/60-minutes check. Check the latest row before submitting a run and again before loading history/simulating in it. A write failure only logs; follower scheduled replicas never write owner snapshots. Rework is part of the new canonical model, not an exogenous-arrivals toggle.

Persist the additive response inputs and per-task predictions: snapshot status/dependencies/footprint hash, phase/review basis, start distributions, completion probabilities, riskiness estimator version and expected synthetic work. Store the factor manifest alongside numeric `model_version`; old rows lacking these fields remain readable under their original measure. Do not rewrite old predictions with today's risk, policy or task metadata.

**Bump once per landed forecast factor**, in integration order: (1) dependencies/locks/footprint/reservations/dispatch, (2) review-mode cells, (3) outcome/return phases, (4) resource fit, (5) regression rework. The standalone task-riskiness feature versions its estimator independently; when consumed or recalibrated in forecasts it also bumps `model_version`. Record each factor's own revision in `inputs.admission_factors` so reordered implementations remain identifiable. Further changes to sampling, fallback, timing, risk priors or quantile/scoring meaning require another bump, including bug fixes that alter predictions. Model 15 is that bump for the residual correction. Model 16 [ORB-20728] recounts it by distinct task, one residual from the latest eligible forecast, so repeated snapshots cannot satisfy the minimum. Model 17 [ORB-20729] applies it to the full-script total and distributes it over the steps. Model 18 [ORB-21949] fits it on the first not-started forecast per task and withholds a cohort that lowers held-out p90 coverage. Model 20 [ORB-25278] shifts by the fitted p50 adjustment only and withholds a cohort whose held-out p50 error worsens. Model 21 [ORB-25806] is regression rework factor revision 3: in-origin defect records and bounded fix-history gaps (see the Support policy under [Shipped so far](#shipped-so-far)); as a bump it starts the residual correction uncorrected. Model 22 fits the upper-tail adjustment at a finite-sample rank and applies it using each task's own draw quantiles. Model 23 [ORB-26752] makes the weighted quantile accept a cumulative weight within a relative tolerance of its target, so equal residuals at the finite-sample rank select that rank rather than the next. Model 24 [ORB-28343] falls back along the return-basis chain when a blocked task's count-selected return pool has an unsupported tail at its elapsed age, and marks a blocked task whose tail remains unsupported across every basis as `unforecastable: "return_tail_unsupported"` with `schedulable_subset`. Model 25 [ORB-31383] loads current-model first-not-started forecasts across the 90-day observation window (up to 240 rows before the newest 60) instead of truncating scoring and correction memory to the newest 60 hourly snapshots. Model 26 [ORB-35104] revises the held-out p50 gate so a cohort whose correction strictly improves both signed median log bias and p50 coverage is applied when median absolute log error rises by at most `p50_abs_error_tolerance` (0.06) or mean p50 pinball loss does not worsen, while continuing to withhold cohorts that degrade error without improving calibration. Model 27 [ORB-42716] samples provider cost when a forecast run has it and otherwise derived cost, keeping unknown costs unknown; its changed predictions and calibration start a separate cohort. Model 28 [ORB-45798] is admission factor revision **3**: a surface reservation follows each task's census dispatch rank, which can change predicted start times and reservation waits, so model 27 rows stay readable as history and stay out of current-model calibration and the residual correction. None of these adds an admission factor. Display-only changes do not. Never reuse a version for different enabled factors. Sequential hourly snapshots allow factor effects to be compared with support/changed-workload caveats, not claimed as causal ablations.

Keep the newest-60-snapshot read (`SCORED_FORECASTS`) for v1 scoring and recent v2 provisional diagnostics. For current-model task-level calibration and the residual correction across the 90-day window (beyond the ~60 hours that 60 hourly snapshots span), also load up to 240 (`SCORED_WINDOW_FORECASTS`) current-model rows inside `(now - 90 days, oldest_recent)` that hold each `(task_id, complexity)` pair's earliest not-started forecast (`in_progress` not `true`), ordered newest first with `result_json.snapshot` stripped. Its effective memory is therefore the 90-day window up to 240 distinct pre-recent first-not-started snapshots (and the newest 240 beyond that). For v2 horizon metrics also read up to the newest 60 mature snapshots per model version, with `forecast_at` at least 90 days old; otherwise hourly snapshots would age out of a 60-row window before they were ever scoreable. Cache these bounded maturity reads and report their window/counts. Partition calibration by model version/factor manifest and execution-host/mode. Keep v1 scoring unchanged: invocation-union hours and its original exclusions. For v2:

- Per-task work/spend uses post-forecast episode/invocation usage, including failed/abandoned attempts. Score predicted first start/rank from durable admission timestamps, and completion probability as a binary outcome at the 90-day cutoff (Brier score plus observed frequency by probability band). Still-pending young cohorts are censored, not misses or successes.
- A full drain requires every initial task and attributable synthetic follow-up counterpart to finish. A blocked task is pending; rejected/archived is an absorbing incomplete outcome. Do not call an empty active queue settled/done. Time-to-drain calibration uses completed, fully covered cohorts and also reports non-drain rate at the horizon, so successful cohorts alone cannot conceal survivorship.
- Match actual follow-ups by `regression_from` to the snapshot's initial task set and sampled generation policy; score aggregate rework count/hours/cost, not fictional synthetic IDs. Include follow-ups filed after the original backlog first went empty. Rework-inclusive drain/spend calibration stays provisional until the 90-day observation cutoff, even if initial work finished early. Do not add a real initial fix twice. Exogenous-arrivals scenarios are not stored/scored canonically.
- **Baseline calibration.** [ORB-21950] scores the pre-regression baseline independently while adjusted totals are withheld. `calibration.forecast_level.adjusted` names the existing whole-forecast hit rates for drain time, tokens and USD; the direct metric fields remain aliases for those adjusted rates. `calibration.forecast_level.pre_regression_baseline` independently scores the stored baseline quantiles for the same metrics, each with its own `n`, `under_p50`, `under_p90` and `without_p90`. Both compare against the same observed outcome, including regression follow-ups within the 90-day window: baseline accuracy measures the prediction actually shown when adjusted totals are withheld, including the effect of omitted regression work. The dashboard labels both populations and shows their counts and rates. No baseline is substituted for an adjusted prediction, no baseline is fabricated for older rows that lack one, and a baseline metric whose p50 is missing is left unscored: that sample is absent from its `n`, and its rates are null at `n=0`. A missing baseline p90 is not a miss: the sample counts in `n`, `under_p50` and `without_p90` and sits outside `under_p90`, as on the adjusted series (see **p50-only scoring**). [ORB-25806] labels the two series: `forecast_level.series` lists each `key` with what it `scores`. Each `calibration.forecasts[]` entry also carries its stored `pre_regression_baseline` quantiles and `scorable_series`, the series whose quantiles it carries. A withheld snapshot therefore shows that it matures into the baseline series rather than the adjusted one. Settlement, non-drain handling, exclusions and model-version partitions are unchanged; initial completion does not settle a forecast early because later regression filings still count.
- **Schedulable-subset calibration and unscorable snapshots.** [ORB-39088] adds `schedulable_subset` and `pre_regression_baseline_schedulable_subset` to `forecast_level.series`, `forecast_level`, and each `calibration.forecasts[]` row (keeping `MODEL_VERSION` at 26 because stored `tasks_json` already records each task's `unforecastable` marker and `result_json` already stores the subset quantiles). Both series score strictly over the subset tasks whose stored `unforecastable` marker is null (validated against any stored `tasks`/`of` counts, refusing to score if markers are absent or mismatched), so unforecastable tasks are never counted as drained and their exclusions do not invalidate the subset. Regression-adjusted subset totals are never filled with baseline values; `pre_regression_baseline_schedulable_subset` scores the baseline subset quantiles independently against the same observed subset outcome, including filed `regression_from` fixes targeting the subset's drain tasks. Model 9+ subset forecasts settle at the same 90-day observation cutoff (`subset_settled`, `subset_not_drained`, `scored_subset`, `subset_actual`, and `residual.schedulable_subset_time_to_drain_hours`). Earlier models settle when the subset has nothing pending and at least one done or abandoned task. When a snapshot carries no scorable series at all (`scorable_series` empty), scoring records `unscorable_reason` (`simulation_cut`, `arrival_conflict_unknown`, `no_tasks`, `all_tasks_unforecastable`, `regression_history_missing`, `risk_unestimated`, `simulation_truncated`, `not_drained_within_horizon`, `no_schedulable_quantiles`, or `no_quantiles_stored`), counts it under `unscorable_forecasts` and `unscorable_reasons` on `calibration` and `forecast_level`, clears `provisional`/`observation_cutoff` and excludes it from `mature_forecasts` so no unscorable snapshot is reported as merely awaiting settlement. A numeric subset p50 makes its series scorable only when the recorded cohort validates: the unmarked tasks must form a strict, non-empty subset whose counts match stored `tasks`/`of`. A stored subset p50 on a cohort that fails validation (for example `tasks: 2, of: 2`, where the subset is the whole backlog) is not scored, so the snapshot can still carry `no_schedulable_quantiles`. That reason therefore names a subset with neither quantile, or with a p50 on a cohort that fails validation. A validated cohort with a p50 and no p90 is scorable (see **p50-only scoring**). The Accuracy tab shows the subset scored count, plots subset drain residuals, names the reason instead of promising 90-day settlement when no stored snapshot carries whole-backlog drain quantiles, and shows `unscorable: <reason>` in Stored forecasts.
- **p50-only scoring.** [ORB-40494] scores each quantile a forecast has. A p90 is null when it lies beyond the 90-day horizon, which is common for a schedulable subset holding blocked tasks that may not return. A numeric p50 alone makes a series scorable. Every hit-rate object (`task_level`, the `forecast_level` series, `regression_rework`) carries `n`, `under_p50`, `under_p90` and `without_p90`: `n` and `under_p50` count every scored sample, `without_p90` counts those with no p90, and `under_p90` is the share of the other `n - without_p90`, null when there are none. A missing p90 is neither a hit nor a miss, and no baseline quantile fills it. Scoring applies this to stored rows of every model version without rewriting them. Settlement is unchanged, and no whole or subset result is reported before it; per-task hits still accrue as tasks finish, now including p50-only tasks. A subset task still open past the p50 is a certain miss, but a drain inside the p50 can be undone by a regression fix filed later, so an early tally would either hold misses without their hits or hold hits that can still flip. Young rows stay `provisional` and outside the hit rates. A cohort that has not drained at the cutoff has no drain actual, so it is left out of the drain-time rates and counted in `not_drained` or `subset_not_drained`; read the rates beside those counts. The Accuracy tab counts a snapshot as scorable for a series only when the row's `scorable_series` lists it, although the row keeps a rejected series' quantiles for history, and shows how many snapshots of each tabled series have a drain p50 only. [ORB-40565] documents the baseline and subset validity rules this paragraph relies on, and [ORB-40566] keeps invalid p50-only subsets out of the Accuracy tab's scorable counts.
- **Missing usage.** `calibration.excluded` and each forecast row's `excluded` retain the numeric `no_delivery` count for done tasks with no measured post-forecast invocations. `no_delivery_reasons` partitions that count once per task per stored forecast:
  - `resident` is a task tagged `resident`. Resident work stays in every stored cohort that included it.
  - `follower_claim` is a completion whose finishing attempt began with a durable `pulled_by` event. An earlier claim that ended before that attempt supplies no evidence about how the task finished.
  - `resolved_outside_drain` is a finish from blocked or another non-running state, or an explicit external merge, forced completion or recorded interactive start without a finishing follower claim.
  - `unknown` covers cases with insufficient evidence to place the completion.

  The 90-day observation cutoff and initial population remain the basis of whole-forecast scoring. A durable done time can establish the observed drain time, including when a blocked task resolves. Work hours, tokens and cost require measured usage. Claim reasoning effort records a provider setting and supplies none of those actuals. A task with no measured usage contributes no task-level hits or residuals. Any initial-task exclusion withholds the whole score and drain residual for both the adjusted and baseline series, even when the observed drain time is available. The Accuracy tab shows the causes for each forecast and across stored forecasts. Older cached responses with only `no_delivery` show that count as unknown until a live score is read.
- Validate critical-path and effective-parallelism diagnostics only when evidence from admission, phase, and lock release suffices; otherwise count `unscorable_schedule`. Attribute observed first-gate waits only when the admission records support them; do not manufacture them from invocation gaps.
- Report p50/p90 coverage fractions and sample counts for each measure. Exclude deleted/re-scoped tasks with explicit reasons, including material dependency/footprint/complexity changes; missing actual metrics are unscorable. A genuine blocked or rejected outcome is **not** a metadata exclusion. If any initial task is excluded, no whole-cohort time/cost accuracy claim is made. Durable done time (legacy last-invocation-end fallback flagged separately) remains the completion source, never `updated_at`.

### Cost bounds and optional-surface isolation

Collect task/registry/history/run/review/resource/regression facts once, cache by their revisions and host evidence timestamp, and materialize compact sampling pools. Precompute canonical lock surfaces and pairwise conflicts (O(T²) bits for T initial/support tasks, with indexed donor rows); build dependency adjacency/indegrees once. A 200-task matrix needs about 5 KiB of bits. Reservations and occupancy consume these precomputed relationships through the shared adapter, not repeated selector expansion. Reuse deterministic seeds keyed by model/factor/input fingerprint; iteration order, clocks and mutable live reads cannot change a fixed snapshot's result.

Each of 1000 iterations is an event-driven pass over compact data, without polling or full task rescans for every simulated minute: resource checks schedule only relevant minute/deadline events. Bound each iteration to 10,000 generated nodes and 100,000 events plus the 90-day horizon; a limit hit counts `simulation_truncated`, with affected drain-time and spend draws unavailable, never a plausible partial total. Cache donor conflict rows lazily within the snapshot, not per iteration. Record preparation/simulation timing and peak memory for a representative 200-task backlog at 1000 iterations; implementation target is p95 under 1 second on the recorded host, without synthetic host load. Record larger-backlog limits honestly before raising bounds.

A scenario with arrivals (`arrivals=on`, a measured rate above zero and at least one donor) has stricter bounds, because the dashboard abandons a read at 30 seconds and a blocking computation keeps running after its client disconnects. Other forecasts are unaffected: they read no clock and draw the same numbers.

- **Generation.** A run still undrained when its filings reach the 10,000-node limit is cut. Reaching the limit is not itself a cut: a run that drains on the filings already drawn is complete. Drains need a moment with nothing running, so at high offered load (300 one-hour filings a day is about 12.5 tasks running on average) no run drains before the limit, and a cut is the expected answer.
- **Compute.** The simulation stops at 20 seconds of wall time from the start of the forecast (`ARRIVALS_COMPUTE_BUDGET`), checked between runs, between batches and every 256 events. Only whether a scenario is cut can depend on the clock; a complete result stays a function of its snapshot.
- **Response.** The first cut stops that scenario. It adds `simulation_cut` with `reason` (`generated_limit`, `event_limit` or `compute_budget`), `iterations`, `iterations_completed`, `generated_limit` and `compute_budget_seconds`, and sets `unavailable.simulation_cut`. Every figure drawn from its runs is withheld as null, whichever bound fired and however many runs had finished, since they are not a sample of all of them, and it has no `pre_regression_baseline`. A scenario that was not cut omits both fields. Arrival scenarios are never stored, so `MODEL_VERSION` is unchanged.

Forecast work stays on the blocking compute path, outside task commit-boundary/admission locks. The Tasks drain card loads the optional forecast independently after primary controls/data; no awaiting it in the shared refresh barrier, no retry loop on the controls path. Cache/coalesce identical reads, ignore stale responses after workspace/navigation changes, and leave one muted unavailable line on failure. Riskiness uses a shared facts cache, not per-row scans. Public-boundary verification of optional forecast latency/failure and existing task callers is required in the implementation; this doc-only scope adds no speculative source-text tests.

### Configuration and surfaces

No new admission settings. `lookback_days`, `concurrency` and `arrivals=on` retain their query meanings; `history_tasks` selects a count of completions instead of `lookback_days`. Resource and review policy come from the selected drain snapshot; risk uses the existing window/support settings plus a versioned estimator. All assumptions, fallbacks, horizon and host identity are returned.

- `GET /api/diagnostics/backlog_forecast?workspace=…[&lookback_days=…|&history_tasks=…][&concurrency=…][&arrivals=on][&refresh=1]`: existing read-only service apart from throttled snapshot writes. The canonical query serves the newest fresh stored snapshot; `refresh=1` computes live ([stored read path](#shipped-so-far)).
- Analytics › Forecast: a history selector (default 30 days with the 50-completion floor, last 200, last 500, 90 days) naming the completions and their start beside the figures; existing time/USD/token tiles, complexity table, arrival and coverage/calibration panels; add effective parallelism, critical path, waits, completion/non-drain probability, rework and version/host labels. Per-task schedule details expose predicted start range/order with support, rather than a deterministic promise.
- Tasks drain card: retain the p50–p90 line and whole-dollar cost when known, tooltip counts/cost (cents below $100)/tokens and link to Analytics › Forecast [ORB-18533]. A failed/unavailable forecast leaves primary controls usable. With v2 incomplete/unknown totals, explain the reason instead of presenting a partial backlog as drained; [ORB-19963] shipped that explanation (the actual unavailable reason, plus a labelled pre-regression baseline) in Analytics › Forecast and the drain-card link.
- Task rows/detail and their APIs: the shared `riskiness` object and support tooltip described above. Implementers update [user interface](../user-interface/2_design.md) with their shipped UI and capture screenshots then; this scope changes no rendered view. Shipped in the user interface design's Tasks section.

## Concerns and honest limitations

- **Snapshot fidelity.** Known dependencies, lock semantics and enforce-mode resource fit replace v1's independence/always-N assumptions. New pilots, selector widening, changed policy, capacity/baseline drift and unrecorded external contention can still invalidate a snapshot. No claim of perfect real-time drain prediction follows from sharing predicates.
- **Correlated incidents.** Gates impose dependency/lock/resource correlations, and joint episode/donor draws preserve measured associations. Draws between otherwise independent tasks still miss a shared provider outage or flaky-CI week; p90 can understate that tail.
- **Incomplete evidence.** Failed attempts and long returns are included where lineage exists. Right-censored return tails, missing host evidence and unknown review modes remain visible gaps, not recovered facts. Resource profiles themselves omit resumed/retried/live deliveries; report that limitation rather than interpreting their means as hard bounds.
- **Risk support.** Regression reporting is delayed/incomplete. The size-based riskiness fit (estimator 3, `TASK_RISKINESS_ESTIMATOR_VERSION` 3) is an observed windowed probability from declared or diffed size alone, with no per-file maximum or crew/complexity adjustment; it is not a calibrated causal model. Broad/unsupported footprints and thin fix history weaken or remove the estimate; one generation omits later rework.
- **Arrivals.** Poisson filings and historical latent footprints approximate future work. Unsupported conflict history makes the scenario unavailable; it does not justify serializing every arrival or assuming none conflict.
- **Clock and scoring availability.** A stopped/exhausted owner sweep clock delays hourly samples; canonical reads can fill a free slot. Version-separated calibration and 90-day outcomes need enough settled evidence. Sparse version cohorts cannot establish which factor improved accuracy.
- **Done-task survivorship.** The residual correction trains only on tasks that reached done after the forecast that predicted them. Censored, rejected and still-running work is not a residual, so a cohort that finishes only its easier tasks can look less biased than the work still open.

## Phasing

V1 forecast/storage/scoring shipped in [ORB-18385]; the Tasks card shipped in [ORB-18533]. V2 lands as separately versioned factors, keeping absent factors explicit until their implementation ships. The scope itself does not implement or claim measured parity, risk calibration or latency results.

## Open questions

No unanswered v2 scope decisions. Cluster telemetry/scheduling, shared reviewer/CI queues and recursive rework are explicitly deferred above because present host evidence and sample support do not justify them. Arrival source classes now use class-conditioned donors with a counted workspace fallback, resolving v1's arrival-class question.

## Tasks

The implementation tasks below implement this scope. Scheduling tasks sharing the model/service lock footprint serialize; riskiness can proceed separately. Each updates this doc to identify the behavior it actually shipped.

| Task | Deliverable |
|---|---|
| [ORB-18686] | Shipped: event-driven dependency/lock/footprint/reservation admission, shared adapter/order, dependency coverage, parallelism/critical path/start predictions, versioned scoring and latency evidence. |
| [ORB-18687] | Shipped: invocation/run-derived review-mode cells, pending/captured policy resolution, provenance and counted fallbacks (model 4, factor 1). |
| [ORB-18688] | Shipped: status-history episode outcomes, censored age-conditioned blocked returns, incomplete probabilities and abandoned-aware scoring (model 5, factor 1). Review residual phases not shipped. |
| [ORB-18689] | Shipped: this host's profile/capacity/baseline inputs and shared gap fit where the drain enforces it, mode/host status, profile coverage and resource waits (model 6, factor 1). Shadow counterfactual, follower capacity and remote telemetry transport not shipped. |
| [ORB-18690] | Shipped: reusable per-task riskiness estimator (version 1) and task API/list/detail UI, with support and no-estimate states. |
| [ORB-19215] | Shipped: holds scheduled tasks until `not_before` in the forecast (model 11). |
| [ORB-19361] | Shipped: riskiness estimator 2, a size-based fit on declared files or lines changed with size-band evidence (model 12). |
| [ORB-19376] | Shipped: riskiness estimator 3 keeps finite fits at nearby sizes (centered covariate, threshold separation check), so they estimate instead of falling back (model 13). |
| [ORB-18691] | Shipped: risk-driven regression bundles, donor admission/arrivals, expected rework, and 90-day mature aggregate scoring (model 9, factor 1); also depends on [ORB-18690]. |
| [ORB-19961] | Shipped: legacy fix footprints recovered from durable history, classified fix-history gaps and exclusions, and support scoped to the sampled pool (model 14, regression rework factor 2). |
| [ORB-20673] | Shipped: per-metric, per-complexity residual correction on simulated draws, with a 14-day half-life, a 90-day window, a minimum of 8 residuals, and uncorrected fallback below that (model 15). |
| [ORB-20728] | Shipped: the residual correction keeps one residual per distinct task (the latest eligible forecast), so `n` and weight count independent tasks and a repeated snapshot cannot meet the minimum of 8 (model 16). |
| [ORB-20729] | Shipped: the residual correction is applied to the full-script total and distributed over its steps, matching the full-task totals it is trained on (model 17). |
| [ORB-21949] | Shipped: the correction and task-level calibration read one forecast per task (the first taken before work started), calibration reports per-complexity hit rates, and a cohort whose leave-one-out p90 coverage falls below the base and 90% is withheld (model 18). |
| [ORB-21950] | Shipped: scores the pre-regression baseline calibration independently while adjusted totals are withheld. |
| [ORB-22806] | Shipped: removes the regression-risk prompt marks and the `workflow.regression_risk.*` keys, fixing riskiness at a 30-day window and minimum support of 5. |
| [ORB-25278] | Shipped: the residual correction shifts each draw by the fitted p50 alone, with no cohort-centre stretch, and checks that p50 on held-out tasks (model 20). |
| [ORB-25806] | Shipped: in-origin defect-record fixes recovered from the origin's measured delivery, adjusted totals reported over a disclosed `bounded_gap` of at most 10% of a pool's fix observations, and labeled calibration series (model 21, regression rework factor 3). |
| [ORB-25886] | Shipped: aligns the response contract's regression qualifiers with the model 21 bounded-gap rule. |
| [ORB-26736] | Shipped: the residual correction can widen each task's own p50–p90 range, with both holdout checks still required (model 22). |
| [ORB-26752] | Shipped: the weighted quantile's cumulative-weight tolerance is relative to the total, so equal residuals at the finite-sample upper rank select that rank, not the next (model 23). |
| [ORB-28343] | Shipped: blocked tasks whose selected return pool has an unsupported tail at their elapsed age fall back along the return-basis chain; if no pool supports that age, the task is `unforecastable: "return_tail_unsupported"` with `schedulable_subset`, and the dashboard names the unsupported return tail instead of horizon censoring (model 24). |
| [ORB-31383] | Shipped: scoring and the residual correction load up to 240 additional current-model rows inside the 90-day window holding each task's earliest not-started forecast before the newest 60 rows (model 25). |
| [ORB-35104] | Shipped: revised held-out p50 gate applies bias- and coverage-improving corrections within `p50_abs_error_tolerance` (0.06) or with non-worsening p50 pinball loss, reports pinball loss in `inputs.correction.cohorts[].holdout`, and keeps degrading cohorts withheld (model 26). |
| [ORB-39088] | Shipped: additive `schedulable_subset` and `pre_regression_baseline_schedulable_subset` calibration series scored over only the subset's own tasks (90-day cutoff for model 9+), explicit `unscorable_forecasts`/`unscorable_reasons` and row-level `unscorable_reason` without provisional settlement, and Accuracy tab messaging that names why whole-backlog drain time cannot settle instead of promising 90 days (model stays 26). |
| [ORB-40494] | Shipped: a numeric p50 alone makes a series scorable, a missing p90 counts as neither hit nor miss, and stored rows of every model version are scored without rewriting (model stays 26). |
| [ORB-42716] | Shipped: forecast runs sample provider cost and fall back to `derived_cost_usd` when it is absent, keeping unknown costs unknown; changed predictions and calibration start a separate cohort (model 27). |
| [ORB-45798] | Shipped: surface reservations follow each task's census dispatch rank; stored forecasts start a separate cohort (model 28, admission factor 3). |

## Task References

- [ORB-18385] — shipped the original forecast, hourly storage and scoring.
- [ORB-18533] — added the optional forecast line to the Tasks drain card.
- [ORB-18686] — implements dependencies, locks, dispatch and schedule diagnostics.
- [ORB-18687] — implements review-mode sampling.
- [ORB-18688] — implements blocked/failed/retry outcomes.
- [ORB-18689] — implements resource-fit concurrency.
- [ORB-18853] — keeps sub-second and same-instant blocked returns drawable (model 7).
- [ORB-18856] — counts censored blocked waits in return-wait totals (model 8).
- [ORB-18690] — shipped task riskiness APIs and UI.
- [ORB-18691] — implements forecast regression rework.
- [ORB-19215] — holds scheduled tasks until `not_before` in the forecast (model 11).
- [ORB-19361] — replaces the per-file riskiness estimator with the size-based fit (model 12).
- [ORB-19376] — keeps finite riskiness fits at nearby sizes (estimator 3, model 13).
- [ORB-19615] — serves the default read from the stored snapshot, with `refresh=1` for a live recompute.
- [ORB-19961] — recovers legacy fix history and scopes regression support to the sampled pool (model 14).
- [ORB-19963] — explains unavailable forecasts and labels the pre-regression baseline in the dashboard.
- [ORB-20673] — corrects bias and quantiles from scored per-task residuals (model 15).
- [ORB-20728] — counts residual-correction samples by distinct task (model 16).
- [ORB-20729] — applies the residual correction to the full-script total (model 17).
- [ORB-21949] — fits and scores task-level calibration on the first not-started forecast per task (model 18).
- [ORB-21950] — scores the pre-regression baseline calibration independently while adjusted totals are withheld.
- [ORB-22806] — removes the regression-risk prompt marks and the `workflow.regression_risk.*` keys, fixing riskiness at a 30-day window and minimum support of 5.
- [ORB-25278] — replaces the residual correction's cohort-centre stretch with a pure p50 shift, checked on held-out tasks (model 20).
- [ORB-25806] — recovers in-origin defect records and bounds fix-history gaps so the adjusted forecast can be reported and scored (model 21).
- [ORB-25886] — aligns the response contract's regression qualifiers with the model 21 bounded-gap rule.
- [ORB-26736] — widens each task's own p50–p90 range in the residual correction, with both holdout checks still required (model 22).
- [ORB-26752] — makes the weighted quantile's cumulative-weight tolerance relative to the total, so equal residuals at the finite-sample upper rank select that rank (model 23).
- [ORB-28343] — falls back along the return-basis chain for a blocked task's unsupported return tail, marks un-rescuable tails `return_tail_unsupported` with `schedulable_subset`, and names unsupported return tails instead of horizon censoring in the dashboard (model 24).
- [ORB-31383] — loads current-model first-not-started rows across the 90-day observation window (up to 240 rows before the newest 60) so scoring and the residual correction keep the documented 90-day memory (model 25).
- [ORB-35104] — revises the held-out p50 gate so bias- and coverage-improving corrections with bounded median absolute error rise or non-worsening p50 pinball loss apply instead of being withheld on zero-tolerance skewness noise (model 26).
- [ORB-39088] — scores the shown schedulable subset and baseline subset drain series against only the subset's tasks, reports unscorable snapshots with reasons instead of awaiting settlement, and updates the Accuracy tab copy (model stays 26).
- [ORB-40494] — scores each quantile a forecast has, so a numeric p50 alone makes a series scorable and a missing p90 is neither a hit nor a miss (model stays 26).
- [ORB-40565] — documents the p50-only baseline calibration and the subset validity requirement.
- [ORB-40566] — keeps invalid p50-only subsets out of the Accuracy tab's scorable snapshot counts.
- [ORB-40855] — computes the scheduled forecast in a run of its own instead of the scheduler pass.
- [ORB-42716] — samples provider cost, falling back to `derived_cost_usd` when a provider cost is absent (model 27).
- [ORB-45798] — ranks surface reservations by census dispatch order (model 28, admission factor revision 3).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
