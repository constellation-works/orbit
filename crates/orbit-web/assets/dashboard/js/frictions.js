// Orbit dashboard Knowledge › Frictions: the friction list (stats, status and
// text filters, paging, the one-column accordion), the selected friction and
// its address, and the fetch that feeds them. The detail pane itself is
// painted by friction-detail.js.

import {
  captureWorkspaceVisit, el, enableRovingRows, fetchJson, formatAge, formatBigInt, formatDateTime, getClockZone,
  getHost, getWorkspace, getWorkspaceRevision, hostWriteRefusal, isAggregateView, makeRowDisclosure, onWorkspaceChange,
  onWorkspaceNamesChange, positiveIntParam, renderPanelPlaceholder, requestPanel, syncNodes, truncate,
  workspaceCatalogEntries, workspaceDisplayName,
} from './common.js';
import {
  FRICTION_STATUSES, frictionApplicableNames, frictionDisplayId, frictionKey, frictionOriginName,
  paintFrictionDetail,
} from './friction-detail.js';
import { createFilterFold } from './filter-fold.js';

const FRICTION_LIMIT = Math.min(positiveIntParam("frictions", 100), 100);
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
// The list is the owner hub's shared view; these two narrow it. An origin is
// where a report was filed, an applicability the workspace a tag says it is
// specific to. Each holds a workspace id, or "" for no narrowing.
let frictionOrigin = "";
let frictionAppliesTo = "";
// The friction an address names, resolved against the workspace the address
// carried. It stays in the list until a filter changes, so a report older than
// the fetched page is still on screen and still writable.
let addressedFrictionId = null;
let addressedFriction = null;
// The addressed record the fetched page did not hold, which the list shows ahead
// of its own rows. Releasing the address removes this row and no other: a record
// the server returned stays in the list.
let pinnedFrictionRow = null;
// Why the address named no friction, shown in the empty detail pane.
let frictionAddressNote = "";
// A friction the address names, until the list that may hold it has loaded:
// it then selects that friction on its page, or finds none. `frictionNoDefault`
// keeps the list from falling back to its first card after an address named a
// friction that does not exist; the next selection or filter change lifts it.
let pendingFrictionId = null;
let frictionNoDefault = false;
// Bumped on every address change, visit reset, and fetch start so an older
// same-workspace fetch cannot settle or clear a newer navigation's pending id.
let frictionFetchSeq = 0;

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
  if (node.parentElement) {
    delete node.parentElement.dataset.state;
    // A phone's counts are one line, and a zero takes no place in it.
    node.parentElement.toggleAttribute("data-zero", node.textContent === "0");
  }
}

function renderFrictionStats(stats = {}) {
  paintFrictionStat("friction-open-value", stats.open || 0);
  paintFrictionStat("friction-triaged-value", stats.triaged || 0);
  paintFrictionStat("friction-resolved-month-value", stats.resolved_this_month || 0);
}

function frictionFilterLabel() {
  return frictionStatusFilter === "all" ? "all" : frictionStatusFilter;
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
  count.title = `Showing ${from}\u2013${to} of ${available} ${label} frictions`;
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
  nav.title = `Friction records ${from}\u2013${to} of ${available} ${label}`;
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
// A canonical id (`FR-0001`), a monthly id (`F2026-12-001`) and a
// workspace-qualified monthly id (`orbit:F2026-12-001`) all qualify.
function parseFrictionId(value) {
  const id = String(value || "").trim();
  return /^[\w.:-]{1,128}$/.test(id) ? id : null;
}

// Whether `item` is the record the address resolved to. Monthly ids repeat
// across workspaces, so the match is the resolved record's own key, never the
// address's text.
function frictionIsAddressed(item) {
  return Boolean(item) && Boolean(addressedFriction) && frictionKey(item) === frictionKey(addressedFriction);
}

/// Select the friction an address names. An unusable id selects nothing.
export function setFrictionSelection(value) {
  frictionFetchSeq += 1;
  const id = parseFrictionId(value);
  pendingFrictionId = id;
  addressedFrictionId = id;
  addressedFriction = null;
  frictionAddressNote = "";
  frictionNoDefault = !id;
  if (!id) activeFrictionId = null;
}

/// The hash route of the Frictions view on screen, without the leading `#`.
export function frictionRoute() {
  const active = activeFrictionId
    && (lastFrictionPayload?.items || []).find((item) => frictionKey(item) === activeFrictionId);
  const id = pendingFrictionId || (active && frictionDisplayId(active));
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
  const index = items.findIndex(frictionIsAddressed);
  if (index >= 0) {
    frictionPage = Math.floor(index / FRICTION_PAGE_SIZE);
    activeFrictionId = frictionKey(items[index]);
    frictionNoDefault = false;
  } else {
    activeFrictionId = null;
    frictionNoDefault = true;
  }
  pendingFrictionId = null;
}

// The address read belongs to the visit that started it. A host switch, a
// workspace switch and All workspaces each bump the workspace revision
// (`setHost` does too), and All workspaces is also the aggregate view.
function frictionVisitCurrent(id, revision) {
  return addressedFrictionId === id
    && getWorkspaceRevision() === revision
    && !isAggregateView();
}

// Resolve the address through the server, in the workspace the visit carries,
// so an old monthly id reaches the report it named there and a canonical id
// reaches its report from any workspace. A refusal, including an id that
// matches several visible reports, leaves nothing selected and says why.
// A reply for a visit that has ended is dropped: it must not set the addressed
// record, or the note, on the visit now on screen.
async function resolveAddressedFriction(visit, fetchSeq) {
  if (!addressedFrictionId || !visit.isCurrent() || isAggregateView()) return;
  const id = addressedFrictionId;
  const current = () => frictionVisitCurrent(id, visit.revision) && fetchSeq === frictionFetchSeq;
  try {
    const record = await fetchJson(`/api/frictions/${encodeURIComponent(id)}`, { visit });
    if (!current()) return;
    addressedFriction = record && typeof record === "object" ? record : null;
    frictionAddressNote = "";
  } catch (error) {
    if (!current()) return;
    addressedFriction = null;
    frictionAddressNote = error?.message || "";
  }
}

// Widen the filters the addressed friction would be hidden by, once, when the
// address is first followed.
function widenFrictionFiltersTo(record) {
  const status = record.status;
  if (FRICTION_STATUSES.includes(status)) {
    const shown = frictionStatusFilter === "all" || frictionStatusFilter === status
      || (frictionStatusFilter === "active" && status !== "resolved");
    if (!shown) {
      frictionStatusFilter = status;
      const select = $("friction-status-filter");
      if (select) select.value = status;
    }
  }
  if (frictionOrigin && record.workspace_id && frictionOrigin !== record.workspace_id) {
    frictionOrigin = "";
  }
  const applies = Array.isArray(record.applicable_workspace_ids) ? record.applicable_workspace_ids : [];
  if (frictionAppliesTo && !applies.includes(frictionAppliesTo)) frictionAppliesTo = "";
  paintScopeFilters();
}

// Forget the address's friction, its refusal and its pinned record, so no later
// poll or write reads that id again. The pinned row leaves the list with it, so
// the next render draws, counts and pages the list without it.
function clearAddressedFriction() {
  if (pinnedFrictionRow) {
    lastFrictionPayload = {
      ...lastFrictionPayload,
      items: lastFrictionPayload.items.filter((item) => item !== pinnedFrictionRow),
    };
    pinnedFrictionRow = null;
  }
  addressedFrictionId = null;
  addressedFriction = null;
  frictionAddressNote = "";
}

// What a change of filter drops: the address no longer describes the list.
function releaseFrictionAddress() {
  activeFrictionId = null;
  pendingFrictionId = null;
  frictionNoDefault = false;
  clearAddressedFriction();
}

// Whether the status, Filed in and Applies to filters still list `record`. A
// record pinned past them would sit under a filter that excludes it.
function frictionShownByFilters(record) {
  const status = record.status;
  if (frictionStatusFilter === "active" ? status === "resolved" : frictionStatusFilter !== "all" && frictionStatusFilter !== status) {
    return false;
  }
  if (frictionOrigin && record.workspace_id && frictionOrigin !== record.workspace_id) return false;
  const applies = Array.isArray(record.applicable_workspace_ids) ? record.applicable_workspace_ids : [];
  return !frictionAppliesTo || applies.includes(frictionAppliesTo);
}

// The workspace filters as query parameters, on the shared view.
function frictionScopeParams(sp) {
  sp.set("scope", "shared");
  if (frictionOrigin) sp.set("origin", frictionOrigin);
  if (frictionAppliesTo) sp.set("applies_to", frictionAppliesTo);
  return sp;
}

// The numeric hub-wide sequence behind a canonical id (`FR-0001`, stored as
// `printf('FR-%04d', sequence)`). The width grows past 9999, so a string
// compare would rank `FR-10000` below `FR-9999`; compare the number for the
// newest-first tie-break instead. Records without one predate canonical ids.
function frictionSequence(friction) {
  const match = /^FR-(\d+)$/.exec(friction?.canonical_id || "");
  return match ? Number(match[1]) : null;
}

// Newest first, mirroring the server's shared-view order (`created_at`, then
// the numeric canonical sequence, then workspace and monthly id): the last
// step keeps the server's within-page order when neither record has a
// canonical id. The merged `open` + `triaged` pages re-sort here, so every
// step must descend.
function compareFrictionsNewest(a, b) {
  const byCreatedAt = Date.parse(b.created_at || "") - Date.parse(a.created_at || "");
  if (!Number.isNaN(byCreatedAt) && byCreatedAt !== 0) return byCreatedAt;
  const seqA = frictionSequence(a);
  const seqB = frictionSequence(b);
  if (seqA !== null || seqB !== null) {
    if (seqA === null) return 1;
    if (seqB === null) return -1;
    if (seqA !== seqB) return seqB - seqA;
  }
  return frictionKey(b).localeCompare(frictionKey(a));
}

function scopeSelectOptions(select, anyLabel, selected) {
  const entries = workspaceCatalogEntries();
  const options = [{ id: "", name: anyLabel }, ...entries.map((entry) => ({ id: entry.id, name: entry.name || entry.id }))];
  // A selected id the picker no longer lists stays selectable as itself.
  if (selected && !options.some((option) => option.id === selected)) {
    options.push({ id: selected, name: workspaceDisplayName(selected) });
  }
  const signature = JSON.stringify(options);
  if (select.dataset.options !== signature) {
    select.dataset.options = signature;
    select.replaceChildren(...options.map((option) => el("option", { value: option.id, text: option.name })));
  }
  select.value = selected;
}

function paintScopeFilters() {
  const origin = $("friction-origin-filter");
  if (origin) scopeSelectOptions(origin, "All workspaces", frictionOrigin);
  const applies = $("friction-applies-filter");
  if (applies) scopeSelectOptions(applies, "Any", frictionAppliesTo);
  summarizeFilters();
}

// On a phone the three selects fold behind one button that says what is set.
let filterFold = null;

function wireFrictionFold() {
  const panel = $("knowledge-panel");
  const search = $("friction-search");
  if (filterFold || !panel || !search) return;
  filterFold = createFilterFold(panel);
  search.after(filterFold.button(["friction-status-control", "friction-origin-control", "friction-applies-control"]));
  summarizeFilters();
}

function summarizeFilters() {
  const chosen = (id) => $(id)?.selectedOptions?.[0]?.textContent || "";
  filterFold?.summarize([
    chosen("friction-status-filter"),
    // Both lists hold workspace names, so each says which it is.
    frictionOrigin ? `filed in ${chosen("friction-origin-filter")}` : "",
    frictionAppliesTo ? `applies to ${chosen("friction-applies-filter")}` : "",
  ].filter(Boolean));
}

function renderFrictions(payload) {
  const body = $("frictions-body");
  if (!body) return;
  enableRovingRows(body);
  const items = Array.isArray(payload && payload.items) ? payload.items : [];
  const stats = (payload && payload.stats) || {};
  const accordion = frictionAccordionMedia.matches;
  renderFrictionStats(stats);
  const available = items.length;
  const portion = frictionVisibleWindow(items);
  paintFrictionCount(portion, available);
  renderFrictionPagination(portion, available);
  const visible = portion.visible;

  if (visible.length > 0 && !visible.some((item) => frictionKey(item) === activeFrictionId)) {
    activeFrictionId = accordion || frictionNoDefault ? null : frictionKey(visible[0]);
  }
  if (visible.length === 0) activeFrictionId = null;
  syncFrictionAddress();

  // The detail pane is hidden in the accordion, so the address's refusal
  // shows at the top of the list instead.
  const addressNote = accordion && frictionAddressNote
    ? el("div", { class: "empty-state friction-address-note", role: "status", "data-key": "friction-address-note", "data-hash": frictionAddressNote }, [
      el("div", { class: "text", text: frictionAddressNote }),
    ])
    : null;

  if (visible.length === 0) {
    const narrowed = frictionSearchQuery || frictionOrigin || frictionAppliesTo;
    const suffix = narrowed ? " match the current search and filters." : ".";
    syncNodes(body, [...(addressNote ? [addressNote] : []), el("div", { class: "empty-state" }, [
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
  const nodes = addressNote ? [addressNote] : [];

  for (const friction of visible) {
    const key = frictionKey(friction);
    const displayId = frictionDisplayId(friction);
    const origin = frictionOriginName(friction);
    const applies = frictionApplicableNames(friction);
    const title = friction.title || displayId;
    const expanded = activeFrictionId === key;
    const detailId = `friction-accordion-${key}`;
    // The title is the row's button. Beside the detail pane it selects the
    // friction the pane shows; in the one-column accordion it discloses the
    // detail beneath the row.
    const openButton = el("button", { class: "title", text: title });
    const row = el("div", { class: "knowledge-row friction-row", title }, [
      el("div", { class: "top" }, [
        el("span", { class: "id", text: displayId, title: friction.canonical_id ? `${displayId} (legacy ${friction.id})` : displayId }),
        el("span", { class: "spacer" }),
        el("span", { class: "when", text: formatAge(friction.created_at), title: formatDateTime(friction.created_at) }),
        accordion ? el("span", { class: "friction-row-toggle", text: expanded ? "▾" : "▸" }) : null,
      ]),
      openButton,
      el("div", { class: "summary", text: truncate(friction.body || title, 180) }),
      el("div", { class: "meta" }, [
        knowledgeStatusPill(friction.status || "open"),
        el("span", { class: "dot", text: "·" }),
        ...(origin ? [
          el("span", { class: "badge friction-origin", title: `Filed in ${origin}`, text: origin }),
          el("span", { class: "dot", text: "·" }),
        ] : []),
        knowledgeTagWrap(frictionTagNodes(friction.tags)),
        ...(friction.during_task ? [
          el("span", { class: "dot", text: "·" }),
          el("span", { text: `during ${friction.during_task}` }),
        ] : []),
      ]),
    ]);
    row.dataset.key = `friction-${key}`;
    // syncNodes keeps the mounted row when this hash is unchanged, so every
    // field the row paints has to be present. `?? null` keeps absent values
    // in the JSON (JSON.stringify drops undefined).
    row.dataset.hash = JSON.stringify({
      id: friction.id,
      canonical_id: friction.canonical_id ?? null,
      origin,
      applies,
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
      activeFrictionId = accordion && expanded ? null : key;
      pendingFrictionId = null;
      frictionNoDefault = false;
      // Another card ends the address: the bar now names that card, so the
      // old id is neither read again nor pinned, nor its refusal shown.
      if (!frictionIsAddressed(friction)) clearAddressedFriction();
      renderFrictions(lastFrictionPayload);
    };
    makeRowDisclosure(row, openButton, accordion
      ? { expanded, controls: detailId, onToggle: toggle }
      : { controls: "friction-detail", current: expanded, onToggle: toggle });
    nodes.push(row);
    if (accordion && expanded) {
      const detailKey = `friction-detail-${key}`;
      const detailHash = JSON.stringify({ friction, tags: lastFrictionPayload.tags, clock: getClockZone(), writeRefusal: hostWriteRefusal() });
      const existingDetail = existing.get(detailKey);
      const inlineDetail = existingDetail || el("section", { class: "friction-accordion-detail" });
      inlineDetail.id = detailId;
      inlineDetail.dataset.key = detailKey;
      inlineDetail.setAttribute("aria-label", `Details for ${displayId}`);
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
  const selected = visible.find((item) => frictionKey(item) === activeFrictionId) || null;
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
      el("div", { class: "text", text: frictionAddressNote || "No friction selected." }),
    ])]);
    return;
  }
  if (count) count.textContent = friction.status || "open";
  paintFrictionDetail(detail, friction, {
    knownTags: lastFrictionPayload.tags,
    openTask: ctx.openTask,
    onChanged: async (key) => {
      activeFrictionId = key;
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
    releaseFrictionAddress();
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
    summarizeFilters();
    releaseFrictionAddress();
    if (ctx.isKnowledgeTab()) fetchAndRenderFrictions().catch(console.error);
  });
}

function wireFrictionScopeFilters() {
  const bind = (id, set) => {
    const select = $(id);
    if (!select) return;
    select.addEventListener("change", (e) => {
      set(e.target.value);
      summarizeFilters();
      releaseFrictionAddress();
      if (ctx.isKnowledgeTab()) fetchAndRenderFrictions().catch(console.error);
    });
  };
  bind("friction-origin-filter", (value) => { frictionOrigin = value; });
  bind("friction-applies-filter", (value) => { frictionAppliesTo = value; });
  paintScopeFilters();
  onWorkspaceNamesChange(paintScopeFilters);
}

function wireFrictionResponsiveDetail() {
  frictionAccordionMedia.addEventListener("change", () => {
    // A visit that has not finished a list read, including one just reset,
    // has nothing of its own to repaint. The loading placeholder stays.
    if (frictionListScope === null) return;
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

function clearFrictionFigures() {
  for (const id of ["friction-open-value", "friction-triaged-value", "friction-resolved-month-value"]) {
    const node = $(id);
    if (!node) continue;
    node.textContent = "-";
    if (node.parentElement) {
      node.parentElement.dataset.state = "unknown";
      node.parentElement.removeAttribute("data-zero");
    }
  }
  const count = $("knowledge-count");
  if (count) {
    count.textContent = "-";
    delete count.title;
  }
}

// True once Knowledge › Frictions has started a read for a concrete workspace.
// The route may set an address before the first host and workspace are chosen;
// that address is what a bookmark opens in. Every later host or workspace
// change drops it, so a monthly id resolved in one visit is not read again in
// the next. A revision bump that keeps the same host and workspace (the task
// workspace filter) is not one of those changes.
let frictionVisitStarted = false;
let frictionSeenHost = getHost();
let frictionSeenWorkspace = getWorkspace();

// Filed in and Applies to hold workspace ids from the host that listed them.
// A monthly friction id collides across workspaces. `setHost` and
// `setWorkspace` notify this listener before the next read.
function resetFrictionsForVisit() {
  const host = getHost();
  const workspace = getWorkspace();
  const hostChanged = host !== frictionSeenHost;
  const workspaceChanged = workspace !== frictionSeenWorkspace;
  frictionSeenHost = host;
  frictionSeenWorkspace = workspace;
  if (!hostChanged && !workspaceChanged) return;

  frictionFetchSeq += 1;
  const dropAddress = frictionVisitStarted;
  frictionOrigin = "";
  frictionAppliesTo = "";
  lastFrictionPayload = { stats: {}, tags: [], items: [] };
  pinnedFrictionRow = null;
  frictionListScope = null;
  frictionPage = 0;
  paintScopeFilters();
  clearFrictionFigures();
  const nav = $("friction-pagination");
  if (nav) nav.hidden = true;
  if (dropAddress) {
    frictionVisitStarted = false;
    activeFrictionId = null;
    pendingFrictionId = null;
    addressedFrictionId = null;
    addressedFriction = null;
    frictionAddressNote = "";
    frictionNoDefault = false;
    if (typeof ctx.isFrictionsView === "function") syncFrictionAddress();
  }
  if (isAggregateView()) {
    showFrictionAggregate();
    return;
  }
  if (dropAddress) renderFrictionDetail(null);
}

onWorkspaceChange(resetFrictionsForVisit);

export function initFrictions(context) {
  ctx = context || {};
  wireFrictionSearch();
  wireFrictionStatusFilter();
  wireFrictionScopeFilters();
  wireFrictionFold();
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

// ORB-00040: /api/frictions and /api/frictions/stats are per-workspace.
// ORB-00044: also replace the stale detail panel (live resolve/status/tags).
function showFrictionAggregate() {
  renderPanelPlaceholder("frictions-body");
  renderKnowledgeDetailPlaceholder("friction");
  const nav = $("friction-pagination");
  if (nav) nav.hidden = true;
}

// Fetch each status in bounded batches, retaining the exact filtered list for
// both the total and local paging. The endpoint does not return a filtered total.
async function fetchFrictionBatches(params, visit, stillCurrent) {
  const items = [];
  const tags = new Set();
  while (true) {
    if (!visit.isCurrent() || isAggregateView() || !stillCurrent()) break;
    params.set("offset", String(items.length));
    const payload = await fetchJson(`/api/frictions?${params.toString()}`, { visit });
    if (!visit.isCurrent() || isAggregateView() || !stillCurrent()) break;
    const batch = Array.isArray(payload?.items) ? payload.items : [];
    items.push(...batch);
    for (const tag of (Array.isArray(payload?.tags) ? payload.tags : [])) tags.add(tag);
    if (batch.length < FRICTION_LIMIT) break;
  }
  return { items, tags: [...tags] };
}

export async function fetchAndRenderFrictions() {
  if (isAggregateView()) {
    showFrictionAggregate();
    return;
  }
  frictionVisitStarted = true;
  const visit = captureWorkspaceVisit();
  const fetchSeq = ++frictionFetchSeq;
  const stillCurrent = () => visit.isCurrent() && !isAggregateView() && fetchSeq === frictionFetchSeq;
  await resolveAddressedFriction(visit, fetchSeq);
  // The address read can outlive the visit or be superseded by a newer
  // same-workspace navigation. Applying it would widen this visit's filters,
  // clear the newer navigation's pending id, or list frictions in aggregate mode.
  if (!stillCurrent()) return;
  if (pendingFrictionId && addressedFriction) widenFrictionFiltersTo(addressedFriction);
  // A record resolved or edited out of the filters is no longer pinned.
  if (addressedFriction && !pendingFrictionId && !frictionShownByFilters(addressedFriction)) clearAddressedFriction();
  const statuses = frictionStatusFilter === "active" ? ["open", "triaged"] : [frictionStatusFilter];
  const panelKey = `${frictionStatusFilter}:${frictionSearchQuery}:${frictionOrigin}:${frictionAppliesTo}`;
  return requestPanel("frictions-body", panelKey, () => {
    const listRequests = statuses.map((status) => {
      const sp = frictionScopeParams(new URLSearchParams());
      sp.set("limit", String(FRICTION_LIMIT));
      // Merge status streams in newest-first order after fetching every batch.
      sp.set("order", "newest");
      if (status !== "all") sp.set("status", status);
      if (frictionSearchQuery) sp.set("q", frictionSearchQuery);
      return fetchFrictionBatches(sp, visit, stillCurrent);
    });
    return Promise.all([
      Promise.all(listRequests),
      fetchJson(`/api/frictions/stats?${frictionScopeParams(new URLSearchParams()).toString()}`, { visit }),
    ]);
  }, ([payloads, stats]) => {
    if (!stillCurrent()) return;
    if (panelKey !== frictionListScope) {
      frictionListScope = panelKey;
      frictionPage = 0;
    }
    const items = payloads
      .flatMap((payload) => Array.isArray(payload && payload.items) ? payload.items : [])
      .sort(compareFrictionsNewest);
    // A report older than the fetched page stays reachable through its address.
    pinnedFrictionRow = null;
    if (addressedFriction && !items.some(frictionIsAddressed)) {
      pinnedFrictionRow = addressedFriction;
      items.unshift(pinnedFrictionRow);
    }
    const tags = [...new Set(payloads.flatMap((payload) => Array.isArray(payload && payload.tags) ? payload.tags : []))].sort();
    settlePendingFriction(items);
    lastFrictionPayload = { stats: stats || {}, tags, items };
    renderFrictions(lastFrictionPayload);
  });
}
