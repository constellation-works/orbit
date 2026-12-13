// Analytics › Metrics "Delivery friction" trend (ORB-18384): step and final
// recoveries, PR auto-fixes, merge conflicts, failed CI, cost and tokens in
// each bucket, as counts or as rates per task done in the bucket.
//
// The family picker and the complexity and crew filters are the endpoint's
// and refetch only this trend; the count/rate measure is local and redraws
// from the cached payload. The filters apply only to the families whose
// occurrences belong to a task; the payload says which. The window comes
// from the shared selector; chart drawing and tooltips stay in metrics.js,
// which passes its helpers in.

import { el, onWorkspaceChange } from './common.js';
import { COMPLEXITIES, axisScale, delta, option, previousLabel, trendSource, undatedNote } from './metrics-running.js';

const FAMILIES = [
  { key: "step_recovery", label: "Step recoveries", swatch: "c1" },
  { key: "final_recovery", label: "Final recoveries", swatch: "c2" },
  { key: "auto_fix", label: "PR auto-fixes", swatch: "c3" },
  { key: "merge_conflict", label: "Merge conflicts", swatch: "c4" },
  { key: "failed_ci", label: "Failed CI", swatch: "c5" },
  { key: "cost", label: "Cost", swatch: "c6" },
  { key: "tokens", label: "Tokens", swatch: "c7" },
];
const MEASURES = [["count", "Count"], ["rate", "Per done task"]];
const PART_LABELS = {
  recovered: "recovered", failed: "failed", resume: "resumed", settled: "settled", escalated: "escalated", other: "other",
  failed_checks: "failed checks", conflict: "conflict", landing_review: "landing review",
  pr_head: "PR heads", sweep_filing: "sweep filings", invocations: "invocations",
};

const filters = { families: ["step_recovery", "final_recovery", "auto_fix", "merge_conflict", "failed_ci"], complexity: "", crew: "" };
// Crew options come from the workspace's own tasks: another workspace may not
// have that crew, and a kept pick would filter its trend to empty.
onWorkspaceChange(() => {
  filters.crew = "";
});
/// Local view state.
export const frictionView = { measure: "count" };

const source = trendSource({
  path: "/api/diagnostics/delivery_friction",
  params(windowKey) {
    const query = new URLSearchParams({ since: windowKey, families: filters.families.join(",") });
    if (filters.complexity) query.set("complexity", filters.complexity);
    if (filters.crew) query.set("crew", filters.crew);
    return query;
  },
  accepts: (payload) => payload && payload.window && Array.isArray(payload.families),
  missingText: "This host answered without a delivery-friction trend.",
  notYetText: "This host's Orbit does not chart delivery friction yet. Upgrade it to see this trend.",
});

/// The endpoint query for `windowKey` under the current filters.
export const frictionQuery = source.query;
/// Fetch the trend for `windowKey`, fenced by metrics-running.js `trendSource`.
export const fetchFriction = source.fetch;
export const isCurrentFrictionPayload = source.isCurrent;

function compact(n) {
  const abs = Math.abs(n);
  if (abs >= 1e9) return `${(n / 1e9).toFixed(abs >= 1e10 ? 0 : 1)}B`;
  if (abs >= 1e6) return `${(n / 1e6).toFixed(abs >= 1e7 ? 0 : 1)}M`;
  if (abs >= 1e3) return `${(n / 1e3).toFixed(abs >= 1e4 ? 0 : 1)}k`;
  return Number.isInteger(n) ? String(n) : n.toFixed(abs >= 10 ? 1 : 2);
}

/// A family amount in its unit: "12", "$3.40", "1.2M tokens".
export function fmtAmount(unit, value) {
  if (value == null || !Number.isFinite(Number(value))) return "—";
  const n = Number(value);
  if (unit === "usd") return n >= 100 ? `$${Math.round(n).toLocaleString()}` : `$${n.toFixed(2)}`;
  return compact(n);
}

/// A family rate per done task: "0.42", "$1.10", "45k".
function fmtRate(unit, value) {
  if (value == null) return "—";
  if (unit === "usd") return `$${value.toFixed(2)}`;
  if (unit === "tokens") return compact(Math.round(value));
  return value >= 10 ? value.toFixed(1) : value.toFixed(2);
}

function tasksDone(n) {
  return `${n} ${n === 1 ? "task" : "tasks"} done`;
}

/// "12 invocations", or "" when nothing was left out. Only cost and tokens
/// carry `excluded_invocations`.
function excludedText(cell) {
  const n = cell && cell.excluded_invocations;
  return n > 0 ? `${n} ${n === 1 ? "invocation" : "invocations"}` : "";
}

/// Whether the cell holds a measured amount to show. A spend sum that leaves
/// invocations out is still a measurement when any covered invocation recorded
/// it, zero included; with none covered, nothing was measured and the sum is
/// unavailable. A cell that leaves nothing out always shows its sum.
export function hasMeasuredAmount(cell) {
  if (!(cell && cell.excluded_invocations > 0)) return true;
  return cell.covered_invocations === undefined ? cell.count > 0 : cell.covered_invocations > 0;
}

/// What an excluded invocation lacks, per unit.
function missingWhat(unit) {
  return unit === "usd" ? "no provider cost" : "uncovered tokens";
}

/// "3 of 10 invocations have no provider cost": the coverage a withheld rate
/// is judged by.
export function coverageText(unit, cell) {
  const excluded = cell && cell.excluded_invocations;
  if (!(excluded > 0)) return "";
  const all = excluded + (cell.covered_invocations || 0);
  return `${excluded} of ${all} ${all === 1 ? "invocation" : "invocations"}: ${missingWhat(unit)}`;
}

/// The filter row: the family multi-select, complexity and crew (each
/// refetches) and the count/rate measure (local).
export function frictionTools({ segGroup, windowKey, payload, rerender, onChange }) {
  const refetch = () => {
    // Clear to loading at once so the chart never shows the previous filter.
    onChange(null);
    source.refetch(windowKey, onChange);
  };
  const picker = el("div", { class: "mx-seg mx-seg-wrap", role: "group", "aria-label": "Metric families" }, FAMILIES.map((family) => {
    const on = filters.families.includes(family.key);
    const button = el("button", { class: on ? "mx-seg-btn on" : "mx-seg-btn", type: "button", "aria-pressed": on ? "true" : "false", "aria-description": on ? `Remove ${family.label}` : `Add ${family.label}` }, [
      el("span", { class: `mx-swatch mx-s-${family.swatch}`, "aria-hidden": "true" }),
      family.label,
    ]);
    button.addEventListener("click", () => {
      const next = on ? filters.families.filter((key) => key !== family.key) : [...filters.families, family.key];
      // The chart always keeps one family.
      if (!next.length) return;
      filters.families = FAMILIES.map((entry) => entry.key).filter((key) => next.includes(key));
      refetch();
    });
    return button;
  }));
  const complexity = el("select", { class: "mx-select", "aria-label": "Task complexity", title: "Narrows done tasks, auto-fixes, failed CI, cost and tokens" },
    COMPLEXITIES.map(([value, text]) => option(value, text, value === filters.complexity)));
  complexity.addEventListener("change", () => {
    filters.complexity = complexity.value;
    refetch();
  });
  const crews = (payload && payload.available_crews) || [];
  const crewOptions = [["", "All crews"], ...crews.map((entry) => [entry.crew, `${entry.crew} (${entry.tasks})`])];
  if (filters.crew && !crews.some((entry) => entry.crew === filters.crew)) crewOptions.push([filters.crew, filters.crew]);
  const crew = el("select", { class: "mx-select", "aria-label": "Task crew", title: "Narrows done tasks, auto-fixes, failed CI, cost and tokens" },
    crewOptions.map(([value, text]) => option(value, text, value === filters.crew)));
  crew.addEventListener("change", () => {
    filters.crew = crew.value;
    refetch();
  });
  return [
    picker,
    segGroup("Measure", MEASURES, frictionView.measure, (key) => {
      if (key === frictionView.measure) return;
      frictionView.measure = key;
      rerender();
    }),
    complexity,
    crew,
  ];
}

/// "auto-fix 3 failed checks · 1 conflict".
function partsText(unit, breakdown) {
  const entries = Object.entries(breakdown || {}).filter(([, value]) => value);
  if (entries.length < 2) return "";
  return entries.map(([key, value]) => `${fmtAmount(unit, value)} ${PART_LABELS[key] || key}`).join(" · ");
}

/// The trend model metrics.js draws: cards, chart, table, or an empty state.
export function frictionModel(payload, { windowKey, shown, bucketTitle, bucketWidthLabel }) {
  const blurb = "Delivery friction in each bucket: step and final recoveries, PR auto-fixes, merge conflicts and failed CI as distinct events, cost in USD and normalized tokens. Per done task divides by the tasks that reached done in the same bucket, so throughput changes do not dominate.";
  if (!payload) return { blurb, cards: [], empty: { title: "Loading delivery friction…", detail: "", noWiden: true } };
  if (payload.unavailable) return { blurb, cards: [], empty: { title: "Delivery friction unavailable", detail: payload.unavailable, noWiden: true } };

  const rate = frictionView.measure === "rate";
  const seconds = payload.window.bucket_seconds;
  const starts = payload.bucket_starts || [];
  const minDone = payload.min_done;
  const isShown = (key) => shown[key] !== false;
  const meta = (key) => FAMILIES.find((family) => family.key === key) || { key, label: key, swatch: "crew-other" };
  const families = payload.families.map((family) => ({ ...family, ...meta(family.family), label: family.label || meta(family.family).label }));
  const filtering = Boolean(payload.complexity || payload.crew);
  const valueOf = (family, cell) => (!hasMeasuredAmount(cell) ? null : (rate ? cell.rate : cell.count));
  const fmtValue = (family, value) => (rate ? fmtRate(family.unit, value) : fmtAmount(family.unit, value));

  const cards = families.map((family) => {
    const total = family.total;
    const priorRate = family.previous?.rate;
    const rateChange = rate && priorRate > 0 ? delta(total.rate, priorRate, "defects") : null;
    return {
      key: family.key,
      swatch: family.swatch,
      label: family.label,
      tag: filtering && !family.filtered ? "unfiltered" : "",
      on: isShown(family.key),
      value: fmtRate(family.unit, total.rate),
      sub: "per done task",
      delta: rateChange ? { ...rateChange, text: `${rateChange.text} vs ${previousLabel(windowKey)}` } : null,
      foot: coverageText(family.unit, total)
        ? `${tasksDone(total.denominator)} · ${coverageText(family.unit, total)}${total.rate_withheld ? " · rate withheld" : ""}`
        : tasksDone(total.denominator),
    };
  });

  const visible = families.filter((family) => isShown(family.key));
  const anyValue = families.some((family) => family.total.count > 0 || family.total.excluded_invocations > 0);
  if (!anyValue && !(payload.done && payload.done.total)) {
    return {
      blurb,
      cards,
      empty: { title: `No delivery friction or done tasks in the last ${windowKey === "all" ? "recorded history" : windowKey}`, detail: undatedNote(payload.done && payload.done.undated) || "" },
    };
  }

  // One axis when every drawn family shares a unit; otherwise each line is
  // scaled to its own peak and the tooltip carries the values.
  const units = new Set(visible.map((family) => family.unit));
  const shared = units.size <= 1;
  const peak = (family) => Math.max(0, ...family.points.map((point) => valueOf(family, point) || 0));
  const sharedMax = Math.max(0, ...visible.map(peak));
  // A non-positive peak draws a 0–1 axis; a peak below 1 keeps its own scale
  // (per-task rates are often fractions), so the floor is 0.
  const top = shared ? sharedMax : 100;
  const scale = axisScale(0, top > 0 ? top : 1, 0);
  const y = (value) => 100 - Math.min(Math.max(value, 0), scale.max) / scale.max * 100;
  const yTicks = [];
  const unit = shared ? [...units][0] || "events" : null;
  for (let v = 0; v <= scale.max; v += scale.step) {
    yTicks.push({ top: y(v), label: shared ? fmtValue({ unit }, v) : `${v}%` });
  }

  const notes = [
    `${bucketWidthLabel(seconds)}, aligned to the clock`,
    rate ? "per task done in the same bucket, by the recorded move to done" : "distinct occurrences; USD and tokens summed",
  ];
  if (rate && payload.done && payload.done.undated) notes.push(undatedNote(payload.done.undated));
  for (const family of visible) {
    const text = coverageText(family.unit, family.total);
    if (text) {
      notes.push(`${family.label}: ${text} are left out of the sums${rate ? ", so per-task rates are unavailable (—) where any are missing" : ""}`);
    }
  }
  if (!shared) notes.push("mixed units: each line is scaled to its own peak (axis = % of peak)");
  if (filtering) notes.push("complexity and crew narrow done tasks, auto-fixes, failed CI, cost and tokens; recoveries and conflicts stay unfiltered");

  return {
    blurb,
    cards,
    chart: {
      kind: "friction",
      buckets: starts.map((start) => ({ start })),
      seconds,
      yTicks,
      lines: visible.map((family) => {
        const top = shared ? 1 : peak(family);
        return {
          key: family.swatch,
          joined: rate,
          points: family.points.map((point, i) => {
            const value = valueOf(family, point);
            if (value == null) return null;
            const drawn = shared ? value : (top > 0 ? value / top * 100 : 0);
            return { i, y: y(drawn), hollow: point.sparse };
          }),
        };
      }),
      notes,
      hollowText: `hollow = sparse bucket: fewer than ${minDone} tasks done`,
      aria: `Delivery friction, ${rate ? "per done task" : "counts"}, window ${windowKey}: ${visible.map((family) => `${family.label} ${fmtValue(family, valueOf(family, family.total))}`).join(", ")}. Use the Table view for per-bucket values.`,
      tip: (index) => {
        const tip = { title: bucketTitle(starts[index], seconds, index === starts.length - 1), rows: [], foot: "count · tasks done · rate per done task" };
        let sparse = false;
        for (const family of families) {
          const point = family.points[index];
          sparse = sparse || point.sparse;
          const left = excludedText(point);
          tip.rows.push({
            key: family.swatch,
            name: family.label,
            value: `${hasMeasuredAmount(point) ? fmtAmount(family.unit, point.count) : "—"} · ${point.denominator} done · ${fmtRate(family.unit, point.rate)}/task${left ? ` · ${left} ${missingWhat(family.unit)}, not counted` : ""}`,
          });
        }
        const parts = families
          .map((family) => {
            const text = partsText(family.unit, family.points[index].breakdown);
            return text ? `${family.label}: ${text}` : "";
          })
          .filter(Boolean);
        if (parts.length) tip.extra = parts.join(" · ");
        if (sparse) tip.warn = `Sparse bucket: fewer than ${minDone} tasks done, so rates swing on a few tasks.`;
        return tip;
      },
    },
    table: {
      caption: `Delivery friction, count (rate per done task), tasks done · ${bucketWidthLabel(seconds)} · newest first · * = sparse bucket · †n = n cost or token invocations not counted, so no rate`,
      heads: [...families.map((family) => family.label), "Tasks done"],
      rows: starts.map((start, i) => {
        const done = payload.done ? payload.done.points[i] : 0;
        const sparse = families.some((family) => family.points[i].sparse);
        return {
          title: `${bucketTitle(start, seconds, i === starts.length - 1)}${sparse ? " *" : ""}`,
          cells: [
            ...families.map((family) => {
              const point = family.points[i];
              const left = excludedText(point);
              if (!point.count && !left && !(point.covered_invocations > 0)) return null;
              // No covered invocation means no spend was measured, not $0; a
              // covered zero is a measured zero.
              const measured = hasMeasuredAmount(point) ? fmtAmount(family.unit, point.count) : "—";
              return `${measured} (${fmtRate(family.unit, point.rate)})${left ? ` †${point.excluded_invocations}` : ""}`;
            }),
            String(done),
          ],
        };
      }).reverse(),
    },
  };
}
