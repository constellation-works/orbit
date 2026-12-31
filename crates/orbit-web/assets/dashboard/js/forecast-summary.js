// Backlog forecast figures shared by Analytics › Forecast and the Tasks drain
// card: formatting, why an adjusted forecast is unavailable, the compact
// summary and its link. Nothing here reads the page's selected view.

import { el, scopedHashHref, relativeTime, formatDate, fetchJson } from './common.js';

const BACKLOG_FORECAST_ENDPOINT = "/api/diagnostics/backlog_forecast";

// The default history and arrivals off omit the query, matching the stored
// forecast. `history` is `tasks:<n>` or `days:<n>`; `refresh` computes live.
export function backlogForecastPath({ history = "default", arrivals = "off", refresh = false } = {}) {
  const params = new URLSearchParams();
  const [kind, count] = String(history).split(":");
  if (kind === "tasks" && count) params.set("history_tasks", count);
  if (kind === "days" && count && count !== "30") params.set("lookback_days", count);
  if (arrivals === "on") params.set("arrivals", "on");
  if (refresh) params.set("refresh", "1");
  const query = params.toString();
  return query ? `${BACKLOG_FORECAST_ENDPOINT}?${query}` : BACKLOG_FORECAST_ENDPOINT;
}

export function fetchBacklogForecast(options) {
  return fetchJson(backlogForecastPath(options));
}

export const UNREPORTED_FORECAST_REASON = "Forecast unavailable, reason not reported";

// ---- formatting -----------------------------------------------------------

export function num(value) {
  const n = Number(value);
  return value == null || !Number.isFinite(n) ? null : n;
}

export function formatForecastHours(value) {
  const n = num(value);
  if (n == null) return "—";
  if (n < 1) return `${Math.round(n * 60)}m`;
  if (n < 48) return `${n >= 10 ? Math.round(n) : n.toFixed(1)}h`;
  const days = n / 24;
  return `${days >= 10 ? Math.round(days) : days.toFixed(1)}d`;
}

export function formatForecastTokens(value) {
  const n = num(value);
  if (n == null) return "—";
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(n >= 1e4 ? 0 : 1)}k`;
  return `${Math.round(n)}`;
}

export function formatForecastUsd(value) {
  const n = num(value);
  if (n == null) return "—";
  return n >= 100 ? `$${Math.round(n).toLocaleString()}` : `$${n.toFixed(2)}`;
}

export function fmtRate(value) {
  const n = num(value);
  return n == null ? "—" : `${n >= 10 ? Math.round(n) : n.toFixed(1)}/day`;
}

export function fmtParallelism(value) {
  const n = num(value);
  return n == null ? "—" : `${n.toFixed(1)}×`;
}

export function fmtRank(value) {
  const n = num(value);
  return n == null ? "—" : `#${Math.round(n)}`;
}

export function fmtShare(value) {
  const n = num(value);
  if (n == null) return "—";
  // A share below certainty never prints as 100%: one that would round up to
  // 100% shows a tenth instead, and one still rounding to 100.0% shows <100%,
  // so text and any shortfall colour agree. Only a share of 1 reads 100%.
  if (n < 1 && Math.round(n * 100) === 100) {
    const tenths = Math.round(n * 1000) / 10;
    return tenths >= 100 ? "<100%" : `${tenths}%`;
  }
  return `${Math.round(n * 100)}%`;
}

/// "p50 – p90" for one quantile pair; never a bare point estimate.
export function formatForecastQuantileRange(quantiles, fmt) {
  const p50 = quantiles?.p50;
  const p90 = quantiles?.p90;
  if (p50 == null && p90 == null) return "—";
  return `${fmt(p50)} – ${fmt(p90)}`;
}

/// "p50 – p90" with a side the response left out read as "unknown", the wording
/// the Time to drain tile and the drain card use. Null when neither side is known.
export function formatForecastRange(quantiles, fmt) {
  const p50 = num(quantiles?.p50);
  const p90 = num(quantiles?.p90);
  if (p50 == null && p90 == null) return null;
  return `${p50 == null ? "unknown" : fmt(p50)} – ${p90 == null ? "unknown" : fmt(p90)}`;
}

export function quantilePair(quantiles) {
  return num(quantiles?.p50) != null || num(quantiles?.p90) != null;
}


/// Why one adjusted total (`usd` or `tokens`) has no quantiles in the selected
/// scenario, naming the evidence of that scenario only: per-task coverage, the
/// regression follow-up pool, and the arrival history only when the scenario
/// is With new arrivals. Null when the total is known (or `tokens` is merely
/// normalized). `scenario` is `{ key, source, coverage }`.
export function forecastMetricReason(scenario, quantiles, metric, arrivals) {
  if (quantiles?.p90 != null) return metric === "tokens" ? "Normalized tokens." : null;
  const { source, coverage = {} } = scenario;
  if (source?.schedulable_subset) {
    const subsetReason = forecastSubsetReason(source, coverage);
    const metricGap = subsetMetricGapText(source, metric);
    return [subsetReason.text, metricGap].filter(Boolean).join(" ");
  }
  const reasons = [];
  if (metric === "tokens" && num(coverage.uncovered_model)) reasons.push("Some tasks have no token history for the model.");
  if (metric === "usd" && num(coverage.uncosted)) reasons.push("Some tasks have no costed history.");
  // The rework pool is priced separately from the tasks: with every task
  // priced it alone leaves the total unknown, and the per-task figures
  // exclude it. Tokens are never priced: their follow-up share is unmeasured.
  const rework = source?.regression_rework;
  if (!reasons.length && rework?.available !== false && rework && !quantilePair(rework[metric])) {
    reasons.push(metric === "usd"
      ? "Regression follow-up cost is unpriced, so the total is unknown. The listed task costs exclude it."
      : "Regression follow-up tokens are unmeasured, so the total is unknown. The per-task figures exclude them.");
  }
  if (scenario.key === "arrivals" && arrivals?.coverage?.[`missing_${metric}`]) {
    reasons.push(metric === "tokens" ? "Some arrival history is missing token telemetry." : "Some arrival history is missing cost telemetry.");
  }
  if (reasons.length) return reasons.join(" ");
  return metric === "tokens" ? "Not enough token history." : "Not enough costed history.";
}

export function forecastCount(value) {
  const n = num(value);
  return n == null || n < 0 ? 0 : Math.trunc(n);
}

// The if-approved forecast includes the disjoint current and proposed tasks.
// Combine the task counters used by totals and unavailable qualifications;
// history-level counters describe a shared pool and must not be added.
// A missing counter in either population stays unknown, never a measured zero.
export function proposedForecastCoverage(payload) {
  const keys = ["tasks", "uncosted", "uncovered_model", "no_history", "regression_history_missing", "regression_history_bounded", "risk_unestimated", "regression_history_thin", "return_unsupported", "return_tail_unsupported"];
  return Object.fromEntries(keys.map((key) => {
    const current = payload.coverage?.[key];
    const proposed = payload.proposed_coverage?.[key];
    const known = [current, proposed].every((count) => Number.isSafeInteger(count) && count >= 0);
    return [key, known ? current + proposed : null];
  }));
}

function backlogForecastFreshness(payload) {
  if (payload.served_from === "live") return "Live";
  if (payload.served_from === "stored") {
    const age = relativeTime(payload.generated_at);
    return age ? `Stored ${age}` : "Stored time unavailable";
  }
  return "Forecast freshness unavailable";
}

// Reasons already counted on `unavailable.regression_history_gaps`. A zero
// count is not a reason to name. Order follows the forecast response.
const REGRESSION_GAP_REASON_ORDER = ["unmeasured_delivery", "footprint_unrecoverable", "origin_completion_missing"];
const REGRESSION_GAP_REASON_LABELS = {
  unmeasured_delivery: "unmeasured delivery",
  footprint_unrecoverable: "unrecoverable footprint",
  origin_completion_missing: "missing origin completion",
};

function regressionGapReasonLabel(key) {
  return REGRESSION_GAP_REASON_LABELS[key] || String(key).split("_").join(" ");
}

function taskPredictions(forecast) {
  return Array.isArray(forecast?.task_predictions) ? forecast.task_predictions : [];
}

function gapReasonCounts(gaps) {
  if (!gaps || typeof gaps !== "object" || Array.isArray(gaps)) return [];
  const preferred = REGRESSION_GAP_REASON_ORDER.filter((key) => Object.prototype.hasOwnProperty.call(gaps, key));
  const rest = Object.keys(gaps).filter((key) => !REGRESSION_GAP_REASON_ORDER.includes(key));
  return [...preferred, ...rest].flatMap((key) => {
    const count = forecastCount(gaps[key]);
    return count > 0 ? [{ key, count, label: regressionGapReasonLabel(key) }] : [];
  });
}

function regressionGapReasons(forecast) {
  return gapReasonCounts(forecast?.unavailable?.regression_history_gaps);
}

function formatGapShare(value) {
  const n = num(value);
  if (n == null) return "—";
  const pct = n * 100;
  if (pct > 0 && pct < 0.1) return "<0.1%";
  const tenths = Math.round(pct * 10) / 10;
  return Number.isInteger(tenths) ? `${tenths}%` : `${tenths.toFixed(1)}%`;
}

/// Bounded regression-gap qualification for an available scenario.
/// Null when unavailable, when regression rework was withheld, or when
/// the scenario's sampled pools hold no bounded gaps.
export function forecastBoundedGap(forecast) {
  if (!forecast || typeof forecast !== "object") return null;
  if (forecast.regression_rework?.available === false || forecastUnavailableInfo(forecast)) return null;
  const gap = forecast.regression_rework?.bounded_gap;
  if (!gap || typeof gap !== "object" || Array.isArray(gap)) return null;
  const gaps = forecastCount(gap.gaps);
  if (!gaps) return null;
  const drawnFixes = forecastCount(gap.drawn_fixes);
  const observations = gaps + drawnFixes;
  const tasks = forecastCount(gap.tasks);
  const share = num(gap.gap_share) ?? (observations > 0 ? gaps / observations : null);
  const shareText = formatGapShare(share);
  const maxShare = num(gap.max_gap_share);
  const maxShareText = maxShare != null ? formatGapShare(maxShare) : null;
  const reasons = gapReasonCounts(gap.by_reason);
  const reasonPhrase = reasons.map((reason) => `${reason.label} ${reason.count}`).join(", ");
  const compact = `${gaps} of ${observations} fix observation${observations === 1 ? "" : "s"} missing (${shareText})`;
  const summary = `Bounded regression gaps: ${compact}.`;
  // Plain-words hint for the amber line: the same facts as above, without the
  // pool/drawn-fix/footprint/bundle vocabulary (STD-07 P1/R16). The shared
  // `reasonPhrase` keeps its labels for the unavailable reasons; only this
  // hint is reworded.
  const plainReasons = reasons.map((reason) => {
    const plain = {
      unmeasured_delivery: "no measured delivery",
      footprint_unrecoverable: "no recoverable history",
      origin_completion_missing: "no recorded completion",
    }[reason.key] ?? reason.label;
    return `${plain} ${reason.count}`;
  }).join(", ");
  const scopeParts = [
    tasks ? `${tasks} task${tasks === 1 ? "" : "s"} use${tasks === 1 ? "s" : ""} sampled regression history` : "Sampled regression history holds bounded gaps",
    `${gaps} of ${observations} recorded fixes missing, ${shareText}`,
    plainReasons,
    maxShareText ? `at most ${maxShareText} missing` : "",
  ].filter(Boolean);
  const detail = `${scopeParts[0]} (${scopeParts.slice(1).join("; ")}). Recorded fixes stand in for the missing ones.`;
  return {
    tasks, gaps, drawnFixes, observations, share, shareText, maxShare, maxShareText,
    reasons, reasonPhrase, compact, summary, detail,
  };
}

export function regressionGapReasonPhrase(forecast) {
  return regressionGapReasons(forecast).map((reason) => `${reason.label} ${reason.count}`).join(", ");
}

export function regressionGapBecause(forecast) {
  const named = regressionGapReasonPhrase(forecast);
  return named ? `recorded pools contain gaps (${named})` : "recorded pools contain gaps";
}

// A recorded pool contains a gap when the scenario names a positive gap
// reason, or a counted task still has bundle samples and gaps in its pool.
export function recordedPoolsContainGaps(forecast) {
  if (regressionGapReasons(forecast).length) return true;
  return taskPredictions(forecast).some((row) => forecastCount(row?.regression_bundle_samples) > 0 && forecastCount(row?.regression_history_gaps) > 0);
}

// A present zero. A missing field is unknown, not an empty pool.
function regressionSampleCount(row) {
  if (!row || !Object.prototype.hasOwnProperty.call(row, "regression_bundle_samples")) return null;
  return forecastCount(row.regression_bundle_samples);
}

// History is absent only for an empty pool: no bundles, or every counted
// task at zero samples. A nonempty pool that holds a gap is not absent.
export function regressionHistoryIsAbsent(forecast) {
  if (recordedPoolsContainGaps(forecast)) return false;
  const bundles = num(forecast?.regression_rework?.support?.history_bundles);
  if (bundles === 0) return true;
  const samples = taskPredictions(forecast).map(regressionSampleCount);
  return samples.length > 0 && samples.every((count) => count === 0);
}

function withheldTaskPhrase(forecast, count) {
  const tasks = `${count} task${count === 1 ? "" : "s"}`;
  if (recordedPoolsContainGaps(forecast)) return `${tasks} withheld because recorded pools contain gaps`;
  if (regressionHistoryIsAbsent(forecast)) return `${tasks} missing regression history`;
  return `${tasks} whose regression follow-up cannot be estimated`;
}

function supportText(forecast, payload) {
  const support = forecast?.regression_rework?.support;
  const coverage = payload?.coverage || {};
  const parts = [];
  if (support && typeof support === "object") {
    if (num(support.missing_fix_history) != null) parts.push(`${forecastCount(support.missing_fix_history)} with missing fix history`);
    if (num(support.history_fixes) != null) parts.push(`${forecastCount(support.history_fixes)} recorded regression fixes`);
    if (num(support.history_bundles) != null) parts.push(`${forecastCount(support.history_bundles)} regression bundles`);
    if (support.history_thin) parts.push("regression history is thin");
  }
  if (num(coverage.regression_history_missing)) parts.push(withheldTaskPhrase(forecast, forecastCount(coverage.regression_history_missing)));
  if (num(coverage.risk_unestimated)) parts.push(`${forecastCount(coverage.risk_unestimated)} tasks with unestimated risk`);
  if (num(coverage.regression_history_thin)) parts.push(`${forecastCount(coverage.regression_history_thin)} tasks with thin regression history`);
  return parts.length ? `Available evidence: ${parts.join(" · ")}.` : "";
}

// A scenario with arrivals stopped at a simulation bound. Its partial runs are
// withheld, so this names the bound rather than any figure.
function simulationCutReason(cut) {
  const detail = {
    generated_limit: `A simulated run filed ${(cut?.generated_limit ?? 10000).toLocaleString("en-US")} new tasks at the recent rate without the backlog ever emptying, so there is no drain time to report.`,
    event_limit: "A simulated run reached the limit on scheduling events before it finished, so its totals are withheld.",
  }[cut?.reason] ?? `The simulation stopped at its ${cut?.compute_budget_seconds ?? 20}-second limit before finishing every run, so partial totals are withheld.`;
  return { kind: "simulation_cut", label: "With arrivals simulation cut short", detail };
}

/// Reasons the adjusted forecast is unavailable, from `forecast.unavailable`.
/// Null when no flag is set (older payloads omit the object entirely).
export function forecastUnavailableInfo(forecast, payload = {}) {
  const unavailable = forecast?.unavailable;
  if (!unavailable || typeof unavailable !== "object") return null;
  const reasons = [];
  if (unavailable.simulation_cut) reasons.push(simulationCutReason(forecast.simulation_cut));
  if (unavailable.regression_history_missing) {
    const named = regressionGapReasonPhrase(forecast);
    let label = "Missing regression history";
    let detail = "Regression follow-up work cannot be estimated for some tasks, so the regression-adjusted forecast is unavailable.";
    if (recordedPoolsContainGaps(forecast)) {
      label = named ? `Recorded pools contain gaps (${named})` : "Recorded pools contain gaps";
      detail = `Regression follow-up cannot be estimated because ${regressionGapBecause(forecast)}, so the regression-adjusted forecast is unavailable.`;
    } else if (!regressionHistoryIsAbsent(forecast)) {
      label = "Regression follow-up unestimated";
      detail = "Regression follow-up cannot be estimated for some tasks, so the regression-adjusted forecast is unavailable.";
    }
    reasons.push({ kind: "regression_history_missing", label, detail });
  }
  if (unavailable.risk_unestimated) reasons.push({ kind: "risk_unestimated", label: "Risk not estimated", detail: "Regression risk is not estimated for some tasks, so the adjusted forecast is unavailable." });
  if (unavailable.arrival_conflict_unknown) reasons.push({ kind: "arrival_conflict_unknown", label: "Arrival conflicts unknown", detail: "Whether arriving tasks would conflict with this backlog is unknown, so the adjusted forecast is unavailable." });
  if (!reasons.length) return null;
  const support = supportText(forecast, payload);
  return { kind: reasons[0].kind, reasons, label: reasons.map((r) => r.label).join(" · "), detail: [reasons.map((r) => r.detail).join(" "), support].filter(Boolean).join(" "), support };
}

function quantileText(quantiles, fmt) {
  const p50 = num(quantiles?.p50);
  const p90 = num(quantiles?.p90);
  if (p50 == null && p90 == null) return null;
  return `p50 ${p50 == null ? "unknown" : fmt(p50)} · p90 ${p90 == null ? "unknown" : fmt(p90)}`;
}

export function returnTailUnforecastableCount(forecast) {
  return taskPredictions(forecast).filter((row) => row?.unforecastable === "return_tail_unsupported").length;
}

/// Whether non-draining or missing totals stem from an unsupported return tail
/// rather than supported draws exceeding the 90-day horizon.
export function hasUnsupportedReturnTail(forecast, coverage = {}) {
  if (returnTailUnforecastableCount(forecast) > 0) return true;
  if (num(coverage?.return_tail_unsupported) > 0) return true;
  return hasIncludedReturnTail(forecast);
}

/// Whether a task the forecast still schedules (no `unforecastable` reason)
/// shows an unsupported return tail. Tasks left out of a schedulable subset
/// never count: their tail explains the exclusion, not missing subset figures.
function hasIncludedReturnTail(forecast) {
  return num(forecast?.outcomes?.no_return) > 0
    && taskPredictions(forecast).some((row) => !row?.unforecastable && !row?.drain_hold
      && row?.return_support?.tail_unsupported === true
      && num(row?.completion_probability) != null
      && num(row?.completion_probability) < 1
      && (row?.status === "blocked" || num(forecast?.outcomes?.blocked_attempts) > 0));
}

/// Whether a task the forecast still schedules may not return within the 90-day
/// horizon on a supported return wait: non-return attempts are counted and its
/// completion probability is below one. An unsupported tail is
/// `hasIncludedReturnTail`'s reason, so those rows never count here.
function hasIncludedNonReturn(forecast) {
  return num(forecast?.outcomes?.no_return) > 0
    && taskPredictions(forecast).some((row) => !row?.unforecastable && !row?.drain_hold
      && row?.return_support?.tail_unsupported !== true
      && num(row?.completion_probability) != null
      && num(row?.completion_probability) < 1
      && (row?.status === "blocked" || num(forecast?.outcomes?.blocked_attempts) > 0));
}

export function hasHorizonCensoringEvidence(forecast, coverage = {}) {
  if (hasUnsupportedReturnTail(forecast, coverage)) return false;
  const drainProbability = num(forecast?.drain_probability);
  const completionProbability = num(forecast?.completion_probability);
  const unfinished = num(forecast?.not_expected_to_drain);
  return (drainProbability != null && drainProbability < 1)
    || (completionProbability != null && completionProbability < 1)
    || (unfinished != null && unfinished > 0);
}

function subsetHasQuantile(subset) {
  return Boolean(subset) && (quantilePair(subset.time_to_drain_hours) || quantilePair(subset.usd) || quantilePair(subset.tokens));
}

/// The schedulable subset's figures: the adjusted subset, or the pre-regression
/// baseline's when the adjusted forecast withheld regression follow-up (an older
/// stored snapshot may still copy those figures onto the adjusted scenario, so
/// they are labelled as the baseline either way). Null without a subset.
export function schedulableSubsetFigures(forecast) {
  const adjusted = forecast?.schedulable_subset;
  if (!adjusted || typeof adjusted !== "object") return null;
  const baseline = forecast.pre_regression_baseline?.schedulable_subset;
  const fromBaseline = forecast.regression_rework?.available === false
    && (subsetHasQuantile(baseline) || subsetHasQuantile(adjusted));
  return { subset: fromBaseline && subsetHasQuantile(baseline) ? baseline : adjusted, fromBaseline };
}

function countPhrase(count, one, many) {
  return `${count} ${count === 1 ? one : many}`;
}

function joinPhrases(parts) {
  return parts.length > 1 ? `${parts.slice(0, -1).join(", ")} and ${parts[parts.length - 1]}` : parts[0] || "";
}

function schedulableSubsetMetricCoverage(forecast, figures, metric) {
  const tasks = figures?.subset?.tasks;
  if (!figures || figures.fromBaseline || !Number.isSafeInteger(tasks) || tasks < 1) return null;
  const sampleField = metric === "usd" ? "cost_samples" : "token_samples";
  const rows = forecast?.task_predictions;
  if (!Array.isArray(rows)) return null;
  const included = rows.filter((row) => row?.unforecastable == null);
  if (included.length !== tasks || included.some((row) => !Number.isSafeInteger(row?.[sampleField]) || row[sampleField] < 0)) {
    return null;
  }
  return {
    tasks,
    supported: included.filter((row) => row[sampleField] > 0).length,
  };
}

function subsetMetricGapText(forecast, metric = null) {
  const labels = { usd: "cost", tokens: "token" };
  const figures = schedulableSubsetFigures(forecast);
  const subset = figures?.subset;
  const missing = (metric ? [metric] : Object.keys(labels))
    .filter((key) => labels[key] && !quantilePair(subset?.[key]));
  if (!missing.length) return null;
  return missing.map((key) => {
    const label = labels[key];
    const title = `${label[0].toUpperCase()}${label.slice(1)}`;
    const scoped = schedulableSubsetMetricCoverage(forecast, figures, key);
    const rework = forecast?.regression_rework;
    const reworkUnavailable = rework?.available !== false && rework && !quantilePair(rework[key]);
    if (scoped && scoped.supported === scoped.tasks) {
      const reason = reworkUnavailable
        ? `regression follow-up ${label} quantiles are unavailable, leaving the subset total unknown.`
        : "the response does not report why the subset total is unavailable.";
      return `${title} quantiles for the schedulable subset are unavailable: ${reason}`;
    }
    const coverageText = scoped
      ? `${scoped.supported} of ${scoped.tasks} tasks have ${label} samples; ${scoped.tasks - scoped.supported} have none.`
      : `the response reports no subset-specific ${label} coverage.`;
    const reworkText = reworkUnavailable
      ? ` Regression follow-up ${label} quantiles are also unavailable.`
      : "";
    return `${title} quantiles for the schedulable subset are unavailable: ${coverageText}${reworkText}`;
  }).join(" ");
}

// Why the schedulable subset has no figures, or no drain p90, from the payload's
// own flags and counts; null when it names no cause. A cut arrivals simulation
// clears every figure it drew, so it alone explains the gap. Otherwise only the
// included tasks can: an excluded blocked task's tail says why it is left out,
// not why the rest has none. Supported return waits that run past the horizon
// are horizon censoring, not an unreported reason.
function subsetFigureCause(forecast, coverage = {}) {
  if (forecast?.unavailable?.simulation_cut || forecast?.simulation_cut) return "the arrivals simulation was cut short";
  if (hasIncludedReturnTail(forecast)) return "a task that may be blocked outlasts every recorded return wait, so its return cannot be simulated";
  if (hasIncludedNonReturn(forecast)) return "some blocked tasks may not return within the 90-day horizon";
  if (hasHorizonCensoringEvidence(forecast, coverage)) return "the simulated backlog may not drain within the 90-day horizon";
  return null;
}

/// One explanation of a schedulable-subset forecast, shared by the totals
/// tiles, the scope line, Data gaps and the Tasks drain card so they cannot
/// disagree. `exclusion` names every kind of task left out of the full totals;
/// `missing` says why the other tasks have no figures, or is null when they do.
/// `text` is the whole sentence pair; `figuresText` holds the sentences on the
/// subset's own figures (no figures, a drain p50 without its p90, each missing
/// cost or token gap); `fullText` joins the exclusion to `figuresText`, for
/// surfaces that show the whole reason at once.
export function forecastSubsetReason(forecast, coverage = {}) {
  const figures = schedulableSubsetFigures(forecast);
  const of = forecastCount(figures?.subset?.of);
  const tasks = forecastCount(figures?.subset?.tasks);
  const left = Math.max(0, of - tasks);
  const tail = returnTailUnforecastableCount(forecast);
  const noReturn = taskPredictions(forecast).filter((row) => row?.unforecastable === "return_unsupported").length;
  const dependency = Math.max(0, left - tail - noReturn);
  const parts = [
    dependency > 0 ? `${countPhrase(dependency, "task depends", "tasks depend")} on work the drain cannot start` : null,
    tail > 0 ? `${countPhrase(tail, "blocked task has", "blocked tasks have")} an unsupported return tail` : null,
    noReturn > 0 ? `${countPhrase(noReturn, "blocked task has", "blocked tasks have")} no return history` : null,
  ].filter(Boolean);
  const exclusion = joinPhrases(parts) || "some tasks cannot be scheduled";
  const cause = subsetFigureCause(forecast, coverage);
  const missing = figures && !subsetHasQuantile(figures.subset) ? cause ?? "the forecast did not report why" : null;
  // A drain p50 without its p90 gets the same cause, or an explicit "not reported".
  const drainP90 = figures && num(figures.subset.time_to_drain_hours?.p50) != null && num(figures.subset.time_to_drain_hours?.p90) == null
    ? `p90 unknown: ${cause ?? "reason not reported"}.`
    : null;
  const figuresText = [
    missing ? `No figures for the other ${tasks} of ${of} because ${missing}.` : null,
    drainP90,
    figures ? subsetMetricGapText(forecast) : null,
  ].filter(Boolean).join(" ");
  const missingFiguresText = missing ? `No figures for the other ${tasks} of ${of} because ${missing}.` : "";
  return {
    exclusion, missing, figuresText, tailOnly: tail > 0 && dependency === 0 && noReturn === 0,
    text: [`No full total: ${exclusion}.`, missingFiguresText].filter(Boolean).join(" "),
    fullText: [`No full total: ${exclusion}.`, figuresText].filter(Boolean).join(" "),
  };
}

/// Explain why the selected scenario's p90 drain time is unknown, using only
/// evidence in that scenario. `scenario` is `{ source, coverage }`.
export function forecastDrainReason(scenario, quantiles) {
  if (quantiles?.p90 != null) return null;
  const { source, coverage } = scenario;
  const unsupportedTail = hasUnsupportedReturnTail(source, coverage);
  if (source?.schedulable_subset) return forecastSubsetReason(source, coverage).text;
  if (quantiles?.p50 != null) {
    if (unsupportedTail) return "p90 unknown: a blocked task has an unsupported return tail.";
    return hasHorizonCensoringEvidence(source, coverage) ? "p90 beyond the 90-day horizon." : `${UNREPORTED_FORECAST_REASON}.`;
  }
  if (coverage.no_history) return "Some tasks have no history.";
  if (unsupportedTail) return "Unsupported return tail: recorded return waits run out before 90 days.";
  return hasHorizonCensoringEvidence(source, coverage) ? "Beyond the 90-day horizon." : `${UNREPORTED_FORECAST_REASON}.`;
}

/// Formatted pre-regression baseline figures; each missing percentile stays
/// unknown and no metric is invented. Null when the baseline has no figures.
export function forecastBaselineFigures(baseline) {
  if (!baseline || typeof baseline !== "object") return null;
  const figures = {
    time: quantileText(baseline.time_to_drain_hours, formatForecastHours),
    cost: quantileText(baseline.usd, formatForecastUsd),
    tokens: quantileText(baseline.tokens, formatForecastTokens),
  };
  return figures.time || figures.cost || figures.tokens ? figures : null;
}

// The baseline's figures as one sentence ("Time to drain p50 … · Tokens …."),
// for the drain card's tooltip when the adjusted forecast is unavailable
// [ORB-20453]; "" when there are none.
function baselineFigureText(figures) {
  if (!figures) return "";
  const parts = [figures.time && `Time to drain ${figures.time}`, figures.cost && `Cost ${figures.cost}`, figures.tokens && `Tokens ${figures.tokens}`].filter(Boolean);
  return parts.length ? `${parts.join(" · ")}.` : "";
}

function baselineText(figures, label) {
  const text = baselineFigureText(figures);
  return text ? `${label} (excludes unsupported regression follow-up work): ${text}` : "";
}

// The muted baseline's visible label, and the lowercase phrase its spoken caveat reads.
const PRE_REGRESSION_LABEL = "Pre-regression baseline";
const PRE_REGRESSION_CAVEAT = "pre-regression baseline";

// The muted pre-regression baseline of an unavailable forecast [ORB-33553]: the
// whole baseline's figures when it has any; otherwise its schedulable subset's,
// labelled with the subset's count so a partial estimate never reads as a whole
// one. Adjusted figures are never drawn here, and a metric with no quantile
// stays absent rather than borrowing another scope's figure.
function unavailableBaseline(baseline) {
  const subset = forecastBaselineFigures(baseline) ? null : baseline?.schedulable_subset;
  const source = subsetHasQuantile(subset) ? subset : baseline;
  const figures = forecastBaselineFigures(source);
  if (!figures) return { baseline: null, baselineText: "", baselineBars: null };
  const scope = subset ? `, ${forecastCount(subset.tasks)} of ${forecastCount(subset.of)} schedulable tasks` : "";
  return {
    baseline: figures,
    baselineText: baselineText(figures, `${PRE_REGRESSION_LABEL}${scope}`),
    baselineBars: backlogBarQuantiles(source),
    baselineLabel: `${PRE_REGRESSION_LABEL}${scope}`,
    baselineCaveat: `${PRE_REGRESSION_CAVEAT}${scope}`,
  };
}

export function backlogForecastFailureSummary() {
  return { unavailable: true, reasonKind: "transport", reason: "Couldn't load the backlog forecast", detail: "The forecast could not be loaded. Check the connection and try again." };
}

// Scope holds are estimates of future/manual work, outside this drain's clock.
export function forecastDrainScope(source) {
  const held = (source?.task_predictions || []).filter((row) => row.drain_hold);
  const scheduled = held.filter((row) => row.drain_hold.kind === "scheduled");
  const excluded = held.filter((row) => row.drain_hold.kind === "excluded");
  const next = scheduled.map((row) => row.drain_hold.starts_at).filter(Boolean).sort()[0];
  // The same dashboard-clock calendar day the Forecast table shows, not the
  // UTC day of the `starts_at` string.
  const nextDay = next ? formatDate(next) : "";
  const reasons = [...new Set(excluded.map((row) => row.drain_hold.reason === "no_drain_tag" ? "no-drain" : row.drain_hold.reason).filter(Boolean))];
  const compact = [
    scheduled.length ? `${scheduled.length} scheduled${nextDay && nextDay !== "-" ? ` · starts ${nextDay}` : ""}` : null,
    excluded.length ? `${excluded.length} excluded${reasons.length ? ` · ${reasons.join(", ")}` : ""}` : null,
  ].filter(Boolean).join(" · ");
  return { compact, groups: drainScopeGroups(held) };
}

// The generated guidance `no_drain_exclusion` appends after the operator's
// hold reason and release condition. Its `<id>` is the only placeholder the
// server generates.
const GENERATED_SHIP_COMMAND = "run it explicitly with `orbit run ship <id>`, claim it interactively, or remove the tag to make it eligible again";
const OWN_TASK_ID = "its task ID";

// A hold's reason as one generic sentence: the row's own task ID is listed
// beside it, so the generated command's `<id>` placeholder reads "and its task
// ID" rather than appearing unfilled. Only that trailing guidance is
// rewritten; an operator-written reason or release condition, which may hold a
// literal `<id>`, passes through unchanged, so distinct conditions stay
// distinct. Backticks stay as code-span markers for the caller.
function genericHoldReason(text) {
  const detail = String(text);
  if (!detail.endsWith(GENERATED_SHIP_COMMAND)) return detail;
  const head = detail.slice(0, detail.length - GENERATED_SHIP_COMMAND.length);
  return `${head}${GENERATED_SHIP_COMMAND.replace("`orbit run ship <id>`", `\`orbit run ship\` and ${OWN_TASK_ID}`)}`;
}

// A held row's reason. A scheduled start reads as its calendar day on the
// dashboard clock, the wording the Forecast table and the dock use, so tasks
// that start the same day share one reason. An excluded hold keeps its text.
function holdReason(hold) {
  if (hold.kind === "scheduled") return `starts ${hold.starts_at ? formatDate(hold.starts_at) : "later"}`;
  return genericHoldReason(hold.detail || hold.reason || "held outside the drain");
}

// Held rows grouped by kind and reason, in first-seen order: each reason once,
// the tasks that share it listed under it by ID and title.
function drainScopeGroups(held) {
  const groups = new Map();
  for (const row of held) {
    const hold = row.drain_hold;
    const kind = hold.kind === "scheduled" ? "Scheduled" : "Excluded";
    const reason = holdReason(hold);
    const key = `${kind}\u0000${reason}`;
    if (!groups.has(key)) groups.set(key, { kind, reason, tasks: [] });
    groups.get(key).tasks.push({ id: row.id, title: row.title || "Untitled task" });
  }
  return [...groups.values()];
}

/// Compact drain-card figures. When the adjusted forecast is unavailable this
/// still returns a summary carrying the reason (and baseline, when present),
/// so the drain card can explain itself instead of a generic line. Null only
/// for a non-object payload.
export function backlogForecastSummary(payload) {
  if (!payload || typeof payload !== "object") return null;
  const forecast = payload.forecast || {};
  const backlog = payload.backlog || {};
  const scope = forecastDrainScope(forecast);
  const counts = `${forecastCount(backlog.backlog)} backlog · ${forecastCount(backlog.in_progress)} in progress`;
  const freshness = backlogForecastFreshness(payload);
  const info = forecastUnavailableInfo(forecast, payload);
  if (info) {
    return { unavailable: true, reasonKind: info.kind, reason: info.label, detail: info.detail, reasons: info.reasons, ...unavailableBaseline(forecast.pre_regression_baseline), scope, counts, freshness, drain: null, cost: null, tokens: null };
  }
  if (num(forecast.tasks) === 0) {
    return { unavailable: true, reasonKind: "empty", reason: "No backlog to forecast", detail: "No backlog or in-progress tasks in this workspace.", baseline: null, baselineText: "", scope, counts, freshness, drain: null, cost: null, tokens: null };
  }
  const hours = forecast.time_to_drain_hours;
  if (quantilePair(hours)) {
    const costed = quantilePair(forecast.usd);
    return {
      drain: formatForecastRange(hours, formatForecastHours),
      cost: costed ? formatForecastQuantileRange(forecast.usd, formatForecastUsd) : null,
      tokens: quantilePair(forecast.tokens) ? formatForecastQuantileRange(forecast.tokens, formatForecastTokens) : null,
      bars: backlogBarQuantiles(forecast),
      unknown: unknownMetricReasons(payload, forecast),
      references: backlogBarReferences(forecast.pre_regression_baseline),
      boundedGap: forecastBoundedGap(forecast),
      scope, counts, freshness,
    };
  }
  // No adjusted quantiles and no unavailable flags: classify from evidence.
  const tasks = num(forecast.tasks);
  const history = num(payload.inputs?.history_deliveries);
  const coverage = payload.coverage || {};
  const unsupportedTail = hasUnsupportedReturnTail(forecast, coverage);
  let reasonKind = "unknown";
  let reason = UNREPORTED_FORECAST_REASON;
  let detail = "The forecast did not report why it is unavailable.";
  if (history === 0 || (tasks != null && tasks > 0 && num(coverage.no_history) != null && num(coverage.no_history) >= tasks)) { reasonKind = "no_history"; reason = "No delivery history to sample"; detail = "There is no delivery history to sample for this backlog."; }
  else if (forecast.schedulable_subset) {
    const why = forecastSubsetReason(forecast, coverage);
    reasonKind = why.tailOnly ? "return_tail_unsupported" : "subset";
    reason = why.tailOnly ? "Unsupported return tail" : "Not every task can be scheduled";
    detail = why.fullText;
  }
  else if (tasks != null && tasks > 0 && unsupportedTail) {
    reasonKind = "return_tail_unsupported";
    reason = "Unsupported return tail";
    detail = "Recorded return waits run out before 90 days, so return time cannot be estimated for a blocked task.";
  }
  else if (tasks != null && tasks > 0 && hasHorizonCensoringEvidence(forecast, coverage)) { reasonKind = "horizon"; reason = "Beyond the 90-day horizon"; detail = "The simulated backlog did not drain within the 90-day horizon."; }
  return { unavailable: true, reasonKind, reason, detail, ...unavailableBaseline(forecast.pre_regression_baseline), scope, counts, freshness, drain: null, cost: null, tokens: null };
}

// The compact forecast's rule: once time to drain is known, a Cost or Tokens
// total with no quantiles keeps its row, reading Unknown with its reason, so a
// total never disappears in one state and shows in another. Only the muted
// pre-regression baseline of an unavailable forecast draws just the metrics it
// has; there the reason for the whole forecast is the tooltip's.
function unknownMetricReasons(payload, forecast) {
  const scenario = { key: "current", source: forecast, coverage: payload.coverage || {} };
  const reasons = {};
  for (const [key, , field] of BACKLOG_BAR_METRICS) {
    if (key === "drain") {
      if (num(forecast[field]?.p50) != null && num(forecast[field]?.p90) == null) {
        reasons.drain = forecastDrainReason(scenario, forecast[field]);
      }
    } else if (!quantilePair(forecast[field])) {
      reasons[key] = forecastMetricReason(scenario, forecast[field], field, payload.arrivals);
    }
  }
  return Object.keys(reasons).length ? reasons : null;
}

// The backlog card's bar rows: key, label, forecast field and figure format.
// Cost is whole dollars so the row fits; the tooltip gives cents below $100.
const BACKLOG_BAR_METRICS = [
  ["drain", "Time to drain", "time_to_drain_hours", formatForecastHours],
  ["cost", "Cost", "usd", wholeUsd],
  ["tokens", "Tokens", "tokens", formatForecastTokens],
];

// Each metric's p50 and p90 as numbers (null when unknown). A metric with
// neither quantile is null, so its row is left out rather than drawn empty.
function backlogBarQuantiles(source) {
  const bars = {};
  for (const [key, , field] of BACKLOG_BAR_METRICS) {
    bars[key] = quantilePair(source?.[field]) ? { p50: num(source[field].p50), p90: num(source[field].p90) } : null;
  }
  return bars;
}

// The reference tick per metric: the pre-regression baseline's p50, which
// sits on the same quantile as the solid fill, so the gap between the fill's
// end and the tick is the regression follow-up work the adjusted forecast
// adds. Core sends a baseline only beside an unavailable adjusted forecast
// today, so a ready summary normally has no ticks. Null when there is none.
function backlogBarReferences(baseline) {
  if (!baseline || typeof baseline !== "object") return null;
  const references = {};
  for (const [key, , field] of BACKLOG_BAR_METRICS) references[key] = num(baseline[field]?.p50);
  return Object.values(references).some((value) => value != null) ? references : null;
}

// Share of the line the largest figure may reach, so a p90 never reads as a
// value pinned to a limit when there is no limit.
const BACKLOG_BAR_SPAN = 0.9;

// One row beside the CPU and Memory meters: label, line and figures. The
// distribution sits on a flat line: a dot at p50, with colour strongest there
// and fading outward to p90. The forecast has no p10, so the fade to the left
// of p50 mirrors the right half as a visual falloff and is not a figure. Each
// line is scaled to its own largest figure (its p90, or the tick when that is
// further), since the three metrics share no unit. A missing quantile reads
// "unknown" and draws nothing in its place: no p50 draws no row mark, and no
// p90 leaves the dot without a spread.
function backlogBarRow([key, label, , fmt], quantiles, reference, caveat) {
  const { p50, p90 } = quantiles;
  const top = Math.max(p50 ?? 0, p90 ?? 0, reference ?? 0);
  const at = (value) => (top > 0 ? Math.max(0, value) / top * BACKLOG_BAR_SPAN * 100 : 0);
  const share = (value) => `${at(value).toFixed(2)}%`;
  const figures = formatForecastRange({ p50, p90 }, fmt);
  let band = null;
  if (p50 != null && p90 != null && p90 > p50) {
    const start = Math.max(0, p50 - (p90 - p50));
    band = el("span", { class: "drain-backlog-forecast-band", style: { left: share(start), width: share(p90 - start) } });
    band.style.setProperty("--center", `${((p50 - start) / (p90 - start) * 100).toFixed(2)}%`);
  }
  const meter = el("span", { class: "drain-backlog-forecast-meter", "aria-hidden": "true" }, [
    band,
    reference != null ? el("span", { class: "drain-forecast-tick", style: { left: share(reference) } }) : null,
    p50 != null ? el("span", { class: "drain-backlog-forecast-p50", style: { left: share(p50) } }) : null,
  ].filter(Boolean));
  const spoken = [`${label} p50 ${p50 == null ? "unknown" : fmt(p50)}, p90 ${p90 == null ? "unknown" : fmt(p90)}`,
    reference != null ? `pre-regression baseline p50 ${fmt(reference)}` : "", caveat].filter(Boolean).join(", ");
  const row = el("div", { class: "drain-forecast-peak drain-backlog-forecast-row" }, [
    el("dt", { text: label }),
    el("dd", { class: "drain-forecast-bar" }, [meter]),
    el("dd", { class: "drain-forecast-figure" }, [
      el("span", { class: "drain-forecast-figure-main mono", "aria-hidden": "true", text: figures }),
      el("span", { class: "visually-hidden", text: spoken }),
    ]),
  ]);
  row.dataset.metric = key;
  return row;
}

// A metric with no quantile: no mark, "Unknown" beside its label, and the
// reason in the accessible text and the link tooltip.
function backlogUnknownRow([key, label], reason) {
  const row = el("div", { class: "drain-forecast-peak drain-backlog-forecast-row unknown" }, [
    el("dt", { text: label }),
    el("dd", { class: "drain-forecast-bar" }, [el("span", { class: "drain-backlog-forecast-meter", "aria-hidden": "true" })]),
    el("dd", { class: "drain-forecast-figure" }, [
      el("span", { class: "drain-forecast-figure-main mono", "aria-hidden": "true", text: "Unknown" }),
      el("span", { class: "visually-hidden", text: `${label} unknown. ${reason}` }),
    ]),
  ]);
  row.dataset.metric = key;
  return row;
}

// The rows for every metric with a known quantile, or null when none has one.
// A metric named in `unknown` keeps an Unknown row in its place.
function backlogBarList(bars, references, caveat, unknown = null) {
  if (!bars) return null;
  const rows = BACKLOG_BAR_METRICS
    .filter(([key]) => bars[key] || unknown?.[key])
    .map((metric) => bars[metric[0]]
      ? backlogBarRow(metric, bars[metric[0]], references?.[metric[0]] ?? null, caveat)
      : backlogUnknownRow(metric, unknown[metric[0]]));
  if (!rows.length) return null;
  return el("dl", { class: "drain-forecast-peaks drain-backlog-forecast-bars" }, rows);
}

// Whole dollars, so the dock line fits; the tooltip gives cents below $100.
function wholeUsd(value) {
  const n = num(value);
  return n == null ? "—" : `$${Math.round(n).toLocaleString()}`;
}

/// Short visible reason for the unavailable compact link, by class. Empty uses
/// the Forecast page's own words so the two surfaces agree; a failed read
/// names the load failure; every other state keeps the summary's reason, so a
/// model gap stays distinguishable (for example unsupported follow-up work).
export function drainBacklogUnavailableReason(summary) {
  if (!summary) return "Couldn't load the backlog forecast";
  switch (summary.reasonKind) {
    case "empty": return "Nothing to forecast";
    case "transport": return "Couldn't load the backlog forecast";
    case "no_history": return "No delivery history to sample";
    case "horizon": return "Beyond the 90-day horizon";
    case "return_tail_unsupported": return "Unsupported return tail";
    case "subset": return "Not every task can be scheduled";
    default: return summary.reason || "Backlog forecast unavailable";
  }
}

/// Compact link to Analytics › Forecast: time to drain, cost and tokens as
/// rows (p50 marked on a flat line, shading out to p90, figures beside), with a
/// freshness label for all the snapshot's figures. Counts and cost are in its
/// tooltip and accessible text, with cost to the cent below $100. When the
/// adjusted forecast is unavailable the link shows that state with the short
/// visible reason beside it and labels any muted rows as a pre-regression
/// baseline. The full reason, freshness and baseline caveat remain in the
/// tooltip and accessible text. The scope summary is visible text only, so the
/// tooltip and the hidden accessible text leave it out and it is read once.
export function drainBacklogForecastLink(summary) {
  const unavailable = !summary || Boolean(summary.unavailable);
  const link = el("a", { class: unavailable ? "drain-backlog-forecast unavailable" : "drain-backlog-forecast" });
  link.href = scopedHashHref("#analytics/forecast");
  if (unavailable) {
    const reason = summary?.reason || "Backlog forecast unavailable";
    const freshness = summary?.freshness && `${summary.freshness}.`;
    const detail = [reason, summary?.detail, freshness, summary?.baselineText, summary?.counts].filter(Boolean).join(" ");
    link.title = `${detail}\nAnalytics › Forecast`;
    if (summary) link.dataset.forecastReason = summary.reasonKind || "unknown";
    const bars = backlogBarList(summary?.baselineBars, null, summary?.baselineCaveat);
    // The label and reason are one text run so the reason wraps beneath the label
    // and the chevron keeps the label row. The separator sits directly after the
    // label with no space before it (STD-07 R40), so it stays with the label's
    // last word and never starts a wrapped line.
    link.append(el("span", { class: "drain-backlog-forecast-text" }, [
      el("span", { class: "drain-section-label", text: "Backlog forecast unavailable" }),
      el("span", { class: "drain-backlog-forecast-reason", text: `· ${drainBacklogUnavailableReason(summary)}` }),
    ]));
    link.append(el("span", { class: "drain-backlog-forecast-go", text: "›", "aria-hidden": "true" }));
    if (bars) {
      bars.classList.add("baseline");
      link.append(el("span", { class: "drain-backlog-forecast-baseline-label", text: `${summary.baselineLabel} · excludes regression follow-up` }));
      link.append(bars);
    }
    link.append(el("span", { class: "visually-hidden", text: ` ${detail}` }));
    if (summary?.scope?.compact) link.append(el("span", { class: "drain-forecast-meta drain-backlog-forecast-scope", text: summary.scope.compact }));
    return link;
  }
  const detail = [
    summary.freshness, summary.counts,
    summary.boundedGap?.detail,
    summary.drain && `Time to drain ${summary.drain}`, summary.cost && `Cost ${summary.cost}`,
    summary.tokens && `Tokens ${summary.tokens}`,
    summary.unknown?.drain && `Time to drain p90 unknown: ${summary.unknown.drain}`,
    summary.unknown?.cost && `Cost unknown: ${summary.unknown.cost}`, summary.unknown?.tokens && `Tokens unknown: ${summary.unknown.tokens}`,
  ].filter(Boolean).join(" · ");
  const accessibleDetail = [summary.counts, summary.boundedGap?.summary, summary.cost && `Cost ${summary.cost}`, summary.unknown?.drain && `Time to drain p90 unknown: ${summary.unknown.drain}`].filter(Boolean).join(" · ");
  link.title = `p50 – p90 · ${detail}\nAnalytics › Forecast`;
  if (summary.boundedGap) link.dataset.boundedGap = "true";
  const bars = backlogBarList(summary.bars, summary.references, "", summary.unknown);
  link.append(...[
    el("span", { class: "drain-section-label", text: "Backlog" }),
    el("span", { class: "drain-forecast-meta drain-backlog-forecast-freshness", text: summary.freshness }),
    bars,
    summary.boundedGap ? el("span", { class: "drain-forecast-meta drain-backlog-forecast-gap", text: summary.boundedGap.compact }) : null,
    summary.scope?.compact ? el("span", { class: "drain-forecast-meta drain-backlog-forecast-scope", text: summary.scope.compact }) : null,
    summary.references ? el("span", { class: "drain-backlog-forecast-legend", text: "pre-regression baseline p50" }) : null,
    el("span", { class: "visually-hidden", text: ` p50 – p90, ${accessibleDetail}` }),
    el("span", { class: "drain-backlog-forecast-go", text: "›", "aria-hidden": "true" }),
  ].filter(Boolean));
  return link;
}
