// Analytics › Forecast's Data gaps tab: a short statement of where the figures
// stand, the coverage checks that are not zero, grouped into this backlog and its
// history, and behind Details what qualifies the statement and every check with
// its definition.

import {
  el, forecastView, forecastCard, forecastMoreSection, reportsReviewMode,
} from './forecast-shared.js';
import { pinnedInfoHint } from './common.js';
import {
  forecastBaselineFigures, forecastBoundedGap, forecastCount, forecastSubsetReason, forecastUnavailableInfo, formatForecastHours, formatForecastRange, formatForecastTokens, formatForecastUsd,
  hasUnsupportedReturnTail, num, quantilePair, recordedPoolsContainGaps,
  regressionGapReasonPhrase, regressionHistoryIsAbsent,
} from './forecast-summary.js';
import * as forecastSummary from './forecast-summary.js';

// Checks about delivery history; every other check counts tasks in this backlog.
const HISTORY_CHECK_KEYS = new Set([
  "history_review_mode_unknown", "review_checkpoint_unreadable", "arrivals_missing_tokens", "arrivals_missing_usd",
]);

// The if-approved totals and their qualifications cover current plus proposed
// tasks, even when all proposed additions have measured history.
function proposedForecastUnavailable() {
  const approved = forecastView.payload.if_approved;
  if (!approved || !forecastCount(forecastView.payload.backlog?.proposed)) return null;
  const coverage = forecastSummary.proposedForecastCoverage(forecastView.payload);
  return forecastUnavailableInfo(approved, { coverage });
}

// The tasks the simulation drew, which excludes held work. The subset's count
// includes held tasks (they carry spend) but they never enter the drain, so
// they are taken out. Null when the payload cannot show the count.
function simulatedTaskCount(forecast) {
  const count = (value) => (Number.isSafeInteger(value) && value >= 0 ? value : null);
  const tasks = count(forecast?.tasks);
  const drainTasks = count(forecast?.drain_tasks);
  const subset = forecast?.schedulable_subset;
  if (subset == null) return drainTasks ?? tasks;
  const subsetTasks = count(subset.tasks);
  if (subsetTasks == null || tasks == null || drainTasks == null) return null;
  const held = tasks - drainTasks;
  return held < 0 ? null : count(subsetTasks - held);
}

function boundedGapCheckHint(forecast) {
  const gap = forecastBoundedGap(forecast);
  const population = "This count does not say which tasks entered the simulation or supplied its estimates.";
  if (gap) {
    const hasSubset = forecast?.schedulable_subset != null;
    const simulationTasks = simulatedTaskCount(forecast);
    const scope = hasSubset
      ? simulationTasks == null ? "In the simulated subset" : `In the ${simulationTasks}-task simulated subset`
      : simulationTasks == null ? "In the simulation" : `In the ${simulationTasks}-task simulation`;
    return `${population} ${scope}, ${gap.detail}`;
  }
  const maxShare = num(forecast?.regression_rework?.support?.max_bounded_gap_share ?? forecastView.payload.inputs?.regression_rework?.max_bounded_gap_share);
  const cap = maxShare != null ? `up to ${Math.round(maxShare * 100)}%` : "bounded";
  return `${population} Tasks whose regression pool holds ${cap} unmeasured fix observations and still has enough measured bundles to report adjusted totals. Measured bundles stand in for unmeasured fixes.`;
}

// Every coverage check as [key, label, count, definition]: the groups show the
// non-zero ones, the Details checklist all of them.
function coverageItems() {
  const coverage = forecastView.payload.coverage || {};
  const arrivals = forecastView.payload.arrivals?.coverage || {};
  const min = forecastView.payload.inputs?.min_cell_samples ?? 5;
  const thinHint = reportsReviewMode()
    ? `Fewer than ${min} deliveries of the same complexity, crew pool and review mode. The wider pool may keep the review mode (any crew of that complexity, then any delivery of that mode) or drop it. Review mode dropped counts only the tasks that lost review conditioning.`
    : `Fewer than ${min} deliveries of the same complexity and crew pool: sampled from a wider pool.`;
  // Without a complexity the first pool that keeps the review mode is every
  // delivery of that mode; an older response predates review conditioning.
  const unassessedHint = reportsReviewMode()
    ? `No complexity yet: sampled from every delivery of the task's review mode when there are at least ${min}, otherwise from every delivery, dropping the review mode.`
    : "No complexity yet: sampled from every delivery.";
  const reviewItems = reportsReviewMode() ? [
    ["review_mode_fallbacks", "Review mode dropped", coverage.review_mode_fallbacks, `The sample no longer conditions on the task's review mode. The mode-preserving pools had fewer than ${min} deliveries, including when the lookback has no history. A wider pool that still keeps the review mode is counted under thin-cell fallbacks instead.`],
    ["review_mode_unknown", "Unknown review assumption", coverage.review_mode_unknown, "The task's review mode could not be resolved, so it is not treated as a measured review policy. An unknown assumption uses the mode-pooled fallback."],
    ["history_review_mode_unknown", "History with unknown review", coverage.history_review_mode_unknown, "Deliveries in the lookback whose review evidence is missing or contradictory. They are not a measured review mode. A checkpoint that could not be read is counted separately and is not treated as missing."],
  ] : [];
  const unreadableItems = Object.prototype.hasOwnProperty.call(coverage, "review_checkpoint_unreadable") ? [
    ["review_checkpoint_unreadable", "Unreadable review checkpoint", coverage.review_checkpoint_unreadable, "Historical runs whose review checkpoint could not be read. Their review evidence is Unknown. The forecast keeps the deliveries it could read and does not treat the gap as no review, a verified exemption, a completed review, or zero cost."],
  ] : [];
  const poolsHaveGaps = recordedPoolsContainGaps(forecastView.payload.forecast);
  const historyAbsent = regressionHistoryIsAbsent(forecastView.payload.forecast);
  const namedGaps = regressionGapReasonPhrase(forecastView.payload.forecast);
  const historyLabel = poolsHaveGaps
    ? "Recorded pools contain gaps"
    : historyAbsent ? "Missing regression history" : "Regression follow-up unestimated";
  const historyHint = poolsHaveGaps
    ? `Regression follow-up cannot be estimated because ${namedGaps ? `recorded pools contain gaps (${namedGaps})` : "recorded pools contain gaps"}. The pre-regression baseline excludes that follow-up work.`
    : historyAbsent
      ? "Tasks whose pool has no regression history, so regression follow-up cannot be estimated. The pre-regression baseline excludes that follow-up work."
      : "Tasks whose regression follow-up cannot be estimated from recorded fix history. This is why the adjusted forecast may be unavailable; the pre-regression baseline excludes that follow-up work.";
  const boundedItem = Object.prototype.hasOwnProperty.call(coverage, "regression_history_bounded") ? [
    ["regression_history_bounded", "Backlog-wide bounded regression gaps", coverage.regression_history_bounded, boundedGapCheckHint(forecastView.payload.forecast)],
  ] : [];
  const regressionItems = ["regression_history_missing", "risk_unestimated", "regression_history_thin"].some((key) => Object.prototype.hasOwnProperty.call(coverage, key)) ? [
    ["regression_history_missing", historyLabel, coverage.regression_history_missing, historyHint],
    ...boundedItem,
    ["risk_unestimated", "Risk not estimated", coverage.risk_unestimated, "Tasks whose regression risk has no estimate."],
    ["regression_history_thin", "Thin regression history", coverage.regression_history_thin, "Tasks with some regression history, but fewer bundles than the minimum sample."],
  ] : boundedItem;
  // An older response predates these counts; its missing keys are not a
  // reported zero, so the checks appear only when the response carries them.
  const resourceItems = [
    ["resource_profile_fallbacks", "Resource profile fallback", coverage.resource_profile_fallbacks, "Tasks whose resource profile comes from a broader level than their exact kind of work. Resource fit holds or admits them against that broader profile."],
    ["resource_profile_missing", "No resource profile", coverage.resource_profile_missing, "Tasks with no resource profile at any level. Resource fit admits them permissively, as the drain does, and does not claim a measured fit."],
  ].filter(([key]) => Object.prototype.hasOwnProperty.call(coverage, key));
  return [
    ...regressionItems,
    ["unassessed", "Unassessed", coverage.unassessed, unassessedHint],
    ["thin_cell_fallbacks", "Thin-cell fallbacks", coverage.thin_cell_fallbacks, thinHint],
    ...reviewItems,
    ...unreadableItems,
    ["uncovered_model", "Uncovered model", coverage.uncovered_model, "No sampled delivery has every run priced, so tokens are not forecast for these tasks."],
    ["uncosted", "Uncosted", coverage.uncosted, "No sampled delivery has provider or derived cost for every run, so cost is not forecast for these tasks."],
    ...(["thin_tokens", "thin_cost"].some((key) => Object.prototype.hasOwnProperty.call(coverage, key)) ? [
      ["thin_tokens", "Thin token support", coverage.thin_tokens, `Some but fewer than ${forecastView.payload.inputs?.min_metric_samples ?? min} measured token samples in the sampled pool: the token range rests on very few measured deliveries (one sample gives the same p50 and p90). Counted separately from the time-sample count.`],
      ["thin_cost", "Thin cost support", coverage.thin_cost, `Some but fewer than ${forecastView.payload.inputs?.min_metric_samples ?? min} provider or derived cost samples in the sampled pool: the cost range rests on very few measured deliveries (one sample gives the same p50 and p90). Counted separately from the time-sample count.`],
    ] : []),
    ["no_history", "No history", coverage.no_history, "Nothing to sample at all."],
    ["dependency_unforecastable", "Unforecastable dependency", coverage.dependency_unforecastable, "Depends on work the drain will not start (in review, blocked, someday, unapproved, elsewhere or missing), sits behind such work, or is on a dependency cycle. Left out of the full totals."],
    ["unverifiable_dependencies", "Unverifiable dependencies", coverage.unverifiable_dependencies, "Dependencies this workspace cannot verify. The drain treats them as satisfied, and so does the forecast."],
    ["review_lock_overlaps", "Review lock overlaps", coverage.review_lock_overlaps, "Overlaps files a task in review still locks. The forecast does not model when review releases them."],
    ["blocked", "Blocked", coverage.blocked, "Blocked now: each waits for a return drawn from how long blocked work took to come back, given how long it has waited."],
    ["outcome_fallbacks", "Attempt-outcome fallbacks", coverage.outcome_fallbacks, `Fewer than ${min} recorded attempts of the same complexity, crew pool and review mode: outcomes sampled from a wider pool.`],
    ["outcome_no_history", "No attempt history", coverage.outcome_no_history, "No recorded attempt to sample: every first attempt is assumed to deliver."],
    ["return_unsupported", "No return history", coverage.return_unsupported, "Blocked, with no recorded wait to draw a return from. Left out of the full totals."],
    ["return_tail_unsupported", "Unknown return tail", coverage.return_tail_unsupported, "Recorded waits run out before the task's wait age (or before 90 days) across every fallback pool: a blocked task past all recorded return history is left out of the full totals."],
    ["phase_age_unknown", "Unknown elapsed time", coverage.phase_age_unknown, "Running or blocked, but the history does not say since when: treated as just started."],
    ...resourceItems,
    ["arrivals_missing_tokens", "Arrival history: missing tokens", arrivals.missing_tokens, "Deliveries missing normalized tokens across the full history lookback."],
    ["arrivals_missing_usd", "Arrival history: missing cost", arrivals.missing_usd, "Deliveries missing both provider cost and derived cost across the full history lookback. Derived cost uses model pricing when provider cost is unavailable."],
  ];
}

// Why an adjusted forecast is unavailable, with its evidence: the detail
// behind the Forecast tab's one status line. Either scenario can supply it.
function unavailableNote() {
  const forecast = forecastView.payload.forecast || {};
  const info = forecast.tasks ? forecastUnavailableInfo(forecast, forecastView.payload) : null;
  const approvedInfo = proposedForecastUnavailable();
  if (!info && !approvedInfo) return null;
  const parts = [];
  if (info) {
    parts.push(info.detail);
    if (forecastBaselineFigures(forecast.pre_regression_baseline)) {
      parts.push("The pre-regression baseline shown instead excludes unsupported regression follow-up work and is not the regression-adjusted forecast; a percentile shown as unknown was not estimated.");
    }
    if (approvedInfo) {
      const also = [`If approved, the adjusted forecast is also unavailable: ${approvedInfo.label}.`, approvedInfo.support].filter(Boolean).join(" ");
      const approvedBaseline = forecastBaselineFigures(forecastView.payload.if_approved?.pre_regression_baseline);
      parts.push(approvedBaseline ? `${also} Its baseline excludes unsupported regression follow-up work.` : also);
    }
  } else {
    parts.push(`If approved, the adjusted forecast is unavailable: ${approvedInfo.label}. ${approvedInfo.detail}`);
    if (forecastBaselineFigures(forecastView.payload.if_approved?.pre_regression_baseline)) {
      parts.push("The baseline shown for proposed work excludes unsupported regression follow-up work and is not the regression-adjusted forecast; a percentile shown as unknown was not estimated.");
    }
  }
  const node = el("p", { class: "fc-line fc-gap-note" }, [parts.join(" ")]);
  node.dataset.forecastReason = (info || approvedInfo).kind;
  return node;
}

function gapsClearNote() {
  const forecast = forecastView.payload.forecast || {};
  const mainUnavailable = Boolean(forecast.tasks && forecastUnavailableInfo(forecast, forecastView.payload));
  if (!mainUnavailable && proposedForecastUnavailable()) {
    return "Current backlog coverage checks are clear. The proposed-work forecast is unavailable for a separate reason.";
  }
  return "No data gaps: every coverage check is clear.";
}

function partialHistoryNote() {
  const coverage = forecastView.payload.coverage || {};
  const listed = Array.isArray(forecastView.payload.inputs?.review_evidence_gaps)
    ? forecastView.payload.inputs.review_evidence_gaps
    : [];
  const counted = Object.prototype.hasOwnProperty.call(coverage, "review_checkpoint_unreadable")
    ? num(coverage.review_checkpoint_unreadable)
    : 0;
  if (!listed.length && !(counted > 0)) return null;
  const count = listed.length || counted;
  const noun = count === 1 ? "checkpoint" : "checkpoints";
  const lines = [
    `Partial review history. ${count} historical ${noun} could not be read, so that review evidence is Unknown. The forecast still uses the delivery history that could be read, and does not treat the gap as no review, a verified exemption, a completed review, or zero cost.`,
  ];
  for (const gap of listed) {
    const run = gap && gap.run_id ? gap.run_id : "unknown run";
    const kind = gap && gap.coverage_gap ? gap.coverage_gap : "review_checkpoint_unreadable";
    const reason = gap && gap.reason ? gap.reason : "unreadable checkpoint";
    lines.push(`${run} (${kind}): ${reason}`);
  }
  return el("p", { class: "fc-line fc-gap-note fc-partial-history" }, [lines.join(" ")]);
}

function openCoverageItems() {
  return coverageItems().filter(([, , value]) => num(value) > 0);
}

/// How many coverage checks are not zero: the Data gaps tab's badge.
export function openCoverageCount() {
  return openCoverageItems().length;
}

/// The Data gaps tab's header line.
export function otherChecksClearText() {
  const total = coverageItems().length;
  const open = openCoverageCount();
  const clear = total - open;
  return open ? `${clear} other check${clear === 1 ? "" : "s"} clear` : `All ${total} checks clear`;
}

// Full totals withheld with no unavailable object: the schedulable subset names
// the tasks that cannot be scheduled, and any figures it holds are labelled as a
// subset estimate. A gap with no named reason reads unknown, never as standing
// totals. `lead` says why; `detail` holds the subset's figures and limits.
function withheldTotals(forecast, coverage = forecastView.payload.coverage) {
  if (num(forecast.tasks) === 0) return null;
  const withheld = (lead, detail = []) => ({ status: "withheld", lead, detail: detail.filter(Boolean).join(" ") });
  const unknown = (lead) => ({ status: "unknown", lead, detail: "" });
  const subset = forecast.schedulable_subset;
  const excluded = subset && typeof subset === "object" ? forecastCount(subset.of) - forecastCount(subset.tasks) : 0;
  if (excluded > 0) {
    const why = forecastSubsetReason(forecast, coverage);
    const lead = `Full totals are withheld: ${why.exclusion}.`;
    const figures = [
      quantilePair(subset.time_to_drain_hours) ? `drain ${formatForecastRange(subset.time_to_drain_hours, formatForecastHours)}` : null,
      quantilePair(subset.usd) ? `cost ${formatForecastRange(subset.usd, formatForecastUsd)}` : null,
      quantilePair(subset.tokens) ? `tokens ${formatForecastRange(subset.tokens, formatForecastTokens)}` : null,
    ].filter(Boolean);
    if (!figures.length) return withheld(lead, [why.figuresText]);
    const subsetFigures = `The ${subset.tasks} schedulable task${subset.tasks === 1 ? " has" : "s have"} a subset estimate, not a full total: ${figures.join(", ")} (p50 – p90).`;
    return withheld(lead, [subsetFigures, why.figuresText]);
  }
  if (hasUnsupportedReturnTail(forecast, coverage)) return withheld("A blocked task has an unsupported return tail, so full totals are withheld.");
  if (forecastCount(coverage?.no_history) > 0) return unknown("Some tasks have no delivery history, so full totals are unknown.");
  // A subset with no figures and no exclusion names the reason the tiles give.
  const subsetMissing = forecastSubsetReason(forecast, coverage).missing;
  if (subsetMissing) return unknown(`Full totals are unknown because ${subsetMissing}.`);
  return unknown("The full totals are unknown: the forecast did not report why.");
}

// Where the figures stand, from the live reasons: `lead` is the short statement
// at the top of the tab, `detail` the paragraphs Details holds for it.
function gapsSummary() {
  const forecast = forecastView.payload.forecast || {};
  const approvedForecast = forecastView.payload.if_approved;
  const approved = proposedForecastUnavailable();
  const subset = approvedForecast?.schedulable_subset;
  const approvedWithheld = !approved && forecastCount(forecastView.payload.backlog?.proposed) > 0
    && forecastCount(subset?.of) > forecastCount(subset?.tasks)
    && !quantilePair(approvedForecast?.time_to_drain_hours)
    ? withheldTotals(approvedForecast, forecastSummary.proposedForecastCoverage(forecastView.payload)) : null;
  const approvedClause = approved ? `With proposed work approved: ${approved.label}.`
    : approvedWithheld ? `With proposed work approved, full totals are ${approvedWithheld.status}.` : "";
  const approvedDetail = approvedWithheld
    ? ["With proposed work approved:", approvedWithheld.lead, approvedWithheld.detail].filter(Boolean).join(" ")
    : "";
  const summary = (current, detail = "") => ({
    lead: [current, approvedClause].filter(Boolean).join(" "),
    detail: [detail, approvedDetail].filter(Boolean),
  });
  const info = forecast.tasks ? forecastUnavailableInfo(forecast, forecastView.payload) : null;
  if (info) {
    return summary(forecastBaselineFigures(forecast.pre_regression_baseline)
      ? `${info.label}, so totals show the baseline only.`
      : `${info.label}, so there is no forecast.`);
  }
  const open = openCoverageCount();
  if (!quantilePair(forecast.time_to_drain_hours)) {
    const current = withheldTotals(forecast);
    if (current) return summary(current.lead, current.detail);
  }
  if (approvedClause) {
    return summary(forecastView.scenario === "arrivals"
      ? "The primary totals include arrivals."
      : "The current backlog's totals stand.");
  }
  if (!open) return summary(gapsClearNote());
  return summary(`The totals stand, with ${open} coverage check${open === 1 ? "" : "s"} reporting gaps.`);
}

// One group of open gaps; a group with none renders nothing.
function gapGroup(title, items) {
  if (!items.length) return null;
  const rows = [...items]
    .sort((a, b) => num(b[2]) - num(a[2]))
    .map(([key, label, value, hint]) => el("div", { class: key === "regression_history_missing" ? "fc-gap fc-gap-key" : "fc-gap" }, [
      el("dt", {}, [label, pinnedInfoHint(hint)]),
      el("dd", { class: "fc-gap-count", text: String(value) }),
    ]));
  return el("section", { class: "fc-gap-group" }, [
    el("h3", { class: "fc-sub-title", text: title }),
    el("dl", { class: "fc-gaps" }, rows),
  ]);
}

/// The Data gaps tab.
export function dataGapsPanelNodes() {
  const open = openCoverageItems();
  const summary = gapsSummary();
  const summaryNotes = summary.detail.map((text) => el("p", { class: "fc-line fc-gap-note", text }));
  return [
    el("p", { class: "fc-line", text: summary.lead }),
    open.length ? forecastCard("Open gaps", null, [el("div", { class: "fc-gap-groups" }, [
      gapGroup("This backlog", open.filter(([key]) => !HISTORY_CHECK_KEYS.has(key))),
      gapGroup("History", open.filter(([key]) => HISTORY_CHECK_KEYS.has(key))),
    ])]) : null,
    el("div", { class: "fc-more-list" }, [
      forecastMoreSection("gaps-details", "Details", null, [...summaryNotes, unavailableNote(), partialHistoryNote(), ...coverageChecklist()]),
    ]),
  ];
}

// CSS columns cannot repeat a heading in the next column, so a group that
// breaks there puts a row beside the other column's heading and the row lines
// sit apart by that heading. A shared grid repeats the heading and puts both
// columns' rows on the same lines. Equal groups, and a card only one column
// wide, never take this path: they stay on the multicol above.
const GAP_ALIGNED = "fc-gap-aligned";

/// Line the open-gap columns up when one group runs into the second column.
/// No-op until the container has a width, and a no-op again at the same width.
export function layoutOpenGapColumns(container) {
  if (!container?.isConnected) return;
  const width = container.clientWidth;
  if (!width) return;
  if (container.dataset.gapWidth === String(width) && container.dataset.gapChecked === "1") return;
  const realign = container.classList.contains(GAP_ALIGNED);
  // Restoring the multicol to remeasure would flash the offset. Hide that
  // pass; visibility keeps geometry, unlike display:none.
  if (realign) container.style.visibility = "hidden";
  try {
    restoreGapColumns(container);
    const split = gapGroupSplits(container);
    container.dataset.gapWidth = String(width);
    container.dataset.gapChecked = "1";
    if (split) alignSplitGapColumns(container);
  } finally {
    if (realign) container.style.visibility = "";
  }
}

function restoreGapColumns(container) {
  container.classList.remove(GAP_ALIGNED);
  for (const node of container.querySelectorAll(".fc-gap-title-repeat, .fc-gap-band-gap")) node.remove();
  for (const node of container.querySelectorAll(".fc-sub-title, .fc-gap")) {
    node.style.gridColumn = "";
    node.style.gridRow = "";
  }
}

function gapGroupSplits(container) {
  for (const group of container.querySelectorAll(":scope > .fc-gap-group")) {
    const rows = [...group.querySelectorAll(":scope > .fc-gaps > .fc-gap")];
    if (rows.length < 2) continue;
    let min = Infinity;
    let max = -Infinity;
    for (const row of rows) {
      const x = row.getBoundingClientRect().left;
      if (x < min) min = x;
      if (x > max) max = x;
    }
    // A second column is a full column plus the gap, not subpixel noise.
    if (max - min > 8) return true;
  }
  return false;
}

function alignSplitGapColumns(container) {
  const groups = [...container.querySelectorAll(":scope > .fc-gap-group")].flatMap((section) => {
    const title = section.querySelector(":scope > .fc-sub-title:not(.fc-gap-title-repeat)");
    const rows = [...section.querySelectorAll(":scope > .fc-gaps > .fc-gap")];
    return title && rows.length ? [{ section, title, rows }] : [];
  });
  // Capture the multicol placement before changing any grid styles. A group
  // that did not cross the break stays whole in its original column.
  const firstColumn = Math.min(...groups.flatMap((group) => group.rows.map((row) => row.getBoundingClientRect().left)));
  for (const group of groups) {
    const positions = group.rows.map((row) => row.getBoundingClientRect().left);
    group.split = Math.max(...positions) - Math.min(...positions) > 8;
    group.column = positions[0] - firstColumn > 8 ? 2 : 1;
  }
  let gridRow = 1;
  groups.forEach((group, index) => {
    if (index > 0) {
      const band = document.createElement("div");
      band.className = "fc-gap-band-gap";
      band.setAttribute("aria-hidden", "true");
      band.style.gridRow = String(gridRow);
      container.append(band);
      gridRow += 1;
    }
    if (!group.split) {
      placeGapCell(group.title, group.column, gridRow);
      group.rows.forEach((row, i) => placeGapCell(row, group.column, gridRow + 1 + i));
      gridRow += 1 + group.rows.length;
      return;
    }
    // Column-major within the group: the first half down the left column,
    // the rest down the right. An odd last cell stays empty so the next
    // group's headings still share one grid row.
    const leftCount = Math.ceil(group.rows.length / 2);
    const rightCount = group.rows.length - leftCount;
    placeGapCell(group.title, 1, gridRow);
    if (rightCount > 0) {
      const repeat = group.title.cloneNode(true);
      repeat.classList.add("fc-gap-title-repeat");
      repeat.setAttribute("aria-hidden", "true");
      repeat.removeAttribute("id");
      group.section.append(repeat);
      placeGapCell(repeat, 2, gridRow);
    }
    for (let i = 0; i < leftCount; i++) placeGapCell(group.rows[i], 1, gridRow + 1 + i);
    for (let i = 0; i < rightCount; i++) placeGapCell(group.rows[leftCount + i], 2, gridRow + 1 + i);
    gridRow += 1 + leftCount;
  });
  container.classList.add(GAP_ALIGNED);
}

function placeGapCell(node, column, gridRow) {
  node.style.gridColumn = String(column);
  node.style.gridRow = String(gridRow);
}

function coverageChecklist() {
  const coverage = forecastView.payload.coverage || {};
  const backlog = forecastView.payload.backlog || {};
  const arrivals = forecastView.payload.arrivals?.coverage || {};
  const list = el("dl", { class: "fc-coverage" }, coverageItems().map(([, label, value, hint]) => el("div", { class: "fc-cov" }, [
    el("dt", {}, [label]),
    el("dd", { class: value ? "fc-cov-count fc-warn" : "fc-cov-count", text: String(value ?? 0) }),
    el("dd", { class: "fc-cov-def", text: hint }),
  ])));
  const left = `${backlog.review ?? 0} in review are not forecast.`;
  const donorNote = arrivals.conflict_donors == null ? "" :
    `Recent arrivals draw from ${arrivals.conflict_donors} measured footprint donors by source class, pooling donors when a class has too few examples. The missing-token and missing-cost counts cover all ${arrivals.deliveries ?? 0} history deliveries. `;
  const arrivalNote = donorNote + "A sampled arrival missing tokens or cost makes that iteration’s total unavailable for that metric. Duration remains independent. Missing totals sort last, so p50 or p90 can show —. The no-arrivals forecast is unaffected.";
  return [
    el("h3", { class: "fc-sub-title", text: `Coverage checklist · ${coverage.tasks ?? 0} initial tasks forecast` }),
    list,
    el("p", { class: "mx-blurb", text: arrivalNote }),
    el("p", { class: "mx-blurb", text: left }),
  ];
}
