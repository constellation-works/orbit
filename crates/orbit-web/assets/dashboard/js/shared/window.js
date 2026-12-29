import { el } from "./dom.js";
import {
  ALL_WORKSPACES_TOKEN,
  currentHost,
  currentWorkspace,
  hostRevision,
  isAggregateLinked,
  params,
  selectedWorkspaces,
} from "./scope.js";

// ORB-10872: workspace + time window are one dashboard scope. Events,
// Metrics, Reliability, and Cost either honor this window or show
// an equally prominent independent-scope label. Seeded from `?window=` or the
// hash query so reload and shared links restore the same cutoff.
export const DASHBOARD_WINDOWS = ["1h", "24h", "7d", "30d", "all"];
export const RELIABILITY_WINDOWS = ["1h", "24h", "7d", "30d"];
export const TOOLS_WINDOWS = ["24h", "7d", "30d"];
export const DEFAULT_DASHBOARD_WINDOW = "24h";
export const INDEPENDENT_RELIABILITY_WINDOW = "7d";

export function parseDashboardWindow(raw, allowed = DASHBOARD_WINDOWS) {
  return allowed.includes(raw) ? raw : null;
}

function windowFromLocation() {
  const fromSearch = parseDashboardWindow(params.get("window"));
  if (fromSearch) return fromSearch;
  const hash = String(window.location.hash || "");
  const queryIdx = hash.indexOf("?");
  if (queryIdx >= 0) {
    const fromHash = parseDashboardWindow(new URLSearchParams(hash.slice(queryIdx + 1)).get("window"));
    if (fromHash) return fromHash;
  }
  return DEFAULT_DASHBOARD_WINDOW;
}

export let currentWindow = windowFromLocation();

export function getWindow() {
  return currentWindow;
}

export function setWindow(raw) {
  const next = parseDashboardWindow(raw) || DEFAULT_DASHBOARD_WINDOW;
  const changed = next !== currentWindow;
  currentWindow = next;
  return changed;
}

/// Reliability cannot serve an unbounded `all` window. When the dashboard
/// selection is `all`, Reliability keeps a labeled independent 7d cutoff.
export function reliabilityWindowFor(selected = currentWindow) {
  if (RELIABILITY_WINDOWS.includes(selected)) {
    return { window: selected, independent: false };
  }
  return { window: INDEPENDENT_RELIABILITY_WINDOW, independent: true };
}

// Tools summaries support only these bounded windows. Derive the fallback
// from the shared selection without keeping a second window state.
export function toolsWindowFor(selected = currentWindow) {
  return TOOLS_WINDOWS.includes(selected)
    ? { window: selected, independent: false }
    : { window: DEFAULT_DASHBOARD_WINDOW, independent: true };
}

/// True only when the payload's reported window matches the active selection.
/// A 24h scoreboard/orchestration body must not render under an active 7d.
export function payloadHonorsWindow(payload, selected) {
  if (!payload || typeof payload !== "object" || !selected) return false;
  const reported = payload.window;
  if (typeof reported === "string") return reported === selected;
  if (reported && typeof reported.label === "string") return reported.label === selected;
  return false;
}

let scopeChangeListener = null;

export function setScopeChangeListener(fn) {
  scopeChangeListener = typeof fn === "function" ? fn : null;
}

export function notifyScopeChange() {
  if (scopeChangeListener) scopeChangeListener();
}

// The host, workspace and window the address names. Scope writers keep
// `addressScope` at what they last wrote, so `restoreScopeFromUrl` can tell a
// traversal into another scope from a move between hashes (which also fires
// popstate).
export function addressScopeKey() {
  const query = new URLSearchParams(window.location.search);
  return `${query.get("host")}|${query.get("workspace")}|${query.getAll("workspaces").join(",")}|${query.get("window")}`;
}

export let addressScope = addressScopeKey();

export function setAddressScope(value) {
  addressScope = value;
}

// Mirror host + workspace + window into the query string without a navigation.
// Hash routes still own view/filter history; this keeps reload-safe scope.
// With the serving host selected, an address that already carries `host` keeps
// the empty marker, so a reload does not fall back to a remembered remote. A
// bare address has no `host` and still takes the remembered choice.
export function persistScopeToUrl() {
  const url = new URL(window.location.href);
  if (currentHost) url.searchParams.set("host", currentHost);
  else if (url.searchParams.has("host")) url.searchParams.set("host", "");
  url.searchParams.delete("workspaces");
  if (!currentWorkspace) for (const id of selectedWorkspaces) url.searchParams.append("workspaces", id);
  if (currentWorkspace) url.searchParams.set("workspace", currentWorkspace);
  else if (isAggregateView() || isAggregateLinked()) url.searchParams.set("workspace", ALL_WORKSPACES_TOKEN);
  else url.searchParams.delete("workspace");
  if (currentWindow) url.searchParams.set("window", currentWindow);
  else url.searchParams.delete("window");
  if (url.href !== window.location.href) {
    history.replaceState(history.state, "", url);
  }
  addressScope = addressScopeKey();
}

function windowTabs(selector) {
  return Array.from(selector.querySelectorAll(".window-seg"));
}

// The one control for a time window: the word, then a segmented group that
// `wireWindowSelector` drives. index.html writes the same shape where a page's
// windows never change; `describe` says what one choice shows.
export function windowControlNode(id, values, describe) {
  const selector = el("div", { class: "mx-seg window-control", id, role: "tablist", "aria-label": "Time window" }, values.map((value) => {
    const button = el("button", { class: "mx-seg-btn window-seg", type: "button", role: "tab", text: value, "aria-description": describe(value) });
    button.dataset.window = value;
    return button;
  }));
  return el("div", { class: "scoreboard-control-group" }, [el("span", { class: "scoreboard-control-label", text: "window" }), selector]);
}

/// Marks the chosen window of a control this module does not sync by itself.
export function syncWindowTabState(selector, target) {
  for (const tab of windowTabs(selector)) {
    const on = tab.dataset.window === target;
    tab.classList.toggle("on", on);
    tab.setAttribute("aria-selected", on ? "true" : "false");
    tab.tabIndex = on ? 0 : -1;
  }
}

export function syncWindowSelectors() {
  const selected = currentWindow;
  const rel = reliabilityWindowFor(selected);
  const tools = toolsWindowFor(selected);
  for (const [id, target] of [
    ["scoreboard-window-selector", selected],
    ["metrics-window-selector", selected],
    ["agents-window-selector", selected],
    ["reliability-window-selector", rel.window],
    ["tools-window-selector", tools.window],
  ]) {
    const selector = document.getElementById(id);
    if (!selector) continue;
    // A panel holding its own count window (last N) shows that instead.
    const panelTarget = selector.dataset.panelWindow || target;
    const targetExists = windowTabs(selector).some((tab) => tab.dataset.window === panelTarget);
    syncWindowTabState(selector, targetExists ? panelTarget : selector.dataset.fallbackWindow || panelTarget);
  }
  // The note explains a fallback to 24h, so it shows only when one is in
  // effect. A supported shared window needs no note: the selector and the
  // heading already name it.
  const toolsMeta = document.getElementById("tools-meta");
  if (toolsMeta) {
    toolsMeta.hidden = !tools.independent;
    toolsMeta.textContent = tools.independent
      ? `Using an independent ${tools.window} window · Analytics: ${selected}`
      : "";
  }
}

// `opts.panelWindows` are a panel's own windows (a count of recent units)
// that never become the shared calendar window; `opts.onPanelWindow(value)`
// stores one (null leaves it for the shared window) and says if it changed.
function activateWindowTab(tab, allowed, opts) {
  const next = tab && tab.dataset.window;
  if (!next) return;
  const onPanelWindow = opts.onPanelWindow;
  if (onPanelWindow && (opts.panelWindows || []).includes(next)) {
    if (onPanelWindow(next)) {
      syncWindowSelectors();
      notifyScopeChange();
    }
    return;
  }
  if (!allowed.includes(next)) return;
  const leftPanelWindow = onPanelWindow ? onPanelWindow(null) : false;
  if (next === currentWindow) {
    if (leftPanelWindow) {
      syncWindowSelectors();
      notifyScopeChange();
    }
    return;
  }
  setWindow(next);
  persistScopeToUrl();
  syncWindowSelectors();
  notifyScopeChange();
}

export function wireWindowSelector(selectorId, opts = {}) {
  const selector = document.getElementById(selectorId);
  if (!selector || selector.dataset.wired === "true") return;
  selector.dataset.wired = "true";
  const allowed = opts.windows || (opts.allowAll === false ? RELIABILITY_WINDOWS : DASHBOARD_WINDOWS);
  selector.addEventListener("click", (event) => {
    const tab = event.target && event.target.closest(".window-seg");
    if (!tab || !selector.contains(tab)) return;
    activateWindowTab(tab, allowed, opts);
  });
  selector.addEventListener("keydown", (event) => {
    const tab = event.target && event.target.closest(".window-seg");
    if (!tab || !selector.contains(tab)) return;
    const tabs = windowTabs(selector);
    const index = tabs.indexOf(tab);
    if (index < 0) return;
    let nextIndex = null;
    if (event.key === "ArrowRight") nextIndex = (index + 1) % tabs.length;
    else if (event.key === "ArrowLeft") nextIndex = (index - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = tabs.length - 1;
    if (nextIndex == null) return;
    event.preventDefault();
    const nextTab = tabs[nextIndex];
    nextTab.focus();
    activateWindowTab(nextTab, allowed, opts);
  });
}

// ORB-00030/00039/00040: the dashboard can serve multiple workspaces. "Multi-
// workspace mode" is on when more than one workspace is servable; the aggregate
// ("All workspaces") view is that mode with no concrete workspace selected. In
// that view the per-workspace endpoints have no workspace to scope to and the
// backend `Ws` extractor 400s, so every view module (app.js, audit.js,
// scoreboard.js) guards its per-workspace fetches on isAggregateView() and
// renders a placeholder instead. This lives in the shared leaf module so all
// three modules query the same live predicate without a circular import.
let multiWorkspace = false;
let workspaceListHostRevision = null;

// Publish cardinality only after loading the current host's workspace list.
export function setMultiWorkspace(value) {
  multiWorkspace = !!value;
  workspaceListHostRevision = hostRevision;
}

export function isMultiWorkspace() {
  return multiWorkspace;
}

// A host switch invalidates cardinality before workspace listeners run,
// including while the destination's connection check is still pending.
export function isWorkspaceListReady() {
  return workspaceListHostRevision === hostRevision;
}

export function isAggregateView() {
  return multiWorkspace && !currentWorkspace;
}
