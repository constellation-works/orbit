// Orbit dashboard router (hash routing + top-tab + subtab wiring).
// Pure vanilla JS, split into ES module with no build step.
//
// Moved from app.js (router was the widest cross-cut for subsequent module splits).
// Owns: TABS, the Health and Analytics subtabs and their secondary views, the
// Agents role tabs (under Analytics),
// RUN_DETAIL_SUBTABS, KNOWLEDGE_SUBTABS, parseHashRoute, setActiveTab, set*Subtab
// helpers, initTabs, navigateToRun.
//
// All mutable dashboard state remains in app.js. Router receives a context object
// (from app.js routerContext()) providing getters/setters + callbacks for renders,
// refresh, log fit, and audit/codebase pass-throughs. This avoids circular imports and keeps
// the "state lives in app" contract.
//
// The public exports (setActiveTab, navigateToRun, initTabs) are thin wrappers over
// impls that close over the injected ctx (set once via initRouter).
// Hash routes, subtab clicks and back/forward navigation are owned here; the
// router starts dashboard polling (polling.js) once the first route is shown.

import { isAggregateView, renderPanelPlaceholder, getWindow, setWindow, getWorkspace, parseDashboardWindow, persistScopeToUrl, pushScopedHash, syncWindowSelectors, notifyScopeChange, sayReadFailuresOnce } from './common.js';
import { renderIncidentWindowHeader } from './incidents.js';
import { adoptRunFiltersFromAddress, renderRuns, selectRunningRunFilter } from './runs.js';
import { AGENT_ROLES, adoptAgentsSpan, agentsSpan } from './agents.js';
import { countViewsHashSuffix } from './metrics-running.js';
import { initBackgroundNotifications, setDashboardTitle, startDashboardPolling } from './polling.js';
import { topicOf } from './config-topics.js';
import { closeRailOverlay, isRailIconMode, isRailOverlayOpen, isScopeInHeader, onRailModeChange, syncRailTabAttributes } from './rail-toggle.js';
import { fitRailDrainReading } from './operations-fleet.js';

const $ = (id) => document.getElementById(id);

// ORB-10872: Reliability › Pipeline is fleet-wide. While it is showing, the
// header workspace selector must not look like it scopes the visible panel.
function markWorkspaceSelectorScope(fleetWide) {
  const select = $("workspace-select");
  if (select) {
    select.classList.toggle("scope-ignored", fleetWide);
    select.title = fleetWide
      ? "Reliability is Fleet-wide; workspace does not apply"
      : select.selectedOptions[0]?.textContent || "Workspace";
  }
  const note = $("workspace-scope-note");
  if (note) {
    note.classList.toggle("is-inactive", !fleetWide);
    note.setAttribute("aria-hidden", String(!fleetWide));
  }
}

// Retired Drain and auto-drain links are
// normalized in place so Back never gets trapped on a redirect.
const TABS = ["for-you", "tasks", "attention", "jobs", "fleet", "diagnostics", "analytics", "operations", "knowledge", "plugins", "config"];
const DIAG_SUBTABS = ["incidents", "doctor"];
// Health › Incidents views: `#diagnostics/incidents[/events|/errors]`.
const INCIDENTS_VIEWS = ["incidents", "events", "errors"];
const ANALYTICS_SUBTABS = ["metrics", "reliability", "codebase", "resources", "forecast", "cost", "agents", "experiments"];
// Analytics › Reliability views: `#analytics/reliability[/tools]`.
const RELIABILITY_VIEWS = ["pipeline", "tools"];
const OPERATIONS_SUBTABS = ["routines", "auto-tasks", "scripts"];
const JOBS_SUBTABS = ["history", "catalogue"];
// compat-until: 2026-12-21 (dab3a7c435ea)
// The retired Live subtab: its address opens History with Running selected.
const RETIRED_JOBS_LIVE = "live";
// Health views that replace the list panel with their own full-width <main>.
const HEALTH_MAINS = {
  events: "diagnostics-events-main",
  doctor: "diagnostics-doctor-main",
};
// Every Analytics view brings its own <main>, keyed by the view it shows.
const ANALYTICS_MAINS = {
  metrics: "analytics-metrics-main",
  pipeline: "analytics-reliability-main",
  tools: "analytics-tools-main",
  codebase: "analytics-codebase-main",
  resources: "analytics-resources-main",
  forecast: "analytics-forecast-main",
  cost: "analytics-cost-main",
  agents: "agents-main",
  experiments: "analytics-experiments-main",
};
const RUN_DETAIL_SUBTABS = ["steps", "events"];
// Rail labels name destinations the way an operator reads them; some hashes
// underneath keep older names (`diagnostics` is Health).
const RAIL_LABELS = {
  "for-you": "For you",
  tasks: "Tasks",
  attention: "Attention",
  jobs: "Jobs",
  fleet: "Fleet",
  diagnostics: "Health",
  analytics: "Analytics",
  operations: "Automation",
  knowledge: "Knowledge",
  plugins: "Plugins",
  config: "Settings",
};

/// The operator-facing name of the destination on screen.
export function destinationLabel(top) {
  return top === "run-detail" ? "Jobs › History" : RAIL_LABELS[top] || top;
}

// The page an address without a view opens. A phone answers first whether
// something waits for the operator; wider screens open the task list.
function startDestination() {
  return window.matchMedia("(max-width: 760px)").matches ? "for-you" : "tasks";
}

// Rail destinations reopen their remembered view. A bare `tasks` reads as the
// default status set, so Tasks routes to the list's own filter instead.
function railRoute(ctx, tab) {
  if (tab === "diagnostics") return healthHash(ctx).slice(1);
  if (tab === "analytics") return analyticsSubtabRoute(ctx, ctx.getAnalyticsSubtab());
  if (tab === "jobs") return `jobs/${ctx.getJobsSubtab()}`;
  if (tab === "plugins") {
    const page = ctx.getPluginPage?.();
    if (page?.namespace && page?.page) {
      const base = `plugins/${encodeURIComponent(page.namespace)}/${encodeURIComponent(page.page)}`;
      return page.query ? `${base}?${page.query}` : base;
    }
    return "plugins";
  }
  if (tab === "tasks") return ctx.buildTasksFilterHash().slice(1);
  return tab;
}

function incidentsRoute(ctx, view = ctx.getIncidentsView()) {
  if (view === "events") return ctx.buildAuditHash().slice(1);
  return view === "errors" ? "diagnostics/incidents/errors" : "diagnostics/incidents";
}

function analyticsSubtabRoute(ctx, sub) {
  if (!ANALYTICS_SUBTABS.includes(sub)) sub = "metrics";
  if (sub === "agents") return `analytics/agents/${ctx.getAgentsRole()}`;
  if (sub === "codebase") return ctx.buildCodebaseHash().slice(1);
  if (sub === "reliability" && ctx.getReliabilityView() === "tools") return "analytics/reliability/tools";
  if (sub === "experiments" && ctx.experimentsRoute) return ctx.experimentsRoute();
  if (sub === "forecast" && ctx.forecastTabRoute) return ctx.forecastTabRoute();
  return `analytics/${sub}`;
}

// Rewrites the hash in place for a view change that does not route (a Forecast
// or experiment tab pick), so it never refetches.
// The entry keeps its state (its route-entry key, which names the Back
// target), and the rewritten address counts as routed: no hashchange fires.
function rewriteAnalyticsHash(ctx) {
  const url = new URL(window.location.href);
  url.hash = analyticsHash(ctx, parseHashRoute(window.location.hash).query).replace(/^#/, "");
  if (url.href === window.location.href) return;
  window.history.replaceState(window.history.state, "", url);
  routedHref = window.location.href;
}

function windowQuery() {
  return `window=${encodeURIComponent(getWindow())}`;
}

/// The canonical hash of the Health view on screen.
function healthHash(ctx) {
  const sub = ctx.getDiagSubtab();
  if (sub !== "incidents") return `#diagnostics/${sub}?${windowQuery()}`;
  const view = ctx.getIncidentsView();
  if (view === "events") return ctx.buildAuditHash();
  return `#${incidentsRoute(ctx, view)}?${windowQuery()}`;
}

/// The canonical hash of the Agents role on screen, with the shared window
/// and the panel's own `span` (a count window such as `last500`, or a
/// calendar one), so a reload or copied link reopens the same comparison.
function agentsHash(ctx) {
  return `#analytics/agents/${ctx.getAgentsRole()}?${windowQuery()}&span=${encodeURIComponent(agentsSpan())}`;
}

/// The canonical hash of the Analytics view on screen. Codebase has its own
/// window, so it serializes its own view and selection instead of the shared
/// window.
function analyticsHash(ctx, query) {
  const sub = ctx.getAnalyticsSubtab();
  if (sub === "codebase") return ctx.buildCodebaseHash();
  if (sub === "agents") return agentsHash(ctx);
  let hash = `#${analyticsSubtabRoute(ctx, sub)}?${windowQuery()}`;
  if (sub === "metrics") hash += `&outcome=${query.get("outcome") === "all" ? "all" : "succeeded"}${countViewsHashSuffix(query)}`;
  return hash;
}

// Marks the active button of a secondary-tab bar and shows the bar only while
// its view is open.
function syncViewTabs(id, view, shown) {
  const bar = $(id);
  if (!bar) return;
  bar.hidden = !shown;
  for (const btn of bar.querySelectorAll(".subtab")) {
    const on = btn.dataset.view === view;
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-current", on ? "page" : "false");
  }
}
const KNOWLEDGE_SUBTABS = ["frictions", "decisions"];
// ORB-12724: `effective` is the layered view; the two `*-file` views are the
// `--scope` equivalents, and `keys` is the settable-key reference.
// Retired Hosts routes are normalized to Observe Fleet below.
const CONFIG_SUBTABS = ["workflow", "execution", "review", "crews", "machine", "other"];

function parseHashRoute(raw) {
  const trimmed = String(raw || "").replace(/^#/, "");
  const queryIdx = trimmed.indexOf("?");
  const path = queryIdx >= 0 ? trimmed.slice(0, queryIdx) : trimmed;
  const queryStr = queryIdx >= 0 ? trimmed.slice(queryIdx + 1) : "";
  const segments = path.split("/").filter(Boolean);
  const query = new URLSearchParams(queryStr);
  return { segments, query, queryStr };
}

let _routerCtx = null;

// Origins belong to this document's session, not to a copied URL or a reload.
// History state carries only a key; the labels stay in memory. Stamp after
// normalization, which can replace an entry and clear its state.
const routeSession = `${Date.now()}:${Math.random()}`;
const routeEntries = new Map();
let currentRouteEntry = null;

function recordRouteEntry(label, fromAddress) {
  const key = window.history.state?.orbitRouteEntry;
  let entry = fromAddress ? routeEntries.get(key) : currentRouteEntry;
  if (!entry) {
    entry = {
      key: `${routeSession}:${routeEntries.size}`,
      originLabel: currentRouteEntry?.label || null,
    };
    routeEntries.set(entry.key, entry);
  }
  entry.label = label;
  currentRouteEntry = entry;
  window.history.replaceState({ ...window.history.state, orbitRouteEntry: entry.key }, "");
}

/// Name the previous dashboard entry, or History for an untracked deep link.
export function runDetailBackLabel() {
  return `← ${currentRouteEntry?.originLabel || "Jobs › History"}`;
}

/// Traverse one entry without adding history; deep links open History instead.
export function returnFromRunDetail() {
  if (currentRouteEntry?.originLabel) window.history.back();
  else setActiveTab("jobs/history");
}

function getCtx() {
  if (!_routerCtx) {
    throw new Error("router not initialized; call initRouter(routerContext()) before using router APIs");
  }
  return _routerCtx;
}

function activePaneMain() {
  const pane = document.querySelector(".tab-pane.active");
  if (!pane) return null;
  return Array.from(pane.querySelectorAll("main")).find((main) => !main.hidden && main.style?.display !== "none") || null;
}

function syncSkipLinkTarget() {
  const link = $("skip-link");
  const pane = document.querySelector(".tab-pane.active");
  const main = activePaneMain();
  if (!link || !pane || !main) return;
  if (!main.id) {
    const mainIndex = Array.from(pane.querySelectorAll("main")).indexOf(main) + 1;
    main.id = `dashboard-main-${pane.dataset.tab}-${mainIndex}`;
  }
  main.tabIndex = -1;
  main.setAttribute("aria-labelledby", "topbar-crumb");
  link.href = `#${main.id}`;
}

function setRunDetailSubtabImpl(ctx, name) {
  if (!RUN_DETAIL_SUBTABS.includes(name)) name = "steps";
  ctx.setRunSubtab(name);
  for (const btn of document.querySelectorAll("#run-detail-subtabs .subtab")) {
    btn.classList.toggle("active", btn.dataset.subtab === name);
  }
  $("run-steps-body").style.display = name === "steps" ? "block" : "none";
  $("run-events-body").style.display = name === "events" ? "block" : "none";
}

const DIAG_TITLES = {
  errors: "Errors",
  incidents: "Incidents",
};

function setDiagSubtabImpl(ctx, name, view = ctx.getIncidentsView()) {
  if (!DIAG_SUBTABS.includes(name)) name = "incidents";
  if (!INCIDENTS_VIEWS.includes(view)) view = "incidents";
  ctx.setDiagSubtab(name);
  ctx.setIncidentsView(view);
  // The view on screen: Incidents shows one of its three views.
  const shown = name === "incidents" ? view : name;
  renderIncidentWindowHeader(shown === "incidents");
  const title = $("diag-title");
  if (title && DIAG_TITLES[shown]) title.textContent = DIAG_TITLES[shown];
  for (const btn of document.querySelectorAll("#diag-subtabs .subtab")) {
    btn.classList.toggle("active", btn.dataset.subtab === name);
  }

  syncViewTabs("incidents-views", view, name === "incidents");

  // Events and Doctor render into their own full-width <main>, so the list
  // panel is swapped out for them; it would otherwise sit there as an empty,
  // titled box.
  const fullWidthMain = HEALTH_MAINS[shown];
  for (const [key, mainId] of Object.entries(HEALTH_MAINS)) {
    const node = $(mainId);
    if (node) node.style.display = key === shown ? "grid" : "none";
  }
  const diagMain = $("diagnostics-main");
  if (diagMain) diagMain.style.display = fullWidthMain ? "none" : "";
  if (fullWidthMain) {
    $("diag-body").style.display = "none";
    // Doctor runs via refreshDashboard once the route and scope settle.
    return;
  }

  $("diag-body").style.display = "block";
  if (isAggregateView()) renderPanelPlaceholder("diag-body");
  else ctx.renderDiagnostics();
}

function setAnalyticsSubtabImpl(ctx, name, view = ctx.getReliabilityView()) {
  if (!ANALYTICS_SUBTABS.includes(name)) name = "metrics";
  if (!RELIABILITY_VIEWS.includes(view)) view = "pipeline";
  ctx.setAnalyticsSubtab(name);
  ctx.setReliabilityView(view);
  const shown = name === "reliability" ? view : name;
  for (const btn of document.querySelectorAll("#analytics-subtabs .subtab")) {
    btn.classList.toggle("active", btn.dataset.subtab === name);
  }
  syncViewTabs("reliability-views", view, name === "reliability");
  syncViewTabs("agents-roles", typeof ctx.getAgentsRole === "function" ? ctx.getAgentsRole() : "rank", name === "agents");
  if (name === "agents") scrollAgentsRoleIntoView();
  for (const [key, mainId] of Object.entries(ANALYTICS_MAINS)) {
    const node = $(mainId);
    if (node) node.style.display = key === shown ? "grid" : "none";
  }
  document.body.classList.toggle("reliability-active", shown === "pipeline");
  markWorkspaceSelectorScope(shown === "pipeline");
  // Pipeline aggregates across workspaces server-side, so it stays live in the
  // aggregate view; Cost is per-workspace and does not. The active subtab's
  // fetch runs once through refreshDashboard after routing and scope settle.
  if (name === "cost" && isAggregateView()) {
    renderPanelPlaceholder("scoreboard-orchestration");
  }
}

// Agents shows one role at a time behind its secondary tabs; refreshDashboard
// reads it once routing and scope settle.
function setAgentsRoleImpl(ctx, name) {
  if (!AGENT_ROLES.includes(name)) name = AGENT_ROLES[0];
  ctx.setAgentsRole(name);
  const shown = typeof ctx.getAnalyticsSubtab === "function" ? ctx.getAnalyticsSubtab() === "agents" : true;
  syncViewTabs("agents-roles", name, shown);
  if (shown) scrollAgentsRoleIntoView();
}

function setOperationsSubtabImpl(ctx, name) {
  if (!OPERATIONS_SUBTABS.includes(name)) name = "routines";
  ctx.setOperationsSubtab(name);
  for (const btn of document.querySelectorAll("#operations-subtabs .subtab")) {
    btn.classList.toggle("active", btn.dataset.subtab === name);
  }
  const routines = $("operations-routines-main");
  const autoTasks = $("operations-auto-tasks-main");
  if (routines) routines.hidden = name !== "routines";
  if (autoTasks) autoTasks.hidden = name !== "auto-tasks";
  const scripts = $("operations-scripts-main");
  if (scripts) scripts.hidden = name !== "scripts";
}

function setJobsSubtabImpl(ctx, name) {
  if (!JOBS_SUBTABS.includes(name)) name = "history";
  ctx.setJobsSubtab(name);
  for (const btn of document.querySelectorAll("#jobs-subtabs .subtab")) {
    const active = btn.dataset.subtab === name;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-current", active ? "page" : "false");
  }
  for (const sub of JOBS_SUBTABS) {
    const main = $(`jobs-${sub}-main`);
    if (main) main.hidden = name !== sub;
  }
  if (name === "history") renderRuns(ctx.getLastRuns ? ctx.getLastRuns() : []);
}

function setKnowledgeSubtabImpl(ctx, name) {
  if (!KNOWLEDGE_SUBTABS.includes(name)) name = "frictions";
  ctx.setKnowledgeSubtab(name);
  for (const btn of document.querySelectorAll("#knowledge-subtabs .subtab")) {
    const active = btn.dataset.subtab === name;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-current", active ? "page" : "false");
  }
  for (const sub of KNOWLEDGE_SUBTABS) {
    const main = $(`knowledge-${sub}-main`);
    if (main) main.hidden = name !== sub;
  }
}

function setConfigSubtabImpl(ctx, name) {
  if (!CONFIG_SUBTABS.includes(name)) name = "workflow";
  ctx.setConfigSubtab(name);
  for (const btn of document.querySelectorAll("#config-subtabs .subtab")) {
    btn.classList.toggle("active", btn.dataset.subtab === name);
  }
}

function setPluginsViewImpl(ctx, pageRoute) {
  const installed = $("plugins-installed-main");
  const pageMain = $("plugins-page-main");
  if (installed) installed.hidden = Boolean(pageRoute);
  if (pageMain) pageMain.hidden = !pageRoute;
  ctx.setPluginPageRoute?.(pageRoute);
  ctx.syncPluginTabs?.(pageRoute);
}

// Reveal an entry by scrolling only the rail's own scroll containers, never
// the document: on Automation's document-height layout a native
// scrollIntoView would also scroll the window to the rail entry.
function scrollElementIntoRailView(element) {
  if (!element) return;
  for (let container = element.parentElement; container && container !== document.body; container = container.parentElement) {
    const isRailContainer = container.classList?.contains("rail")
      || container.classList?.contains("tabs")
      || container.classList?.contains("rail-subtabs");
    if (isRailContainer) {
      const rect = element.getBoundingClientRect();
      const box = container.getBoundingClientRect();
      const style = getComputedStyle(container);
      // Only a container that actually scrolls on an axis may move on it:
      // on desktop the rail and destination column no longer scroll, so a
      // reveal must never push a destination or the selectors out of view.
      const canScrollY = (style.overflowY === "auto" || style.overflowY === "scroll")
        && container.scrollHeight > container.clientHeight + 1;
      const canScrollX = (style.overflowX === "auto" || style.overflowX === "scroll")
        && container.scrollWidth > container.clientWidth + 1;
      const padTop = parseFloat(style.scrollPaddingTop) || 0;
      const padBottom = parseFloat(style.scrollPaddingBottom) || 0;
      const padLeft = parseFloat(style.scrollPaddingLeft) || 0;
      const padRight = parseFloat(style.scrollPaddingRight) || 0;
      if (canScrollY) {
        if (rect.top < box.top + padTop) container.scrollTop -= box.top + padTop - rect.top;
        else if (rect.bottom > box.bottom - padBottom) container.scrollTop += rect.bottom - (box.bottom - padBottom);
      }
      if (canScrollX) {
        const nextRect = element.getBoundingClientRect();
        if (nextRect.left < box.left + padLeft) container.scrollLeft -= box.left + padLeft - nextRect.left;
        else if (nextRect.right > box.right - padRight) container.scrollLeft += nextRect.right - (box.right - padRight);
      }
    }
    if (container.classList?.contains("rail")) break;
  }
}

function revealActiveRailSelection() {
  const tab = document.querySelector(".rail .tab.active");
  if (!tab) return;
  const rail = tab.closest(".rail");
  const foot = rail.querySelector(".rail-foot");
  rail.style.setProperty("--rail-foot-height", `${foot?.offsetHeight || 0}px`);
  fitRailSubtabRegion();
  const subtab = document.querySelector(".rail-subtabs:not(.dimmed) .subtab.active");
  scrollElementIntoRailView(subtab);
  // On desktop the selected leaf takes precedence: revealing its parent can
  // scroll it back behind the foot.
  if (!subtab) scrollElementIntoRailView(tab);
  syncRailScrollCues();
}

// Desktop: the open destination's views show whole, with no inner scrolling,
// whenever the rail can make room. When the largest destination's views would
// not all fit the room the rail leaves them, the rail tightens its own spacing
// (`rail-compact`: shorter rows, no group headings, a two-column host block).
// The decision follows the largest list, not the open one, so the rail keeps
// one size as the operator moves between destinations. Only when even the
// compact rail is too short does the open list shrink to a whole number of
// rows (never fewer than two), resting on a row boundary that keeps the active
// view in sight so its edges never cut a label, and the destination column
// scrolls past that. A list that fits is left alone.
const RAIL_SUBTAB_MIN_ROWS = 2;
function railSubtabsClipped(strip) {
  return strip.scrollHeight > strip.clientHeight + 1;
}
// Whether `strip`, shown open in place of the current one, would show whole.
function railSubtabsFitWhenOpen(strip) {
  const open = document.querySelector(".rail-subtabs:not(.dimmed)");
  if (open === strip) return !railSubtabsClipped(strip);
  open?.classList.add("dimmed");
  strip.classList.remove("dimmed");
  const fits = !railSubtabsClipped(strip);
  strip.classList.add("dimmed");
  open?.classList.remove("dimmed");
  return fits;
}
function fitRailSubtabRegion() {
  const rail = document.querySelector(".rail");
  if (!rail || isRailIconMode()) return;
  rail.classList.remove("rail-compact");
  for (const strip of document.querySelectorAll(".rail-subtabs")) strip.style.maxHeight = "";
  const largest = [...document.querySelectorAll(".rail-subtabs")]
    .reduce((best, strip) => (!best || strip.children.length > best.children.length ? strip : best), null);
  if (largest && largest.children.length > RAIL_SUBTAB_MIN_ROWS && !railSubtabsFitWhenOpen(largest)) {
    rail.classList.add("rail-compact");
  }
  const strip = document.querySelector(".rail-subtabs:not(.dimmed)");
  const views = strip ? [...strip.querySelectorAll(".subtab")] : [];
  if (views.length <= RAIL_SUBTAB_MIN_ROWS || !railSubtabsClipped(strip)) return;
  const rowHeight = views[0].offsetHeight;
  const gap = parseFloat(getComputedStyle(strip).rowGap) || 0;
  const step = rowHeight + gap;
  if (!(step > 0)) return;
  const rows = Math.max(RAIL_SUBTAB_MIN_ROWS, Math.floor((strip.clientHeight + gap) / step));
  strip.style.maxHeight = `${rows * step - gap}px`;
  const active = views.findIndex((view) => view.classList.contains("active"));
  let first = Math.round(strip.scrollTop / step);
  if (active >= 0 && active < first) first = active;
  else if (active >= first + rows) first = active - rows + 1;
  strip.scrollTop = first * step;
}

// Fade the edges of the desktop view list while it hides more entries.
function syncRailScrollCues() {
  for (const strip of document.querySelectorAll(".rail .rail-subtabs")) {
    const canScroll = strip.scrollHeight > strip.clientHeight + 1;
    strip.classList.toggle("has-overflow-start", canScroll && strip.scrollTop > 1);
    strip.classList.toggle("has-overflow-end", canScroll && strip.scrollTop + strip.clientHeight < strip.scrollHeight - 1);
  }
  syncHorizontalTabScrollCues();
}

// Show the same edge cue on the dashboard tab strips that scroll
// horizontally on narrow screens.
function syncHorizontalTabScrollCues() {
  for (const strip of document.querySelectorAll("#agents-roles, .band-tabs")) {
    const canScroll = strip.scrollWidth > strip.clientWidth + 1;
    strip.classList.toggle("has-overflow-start", canScroll && strip.scrollLeft > 1);
    strip.classList.toggle("has-overflow-end", canScroll && strip.scrollLeft + strip.clientWidth < strip.scrollWidth - 1);
  }
}

// The Agents role strip scrolls sideways only when its tabs cannot fit
// (agents.css fits them at phone width today). Opening a role directly
// must still land with its tab fully in view, clear of the 12px edge
// fades (components.css), the way the rail snaps its active item into
// view. Centering keeps the tab clear of both fades; at either end the
// end fade is gone once the strip reaches that end.
function agentsRoleStrip() {
  const strip = $("agents-roles");
  const active = strip?.querySelector(".subtab.active");
  return strip && active && !strip.hidden ? { strip, active } : null;
}

function scrollAgentsRoleIntoView() {
  const found = agentsRoleStrip();
  if (!found) return;
  const { strip, active } = found;
  if (strip.scrollWidth <= strip.clientWidth + 1) {
    strip.scrollLeft = 0;
    return;
  }
  const left = active.offsetLeft - (strip.clientWidth - active.offsetWidth) / 2;
  strip.scrollLeft = Math.round(Math.max(0, Math.min(left, strip.scrollWidth - strip.clientWidth)));
  syncHorizontalTabScrollCues();
}

// Counts arrive after the route settles and can widen the strip past the
// selected tab. Nudge only a clipped tab back to a fade-clear edge, so a
// strip the operator scrolled deliberately is left alone.
function revealAgentsRoleIfClipped() {
  const found = agentsRoleStrip();
  if (!found) return;
  const { strip, active } = found;
  const box = strip.getBoundingClientRect();
  const rect = active.getBoundingClientRect();
  const fade = 12;
  if (rect.left < box.left + fade) strip.scrollLeft -= box.left + fade - rect.left;
  else if (rect.right > box.right - fade) strip.scrollLeft += rect.right - (box.right - fade);
  else return;
  syncHorizontalTabScrollCues();
}

function setActiveTabImpl(ctx, raw, opts = {}) {
  const previousTab = document.querySelector(".tab.active");
  const previousSubtab = document.querySelector(".rail-subtabs:not(.dimmed) .subtab.active");
  const { segments, query, queryStr } = parseHashRoute(raw);
  let head = segments[0] || "tasks";
  let legacyRoute = false;
  // compat-until: 2026-11-26 (d936fe59bea7)
  let dockView = query.get("dock") || query.get("dockMode") || query.get("panel");
  let residentRoute = false;
  let residentId = null;
  // Residents keeps its own dock route (`#tasks/residents` and
  // `#tasks/residents/<task-id>` for the modal details dialog). Legacy
  // `#operations/residents` normalizes to it in place.
  // compat-until: 2026-12-22 (9bcef8cafd24)
  if (head === "operations" && segments[1] === "residents") {
    residentRoute = true;
    dockView = "residents";
    legacyRoute = true;
    if (segments[2]) {
      try {
        residentId = decodeURIComponent(segments[2]);
      } catch {
        residentId = null;
      }
    }
    head = "tasks";
    segments.splice(0, segments.length, "tasks", "residents", ...(residentId ? [encodeURIComponent(residentId)] : []));
  } else if (head === "tasks" && segments[1] === "residents") {
    residentRoute = true;
    dockView = "residents";
    if (segments[2]) {
      try {
        residentId = decodeURIComponent(segments[2]);
      } catch {
        residentId = null;
        legacyRoute = true;
      }
    }
  }
  // Retired panel pages open their Tasks dock tab, preserving scope and
  // rewriting the address in place so Back never loops through a redirect.
  // compat-until: 2026-12-22 (9bcef8cafd24)
  if (head === "notices") {
    dockView = "notices";
    head = "tasks";
    segments.splice(0, segments.length, "tasks");
    legacyRoute = true;
  }
  // compat-until: 2026-12-22 (9bcef8cafd24)
  if (!residentRoute && (["drain", "auto-drain"].includes(head) || (head === "operations" && segments[1] === "auto-drain") ||
      (head === "tasks" && ["drain", "fleet", "auto-drain", "log", "locks", "start", "notices"].includes(segments[1])))) {
    dockView = ["log", "fleet", "start", "locks", "notices"].includes(segments.at(-1)) ? segments.at(-1) : dockView || "drain";
    head = "tasks";
    segments.splice(0, segments.length, "tasks");
    legacyRoute = true;
  }
  if (!residentRoute) {
    if (head === "tasks" && ["drain", "fleet", "auto-drain", "start", "locks", "log", "notices", "residents"].includes(dockView)) {
      dockView = ["auto-drain", "locks"].includes(dockView) ? "drain" : dockView;
      query.set("dock", dockView);
      query.delete("dockMode");
      query.delete("panel");
    } else dockView = null;
  }
  // Retired host settings and aggregate dock links retain the address's
  // host/workspace scope; only the destination changes.
  // compat-until: 2026-12-15 (ae6c09e1dd63)
  if ((head === "config" && segments[1] === "hosts") || (head === "tasks" && dockView === "fleet")) {
    head = "fleet";
    segments.splice(0, segments.length, "fleet");
    for (const key of ["dock", "dockMode", "panel"]) query.delete(key);
    dockView = null;
    legacyRoute = true;
  }
  // compat-until: 2026-11-22 (ea79bc142af0)
  // Old standalone Agents links normalize to Analytics › Agents in place.
  if (head === "agents") {
    const role = AGENT_ROLES.includes(segments[1]) || segments[1] === "orchestrators" ? segments[1] : ctx.getAgentsRole();
    head = "analytics";
    segments.splice(0, segments.length, "analytics", "agents", role);
    legacyRoute = true;
  }
  // compat-until: 2026-12-08 (669ceff94dff)
  // Analytics › Orchestrators became Analytics › Agents › Orchestrators, and
  // that role was retired: both links open Rank.
  if (head === "analytics" && (segments[1] === "orchestrators" || (segments[1] === "agents" && segments[2] === "orchestrators"))) {
    segments.splice(0, segments.length, "analytics", "agents", "rank");
    legacyRoute = true;
  }
  // compat-until: 2026-11-29 (7377b19c1a0b)
  // A `#comment-<task>-<n>` fragment, as older copies of a comment link carry
  // it, opens that task and names the comment.
  const legacyComment = /^comment-([\w.-]{1,64})-(\d+)$/.exec(head);
  if (legacyComment) {
    head = "tasks";
    segments.splice(0, segments.length, "tasks");
    query.set("open", legacyComment[1]);
    query.set("comment", legacyComment[2]);
    legacyRoute = true;
  }
  // compat-until: 2026-06-18 (333389a7f14a)
  if (head === "runs" && !segments[1] && query.get("run_id")) {
    segments[1] = encodeURIComponent(query.get("run_id"));
  }
  let top;
  if (head === "runs" && segments[1]) {
    let nextRunId;
    try {
      nextRunId = decodeURIComponent(segments[1]);
    } catch {
      // Bookmarks and pasted hashes are untrusted input. A malformed escape
      // must not interrupt initialization or strand the navigation listener.
      return setActiveTabImpl(ctx, "jobs/history", { ...opts, repairRoute: true });
    }
    top = "run-detail";
    if (ctx.getRunId() !== nextRunId) {
      ctx.setRunLogs([]);
      const esi = ctx.getExpandedSteps();
      if (esi && typeof esi.clear === "function") esi.clear();
      else ctx.setExpandedSteps(new Set());
    }
    ctx.setRunId(nextRunId);
    const expandStep = query.get("step");
    if (expandStep != null && /^\d+$/.test(expandStep)) {
      const esi = ctx.getExpandedSteps();
      if (esi && typeof esi.add === "function") esi.add(Number(expandStep));
      else {
        const s = new Set(esi || []);
        s.add(Number(expandStep));
        ctx.setExpandedSteps(s);
      }
    }
    const sub = RUN_DETAIL_SUBTABS.includes(segments[2]) ? segments[2] : ctx.getRunSubtab();
    ctx.setRunSubtab(sub);
  } else if (TABS.includes(head)) {
    top = head;
  } else {
    if (head === "run-detail") legacyRoute = true;
    top = "tasks";
  }
  if (top !== "fleet") ctx.resetFleetView?.();
  if (top !== "plugins") ctx.leavePluginPageView?.();
  ctx.setTab(top);
  // ORB-10972: the topbar breadcrumb names the active destination, since the
  // rail no longer sits above the content where the tab strip used to.
  const railKey = top === "run-detail" ? "jobs" : top;
  const crumb = $("topbar-crumb");
  const destination = destinationLabel(top);
  if (crumb) crumb.textContent = destination;
  // Browser tabs and history entries read as this page's title, so name the
  // destination there too instead of every entry saying "orbit".
  setDashboardTitle(`${destination} · orbit`);
  // Config uses the shell's bounded pane so its inspector can stick while
  // the key list scrolls. Only Operations needs a document-height layout.
  document.body.classList.toggle("operations-active", top === "operations");
  // ORB-10972: a destination's subtabs show in the rail only while it is
  // open, so the remembered-subtab highlight never reads as a second
  // selection. The `.active` class itself is left alone; it is still the
  // remembered choice.
  const diagSubtabs = $("diag-subtabs");
  if (diagSubtabs) diagSubtabs.classList.toggle("dimmed", railKey !== "diagnostics");
  const analyticsSubtabs = $("analytics-subtabs");
  if (analyticsSubtabs) analyticsSubtabs.classList.toggle("dimmed", top !== "analytics");
  // The Operations subtabs live in the rail the same way.
  const operationsSubtabs = $("operations-subtabs");
  if (operationsSubtabs) operationsSubtabs.classList.toggle("dimmed", top !== "operations");
  const configSubtabs = $("config-subtabs");
  if (configSubtabs) configSubtabs.classList.toggle("dimmed", top !== "config");
  const pluginsRailSubtabs = $("plugins-rail-subtabs");
  if (pluginsRailSubtabs) {
    pluginsRailSubtabs.classList.toggle("dimmed", top !== "plugins" || !pluginsRailSubtabs.querySelector(".subtab"));
  }
  if (top !== "analytics") {
    document.body.classList.remove("reliability-active");
    markWorkspaceSelectorScope(false);
  }
  for (const tab of document.querySelectorAll(".tab[data-tab]")) {
    const on = tab.dataset.tab === railKey;
    tab.classList.toggle("active", on);
    tab.setAttribute("aria-current", on ? "page" : "false");
  }
  syncPhoneMoreSelection();
  for (const pane of document.querySelectorAll(".tab-pane")) {
    pane.classList.toggle("active", pane.dataset.tab === top);
  }
  if (top === "tasks") requestAnimationFrame(ctx.fitLogPanelToViewport || (() => {}));

  // The shared window rides in the hash of Jobs History, Health and Analytics
  // (including Agents), except Events and Codebase, whose queries carry their own windows.
  const adoptHashedWindow = () => {
    const hashedWindow = parseDashboardWindow(query.get("window"));
    if (hashedWindow && hashedWindow !== getWindow()) {
      setWindow(hashedWindow);
      persistScopeToUrl();
      syncWindowSelectors();
    }
  };
  let hash;
  if (top === "jobs") {
    if (segments[1] === RETIRED_JOBS_LIVE) {
      selectRunningRunFilter();
      segments[1] = "history";
      legacyRoute = true;
    }
    const sub = JOBS_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getJobsSubtab();
    adoptHashedWindow();
    // The state and task or job id filters ride in the query string. A load,
    // Back or Forward onto History shows what that entry's address names.
    if (sub === "history") {
      adoptRunFiltersFromAddress();
      if (opts.fromAddress) routedHref = window.location.href;
    }
    setJobsSubtabImpl(ctx, sub);
    hash = `#jobs/${sub}` + (sub === "history" ? `?${windowQuery()}` : "");
  } else if (top === "diagnostics") {
    const sub = DIAG_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getDiagSubtab();
    // `#diagnostics/incidents` is the Incidents view itself; the other views
    // name themselves. A bare `#diagnostics` keeps the remembered view.
    const view = sub !== "incidents" ? ctx.getIncidentsView()
      : !segments[1] ? ctx.getIncidentsView()
      : INCIDENTS_VIEWS.includes(segments[2]) ? segments[2] : "incidents";
    if (sub === "incidents" && view === "events") {
      if (segments[1]) ctx.applyAuditHashQuery(query);
      ctx.syncAuditControls();
    } else {
      adoptHashedWindow();
    }
    setDiagSubtabImpl(ctx, sub, view);
    hash = healthHash(ctx);
  } else if (top === "analytics") {
    const sub = ANALYTICS_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getAnalyticsSubtab();
    const view = sub !== "reliability" || !segments[1] ? ctx.getReliabilityView()
      : segments[2] === "tools" ? "tools" : "pipeline";
    if (sub === "codebase") {
      // `#analytics/codebase[/file|/coupling|/marks]`: the segment names the
      // view; a bare `#analytics` keeps the remembered one.
      if (segments[1]) ctx.applyCodebaseHashQuery(query, segments[2] || null);
    } else {
      adoptHashedWindow();
    }
    if (sub === "experiments" && segments[1] && ctx.setExperimentId) {
      // `#analytics/experiments[/<id>[/trust|/setup]]`: the segments name
      // one experiment and its tab; a malformed escape opens the list. A bare
      // `#analytics` keeps the remembered view.
      let id = null;
      try {
        id = segments[2] ? decodeURIComponent(segments[2]) : null;
      } catch {
        id = null;
      }
      ctx.setExperimentId(id, segments[3]);
    }
    // `#analytics/forecast[/accuracy|/data-gaps]` names the backlog forecast's
    // tab, `#analytics/forecast/resources[/accuracy|/decisions]` the resource
    // forecast's; a bare `#analytics` keeps the remembered one.
    if (sub === "forecast" && segments[1] && ctx.setForecastTab) ctx.setForecastTab(segments[2], segments[3]);
    setAnalyticsSubtabImpl(ctx, sub, view);
    if (sub === "agents") {
      adoptAgentsSpan(query.get("span"));
      const role = AGENT_ROLES.includes(segments[2]) ? segments[2] : ctx.getAgentsRole();
      setAgentsRoleImpl(ctx, role);
    }
    hash = analyticsHash(ctx, query);
  } else if (top === "run-detail") {
    setRunDetailSubtabImpl(ctx, ctx.getRunSubtab());
    hash = `#runs/${encodeURIComponent(ctx.getRunId() || "")}` +
      (ctx.getRunSubtab() !== "steps" ? `/${ctx.getRunSubtab()}` : "");
    if (query.get("step") != null) hash += `?step=${encodeURIComponent(query.get("step"))}`;
  } else if (top === "knowledge") {
    const sub = KNOWLEDGE_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getKnowledgeSubtab();
    // `#knowledge/frictions[/<id>]`: the segment names the friction the list
    // and detail show. A bare `#knowledge/frictions` keeps the remembered one.
    if (sub === "frictions" && segments[2] && ctx.setFrictionSelection) {
      let id = null;
      try {
        id = decodeURIComponent(segments[2]);
      } catch {
        id = null;
      }
      ctx.setFrictionSelection(id);
    }
    // `#knowledge/decisions[/<request id>]` names the closed decision request
    // the list and detail show, the same way.
    if (sub === "decisions" && segments[2] && ctx.setDecisionSelection) {
      let id = null;
      try {
        id = decodeURIComponent(segments[2]);
      } catch {
        id = null;
      }
      ctx.setDecisionSelection(id);
    }
    setKnowledgeSubtabImpl(ctx, sub);
    hash = sub === "frictions" && ctx.frictionRoute ? `#${ctx.frictionRoute()}`
      : sub === "decisions" && ctx.decisionRoute ? `#${ctx.decisionRoute()}`
      : `#knowledge/${sub}`;
  } else if (top === "operations") {
    const sub = OPERATIONS_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getOperationsSubtab();
    setOperationsSubtabImpl(ctx, sub);
    hash = `#operations/${sub}`;
  } else if (top === "config") {
    let sub = CONFIG_SUBTABS.includes(segments[1]) ? segments[1] : ctx.getConfigSubtab();
    // A deep link naming a setting (?key=…) lands on the page that shows
    // that setting now, not on the page the link was written for.
    const linkedKey = query.get("key");
    if (linkedKey) {
      const topic = topicOf(linkedKey);
      sub = CONFIG_SUBTABS.includes(topic) ? topic : "other";
    }
    setConfigSubtabImpl(ctx, sub);
    hash = `#config/${sub}` + (linkedKey ? `?key=${encodeURIComponent(linkedKey)}` : "");
  } else if (top === "tasks") {
    if (residentRoute) {
      if (ctx.applyTasksHashQuery) ctx.applyTasksHashQuery(query, null);
      if (ctx.syncTaskControls) ctx.syncTaskControls();
      ctx.setDockRouteShown?.(true);
      ctx.setDrainView?.("residents");
      ctx.showDockBesideList?.();
      hash = residentId
        ? `#tasks/residents/${encodeURIComponent(residentId)}`
        : "#tasks/residents";
    } else {
      // The status chips are represented in the hash
      // (mirroring the audit tab) so they survive a reload or the browser's
      // back/forward navigation instead of resetting to the in-memory default.
      // `#tasks/<id>` is one task's full-page view; a malformed id falls back
      // to the list.
      let page = null;
      try {
        page = segments[1] ? decodeURIComponent(segments[1]) : null;
      } catch {
        page = null;
      }
      if (ctx.applyTasksHashQuery) ctx.applyTasksHashQuery(query, page);
      if (ctx.syncTaskControls) ctx.syncTaskControls();
      hash = ctx.buildTasksHash ? ctx.buildTasksHash() : "#tasks";
      const dockRouteShown = ctx.setDockRouteShown
        ? ctx.setDockRouteShown(Boolean(dockView))
        : Boolean(dockView);
      if (dockView) {
        if (ctx.setDrainView) ctx.setDrainView(dockView);
        // Above the one-column breakpoint an explicit dock target shows the
        // dock beside the list and remembers it shown. A Tasks route with no
        // dock target never reaches here, so a collapsed choice stays put.
        // One column already shows the dock as its own route.
        if (ctx.showDockBesideList) ctx.showDockBesideList();
        if (dockRouteShown) {
          const [route, taskQuery = ""] = hash.split("?");
          const params = new URLSearchParams(taskQuery);
          params.set("dock", dockView);
          hash = `${route}?${params}`;
        }
      }
    }
  } else if (top === "plugins") {
    let pageRoute = null;
    if (segments.length >= 3) {
      try {
        const namespace = decodeURIComponent(segments[1]);
        const page = decodeURIComponent(segments[2]);
        if (namespace && page) {
          pageRoute = { namespace, page, query: queryStr };
        } else {
          legacyRoute = true;
        }
      } catch {
        return setActiveTabImpl(ctx, "plugins", { ...opts, repairRoute: true });
      }
    } else if (segments.length === 2) {
      legacyRoute = true;
    }
    setPluginsViewImpl(ctx, pageRoute);
    hash = pageRoute
      ? `#plugins/${encodeURIComponent(pageRoute.namespace)}/${encodeURIComponent(pageRoute.page)}${pageRoute.query ? `?${pageRoute.query}` : ""}`
      : "#plugins";
  } else if (top === "fleet") {
    // `#fleet/<tab>` names Fleet's tab; a bare `#fleet` keeps the current one.
    const sub = ctx.setFleetTab ? ctx.setFleetTab(segments[1]) : null;
    hash = sub ? `#fleet/${sub}` : "#fleet";
  } else if (top === "attention") {
    hash = "#attention";
  } else if (top === "for-you") {
    hash = "#for-you";
  } else {
    hash = `#${top}`;
  }
  ctx.setResidentDetailId?.(top === "tasks" && residentRoute ? residentId : null);
  // A cached filled seat rewrites this entry from the empty-seat URL to the
  // live mandate inside setResidentDetailId. The hash computed above is still
  // that empty-seat URL; writing it back would leave the address bar on the
  // seat while the dialog shows the mandate, so a copied link follows the seat.
  // A missing target is cleared inside setResidentDetailId and its address
  // replaced by the list; the settled hash is that list, so it is not rewritten.
  if (residentRoute && ctx.residentDetailHash) {
    const settled = ctx.residentDetailHash();
    if (typeof settled === "string") hash = settled;
  }
  syncDockNavigation();
  fitTopbarFn();
  syncSkipLinkTarget();
  // Reveal the current destination on initial deep links and history changes,
  // as well as clicks.
  // A repeated hash normalization must not undo intervening keyboard scrolling.
  const activeTabEl = document.querySelector(".tab.active");
  const activeSubtab = document.querySelector(".rail-subtabs:not(.dimmed) .subtab.active");
  if (activeTabEl !== previousTab || activeSubtab !== previousSubtab) {
    revealActiveRailSelection();
  }
  const hashChanged = window.location.hash !== hash;
  // A bookmarked legacy hash is rewritten in place so the address bar and any
  // copied link name the current route, without a second hashchange — and so
  // Back does not land on the legacy hash and redirect forward again.
  // A task link (`#tasks?open=ID`) is normalized the same way: pushing the
  // full filter hash after it would leave two entries, and Back from the second
  // would land on the first and push again. So is a task page route the list
  // replaced (a malformed id).
  const taskLink = top === "tasks" && !residentRoute && (query.has("open") || segments.length > 1);
  const runLink = top === "run-detail" && query.has("run_id");
  // The router reacting to an address (hashchange, popstate, first load) only
  // normalizes it: the entry is rewritten in place, so Back never lands on a
  // spelling the router would push forward from again. Only a navigation the
  // operator made adds an entry.
  const rewriteInPlace = hashChanged && (opts.fromAddress || legacyRoute || opts.repairRoute || opts.replace || taskLink || runLink) && typeof window.history?.replaceState === "function";
  if (rewriteInPlace) {
    window.history.replaceState(window.history.state, "", hash);
    // The rewrite fires no event, so the address it wrote is routed already.
    routedHref = window.location.href;
  } else if (hashChanged) {
    window.location.hash = hash;
  }
  // A hash assignment routes again through the address listener (which may
  // even run during the assignment). Only that pass records the new entry,
  // so the programmatic pass cannot overwrite its origin with the run itself.
  if (!hashChanged || rewriteInPlace) {
    recordRouteEntry(top === "run-detail" ? ctx.getRunId()
      : top === "jobs" ? `Jobs › ${ctx.getJobsSubtab()[0].toUpperCase()}${ctx.getJobsSubtab().slice(1)}`
      : destinationLabel(top), opts.fromAddress);
  }
  // The route is painted: other notes are on screen now.
  sayReadFailuresOnce();
  if (opts.refresh !== false && (!hashChanged || rewriteInPlace)) ctx.refreshDashboard();
}

function navigateToRunImpl(ctx, runId, workspaceId = null) {
  ctx.setRunId(runId);
  ctx.setExpandedSteps(new Set());
  ctx.setRunDetail(null);
  ctx.setRunEvents([]);
  const path = `runs/${encodeURIComponent(runId)}`;
  if (workspaceId && workspaceId !== getWorkspace()) {
    // The origin entry keeps its own workspace: change scope in memory and
    // push the run as the one new entry, which carries the new scope.
    pushScopedHash(`#${path}`, { workspace: workspaceId });
    return;
  }
  setActiveTabImpl(ctx, path);
}

// The address the router last routed, kept at module scope so recordRoutedHref
// can move it when the dock rewrites the hash without the router.
let routedHref = null;

// At 1315px and below the dock's Drain route has its own nav entry (icon rail
// or phone bottom bar). The other dock views belong to Tasks.
export function syncDockNavigation() {
  const drain = $("rail-drain");
  const tasks = document.querySelector(".tab[data-tab='tasks']");
  if (!drain || !tasks) return;
  const onTasks = tasks.classList.contains("active");
  const drainVisible = drain.closest(".phone-nav") || window.matchMedia("(max-width: 1315px)").matches;
  const onDrain = onTasks && Boolean(drainVisible) &&
    $("tasks-main").classList.contains("dock-route") && $("side-dock").dataset.mode === "drain";
  tasks.setAttribute("aria-current", onTasks && !onDrain ? "page" : "false");
  drain.setAttribute("aria-current", onDrain ? "page" : "false");
  fitRailDrainReading();
}

function syncPhoneMoreSelection() {
  const active = $("phone-more-entries")?.querySelector(".tab.active");
  $("phone-more-open")?.setAttribute("aria-current", active ? "page" : "false");
}

// Header fit (STD-07 R39): above 760px, shrink top-bar members strictly in
// spec order, each only where the row measured from its full content stops
// fitting: Notify's label -> provider usage -> New task icon -> brand mark ->
// search icon.
const TOPBAR_FIT_CLASSES = [
  "topbar-fit-notify",
  "topbar-fit-usage",
  "topbar-fit-create",
  "topbar-fit-brand",
  "topbar-fit-search",
];
let fitTopbarFn = () => {};

function initTopbarFit() {
  const topbar = document.querySelector(".topbar");
  if (!topbar) return;
  const phone = window.matchMedia("(max-width: 760px)");
  const searchWrap = $("task-search-wrap");
  const searchOpenBtn = $("phone-search-open");
  let queued = false;

  function fitTopbar() {
    if (phone.matches) {
      for (const cls of TOPBAR_FIT_CLASSES) topbar.classList.remove(cls);
      return;
    }
    if (!topbar.clientWidth) return;
    topbar.classList.add("topbar-measuring");
    for (const cls of TOPBAR_FIT_CLASSES) topbar.classList.remove(cls);
    let step = 0;
    while (step < TOPBAR_FIT_CLASSES.length && topbar.scrollWidth > topbar.clientWidth + 0.5) {
      topbar.classList.add(TOPBAR_FIT_CLASSES[step]);
      step += 1;
    }
    topbar.classList.remove("topbar-measuring");
    // If search expanded back to an inline input while the overlay was open,
    // clear the overlay state cleanly.
    if (!topbar.classList.contains("topbar-fit-search") && searchWrap?.classList.contains("search-open")) {
      searchWrap.classList.remove("search-open");
      searchOpenBtn?.setAttribute("aria-expanded", "false");
    }
  }

  const queueFit = () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => {
      queued = false;
      fitTopbar();
    });
  };

  fitTopbarFn = fitTopbar;
  if (typeof ResizeObserver === "function") {
    new ResizeObserver(queueFit).observe(topbar);
  }
  const watch = new MutationObserver(queueFit);
  for (const id of ["phone-scope", "host-resource-group", "notify-btn"]) {
    const node = $(id);
    if (node) watch.observe(node, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ["hidden", "class"] });
  }
  document.fonts?.ready.then(queueFit);
  phone.addEventListener("change", queueFit);
  fitTopbar();
}

let openViewsPopoverFn = () => false;
let closeViewsPopoverFn = () => {};

// The phone, icon-rail popover and header-scope placements all reuse the rail
// nodes via comment markers, so routing, counts, live state and the native
// scope pickers keep one owner at every width.
function initPhoneNavigation() {
  const phone = window.matchMedia("(max-width: 760px)");
  const topbar = document.querySelector(".topbar");
  const rail = $("navigation-rail");
  const scope = $("phone-scope");
  const bar = $("phone-nav");
  const sheet = $("phone-more");
  const entries = $("phone-more-entries");
  const themeHome = document.querySelector(".phone-more-theme");
  const themePicker = $("dashboard-theme");
  const themeMarker = document.createComment("Theme picker position");
  themePicker.before(themeMarker);
  const more = $("phone-more-open");
  const popover = $("rail-views-popover");
  const popoverTitle = $("rail-views-popover-title");
  const popoverBody = $("rail-views-popover-body");
  const primary = ["for-you", "tasks", "jobs"];
  const destinations = [...document.querySelectorAll(".rail .rail-group > .tab")];

  const scopePlacements = [$("rail-host"), $("rail-workspace")].map((node) => {
    const marker = document.createComment("Rail scope position");
    node.before(marker);
    return { node, marker };
  });
  const subtabByTab = new Map();
  const navPlacements = destinations.flatMap((entry) => {
    const inBar = primary.includes(entry.dataset.tab) || entry.id === "rail-drain";
    const views = entry.nextElementSibling;
    const placement = [[entry, inBar ? bar : entries]];
    if (views?.classList.contains("rail-subtabs")) {
      placement.push([views, entries]);
    }
    return placement;
  }).map(([node, target]) => {
    const marker = document.createComment("Rail position");
    node.before(marker);
    if (node.classList.contains("rail-subtabs")) {
      const owner = destinations.find((d) => d.nextElementSibling === marker || d.nextElementSibling === node);
      if (owner?.dataset.tab) subtabByTab.set(owner.dataset.tab, { tab: owner, subtabs: node, marker });
    }
    return { node, target, marker };
  });

  let activePopover = null;

  function positionViewsPopover(anchor) {
    if (!popover || popover.hidden || !anchor) return;
    const railRect = rail.getBoundingClientRect();
    const anchorRect = anchor.getBoundingClientRect();
    const topbarRect = topbar?.getBoundingClientRect();
    const minTop = (topbarRect ? topbarRect.bottom : 0) + 4;
    const popHeight = popover.offsetHeight;
    const maxTop = Math.max(minTop, window.innerHeight - popHeight - 8);
    const top = Math.max(minTop, Math.min(anchorRect.top, maxTop));
    popover.style.left = `${Math.round(railRect.right + 4)}px`;
    popover.style.top = `${Math.round(top)}px`;
  }

  function closeRailViewsPopover({ restoreFocus = false } = {}) {
    if (!activePopover) return;
    const { tab, subtabs, marker } = activePopover;
    activePopover = null;
    if (!phone.matches) marker.after(subtabs);
    if (popover) popover.hidden = true;
    if (isRailIconMode()) tab.setAttribute("aria-expanded", "false");
    if (restoreFocus && tab.getClientRects().length) tab.focus();
  }

  function openRailViewsPopover(tab, { focusFirst = false } = {}) {
    const entry = subtabByTab.get(tab?.dataset?.tab);
    if (!entry || !popover || !popoverBody || !isRailIconMode() || !entry.subtabs.querySelector(".subtab")) return false;
    if (activePopover && activePopover.tab === tab) {
      closeRailViewsPopover();
      return true;
    }
    closeRailViewsPopover();
    activePopover = entry;
    if (popoverTitle) popoverTitle.textContent = RAIL_LABELS[tab.dataset.tab] || tab.dataset.tab;
    popoverBody.replaceChildren(entry.subtabs);
    popover.hidden = false;
    tab.setAttribute("aria-expanded", "true");
    positionViewsPopover(tab);
    if (focusFirst) {
      const active = !entry.subtabs.classList.contains("dimmed")
        ? entry.subtabs.querySelector(".subtab.active")
        : null;
      (active || entry.subtabs.querySelector(".subtab"))?.focus();
    }
    return true;
  }

  openViewsPopoverFn = openRailViewsPopover;
  closeViewsPopoverFn = closeRailViewsPopover;

  popover?.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeRailViewsPopover({ restoreFocus: true });
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const buttons = [...popover.querySelectorAll(".subtab")];
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement);
    const next = event.key === "Home" ? 0
      : event.key === "End" ? buttons.length - 1
      : index < 0 ? 0
      : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next].focus();
  });

  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || event.defaultPrevented || !activePopover) return;
    event.preventDefault();
    closeRailViewsPopover({ restoreFocus: true });
  });

  document.addEventListener("pointerdown", (event) => {
    if (!activePopover) return;
    if (popover?.contains(event.target) || activePopover.tab.contains(event.target)) return;
    closeRailViewsPopover();
  });

  window.addEventListener("resize", () => {
    if (activePopover) positionViewsPopover(activePopover.tab);
  });

  // Keep the views with their destination, in the rail and in the sheet, and
  // keep scope pickers in the header whenever the rail shows no labels.
  function placeNavigation() {
    closeRailViewsPopover();
    if (!phone.matches && sheet.open) sheet.close();
    const focused = document.activeElement;
    const scopeInHeader = isScopeInHeader();
    topbar?.classList.toggle("has-scope", scopeInHeader);
    for (const { node, marker } of scopePlacements) {
      if (scopeInHeader) scope.append(node);
      else marker.after(node);
    }
    // The sheet owns the theme choice on phones: three 44px targets would
    // leave the header's host and workspace names too narrow to read.
    if (phone.matches) themeHome.append(themePicker);
    else themeMarker.after(themePicker);
    for (const { node, target, marker } of navPlacements) {
      if (phone.matches) {
        if (target === bar) more.before(node);
        else target.append(node);
      } else marker.after(node);
    }
    syncPhoneMoreSelection();
    syncDockNavigation();
    fitTopbarFn();
    revealActiveRailSelection();
    if (focused && focused !== document.body && focused.getClientRects().length) focused.focus();
  }

  more.addEventListener("click", () => {
    sheet.showModal();
    more.setAttribute("aria-expanded", "true");
  });
  $("phone-more-close").addEventListener("click", () => sheet.close());
  sheet.addEventListener("close", () => more.setAttribute("aria-expanded", "false"));
  sheet.addEventListener("click", (event) => {
    if (event.target.closest(".tab[data-tab], .subtab") || event.target === sheet) sheet.close();
  });
  initTopbarFit();
  placeNavigation();
  phone.addEventListener("change", placeNavigation);
  onRailModeChange(placeNavigation);
}

function initTabsImpl(ctx) {
  // Observe rail entries so late counts and viewport changes keep the selection in view.
  // Keyboard exploration takes precedence over the selection after a resize.
  const railLayout = new ResizeObserver(() => {
    revealActiveRailSelection();
    const focused = document.activeElement;
    if (focused?.matches(".rail .tab, .rail-subtabs .subtab")) {
      scrollElementIntoRailView(focused);
    }
  });
  for (const entry of document.querySelectorAll(".rail, .rail-host, .rail-workspace, .rail-foot, .rail .tabs, .rail .tab, .rail-subtabs .subtab")) {
    railLayout.observe(entry);
  }
  const horizontalTabCueChanges = new MutationObserver(() => {
    syncHorizontalTabScrollCues();
    revealAgentsRoleIfClipped();
  });
  for (const root of document.querySelectorAll("#agents-roles, #analytics-forecast-main, #analytics-metrics-main, #analytics-experiments-main, #fleet-body")) {
    horizontalTabCueChanges.observe(root, { childList: true, characterData: true, subtree: true });
  }
  document.addEventListener("scroll", (event) => {
    if (event.target?.matches?.("#agents-roles, .band-tabs")) syncHorizontalTabScrollCues();
  }, { capture: true, passive: true });
  window.addEventListener("resize", () => {
    syncHorizontalTabScrollCues();
    revealAgentsRoleIfClipped();
  }, { passive: true });
  syncHorizontalTabScrollCues();
  $("skip-link")?.addEventListener("click", (event) => {
    const main = activePaneMain();
    if (!main) return;
    event.preventDefault();
    main.focus();
  });
  // Keep the header focus ring visible without scrolling the page.
  document.querySelector(".topbar")?.addEventListener("focusin", (event) => {
    if (event.target.matches("button:focus-visible, a:focus-visible")) {
      event.target.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  });
  $("tabs")?.addEventListener("focusin", (event) => {
    if (event.target.matches('.tab, .subtab')) {
      scrollElementIntoRailView(event.target);
      syncRailScrollCues();
    }
  });
  // ORB-20479: keep the overflow fades truthful while the user scrolls.
  for (const strip of document.querySelectorAll(".rail .rail-subtabs")) {
    strip.addEventListener("scroll", syncRailScrollCues, { passive: true });
  }
  initPhoneNavigation();
  for (const tab of document.querySelectorAll(".tab[data-tab]")) {
    tab.addEventListener("click", (event) => {
      if (isRailIconMode() && openViewsPopoverFn(tab, { focusFirst: event.detail === 0 })) {
        return;
      }
      closeViewsPopoverFn();
      const hasSubtabs = ["diagnostics", "analytics", "operations", "config"].includes(tab.dataset.tab)
        || (tab.dataset.tab === "plugins" && Boolean($("plugins-rail-subtabs")?.querySelector(".subtab")));
      if (isRailOverlayOpen() && !hasSubtabs) closeRailOverlay();
      if (tab.dataset.tab === "jobs" && event.target?.closest?.("#rail-count-jobs")) {
        selectRunningRunFilter();
        setActiveTabImpl(ctx, "jobs/history");
        return;
      }
      // The failing-jobs pill opens the catalogue, where the badge names the job.
      if (event.target?.closest?.("#rail-count-jobs-failing")) {
        setActiveTabImpl(ctx, "jobs/catalogue", { refresh: false });
        return;
      }
      // ORB-22755: leaving a dock route through the Tasks item drops only the
      // dock param, so the list keeps its filters like the removed Back control did.
      if (tab.dataset.tab === "tasks") {
        const { query: currentQuery } = parseHashRoute(window.location.hash);
        if (currentQuery.has("dock") || currentQuery.has("dockMode") || currentQuery.has("panel")) {
          currentQuery.delete("dock");
          currentQuery.delete("dockMode");
          currentQuery.delete("panel");
          const rest = currentQuery.toString();
          setActiveTabImpl(ctx, rest ? `tasks?${rest}` : "tasks", { refresh: false });
          return;
        }
      }
      setActiveTabImpl(ctx, railRoute(ctx, tab.dataset.tab), { refresh: false });
    });
  }
  $("rail-drain")?.addEventListener("click", () => {
    closeViewsPopoverFn();
    if (isRailOverlayOpen()) closeRailOverlay();
  });
  for (const btn of document.querySelectorAll("#diag-subtabs .subtab")) {
    btn.addEventListener("click", () => {
      closeViewsPopoverFn();
      if (isRailOverlayOpen()) closeRailOverlay();
      const route = btn.dataset.subtab === "incidents" ? incidentsRoute(ctx) : `diagnostics/${btn.dataset.subtab}`;
      setActiveTabImpl(ctx, route, { refresh: false });
    });
  }
  for (const btn of document.querySelectorAll("#incidents-views .subtab")) {
    btn.addEventListener("click", () =>
      setActiveTabImpl(ctx, incidentsRoute(ctx, btn.dataset.view), { refresh: false }),
    );
  }
  for (const btn of document.querySelectorAll("#analytics-subtabs .subtab")) {
    btn.addEventListener("click", () => {
      closeViewsPopoverFn();
      if (isRailOverlayOpen()) closeRailOverlay();
      setActiveTabImpl(ctx, analyticsSubtabRoute(ctx, btn.dataset.subtab), { refresh: false });
    });
  }
  // A Forecast or experiment tab switch is a view change too: it rewrites the
  // hash in place.
  ctx.onForecastTabPick?.(() => rewriteAnalyticsHash(ctx));
  ctx.onExperimentTabPick?.(() => rewriteAnalyticsHash(ctx));
  for (const btn of document.querySelectorAll("#agents-roles .subtab")) {
    btn.addEventListener("click", () =>
      setActiveTabImpl(ctx, `analytics/agents/${btn.dataset.view}`, { refresh: false }),
    );
  }
  for (const btn of document.querySelectorAll("#reliability-views .subtab")) {
    btn.addEventListener("click", () => {
      const route = btn.dataset.view === "tools" ? "analytics/reliability/tools" : "analytics/reliability";
      setActiveTabImpl(ctx, route, { refresh: false });
    });
  }
  for (const btn of document.querySelectorAll("#run-detail-subtabs .subtab")) {
    btn.addEventListener("click", () => {
      ctx.setRunSubtab(btn.dataset.subtab);
      const path = `runs/${encodeURIComponent(ctx.getRunId() || "")}` +
        (ctx.getRunSubtab() !== "steps" ? `/${ctx.getRunSubtab()}` : "");
      // Steps and Events are one run's views: rewrite the run's entry in
      // place so Back (and its label) still names the view that opened it.
      setActiveTabImpl(ctx, path, { refresh: false, replace: true });
    });
  }
  for (const btn of document.querySelectorAll("#jobs-subtabs .subtab")) {
    btn.addEventListener("click", () =>
      setActiveTabImpl(ctx, `jobs/${btn.dataset.subtab}`, { refresh: false }),
    );
  }
  for (const btn of document.querySelectorAll("#knowledge-subtabs .subtab")) {
    btn.addEventListener("click", () => setActiveTabImpl(ctx, `knowledge/${btn.dataset.subtab}`));
  }
  for (const btn of document.querySelectorAll("#operations-subtabs .subtab")) {
    btn.addEventListener("click", () => {
      closeViewsPopoverFn();
      if (isRailOverlayOpen()) closeRailOverlay();
      setActiveTabImpl(ctx, `operations/${btn.dataset.subtab}`, { refresh: false });
    });
  }
  for (const btn of document.querySelectorAll("#config-subtabs .subtab")) {
    btn.addEventListener("click", () => {
      closeViewsPopoverFn();
      if (isRailOverlayOpen()) closeRailOverlay();
      setActiveTabImpl(ctx, `config/${btn.dataset.subtab}`, { refresh: false });
    });
  }
  $("plugins-subtabs")?.addEventListener("click", (event) => {
    const btn = event.target?.closest?.(".subtab");
    if (!btn || !btn.dataset.route) return;
    setActiveTabImpl(ctx, btn.dataset.route, { refresh: false });
  });
  $("plugins-rail-subtabs")?.addEventListener("click", (event) => {
    const btn = event.target?.closest?.(".subtab");
    if (!btn || !btn.dataset.route) return;
    closeViewsPopoverFn();
    if (isRailOverlayOpen()) closeRailOverlay();
    setActiveTabImpl(ctx, btn.dataset.route, { refresh: false });
  });
  // Back and Forward fire popstate, then hashchange when the fragment differs.
  // An entry made by pushState (a task link that changes workspace) fires no
  // hashchange, so popstate routes too; the address that was just routed is not
  // routed twice. common.js restores the scope on popstate first.
  const routeFromLocation = () => {
    if (window.location.href === routedHref) return;
    routedHref = window.location.href;
    setActiveTabImpl(ctx, window.location.hash || startDestination(), { fromAddress: true });
  };
  window.addEventListener("hashchange", routeFromLocation);
  window.addEventListener("popstate", routeFromLocation);
  setActiveTabImpl(ctx, window.location.hash || startDestination(), {
    refresh: false,
    fromAddress: true,
  });
}

/// Begin the dashboard's first refresh and its polling cadence. Separate from
/// `initTabs` so the requested route's frame can show before host and
/// workspace discovery settles.
export function startRouterPolling() {
  const ctx = getCtx();
  initBackgroundNotifications();
  startDashboardPolling(() => ctx.refreshDashboard({ poll: true }));
}

// Public named exports (the stable import surface for app.js and future modules).
// These are the thin call-time wrappers; real work happens in *Impl against the ctx.
export function initRouter(ctx) {
  _routerCtx = ctx;
}

export function setActiveTab(raw, opts = {}) {
  const ctx = getCtx();
  return setActiveTabImpl(ctx, raw, opts);
}

export function navigateToRun(runId, workspaceId = null) {
  const ctx = getCtx();
  return navigateToRunImpl(ctx, runId, workspaceId);
}

export function initTabs() {
  const ctx = getCtx();
  return initTabsImpl(ctx);
}

/// Record the address a dock replaceState just wrote as routed. Without it the
/// router's last-routed address still names the list URL the rewrite replaced,
/// so a later hash navigation to that URL is skipped as already routed (ORB-19783).
export function recordRoutedHref() {
  routedHref = window.location.href;
}

/// The canonical hash of the Health or Analytics view on screen, for a scope
/// change to write in place; null on other destinations.
export function scopeRouteHash() {
  const ctx = getCtx();
  const { query } = parseHashRoute(window.location.hash);
  if (ctx.getTab() === "jobs" && ctx.getJobsSubtab() === "history") return `#jobs/history?${windowQuery()}`;
  if (ctx.getTab() === "diagnostics") return healthHash(ctx);
  if (ctx.getTab() === "analytics") return analyticsHash(ctx, query);
  return null;
}

export function setRunDetailSubtab(name) {
  const ctx = getCtx();
  setRunDetailSubtabImpl(ctx, name);
}

/// Sync the Plugins rail view list after enabled plugin pages load or clear.
export function syncPluginsRailState() {
  const ctx = _routerCtx;
  const rail = $("plugins-rail-subtabs");
  const onPlugins = ctx ? ctx.getTab() === "plugins" : false;
  if (rail) {
    rail.classList.toggle("dimmed", !onPlugins || !rail.querySelector(".subtab"));
  }
  syncRailTabAttributes();
  if (onPlugins) revealActiveRailSelection();
}
