// Orbit dashboard audit-domain rendering and actions: the event log (Health ›
// Incidents › Events) and the tool-call summary (Analytics › Reliability › Tools).
// Pure vanilla JS, split into ES modules with no build step.

import { auditActorLabel, captureWorkspaceVisit, currentHostToken, figureCoverageText, groupsPastLimit, INCIDENT_CLASS_TITLES, el, fetchJson, fetchJsonPage, fmtDuration, formatAge, formatDateTime, getHost, getHostRevision, isCurrentHostToken, syncNodes, makeToggleRow, pinnedInfoHint, positiveIntParam, isAggregateView, isMultiWorkspace, isWorkspaceListReady, renderPanelPlaceholder, requestPanel, onWorkspaceChange, onWorkspaceNamesChange, workspaceDisplayName, getWindow, setWindow, getWorkspace, setWorkspace, persistScopeToUrl, runHref, DEFAULT_DASHBOARD_WINDOW } from './common.js';
import { createFilterFold } from './filter-fold.js';

const $ = (id) => document.getElementById(id);

const AUDIT_LIMIT = positiveIntParam("audit", 50);
const INCIDENT_ID_BATCH_SIZE = 500;
const AUDIT_STATUSES = ["success", "failure", "denied", "non_success"];
// Nearly every audited call is a successful poll, so Events opens on failures
// and denials. `status=all` in the hash is the explicit unfiltered choice.
const DEFAULT_AUDIT_STATUS = "non_success";
const ALL_STATUSES = "all";
// Server header naming the `before` cursor that resumes the listing; absent
// once the window is exhausted.
const AUDIT_NEXT_BEFORE_HEADER = "x-audit-next-before";

// Events state (moved from app.js)
let lastAudit = [];
// Paging over `lastAudit`: the head page is re-fetched on every refresh, older
// pages stay until the scope (filters, window, workspace) changes.
let auditPaging = freshAuditPaging();
// `events` of /api/audit/summary for `window`: the size of the selected window.
let auditWindowTotal = null;
let auditFilter = {
  status: DEFAULT_AUDIT_STATUS,
  q: "",
  tool: null,
  role: null,
  agent_family: null,
  // Filters audit Events by `execution_id` (the orbit invocation id). The CLI
  // SQLite audit table has no real `run_id` field, so this never identifies a
  // JobRun — see T20260427-26.
  execution_id: null,
  profile: null,
  // Exact persisted row IDs from an incident evidence drilldown, bound to the
  // host whose SQLite audit DB owns those numeric row IDs.
  eventIds: [],
  eventHost: null,
  // Time-window filter for the Events sub-tab. Accepts the same shorthands as
  // the API (`24h`, `7d`, `1w`, RFC3339); null means the API-side default.
  since: null,
  // Source metric from a drill-down (display + hash only).
  metric: null,
  // Hides successful calls from the unconfirmed caller (probe traffic).
  hide_unverified: false,
};
// Keyed by `<hostScope>:<rowId>` and cleared on host changes so database-local
// row IDs from one host never expand unrelated rows on another host.
let expandedAuditIds = new Set();
let lastAuditHostRevision = getHostRevision();
let auditSearchDebounce = null;

function auditHostScopeKey() {
  return getHost() ? getHost().toLowerCase() : "local";
}

function auditExpandedKey(id) {
  return `${auditHostScopeKey()}:${id}`;
}

function isExactAuditMode() {
  return auditFilter.eventIds.length > 0;
}

function clearExactIncidentScope() {
  auditFilter = { ...emptyAuditFilter(), status: DEFAULT_AUDIT_STATUS };
  syncAuditControls();
}
const AUDIT_COLUMNS = [
  { key: "time", label: "time" },
  { key: "status", label: "status" },
  { key: "role", label: "actor", title: "Recorded role: unverified = MCP caller without a trusted managed identity; unidentified = non-terminal CLI caller without a name; unknown = unattributed CLI caller; program:* = named program; agent names identify the recorded process; admin = operator; hook = hook process." },
  { key: "command", label: "tool / command" },
  { key: "target", label: "target" },
  { key: "duration", label: "duration", num: true },
  { key: "exit", label: "exit", num: true },
];

// Context injection helpers (mirror tasks.js pattern; ctx as last arg on public entry points)
function hasCtx(ctx, key) {
  return ctx && typeof ctx[key] === "function";
}

function doRefresh(ctx) {
  if (hasCtx(ctx, "refreshDashboard")) {
    try { ctx.refreshDashboard(); } catch (_) {}
  }
}

function buildAuditHash() {
  const sp = new URLSearchParams();
  if (auditFilter.eventIds.length > 0) {
    sp.set("ids", auditFilter.eventIds.join(","));
    const host = auditFilter.eventHost || currentHostToken();
    if (host) sp.set("host", host);
  } else {
    if (auditFilter.since) sp.set("since", auditFilter.since);
    // Always written: a hash without a status opens on the default filter.
    sp.set("status", auditFilter.status || ALL_STATUSES);
    if (auditFilter.tool) sp.set("tool", auditFilter.tool);
    if (auditFilter.role) sp.set("role", auditFilter.role);
    if (auditFilter.agent_family) sp.set("agent_family", auditFilter.agent_family);
    if (auditFilter.execution_id) sp.set("execution_id", auditFilter.execution_id);
    if (auditFilter.profile) sp.set("profile", auditFilter.profile);
    if (auditFilter.q) sp.set("q", auditFilter.q);
    if (auditFilter.hide_unverified) sp.set("hide_unverified", "1");
    if (auditFilter.metric) sp.set("metric", auditFilter.metric);
  }
  return `#diagnostics/incidents/events?${sp.toString()}`;
}

function syncAuditControls() {
  const exact = isExactAuditMode();
  if (exact && auditSearchDebounce) {
    clearTimeout(auditSearchDebounce);
    auditSearchDebounce = null;
  }
  const search = $("audit-search");
  if (search) {
    search.hidden = exact;
    search.disabled = exact;
    if (!exact && search.value !== (auditFilter.q || "")) {
      search.value = auditFilter.q || "";
    }
  }
  const filter = $("audit-filter");
  if (filter) filter.hidden = exact;
  if (!exact) {
    for (const chip of document.querySelectorAll("#audit-filter .chip[data-status]")) {
      chip.classList.toggle("active", (auditFilter.status || ALL_STATUSES) === chip.dataset.status);
    }
    const hideChip = Array.from(filter?.children || []).find(chip => chip.dataset.toggle === "hide_unverified");
    if (hideChip) {
      hideChip.classList.toggle("active", auditFilter.hide_unverified);
      hideChip.setAttribute("aria-pressed", String(auditFilter.hide_unverified));
    }
  }
  renderScopeChips();
}

function scopeChip(label, value, onRemove) {
  const chip = el(onRemove ? "button" : "span", {
    class: "chip scope-facet",
    ...(onRemove
      ? { "aria-description": `Remove ${label} filter` }
      : { title: `${label}: ${value}` }),
  });
  if (onRemove) chip.type = "button";
  chip.dataset.chip = label;
  chip.appendChild(el("span", { class: "scope-key", text: label }));
  chip.appendChild(el("span", { class: "chip-label", text: value }));
  if (onRemove) {
    chip.appendChild(el("span", { class: "scope-remove", "aria-hidden": "true", text: "×" }));
    chip.addEventListener("click", (event) => {
      event.preventDefault();
      onRemove();
    });
  }
  return chip;
}

// The chips are rebuilt on every change. A focused one that stays keeps the
// focus; a removed one hands it to its neighbour, or to the chosen status.
function renderScopeChips() {
  const host = $("audit-scope-chips");
  if (!host) return;
  const held = host.contains(document.activeElement) ? document.activeElement : null;
  const at = held ? Array.from(host.children).indexOf(held) : -1;
  buildScopeChips(host);
  auditFold?.summarize(scopeSummary(host));
  if (!held) return;
  const chips = Array.from(host.children).filter((chip) => chip.tagName === "BUTTON");
  const next = chips.find((chip) => chip.dataset.chip && chip.dataset.chip === held.dataset.chip)
    || chips[Math.min(at, chips.length - 1)]
    || document.querySelector("#audit-filter .chip.active");
  next?.focus({ preventScroll: true });
}

// The active scope in the words of its chips, what narrows most first.
const SCOPE_ORDER = ["tool", "actor", "agent family", "execution", "profile", "metric", "incident events", "status", "hiding", "window", "workspace"];
const BARE_SCOPES = ["status", "window", "workspace"];

function scopeSummary(host) {
  return Array.from(host.querySelectorAll(".scope-facet"))
    .map((chip) => [chip.dataset.chip, chip.querySelector(".chip-label").textContent])
    .sort(([a], [b]) => SCOPE_ORDER.indexOf(a) - SCOPE_ORDER.indexOf(b))
    .map(([key, value]) => (BARE_SCOPES.includes(key) ? value : key === "hiding" ? `hiding ${value}` : `${key}: ${value}`));
}

// On a phone the fold holds the scope chips and the status choices; the search
// stays in view above its button.
let auditFold = null;

function wireAuditFold() {
  const pane = $("audit-pane");
  const anchor = $("audit-scope-chips");
  if (auditFold || !pane || !anchor) return;
  auditFold = createFilterFold(pane);
  anchor.before(auditFold.button(["audit-scope-chips", "audit-filter"]));
}

function buildScopeChips(host) {
  host.innerHTML = "";
  const workspace = getWorkspace();
  if (workspace) {
    // Single-workspace mode has no picker to restore a cleared action scope.
    // The previous host's cardinality cannot authorize removal while loading.
    host.appendChild(scopeChip("workspace", workspaceDisplayName(workspace), isWorkspaceListReady() && isMultiWorkspace() ? () => {
      if (!isWorkspaceListReady() || !isMultiWorkspace()) return;
      setWorkspace(null);
      persistScopeToUrl();
      const select = $("workspace-select");
      if (select) select.value = "";
      window.location.hash = buildAuditHash();
    } : null));
  }
  if (isExactAuditMode()) {
    const count = auditFilter.eventIds.length;
    const exactChip = scopeChip("incident events", `${count} ${count === 1 ? "row" : "rows"}`, null);
    exactChip.dataset.tone = "accent";
    host.appendChild(exactChip);
    const clearBtn = el("button", {
      class: "chip",
      type: "button",
      text: "Clear incident scope",
      "aria-description": "Exit exact incident evidence and restore ordinary event filters",
    });
    clearBtn.dataset.action = "clear-exact-scope";
    clearBtn.addEventListener("click", (event) => {
      event.preventDefault();
      clearExactIncidentScope();
      window.location.hash = buildAuditHash();
    });
    host.appendChild(clearBtn);
    return;
  }
  const windowLabel = effectiveAuditWindow();
  if (windowLabel) {
    const chip = scopeChip("window", windowLabel, () => {
      auditFilter.since = null;
      setWindow(DEFAULT_DASHBOARD_WINDOW);
      persistScopeToUrl();
      window.location.hash = buildAuditHash();
    });
    if (windowLabel !== getWindow()) chip.dataset.tone = "accent";
    host.appendChild(chip);
  }
  if (auditFilter.tool) {
    const chip = scopeChip("tool", auditFilter.tool, () => {
      auditFilter.tool = null;
      window.location.hash = buildAuditHash();
    });
    chip.setAttribute("aria-description", `Remove tool filter: ${auditFilter.tool}`);
    host.appendChild(chip);
  }
  if (auditFilter.role) {
    const chip = scopeChip("actor", auditActorLabel(auditFilter.role), () => {
      auditFilter.role = null;
      window.location.hash = buildAuditHash();
    });
    chip.setAttribute("aria-description", `Recorded role: ${auditFilter.role}`);
    host.appendChild(chip);
  }
  if (auditFilter.agent_family) {
    host.appendChild(scopeChip("agent family", auditFilter.agent_family, () => {
      auditFilter.agent_family = null;
      window.location.hash = buildAuditHash();
    }));
  }
  if (auditFilter.execution_id) {
    const chip = scopeChip("execution", auditFilter.execution_id, () => {
      auditFilter.execution_id = null;
      window.location.hash = buildAuditHash();
    });
    chip.setAttribute("aria-description", `Remove execution filter: ${auditFilter.execution_id}`);
    host.appendChild(chip);
  }
  if (auditFilter.profile) {
    const chip = scopeChip("profile", auditFilter.profile, () => {
      auditFilter.profile = null;
      window.location.hash = buildAuditHash();
    });
    chip.setAttribute("aria-description", `Remove profile filter: ${auditFilter.profile}`);
    host.appendChild(chip);
  }
  if (auditFilter.status) {
    host.appendChild(scopeChip("status", auditFilter.status === "non_success" ? "failure + denied" : auditFilter.status, () => {
      auditFilter.status = null;
      window.location.hash = buildAuditHash();
    }));
  }
  if (auditFilter.hide_unverified) {
    host.appendChild(scopeChip("hiding", "unconfirmed-caller successes", () => {
      auditFilter.hide_unverified = false;
      window.location.hash = buildAuditHash();
    }));
  }
  if (auditFilter.metric) {
    host.appendChild(scopeChip("metric", auditFilter.metric, () => {
      auditFilter.metric = null;
      window.location.hash = buildAuditHash();
    }));
  }
}

function applyAuditHashQuery(query) {
  // Mutates auditFilter from URLSearchParams (hash query). Called from setActiveTab.
  // Legacy run_id alias for execution_id is preserved for old deep links.
  const ids = (query.get("ids") || "")
    .split(",")
    .map(value => Number(value))
    .filter(value => Number.isSafeInteger(value) && value > 0);
  const hashHost = query.get("host");
  // Exact audit row IDs are SQLite rowids local to the issuing host's DB.
  // Reject IDs tagged for a different host; an explicit scoped link without
  // a hash host binds to the currently selected host.
  const exactAccepted = ids.length > 0 && (!hashHost || isCurrentHostToken(hashHost));
  if (exactAccepted) {
    auditFilter = {
      ...emptyAuditFilter(),
      eventIds: [...new Set(ids)],
      eventHost: currentHostToken(),
      status: null,
    };
    return;
  }
  const status = query.get("status");
  auditFilter.eventIds = [];
  auditFilter.eventHost = null;
  auditFilter.status = status === ALL_STATUSES ? null
    : AUDIT_STATUSES.includes(status) ? status : DEFAULT_AUDIT_STATUS;
  auditFilter.tool = query.get("tool") || null;
  auditFilter.role = query.get("role") || null;
  auditFilter.agent_family = query.get("agent_family") || null;
  auditFilter.execution_id =
    query.get("execution_id") || query.get("run_id") || null;
  auditFilter.profile = query.get("profile") || null;
  auditFilter.q = query.get("q") || "";
  auditFilter.since = query.get("since") || (getWindow() === "all" ? null : getWindow());
  auditFilter.metric = query.get("metric") || null;
  auditFilter.hide_unverified = query.get("hide_unverified") === "1";
}

function placeholdAuditAggregate() {
  renderPanelPlaceholder("audit-body");
  lastAudit = [];
  auditPaging = freshAuditPaging();
  const count = $("audit-count");
  if (count) count.textContent = "—";
}

function fetchAndRenderAudit(ctx) {
  // ORB-00040: /api/audit is per-workspace and 400s without a concrete
  // workspace. In the aggregate ("All workspaces") view render the placeholder
  // and skip the fetch — covers both the auto-refresh and audit-search paths.
  if (isAggregateView()) {
    placeholdAuditAggregate();
    return Promise.resolve();
  }
  if (auditFilter.eventIds.length > 0 && auditFilter.eventHost && !isCurrentHostToken(auditFilter.eventHost)) {
    clearExactIncidentScope();
  }
  const visit = captureWorkspaceVisit();
  const eventIds = auditFilter.eventIds.slice();
  const sp = new URLSearchParams();
  sp.set("limit", String(AUDIT_LIMIT));
  if (eventIds.length > 0) {
    sp.set("ids", eventIds.join(","));
  } else {
    const since = effectiveAuditWindow();
    if (since) sp.set("since", since);
    if (auditFilter.status) sp.set("status", auditFilter.status);
    if (auditFilter.tool) sp.set("tool", auditFilter.tool);
    if (auditFilter.role) sp.set("role", auditFilter.role);
    if (auditFilter.agent_family) sp.set("agent_family", auditFilter.agent_family);
    if (auditFilter.execution_id) sp.set("execution_id", auditFilter.execution_id);
    if (auditFilter.profile) sp.set("profile", auditFilter.profile);
    if (auditFilter.q) sp.set("q", auditFilter.q);
    if (auditFilter.hide_unverified) sp.set("hide_unverified", "true");
  }
  const path = `/api/audit?${sp.toString()}`;
  const scope = `${auditHostScopeKey()}:${path}`;
  const requestEvents = eventIds.length > 0
    ? async () => {
      const events = [];
      for (let start = 0; start < eventIds.length; start += INCIDENT_ID_BATCH_SIZE) {
        if (!visit.isCurrent()) return { events: [], nextBefore: null };
        const batch = new URLSearchParams();
        batch.set("limit", String(AUDIT_LIMIT));
        batch.set("ids", eventIds.slice(start, start + INCIDENT_ID_BATCH_SIZE).join(","));
        const chunk = await fetchJson(`/api/audit?${batch.toString()}`, { visit });
        if (!visit.isCurrent()) return { events: [], nextBefore: null };
        events.push(...chunk);
      }
      // Each batch is newest-first; restore that order across batches.
      return { events: events.sort((a, b) => b.id - a.id), nextBefore: null };
    }
    : async () => {
      const page = await fetchJsonPage(path, { visit });
      const head = { events: page.body, nextBefore: page.header(AUDIT_NEXT_BEFORE_HEADER) };
      return revalidateAuditTail(path, head, visit);
    };
  // A head for another scope retires the previous paging now, not when it
  // settles: an older page still in flight for the old scope must not paint
  // into the reset body, even if this head fails. A same-scope refresh keeps
  // its paging so mergeAuditHead can keep the loaded tail.
  if (auditPaging.path !== path) auditPaging = freshAuditPaging();
  // A slower search or the previous workspace must not paint over the visit
  // now on screen, and must not become the snapshot row expansion re-renders.
  return requestPanel("audit-body", scope, requestEvents, (head) => {
    mergeAuditHead(path, head, eventIds.length === 0);
    renderAudit(lastAudit, ctx);
  }, "audit-count");
}

function freshAuditPaging() {
  // `path` is the head request this paging belongs to; `epoch` changes
  // whenever older pages are dropped, so a late "load older" can tell its
  // cursor no longer continues what is on screen.
  return { path: null, nextBefore: null, loading: false, error: null, epoch: 0 };
}

// Whether `next` resumes strictly below `previous`. Audit cursors are event
// IDs walked newest to oldest; anything else counts as not advancing.
function auditCursorAdvances(previous, next) {
  const from = Number(previous);
  const to = Number(next);
  return Number.isFinite(from) && Number.isFinite(to) && to < from;
}

// Re-fetch the pages behind a same-scope head from the server, so a retained
// tail is revalidated against the window as the server now sees it. A relative
// `since` is reparsed on every request, so rows that aged out of the window
// simply do not come back; still-valid rows do, in paging order. Without this,
// the prior tail survived solely by ID and expired rows stayed on screen.
async function revalidateAuditTail(path, head, visit) {
  if (auditPaging.path !== path || lastAudit.length <= head.events.length || head.events.length === 0) return head;
  const headOldest = head.events[head.events.length - 1].id;
  const exhausted = head.events.length < AUDIT_LIMIT && !head.nextBefore;
  if (!exhausted && headOldest > lastAudit[0].id) return head;
  const priorOldest = lastAudit[lastAudit.length - 1].id;
  if (!head.nextBefore) return { ...head, tailRows: [], tailNextBefore: null, tailRevalidated: true, tailFloor: priorOldest };
  const seen = new Set(head.events.map(ev => ev.id));
  const tail = [];
  let cursor = head.nextBefore;
  let nextBefore = cursor;
  while (cursor) {
    if (visit && !visit.isCurrent()) return head;
    let page;
    try {
      page = await fetchJsonPage(`${path}&before=${encodeURIComponent(cursor)}`, { visit });
    } catch {
      // Keep a successful head even if an older page failed. Discard the
      // partial walk so the merge falls back to the complete prior tail.
      return head;
    }
    if (visit && !visit.isCurrent()) return head;
    for (const ev of page.body) {
      // Rows older than the loaded tail were never on screen; they stay
      // behind the Load older cursor rather than joining the retained tail.
      if (ev.id < headOldest && ev.id >= priorOldest && !seen.has(ev.id)) { seen.add(ev.id); tail.push(ev); }
    }
    nextBefore = page.header(AUDIT_NEXT_BEFORE_HEADER) || null;
    if (page.body.some(ev => ev.id < priorOldest)) { nextBefore = String(priorOldest); break; }
    // No cursor means the server reached the end of the window. An empty page
    // with a cursor is a capped scan that matched nothing: keep walking, since
    // older matches can sit behind it.
    if (!nextBefore) break;
    // Cursors descend. One that fails to advance would repeat the same page
    // forever; fall back to the complete prior tail instead.
    if (!auditCursorAdvances(cursor, nextBefore)) return head;
    if (Number(nextBefore) <= priorOldest) break;
    if (tail.length > 0 && tail[tail.length - 1].id <= priorOldest) break;
    cursor = nextBefore;
  }
  return { ...head, tailRows: tail, tailNextBefore: nextBefore, tailRevalidated: true, tailFloor: priorOldest };
}

// Fold a freshly fetched newest page into the rows already on screen. Older
// pages survive a refresh only when the new head reaches back to them: a head
// that ends above the newest loaded row may have skipped events in between.
function mergeAuditHead(path, head, pageable) {
  const sameScope = auditPaging.path === path;
  const prior = sameScope ? lastAudit : [];
  let rows = head.events;
  let nextBefore = head.nextBefore;
  let keptTail = false;
  if (pageable && sameScope && prior.length > rows.length && rows.length > 0) {
    const headOldest = rows[rows.length - 1].id;
    // A short head only proves it reaches the tail when the server reports the
    // window exhausted (no cursor). A capped short head resumes below its oldest
    // row, so it reaches the tail only by overlapping it.
    const exhausted = rows.length < AUDIT_LIMIT && !head.nextBefore;
    if (exhausted || headOldest <= prior[0].id) {
      // A revalidated head carries the tail the server returned afresh; only
      // an unrevalidated one (including a failed tail fetch) falls back to
      // the prior rows by ID.
      let tail;
      let tailNextBefore;
      if (head.tailRevalidated) {
        const walked = (head.tailRows || []).filter(ev => ev.id < headOldest);
        const walkedIds = new Set(walked.map(ev => ev.id));
        const floor = head.tailFloor;
        const loadedDuringRefresh = floor == null ? [] : prior.filter(ev => ev.id < floor && ev.id < headOldest && !walkedIds.has(ev.id));
        tail = walked.concat(loadedDuringRefresh);
        tailNextBefore = loadedDuringRefresh.length > 0 ? auditPaging.nextBefore : head.tailNextBefore;
      } else {
        tail = prior.filter(ev => ev.id < headOldest);
        tailNextBefore = auditPaging.nextBefore;
      }
      if (tail.length > 0) {
        rows = rows.concat(tail);
        nextBefore = tailNextBefore;
        keptTail = true;
      } else if (head.tailRevalidated) {
        nextBefore = head.tailNextBefore;
      }
    }
  }
  const droppedOlder = prior.length > head.events.length && !keptTail;
  if (!sameScope) {
    auditPaging = freshAuditPaging();
  } else if (droppedOlder) {
    auditPaging.epoch += 1;
    auditPaging.loading = false;
  }
  auditPaging.path = pageable ? path : null;
  auditPaging.nextBefore = pageable ? nextBefore : null;
  auditPaging.error = null;
  lastAudit = rows;
}

async function loadOlderAudit(ctx) {
  const state = auditPaging;
  const cursor = state.nextBefore;
  if (state.loading || !cursor || !state.path) return;
  const epoch = state.epoch;
  const stale = () => auditPaging !== state || state.epoch !== epoch;
  state.loading = true;
  state.error = null;
  renderAudit(lastAudit, ctx);
  try {
    const page = await fetchJsonPage(`${state.path}&before=${encodeURIComponent(cursor)}`);
    if (stale()) return;
    const seen = new Set(lastAudit.map(ev => ev.id));
    lastAudit = lastAudit.concat(page.body.filter(ev => !seen.has(ev.id)));
    state.nextBefore = page.header(AUDIT_NEXT_BEFORE_HEADER) || null;
  } catch (error) {
    if (stale()) return;
    state.error = error.message;
  }
  state.loading = false;
  renderAudit(lastAudit, ctx);
}

// The header count: rows on screen against the size of the selected window.
// The window total is the summary's unfiltered event count, so it is only
// comparable when the list and the summary cover the same window.
function auditCountLabel() {
  const shown = lastAudit.length;
  if (auditFilter.eventIds.length > 0) return `${shown}`;
  const window = effectiveAuditWindow();
  const total = window && auditWindowTotal && auditWindowTotal.window === window
    ? Math.max(auditWindowTotal.events, shown)
    : null;
  const hasMore = Boolean(auditPaging.nextBefore);
  const narrowed = Boolean(auditFilter.status || auditFilter.tool || auditFilter.role
    || auditFilter.agent_family || auditFilter.execution_id || auditFilter.profile
    || auditFilter.q || auditFilter.hide_unverified);
  if (total == null) return hasMore ? `${shown.toLocaleString()}+` : `${shown.toLocaleString()}`;
  if (!narrowed) return `${shown.toLocaleString()} of ${total.toLocaleString()} in ${window}`;
  return `${shown.toLocaleString()} ${hasMore ? "shown" : "matching"} · ${total.toLocaleString()} in ${window}`;
}

function updateAuditCount() {
  const count = $("audit-count");
  if (count && auditPaging.path) count.textContent = auditCountLabel();
}

function buildAuditFooter(ctx) {
  if (!auditPaging.path) return null;
  const { nextBefore, loading, error } = auditPaging;
  const footer = el("div", { class: "audit-more" });
  footer.dataset.key = "audit-more";
  footer.dataset.hash = JSON.stringify([Boolean(nextBefore), loading, error]);
  if (error) {
    footer.appendChild(el("span", { class: "audit-more-error", text: `Could not load older events: ${error}` }));
  }
  if (nextBefore) {
    const button = el("button", {
      class: "audit-more-btn",
      type: "button",
      text: loading ? "Loading older events…" : "Load older events",
    });
    button.disabled = loading;
    button.addEventListener("click", () => { void loadOlderAudit(ctx); });
    footer.appendChild(button);
  } else if (!error) {
    footer.appendChild(el("span", { class: "audit-more-end", text: "No older events in the selected window." }));
  }
  return footer;
}

function isNamedTool(name) {
  const trimmed = String(name || "").trim();
  return trimmed.length > 0 && trimmed !== "unknown";
}

function formatFailureRatePct(rate) {
  return `${((Number(rate) || 0) * 100).toFixed(1)}%`;
}

function incidentScanPartialCoverageNote(scanLimit) {
  const limit = Number(scanLimit) || 0;
  const scannedRows = limit > 0
    ? `the newest ${limit.toLocaleString()} non-success audit rows`
    : "the capped non-success audit sample";
  return `Partial coverage: counts include only ${scannedRows} in this window. Older failures and affected runs may be omitted.`;
}

function appendToolIdentifier(container, value) {
  const segments = String(value ?? "").split(".");
  segments.forEach((segment, index) => {
    if (index > 0) {
      container.appendChild(document.createTextNode("."));
      container.appendChild(document.createElement("wbr"));
    }
    container.appendChild(document.createTextNode(segment));
  });
}

// The headline failure rate is the first line of the per-tool failures panel it
// summarises (STD-07 §R29). Its definition sits behind an info icon (§R13), so
// it reads on hover, keyboard focus or tap rather than as a caption.
function toolCallFailureRateLine(stats, coverage) {
  const failed = Number(stats && stats.failed) || 0;
  const total = Number(stats && stats.total) || 0;
  const rate = stats && stats.rate != null ? Number(stats.rate) : (total ? failed / total : 0);
  const denied = Number(stats && stats.denied) || 0;
  return el("div", { class: "tool-call-failure-rate" }, [
    el("span", { text: `${formatFailureRatePct(rate)} · ${failed} failed / ${total} tool calls` }),
    pinnedInfoHint(`Raw status=failure over successful + failed callable tool calls (tool run + tool run-mcp). ${denied} denied calls excluded. Distinct from unexpected failure rate. ${figureCoverageText(coverage, "tools")}`.trim()),
  ]);
}

// The model table's population, in the same line as the per-tool rate.
function toolCallCoverageLine(coverage) {
  return el("div", { class: "tool-call-failure-rate" }, [
    el("span", { text: `${(Number(coverage.counted) || 0).toLocaleString()} tool calls` }),
    pinnedInfoHint(figureCoverageText(coverage, "model and tool pairs"), { label: "About the calls counted by model" }),
  ]);
}

// How many ranked tools a cut table leaves out; nothing when it lists them all.
function rankingCutNote(shown, coverage) {
  const past = groupsPastLimit(coverage);
  if (!past) return null;
  return el("div", { class: "rel-table-footer" }, [
    el("span", { class: "rel-table-meta", text: `Showing top ${shown} of ${(shown + past).toLocaleString()} tools` }),
  ]);
}

function renderFailuresByToolCard(rateRows, failuresRows, onCardClick, capped = false, scanLimit = 0, coverage = null) {
  const failByTool = new Map();
  for (const f of failuresRows) {
    if (isNamedTool(f.tool)) failByTool.set(f.tool, f);
  }

  // Same card chrome and title row as the per-tool panel beside it, so the
  // side-by-side pair's headers share a top edge and height (§R2).
  const panel = el("div", { class: "card card-flush audit-summary-card" });
  panel.appendChild(el("h3", { class: "card-title section-title" }, [
    `Unexpected failures by callable tool${capped ? " · capped counts" : ""}`,
    pinnedInfoHint(`Comparable calls = successful + unexpected failed callable tool calls. ${figureCoverageText(coverage, "tools")}`.trim(), {
      id: "unexpected-failures-hint-text",
      label: "About unexpected failure counts",
    }),
  ]));
  const body = el("div", { class: "card-body tool-health-body" });
  if (capped) {
    body.appendChild(el("div", {
      class: "metric-trend",
      text: `${incidentScanPartialCoverageNote(scanLimit)} Unexpected-failure counts are scanned, while successful-call counts cover the full window; rates can be understated.`,
    }));
  }
  const grid = el("div", { class: "tool-health-grid" });

  for (const row of rateRows) {
    if (!isNamedTool(row.tool)) continue;
    const rate = row.rate || 0;
    const severity = rate >= 0.14 ? "critical" : rate >= 0.05 ? "warning" : "normal";
    const card = el("div", { class: `card health-card ${severity}` });

    const header = el("div", { class: "card-header" });
    const toolName = el("span", { class: "tool-name" });
    appendToolIdentifier(toolName, row.tool);
    header.appendChild(toolName);
    header.appendChild(el("span", {
      class: "badge mono",
      "data-tone": severity === "critical" ? "danger" : severity === "warning" ? "warning" : null,
      text: `${(rate * 100).toFixed(1)}% Unexpected Failure Rate`,
    }));
    card.appendChild(header);

    const body = el("div", { class: "card-body" });
    const breakdown = failByTool.get(row.tool);
    const failures = row.failures != null ? row.failures : (breakdown ? (breakdown.count || 0) : 0);
    const total = row.total || 0;
    const failureWord = failures === 1 ? "failure" : "failures";
    const trendText = `${failures} unexpected ${failureWord} / ${total} comparable calls`;
    body.appendChild(el("span", { class: "metric-trend", text: trendText }));
    card.appendChild(body);

    if (onCardClick) {
      card.setAttribute("aria-label", `Filter unexpected failures by ${row.tool}`);
      makeToggleRow(card, { onToggle: () => onCardClick(row) });
    }
    grid.appendChild(card);
  }

  body.appendChild(grid);
  panel.appendChild(body);
  const cut = rankingCutNote(rateRows.length, coverage);
  if (cut) panel.appendChild(cut);
  return panel;
}

// ORB-20482 — the failures-by-tool table reached 50 rows, pushing the rest
// of the Tools pane more than 2000px below the fold. The initial view shows
// the top slice and reveals the rest on demand, mirroring the pipeline
// reliability tables. Ordering and rates are the caller's; only the
// presentation is bounded.
const AUDIT_TOOL_FAILURES_VISIBLE_ROWS = 10;
const AUDIT_TOOL_FAILURES_CARD_KEY = "tool-call-failures";
// One card holds both tool-call failure tables; each tab keeps its own
// "Show all" expansion under its own key.
const AUDIT_TOOL_FAILURES_TOOL_TAB_KEY = "tool-call-failures-by-tool";
const AUDIT_TOOL_FAILURES_MODEL_TAB_KEY = "tool-call-failures-by-model";
const AUDIT_TOOL_FAILURES_TABS = [["tool", "By tool"], ["model", "By model"]];
const expandedAuditSummaryCards = new Set();
let auditToolFailuresTab = "tool";
let lastAuditSummaryPayload = null;

function toggleAuditSummaryCard(cardKey) {
  if (expandedAuditSummaryCards.has(cardKey)) expandedAuditSummaryCards.delete(cardKey);
  else expandedAuditSummaryCards.add(cardKey);
  if (lastAuditSummaryPayload) {
    renderAuditSummary(lastAuditSummaryPayload.data, lastAuditSummaryPayload.ctx);
  }
}

// The tool-call failures tab is card state like the expansion set: it survives
// the 30-second refresh and resets only when the page reloads.
function pickAuditToolFailuresTab(tab) {
  if (auditToolFailuresTab === tab) return;
  auditToolFailuresTab = tab;
  if (lastAuditSummaryPayload) {
    renderAuditSummary(lastAuditSummaryPayload.data, lastAuditSummaryPayload.ctx);
  }
}

function buildAuditSummaryTable(items, cols, onRowClick) {
  const formatCell = (col, item) => (col.format ? col.format(item[col.key]) : item[col.key]);
  const secondaryCols = cols.filter((col) => col.secondary);
  const foldModelInNarrow = cols.some((col) => col.key === "model") && secondaryCols.length > 0;

  const table = el("table", { class: "summary-table" });
  const thead = el("thead");
  const tr = el("tr");
  for (const c of cols) {
    const classes = [
      c.num ? "num" : "",
      c.secondary ? "summary-secondary" : "",
      foldModelInNarrow && c.key === "model" ? "summary-narrow-hide" : "",
    ].filter(Boolean).join(" ");
    const th = el("th", { class: classes, title: c.title });
    if (foldModelInNarrow && c.key === "tool") {
      th.appendChild(el("span", { class: "summary-narrow-only", text: "model / " }));
      th.appendChild(document.createTextNode(c.label));
    } else {
      th.textContent = c.label;
    }
    th.dataset.column = c.key;
    tr.appendChild(th);
  }
  thead.appendChild(tr);
  table.appendChild(thead);

  const tbody = el("tbody");
  for (const item of items) {
    const row = el("tr");
    if (onRowClick) {
      row.classList.add("clickable");
      const metricSummary = cols
        .filter((col) => col.num)
        .map((col) => {
          const label = col.key === "unexpected" ? "unexpected" : col.label;
          const value = formatCell(col, item);
          return `${label}: ${value ?? "-"}`;
        })
        .join(", ");
      const actionSummary = item.tool ? `Filter Events by ${item.tool}` : null;
      const description = [actionSummary, metricSummary].filter(Boolean).join("; ");
      // The row is the control. A cell title would be a native tooltip on
      // that button; the values stay visible or in the accessible description.
      makeToggleRow(row, { onToggle: () => onRowClick(item), description });
    }
    for (const c of cols) {
      const val = formatCell(c, item);
      const title = c.num ? String(val ?? "") : cols.map(col => {
        const value = formatCell(col, item);
        return `${col.title || col.label}: ${value ?? "-"}`;
      }).join("; ");
      const classes = [
        c.num ? "num" : "",
        c.secondary ? "summary-secondary" : "",
        foldModelInNarrow && c.key === "model" ? "summary-narrow-hide" : "",
      ].filter(Boolean).join(" ");
      const td = el("td", { class: classes });
      if (!onRowClick) td.title = title;
      if (c.render) {
        td.textContent = c.render(item[c.key], item, td);
      } else if (c.key === "tool") {
        if (foldModelInNarrow) {
          td.appendChild(el("div", { class: "summary-narrow-model", text: item.model ?? "" }));
        }
        const toolNode = el("div", { class: "summary-tool-id" });
        appendToolIdentifier(toolNode, val);
        td.appendChild(toolNode);
        if (secondaryCols.length > 0) {
          const secondaryText = secondaryCols
            .map((col) => {
              const value = formatCell(col, item);
              return `${value ?? "-"} ${col.label}`;
            })
            .join(" · ");
          td.appendChild(el("div", { class: "summary-secondary-meta", text: secondaryText }));
        }
      } else {
        td.textContent = val ?? "";
      }
      td.dataset.column = c.key;
      row.appendChild(td);
    }
    tbody.appendChild(row);
  }
  table.appendChild(tbody);
  return table;
}

function boundedAuditSummaryTable(items, cols, onRowClick, cardKey, unit) {
  return (body) => {
    if (!items || items.length === 0) {
      body.appendChild(el("div", { class: "empty-state compact", text: "No data" }));
      return;
    }
    if (items.length <= AUDIT_TOOL_FAILURES_VISIBLE_ROWS) {
      body.appendChild(buildAuditSummaryTable(items, cols, onRowClick));
      return;
    }
    const expanded = expandedAuditSummaryCards.has(cardKey);
    const visible = expanded ? items : items.slice(0, AUDIT_TOOL_FAILURES_VISIBLE_ROWS);
    body.appendChild(buildAuditSummaryTable(visible, cols, onRowClick));
    const metaText = expanded
      ? `Showing all ${items.length} ${unit}`
      : `Showing top ${visible.length} of ${items.length} ${unit}`;
    const meta = el("span", { class: "rel-table-meta", text: metaText });
    const toggle = el("button", {
      class: "mx-link-btn",
      type: "button",
      text: expanded ? `Show top ${AUDIT_TOOL_FAILURES_VISIBLE_ROWS}` : `Show all ${items.length} ${unit}`,
      "aria-expanded": String(expanded),
    });
    toggle.addEventListener("click", (event) => {
      event.stopPropagation();
      toggleAuditSummaryCard(cardKey);
    });
    body.appendChild(el("div", { class: "rel-table-footer" }, [meta, toggle]));
  };
}

function renderAuditSummary(data, ctx) {
  lastAuditSummaryPayload = { data, ctx };
  const events = Number(data && data.events);
  auditWindowTotal = Number.isFinite(events) && data.window ? { events, window: data.window } : null;
  updateAuditCount();
  const container = $("audit-summary-body");
  if (!container) return;

  // ORB-11655: keyed cards, so the 30 s refresh replaces only the cards whose
  // data moved. Emptying the container instead collapsed this scroll box and
  // dropped the operator's scroll position on every tick.
  const cards = [];
  const addCard = (key, card, source) => {
    card.dataset.key = key;
    card.dataset.hash = JSON.stringify(source);
    cards.push(card);
  };

  const createCard = (title, renderBody, scrollableBody = false, titleControls = null, hint = null) => {
    const card = el("div", { class: "card card-flush audit-summary-card" });
    const head = el("div", { class: titleControls ? "card-title section-title card-title-controls" : "card-title section-title" });
    if (titleControls) {
      head.appendChild(el("span", { text: title, title }));
      head.appendChild(titleControls);
    } else {
      head.textContent = title;
    }
    if (hint) head.appendChild(hint);
    card.appendChild(head);
    const body = el("div", { class: "card-body" });
    if (scrollableBody) {
      body.tabIndex = 0;
      body.setAttribute("role", "region");
      body.setAttribute("aria-label", title);
    }
    renderBody(body);
    card.appendChild(body);
    return card;
  };

  const renderTable = (items, cols, onRowClick) => {
    return (body) => {
      if (!items || items.length === 0) {
        body.appendChild(el("div", { class: "empty-state compact", text: "No data" }));
        return;
      }
      body.appendChild(buildAuditSummaryTable(items, cols, onRowClick));
    };
  };

  // A tool's row opens its events under Health for the summary's window,
  // keeping the other filters Events was left with.
  const filterByTool = (item) => {
    auditFilter.tool = item.tool;
    auditFilter.eventIds = [];
    auditFilter.since = data.window || "24h";
    syncAuditControls();
    window.location.hash = buildAuditHash();
  };

  const windowLabel = data.window || "24h";
  const title = $("audit-summary-title");
  if (title) title.textContent = `Tool calls ${windowLabel}`;

  // One card, two tabs: By tool (the default) and By model. The headline rate
  // opens the By tool tab it summarises (STD-07 §R29), so the card also appears
  // with no rows when only the rate is present.
  const coverage = data.coverage || {};
  const failureRate = data.tool_call_failure_rate;
  const namedToolFailures = (data.tool_call_failures_by_tool || []).filter((row) => isNamedTool(row.tool));
  const namedModelFailures = (data.tool_call_failures_by_model || []).filter((row) => isNamedTool(row.tool));
  if (failureRate || namedToolFailures.length || namedModelFailures.length) {
    const tab = auditToolFailuresTab;
    const renderToolRows = boundedAuditSummaryTable(namedToolFailures, [
      { key: "tool", label: "tool" },
      { key: "failed", label: "failed", num: true },
      { key: "total", label: "total", num: true, secondary: true, title: "Successful + failed calls; denied calls excluded" },
      { key: "rate", label: "rate", num: true, format: (v) => formatFailureRatePct(v) },
      { key: "unexpected", label: "unexp.", num: true, secondary: true, title: "Failed calls classified as unexpected" },
      { key: "denied", label: "denied", num: true, title: "Calls recorded as denied; excluded from total and rate" },
    ], filterByTool, AUDIT_TOOL_FAILURES_TOOL_TAB_KEY, "tools");
    const renderModelRows = boundedAuditSummaryTable(namedModelFailures, [
      { key: "model", label: "model", title: "Server-derived session model, not the authenticated role" },
      { key: "tool", label: "tool" },
      { key: "failed", label: "failed", num: true },
      { key: "total", label: "total", num: true, secondary: true, title: "Successful + failed calls; denied calls excluded" },
      { key: "rate", label: "rate", num: true, format: (v) => formatFailureRatePct(v) },
      { key: "unexpected", label: "unexp.", num: true, secondary: true, title: "Failed calls classified as unexpected" },
      { key: "denied", label: "denied", num: true, title: "Calls recorded as denied; excluded from total and rate" },
    ], filterByTool, AUDIT_TOOL_FAILURES_MODEL_TAB_KEY, "models");
    const tabGroup = el("div", { class: "mx-seg audit-tool-failures-tabs", role: "group", "aria-label": "Group tool call failures by" });
    for (const [key, text] of AUDIT_TOOL_FAILURES_TABS) {
      const on = key === tab;
      const button = el("button", { class: on ? "mx-seg-btn on" : "mx-seg-btn", type: "button", text, "aria-pressed": on ? "true" : "false" });
      button.addEventListener("click", () => pickAuditToolFailuresTab(key));
      tabGroup.appendChild(button);
    }
    addCard(AUDIT_TOOL_FAILURES_CARD_KEY, createCard(
      "Tool call failures",
      (body) => {
        if (tab === "model") {
          if (coverage.tool_call_failures_by_model) body.appendChild(toolCallCoverageLine(coverage.tool_call_failures_by_model));
          renderModelRows(body);
          return;
        }
        if (failureRate) body.appendChild(toolCallFailureRateLine(failureRate, coverage.tool_call_failures_by_tool));
        renderToolRows(body);
      },
      true,
      tabGroup,
    ), [
      namedToolFailures,
      namedModelFailures,
      windowLabel,
      failureRate,
      coverage.tool_call_failures_by_tool,
      coverage.tool_call_failures_by_model,
      tab,
      expandedAuditSummaryCards.has(AUDIT_TOOL_FAILURES_TOOL_TAB_KEY),
      expandedAuditSummaryCards.has(AUDIT_TOOL_FAILURES_MODEL_TAB_KEY),
    ]);
  }

  const namedRates = (data.failure_rate_by_tool || []).filter((row) => isNamedTool(row.tool));
  const namedFailures = (data.failures_by_tool || []).filter((row) => isNamedTool(row.tool));
  const incidentScanCapped = data.failure_incidents_truncated === true;
  const incidentScanLimit = Number(data.failure_incidents_scan_limit) || 0;
  if (namedRates.length) {
    addCard("failures-by-tool", renderFailuresByToolCard(
      namedRates,
      namedFailures,
      filterByTool,
      incidentScanCapped,
      incidentScanLimit,
      coverage.failure_rate_by_tool,
    ), [namedRates, namedFailures, incidentScanCapped, incidentScanLimit, coverage.failure_rate_by_tool]);
  }

  const categoryOrder = ["unexpected", "expected", "denied", "diagnostic", "deferred"];
  const categories = data.failure_categories || {};
  const categoryRows = categoryOrder.map((key) => ({
    key,
    label: (categories[key] && categories[key].label) || key,
    incidents: Number(categories[key] && categories[key].incidents) || 0,
    raw_events: Number(categories[key] && categories[key].raw_events) || 0,
    affected_runs: Number(categories[key] && categories[key].affected_runs) || 0,
  }));
  if (categoryRows.some((row) => row.incidents || row.raw_events)) {
    const capped = incidentScanCapped;
    const scanLimit = incidentScanLimit;
    const card = createCard(
      `Failure categories${capped ? " · capped counts" : ""}`,
      renderTable(categoryRows, [
        { key: "label", label: "class", title: "Failure classification", render: (value, row, td) => {
          // The full name is visible now, so a tooltip would only repeat it (STD-07 R32).
          td.removeAttribute("title");
          return INCIDENT_CLASS_TITLES[row.key] || value;
        } },
        { key: "incidents", label: "inc.", num: true, title: "Incidents" },
        { key: "raw_events", label: "events", num: true, title: "Raw events" },
        { key: "affected_runs", label: "runs", num: true, title: "Affected runs. A run with failures in several classes counts in each, so the classes do not add up to a total" },
      ]),
    );
    if (capped) {
      card.appendChild(el("div", {
        class: "metric-trend audit-card-note",
        text: incidentScanPartialCoverageNote(scanLimit),
      }));
    }
    addCard("failure-categories", card, [categoryRows, capped, scanLimit]);
  }

  const lifecycleFailures = Number(data.lifecycle_diagnostic_events) || 0;
  const lifecycleIncidents = Number(data.lifecycle_diagnostic_incidents) || 0;
  if (lifecycleFailures > 0 || lifecycleIncidents > 0) {
    const label = data.lifecycle_diagnostic_label || "lifecycle diagnostics";
    const lifecycleTitle = `${label}${incidentScanCapped ? " · capped counts" : ""}`;
    const lifecycleCard = el("div", { class: "card card-flush audit-summary-card lifecycle-failure-card" });
    lifecycleCard.appendChild(el("div", { class: "card-title section-title" }, [
      lifecycleTitle,
      pinnedInfoHint("Failure-only diagnostic surfaces; excluded from callable-tool denominators and rates.", {
        id: "lifecycle-diagnostics-hint-text",
        label: "About lifecycle diagnostics",
      }),
    ]));
    const body = el("div", { class: "card-body" });
    body.appendChild(el("div", {
      class: "lifecycle-failure-counts",
      text: `${lifecycleIncidents} incidents · ${lifecycleFailures} raw events · ${Number(data.lifecycle_diagnostic_affected_run_count) || 0} affected runs`,
    }));
    if (incidentScanCapped) {
      body.appendChild(el("div", {
        class: "metric-trend",
        text: incidentScanPartialCoverageNote(incidentScanLimit),
      }));
    }
    lifecycleCard.appendChild(body);
    addCard("lifecycle-diagnostics", lifecycleCard, [
      label,
      lifecycleIncidents,
      lifecycleFailures,
      Number(data.lifecycle_diagnostic_affected_run_count) || 0,
      incidentScanCapped,
      incidentScanLimit,
    ]);
  }

  if (data.duration_by_tool) {
    const durations = data.duration_by_tool.filter(row => isNamedTool(row.tool));
    const durationCoverage = coverage.duration_by_tool;
    const durationHint = durationCoverage
      ? pinnedInfoHint(figureCoverageText(durationCoverage, "tools"), { id: "duration-by-tool-hint-text", label: "About the duration ranking" })
      : null;
    const durationCard = createCard("Top duration (avg)", renderTable(
      durations,
      [
        { key: "tool", label: "tool" },
        { key: "count", label: "count", num: true },
        { key: "avg", label: "avg", num: true, format: (v) => fmtDuration(v) },
        { key: "p95", label: "p95", num: true, format: (v) => fmtDuration(v) }
      ],
      filterByTool
    ), false, null, durationHint);
    const cut = rankingCutNote(durations.length, durationCoverage);
    if (cut) durationCard.appendChild(cut);
    addCard("duration-by-tool", durationCard, [durations, durationCoverage]);
  }

  syncNodes(container, cards);
}

onWorkspaceChange(() => {
  lastAudit = [];
  auditPaging = freshAuditPaging();
  auditWindowTotal = null;
  lastAuditSummaryPayload = null;
  const currentHostRevision = getHostRevision();
  if (currentHostRevision !== lastAuditHostRevision) {
    lastAuditHostRevision = currentHostRevision;
    expandedAuditIds.clear();
    if (auditFilter.eventIds.length > 0 && !isCurrentHostToken(auditFilter.eventHost)) {
      clearExactIncidentScope();
    }
  }
  syncAuditControls();
});

// The workspace chip shows a name, which arrives with the workspace list.
onWorkspaceNamesChange(() => renderScopeChips());

function effectiveAuditWindow() {
  if (auditFilter.since) return auditFilter.since;
  return getWindow() === "all" ? null : getWindow();
}

function emptyAuditFilter() {
  return {
    status: null,
    q: "",
    tool: null,
    role: null,
    agent_family: null,
    execution_id: null,
    profile: null,
    eventIds: [],
    eventHost: null,
    since: getWindow() === "all" ? null : getWindow(),
    metric: null,
    hide_unverified: false,
  };
}

function navigateToAuditExecution(executionId, ctx) {
  auditFilter = emptyAuditFilter();
  auditFilter.execution_id = executionId;
  syncAuditControls();
  window.location.hash = buildAuditHash();
}

/// Navigates to Events pre-filtered by the exact recorded `role`.
/// Clears unrelated filters so the landing page is the role view.
function navigateToRole(role, ctx) {
  navigateToDrilldown({ role }, ctx);
}

/// Family, role, or metric drill-down into Health › Incidents › Events.
/// Incidents use this for evidence. Carries the shared dashboard window and
/// records the source metric so the landing chips explain the scope. A
/// drill-down without a status lists every status.
function navigateToDrilldown(opts = {}, ctx) {
  const eventIds = Array.isArray(opts.eventIds)
    ? [...new Set(opts.eventIds.filter(id => Number.isSafeInteger(id) && id > 0))]
    : [];
  if (eventIds.length > 0 && opts.eventHost && !isCurrentHostToken(opts.eventHost)) return;
  auditFilter = emptyAuditFilter();
  auditFilter.eventIds = eventIds;
  auditFilter.eventHost = eventIds.length > 0 ? currentHostToken() : null;
  auditFilter.role = auditFilter.eventIds.length > 0 ? null : (opts.role || null);
  auditFilter.agent_family = auditFilter.eventIds.length > 0 ? null : (opts.agent_family || null);
  auditFilter.metric = auditFilter.eventIds.length > 0 ? null : (opts.metric || null);
  auditFilter.status = auditFilter.eventIds.length > 0 ? null : (opts.status || null);
  // Surface and status filters remain useful for ordinary metric drilldowns.
  // Incident drilldowns supply exact event IDs and clear these broader filters.
  auditFilter.tool = auditFilter.eventIds.length > 0 ? null : (opts.tool || null);
  if (opts.window) auditFilter.since = opts.window === "all" ? null : opts.window;
  if (eventIds.length > 0) persistScopeToUrl();
  syncAuditControls();
  window.location.hash = buildAuditHash();
}

function buildAuditChips(ctx) {
  const container = $("audit-filter");
  if (!container) return;
  container.innerHTML = "";
  const allChip = el("button", { class: "chip", text: "all" });
  allChip.dataset.status = ALL_STATUSES;
  allChip.addEventListener("click", () => {
    if (isExactAuditMode()) return;
    auditFilter.status = null;
    syncAuditControls();
    window.location.hash = buildAuditHash();
  });
  container.appendChild(allChip);
  for (const status of AUDIT_STATUSES) {
    const chip = el("button", { class: "chip", text: status === "non_success" ? "failure + denied" : status });
    chip.dataset.status = status;
    chip.addEventListener("click", () => {
      if (isExactAuditMode()) return;
      auditFilter.status = auditFilter.status === status ? null : status;
      syncAuditControls();
      const hash = buildAuditHash();
      window.location.hash = hash;
    });
    container.appendChild(chip);
  }
  const hideChip = el("button", {
    class: "chip",
    type: "button",
    text: "hide unconfirmed successes",
    "aria-description": "Hide successful calls from the unconfirmed caller (probe and federated reads). Their failures and denials stay listed.",
  });
  hideChip.dataset.toggle = "hide_unverified";
  hideChip.addEventListener("click", () => {
    if (isExactAuditMode()) return;
    auditFilter.hide_unverified = !auditFilter.hide_unverified;
    syncAuditControls();
    window.location.hash = buildAuditHash();
  });
  container.appendChild(hideChip);
  wireAuditFold();
  syncAuditControls();
}

function wireAuditSearch(ctx) {
  const input = $("audit-search");
  if (!input) return;
  input.addEventListener("input", (e) => {
    if (isExactAuditMode()) return;
    auditFilter.q = e.target.value.trim();
    if (auditSearchDebounce) clearTimeout(auditSearchDebounce);
    auditSearchDebounce = setTimeout(() => {
      auditSearchDebounce = null;
      if (isExactAuditMode()) return;
      const hash = buildAuditHash();
      if (window.location.hash !== hash) {
        window.location.hash = hash;
      } else {
        doRefresh(ctx);
      }
    }, 250);
  });
}

const AUDIT_SAID = { success: "succeeded", failure: "failed", denied: "was denied" };

function renderAudit(events, ctx) {
  const body = $("audit-body");
  if (!body) return;
  const count = $("audit-count");
  if (count) count.textContent = auditPaging.path ? auditCountLabel() : `${events.length}`;
  const footer = buildAuditFooter(ctx);

  if (events.length === 0) {
    syncNodes(body, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: "No audit events match the current filter." }),
    ]), ...(footer && auditPaging.nextBefore ? [footer] : [])]);
    return;
  }

  let table = body.querySelector("table.scoreboard-table");
  let tbody;
  if (!table) {
    table = el("table", { class: "scoreboard-table card-table audit-table" });
    table.dataset.key = "audit-table";
    table.dataset.hash = "audit-table";
    const thead = el("thead");
    const headRow = el("tr");
    for (const col of AUDIT_COLUMNS) {
      headRow.appendChild(el("th", { class: col.num ? "num" : "", text: col.label, title: col.title }));
    }
    thead.appendChild(headRow);
    table.appendChild(thead);
    tbody = el("tbody");
    table.appendChild(tbody);
  } else {
    tbody = table.querySelector("tbody");
  }

  const frag = document.createDocumentFragment();
  for (const ev of events) {
    const exit = ev.exit_code;
    const exitClass = exit != null && exit !== 0 ? "num exit-fail" : "num";
    const targetValue = ev.target_id || ev.target_type || "";
    const target = targetValue === ev.tool_name ? "" : targetValue;
    const cmd = ev.subcommand ? `${ev.command} ${ev.subcommand}` : ev.command;
    const expandedKey = auditExpandedKey(ev.id);
    const expanded = expandedAuditIds.has(expandedKey);
    const tr = el("tr", { class: "audit-row" });
    tr.dataset.key = `audit-${expandedKey}`;
    // Expansion is part of the row's identity: without it the keyed diff reuses
    // the collapsed node and drops the `expanded` class and `aria-expanded`
    // the toggle just set.
    // Include the displayed relative age so syncNodes rebuilds the row when
    // the age advances instead of reusing the first-render age forever.
    tr.dataset.hash = `${expandedKey}-${ev.status}-${exit}-${expanded}-${formatAge(ev.timestamp)}`;
    // The row is a button, so it carries no native tooltip. The event id, the
    // absolute time and an unconfirmed caller stay in the accessible description.
    const described = [`Event ${ev.id}`];
    const when = formatDateTime(ev.timestamp);
    if (when && when !== "-") described.push(when);
    if (ev.role === "unverified") described.push("Caller identity has not been confirmed");
    tr.setAttribute("aria-description", described.join(". "));
    tr.appendChild(el("td", { class: "c-time", text: formatAge(ev.timestamp) }));
    const statusTd = el("td", { class: "c-status" });
    statusTd.appendChild(el("span", { class: `audit-status ${ev.status}`, text: ev.status }));
    tr.appendChild(statusTd);
    tr.appendChild(el("td", { class: "c-role", text: auditActorLabel(ev.role) }));
    const commandTd = el("td", { class: "c-command", text: ev.tool_name || cmd || "-" });
    // On a phone the row opens with a sentence; above that width the status
    // column says the same.
    commandTd.appendChild(el("span", { class: `audit-said ${ev.status}`, text: ` ${AUDIT_SAID[ev.status] || ev.status}` }));
    tr.appendChild(commandTd);
    tr.appendChild(el("td", { class: "c-target", text: target }));
    tr.appendChild(el("td", { class: "num c-duration", text: fmtDuration(ev.duration_ms) }));
    tr.appendChild(el("td", { class: `${exitClass} c-exit`, text: exit == null ? "-" : String(exit) }));
    if (expanded) tr.classList.add("expanded");
    makeToggleRow(tr, {
      expanded,
      // The detail row only exists while the event is open, so the IDREF is
      // only published while it actually resolves.
      controls: expanded ? `audit-detail-${ev.id}` : null,
      onToggle: () => {
        if (expandedAuditIds.has(expandedKey)) expandedAuditIds.delete(expandedKey);
        else expandedAuditIds.add(expandedKey);
        renderAudit(lastAudit, ctx);
      },
    });
    frag.appendChild(tr);

    if (expanded) {
      frag.appendChild(buildAuditDetailRow(ev));
    }
  }
  syncNodes(tbody, Array.from(frag.children));
  syncNodes(body, footer ? [table, footer] : [table]);
}

function buildAuditDetailRow(ev) {
  const tr = el("tr", { class: "audit-detail-row" });
  tr.dataset.key = `audit-detail-${auditExpandedKey(ev.id)}`;
  // The event row's `aria-controls` points here, so the detail needs a real id.
  tr.id = `audit-detail-${ev.id}`;
  tr.dataset.hash = JSON.stringify(ev);
  const td = el("td");
  td.colSpan = AUDIT_COLUMNS.length;
  td.addEventListener("click", (e) => e.stopPropagation());

  const meta = el("div", { class: "audit-detail-meta" });
  const addMeta = (label, value, className = null) => {
    if (value == null || value === "") return;
    meta.appendChild(el("span", { class: className }, [
      el("span", { class: "label", text: `${label}:` }),
      el("span", { class: "value", text: String(value) }),
    ]));
  };
  const addMetaLink = (label, value, href) => {
    if (value == null || value === "") return;
    const link = el("a", { class: "value audit-detail-link", text: String(value) });
    link.href = href;
    meta.appendChild(el("span", {}, [
      el("span", { class: "label", text: `${label}:` }),
      link,
    ]));
  };
  // What a phone's row leaves out stands first on the opened event.
  addMeta("actor", auditActorLabel(ev.role), "audit-phone-fact");
  addMeta("target", ev.target_id || ev.target_type, "audit-phone-fact");
  addMeta("exit", ev.exit_code ?? "-", "audit-phone-fact");
  addMeta("duration", fmtDuration(ev.duration_ms), "audit-phone-fact");
  addMeta("execution_id", ev.execution_id);
  addMeta("session_id", ev.session_id);
  addMeta("task_id", ev.task_id || "-");
  if (ev.job_run_id) {
    addMetaLink(
      "job_run_id",
      ev.job_run_id,
      runHref(ev.job_run_id),
    );
  } else {
    addMeta("job_run_id", "-");
  }
  addMeta("activity_id", ev.activity_id || "-");
  if (ev.step_index != null) {
    addMeta("step_index", ev.step_index);
  }
  addMeta("host", ev.host);
  addMeta("pid", ev.pid);
  addMeta("cwd", ev.working_directory);
  addMeta("timestamp", formatDateTime(ev.timestamp));
  td.appendChild(meta);

  if (ev.arguments_json) {
    const block = el("div", { class: "audit-detail-block" });
    block.appendChild(el("div", { class: "label", text: "arguments" }));
    let pretty = ev.arguments_json;
    try {
      pretty = JSON.stringify(JSON.parse(ev.arguments_json), null, 2);
    } catch (_) {
      /* leave raw */
    }
    block.appendChild(el("pre", { text: pretty }));
    td.appendChild(block);
  }
  if (ev.stderr_truncated) {
    const block = el("div", { class: "audit-detail-block" });
    block.appendChild(el("div", { class: "label", text: "stderr (truncated)" }));
    block.appendChild(el("pre", { text: ev.stderr_truncated }));
    td.appendChild(block);
  }
  if (ev.stdout_truncated) {
    const block = el("div", { class: "audit-detail-block" });
    block.appendChild(el("div", { class: "label", text: "stdout (truncated)" }));
    block.appendChild(el("pre", { text: ev.stdout_truncated }));
    td.appendChild(block);
  }
  if (ev.error_message) {
    const block = el("div", { class: "audit-detail-block" });
    block.appendChild(el("div", { class: "label", text: "error" }));
    block.appendChild(el("pre", { text: ev.error_message }));
    td.appendChild(block);
  }

  tr.appendChild(td);
  return tr;
}

export {
  // hash/subtab/control sync
  buildAuditHash,
  syncAuditControls,
  effectiveAuditWindow,
  // refresh entry points
  fetchAndRenderAudit,
  renderAuditSummary,
  // module init
  buildAuditChips,
  wireAuditSearch,
  // cross-domain navigation
  navigateToAuditExecution,
  navigateToRole,
  navigateToDrilldown,
  // hash → state import used by setActiveTab
  applyAuditHashQuery,
};
