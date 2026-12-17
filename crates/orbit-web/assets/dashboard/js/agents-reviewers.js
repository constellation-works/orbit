// Observe › Agents › Reviewers: the role panel, how each reviewer's settled
// reviews turned out, plus the provisional banner and the `accepts often`
// row tag. The outcomes are the rows' shown-not-scored `outcome_*` stats; the
// tag reads the `accepts_often` stat, the tier-compared accept rate
// (`compared_accept_rate`) 10 or more points above the other reviewers on
// tiers they also judged. The tag text quotes that rate and the other
// reviewers' rate (`peer_accept_rate`), not the all-reviews `accept_rate`.
// Neither enters the score. `how` adds
// how a review job's filed findings are judged and what an unjudged row is
// to "How the score works". Every node is built with `el()`.

import { el, pinnedInfoHint } from './common.js';

const OUTCOMES = [
  { key: "outcome_held_up", label: "Accepted and held up" },
  { key: "outcome_caught", label: "Caught a real problem" },
  { key: "outcome_false_alarm", label: "False alarm" },
  { key: "outcome_missed", label: "Missed a regression" },
  { key: "outcome_unresolved", label: "Unresolved" },
];
// Reviews at or after this cutoff can still be charged a `review_missed`
// regression (`roles/reviewers.rs`).
const MISS_LOOKBACK_DAYS = 14;

function statValue(row, key) {
  const stat = (Array.isArray(row.stats) ? row.stats : []).find((entry) => entry.key === key);
  return stat ? stat.value : null;
}

function outcomeCount(row, key) {
  const value = statValue(row, key);
  return typeof value === "number" ? value : 0;
}

function plural(count, one, many = `${one}s`) {
  return `${count} ${count === 1 ? one : many}`;
}

function render({ rows }) {
  const totals = rows.map((row) => OUTCOMES.reduce((sum, outcome) => sum + outcomeCount(row, outcome.key), 0));
  const largest = Math.max(1, ...totals);
  const legend = el("ul", { class: "agents-cause-legend" }, OUTCOMES.map((outcome) => el("li", {}, [
    el("span", { class: `agents-swatch agents-outcome-${outcome.key}`, "aria-hidden": "true" }),
    el("span", { text: outcome.label }),
  ])));
  const list = el("ul", { class: "agents-cause-rows" });
  rows.forEach((row, index) => {
    const total = totals[index];
    const bar = el("span", { class: "agents-cause-bar", role: "img" });
    bar.setAttribute("aria-label", OUTCOMES.map((outcome) => `${outcome.label} ${outcomeCount(row, outcome.key)}`).join(", "));
    for (const outcome of OUTCOMES) {
      const count = outcomeCount(row, outcome.key);
      if (!count) continue;
      const segment = el("span", {
        class: `agents-cause-seg agents-outcome-${outcome.key}`,
        title: `${outcome.label}: ${count}`,
        style: { width: `${(count * 100) / largest}%` },
      });
      segment.dataset.outcome = outcome.key;
      bar.append(segment);
    }
    const item = el("li", { class: row.below_support || row.unjudged ? "agents-cause-row agents-row-below" : "agents-cause-row" }, [
      el("span", { class: "agents-cause-name", text: row.label || row.model, title: `${row.label || row.model} · crews ${(row.crews || [row.crew]).join(", ")}` }),
      bar,
      el("span", { class: "agents-cause-total", text: plural(total, "review") }),
    ]);
    item.dataset.row = `${row.model}\0${row.reasoning_effort ?? "provider_default"}\0${row.crew || ""}`;
    list.append(item);
  });
  return [
    legend,
    list,
  ];
}

// While any review is in or exactly at the miss-lookback cutoff, a later
// regression can still lower the reviewer who accepted.
function banner({ scorecard }) {
  const provisional = scorecard && scorecard.provisional;
  if (typeof provisional !== "number" || provisional <= 0) return null;
  const units = (Array.isArray(scorecard.rows) ? scorecard.rows : []).reduce((sum, row) => sum + (statValue(row, "gate_reviews") ?? row.units ?? 0), 0);
  return el("p", {}, [
    el("strong", { text: "Provisional" }),
    el("span", { text: ` · ${provisional} of ${plural(units, "gate review")}` }),
    pinnedInfoHint(`${provisional === 1 ? "This review is" : "These reviews are"} in the inclusive ${MISS_LOOKBACK_DAYS}-day miss lookback, including gate settlements exactly ${MISS_LOOKBACK_DAYS} days before this scan. A later review_missed regression can still lower the score of the reviewer who accepted the gate.`),
  ]);
}

function rateText(value) {
  return typeof value === "number" && Number.isFinite(value) ? `${value}%` : "unreported";
}

function rowTags(row) {
  if (statValue(row, "accepts_often") !== true) return [];
  const rate = statValue(row, "compared_accept_rate");
  const peers = statValue(row, "peer_accept_rate");
  // The tag sits inside the ranking row's select button. A title would be a
  // native tooltip on that button (STD-07 §R41), and aria-label on a role-less
  // span is not announced. The compared rate is visible text, so sighted
  // readers and the button's accessible name both include it.
  const tag = el("span", {
    class: "badge", "data-tone": "warning",
    text: `accepts often · ${rateText(rate)} on shared tiers, peers ${rateText(peers)}`,
  });
  tag.dataset.tag = "accepts_often";
  return [tag];
}

const how = [
  "A finding a review job files as a task is judged by finding verification's verdict when there is one: CONFIRMED holds, REJECTED counts against the reviewer. Without a verdict its task's outcome judges it: a task that landed held, and a task still open is not judged yet. A task rejected or archived without landing costs nothing, since no task record says whether it was dropped as wrong, a duplicate, won't-fix or superseded.",
  "A row none of whose units is judged yet (no review gate settlement, and no filed finding with a verdict or a landed or dropped task) is unjudged: it has no score or rank, is tagged unjudged, is listed after every other row, and stays out of the fleet average.",
];

const hint = () => "Each settled review by how its verdict turned out. Accepting or rejecting more never moves a score; only verdicts that turned out right earn credit. Unresolved: not judged yet, incomplete, failed fixes or findings dropped unverified.";

export const reviewersPanel = { title: "How verdicts turned out", hint, render, banner, rowTags, how };
