// Orbit dashboard Knowledge › Frictions: the friction list (stats, status and
// text filters, paging, the one-column accordion), the selected friction and
// its address, and the fetch that feeds them. The detail pane itself is
// painted by friction-detail.js.

import {
  el, enableRovingRows, fetchJson, formatAge, formatBigInt, formatDateTime, getClockZone,
  isAggregateView, makeRowDisclosure, positiveIntParam, renderPanelPlaceholder, requestPanel,
  syncNodes, truncate,
} from './common.js';
import { FRICTION_STATUSES, paintFrictionDetail } from './friction-detail.js';

const FRICTION_LIMIT = positiveIntParam("frictions", 100);
// A render bound for records already fetched. FRICTION_LIMIT is only how
// many one request may return; painting all of them made the Knowledge pane
// many screens tall. Eight cards keep Previous and Next beside the filters.
const FRICTION_PAGE_SIZE = 8;

const DEFAULT_FRICTION_STATUS_FILTER = "active";
const FRICTION_ACCORDION_QUERY = "(max-width: 1000px)";
const frictionAccordionMedia = window.matchMedia(FRICTION_ACCORDION_QUERY);

const $ = (id) => document.getElementById(id);

let lastFrictionPayload = { stats: {}, tags: [], items: [] };
let activeFrictionId = null;
let frictionSearchQuery = "";
let frictionStatusFilter = DEFAULT_FRICTION_STATUS_FILTER;
let frictionPage = 0;
let frictionListScope = null;
// A friction the address names, until the list that may hold it has loaded:
// it then selects that friction on its page, or finds none. `frictionNoDefault`
// keeps the list from falling back to its first card after an address named a
// friction that does not exist; the next selection or filter change lifts it.
let pendingFrictionId = null;
let frictionNoDefault = false;

// Supplied by app.js through initFrictions:
//   isKnowledgeTab()    the Knowledge tab is on screen
//   isFrictionsView()   the Frictions sub-tab is on screen
//   openTask(id)        open a task from a task link
//   recordRoutedHref()  note the address this view rewrote in place
let ctx = {};

function knowledgeStatusPill(status) {
  const value = status || "active";
  return el("span", { class: "pill", "data-status": value, "data-tone": value === "active" ? "success" : null, text: value });
}

function knowledgeTagWrap(nodes) {
  const values = Array.isArray(nodes) ? nodes : [];
  return el("span", { class: "knowledge-tags" }, values.length > 0
    ? values
    : [el("span", { class: "badge", "data-tone": "muted", text: "-" })]);
}

function frictionTagNodes(tags = []) {
  const values = Array.isArray(tags) ? tags : [];
  if (values.length === 0) return [el("span", { class: "badge", "data-tone": "muted", text: "-" })];
  return values.map((tag) => el("span", { class: "badge mono", text: tag, title: tag }));
}

function paintFrictionStat(id, value) {
  const node = $(id);
  if (!node) return;
  node.textContent = formatBigInt(value);
  // Zero is a real count. The unknown state is only the unpainted placeholder.
  if (node.parentElement) delete node.parentElement.dataset.state;
}

function renderFrictionStats(stats = {}) {
  paintFrictionStat("friction-open-value", stats.open || 0);
  paintFrictionStat("friction-triaged-value", stats.triaged || 0);
  paintFrictionStat("friction-resolved-month-value", stats.resolved_this_month || 0);
}

function frictionFilterLabel() {
  return frictionStatusFilter === "all" ? "all" : frictionStatusFilter;
}

function frictionAvailableCount(stats = {}) {
  const open = Number(stats.open) || 0;
  const triaged = Number(stats.triaged) || 0;
  const total = Number(stats.total) || 0;
  if (frictionStatusFilter === "active") return open + triaged;
  if (frictionStatusFilter === "open") return open;
  if (frictionStatusFilter === "triaged") return triaged;
  if (frictionStatusFilter === "resolved") return Math.max(0, total - open - triaged);
  return total;
}

function frictionVisibleWindow(items) {
  const fetched = items.length;
  const pageCount = Math.max(1, Math.ceil(fetched / FRICTION_PAGE_SIZE));
  if (frictionPage > pageCount - 1) frictionPage = pageCount - 1;
  if (frictionPage < 0) frictionPage = 0;
  const start = frictionPage * FRICTION_PAGE_SIZE;
  return { fetched, pageCount, start, visible: items.slice(start, start + FRICTION_PAGE_SIZE) };
}

function paintFrictionCount(portion, available) {
  const count = $("knowledge-count");
  if (!count) return;
  const label = frictionFilterLabel();
  const shown = portion.visible.length;
  if (shown === 0) {
    count.textContent = `0/${available}`;
    count.title = `Showing 0 of ${available} ${label} frictions`;
    return;
  }
  const from = portion.start + 1;
  const to = portion.start + shown;
  const paged = portion.fetched > FRICTION_PAGE_SIZE;
  count.textContent = paged ? `${from}\u2013${to}/${available}` : `${shown}/${available}`;
  count.title = portion.fetched === available
    ? `Showing ${from}\u2013${to} of ${available} ${label} frictions`
    : `Showing ${from}\u2013${to} of ${portion.fetched} fetched ${label} frictions; ${available} ${label} in total`;
}

function markFrictionPageButton(button, enabled) {
  button.setAttribute("aria-disabled", enabled ? "false" : "true");
  button.classList.toggle("is-disabled", !enabled);
}

function renderFrictionPagination(portion, available) {
  const nav = $("friction-pagination");
  const previous = $("frictions-previous");
  const next = $("frictions-next");
  const status = $("friction-page-status");
  if (!nav || !previous || !next || !status) return;
  const paged = portion.fetched > FRICTION_PAGE_SIZE;
  nav.hidden = !paged;
  if (!paged) return;
  const from = portion.start + 1;
  const to = portion.start + portion.visible.length;
  const label = frictionFilterLabel();
  status.textContent = `${from}\u2013${to} of ${portion.fetched}`;
  nav.title = portion.fetched === available
    ? `Friction records ${from}\u2013${to} of ${portion.fetched} ${label}`
    : `Loaded ${portion.fetched} of ${available} ${label} frictions`;
  markFrictionPageButton(previous, frictionPage > 0);
  markFrictionPageButton(next, frictionPage < portion.pageCount - 1);
  const focused = document.activeElement;
  if (focused && focused.getAttribute("aria-disabled") === "true" && nav.contains(focused)) {
    const fallback = [previous, next].find((button) => button.getAttribute("aria-disabled") !== "true");
    if (fallback) fallback.focus();
  }
}

function stepFrictionPage(delta) {
  const items = Array.isArray(lastFrictionPayload.items) ? lastFrictionPayload.items : [];
  const pageCount = Math.max(1, Math.ceil(items.length / FRICTION_PAGE_SIZE));
  const next = frictionPage + delta;
  if (next < 0 || next >= pageCount) return;
  frictionPage = next;
  renderFrictions(lastFrictionPayload);
  const pane = document.querySelector('.tab-pane[data-tab="knowledge"]');
  if (pane) pane.scrollTop = 0;
}

// Friction ids in an address are untrusted input: keep only id-shaped values.
// A canonical id (`FR-0001`) and a monthly id (`F2026-12-001`) both qualify.
function parseFrictionId(value) {
  const id = String(value || "").trim();
  return /^[\w.-]{1,64}$/.test(id) ? id : null;
}

// Whether `item` is the friction an address names: by its canonical id, which
// new links carry, or by the monthly id older bookmarks carry.
function frictionNamedBy(item, id) {
  return Boolean(item) && (item.id === id || (item.canonical_id && item.canonical_id === id));
}

/// Select the friction an address names. An unusable id selects nothing.
export function setFrictionSelection(value) {
  const id = parseFrictionId(value);
  pendingFrictionId = id;
  frictionNoDefault = !id;
  if (!id) activeFrictionId = null;
}

/// The hash route of the Frictions view on screen, without the leading `#`.
export function frictionRoute() {
  const active = activeFrictionId
    && (lastFrictionPayload?.items || []).find((item) => item.id === activeFrictionId);
  const id = pendingFrictionId || active?.canonical_id || activeFrictionId;
  return id ? `knowledge/frictions/${encodeURIComponent(id)}` : "knowledge/frictions";
}

// Name the friction on screen in the current entry, in place: selecting a card
// adds no Back step. The router's last-routed address moves with it.
function syncFrictionAddress() {
  if (!ctx.isFrictionsView()) return;
  if (typeof window.history?.replaceState !== "function") return;
  const hash = `#${frictionRoute()}`;
  if (window.location.hash === hash) return;
  window.history.replaceState(window.history.state, "", hash);
  ctx.recordRoutedHref();
}

// Settle the address's friction against the list just loaded: its page, then
// the card itself. A friction that is not in the list leaves nothing selected.
function settlePendingFriction(items) {
  if (!pendingFrictionId) return;
  const index = items.findIndex((item) => frictionNamedBy(item, pendingFrictionId));
  if (index >= 0) {
    frictionPage = Math.floor(index / FRICTION_PAGE_SIZE);
    activeFrictionId = items[index].id;
    frictionNoDefault = false;
  } else {
    activeFrictionId = null;
    frictionNoDefault = true;
  }
  pendingFrictionId = null;
}

// A friction the list in view cannot hold (another status filter) is looked
// up among every status, and the filter widens to its status. Not found, or
// unreadable, leaves the id for settlePendingFriction to drop.
async function widenFrictionFilterTo(id) {
  if (lastFrictionPayload.items.some((item) => frictionNamedBy(item, id))) return;
  let payload = null;
  try {
    payload = await fetchJson(`/api/frictions?limit=${FRICTION_LIMIT}`);
  } catch {
    return;
  }
  if (pendingFrictionId !== id) return;
  const items = Array.isArray(payload && payload.items) ? payload.items : [];
  const status = items.find((item) => frictionNamedBy(item, id))?.status;
  if (!FRICTION_STATUSES.includes(status)) return;
  const shown = frictionStatusFilter === "all" || frictionStatusFilter === status
    || (frictionStatusFilter === "active" && status !== "resolved");
  if (shown) return;
  frictionStatusFilter = status;
  const select = $("friction-status-filter");
  if (select) select.value = status;
}

function renderFrictions(payload) {
  const body = $("frictions-body");
  if (!body) return;
  enableRovingRows(body);
  const items = Array.isArray(payload && payload.items) ? payload.items : [];
  const stats = (payload && payload.stats) || {};
  const accordion = frictionAccordionMedia.matches;
  renderFrictionStats(stats);
  const available = frictionAvailableCount(stats);
  const portion = frictionVisibleWindow(items);
  paintFrictionCount(portion, available);
  renderFrictionPagination(portion, available);
  const visible = portion.visible;

  if (visible.length > 0 && !visible.some((item) => item.id === activeFrictionId)) {
    activeFrictionId = accordion || frictionNoDefault ? null : visible[0].id;
  }
  if (visible.length === 0) activeFrictionId = null;
  syncFrictionAddress();

  if (visible.length === 0) {
    const suffix = frictionSearchQuery ? " match the current search." : ".";
    syncNodes(body, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: `No ${frictionFilterLabel()} frictions${suffix}` }),
    ])]);
    renderFrictionDetail(null);
    return;
  }

  const existing = new Map();
  for (const node of body.children) {
    if (node.dataset && node.dataset.key) existing.set(node.dataset.key, node);
  }
  const nodes = [];

  for (const friction of visible) {
    const title = friction.title || friction.id;
    const expanded = activeFrictionId === friction.id;
    const detailId = `friction-accordion-${friction.id}`;
    // The title is the row's button. Beside the detail pane it selects the
    // friction the pane shows; in the one-column accordion it discloses the
    // detail beneath the row.
    const openButton = el("button", { class: "title", text: title });
    const row = el("div", { class: "knowledge-row friction-row", title }, [
      el("div", { class: "top" }, [
        el("span", { class: "id", text: friction.id, title: friction.id }),
        el("span", { class: "spacer" }),
        el("span", { class: "when", text: formatAge(friction.created_at), title: formatDateTime(friction.created_at) }),
        accordion ? el("span", { class: "friction-row-toggle", text: expanded ? "▾" : "▸" }) : null,
      ]),
      openButton,
      el("div", { class: "summary", text: truncate(friction.body || title, 180) }),
      el("div", { class: "meta" }, [
        knowledgeStatusPill(friction.status || "open"),
        el("span", { class: "dot", text: "·" }),
        knowledgeTagWrap(frictionTagNodes(friction.tags)),
        ...(friction.during_task ? [
          el("span", { class: "dot", text: "·" }),
          el("span", { text: `during ${friction.during_task}` }),
        ] : []),
      ]),
    ]);
    row.dataset.key = `friction-${friction.id}`;
    // syncNodes keeps the mounted row when this hash is unchanged, so every
    // field the row paints has to be present. `?? null` keeps absent values
    // in the JSON (JSON.stringify drops undefined).
    row.dataset.hash = JSON.stringify({
      id: friction.id,
      status: friction.status ?? null,
      tags: friction.tags || [],
      created_at: friction.created_at ?? null,
      accordion,
      expanded,
      title: friction.title ?? null,
      body: friction.body ?? null,
      during_task: friction.during_task ?? null,
    });
    if (expanded) row.classList.add("active");
    const toggle = () => {
      activeFrictionId = accordion && expanded ? null : friction.id;
      pendingFrictionId = null;
      frictionNoDefault = false;
      renderFrictions(lastFrictionPayload);
    };
    makeRowDisclosure(row, openButton, accordion
      ? { expanded, controls: detailId, onToggle: toggle }
      : { controls: "friction-detail", current: expanded, onToggle: toggle });
    nodes.push(row);
    if (accordion && expanded) {
      const detailKey = `friction-detail-${friction.id}`;
      const detailHash = JSON.stringify({ friction, tags: lastFrictionPayload.tags, clock: getClockZone() });
      const existingDetail = existing.get(detailKey);
      const inlineDetail = existingDetail || el("section", { class: "friction-accordion-detail" });
      inlineDetail.id = detailId;
      inlineDetail.dataset.key = detailKey;
      inlineDetail.setAttribute("aria-label", `Details for ${friction.id}`);
      // Reuse the mounted accordion section so an open tags draft stays
      // mounted and `paintFrictionDetail` repaints around it when the record changes.
      if (!existingDetail || existingDetail.dataset.hash !== detailHash) {
        inlineDetail.dataset.hash = detailHash;
        renderFrictionDetail(friction, inlineDetail);
      }
      nodes.push(inlineDetail);
    }
  }

  syncNodes(body, nodes);
  const selected = visible.find((item) => item.id === activeFrictionId) || null;
  renderFrictionDetail(accordion ? null : selected);
}

function renderFrictionDetail(friction, detail = $("friction-detail")) {
  if (!detail) return;
  const count = detail.id === "friction-detail" ? $("friction-detail-count") : null;
  if (!friction) {
    if (count) count.textContent = "-";
    delete detail.dataset.frictionId;
    syncNodes(detail, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: "No friction selected." }),
    ])]);
    return;
  }
  if (count) count.textContent = friction.status || "open";
  paintFrictionDetail(detail, friction, {
    knownTags: lastFrictionPayload.tags,
    openTask: ctx.openTask,
    onChanged: async (id) => {
      activeFrictionId = id;
      await fetchAndRenderFrictions();
    },
  });
}
function wireFrictionSearch() {
  const input = $("friction-search");
  if (!input) return;
  let debounce = null;
  input.addEventListener("input", (e) => {
    frictionSearchQuery = e.target.value.trim();
    if (debounce) clearTimeout(debounce);
    debounce = setTimeout(() => {
      if (ctx.isKnowledgeTab()) fetchAndRenderFrictions().catch(console.error);
    }, 200);
  });
}

function wireFrictionStatusFilter() {
  const select = $("friction-status-filter");
  if (!select) return;
  select.value = frictionStatusFilter;
  select.addEventListener("change", (e) => {
    frictionStatusFilter = e.target.value;
    activeFrictionId = null;
    pendingFrictionId = null;
    frictionNoDefault = false;
    if (ctx.isKnowledgeTab()) fetchAndRenderFrictions().catch(console.error);
  });
}

function wireFrictionResponsiveDetail() {
  frictionAccordionMedia.addEventListener("change", () => {
    renderFrictions(lastFrictionPayload);
  });
}

function wireFrictionPagination() {
  const previous = $("frictions-previous");
  const next = $("frictions-next");
  if (!previous || !next || previous.dataset.wired === "true") return;
  previous.dataset.wired = "true";
  previous.addEventListener("click", () => {
    if (previous.getAttribute("aria-disabled") === "true") return;
    stepFrictionPage(-1);
  });
  next.addEventListener("click", () => {
    if (next.getAttribute("aria-disabled") === "true") return;
    stepFrictionPage(1);
  });
}

export function initFrictions(context) {
  ctx = context || {};
  wireFrictionSearch();
  wireFrictionStatusFilter();
  wireFrictionResponsiveDetail();
  wireFrictionPagination();
}

// ORB-00044: the friction detail panel holds live action buttons and status/tag
// controls that POST/PATCH per-workspace endpoints.
// Left stale in aggregate mode, a click would fire without ?workspace= — 400 in
// pure-global mode, or a silent write to the default workspace inside a
// --global workspace — so the stale detail is replaced by the same placeholder
// as its list panel. Selecting a concrete workspace re-fetches and re-renders.
function renderKnowledgeDetailPlaceholder(prefix) {
  renderPanelPlaceholder(`${prefix}-detail`);
  const count = $(`${prefix}-detail-count`);
  if (count) count.textContent = "—";
}

export async function fetchAndRenderFrictions() {
  // ORB-00040: /api/frictions and /api/frictions/stats are per-workspace; skip
  // both in aggregate mode.
  // ORB-00044: also replace the stale detail panel (live resolve/status/tags).
  if (isAggregateView()) {
    renderPanelPlaceholder("frictions-body");
    renderKnowledgeDetailPlaceholder("friction");
    const nav = $("friction-pagination");
    if (nav) nav.hidden = true;
    return;
  }
  if (pendingFrictionId) await widenFrictionFilterTo(pendingFrictionId);
  const statuses = frictionStatusFilter === "active" ? ["open", "triaged"] : [frictionStatusFilter];
  const listRequests = statuses.map((status) => {
    const sp = new URLSearchParams();
    sp.set("limit", String(FRICTION_LIMIT));
    if (status !== "all") sp.set("status", status);
    if (frictionSearchQuery) sp.set("q", frictionSearchQuery);
    return fetchJson(`/api/frictions?${sp.toString()}`);
  });
  return requestPanel("frictions-body", `${frictionStatusFilter}:${frictionSearchQuery}`, () => Promise.all([
    Promise.all(listRequests),
    fetchJson("/api/frictions/stats"),
  ]), ([payloads, stats]) => {
    const scope = `${frictionStatusFilter}:${frictionSearchQuery}`;
    if (scope !== frictionListScope) {
      frictionListScope = scope;
      frictionPage = 0;
    }
    const items = payloads
      .flatMap((payload) => Array.isArray(payload && payload.items) ? payload.items : [])
      .sort((a, b) => {
        const byCreatedAt = Date.parse(b.created_at || "") - Date.parse(a.created_at || "");
        return Number.isNaN(byCreatedAt) || byCreatedAt === 0
          ? String(b.id || "").localeCompare(String(a.id || ""))
          : byCreatedAt;
      })
      .slice(0, FRICTION_LIMIT);
    const tags = [...new Set(payloads.flatMap((payload) => Array.isArray(payload && payload.tags) ? payload.tags : []))].sort();
    settlePendingFriction(items);
    lastFrictionPayload = { stats: stats || {}, tags, items };
    renderFrictions(lastFrictionPayload);
  });
}
