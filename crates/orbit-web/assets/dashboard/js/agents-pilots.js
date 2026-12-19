// Observe › Agents › Pilots: the role panel, how well each pilot's assessed
// tiers ordered the work. The observed tier ranks the window's assessed tasks
// by implementation cost relative to each task's implementing model's median
// cost (for models with at least two priced tasks and a positive median) and
// cuts the ranking in the proportions the pilots assigned, so each row's
// matrix compares assessed tier against within-model cost tier rather than
// crew-routing price gaps between models. The diagonal is the
// calibration term; above it the pilot assessed too easy, below it too hard.
// The counts are the rows' shown-not-scored `tier_matrix` stat. The banner
// says when the missed-scope-block source did not run in the window, so its
// zero is not read as no misses. Every node is built with `el()`.

import { el, pinnedInfoHint } from './common.js';

const TIER_LABELS = { low: "Low", medium: "Medium", hard: "Hard", xhard: "Xhard" };

function matrixOf(row) {
  const stat = (Array.isArray(row.stats) ? row.stats : []).find((entry) => entry.key === "tier_matrix");
  const value = stat && stat.value;
  return value && Array.isArray(value.tiers) && Array.isArray(value.rows) ? value : null;
}

const count = (value) => (typeof value === "number" && Number.isFinite(value) ? value : 0);
const label = (tier) => TIER_LABELS[tier] || tier;

function matrixTable(row, matrix) {
  const caption = `${row.label || row.model}: assessed tier by observed tier`;
  const header = (text, scope, className = "") => {
    const cell = el("th", { class: className, text });
    cell.setAttribute("scope", scope);
    return cell;
  };
  const head = el("tr", {}, [
    header("Assessed ↓ · observed →", "col"),
    ...matrix.tiers.map((tier) => header(label(tier), "col", "agents-num")),
  ]);
  const body = matrix.rows.map((line, assessed) => {
    const tr = el("tr", {}, [
      header(label(line.assessed), "row"),
      ...matrix.tiers.map((tier, observed) => {
        const value = count(line.observed && line.observed[observed]);
        const place = assessed === observed ? "on" : assessed < observed ? "easy" : "hard";
        const cell = el("td", { class: `agents-num agents-tier-cell is-${place}${value ? "" : " is-zero"}`, text: String(value) });
        cell.dataset.assessed = line.assessed;
        cell.dataset.observed = tier;
        return cell;
      }),
    ]);
    tr.dataset.tier = line.assessed;
    return tr;
  });
  return el("table", { class: "agents-table agents-tier-matrix" }, [
    el("caption", { class: "visually-hidden", text: caption }),
    el("thead", {}, [head]),
    el("tbody", {}, body),
  ]);
}

// A wide matrix scrolls inside its own focusable frame at narrow widths.
function scroller(row, matrix) {
  const wrap = el("div", { class: "agents-table-wrap", role: "region", "aria-label": `${row.label || row.model} tier matrix` }, [matrixTable(row, matrix)]);
  wrap.tabIndex = 0;
  return wrap;
}

function card(row, matrix) {
  const placed = count(matrix.placed);
  const summary = el("dl", { class: "agents-tier-counts" }, [
    ["On tier", count(matrix.on_tier), "on"],
    ["Too easy", count(matrix.too_easy), "easy"],
    ["Too hard", count(matrix.too_hard), "hard"],
    ["Not placed", count(matrix.not_placed), "unplaced"],
  ].flatMap(([text, value, key]) => {
    const dd = el("dd", { text: String(value) });
    dd.dataset.count = key;
    return [el("dt", { text }), dd];
  }));
  const node = el("article", { class: `card card-dense agents-tier-card${row.below_support ? " agents-row-below" : ""}` }, [
    el("h4", {}, [
      el("span", { class: "agents-tier-crew", text: row.label || row.model }),
      el("span", { class: "agents-model", text: (row.crews || [row.crew]).join(", ") }),
    ]),
    placed
      ? scroller(row, matrix)
      : el("p", { class: "agents-muted", text: "No task was placed. Tasks stay unplaced without a tier, a priced implementation, an implementing model with a usable median, or when equal model-relative ratios span a tier cut." }),
    summary,
  ]);
  node.dataset.row = `${row.model}\0${row.reasoning_effort ?? "provider_default"}\0${row.crew || ""}`;
  return node;
}

function render({ rows }) {
  const cards = rows.map((row) => [row, matrixOf(row)]).filter(([, matrix]) => matrix);
  return [
    cards.length
      ? el("div", { class: "agents-tier-cards" }, cards.map(([row, matrix]) => card(row, matrix)))
      : el("p", { class: "agents-cost-empty", text: "No row has an assessed tier in this window." }),
  ];
}

// Block triage is what records a missed scope block; without one of its
// records in the window the term reads 0 because nothing measured it.
function banner({ scorecard }) {
  const source = scorecard && scorecard.sources && scorecard.sources.missed_scope_blocks;
  if (!source || source.available !== false) return null;
  const node = el("p", {}, [
    el("strong", { text: "Missed scope blocks unmeasured" }),
    pinnedInfoHint(source.detail || "No blocked-task triage record in this window, so the term reads 0."),
  ]);
  node.dataset.source = "missed_scope_blocks";
  return node;
}

const HOW = [
  "Tier calibration: the observed tier ranks placed tasks by implementation cost relative to their implementing model's median cost (basis: cost_relative_to_model_median), cutting the ranking in the proportions the pilots assigned. Normalizing within each model removes crew-routing price gaps between cheap and expensive models. Tasks without a tier, a priced implementation, a single recorded implementing model across all attempts (so a missing model on any attempt, or a retry that switches models, excludes the task), or a model with at least two priced tasks and a positive median are not placed, and neither are tasks whose equal model-relative ratios span a tier cut.",
  "Warnings: an assessment holds when a finding holds promotion; advisory findings never do. A held assessment is confirmed when, before approval, someone other than the pilot or Orbit edits the description or acceptance criteria, or the task is rejected or archived, or when an unedited approval's delivery then blocks or is rejected. It is dismissed when the unedited approval is done with no block. An approval after a field edit that names no document (a dependency, tag or context change) is excluded, as are superseded and pending assessments.",
  "A clean assessment whose task is promoted and later blocked on a decision that blocked-task triage proposed is a missed scope block. Confirmed, dismissed and missed warnings are rated per 100 settled assessments, held or clean, and stay provisional below the window's warning minimum support.",
];

function explainedCostRanking(scorecard) {
  const explained = scorecard && scorecard.observed_tier && scorecard.observed_tier.cost_ranking_model_explained;
  return typeof explained === "number" && Number.isFinite(explained) ? explained : null;
}

const hint = ({ scorecard } = {}) => {
  const explained = explainedCostRanking(scorecard);
  const routingNote = explained !== null
    ? ` Among the window's priced assessed tasks with a recorded tier and a single recorded implementing model, ${Math.round(explained * 100)}% of the raw cost ranking is associated with the implementing model. This cohort precedes placement's model-median filter, so it also includes tasks placement leaves unplaced, and as an association it does not isolate an effect of complexity-based routing.`
    : ` The implementing-model association is withheld when fewer than two such tasks are priced or all their costs tie.`;
  return `Rows are the tier each task was assessed at; columns are the tier its implementation cost relative to its implementing model's median cost placed it in, after cutting the window's ranking in the proportions the pilots assigned. Normalizing within each model removes crew-routing price gaps between cheap and expensive models.${routingNote} The diagonal earns tier calibration. Too easy: assessed below the observed tier. Too hard: assessed above it. Tasks without a tier, a priced implementation, a single recorded implementing model across all attempts (so a missing model on any attempt, or a retry that switches models, excludes the task), or at least two priced tasks on that model (with a positive median) are not placed, and neither are tasks whose equal model-relative ratios span a tier cut.`;
};

const hash = ({ scorecard } = {}) => explainedCostRanking(scorecard);

export const pilotsPanel = { title: "Tier calibration", hint, hash, render, banner, how: HOW };
