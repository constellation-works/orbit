// Orbit dashboard pipeline-reliability rendering [ORB-10588].
// Pure vanilla JS, split into ES modules with no build step.
//
// Renders `GET /api/metrics/reliability`: job-run failure rate and recovery
// invocation rate, both computed server-side from durable `job_runs` /
// `invocations` rows. Nothing here derives from tokens or cost.
//
// Two display rules are load-bearing and apply to every rate on this view:
//
//   1. A percentage is never shown without its denominator and its window.
//      `describeRate` renders "12.5% (n=48)" and the panel header states the
//      window, so a number can't be read out of context.
//   2. A rate whose denominator is below the server's confidence threshold
//      (`low_sample`, set in orbit-core) is withheld — the cell shows the raw
//      counts and an "n too small" marker instead of a percentage.
//
// The server also reports which run states it counted. `succeeded + failed`
// is smaller than the run total whenever runs were cancelled, skipped, held,
// still in flight, unrecognized, or rolled up as wrapper echoes, so the
// summary spells out those buckets rather than letting the two visible
// numbers imply they add up. A wrapper that failed only because a child
// failed is already folded into that leaf in `failed`; `cascaded` is the
// echo rows. The numerator and the denominator both use that folded count.

import { el, pinnedInfoHint, syncNodes, fetchJson, requestPanel, getWindow, getWorkspaceRevision, onWorkspaceChange, payloadHonorsWindow, reliabilityWindowFor, wireWindowSelector, syncWindowSelectors, formatUtcDateTime, formatUtcRange } from './common.js';

const $ = (id) => document.getElementById(id);

// Mirrors the windows the endpoint accepts. `all` is deliberately absent:
// a failure rate with no time range is not actionable. When the dashboard
// window is `all`, Reliability keeps a labeled independent 7d cutoff.
const RELIABILITY_WINDOWS = ["1h", "24h", "7d", "30d"];
const DEFAULT_RELIABILITY_WINDOW = "7d";

function getReliabilityWindow() {
  return reliabilityWindowFor(getWindow()).window;
}

const pctFormatter = new Intl.NumberFormat("en-US", {
  style: "percent",
  maximumFractionDigits: 1,
});

function num(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

/// Renders a `Rate` from the API. Returns display text plus the CSS modifier
/// the caller applies, so withheld and low-confidence cells are visually
/// distinct from a real reading.
function describeRate(rate) {
  if (!rate || num(rate.denominator) === 0) {
    return {
      text: "n/a",
      cls: "rel-rate rel-rate-empty",
      title: rate
        ? `no ${rate.denominator_label} in this window`
        : "no data",
    };
  }
  const n = num(rate.denominator);
  const detail = `${num(rate.numerator)} / ${n} ${rate.denominator_label}`;
  if (rate.low_sample) {
    // Withheld, not rounded: a 1-in-3 sample rendered as "33%" reads far more
    // confident than the evidence supports.
    return {
      text: `${num(rate.numerator)}/${n} · n too small`,
      cls: "rel-rate rel-rate-low",
      title: `${detail} — below the confidence threshold, percentage withheld`,
    };
  }
  return {
    text: `${pctFormatter.format(num(rate.value))} (n=${n})`,
    cls: "rel-rate",
    title: detail,
  };
}

function rateCell(rate, extraClass = "") {
  const described = describeRate(rate);
  const node = el("span", {
    class: `${described.cls} ${extraClass}`.trim(),
    text: described.text,
    title: described.title,
  });
  return node;
}

/// The window's range as UTC instants: the server cuts the window and its
/// buckets in UTC, so the label, the bar titles and the axis all read UTC.
export function fmtWindowRange(window) {
  if (!window) return "";
  const range = formatUtcRange(window.since, window.until);
  if (!range) return "";
  return `${range}${window.bucket ? ` · ${window.bucket} buckets` : ""}`;
}

function statTile(label, value, hint) {
  const unknown = typeof value !== "string" && value?.classList?.contains("rel-rate-empty");
  const figure = typeof value === "string"
    ? el("span", { class: "stat-tile-figure", text: value })
    : el("span", { class: "stat-tile-figure" }, [value]);
  return el("div", { class: "stat-tile", "data-state": unknown ? "unknown" : null }, [
    el("span", { class: "stat-tile-label", text: label }),
    figure,
    hint ? el("span", { class: "stat-tile-compare", text: hint }) : null,
  ]);
}

/// The headline block: both rates, each with its `n`, plus the explicit
/// statement of what the failure-rate denominator excludes.
function renderSummary(payload) {
  const host = $("reliability-summary");
  if (!host) return;
  const totals = payload.totals || {};
  const runs = totals.job_runs || {};
  const counts = runs.counts || {};
  const recovery = totals.recovery || {};

  const settled = num(counts.succeeded) + num(counts.failed);
  const cascaded = num(counts.cascaded);
  const excluded =
    num(counts.upgrade_paused) +
    num(counts.cancelled) +
    num(counts.skipped) +
    num(counts.held) +
    num(counts.in_flight) +
    num(counts.unknown);

  const tiles = [
    statTile(
      "Job-run failure rate",
      rateCell(runs.failure_rate),
      `${num(counts.failed)} failed of ${settled} settled runs`,
    ),
    statTile(
      "Recovery per step invocation",
      rateCell(recovery.per_step_invocation),
      recovery.per_step_invocation
        ? `denominator: ${recovery.per_step_invocation.denominator_label}`
        : "",
    ),
    statTile(
      "Job runs needing recovery",
      rateCell(recovery.per_job_run),
      recovery.per_job_run
        ? `denominator: ${recovery.per_job_run.denominator_label}`
        : "",
    ),
    statTile(
      "Runs in window",
      String(num(counts.total)),
      `${settled} settled · ${cascaded} rolled up · ${excluded} not counted`,
    ),
  ];

  const nodes = tiles.map((tile, index) => {
    tile.dataset.key = `rel-tile-${index}`;
    tile.dataset.hash = tile.textContent;
    return tile;
  });
  syncNodes(host, nodes);

  const method = $("reliability-method");
  if (method && !method.firstChild) {
    method.append(pinnedInfoHint(
      "Each failed delivery counts once: a wrapper that failed only because a child failed is rolled into that leaf, so both the numerator and denominator omit the echo. Failure rate is over settled deliveries. Runs paused by an Orbit upgrade, cancelled, skipped, held, still in flight, or in an unrecognized state are excluded from the denominator.",
    ));
  }

  const truncNote = $("reliability-truncation-note");
  if (truncNote) {
    truncNote.style.display = runs.truncated ? "" : "none";
    truncNote.textContent = runs.truncated
      ? "Window exceeded the per-read row cap; older runs in this window are not included in these counts."
      : "";
  }
}

// ORB-19694 — bounded attribution tables. The failure-by-job card reached
// 33 rendered rows (1,285.5px) and each workspace-scoped card reached 13
// rows (505.5px), stretching the view to 3,191px in an 810px region. The
// initial view now shows the top slice and reveals the rest on demand, so
// the other summaries stay reachable without traversing low-value rows.
// Every row stays inspectable via Show all; ordering and rates are untouched.
const REL_VISIBLE_ROWS = 10;
const expandedRelCards = new Set();
let lastReliabilityPayload = null;

function toggleRelCard(cardKey) {
  if (expandedRelCards.has(cardKey)) expandedRelCards.delete(cardKey);
  else expandedRelCards.add(cardKey);
  if (lastReliabilityPayload) {
    renderBreakdown(lastReliabilityPayload);
    renderActivities(lastReliabilityPayload);
  }
}

/// Shared presentation contract for the two attribution tables that sit in
/// cards (failure rate by workspace and by job): the initial render shows the
/// first `REL_VISIBLE_ROWS` rows in the caller's order and a Show-all toggle
/// reveals the rest. `flatRelTable` applies the same bounds to Recovery
/// evidence without the card. Rates and ordering are the caller's; these
/// helpers only bound the presentation.
function boundedRelTable({ title, columns, rows, keyFn, cardKey, unit, sortNote }) {
  if (rows.length <= REL_VISIBLE_ROWS) {
    return card(title, tableFrom(columns, rows, keyFn), cardKey);
  }
  const expanded = expandedRelCards.has(cardKey);
  const visible = expanded ? rows : rows.slice(0, REL_VISIBLE_ROWS);
  const table = tableFrom(columns, visible, keyFn);
  const metaText = expanded
    ? `Showing all ${rows.length} ${unit}${sortNote ? ` · ${sortNote}` : ""}`
    : `Showing top ${visible.length} of ${rows.length} ${unit}${sortNote ? ` · ${sortNote}` : ""}`;
  const meta = el("span", { class: "rel-table-meta", text: metaText });
  const toggle = el("button", {
    class: "mx-link-btn",
    type: "button",
    text: expanded ? `Show top ${REL_VISIBLE_ROWS}` : `Show all ${rows.length} ${unit}`,
    "aria-expanded": String(expanded),
  });
  toggle.addEventListener("click", () => toggleRelCard(cardKey));
  const footer = el("div", { class: "rel-table-footer" }, [meta, toggle]);
  const wrap = el("div", { class: "rel-table-wrap" }, [table, footer]);
  return card(title, wrap, cardKey);
}

/// ORB-24282 — Recovery evidence is the panel's only table, so it renders
/// flat in the panel body instead of inside a second bordered card (STD-07
/// §R31: an inner container must mark a real distinction, and this one adds
/// no grouping). The plain caption keeps the table's title meaning without a
/// second title bar, and the scroll region keeps a wide table inside 375px
/// with table-local scrolling only. Attribution keeps its cards: two tables,
/// so the cards group.
function flatRelTable({ title, columns, rows, keyFn, cardKey, unit, sortNote }) {
  const captionId = `${cardKey}-caption`;
  const caption = el("div", { id: captionId, class: "rel-flat-caption section-title", text: title });
  const buildTable = (visibleRows) => {
    const table = tableFrom(columns, visibleRows, keyFn);
    table.setAttribute("aria-labelledby", captionId);
    return table;
  };
  const buildScroll = (visibleRows) => {
    const scroll = el("div", { class: "rel-flat-scroll", role: "region", "aria-label": title }, [
      buildTable(visibleRows),
    ]);
    scroll.tabIndex = 0;
    return scroll;
  };
  if (rows.length <= REL_VISIBLE_ROWS) {
    const node = el("div", { class: "rel-flat" }, [caption, buildScroll(rows)]);
    node.dataset.key = cardKey;
    node.dataset.hash = node.textContent;
    return node;
  }
  const expanded = expandedRelCards.has(cardKey);
  const visible = expanded ? rows : rows.slice(0, REL_VISIBLE_ROWS);
  const metaText = expanded
    ? `Showing all ${rows.length} ${unit}${sortNote ? ` · ${sortNote}` : ""}`
    : `Showing top ${visible.length} of ${rows.length} ${unit}${sortNote ? ` · ${sortNote}` : ""}`;
  const meta = el("span", { class: "rel-table-meta", text: metaText });
  const toggle = el("button", {
    class: "mx-link-btn",
    type: "button",
    text: expanded ? `Show top ${REL_VISIBLE_ROWS}` : `Show all ${rows.length} ${unit}`,
    "aria-expanded": String(expanded),
  });
  toggle.addEventListener("click", () => toggleRelCard(cardKey));
  const footer = el("div", { class: "rel-table-footer rel-flat-footer" }, [meta, toggle]);
  const node = el("div", { class: "rel-flat" }, [caption, buildScroll(visible), footer]);
  node.dataset.key = cardKey;
  node.dataset.hash = node.textContent;
  return node;
}

function tableFrom(columns, rows, keyFn) {
  const table = el("table", { class: "scoreboard-table rel-table" });
  const thead = el("thead");
  const headRow = el("tr");
  for (const col of columns) {
    headRow.appendChild(el("th", { class: col.num ? "num" : "", text: col.label }));
  }
  thead.appendChild(headRow);
  table.appendChild(thead);

  const tbody = el("tbody");
  for (const row of rows) {
    const tr = el("tr");
    for (const col of columns) {
      const td = el("td", { class: col.num ? "num" : "" });
      const rendered = col.render(row);
      if (typeof rendered === "string") {
        td.textContent = rendered;
      } else if (rendered) {
        td.appendChild(rendered);
      }
      tr.appendChild(td);
    }
    tr.dataset.key = keyFn(row);
    tr.dataset.hash = tr.textContent;
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  return table;
}

function emptyState(text) {
  const node = el("div", { class: "empty-state" }, [
    el("div", { class: "icon", text: "✧" }),
    el("div", { class: "text", text }),
  ]);
  node.dataset.key = "empty";
  node.dataset.hash = text;
  return node;
}

/// Failure rate broken out by workspace and by job — the two axes that make a
/// spike attributable rather than merely alarming.
function renderBreakdown(payload) {
  const host = $("reliability-breakdown");
  if (!host) return;
  const workspaces = payload.workspaces || [];
  if (workspaces.length === 0) {
    syncNodes(host, [emptyState("No job runs in this window.")]);
    return;
  }

  const cards = [];
  const wsRows = workspaces.map((ws) => ({
    key: ws.workspace_id,
    label: ws.workspace_name || ws.workspace_id,
    counts: (ws.job_runs || {}).counts || {},
    rate: (ws.job_runs || {}).failure_rate,
  }));
  cards.push(
    boundedRelTable({
      title: "Failure rate by workspace",
      columns: [
        { label: "workspace", render: (r) => r.label },
        { label: "runs", num: true, render: (r) => String(num(r.counts.total)) },
        { label: "settled", num: true, render: (r) => String(num(r.counts.succeeded) + num(r.counts.failed)) },
        { label: "failed", num: true, render: (r) => String(num(r.counts.failed)) },
        { label: "rolled up", num: true, render: (r) => String(num(r.counts.cascaded)) },
        { label: "failure rate", num: true, render: (r) => rateCell(r.rate) },
      ],
      rows: wsRows,
      keyFn: (r) => `ws-${r.key}`,
      cardKey: "rel-card-workspaces",
      unit: "workspaces",
      sortNote: "report order",
    }),
  );

  // Jobs are flattened across workspaces and tagged, so the worst job leads
  // regardless of which workspace it belongs to.
  const jobRows = [];
  for (const ws of workspaces) {
    for (const job of (ws.job_runs || {}).by_job || []) {
      jobRows.push({
        key: `${ws.workspace_id}::${job.job_id}`,
        job_id: job.job_id,
        workspace: ws.workspace_name || ws.workspace_id,
        counts: job.counts || {},
        rate: job.failure_rate,
      });
    }
  }
  jobRows.sort((a, b) => num(b.counts.failed) - num(a.counts.failed) || num(b.counts.total) - num(a.counts.total));
  cards.push(
    jobRows.length
      ? boundedRelTable({
          title: "Failure rate by job",
          columns: [
            { label: "job", render: (r) => r.job_id },
            { label: "workspace", render: (r) => r.workspace },
            { label: "runs", num: true, render: (r) => String(num(r.counts.total)) },
            { label: "failed", num: true, render: (r) => String(num(r.counts.failed)) },
            { label: "rolled up", num: true, render: (r) => String(num(r.counts.cascaded)) },
            { label: "failure rate", num: true, render: (r) => rateCell(r.rate) },
          ],
          rows: jobRows,
          keyFn: (r) => `job-${r.key}`,
          cardKey: "rel-card-jobs",
          unit: "jobs",
          sortNote: "sorted by failures",
        })
      : card("Failure rate by job", emptyState("No job runs in this window."), "rel-card-jobs"),
  );

  syncNodes(host, cards);
}

function card(title, body, key) {
  const node = el("div", { class: "card card-flush audit-summary-card rel-card" }, [
    el("div", { class: "card-title section-title", text: title }),
    el("div", { class: "card-body" }, [body]),
  ]);
  node.dataset.key = key;
  node.dataset.hash = node.textContent;
  return node;
}

/// The over-time series. Each bar carries its own `n` in a tooltip that shows
/// on hover, keyboard focus and tap (STD-07 §R34), and a
/// bucket whose denominator is too small is drawn as a muted "low n" bar
/// rather than as a tall confident spike.
function renderOverTime(payload) {
  const host = $("reliability-over-time");
  if (!host) return;
  const serverSeries = payload.totals?.job_runs?.over_time;
  let series;
  if (Array.isArray(serverSeries)) {
    series = serverSeries.map((bucket) => ({
      bucket_start: bucket.bucket_start,
      succeeded: num((bucket.counts || {}).succeeded),
      failed: num((bucket.counts || {}).failed),
      cascaded: num((bucket.counts || {}).cascaded),
      total: num((bucket.counts || {}).total),
      low_sample: bucket.failure_rate?.low_sample,
    })).sort((a, b) =>
      a.bucket_start < b.bucket_start ? -1 : a.bucket_start > b.bucket_start ? 1 : 0,
    );
  } else {
    // Older hosts omit totals.job_runs.over_time; sum per-workspace buckets.
    const merged = new Map();
    for (const ws of payload.workspaces || []) {
      for (const bucket of (ws.job_runs || {}).over_time || []) {
        const counts = bucket.counts || {};
        const settled = num(counts.succeeded) + num(counts.failed);
        const existing = merged.get(bucket.bucket_start) || {
          bucket_start: bucket.bucket_start,
          succeeded: 0,
          failed: 0,
          cascaded: 0,
          total: 0,
          anyConfident: false,
          hasLowFlag: false,
          allLowSample: true,
        };
        existing.succeeded += num(counts.succeeded);
        existing.failed += num(counts.failed);
        existing.cascaded += num(counts.cascaded);
        existing.total += num(counts.total);
        if (settled > 0 && bucket.failure_rate && typeof bucket.failure_rate.low_sample === "boolean") {
          existing.hasLowFlag = true;
          if (!bucket.failure_rate.low_sample) existing.anyConfident = true;
          else if (!existing.anyConfident) existing.allLowSample = existing.allLowSample && bucket.failure_rate.low_sample;
        }
        merged.set(bucket.bucket_start, existing);
      }
    }
    series = Array.from(merged.values()).map((point) => ({
      ...point,
      low_sample: point.anyConfident ? false : (point.hasLowFlag ? point.allLowSample : false),
    })).sort((a, b) =>
      a.bucket_start < b.bucket_start ? -1 : a.bucket_start > b.bucket_start ? 1 : 0,
    );
  }

  // The server buckets the whole window even when nothing ran, so a window with
  // no settled runs arrives as a full series of empty buckets. Drawing that
  // would show a blank chart with nothing saying why.
  const hasSettledRuns = series.some((point) => point.succeeded + point.failed > 0);
  if (!hasSettledRuns) {
    syncNodes(host, [emptyState("No settled job runs in this window.")]);
    const axis = $("reliability-over-time-axis");
    if (axis) axis.textContent = "";
    return;
  }

  // A shared linear scale keeps small rates visible and comparable.
  const maxRate = Math.max(0, ...series.map((point) => {
    const settled = point.succeeded + point.failed;
    return settled && !point.low_sample ? point.failed / settled : 0;
  }));
  const scaleMax = Math.min(1, Math.max(0.05, Math.ceil(maxRate * 20) / 20));
  const valueAxis = el("div", { class: "rel-value-axis", "aria-hidden": "true" }, [
    el("span", { text: pctFormatter.format(scaleMax) }),
    el("span", { text: "0%" }),
  ]);
  valueAxis.dataset.key = "value-axis";
  valueAxis.dataset.hash = String(scaleMax);

  const bars = series.map((point) => {
    const settled = point.succeeded + point.failed;
    const lowSample = settled > 0 && Boolean(point.low_sample);
    const rate = settled && !lowSample ? point.failed / settled : null;
    const echoNote = point.cascaded > 0
      ? `; ${point.cascaded} wrapper echoes rolled into the delivery that failed`
      : "";
    const reading = lowSample ? `${point.failed}/${settled} settled runs failed, n too small to be confident`
      : rate == null ? "no settled runs (n=0)"
      : `${pctFormatter.format(rate)} failed (${point.failed}/${settled} settled)`;
    const label = `${formatUtcDateTime(point.bucket_start)} — ${reading}${echoNote}`;
    const bar = el("div", { class: "rel-bar-slot", role: "img", "aria-label": label, tabindex: "0" });
    const fill = el("div", {
      class: `rel-bar${lowSample ? " rel-bar-low" : rate == null ? " rel-bar-empty" : rate === 0 ? " rel-bar-zero" : ""}`,
    });
    fill.style.height = lowSample ? "6px" : rate == null || rate === 0 ? "2px" : `${rate / scaleMax * 100}%`;
    bar.appendChild(fill);
    pinnedInfoHint(label, { trigger: bar });
    bar.dataset.key = `bucket-${point.bucket_start}`;
    bar.dataset.hash = `${point.failed}-${settled}-${point.cascaded}-${lowSample}-${scaleMax}`;
    return bar;
  });

  syncNodes(host, [valueAxis, ...bars]);
  const axis = $("reliability-over-time-axis");
  if (axis && series.length > 0) {
    axis.textContent = formatUtcRange(series[0].bucket_start, series[series.length - 1].bucket_start);
  }
}

/// Per-activity invocation counts with the role each activity was discovered
/// to play. This is the audit trail for the recovery rate: the numerator's
/// membership is visible, not asserted. The single table renders flat in the
/// panel (see `flatRelTable`); only Attribution keeps grouping cards.
function renderActivities(payload) {
  const host = $("reliability-activities");
  if (!host) return;
  const rows = [];
  for (const ws of payload.workspaces || []) {
    for (const activity of (ws.recovery || {}).by_activity || []) {
      rows.push({
        key: `${ws.workspace_id}::${activity.activity_id}`,
        activity_id: activity.activity_id,
        workspace: ws.workspace_name || ws.workspace_id,
        invocation_count: num(activity.invocation_count),
        job_run_count: num(activity.job_run_count),
        role: activity.role || "unknown",
      });
    }
  }
  rows.sort((a, b) => b.invocation_count - a.invocation_count);

  if (rows.length === 0) {
    syncNodes(host, [emptyState("No invocations recorded in this window.")]);
    return;
  }

  syncNodes(host, [
    flatRelTable({
      title: "Invocations by activity and discovered role",
      columns: [
        { label: "activity", render: (r) => r.activity_id },
        { label: "role", render: (r) => el("span", { class: `rel-role rel-role-${r.role}`, text: r.role }) },
        { label: "workspace", render: (r) => r.workspace },
        { label: "invocations", num: true, render: (r) => String(r.invocation_count) },
        { label: "runs touched", num: true, render: (r) => String(r.job_run_count) },
      ],
      rows,
      keyFn: (r) => `act-${r.key}`,
      cardKey: "rel-card-activities",
      unit: "activities",
      sortNote: "sorted by invocations",
    }),
  ]);
}

function renderReliabilityScope() {
  const badge = $("reliability-scope-badge");
  if (!badge) return;
  const scope = "Fleet-wide";
  const rel = reliabilityWindowFor(getWindow());
  badge.textContent = rel.independent ? `${scope} · independent ${rel.window}` : scope;
  badge.className = "badge";
  badge.dataset.tone = "accent";
  badge.hidden = false;
  badge.title = rel.independent
    ? "Reliability is fleet-wide and cannot use the unbounded all window"
    : "Reliability is fleet-wide; the workspace selector does not apply";
}

function renderReliability(payload) {
  if (!payload) return;
  const rel = reliabilityWindowFor(getWindow());
  if (!payloadHonorsWindow(payload, rel.window)) {
    const message = `Reliability payload window ${(payload.window || {}).label || "missing"} did not match ${rel.window}.`;
    console.error(message);
    const status = $("reliability-status");
    if (status) status.textContent = message;
    return;
  }
  syncWindowSelectors();
  renderReliabilityScope();
  const meta = $("reliability-meta");
  if (meta) {
    const range = fmtWindowRange(payload.window);
    const unreadable = (payload.unreadable_workspaces || []).length;
    const independent = rel.independent ? " · independent window" : "";
    meta.textContent = `${range}${independent}${unreadable ? ` · ${unreadable} workspace(s) unreadable` : ""}`;
  }
  const count = $("reliability-count");
  if (count) {
    const total = num(((payload.totals || {}).job_runs || {}).counts?.total);
    count.textContent = `${total} runs / ${(payload.window || {}).label || ""}`;
  }
  lastReliabilityPayload = payload;
  showReliabilityReport(true);
  renderSummary(payload);
  renderOverTime(payload);
  renderBreakdown(payload);
  renderActivities(payload);
}

// Every node renderReliability paints outside `reliability-status`. A report
// belongs to one host and window: a change to either retires all of it, so a
// pending or failed read for the new scope never sits under the old figures.
const RELIABILITY_REPORT = [
  "reliability-summary",
  "reliability-over-time",
  "reliability-breakdown",
  "reliability-activities",
];
const RELIABILITY_TEXT = [
  "reliability-truncation-note",
  "reliability-over-time-axis",
];

// Where there is no report, only the load state stands: an empty chart and two
// empty panels would say nothing under it (STD-07 R13).
function showReliabilityReport(shown) {
  for (const id of ["reliability-breakdown-panel", "reliability-activities-panel"]) {
    const node = $(id);
    if (node) node.hidden = !shown;
  }
  const chart = $("reliability-over-time")?.parentElement;
  if (chart) chart.hidden = !shown;
}

function retireReliabilityReport() {
  lastReliabilityPayload = null;
  showReliabilityReport(false);
  for (const id of RELIABILITY_REPORT) {
    const node = $(id);
    if (node) syncNodes(node, []);
  }
  for (const id of RELIABILITY_TEXT) {
    const node = $(id);
    if (node) node.textContent = "";
  }
  const truncNote = $("reliability-truncation-note");
  if (truncNote) truncNote.style.display = "none";
  for (const id of ["reliability-meta", "reliability-count"]) {
    const node = $(id);
    if (node) node.textContent = "—";
  }
  const badge = $("reliability-scope-badge");
  if (badge) badge.hidden = true;
}

let reliabilityReportScope = null;

onWorkspaceChange(() => {
  reliabilityReportScope = null;
  retireReliabilityReport();
});

function reliabilityPath() {
  const rel = reliabilityWindowFor(getWindow());
  return `/api/metrics/reliability?window=${encodeURIComponent(rel.window)}`;
}

function syncReliabilityScope(path = reliabilityPath()) {
  const scope = `${getWorkspaceRevision()}\0${path}`;
  if (reliabilityReportScope === scope) return;
  reliabilityReportScope = scope;
  retireReliabilityReport();
}

// `reliability-status` holds only the panel's load state: a cold load reads
// "Loading…" and a failed read says so, instead of leaving four blank panels
// under a green connection line. A same-scope refresh keeps the report under
// "Refreshing…" or "Refresh failed; showing stale data".
function fetchAndRenderReliability() {
  const rel = reliabilityWindowFor(getWindow());
  const path = `/api/metrics/reliability?window=${encodeURIComponent(rel.window)}`;
  syncReliabilityScope(path);
  return requestPanel("reliability-status", path, async () => {
    const payload = await fetchJson(path);
    if (!payload || !payloadHonorsWindow(payload, rel.window)) {
      throw new Error(`Reliability payload window ${(payload?.window || {}).label || "missing"} did not match requested ${rel.window}`);
    }
    return payload;
  }, renderReliability, "reliability-count");
}

// Idempotent attach, matching the scoreboard selector's contract. The scope
// listener is added after the shared one, so it sees the new window and
// retires the old report on the change itself, not when the next read starts.
function wireReliabilityWindowSelector() {
  const selector = $("reliability-window-selector");
  const fresh = selector && selector.dataset.wired !== "true";
  wireWindowSelector("reliability-window-selector", { allowAll: false });
  if (!fresh) return;
  for (const type of ["click", "keydown"]) selector.addEventListener(type, () => syncReliabilityScope());
}

export {
  renderReliability,
  fetchAndRenderReliability,
  wireReliabilityWindowSelector,
  getReliabilityWindow,
  describeRate,
  RELIABILITY_WINDOWS,
  DEFAULT_RELIABILITY_WINDOW,
};
