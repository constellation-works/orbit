import {
  ALL_WORKSPACES_TOKEN,
  currentHost,
  currentWorkspace,
  findRegisteredHost,
  findRegisteredHostByMachineId,
  hostPath,
  isAggregateLinked,
  params,
  registeredHostToken,
  rememberWorkspace,
  requestHostSwitch,
  selectedWorkspaces,
  servingHost,
  setAggregateLinked,
  setSelectedWorkspaces,
  setWorkspace,
  workspacePath,
} from "./scope.js";
import {
  addressScope,
  addressScopeKey,
  currentWindow,
  isAggregateView,
  parseDashboardWindow,
  persistScopeToUrl,
  setAddressScope,
  setWindow,
  syncWindowSelectors,
} from "./window.js";

// Append the selected workspace to an API path, unless one is already present
// (aggregate endpoints like /api/tasks/all are called with no workspace set),
// and address it to the selected host. Every request, link and stream scopes
// itself here or through `withHost`.
export function withWorkspace(path) {
  return hostPath(workspacePath(path, currentWorkspace), currentHost);
}

// The host a run link names when none is given: the selected host, an explicit
// serving-host marker, or the serving host by name. The marker stands in when
// that name is also another host's machine ID, and when a failed host listing
// clears `servingHost`, so a remembered remote cannot capture the link.
function selectedRunHost() {
  if (currentHost) return currentHost;
  const query = new URLSearchParams(window.location.search);
  if (query.has("host") && query.get("host") === "") return "";
  return servingHost && findRegisteredHost(servingHost.name)?.local ? servingHost.name : "";
}

// A dashboard address for `hash`, scoped by `host`, `workspace` (the reserved
// `all` token for the aggregate view) and the time window. A null host leaves
// the address bare; the empty string writes the explicit empty marker that
// `initHostSwitcher` reads as the serving host, so the link holds when the
// host's name changes or its listing fails and a remembered remote cannot
// capture it.
function scopedHref(hash, { host, workspace, runState, historyWorkspace, windowOverride }) {
  const query = new URLSearchParams();
  if (host === "") query.set("host", "");
  else if (host) query.set("host", host);
  if (workspace) query.set("workspace", workspace);
  else if (!historyWorkspace && (isAggregateView() || isAggregateLinked())) query.set("workspace", ALL_WORKSPACES_TOKEN);
  if (!workspace && !historyWorkspace) for (const id of selectedWorkspaces) query.append("workspaces", id);
  query.set("window", windowOverride || currentWindow);
  if (historyWorkspace) query.set("history_workspace", historyWorkspace);
  if (runState) query.set("run_state", runState);
  const search = query.toString();
  return `${search ? `?${search}` : ""}${hash}`;
}

/// The dashboard address of `hash` in the selected host and workspace, for an
/// in-dashboard link that should survive a new tab, a copy or a reload.
export function scopedHashHref(hash) {
  return scopedHref(hash, { host: selectedRunHost(), workspace: currentWorkspace });
}

/// A host row's address scope: its name, or its machine ID when the name is
/// also another host's machine ID. The serving host gives the empty
/// serving-host marker, because its mutable name is not an address.
export function hostScope(row) {
  if (!row) return null;
  // A row from another host listing is matched to the picker's by machine ID.
  const host = findRegisteredHostByMachineId(row.machine_id) || row;
  return host.local ? "" : registeredHostToken(host) || null;
}

/// The dashboard address of run `runId`, on `host` in `workspace`. Every run
/// link is built here: the query names the host, the workspace (the reserved
/// `all` token for the aggregate view) and the time window, so a link opened in
/// a new tab, copied or reloaded shows the same run in the same scope.
export function runHref(runId, { host = selectedRunHost(), workspace = currentWorkspace } = {}) {
  const historyWorkspace = new URLSearchParams(window.location.search).get("history_workspace");
  if (historyWorkspace && workspace === historyWorkspace) {
    return scopedHref(`#runs/${encodeURIComponent(runId)}`, { host, historyWorkspace });
  }
  return scopedHref(`#runs/${encodeURIComponent(runId)}`, { host, workspace });
}

/// The dashboard address of Jobs › History on `host` in `workspace`, scoped like
/// `runHref`. History opens on Running unless `runState` names another filter
/// (`all` lists ended runs too).
export function runsHref({ host = selectedRunHost(), workspace = currentWorkspace, runState, historyWorkspace, windowOverride } = {}) {
  return scopedHref("#jobs/history", { host, workspace, runState, historyWorkspace, windowOverride });
}

/// The dashboard address that selects task `taskId` on the Tasks tab,
/// scoped like `runHref`. The hash carries only `open`, so following it leaves
/// the operator's status and search filter as it was. Every task link is built
/// here.
export function taskHref(taskId, { host = selectedRunHost(), workspace = currentWorkspace } = {}) {
  return scopedHref(`#tasks?open=${encodeURIComponent(taskId)}`, { host, workspace });
}

function syncWorkspaceSelector() {
  const selector = document.getElementById("workspace-select");
  if (selector) selector.value = currentWorkspace || "";
}

const beforeScopeRestoreListeners = new Set();

/// Run `listener` on `popstate` before `restoreScopeFromUrl` reads the
/// entry's scope. Transient history overlays (the phone Tasks filter menu)
/// rewrite their origin entry's URL to the current scope here so closing the
/// overlay never reverts a workspace, host or window switch.
export function onBeforeScopeRestore(listener) {
  if (typeof listener !== "function") return () => {};
  beforeScopeRestoreListeners.add(listener);
  return () => beforeScopeRestoreListeners.delete(listener);
}

/// Bring the in-memory scope in line with the address after Back or Forward.
/// Every scope change writes its own entry's address, so the address is the
/// scope that entry was left in. The host always follows the address, and an
/// address without one is the serving host: the dashboard writes `host` into
/// every entry it leaves on another host, and a remembered host only seeds a
/// bare address at startup. An address without a workspace names none and
/// leaves the workspace alone, as does a move that keeps the address's scope.
/// The router refreshes the view after a traversal, so this only restores state.
export function restoreScopeFromUrl() {
  for (const listener of beforeScopeRestoreListeners) listener();
  const key = addressScopeKey();
  if (key === addressScope) return;
  setAddressScope(key);
  const href = window.location.href;
  const query = new URLSearchParams(window.location.search);
  // The host switch first: it resets every host-scoped panel, resource and
  // stream, and marks the host's workspaces for reloading. The workspace below
  // is then the one this entry names on that host.
  requestHostSwitch(query.get("host") || null, { fromHistory: true });
  const listed = [...new Set(query.getAll("workspaces").filter(Boolean))];
  const linked = query.get("workspace");
  // The workspace count still belongs to the host being left. Keep the
  // address's intent until discovery decides whether this host can aggregate.
  // Several workspace values open All workspaces with that filter. One value
  // opens that board. An address with neither leaves the workspace alone.
  if (listed.length > 1) {
    setAggregateLinked(true);
    setSelectedWorkspaces(listed);
    setWorkspace(null);
  } else if (listed.length === 1) {
    setSelectedWorkspaces([]);
    setWorkspace(listed[0]);
  } else if (linked === ALL_WORKSPACES_TOKEN) {
    setSelectedWorkspaces([]);
    setAggregateLinked(true);
    setWorkspace(null);
  } else if (linked) {
    setSelectedWorkspaces([]);
    setWorkspace(linked);
  }
  // Scope listeners reset their view state, and one clears the open task from
  // the address. The entry's address is what Back and Forward restore: put it
  // back for the router to read.
  if (window.location.href !== href) history.replaceState(history.state, "", href);
  const linkedWindow = parseDashboardWindow(query.get("window"));
  if (linkedWindow) setWindow(linkedWindow);
  syncWorkspaceSelector();
  syncWindowSelectors();
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("popstate", restoreScopeFromUrl);
}

/// Navigate to `hash` under another host or workspace while keeping the source
/// history entry's own scope (including an aggregate workspace subset) intact.
/// Back and Forward restore each entry's scope via `restoreScopeFromUrl`.
export function pushScopedHash(hash, { host = selectedRunHost(), workspace = currentWorkspace, remember = false } = {}) {
  persistScopeToUrl();
  if (host !== selectedRunHost()) requestHostSwitch(host, { fromHistory: true });
  if (workspace) setWorkspace(workspace);
  if (remember) rememberWorkspace();
  syncWorkspaceSelector();
  history.pushState(null, "", scopedHref(hash, { host, workspace }));
  setAddressScope(addressScopeKey());
  window.dispatchEvent(new HashChangeEvent("hashchange"));
}

/// Bind a run address while keeping ordinary navigation in this dashboard.
export function bindRunLink(link, runId, { host = selectedRunHost(), workspace = currentWorkspace } = {}) {
  link.href = runHref(runId, { host, workspace });
  link.addEventListener("click", (event) => {
    event.stopPropagation();
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    if (workspace && workspace === new URLSearchParams(window.location.search).get("history_workspace")) {
      window.location.href = link.href;
      return;
    }
    if (host !== selectedRunHost() || (workspace && workspace !== currentWorkspace)) {
      pushScopedHash(`#runs/${encodeURIComponent(runId)}`, { host, workspace });
      return;
    }
    window.location.hash = `#runs/${encodeURIComponent(runId)}`;
  });
  return link;
}

/// Make `link` open task `taskId` on the Tasks tab. The href is `taskHref`, so
/// a new tab, a copy or a modified click lands on the same task. A plain click
/// stays in the page, in `workspace`, and adds one history entry: the scope
/// query in the href differs from the page's own, so following it as an address
/// would reload the page and lose the operator's Tasks filter.
export function bindTaskLink(link, taskId, { workspace = currentWorkspace } = {}) {
  link.href = taskHref(taskId, { workspace });
  link.addEventListener("click", (event) => {
    event.stopPropagation();
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    if (workspace && workspace !== currentWorkspace) {
      // The source entry keeps its own scope: write it down as it is, change
      // scope in memory (its listeners clear any open task, so before the
      // destination names one), then push the destination as the one new entry.
      // Back and Forward re-read the scope from each entry
      // (`restoreScopeFromUrl`). No hashchange follows a pushState, so the
      // router is told by hand.
      pushScopedHash(`#tasks?open=${encodeURIComponent(taskId)}`, { workspace });
      return;
    }
    window.location.hash = `#tasks?open=${encodeURIComponent(taskId)}`;
  });
  return link;
}

export function positiveIntParam(name, fallback) {
  const parsed = parseInt(params.get(name) || String(fallback), 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}
