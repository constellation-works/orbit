export const params = new URLSearchParams(window.location.search);

// ORB-00030: the dashboard can serve multiple workspaces. `currentWorkspace`
// (a workspace id, or null for the aggregate "all" view) is transparently
// appended as `?workspace=<id>` to every API request below, so individual view
// modules stay workspace-agnostic. Initialized from the URL for shareable links.
//
// The aggregate choice has no workspace id, so it is written as the reserved
// `workspace=all` token; without one a reload or shared link would read the
// missing parameter as "pick the default workspace" and silently change scope.
// Several `workspaces=` values select that aggregate and narrow it. One value
// selects that workspace's board, the same as `?workspace=<id>`.
export const ALL_WORKSPACES_TOKEN = "all";

function scopeFromWorkspaceParams(searchParams) {
  const listed = [...new Set(searchParams.getAll("workspaces").filter(Boolean))].sort();
  const linked = searchParams.get("workspace") || null;
  if (listed.length > 1) return { workspace: null, aggregate: true, filter: listed };
  if (listed.length === 1) return { workspace: listed[0], aggregate: false, filter: [] };
  if (linked === ALL_WORKSPACES_TOKEN) return { workspace: null, aggregate: true, filter: [] };
  return { workspace: linked, aggregate: false, filter: [] };
}

const initialScope = scopeFromWorkspaceParams(params);
let aggregateLinked = initialScope.aggregate;
export let currentWorkspace = initialScope.workspace;
// Narrowing for the All workspaces task list. Empty means every workspace.
// A concrete board does not clear this, so returning to All restores it.
export let selectedWorkspaces = initialScope.filter;

export function getSelectedWorkspaces() {
  return currentWorkspace ? [currentWorkspace] : [...selectedWorkspaces];
}

/// The All workspaces task filter, including while a board is open. Empty
/// means every workspace. A board's own id is not part of this list.
export function workspaceFilterIds() {
  return [...selectedWorkspaces];
}

/// Whether a `/api/workspaces` row is one this host owns. A row with no
/// recorded role (single-host installs, older registrations and older
/// hosts) counts as owned; only an explicit `replica` is a follower's
/// checkout, which has no board on this host.
export function isOwnedWorkspace(workspace) {
  return !!workspace && workspace.checkout_role !== "replica";
}

// Alphabetical order for names a picker shows: case-insensitive, so `alpha`
// sorts with `Alpha`, and `beta` after both. Every picker sorts through this.
const displayNameCollator = new Intl.Collator(undefined, { sensitivity: "base" });

export function compareDisplayNames(left, right) {
  return displayNameCollator.compare(String(left), String(right));
}

/// Deterministic tie-break for ids: code-unit order, so ids that differ
/// only by case still sort deterministically.
export function compareIds(left, right) {
  const l = String(left);
  const r = String(right);
  return l < r ? -1 : l > r ? 1 : 0;
}

/// Picker order for workspaces: alphabetical by the name the picker shows,
/// case-insensitive, with ties broken by workspace id.
export function compareWorkspacePickerOrder(left, right) {
  return compareDisplayNames(left.name || left.id, right.name || right.id)
    || compareIds(left.id, right.id);
}

/// The owned rows of a `/api/workspaces` list in picker order. This is the one
/// list the rail, Propose a task, the task filter, the Drain target and the
/// All workspaces grouping are all built from. The server keeps registry order.
export function ownedWorkspaces(workspaces) {
  return (Array.isArray(workspaces) ? workspaces : [])
    .filter(isOwnedWorkspace)
    .sort(compareWorkspacePickerOrder);
}

// Replica checkouts of the selected host when that host owns no workspace.
// Tasks names their owner from these rows. Empty when the host owns a board,
// when its workspace list has not loaded, or after a host switch until the new
// host's list arrives (its rows name that host's owners, not the previous one's).
let unownedReplicas = [];

/// Remember replica rows from the selected host's `/api/workspaces` list.
/// Pass the unfiltered list only when the owned subset is empty; any other
/// call clears the list. Rows without `checkout_role: "replica"` are dropped.
export function setUnownedReplicas(rows) {
  unownedReplicas = (Array.isArray(rows) ? rows : []).filter(
    (row) => row && row.checkout_role === "replica",
  );
}

/// Replica checkouts remembered by `setUnownedReplicas`, in list order.
export function getUnownedReplicas() {
  return unownedReplicas;
}

/// Replace the All workspaces task filter. Does not change the open board.
/// An empty list means every workspace. Callers that collapse the filter to
/// one workspace open that board themselves.
export function setSelectedWorkspaces(ids) {
  const next = [...new Set((Array.isArray(ids) ? ids : []).filter(Boolean))].sort();
  if (next.length === selectedWorkspaces.length && next.every((id, index) => id === selectedWorkspaces[index])) return;
  selectedWorkspaces = next;
  workspaceRevision += 1;
  for (const listener of workspaceListeners) listener();
}

/// True when the address asked for the aggregate view and no concrete
/// workspace has been chosen since.
export function isAggregateLinked() {
  return aggregateLinked && !currentWorkspace;
}

export function setAggregateLinked(value) {
  aggregateLinked = Boolean(value);
}

export function getWorkspace() {
  return currentWorkspace;
}

// ORB-14680: the dashboard can show another registered host through the
// serving host's `/api/on/<host>/…` forward. `currentHost` is that host's
// registered name, or null for the serving host. It is seeded from `?host=`
// (host-switch.js resolves a remembered choice and the serving host's own
// name), and every API path below is rewritten for it except the host-file
// routes, which always answer for the serving host, and paths already
// addressed to a host: `/api/on/<host>/…` and `/api/on-id/<machine_id>/…`.
export let currentHost = params.get("host") || null;
export let servingHost = null;
let registeredHosts = [];
const registeredHostListeners = new Set();
let hostWrites = null;
export let hostRevision = 0;

export function getHost() {
  return currentHost;
}

/// Bumped on every host change, so a read started for one visit of a host can
/// tell it was retired even when the operator has since come back to that host.
export function getHostRevision() {
  return hostRevision;
}

/// `{name, machine_id}` of the host serving this page, once `/api/hosts` named it.
export function getServingHost() {
  return servingHost;
}

/// The serving host first, then its host file's remotes, as `/api/hosts` lists them.
export function setRegisteredHosts(rows) {
  const hosts = Array.isArray(rows) ? rows.filter((row) => row && row.name) : [];
  const local = hosts.find((row) => row.local);
  servingHost = local ? { name: local.name, machine_id: local.machine_id } : null;
  const previous = registeredHosts;
  registeredHosts = hosts;
  for (const listener of registeredHostListeners) listener(previous, hosts);
}

export function onRegisteredHostsChange(listener) {
  registeredHostListeners.add(listener);
}

export function getRegisteredHosts() {
  return registeredHosts;
}

/// Look up an identity supplied by the server, without interpreting it as a name.
export function findRegisteredHostByMachineId(machineId, hosts = registeredHosts) {
  return machineId ? hosts.find((row) => row.machine_id === machineId) || null : null;
}

function hostNameKey(name) {
  return name.replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}

/// Match the server's selector rules: trim, fold ASCII in names, and keep IDs exact.
export function resolveRegisteredHost(selector, hosts = registeredHosts) {
  const wanted = String(selector ?? "").trim();
  const nameKey = hostNameKey(wanted);
  const byName = hosts.find((row) => hostNameKey(row.name) === nameKey);
  const byId = findRegisteredHostByMachineId(wanted, hosts);
  const ambiguous = Boolean(byName && byId && byName !== byId);
  return { host: ambiguous ? null : byName || byId || null, ambiguous };
}

/// The uniquely matched host, or null when no single host matches.
export function findRegisteredHost(selector) {
  return resolveRegisteredHost(selector).host;
}

/// Prefer the name, then a unique ID. If both collide, the name reports the conflict.
export function registeredHostToken(host) {
  if (host.local) return null;
  if (findRegisteredHost(host.name) === host) return host.name;
  return findRegisteredHost(host.machine_id) === host ? host.machine_id : host.name;
}

/// The row listed under exactly `name`. Host names are unique, so this finds
/// the host even when its name is also another host's machine ID.
export function findRegisteredHostByName(name) {
  return registeredHosts.find((row) => row.name === name) || null;
}

/// The API prefix that reaches `host`: the forward by name or, when that name
/// is also another host's machine ID, by exact machine ID. The serving host
/// answers either for itself.
export function hostApiPrefix(host) {
  return host.machine_id && resolveRegisteredHost(host.name).ambiguous
    ? `/api/on-id/${encodeURIComponent(host.machine_id)}`
    : `/api/on/${encodeURIComponent(host.name)}`;
}

/// The registered name of the selected host (the serving host's when none is
/// selected), which is what fleet rows carry. A selector that matches no single
/// host is returned as it is.
export function selectedHostName() {
  if (!currentHost) return servingHost?.name || "";
  return findRegisteredHost(currentHost)?.name || currentHost;
}

/// Stable host token for the currently selected host, used when binding
/// host-local identifiers (such as SQLite audit row IDs) into URLs and caches.
export function currentHostToken() {
  if (currentHost || !servingHost) return currentHost || "local";
  return findRegisteredHost(servingHost.name)?.local ? servingHost.name : servingHost.machine_id;
}

/// True when `selector` names the currently selected host (including serving
/// host name, `machine_id` or fallback `"local"` token).
export function isCurrentHostToken(selector) {
  const raw = String(selector ?? "").trim();
  if (!raw) return false;
  const { host, ambiguous } = resolveRegisteredHost(raw);
  if (ambiguous) return false;
  if (host) return currentHost ? host === findRegisteredHost(currentHost) : Boolean(host.local);
  return currentHost ? raw === currentHost.trim() : hostNameKey(raw) === "local";
}

/// The name the dashboard shows for the selected host.
export function hostLabel() {
  if (currentHost) return currentHost;
  return servingHost ? servingHost.name : "this host";
}

/// "dk-server-1 (serving host)" or "hostb": the selected host as every label states it.
export function hostDisplayName() {
  return currentHost ? currentHost : `${hostLabel()} (serving host)`;
}

let hostUnavailable = false;

/// Set while the selected host cannot be shown, so pollers stop asking it
/// until a refresh finds it reachable again.
export function setHostUnavailable(value) {
  hostUnavailable = !!value;
}

export function isHostUnavailable() {
  return hostUnavailable;
}

/// The serving session's authority to forward writes, `{authorized, reason}`,
/// as the selected host's connection state reported it. Null on the serving host.
export function setHostWrites(capability) {
  hostWrites = capability && typeof capability === "object" ? capability : null;
}

/// Why a write to the selected host cannot be sent, or "" when it can. The
/// forward refuses an unsafe method without the operator session; write
/// controls show this reason instead of failing on click. Independent cards
/// may supply their own host and its connection capability.
export function hostWriteRefusal(host = currentHost, writes = hostWrites) {
  if (!host || !writes || writes.authorized !== false) return "";
  return `Read-only on ${host}: ${writes.reason || "this dashboard session cannot forward writes"}`;
}

/// Switch the host every API call goes to; the serving host's own name or id
/// selects the serving host (null). A different host is a new scope: workspace
/// listeners reset panels and caches, and in-flight visits go stale. An
/// unresolved selector stays intact so the server can report its error.
export function setHost(name) {
  const named = findRegisteredHost(name);
  const next = named ? registeredHostToken(named) : name ? String(name) : null;
  if (next === currentHost) return false;
  currentHost = next;
  hostRevision += 1;
  hostWrites = null;
  hostUnavailable = false;
  unownedReplicas = [];
  workspaceRevision += 1;
  for (const listener of workspaceListeners) listener();
  return true;
}

/// Settings › Hosts registers nothing itself. The dashboard wires this to the
/// host picker's switch so a row's Show link, and Back and Forward
/// (`restoreScopeFromUrl`, with `{ fromHistory: true }`), do that same switch.
let hostSwitchHandler = null;

export function setHostSwitchHandler(handler) {
  hostSwitchHandler = typeof handler === "function" ? handler : null;
}

export function requestHostSwitch(name, options = {}) {
  if (hostSwitchHandler) hostSwitchHandler(name, options);
  else setHost(name);
}

// A path already addressed to a host, by registered name (`/api/on/<host>/`)
// or by machine ID (`/api/on-id/<machine_id>/`). Both prefixes are forwards
// the serving host answers, so neither is nested under another host.
export function isHostAddressedPath(path) {
  return path.startsWith("/api/on/") || path.startsWith("/api/on-id/");
}

// The host-file routes, `/api/hosts` and `/api/hosts/<host>/connection`,
// always describe the serving host's own host file, and the forward refuses
// them. Paths already addressed to a host are left as they are.
export function hostPath(path, host) {
  if (!host || typeof path !== "string" || !path.startsWith("/api/")) return path;
  if (isHostAddressedPath(path) || /^\/api\/hosts(?:[/?]|$)/.test(path)) return path;
  return `/api/on/${encodeURIComponent(host)}/${path.slice("/api/".length)}`;
}

/// An API path addressed to the selected host, for calls with no workspace
/// scope (host resources, the log stream).
export function withHost(path) {
  return hostPath(path, currentHost);
}

let workspaceRevision = 0;
const workspaceListeners = new Set();

export function getWorkspaceRevision() {
  return workspaceRevision;
}

// Mutations keep the host and workspace they started in across asynchronous
// admission reads, responses and refreshes. Returning to the same workspace is
// a new visit: an earlier result must not update that visit's UI or start a write.
export function captureWorkspaceVisit() {
  const workspace = currentWorkspace;
  const host = currentHost;
  const revision = workspaceRevision;
  return {
    workspace,
    host,
    revision,
    isCurrent: () => revision === workspaceRevision,
    path: (path) => hostPath(workspacePath(path, workspace), host),
  };
}

export function onWorkspaceChange(listener) {
  workspaceListeners.add(listener);
  return () => workspaceListeners.delete(listener);
}

export function setWorkspace(id) {
  const next = id || null;
  if (next) aggregateLinked = false;
  if (next === currentWorkspace) return;
  currentWorkspace = next;
  workspaceRevision += 1;
  for (const listener of workspaceListeners) listener();
}

// The names `/api/workspaces` gives each workspace id. Labels show the name the
// header picker shows; an id the list does not name yet is shown as given, and
// listeners re-render labels when the list arrives.
let workspaceNames = new Map();
const workspaceNameListeners = new Set();
// Owned rows last given to `setWorkspaceNames`, in that list's order (picker
// order, from `ownedWorkspaces`). The Tasks filter and the All workspaces drain
// select both read this catalog; the task filter does not narrow the drain select.
let workspaceCatalog = [];

export function setWorkspaceNames(workspaces) {
  const list = (Array.isArray(workspaces) ? workspaces : []).filter((workspace) => workspace && workspace.id);
  workspaceCatalog = list;
  workspaceNames = new Map(list.filter((workspace) => workspace.name).map((workspace) => [workspace.id, workspace.name]));
  workspaceOrder = new Map(list.map((workspace, index) => [workspace.id, index]));
  workspaceColorSlots = assignWorkspaceColorSlots(list.map((workspace) => workspace.id));
  for (const listener of workspaceNameListeners) listener();
}

/// Owned workspaces last published by `setWorkspaceNames`, in picker order.
export function workspaceCatalogEntries() {
  return workspaceCatalog;
}

// Where a workspace sits in the picker (picker order, alphabetical by name);
// the All workspaces task list groups each status section in this order. An
// id the list does not hold sorts after every listed one.
let workspaceOrder = new Map();

export function workspacePickerIndex(id) {
  return workspaceOrder.has(id) ? workspaceOrder.get(id) : Number.MAX_SAFE_INTEGER;
}

// One colour per workspace from the `--ws-1` … `--ws-12` palette in base.css.
// A workspace's preferred slot is a hash of its id, so it keeps its colour
// across reloads and pages. Listed workspaces are placed in id order, and one
// whose slot is taken moves to the next free slot, so two workspaces share a
// colour only once all twelve are used.
const WORKSPACE_COLOR_COUNT = 12;
let workspaceColorSlots = new Map();

function preferredWorkspaceColorSlot(id) {
  // FNV-1a: small, stable across browsers, and spreads short ids well.
  let hash = 0x811c9dc5;
  for (let i = 0; i < id.length; i += 1) {
    hash ^= id.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash % WORKSPACE_COLOR_COUNT;
}

function assignWorkspaceColorSlots(ids) {
  const slots = new Map();
  const taken = new Set();
  for (const id of [...new Set(ids)].sort()) {
    let slot = preferredWorkspaceColorSlot(id);
    if (taken.size < WORKSPACE_COLOR_COUNT) {
      while (taken.has(slot)) slot = (slot + 1) % WORKSPACE_COLOR_COUNT;
    }
    taken.add(slot);
    slots.set(id, slot);
  }
  return slots;
}

/// The palette number (1–12) a workspace's pill and picker entry are drawn in.
/// The single source both read; base.css maps `data-ws-color` to the tokens.
export function workspaceColor(id) {
  const slot = workspaceColorSlots.has(id) ? workspaceColorSlots.get(id) : preferredWorkspaceColorSlot(String(id || ""));
  return slot + 1;
}

export function onWorkspaceNamesChange(listener) {
  workspaceNameListeners.add(listener);
  return () => workspaceNameListeners.delete(listener);
}

/// The name a workspace id is shown by, or the id itself when no name is known.
export function workspaceDisplayName(id) {
  return workspaceNames.get(id) || id;
}

// Workspace ids belong to a host. Keep each host's choice separately so a
// remembered local workspace cannot become a remote host's default.
function rememberedWorkspaceKey() {
  const host = currentHost ? findRegisteredHost(currentHost) : servingHost;
  return `orbit.dashboard.workspace.${host?.machine_id || currentHost || "local"}`;
}

export function getRememberedWorkspace() {
  try {
    return window.localStorage.getItem(rememberedWorkspaceKey());
  } catch (_) {
    return null;
  }
}

export function rememberWorkspace() {
  try {
    window.localStorage.setItem(rememberedWorkspaceKey(), currentWorkspace || (selectedWorkspaces.length ? JSON.stringify(selectedWorkspaces) : ALL_WORKSPACES_TOKEN));
  } catch (_) {
    // Storage refusal only disables remembering the choice.
  }
}

export function workspacePath(path, workspace) {
  if (!workspace || /[?&]workspace=/.test(path)) return path;
  const sep = path.includes("?") ? "&" : "?";
  return `${path}${sep}workspace=${encodeURIComponent(workspace)}`;
}
