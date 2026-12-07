// Analytics › Cost: managed-execution cost and token usage.
// The family leaderboard, narrative, agent cards and insights panel are gone.
// The page reads managed execution spend from GET /api/cost.
// A header band (title, bucket count, window, scope, range) sits above the cost
// body, which renders into #scoreboard-orchestration.
// Pure vanilla JS, split into ES modules with no build step.

import { el, syncNodes, fetchJson, getWindow, payloadHonorsWindow, wireWindowSelector, syncWindowSelectors, requestPanel, getWorkspaceRevision, onWorkspaceChange, renderPanelPlaceholder, isAggregateView, formatDateTime, infoHint, pinnedInfoHint } from './common.js';

// The selector writes the shared dashboard window. app.js refresh is the
// single fetch path so Cost cannot drift onto a different cutoff.
function wireScoreboardWindowSelector() {
  // Selector writes the shared dashboard window even in aggregate view so the
  // URL stays authoritative; app.js skips the per-workspace fetch there.
  wireWindowSelector("scoreboard-window-selector", { allowAll: true });
}

const $ = (id) => document.getElementById(id);

const COST_HINT = "Provider-reported values come first. Derived values are labelled estimates with their own coverage. Compare the two only on the same-invocation population.";

// The hint sits beside the view's title, the first heading it explains. The
// band is static markup, so the hint mounts once when this module loads. It is
// a pinned hint: it opens on hover, keyboard focus and tap, and its bubble is
// fixed to the viewport so the panel's overflow clip cannot cut it.
function mountCostHint() {
  const slot = $("scoreboard-cost-hint");
  if (slot && !slot.firstChild) slot.append(pinnedInfoHint(COST_HINT));
}
mountCostHint();

const COST_CHROME = ["scoreboard-orchestration"];
const COST_COUNTS = ["scoreboard-orchestration-count"];

function setWindowRange(text, title = "") {
  const node = $("scoreboard-window-range");
  if (!node) return;
  node.textContent = text;
  node.title = title;
}

function clearCostChrome() {
  for (const id of COST_CHROME) {
    const node = $(id);
    if (node) syncNodes(node, []);
  }
  for (const id of COST_COUNTS) {
    const node = $(id);
    if (node) node.textContent = "—";
  }
  setWindowRange("");
}

// Aggregate view has no per-workspace cost. Placeholder the panel so a
// previous workspace's dollars and tokens cannot stay on screen.
export function placeholdScoreboardAggregate() {
  // app.js calls this directly in aggregate view: the window selector still
  // writes the shared window there.
  wireScoreboardWindowSelector();
  syncWindowSelectors();
  for (const id of COST_CHROME) renderPanelPlaceholder(id);
  for (const id of COST_COUNTS) {
    const node = $(id);
    if (node) node.textContent = "—";
  }
  setWindowRange("");
}

let scoreboardRequestScope = null;

export function fetchAndRenderScoreboard() {
  // Wire before any early return: the selector must work in aggregate view
  // and while /api/cost is loading or failing, not only after a success.
  wireScoreboardWindowSelector();
  syncWindowSelectors();
  if (isAggregateView()) {
    placeholdScoreboardAggregate();
    return Promise.resolve();
  }
  const selectedWindow = getWindow();
  const revision = getWorkspaceRevision();
  const path = `/api/cost?window=${encodeURIComponent(selectedWindow)}`;
  const scope = `${revision}\0${path}`;
  if (scoreboardRequestScope !== scope) {
    scoreboardRequestScope = scope;
    clearCostChrome();
  }
  // Keep loading, error and stale-data feedback on the Spend & tokens panel.
  const render = (summary) => {
    if (getWorkspaceRevision() !== revision || getWindow() !== selectedWindow) return;
    if (!payloadHonorsWindow(summary, selectedWindow)) {
      console.error(
        `cost payload window ${summary && summary.window} rejected under ${selectedWindow} selection`,
      );
      return;
    }
    renderScoreboard(summary);
  };
  return requestPanel("scoreboard-orchestration", path, () => fetchJson(path), render, "scoreboard-orchestration-count");
}

onWorkspaceChange(() => {
  scoreboardRequestScope = null;
  clearCostChrome();
});

const compactCountFormatter = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumFractionDigits: 1,
});

function asScoreboardNumber(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function fmtScoreboardCount(value) {
  const num = asScoreboardNumber(value);
  return Math.abs(num) < 1000 ? String(num) : compactCountFormatter.format(num);
}

const usdFormatter = new Intl.NumberFormat("en-US", {
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});
const wholeFormatter = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });

// Cents with thousands separators; a non-zero amount under one cent reads
// "<$0.01" so it is not mistaken for no spend. A comparison delta passes the
// larger of its two totals as `totalScale`: subtracting totals leaves binary64
// error that grows with their size, so a value within that error of a cent is
// that cent, not sub-cent.
function formatUsd(value, totalScale = 0) {
  const amount = typeof value === "number" && Number.isFinite(value) ? value : 0;
  const sign = amount < 0 ? "-" : "";
  const magnitude = Math.abs(amount);
  const cent = 0.01;
  const scale = Number.isFinite(totalScale) ? Math.abs(totalScale) : 0;
  // 1e-12 is about 4.5e3 binary64 epsilons of the larger total, which also covers
  // rounding accumulated across the sums of many invocations.
  const tolerance = Math.max(cent, scale) * 1e-12;
  if (magnitude > 0 && magnitude < cent && cent - magnitude > tolerance) {
    return `${sign}<$0.01`;
  }
  return `${sign}$${usdFormatter.format(magnitude)}`;
}

// A population count in full, with thousands separators ("6,237").
function fmtScoreboardWhole(value) {
  return wholeFormatter.format(asScoreboardNumber(value));
}

// Share of a window's invocations whose tokens are measured, to one decimal. Null
// when none is measured: that window's total is then not a measured zero.
function measuredShare(usage) {
  const invocations = asScoreboardNumber(usage.invocation_count);
  const covered = asScoreboardNumber(usage.covered_invocation_count);
  if (invocations === 0 || covered === 0) return null;
  return `${Math.round((covered / invocations) * 1000) / 10}%`;
}

// The delta is a comparison of measured subtotals, so it names that and shows
// the coverage of both windows. It never reads as a change in total usage, and a
// side with no measured invocations withholds the comparison with its reason.
function formatTokenDelta(usage, previous) {
  const selected = getWindow();
  if (!previous) {
    return selected === "all"
      ? "lifetime window · no comparison baseline"
      : `preceding ${selected} unavailable · no comparison baseline`;
  }
  const currentShare = measuredShare(usage);
  if (currentShare === null) return `no measured invocations in ${selected} · comparison withheld`;
  const previousShare = measuredShare(previous);
  if (previousShare === null) return `no measured invocations in preceding ${selected} · comparison withheld`;
  const delta = asScoreboardNumber(usage.normalized_token_total) - asScoreboardNumber(previous.normalized_token_total);
  return `${delta >= 0 ? "+" : ""}${fmtScoreboardCount(delta)} measured-subtotal change vs preceding ${selected} · coverage ${currentShare} now, ${previousShare} before`;
}

function pluralize(count, noun) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

function tokenStat(value, label) {
  return el("div", { class: "token-stat" }, [
    el("strong", { text: value }),
    el("span", { text: label }),
  ]);
}

function renderNormalizedTokenUsage(tokens, previous) {
  const usage = tokens || {};
  const total = asScoreboardNumber(usage.normalized_token_total);
  const invocations = asScoreboardNumber(usage.invocation_count);
  const tasks = asScoreboardNumber(usage.linked_task_count);
  const coveredInvocations = asScoreboardNumber(usage.covered_invocation_count);
  const coveredTasks = asScoreboardNumber(usage.covered_linked_task_count);
  const perInvocation = coveredInvocations === 0 ? "—" : fmtScoreboardCount(Math.round(total / coveredInvocations));
  // Per linked task divides only linked work's tokens: taskless invocations
  // join the total but have no task to amortize over. An older host sends no
  // linked numerator, so the ratio is withheld rather than mixed.
  const linkedTotal = usage.linked_normalized_token_total;
  const perTask = coveredTasks === 0 || coveredInvocations !== invocations || linkedTotal == null
    ? "—" : fmtScoreboardCount(Math.round(asScoreboardNumber(linkedTotal) / coveredTasks));
  const bucketText = [
    `uncached input ${fmtScoreboardCount(usage.uncached_input_tokens)}`,
    `cache read ${fmtScoreboardCount(usage.cache_read_tokens)}`,
    `5m cache write ${fmtScoreboardCount(usage.cache_create_tokens)}`,
    `1h cache write ${fmtScoreboardCount(usage.cache_create_1h_tokens)}`,
    `output ${fmtScoreboardCount(usage.output_tokens)}`,
  ].join(" · ");
  return el("section", { class: "scoreboard-token-usage" }, [
    el("div", { class: "scoreboard-token-usage-head" }, [
      el("span", { class: "token-label", text: "Normalized token usage" }),
      el("strong", { class: "token-total", text: fmtScoreboardCount(total) }),
      el("span", { class: "token-delta", text: formatTokenDelta(usage, previous) }),
    ]),
    el("div", { class: "token-ratios" }, [
      tokenStat(fmtScoreboardCount(invocations), "invocations"),
      tokenStat(fmtScoreboardCount(tasks), "linked tasks"),
      tokenStat(perInvocation, "tokens / covered invocation"),
      tokenStat(perTask, "tokens / covered linked task"),
    ]),
    el("span", { class: "token-buckets", text: bucketText }),
    el("span", { class: "token-coverage" }, [el("span", { text: `${fmtScoreboardCount(usage.covered_invocation_count)} of ${fmtScoreboardCount(invocations)} invocations normalized` }), infoHint(`${fmtScoreboardCount(usage.unknown_input_basis_or_model_count)} with unknown model or input basis are excluded, never guessed. Tokens per linked task counts only invocations linked to a task, so taskless work stays in the total but not in that ratio; it is withheld when any invocation is uncovered.`)]),
  ]);
}

function bucketLabel(bucket) {
  switch (bucket?.kind) {
    case "orchestrator": return `Orchestrator: ${bucket.orchestrator || "unknown"}`;
    case "shared": return "Shared task ownership";
    case "unattributed": return "Unattributed task ownership";
    case "missing": return "Missing linked task";
    default: return "Unknown ownership";
  }
}

// One provider-reported or derived figure: its dollars (or "unknown") and the
// share of invocations it covers.
function costPopulationLine(label, total, knownCount, invocationCount, unknownCount, kind, primary = false) {
  const known = asScoreboardNumber(knownCount);
  const totalInvocations = asScoreboardNumber(invocationCount);
  const unknown = asScoreboardNumber(unknownCount);
  const className = primary ? "scoreboard-orchestration-cost primary" : "scoreboard-orchestration-cost";
  const coverage = `${fmtScoreboardWhole(known)} of ${fmtScoreboardWhole(totalInvocations)} ${kind}` +
    (known > 0 && unknown > 0 ? ` · ${fmtScoreboardWhole(unknown)} unavailable` : "");
  return el("div", { class: className }, [
    el("span", { class: "cost-label", text: label }),
    el("strong", { class: known === 0 ? "cost-value unknown" : "cost-value", text: known === 0 ? "unknown" : formatUsd(total) }),
    el("span", { class: "cost-coverage", text: coverage }),
  ]);
}

function renderOrchestrationBucket(bucket) {
  const invocationCount = asScoreboardNumber(bucket?.invocation_count);
  const comparableCount = asScoreboardNumber(bucket?.comparable_cost_count);
  const kind = ["orchestrator", "shared", "unattributed", "missing"].includes(bucket?.kind)
    ? bucket.kind
    : "unknown";
  const comparableTotalScale = Math.max(
    Math.abs(asScoreboardNumber(bucket?.comparable_provider_cost_usd)),
    Math.abs(asScoreboardNumber(bucket?.comparable_derived_cost_usd)),
  );
  const comparison = comparableCount > 0
    ? [
      el("span", { class: "cost-comparison" }, [
        el("span", {}, [
          el("span", { class: "k", text: "provider" }),
          el("strong", { text: formatUsd(bucket?.comparable_provider_cost_usd) }),
        ]),
        el("span", {}, [
          el("span", { class: "k", text: "derived" }),
          el("strong", { text: formatUsd(bucket?.comparable_derived_cost_usd) }),
        ]),
        el("span", {}, [
          el("span", { class: "k", text: "delta" }),
          el("strong", { text: formatUsd(bucket?.comparable_cost_delta_usd, comparableTotalScale) }),
        ]),
      ]),
      el("span", { class: "cost-coverage", text: `${fmtScoreboardWhole(comparableCount)} of ${fmtScoreboardWhole(invocationCount)} invocations` }),
    ]
    : [el("span", { class: "cost-coverage", text: "No shared population: don't reconcile the partial sums." })];
  const models = Array.isArray(bucket?.models) && bucket.models.length > 0
    ? bucket.models.map((model) => `${model.model} ${fmtScoreboardCount(model?.tokens?.normalized_token_total)}`).join(" · ")
    : "Model attribution unavailable for normalized coverage.";
  return el("article", { class: `scoreboard-orchestration-bucket kind-${kind}` }, [
    el("div", { class: "scoreboard-orchestration-bucket-head" }, [
      el("span", { class: "ownership-mark" }),
      el("strong", { text: bucketLabel(bucket) }),
      el("span", { class: "bucket-meta", text: `${fmtScoreboardWhole(invocationCount)} managed invocations · ${fmtScoreboardWhole(bucket?.linked_task_count)} linked tasks` }),
    ]),
    el("div", { class: "scoreboard-orchestration-costs" }, [
      costPopulationLine(
        "Provider-reported",
        bucket?.provider_cost_usd,
        bucket?.provider_cost_count,
        invocationCount,
        bucket?.missing_provider_count,
        "reported",
        true,
      ),
      costPopulationLine(
        "Derived estimate",
        bucket?.derived_cost_usd,
        bucket?.derived_cost_count,
        invocationCount,
        bucket?.unpriced_derived_count,
        "priced",
      ),
    ]),
    el("div", { class: "scoreboard-orchestration-cost comparable" }, [
      el("span", { class: "cost-label", text: "Same-invocation comparison" }),
      ...comparison,
    ]),
    el("div", { class: "token-models" }, [
      el("span", { class: "token-models-label", text: "Model tokens · not a cross-provider ranking" }),
      el("span", { text: models }),
    ]),
  ]);
}

function emptyOrchestrationNode() {
  return el("div", { class: "empty-state" }, [
    el("div", { class: "icon", text: "✧" }),
    el("div", { class: "text", text: "No managed execution cost data yet." }),
  ]);
}

// The one-line window range for the header band, plus the exclusive-cutoff
// reading for its tooltip. Both ends share the clock's zone, shown once.
function paintWindowRange(orchestration) {
  if (!orchestration) {
    setWindowRange("");
    return;
  }
  const until = orchestration.until || orchestration.as_of;
  const from = orchestration.since ? formatDateTime(orchestration.since) : "all managed execution retained";
  const to = until ? formatDateTime(until) : "unknown cutoff";
  const zone = to.slice(to.lastIndexOf(" ") + 1);
  const start = from.endsWith(` ${zone}`) ? from.slice(0, -zone.length - 1) : from;
  setWindowRange(
    `${start} → ${to}`,
    `Window ${getWindow()}: ${from} ≤ invocation < ${to} (exclusive cutoff; as of ${orchestration.as_of ? formatDateTime(orchestration.as_of) : "unknown"}).`,
  );
}

function renderOrchestrationSummary(orchestration) {
  if (!orchestration || !Array.isArray(orchestration.buckets)) return [emptyOrchestrationNode()];
  const children = [
    renderNormalizedTokenUsage(orchestration.normalized_tokens, orchestration.previous_normalized_tokens),
  ];
  if (orchestration.buckets.length === 0) {
    children.push(el("div", { class: "empty-state" }, [el("div", { class: "text", text: "No managed invocations in this bounded window." })]));
  } else {
    children.push(el("div", { class: "scoreboard-orchestration-buckets" }, orchestration.buckets.map(renderOrchestrationBucket)));
  }
  return children;
}

function renderScoreboard(summary) {
  // Idempotent attach of the window-selector click handler (guarded
  // internally so re-renders don't double-bind).
  wireScoreboardWindowSelector();
  syncWindowSelectors();

  // Never paint a 24h body under an active 7d (or any other) selection.
  // The fetch path also guards this; keep the renderer honest.
  if (summary && !payloadHonorsWindow(summary, getWindow())) {
    console.error(
      `cost payload window ${summary.window} rejected under ${getWindow()} selection`,
    );
    return;
  }

  paintWindowRange(summary?.orchestration);
  const orchestrationHost = $("scoreboard-orchestration");
  if (orchestrationHost) syncNodes(orchestrationHost, renderOrchestrationSummary(summary?.orchestration));
  const orchestrationCount = $("scoreboard-orchestration-count");
  if (orchestrationCount) {
    const count = Array.isArray(summary?.orchestration?.buckets)
      ? summary.orchestration.buckets.length
      : 0;
    orchestrationCount.textContent = count === 0 ? "—" : pluralize(count, "bucket");
  }
}

export { renderScoreboard };
