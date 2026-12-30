// Orbit dashboard Knowledge › Decisions: closed decision requests, read-only.
// The list is the summary projection of `GET /api/decisions` (state, gate and
// text filters, served server-side); the detail pane reads one request from
// `GET /api/decisions/<id>`. Nothing here answers, reverses or re-opens a
// request: an open one is answered on its task, so only closed ones are
// listed, and an earlier answer is shown as evidence with no authority.

import { recordActorValue } from './record-actor.js';
import { createFilterFold } from './filter-fold.js';
import { recommendationMark } from './decision-act.js';
import {
  el, enableRovingRows, fetchJson, formatAge, formatDateTime, getWorkspaceRevision, isAggregateView,
  isPanelPoll, makeCopyButton, makeRowDisclosure, onWorkspaceChange,
  renderPanelPlaceholder, requestPanel, syncNodes, truncate,
} from './common.js';

// A render bound for the rows already fetched, as the Frictions list has.
const PAGE_SIZE = 8;
// The API's largest page. The list asks for this many and follows `offset`
// when `truncated` says more matches remain. The on-screen pager is PAGE_SIZE.
const LIST_LIMIT = 200;
// A linked row, a same-topic read and a refresh of pages already on screen
// stop after this many API pages and say that older rows were not read.
const MAX_API_PAGES = 25;
const ACCORDION_QUERY = "(max-width: 1000px)";

// A question with its own options, or a right the operator granted.
const QUESTION_GATES = ["agent_request", "plugin_request", "resident_authority", "script_grant", "act_request", "consensus_call", "consensus_decision"];
// What to do with one held task.
const HANDLING_GATES = ["block_triage", "pilot_admission", "proposed_approval", "review_approval", "model_answer_review"];
const KIND_GATES = { questions: QUESTION_GATES, handling: HANDLING_GATES, all: [] };
const STATE_FILTERS = {
  answered: ["answered"],
  lapsed: ["superseded", "expired"],
  closed: ["answered", "superseded", "expired"],
};
const GATE_LABEL = {
  agent_request: "Question",
  plugin_request: "Plugin request",
  resident_authority: "Resident grant",
  script_grant: "Script grant",
  act_request: "Act request",
  consensus_call: "Consensus call",
  consensus_decision: "Consensus decision",
  block_triage: "Block triage",
  pilot_admission: "Pilot admission",
  proposed_approval: "Proposed approval",
  review_approval: "Review approval",
  model_answer_review: "Model answer review",
};
const STATE_TONE = { answered: "success", open: "warning", superseded: "muted", expired: "muted" };

const accordionMedia = window.matchMedia(ACCORDION_QUERY);
const $ = (id) => document.getElementById(id);

const view = {
  state: "answered",
  kind: "questions",
  q: "",
  page: 0,
  items: [],
  total: 0,
  warnings: 0,
  // Raw rows already requested. Duplicates from a shifted later page are not
  // drawn, but the next read still starts after them.
  nextOffset: 0,
  truncated: false,
  paging: false,
  pageError: null,
  listSeq: 0,
  scope: null,
  activeId: null,
  // An id the address names, until the list that may hold it has loaded.
  pendingId: null,
  // Keeps the list from falling back to its first row after an address named
  // a request that is not there; the next selection or filter lifts it.
  noDefault: false,
  // The request on screen: { id, revision, status, request, same, sameStatus }.
  detail: null,
  detailSeq: 0,
  // The last list read failed with no rows to show. A linked request still
  // paints from its own read, and the list stays out of the way.
  listFailed: false,
  // The last list read failed, with or without rows on screen.
  readFailed: false,
};

let ctx = {};

export function gateLabel(gate) {
  const name = typeof gate === "string" ? gate : "";
  return GATE_LABEL[name] || name.replaceAll("_", " ") || "Decision";
}

// Request ids in an address are untrusted input: keep only id-shaped values.
function parseRequestId(value) {
  const id = String(value || "").trim();
  return /^[\w.-]{1,64}$/.test(id) ? id : null;
}

/// Select the request an address names. An unusable id selects nothing.
export function setDecisionSelection(value) {
  const id = parseRequestId(value);
  view.pendingId = id;
  view.noDefault = !id;
  if (!id) {
    view.activeId = null;
    view.detail = null;
  }
}

/// The hash route of the Decisions view on screen, without the leading `#`.
export function decisionRoute() {
  const id = view.pendingId || view.activeId;
  return id ? `knowledge/decisions/${encodeURIComponent(id)}` : "knowledge/decisions";
}

function syncAddress() {
  if (!ctx.isActive?.()) return;
  if (typeof window.history?.replaceState !== "function") return;
  const hash = `#${decisionRoute()}`;
  if (window.location.hash === hash) return;
  window.history.replaceState(window.history.state, "", hash);
  ctx.recordRoutedHref?.();
}

function listPath(extra = {}) {
  const params = new URLSearchParams();
  params.set("projection", "summary");
  params.set("state", (extra.states || STATE_FILTERS[view.state]).join(","));
  const gates = extra.gates || KIND_GATES[view.kind];
  if (gates.length > 0) params.set("gate", gates.join(","));
  if (extra.topic) params.set("topic", extra.topic);
  else if (view.q) params.set("q", view.q);
  params.set("limit", String(extra.limit || LIST_LIMIT));
  if (extra.offset > 0) params.set("offset", String(extra.offset));
  return `/api/decisions?${params.toString()}`;
}

function moreRemain() {
  return view.truncated === true;
}

function pageCountOf(count) {
  return Math.max(1, Math.ceil(count / PAGE_SIZE));
}

// One API page. `extra` overrides the list filters (a same-topic read);
// `offset` is how many matching rows that query has already returned.
async function fetchDecisionPage(extra, offset) {
  const payload = await fetchJson(listPath({ ...extra, offset, limit: LIST_LIMIT }));
  const items = Array.isArray(payload && payload.items) ? payload.items : [];
  const total = Number(payload && payload.total);
  return {
    items,
    total: Number.isFinite(total) ? total : offset + items.length,
    truncated: Boolean(payload && payload.truncated),
    warnings: Array.isArray(payload && payload.warnings) ? payload.warnings.length : 0,
  };
}

function takeNew(into, seen, items) {
  let added = 0;
  for (const item of items) {
    if (!item || typeof item.id !== "string" || !item.id || seen.has(item.id)) continue;
    seen.add(item.id);
    into.push(item);
    added += 1;
  }
  return added;
}

// Read until `span` rows have been requested, `findId` is among them, or the
// API reports no further page. `untilEnd` keeps going for a same-topic read.
// A truncated page that returns nothing is a stuck cursor.
async function readDecisionPages({ span = 0, findId = null, extra = {}, untilEnd = false } = {}) {
  const items = [];
  const seen = new Set();
  let offset = 0;
  let total = 0;
  let truncated = false;
  let warnings = 0;
  const want = Math.max(LIST_LIMIT, span);
  for (let page = 0; page < MAX_API_PAGES; page += 1) {
    let read;
    try {
      read = await fetchDecisionPage(extra, offset);
    } catch (error) {
      if (items.length === 0) throw error;
      return { items, total, truncated: true, warnings, nextOffset: offset, partial: true };
    }
    total = read.total;
    warnings = read.warnings;
    truncated = read.truncated;
    if (truncated && read.items.length === 0) {
      if (items.length === 0) throw new Error("The decision list page did not advance.");
      return { items, total, truncated: true, warnings, nextOffset: offset, partial: true };
    }
    takeNew(items, seen, read.items);
    offset += read.items.length;
    if (read.items.length === 0 || !truncated) break;
    if (untilEnd) continue;
    const covered = offset >= want;
    const found = Boolean(findId) && seen.has(findId);
    if (findId ? found && covered : covered) break;
  }
  return { items, total, truncated, warnings, nextOffset: offset, partial: false };
}

function applyPages(read) {
  view.items = read.items;
  view.total = read.total;
  view.warnings = read.warnings;
  view.truncated = read.truncated === true;
  view.nextOffset = read.nextOffset;
  view.pageError = read.partial ? "The next page could not be read." : null;
  view.paging = false;
}

// The next API page, appended. Returns how many new rows were drawn.
// A shifted page can repeat rows already on screen; a few empty overlaps
// are skipped so one Next still reaches an older row.
async function loadMore() {
  if (view.paging || !moreRemain()) return 0;
  const seq = view.listSeq;
  const revision = getWorkspaceRevision();
  view.paging = true;
  view.pageError = null;
  paintPagination(windowOf(view.items));
  try {
    let added = 0;
    for (let attempt = 0; attempt < 3 && added === 0 && moreRemain(); attempt += 1) {
      const read = await fetchDecisionPage({}, view.nextOffset);
      if (seq !== view.listSeq || revision !== getWorkspaceRevision()) return 0;
      if (read.truncated && read.items.length === 0) {
        throw new Error("The decision list page did not advance.");
      }
      const seen = new Set(view.items.map((item) => item.id));
      added += takeNew(view.items, seen, read.items);
      view.nextOffset += read.items.length;
      view.total = read.total;
      view.warnings = read.warnings;
      view.truncated = read.truncated;
      if (read.items.length === 0) break;
    }
    return added;
  } catch {
    if (seq === view.listSeq && revision === getWorkspaceRevision()) {
      view.pageError = "The next page could not be read.";
    }
    return 0;
  } finally {
    if (seq === view.listSeq && revision === getWorkspaceRevision()) view.paging = false;
  }
}

function kindOf(gate) {
  return QUESTION_GATES.includes(gate) ? "questions" : "handling";
}

function stateFilterOf(state) {
  return state === "answered" ? "answered" : "lapsed";
}

function paintFilterControls() {
  const state = $("decisions-state-filter");
  const kind = $("decisions-kind-filter");
  const search = $("decisions-search");
  if (state) state.value = view.state;
  if (kind) kind.value = view.kind;
  if (search && search.value !== view.q) search.value = view.q;
  summarizeFilters();
}

// On a phone the two selects fold behind one button that says what is set.
let filterFold = null;

function wireDecisionFold() {
  const panel = $("decisions-panel");
  const search = $("decisions-search");
  if (filterFold || !panel || !search) return;
  filterFold = createFilterFold(panel);
  search.after(filterFold.button(["decisions-state-control", "decisions-kind-control"]));
  summarizeFilters();
}

function summarizeFilters() {
  const chosen = (id) => $(id)?.selectedOptions?.[0]?.textContent || "";
  filterFold?.summarize([
    chosen("decisions-state-filter"),
    view.kind === "questions" ? "" : chosen("decisions-kind-filter"),
  ].filter(Boolean));
}

// A request the filters in view exclude widens them to its state and kind, so
// the list holds it; the text filter yields to the link too. An open request
// is never listed, so it changes nothing.
function widenFiltersTo(request) {
  if (!request || request.state === "open") return;
  if (!STATE_FILTERS[view.state].includes(request.state)) view.state = stateFilterOf(request.state);
  const gates = KIND_GATES[view.kind];
  if (gates.length > 0 && !gates.includes(request.gate)) view.kind = kindOf(request.gate);
  view.q = "";
  paintFilterControls();
}

async function readDetail(id) {
  const revision = getWorkspaceRevision();
  const kept = view.detail;
  if (kept && kept.id === id && kept.revision === revision && kept.status === "ready" && kept.request.state !== "open") {
    return kept;
  }
  let request;
  try {
    request = await fetchJson(`/api/decisions/${encodeURIComponent(id)}`);
  } catch (error) {
    return { id, revision, status: error.status === 404 ? "missing" : "error", error };
  }
  const detail = { id, revision, status: "ready", request, same: [], sameStatus: "ready", sameTruncated: false };
  if (request.topic) {
    try {
      const read = await readDecisionPages({
        extra: { topic: request.topic, states: STATE_FILTERS.closed, gates: [] },
        untilEnd: true,
      });
      detail.same = read.items.filter((item) => item.id !== id);
      detail.sameTruncated = read.truncated === true || read.partial === true;
      detail.sameStatus = read.partial ? "partial" : "ready";
    } catch {
      detail.sameStatus = "error";
      detail.sameTruncated = false;
    }
  }
  return detail;
}

// Read the request `id` and paint it. A reply for a request no longer selected
// (or a workspace since left) is dropped and returns null, so a caller never
// acts on another workspace's data.
async function loadDetail(id) {
  const seq = ++view.detailSeq;
  const revision = getWorkspaceRevision();
  if (!(view.detail && view.detail.id === id && view.detail.status === "ready")) {
    view.detail = { id, revision, status: "loading" };
    paintDetail();
  }
  const detail = await readDetail(id);
  if (seq !== view.detailSeq || revision !== getWorkspaceRevision()) return null;
  view.detail = detail;
  paintDetail();
  return detail;
}

function questionOf(row) {
  return row.summary || `${gateLabel(row.gate)} · ${row.task_id}`;
}

function answeredLine(row) {
  if (row.answer) return row.answer.label;
  return row.state === "open" ? "Open" : row.state;
}

function renderRow(row, expanded, accordion) {
  const title = questionOf(row);
  const detailId = `decision-accordion-${row.id}`;
  const open = el("button", { class: "title", text: title });
  const chosen = row.answer
    ? el("span", { class: "decision-chosen", text: row.answer.label, title: `Chosen: ${row.answer.id}` })
    : el("span", { class: "pill", "data-tone": STATE_TONE[row.state] || "muted", text: row.state });
  const when = row.answered_at || row.raised_at;
  const node = el("div", { class: "knowledge-row decision-row", title }, [
    el("div", { class: "top" }, [
      el("span", { class: "id", text: row.id, title: row.id }),
      el("span", { class: "spacer" }),
      el("span", { class: "when", text: formatDateTime(when), title: formatAge(when) }),
      accordion ? el("span", { class: "friction-row-toggle", text: expanded ? "▾" : "▸" }) : null,
    ]),
    open,
    el("div", { class: "meta" }, [
      chosen,
      ...(row.off_recommendation ? [
        el("span", { class: "badge", "data-tone": "warning", text: "Not the recommended option" }),
      ] : []),
      ...(row.topic ? [el("span", { class: "badge mono", text: row.topic, title: row.topic })] : []),
      el("span", { class: "decision-gate", text: gateLabel(row.gate) }),
      el("span", { text: row.task_id }),
    ]),
  ]);
  node.dataset.key = `decision-${row.id}`;
  // syncNodes keeps a mounted row whose hash is unchanged, so the hash holds
  // every field the row paints.
  node.dataset.hash = JSON.stringify({ row, accordion, expanded });
  if (expanded) node.classList.add("active");
  const toggle = () => {
    view.pendingId = null;
    view.noDefault = false;
    if (accordion && expanded) {
      view.activeId = null;
      view.detail = null;
      view.detailSeq += 1;
      renderList();
      return;
    }
    select(row.id);
  };
  makeRowDisclosure(node, open, accordion
    ? { expanded, controls: detailId, onToggle: toggle }
    : { controls: "decision-detail", current: expanded, onToggle: toggle });
  return node;
}

function select(id) {
  view.activeId = id;
  view.pendingId = null;
  view.noDefault = false;
  renderList();
  syncAddress();
  loadDetail(id).catch(console.error);
}

function windowOf(items) {
  const pageCount = pageCountOf(items.length);
  view.page = Math.min(Math.max(view.page, 0), pageCount - 1);
  const start = view.page * PAGE_SIZE;
  return { fetched: items.length, pageCount, start, visible: items.slice(start, start + PAGE_SIZE) };
}

function paintCount(portion) {
  const count = $("decisions-count");
  if (!count) return;
  const available = view.total;
  const shown = portion.visible.length;
  if (shown === 0) {
    count.textContent = `0/${available}`;
    count.title = `Showing 0 of ${available} closed decisions`;
    return;
  }
  const from = portion.start + 1;
  const to = portion.start + shown;
  count.textContent = portion.fetched > PAGE_SIZE || moreRemain() ? `${from}–${to}/${available}` : `${shown}/${available}`;
  count.title = moreRemain()
    ? `Showing ${from}–${to} of ${portion.fetched} loaded closed decisions; ${available} in total`
    : `Showing ${from}–${to} of ${available} closed decisions`;
}

function markPageButton(button, enabled) {
  button.setAttribute("aria-disabled", enabled ? "false" : "true");
  button.classList.toggle("is-disabled", !enabled);
}

function paintPagination(portion) {
  const nav = $("decisions-pagination");
  const previous = $("decisions-previous");
  const next = $("decisions-next");
  const status = $("decisions-page-status");
  if (!nav || !previous || !next || !status) return;
  const more = moreRemain();
  const paged = portion.fetched > PAGE_SIZE || more || view.page > 0;
  nav.hidden = !paged;
  if (!paged) return;
  const from = portion.start + 1;
  const to = portion.start + portion.visible.length;
  if (view.paging) status.textContent = "Loading…";
  else if (view.pageError) status.textContent = view.pageError;
  else status.textContent = `${from}–${to} of ${view.total || portion.fetched}`;
  nav.title = more
    ? `Loaded ${portion.fetched} of ${view.total} decision requests`
    : `Decision requests ${from}–${to} of ${portion.fetched}`;
  markPageButton(previous, !view.paging && view.page > 0);
  markPageButton(next, !view.paging && (view.page < portion.pageCount - 1 || more));
  const focused = document.activeElement;
  if (focused && focused.getAttribute("aria-disabled") === "true" && nav.contains(focused)) {
    const fallback = [previous, next].find((button) => button.getAttribute("aria-disabled") !== "true");
    if (fallback) fallback.focus();
  }
}

function paintWarnings() {
  const node = $("decisions-warnings");
  if (!node) return;
  node.hidden = view.warnings === 0;
  node.textContent = view.warnings === 0
    ? ""
    : `Partial list: ${view.warnings} ${view.warnings === 1 ? "warning" : "warnings"}, some tasks could not be read.`;
}

function emptyText() {
  const kind = view.kind === "all" ? "" : view.kind === "questions" ? "question or grant " : "task handling ";
  const state = view.state === "answered" ? "answered" : view.state === "lapsed" ? "superseded or expired" : "closed";
  const match = view.q ? " match the current search." : ".";
  return `No ${state} ${kind}decision requests${match} These are decision requests, not design decisions.`;
}

export function renderList() {
  const body = $("decisions-body");
  if (!body) return;
  enableRovingRows(body);
  const accordion = accordionMedia.matches;
  const portion = windowOf(view.items);
  const bare = view.listFailed && view.items.length === 0;
  if (bare) {
    // No rows were read: keep the panel's own error note and show no counts.
    const nav = $("decisions-pagination");
    if (nav) nav.hidden = true;
    const warnings = $("decisions-warnings");
    if (warnings) warnings.hidden = true;
  } else {
    paintCount(portion);
    paintPagination(portion);
    paintWarnings();
  }
  const visible = portion.visible;

  // A request the list does not hold (an open one, or another filter's) stays
  // selected while its own read is on screen.
  const keepsLinked = Boolean(view.activeId) && view.detail !== null && view.detail.id === view.activeId;
  if (visible.length > 0 && !visible.some((row) => row.id === view.activeId) && !keepsLinked) {
    view.activeId = accordion || view.noDefault ? null : visible[0].id;
  }
  if (visible.length === 0 && !keepsLinked) view.activeId = null;
  syncAddress();

  const unlisted = accordion && keepsLinked && !visible.some((row) => row.id === view.activeId);
  const linkedSection = unlisted ? el("section", {
    id: `decision-accordion-${view.activeId}`,
    class: "decision-accordion-detail",
    "data-key": `decision-detail-${view.activeId}`,
    "aria-label": `Details for ${view.activeId}`,
  }) : null;

  if (visible.length === 0) {
    // A failed list has no rows to call empty: the panel's error note speaks.
    const empty = bare ? [] : [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: emptyText() }),
    ])];
    syncNodes(body, [...(linkedSection ? [linkedSection] : []), ...empty]);
    paintDetail(accordion);
    return;
  }

  const existing = new Map();
  for (const node of body.children) {
    if (node.dataset && node.dataset.key) existing.set(node.dataset.key, node);
  }
  const nodes = linkedSection ? [linkedSection] : [];
  for (const row of visible) {
    const expanded = view.activeId === row.id;
    nodes.push(renderRow(row, expanded, accordion));
    if (accordion && expanded) {
      const key = `decision-detail-${row.id}`;
      const section = existing.get(key) || el("section", { class: "decision-accordion-detail" });
      section.id = `decision-accordion-${row.id}`;
      section.dataset.key = key;
      section.setAttribute("aria-label", `Details for ${row.id}`);
      nodes.push(section);
    }
  }
  syncNodes(body, nodes);
  paintDetail(accordion);
}

// Paint the selected request into the pane, or into the section under its row
// in the one-column layout.
function paintDetail(accordion = accordionMedia.matches) {
  if (accordion) {
    const section = view.activeId ? document.getElementById(`decision-accordion-${view.activeId}`) : null;
    if (section) fillDetail(section, false);
    fillDetail($("decision-detail"), true, true);
    return;
  }
  fillDetail($("decision-detail"), true);
}

function emptyState(text, nodes = null) {
  return el("div", { class: "empty-state" }, [
    el("div", { class: "icon", text: "✧" }),
    el("div", { class: "text" }, nodes || [text]),
  ]);
}

function fillDetail(container, withCount, blank = false) {
  if (!container) return;
  const count = withCount ? $("decision-detail-count") : null;
  const detail = view.detail;
  const setCount = (text) => { if (count) count.textContent = text; };
  const pending = !blank && view.activeId !== null && !(detail && detail.id === view.activeId);
  const showing = !blank && detail && detail.id === view.activeId ? detail : null;
  if (pending) {
    setCount("-");
    syncNodes(container, [el("div", { class: "empty-state", role: "status" }, [
      el("div", { class: "text", text: "Loading…" }),
    ])]);
    return;
  }
  if (!showing) {
    setCount("-");
    syncNodes(container, [emptyState("No decision selected.")]);
    return;
  }
  if (showing.status === "loading") {
    setCount("-");
    syncNodes(container, [el("div", { class: "empty-state", role: "status" }, [
      el("div", { class: "text", text: "Loading…" }),
    ])]);
    return;
  }
  if (showing.status === "missing") {
    setCount("-");
    syncNodes(container, [emptyState(null, [
      "No decision ", el("code", { text: showing.id }), " in this workspace",
    ])]);
    return;
  }
  if (showing.status === "error") {
    setCount("-");
    syncNodes(container, [emptyState(`The decision could not be read: ${showing.error?.message || "request failed"}`)]);
    return;
  }
  setCount(showing.request.state || "-");
  paintRequest(container, showing);
}

function pill(text, tone) {
  return el("span", { class: "pill", "data-tone": tone, text });
}

function taskLink(taskId) {
  const open = el("button", {
    class: "mono task-delivery-relation",
    type: "button",
    text: taskId,
    "aria-description": `Open ${taskId}`,
  });
  open.addEventListener("click", (event) => {
    event.stopPropagation();
    ctx.openTask?.(taskId);
  });
  return open;
}

function metaRow(kind, label, value) {
  return el("div", { class: `property-row fact task-delivery-row ${kind}` }, [
    el("span", { class: "label", text: label }),
    value,
  ]);
}

function consensusSourceLabel(source) {
  if (!source || typeof source !== "object") return "";
  if (source.kind === "seat" && source.seat) return `seat ${source.seat}`;
  if (source.kind === "quorum_panel") return "quorum panel";
  if (source.kind === "election_incumbent_kept") return "election: incumbent kept";
  return "";
}

function answeredValue(resolution) {
  // The typed consensus source is authoritative; legacy provenance is the
  // fallback for pre-change records and ordinary decisions (as in the CLI).
  const origin = consensusSourceLabel(resolution.consensus_source) || resolution.provenance;
  const context = [origin, formatDateTime(resolution.answered_at)]
    .filter(Boolean).join(" · ");
  return recordActorValue(resolution.actor, resolution.answered_by || "unknown", context);
}

function buildOptions(request) {
  const chosenId = request.state === "answered" ? request.resolution?.answer_id : null;
  const answers = Array.isArray(request.answers) ? request.answers : [];
  const items = answers.map((answer) => {
    const chosen = chosenId === answer.id;
    const mark = recommendationMark(request, answer);
    const marks = [
      ...(chosen ? [el("span", { class: "badge", "data-tone": "accent", text: "Chosen" })] : []),
      ...(mark ? [el("span", { class: "badge", "data-tone": mark.checked ? "warning" : "muted", text: mark.label })] : []),
    ];
    return el("li", { class: chosen ? "decision-history-option chosen" : "decision-history-option" }, [
      el("div", { class: "decision-option-head" }, [el("span", { text: answer.label || answer.id }), ...marks]),
      answer.consequence
        ? el("div", { class: "decision-option-consequence", text: answer.consequence })
        : null,
    ]);
  });
  if (chosenId && !answers.some((answer) => answer.id === chosenId)) {
    items.push(el("li", { class: "decision-history-option chosen" }, [
      el("div", { class: "decision-option-head" }, [
        el("span", { text: chosenId }),
        el("span", { class: "badge", "data-tone": "accent", text: "Chosen" }),
      ]),
      el("div", { class: "decision-option-consequence", text: "This answer is no longer offered by the request." }),
    ]));
  }
  return items;
}

function buildSameTopic(detail) {
  const { request } = detail;
  const nodes = [el("h3", { class: "decision-section-title", text: "Same topic" })];
  if (detail.sameStatus === "error") {
    nodes.push(el("p", { class: "decision-empty-line", text: "Other requests with this topic could not be read." }));
    return nodes;
  }
  if (detail.same.length === 0 && !detail.sameTruncated) {
    nodes.push(el("p", { class: "decision-empty-line", text: `No other closed request has the topic ${request.topic}.` }));
    return nodes;
  }
  // The note leads the section. A list of a whole API page would push it
  // below the detail's own scroll, so the operator would not see the stop.
  if (detail.sameTruncated) {
    const text = detail.sameStatus === "partial"
      ? "Older requests with this topic could not be read."
      : "Older requests with this topic are not listed.";
    nodes.push(el("p", { class: "decision-empty-line", text }));
  }
  if (detail.same.length > 0) {
    nodes.push(el("ul", { class: "decision-same-topic" }, detail.same.map((row) => {
      const open = el("button", {
        class: "decision-topic-row",
        type: "button",
        "aria-description": `Open ${row.id}`,
      }, [
        el("span", { text: truncate(questionOf(row), 140) }),
        el("span", {
          class: "decision-topic-meta",
          text: `${answeredLine(row)}${row.off_recommendation ? " · not the recommended option" : ""} · ${formatDateTime(row.answered_at || row.raised_at)}`,
        }),
      ]);
      open.addEventListener("click", () => ctx.openRoute?.(`knowledge/decisions/${encodeURIComponent(row.id)}`));
      return el("li", {}, [open]);
    })));
  }
  return nodes;
}

function paintRequest(container, detail) {
  const { request } = detail;
  const resolution = request.state === "answered" ? request.resolution : null;
  container.dataset.decisionId = request.id;
  container.classList.add("decision-pane");

  const head = el("div", { class: "task-pane-head" }, [
    el("div", { class: "task-pane-bar" }, [
      makeCopyButton(request.id, { class: "id mono", description: "Copy decision request ID" }),
    ]),
    el("h2", { class: "task-pane-title", text: request.summary || `${gateLabel(request.gate)} · ${request.task_id}` }),
    el("div", { class: "task-levers" }, [
      pill(request.state || "unknown", STATE_TONE[request.state] || "unknown"),
      el("span", { class: "badge", text: gateLabel(request.gate) }),
      ...(request.topic ? [el("span", { class: "badge mono", text: request.topic, title: request.topic })] : []),
      ...(request.risk_tier ? [el("span", { class: "badge", text: `Risk: ${request.risk_tier}` })] : []),
    ]),
  ]);

  const rows = [
    metaRow("task relation", "Task", el("span", { class: "value task-delivery-relations" }, [taskLink(request.task_id)])),
    metaRow("raised", "Raised", recordActorValue(
      request.actor, request.filer || request.raised_by || "unknown", formatDateTime(request.raised_at),
    )),
  ];
  if (resolution) rows.push(metaRow("answered", "Answered", answeredValue(resolution)));

  const content = el("div", { class: "row-detail task-detail decision-content" });
  if (request.state === "open") {
    // The Task row below carries the link.
    content.append(el("p", { class: "decision-open-line", text: "Open: answer it on its task" }));
  }
  content.append(el("div", { class: "card card-flush card-raised task-delivery-card" }, rows));
  const options = buildOptions(request);
  if (options.length > 0) {
    content.append(el("h3", { class: "decision-section-title", text: "Offered answers" }), el("ul", { class: "decision-options" }, options));
  }
  const note = resolution && typeof resolution.note === "string" ? resolution.note.trim() : "";
  if (note) {
    content.append(el("h3", { class: "decision-section-title", text: "Note" }), el("p", { class: "decision-note-text", text: note }));
  }
  if (request.topic) content.append(...buildSameTopic(detail));

  syncNodes(container, [head, content]);
}

// ---- loading ---------------------------------------------------------------

function renderAggregate() {
  renderPanelPlaceholder("decisions-body");
  renderPanelPlaceholder("decision-detail");
  const count = $("decision-detail-count");
  if (count) count.textContent = "—";
  const nav = $("decisions-pagination");
  if (nav) nav.hidden = true;
  const warnings = $("decisions-warnings");
  if (warnings) warnings.hidden = true;
}

// Settle the address's request against the list just loaded: its page, then
// the row itself. One the list does not hold stays selected through its own
// read, which names it or says it is missing.
function settlePending(items) {
  const id = view.pendingId;
  if (!id) return;
  const index = items.findIndex((row) => row.id === id);
  if (index >= 0) view.page = Math.floor(index / PAGE_SIZE);
  view.activeId = id;
  view.noDefault = false;
  view.pendingId = null;
}

export async function fetchAndRenderDecisions() {
  if (isAggregateView()) {
    renderAggregate();
    return;
  }
  const linked = view.pendingId;
  // Claim the list before awaiting a linked detail, so an older list cannot
  // settle the new address while that detail is still in flight.
  let seq = linked ? ++view.listSeq : null;
  if (linked) view.paging = false;
  let linkedDetail = null;
  if (linked) {
    view.activeId = linked;
    linkedDetail = await loadDetail(linked);
    // Null: the reply was superseded or belongs to a workspace since left. The
    // newer load owns the filters and the list read.
    if (!linkedDetail || view.pendingId !== linked || seq !== view.listSeq) return;
    if (linkedDetail.status === "ready") widenFiltersTo(linkedDetail.request);
  }
  const scope = `${getWorkspaceRevision()}:${view.state}:${view.kind}:${view.q}`;
  // A tick must not replace pages the operator already loaded with the first
  // page, and re-reading every later page on each tick is the wrong cost.
  // After a failed read the tick does read, so the list is tried again.
  if (isPanelPoll() && !linked && !view.readFailed && view.scope === scope && view.nextOffset > LIST_LIMIT) return;
  if (seq === null) seq = ++view.listSeq;
  view.paging = false;
  const wanted = view.activeId;
  const span = view.scope === scope ? view.nextOffset : 0;
  const findId = linkedDetail && linkedDetail.status === "ready" && linkedDetail.request
    && linkedDetail.request.state !== "open" ? linked : null;
  try {
    await requestPanel("decisions-body", scope, () => readDecisionPages({ span, findId }), (payload) => {
      if (seq !== view.listSeq) return;
      view.listFailed = false;
      view.readFailed = false;
      if (scope !== view.scope) {
        view.scope = scope;
        view.page = 0;
      }
      applyPages(payload);
      settlePending(view.items);
      renderList();
    });
  } catch (error) {
    // The panel shows why the list failed. A request the address names was
    // read on its own, so it still paints: the one-column layout hosts it in
    // the list body, which only a render mounts.
    if (seq === view.listSeq) view.readFailed = true;
    if (linked && view.pendingId === linked && seq === view.listSeq) {
      if (scope !== view.scope) {
        view.items = [];
        view.total = 0;
        view.warnings = 0;
        view.nextOffset = 0;
        view.truncated = false;
        view.pageError = null;
        view.page = 0;
      }
      view.listFailed = true;
      renderList();
    }
    throw error;
  }
  if (seq !== view.listSeq) return;
  // A request chosen by the list, or still shown from the last read, reads once
  // the list has settled; a linked one was read above.
  const id = view.activeId;
  if (id && !isAggregateView() && (id !== wanted || !view.detail || view.detail.id !== id)) {
    await loadDetail(id);
  } else if (id && view.detail && view.detail.id === id && view.detail.status === "ready" && view.detail.request.state === "open") {
    await loadDetail(id);
  }
}

// ---- wiring ----------------------------------------------------------------

function refreshIfActive() {
  if (ctx.isActive?.()) fetchAndRenderDecisions().catch(console.error);
}

// A shared request id can exist in more than one workspace or host. Retire
// every value read during the previous visit before the next list can paint.
onWorkspaceChange(() => {
  const selected = view.pendingId || view.activeId;
  view.scope = null;
  view.items = [];
  view.total = 0;
  view.warnings = 0;
  view.nextOffset = 0;
  view.truncated = false;
  view.paging = false;
  view.pageError = null;
  view.listSeq += 1;
  view.page = 0;
  view.activeId = null;
  view.pendingId = selected;
  view.noDefault = Boolean(selected);
  view.detail = null;
  view.detailSeq += 1;
  view.listFailed = false;
  view.readFailed = false;
  renderList();
});

function resetSelection() {
  view.activeId = null;
  view.pendingId = null;
  view.noDefault = false;
  view.detail = null;
  view.detailSeq += 1;
}

async function stepPage(delta) {
  if (view.paging) return;
  const next = view.page + delta;
  if (next < 0) return;
  const seq = view.listSeq;
  if (next >= pageCountOf(view.items.length)) {
    if (delta < 0 || !moreRemain()) return;
    const added = await loadMore();
    if (seq !== view.listSeq) return;
    if (added === 0) {
      renderList();
      return;
    }
  }
  if (next >= pageCountOf(view.items.length)) return;
  view.page = next;
  view.activeId = null;
  view.detail = null;
  view.detailSeq += 1;
  renderList();
  const pane = document.querySelector('.tab-pane[data-tab="knowledge"]');
  if (pane) pane.scrollTop = 0;
  const id = view.activeId;
  if (id) loadDetail(id).catch(console.error);
}

/// Wire the Decisions controls once. `context`:
///   isActive()         whether Knowledge › Decisions is on screen
///   openTask(id)       open a task from the Task link
///   openRoute(route)   go to a dashboard route (a Same topic row)
///   recordRoutedHref() note the address this view rewrote in place
export function initDecisionHistory(context) {
  ctx = context || {};
  const search = $("decisions-search");
  if (search) {
    let debounce = null;
    search.addEventListener("input", (event) => {
      view.q = event.target.value.trim();
      resetSelection();
      if (debounce) clearTimeout(debounce);
      debounce = setTimeout(refreshIfActive, 200);
    });
  }
  const state = $("decisions-state-filter");
  if (state) {
    state.value = view.state;
    state.addEventListener("change", (event) => {
      view.state = STATE_FILTERS[event.target.value] ? event.target.value : "answered";
      summarizeFilters();
      resetSelection();
      refreshIfActive();
    });
  }
  const kind = $("decisions-kind-filter");
  if (kind) {
    kind.value = view.kind;
    kind.addEventListener("change", (event) => {
      view.kind = KIND_GATES[event.target.value] ? event.target.value : "questions";
      summarizeFilters();
      resetSelection();
      refreshIfActive();
    });
  }
  const previous = $("decisions-previous");
  const next = $("decisions-next");
  if (previous && next) {
    previous.addEventListener("click", () => {
      if (previous.getAttribute("aria-disabled") !== "true") stepPage(-1);
    });
    next.addEventListener("click", () => {
      if (next.getAttribute("aria-disabled") !== "true") stepPage(1);
    });
  }
  accordionMedia.addEventListener("change", () => renderList());
  wireDecisionFold();
}
