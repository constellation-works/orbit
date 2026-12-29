// Press binding: an operator dashboard takes a write only from a browser the
// operator enrolled. A ticket arrives once in the URL fragment and is traded
// for a token. The token lives in localStorage, which is separated by port
// (a loopback cookie is not), and goes out in a header with each write.
const PRESS_TOKEN_KEY = "orbit.dashboard.pressToken";
// The signature identifies a refused token without retaining the full credential.
const PRESS_REFUSED_PREFIX = "orbit.dashboard.pressRefused.";
const refusedPressTokens = new Set();
const PRESS_TICKET_PREFIX = "#press-ticket=";

// Runs before anything reads the hash, so the ticket is out of the address
// bar and the history entry before the router or a link can copy it.
function takePressTicket() {
  const hash = window.location.hash;
  if (!hash.startsWith(PRESS_TICKET_PREFIX)) return "";
  window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search);
  return hash.slice(PRESS_TICKET_PREFIX.length);
}

async function enrolPress(ticket) {
  if (!ticket) return;
  try {
    const res = await fetch("/api/session", {
      method: "POST",
      headers: { accept: "application/json", "content-type": "application/json" },
      body: JSON.stringify({ ticket }),
    });
    if (!res.ok) return;
    const { token } = await res.json();
    if (typeof token === "string" && token) window.localStorage.setItem(PRESS_TOKEN_KEY, token);
  } catch {
    /* A refused or failed trade leaves this browser as it was. */
  }
}

const pressEnrolment = enrolPress(takePressTicket());

// A token is `<16 hex digits of issue time in seconds><32 hex digits>.<64 hex
// digits>` and the server admits it for eight hours from that issue time
// (`TOKEN_LIFETIME_SECS` in `press_binding.rs`). Reading the age here keeps an
// expired or pre-upgrade token from passing as an enrolment; the server still
// decides every write.
const PRESS_TOKEN_SHAPE = /^([0-9a-f]{16})[0-9a-f]{32}\.[0-9a-f]{64}$/;
const PRESS_TOKEN_LIFETIME_MS = 8 * 60 * 60 * 1000;

// The issue time is the serving host's clock, so the age is measured on that
// clock: this browser's own may be minutes off, and a remote browser's often
// is. `hostClockOffsetMs` is the host clock minus this one, read from the
// `Date` header of the host's `/healthz`; null until read.
let hostClockOffsetMs = null;
let hostClockRead = null;

function readHostClock() {
  hostClockRead ??= fetch("/healthz", { cache: "no-store" })
    .then((res) => {
      const host = Date.parse(res.headers.get("date") ?? "");
      if (Number.isFinite(host)) hostClockOffsetMs = host - Date.now();
    })
    .catch(() => {
      /* The clock stays unread; the server judges the token. */
    })
    .finally(() => {
      if (hostClockOffsetMs === null) hostClockRead = null;
    });
  return hostClockRead;
}

function pressTokenLive(token) {
  const issued = Number.parseInt(PRESS_TOKEN_SHAPE.exec(token || "")?.[1] ?? "", 16);
  if (!Number.isSafeInteger(issued)) return false;
  // Without the host's clock the age is unknown, and a wrong guess would
  // withhold a token the host still admits: let the server judge. A token
  // dated after the host's clock is the same case.
  if (hostClockOffsetMs === null) return true;
  return Date.now() + hostClockOffsetMs - issued * 1000 < PRESS_TOKEN_LIFETIME_MS;
}

function storedPressToken() {
  try {
    return window.localStorage.getItem(PRESS_TOKEN_KEY) || "";
  } catch {
    return "";
  }
}

function livePressToken() {
  const token = storedPressToken();
  if (!pressTokenLive(token) || refusedPressTokens.has(token)) return "";
  try {
    return window.localStorage.getItem(PRESS_REFUSED_PREFIX + token.slice(-64)) ? "" : token;
  } catch {
    return "";
  }
}

/// Whether this browser holds a press token the server can still admit. Wait
/// on `pressHeaders()` first to count a trade still in flight and to read the
/// host's clock.
export function pressEnrolled() {
  return Boolean(livePressToken());
}

/// The header carrying this browser's press token, for a write. Waits for a
/// trade in flight; empty when the browser is not enrolled or the token has
/// expired.
export async function pressHeaders() {
  await pressEnrolment;
  if (hostClockOffsetMs === null && storedPressToken()) await readHostClock();
  const token = livePressToken();
  return token ? { "x-orbit-press-token": token } : {};
}

/// Mark only the sent token as refused on a `press_token_required` response.
/// Leave the shared current token in place so a new enrolment in another tab
/// survives. A `press_verification_unavailable` response leaves enrolment intact.
export function pressRefused(sent) {
  const token = sent?.["x-orbit-press-token"];
  if (!token) return;
  refusedPressTokens.add(token);
  try {
    window.localStorage.setItem(PRESS_REFUSED_PREFIX + token.slice(-64), "1");
  } catch {
    /* Keep the refusal in this tab if storage cannot record it. */
  }
}

const params = new URLSearchParams(window.location.search);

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
let currentWorkspace = initialScope.workspace;
// Narrowing for the All workspaces task list. Empty means every workspace.
// A concrete board does not clear this, so returning to All restores it.
let selectedWorkspaces = initialScope.filter;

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
let currentHost = params.get("host") || null;
let servingHost = null;
let registeredHosts = [];
const registeredHostListeners = new Set();
let hostWrites = null;
let hostRevision = 0;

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

/// The registered row a name or `machine_id` names, as the server resolves
/// `:host` (names case-insensitively), or null.
export function findRegisteredHost(selector) {
  if (!selector) return null;
  const wanted = String(selector);
  return registeredHosts.find((row) => row.machine_id === wanted || row.name.toLowerCase() === wanted.toLowerCase()) || null;
}

/// Stable host token for the currently selected host, used when binding
/// host-local identifiers (such as SQLite audit row IDs) into URLs and caches.
export function currentHostToken() {
  return currentHost || (servingHost ? servingHost.name : "local");
}

function normalizedHostScope(selector) {
  if (!selector) return null;
  const raw = String(selector).trim();
  if (!raw || raw.toLowerCase() === "local") return null;
  const named = findRegisteredHost(raw);
  if (named) return named.local ? null : named.name.toLowerCase();
  if (servingHost && (raw === servingHost.machine_id || raw.toLowerCase() === servingHost.name.toLowerCase())) {
    return null;
  }
  return raw.toLowerCase();
}

/// True when `selector` names the currently selected host (including serving
/// host name, `machine_id` or fallback `"local"` token).
export function isCurrentHostToken(selector) {
  if (selector == null || String(selector).trim() === "") return false;
  return normalizedHostScope(selector) === normalizedHostScope(currentHost);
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
/// unregistered name is kept, so the forward's `unknown_host` is what shows.
export function setHost(name) {
  const named = findRegisteredHost(name);
  const next = !name || (named && named.local) ? null : named ? named.name : String(name);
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
function isHostAddressedPath(path) {
  return path.startsWith("/api/on/") || path.startsWith("/api/on-id/");
}

// The host-file routes, `/api/hosts` and `/api/hosts/<host>/connection`,
// always describe the serving host's own host file, and the forward refuses
// them. Paths already addressed to a host are left as they are.
function hostPath(path, host) {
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
  const host = findRegisteredHost(currentHost) || servingHost;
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

let currentWindow = windowFromLocation();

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
function addressScopeKey() {
  const query = new URLSearchParams(window.location.search);
  return `${query.get("host")}|${query.get("workspace")}|${query.getAll("workspaces").join(",")}|${query.get("window")}`;
}

let addressScope = addressScopeKey();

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

// Inline text shown in place of a per-workspace panel's body while the aggregate
// view is active, instead of erroring or holding stale content.
export const AGGREGATE_PANEL_PLACEHOLDER = "Select a workspace to view this panel";

export function renderPanelPlaceholder(bodyId) {
  const body = document.getElementById(bodyId);
  if (!body) return;
  panelRequests.delete(bodyId);
  body.setAttribute("aria-busy", "false");
  const note = el("div", { class: "panel-placeholder", text: AGGREGATE_PANEL_PLACEHOLDER });
  note.dataset.key = "aggregate-placeholder";
  note.dataset.hash = "aggregate-placeholder";
  syncNodes(body, [note]);
}

// One state per rendered panel. Revision plus request identity rejects A→B→A
// responses and overlapping refreshes, even when their URLs happen to match.
const panelRequests = new Map();

// A message area lists its notices newest first: the slot that last took new
// text moves to the top through its flex order, so its live region stays put.
let messageSlotOrder = 0;
export function raiseMessageSlot(node) {
  if (node && node.style) node.style.order = String(-(++messageSlotOrder));
}

/// What a failed read says next, where the page reads again by itself.
export const READ_RETRIES = "Trying again automatically.";

/// A past time: the clock today, the date with it before that.
export function readTime(value) {
  const text = formatDateTime(value);
  const today = formatDateTime(new Date().toISOString());
  return text.slice(0, 10) === today.slice(0, 10) ? text.slice(11) : text;
}

/// Why a read failed, in the words every page uses.
export function readFailureCause(error) {
  if (error?.routeMissing) return "This host's Orbit does not offer this view yet.";
  if (error?.networkFailure) return "Orbit cannot be reached.";
  return `The read failed: ${String(error?.message || error).replace(/[.\s]+$/, "")}.`;
}

/// A failed read, said one way everywhere: why, how old what is on screen is
/// (`readAt`, when something is), and the way out on this page. A route the
/// host lacks cannot be retried, so it names the upgrade.
export function readFailureWords(error, { readAt = 0, next = READ_RETRIES } = {}) {
  const cause = readFailureCause(error);
  if (error?.routeMissing) return `${cause} Upgrade it to see this view.`;
  const age = readAt ? ` Showing what was read at ${readTime(readAt)}.` : "";
  return `${cause}${age} ${error?.remedy || next}`;
}

/// A write that got no answer, said one way everywhere. It may have arrived,
/// so it is neither refused nor failed; `advice` is what to do on this page.
export function writeUnknownWords(advice = "Look before you press again.") {
  return ["Orbit could not be reached. It is not known whether this arrived.", advice].filter(Boolean).join(" ");
}

/// On a phone a press's words can land outside the screen: above a scrolled
/// task, or under the bar. Watch for them to be drawn and bring them in; nothing
/// moves when they already show, or above 760px.
export function revealWords(words) {
  if (!words || !window.matchMedia("(max-width: 760px)").matches) return;
  const drawn = new Set();
  const observer = new MutationObserver((changes) => {
    for (const change of changes) {
      for (const node of change.type === "childList" ? change.addedNodes : [change.target]) drawn.add(node);
    }
    requestAnimationFrame(reveal);
  });
  const stop = () => { observer.disconnect(); clearTimeout(expiry); };
  const reveal = () => {
    for (const node of drawn) {
      if (!node.isConnected || !node.textContent.includes(words)) continue;
      // The deepest element that holds the words.
      let target = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
      for (let child = target; child; child = [...target.children].find((inner) => inner.textContent.includes(words))) target = child;
      const box = target.getBoundingClientRect();
      if (!box.height) continue;
      stop();
      const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      if (box.top < 0 || box.bottom > window.innerHeight || !target.contains(hit)) {
        target.scrollIntoView({ block: "center", inline: "nearest" });
      }
      return;
    }
  };
  const expiry = setTimeout(stop, 3000);
  observer.observe(document.body, { childList: true, characterData: true, subtree: true });
}

/// The words of a write that did not go through, brought into view once drawn.
function revealFailure(error) {
  revealWords(error.unconfirmed ? "It is not known whether this arrived" : error.message);
}

/// A failed write as a view shows it: `words` is what the view says of an
/// answer the server gave.
export function writeFailureText(error, words) {
  return error?.unconfirmed ? error.message : words;
}

/// A refused press, with the server's code where it gave one.
export function refusalText(error) {
  const message = error && error.message ? error.message : String(error);
  return writeFailureText(error, error && error.code ? `Refused (${error.code}): ${message}` : `Refused: ${message}`);
}

const reconnectListeners = [];
let awaitingReconnect = false;

/// Called once Orbit answers again after a write got no answer, so a view can
/// read what did arrive. Nothing is sent again.
export function onReconnect(listener) {
  reconnectListeners.push(listener);
}

function awaitReconnect() {
  if (awaitingReconnect) return;
  awaitingReconnect = true;
  const probe = () => fetch("/healthz", { cache: "no-store" }).then((response) => {
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    awaitingReconnect = false;
    for (const listener of reconnectListeners) listener();
  }).catch(() => setTimeout(probe, 3000));
  setTimeout(probe, 1000);
}

/// Mark a write whose `fetch` got no answer (a `TypeError`): it takes the common
/// words, and the views read again once Orbit is back.
export function noteLostWrite(error) {
  if (!(error instanceof TypeError)) return;
  error.networkFailure = true;
  error.unconfirmed = true;
  error.message = writeUnknownWords();
  awaitReconnect();
}

function writeReadFailure(note, error, options) {
  note.replaceChildren(el("span", { class: "read-failure-words", text: readFailureWords(error, options) }));
  note.dataset.cause = readFailureCause(error);
  sayReadFailuresOnce();
}

/// A failure note for a view that draws its own body.
export function readFailureNote(error, options) {
  const note = el("div", { class: "panel-placeholder action-error" });
  note.dataset.panelStatus = "true";
  note.setAttribute("role", "status");
  writeReadFailure(note, error, options);
  return note;
}

/// The note above `body` for a view outside `requestPanel`; no `error` removes it.
export function setReadFailure(body, error, options) {
  if (!body) return;
  const held = body.previousElementSibling?.dataset?.panelStatus ? body.previousElementSibling : null;
  if (error) {
    if (held) writeReadFailure(held, error, options);
    else body.before(readFailureNote(error, options));
  } else if (held) {
    held.remove();
    sayReadFailuresOnce();
  }
}

// A page says one failed read once: of the notes on screen that give the same
// cause, the first keeps the words. A callout that names a cause with
// `data-cause` (such as Settings's readback callout with Retry) counts as
// stating that cause without being hidden itself. Ask again whenever a note
// goes, and once other notes come on screen.
let sayingOnce = false;
export function sayReadFailuresOnce() {
  if (sayingOnce) return;
  sayingOnce = true;
  queueMicrotask(() => {
    sayingOnce = false;
    const said = new Set();
    for (const note of document.querySelectorAll("[data-panel-status], [data-cause]")) {
      note.classList.remove("said-elsewhere");
      if (!note.dataset.cause || !note.getClientRects().length) continue;
      if (said.has(note.dataset.cause)) {
        if (note.dataset.panelStatus) note.classList.add("said-elsewhere");
      } else {
        said.add(note.dataset.cause);
      }
    }
  });
}
// A panel whose body names a message area (`data-messages`, the Tasks list)
// keeps its status note there, so a load error never moves its rows.
function panelStatusHost(body) {
  const id = body.dataset ? body.dataset.messages : null;
  return (id && document.getElementById(id)) || body;
}

function panelMessage(bodyId, state) {
  const body = document.getElementById(bodyId);
  if (!body) return;
  // A poll's re-read of a panel that already shows data is quiet: the panel
  // keeps reading as settled, so a tick that changes nothing writes nothing.
  const busy = state.pending && !(state.loaded && state.poll) ? "true" : "false";
  if (body.getAttribute("aria-busy") !== busy) body.setAttribute("aria-busy", busy);
  const host = panelStatusHost(body);
  let note = Array.from(host.children).find(node => node.dataset.panelStatus);
  if (!note) {
    note = el("div", { class: "panel-placeholder" });
    note.dataset.panelStatus = "true";
    note.setAttribute("role", "status");
    note.setAttribute("aria-live", "polite");
    host.insertBefore(note, host.children[0] || null);
  }
  const previousText = note.textContent;
  // Only a cold load and an error need to take up room in the panel. "Updated"
  // and "Refreshing" stay in the live region for assistive tech but are not
  // painted, so a 30s poll never shifts the rows under the reader. A message
  // area (`host !== body`) paints only errors: a refresh, page change or first
  // load writes its loading note to the live region and nothing above the dock.
  const quiet = !state.error && (state.loaded || !state.pending || host !== body);
  note.className = state.error
    ? "panel-placeholder action-error"
    : quiet ? "panel-placeholder quiet" : "panel-placeholder";
  if (state.error) {
    writeReadFailure(note, state.error, { readAt: state.loaded ? state.readAt : 0 });
    // A panel with nothing to show still says why it is empty when another
    // note has the cause (STD-07 R22).
    note.classList.toggle("unread", !state.loaded);
  } else {
    if (note.dataset.cause) {
      delete note.dataset.cause;
      sayReadFailuresOnce();
    }
    if (state.pending) note.textContent = state.loaded ? "Refreshing… showing previous data." : "Loading…";
    else note.textContent = state.settledText || "Updated.";
  }
  if (host !== body && !quiet && note.textContent !== previousText) raiseMessageSlot(note);
  for (const listener of panelStatusListeners) listener(bodyId);
}

// Told after a panel's status changes, for a view that says its failure too.
const panelStatusListeners = new Set();
export function onPanelStatus(listener) {
  panelStatusListeners.add(listener);
}

/// The failure of a panel's last settled read, with the time of what it shows.
export function panelFailure(bodyId) {
  const state = panelRequests.get(bodyId);
  return state?.failure ? { error: state.failure, readAt: state.loaded ? state.readAt : 0 } : null;
}

export function panelCanRender(bodyId) {
  const state = panelRequests.get(bodyId);
  return !state || state.loaded;
}

export function teardownNode(node) {
  if (!node) return;
  if (typeof node.teardown === "function") {
    node.teardown();
  }
  if (typeof node.cleanup === "function") {
    node.cleanup();
  }
  if (typeof node.disconnectOutline === "function") {
    node.disconnectOutline();
  }
  if (node.children) {
    for (const child of node.children) {
      teardownNode(child);
    }
  }
}

export function resetPanel(bodyId, countId) {
  const state = { loaded: false, pending: true, countId };
  panelRequests.set(bodyId, state);
  const body = document.getElementById(bodyId);
  if (body) {
    teardownNode(body);
    body.textContent = "";
  }
  const count = document.getElementById(countId);
  if (count) count.textContent = "—";
  panelMessage(bodyId, state);
  sayReadFailuresOnce();
}

onWorkspaceChange(() => {
  for (const [bodyId, state] of panelRequests) resetPanel(bodyId, state.countId);
});

// Set while the visible tab's poll starts its panel requests (runPanelPoll).
let pollingPanels = false;

/// Start a refresh's panel requests; `poll` marks them as the background tick.
export function runPanelPoll(poll, start) {
  const previous = pollingPanels;
  pollingPanels = Boolean(poll);
  try {
    return start();
  } finally {
    pollingPanels = previous;
  }
}

/// True while a background poll tick starts its panel requests, so a panel can
/// skip a read that a refresh would make but a tick should not repeat.
export function isPanelPoll() {
  return pollingPanels;
}

// `settledNote(payload)`, when given, is the text the panel status note shows
// once this request settles, in place of "Updated."; it must not throw.
export async function requestPanel(bodyId, scope, request, render, countId, settledNote = null) {
  const revision = getWorkspaceRevision();
  const previous = panelRequests.get(bodyId);
  if (!previous || previous.scope !== scope) resetPanel(bodyId, countId);
  const state = { ...panelRequests.get(bodyId), scope, pending: true, error: null, poll: pollingPanels };
  panelRequests.set(bodyId, state);
  panelMessage(bodyId, state);
  const current = () => revision === getWorkspaceRevision() && panelRequests.get(bodyId) === state;
  try {
    const payload = await request();
    if (!current()) return;
    const { loaded } = state;
    state.loaded = true;
    state.pending = false;
    state.settledText = settledNote ? settledNote(payload) : null;
    // Kept through a re-read in flight; only an answer clears it.
    delete state.failure;
    try {
      render(payload);
    } catch (error) {
      // Set before the render for its local redraws; a throw loads nothing.
      state.loaded = loaded;
      throw error;
    }
    state.readAt = Date.now();
  } catch (error) {
    if (!current()) return;
    state.error = error;
    state.failure = error;
    throw error;
  } finally {
    if (current()) {
      state.pending = false;
      panelMessage(bodyId, state);
    }
  }
}

/// For a render that kept nothing from the panel's earlier read, so that a
/// failure does not name that read's time.
export function forgetPanelReadTime(bodyId) {
  const state = panelRequests.get(bodyId);
  if (state) state.readAt = 0;
}

// Update a retained panel's settled status without hiding pending/error notices.
export function updatePanelSettledNote(bodyId, text) {
  const state = panelRequests.get(bodyId);
  if (!state || !state.loaded || state.settledText === text) return;
  state.settledText = text;
  panelMessage(bodyId, state);
}

// Append the selected workspace to an API path, unless one is already present
// (aggregate endpoints like /api/tasks/all are called with no workspace set),
// and address it to the selected host. Every request, link and stream scopes
// itself here or through `withHost`.
export function withWorkspace(path) {
  return hostPath(workspacePath(path, currentWorkspace), currentHost);
}

function workspacePath(path, workspace) {
  if (!workspace || /[?&]workspace=/.test(path)) return path;
  const sep = path.includes("?") ? "&" : "?";
  return `${path}${sep}workspace=${encodeURIComponent(workspace)}`;
}

// The host a run link names when none is given: the selected host, an explicit
// serving-host marker, or the serving host by name. The marker remains
// available when a failed host listing clears `servingHost`, so a remembered
// remote cannot capture the link.
function selectedRunHost() {
  if (currentHost) return currentHost;
  const query = new URLSearchParams(window.location.search);
  if (query.has("host") && query.get("host") === "") return "";
  return servingHost ? servingHost.name : "";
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

/// A host row's address scope: its name, or the empty serving-host marker for
/// the serving host, whose mutable name is not an address.
export function hostScope(row) {
  return row?.local ? "" : row?.name || null;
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
  addressScope = key;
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
    aggregateLinked = true;
    setSelectedWorkspaces(listed);
    setWorkspace(null);
  } else if (listed.length === 1) {
    setSelectedWorkspaces([]);
    setWorkspace(listed[0]);
  } else if (linked === ALL_WORKSPACES_TOKEN) {
    setSelectedWorkspaces([]);
    aggregateLinked = true;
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
  addressScope = addressScopeKey();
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

export function el(tag, opts = {}, children = []) {
  const node = document.createElement(tag);
  if (opts.id) node.id = opts.id;
  if (opts.class) node.className = opts.class;
  if (opts.text != null) node.textContent = opts.text;
  // STD-07 R41: a button shows no native tooltip. A title given for one
  // becomes its accessible description instead, unless it only repeats the
  // button's label or accessible name.
  if (opts.title != null) {
    if (tag === "button") {
      if (opts["aria-description"] == null && opts.title !== opts.text && opts.title !== opts["aria-label"]) {
        node.setAttribute("aria-description", String(opts.title));
      }
    } else {
      node.title = opts.title;
    }
  }
  if (opts.style) Object.assign(node.style, opts.style);
  for (const [name, value] of Object.entries(opts)) {
    if (
      value != null &&
      name !== "id" &&
      name !== "class" &&
      name !== "text" &&
      name !== "title" &&
      name !== "style"
    ) {
      node.setAttribute(name, String(value));
    }
  }
  // `append` inserts a string child as a text node, never as markup.
  for (const child of children) {
    if (child != null) node.append(child);
  }
  return node;
}

// STD-07 R44: a dialog, panel, drawer, popover or floating bar that Esc closes
// labels that control "esc". The visible word stays lowercase. `name` is the
// accessible name and says what the control closes, for example
// "Close task details (Esc)". There is no title and no hover bubble (R41).
// Width follows the word (R42); the stylesheet matches the height of the
// header buttons beside it.
export function labelEscClose(button, name, { description = null } = {}) {
  button.type = "button";
  button.textContent = "esc";
  button.classList.add("esc-close");
  button.setAttribute("aria-label", name);
  button.removeAttribute("title");
  if (description) button.setAttribute("aria-description", description);
  else button.removeAttribute("aria-description");
  return button;
}

export function escCloseButton(name, { className = "", description = null, onClick = null } = {}) {
  const button = el("button", {
    type: "button",
    class: className ? `esc-close ${className}` : "esc-close",
  });
  labelEscClose(button, name, { description });
  if (onClick) button.addEventListener("click", onClick);
  return button;
}

// STD-07 R41: a count badge inside a tab button carries its detail in the
// button's accessible description, never in a native tooltip on the badge.
// Several badges in one button join their details.
export function setBadgeDescription(node, text) {
  if (!node) return;
  node.removeAttribute("title");
  if (text) node.dataset.badgeDescription = text;
  else delete node.dataset.badgeDescription;
  const host = node.closest ? node.closest("button, a") : null;
  if (!host) return;
  const parts = [...host.querySelectorAll("[data-badge-description]")]
    .map((badge) => badge.dataset.badgeDescription).filter(Boolean);
  if (parts.length) host.setAttribute("aria-description", parts.join(" · "));
  else host.removeAttribute("aria-description");
}

// Keep the compact reading ready for the phone bar and the full wording in the
// accessible name and on the labelled rail. Drain also reveals the full
// wording in the phone bar whenever its slot has room.
export function setRailCountText(node, full, compact) {
  node.replaceChildren(
    el("span", { class: "rail-count-full", text: full }),
    el("span", { class: "rail-count-compact", text: compact, "aria-hidden": "true" }),
  );
}

// A focusable "i" that shows an explanation on hover or keyboard focus, so a
// fact reads as a short value and its caveat is one gesture away. The text
// stays in the DOM (visually hidden until shown), so a screen reader reads it
// in place. The bubble spans the value column of the nearest positioned row;
// a row sets `--hint-left` to its label width. `id` names the text, so a
// control can point aria-describedby at it. `label` grants an explicit
// accessible name (`role="note"` + `aria-label`) linked to `id` when set.
export function infoHint(text, { id = null, label = null } = {}) {
  const note = el("span", { class: "info-hint-text", text });
  if (id) note.id = id;
  const attrs = { class: "info-hint" };
  if (label) {
    attrs.role = "note";
    attrs["aria-label"] = label;
    if (id) attrs["aria-describedby"] = id;
  }
  const hint = el("span", attrs, [note]);
  hint.tabIndex = 0;
  return hint;
}

// An infoHint whose bubble is fixed to the viewport, so no scroll box clips it:
// a 44px target that also opens on tap, even in a browser that does not focus
// a tapped span, and closes on Escape. Lines in `text` stay separate lines.
// The bubble flips above the icon when it would run off the bottom. The
// stylesheet shows it on hover and focus; this only says where it goes. A
// supplied trigger keeps its own appearance and link navigation, if any.
// preserveAction leaves button activation and dialog Escape handling untouched.
let pinnedHintFollowsScroll = false;

function placePinnedInfoHint(hint) {
  if (!pinnedHintFollowsScroll) {
    pinnedHintFollowsScroll = true;
    document.addEventListener("scroll", () => {
      const open = document.querySelector(".info-hint-pinned:hover, .info-hint-pinned:focus-within");
      if (open) placePinnedInfoHint(open);
    }, { capture: true, passive: true });
  }
  const bubble = hint.querySelector(".info-hint-text");
  if (!bubble) return;
  const gutter = 12;
  const width = Math.min(320, window.innerWidth - gutter * 2);
  const icon = hint.getBoundingClientRect();
  hint.style.setProperty("--hint-tip-width", `${width}px`);
  const bubbleWidth = bubble.getBoundingClientRect().width;
  const left = Math.max(gutter, Math.min(icon.left + icon.width / 2 - bubbleWidth / 2, window.innerWidth - bubbleWidth - gutter));
  hint.style.setProperty("--hint-tip-left", `${left}px`);
  const height = bubble.getBoundingClientRect().height;
  const inset = hint.classList.contains("info-hint") ? 10 : -4;
  const below = icon.bottom - inset;
  const top = below + height + gutter > window.innerHeight ? Math.max(gutter, icon.top + inset - height) : below;
  hint.style.setProperty("--hint-tip-top", `${top}px`);
}

const COVERAGE_REASONS = {
  no_tool_name: "with no tool name",
  diagnostic_surface: "from failure-only diagnostic surfaces",
  denied: "denied",
  not_callable: "from tools with no callable calls",
  no_unexpected_failure: "from tools with no unexpected failure",
  no_success: "from tools with no successful call",
  below_minimum_calls: "from tools with under 5 comparable calls",
  other_outcome: "denied or failed as expected",
  not_scanned: "not read by the capped incident scan",
  tool_not_scanned: "from tools with failed or denied events the capped incident scan did not read",
  no_path: "naming no path",
  no_run: "without a run",
  large_footprint: "over the file cap",
  single_path: "naming one path",
  no_recorded_landing: "with no recorded landing",
  bulk_change: "over the file cap",
  path_not_changed: "that did not change this file",
  changed_alone: "that changed only this file",
  row_limit: "past the row limit",
  below_support: "below minimum support",
  nothing_to_rank: "with nothing to rank",
  no_failure: "with no failure or denial",
};

function coverageReasons(counts) {
  return Object.entries(counts || {})
    .filter(([, value]) => Number(value) > 0)
    .map(([reason, value]) => `${Number(value).toLocaleString("en-US")} ${COVERAGE_REASONS[reason] || reason.replaceAll("_", " ")}`)
    .join(", ");
}

// What a grouped figure covers, from the API's coverage record: the records
// counted of the population, the ones left out by reason, the groups not
// listed, and whether groups share records. Empty without a coverage record.
export function figureCoverageText(coverage, groupNoun = "groups") {
  if (!coverage || coverage.population == null) return "";
  const number = (value) => (Number(value) || 0).toLocaleString("en-US");
  const unit = String(coverage.unit || "record").replaceAll("_", " ");
  const parts = [`Covers ${number(coverage.counted)} of ${number(coverage.population)} ${unit}s.`];
  const excluded = coverageReasons(coverage.excluded);
  if (excluded) parts.push(`Left out: ${excluded}.`);
  const omitted = coverageReasons(coverage.groups_omitted);
  if (omitted) parts.push(`${number(coverage.groups)} ${groupNoun} found; not listed: ${omitted}.`);
  if (coverage.groups_overlap) parts.push(`One ${unit} can count under several ${groupNoun}, so they do not add up to a total.`);
  return parts.join(" ");
}

// Groups that qualify for a ranking but fall past its row limit.
export function groupsPastLimit(coverage) {
  return Number(coverage?.groups_omitted?.row_limit) || 0;
}

export function pinnedInfoHint(text, { trigger = null, preserveAction = false, id = null, label = null } = {}) {
  // STD-07 R41: a button trigger gets no bubble; the text is its accessible
  // description. Non-button triggers (links, truncated labels) keep theirs.
  if (trigger && (trigger.tagName === "BUTTON" || trigger.getAttribute?.("role") === "button")) {
    if (text && !trigger.getAttribute("aria-description")) trigger.setAttribute("aria-description", text);
    return trigger;
  }
  const hint = trigger || infoHint(text, { id, label });
  if (trigger) hint.appendChild(el("span", { class: "info-hint-text", text }));
  hint.classList.add("pinned-hint-trigger");
  hint.classList.add("info-hint-pinned");
  const place = () => placePinnedInfoHint(hint);
  hint.addEventListener("mouseenter", place);
  hint.addEventListener("focus", place);
  hint.addEventListener("pinned-hint-refresh", place);
  if (!preserveAction) hint.addEventListener("click", (event) => {
    if (event.target.closest(".info-hint-text")) {
      event.stopPropagation();
      return;
    }
    if (hint.tagName !== "A") event.preventDefault();
    event.stopPropagation();
    hint.focus();
    place();
  });
  if (!preserveAction) hint.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      document.activeElement?.blur();
    }
  });
  return hint;
}

// ORB-11658: expanding a row is the dashboard's primary interaction, so it has
// to be operable without a mouse. For a row that holds no controls of its own,
// the row itself carries the button semantics — wrapping the cells in a real
// <button> would break the CSS grid every row type lays out in — so this is the
// one place that grants the tab stop, the ARIA role and state, and the
// Enter/Space binding, and it binds `click` from the same handler so pointer
// and keyboard can never drift apart. A row that holds selects or buttons uses
// `makeRowDisclosure` instead: a button cannot contain other controls.
//
// `expanded` is omitted for rows that navigate instead of disclosing; those get
// button semantics with no expansion state. `controls` names the detail node
// when the row renders one with a stable id. `description` sets
// `aria-description` when the row's label does not state its full effect.
export function makeToggleRow(node, { expanded, onToggle, controls, description } = {}) {
  node.tabIndex = 0;
  node.setAttribute("role", "button");
  if (expanded != null) node.setAttribute("aria-expanded", String(!!expanded));
  if (controls) node.setAttribute("aria-controls", controls);
  if (description) node.setAttribute("aria-description", description);
  node.addEventListener("click", onToggle);
  node.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    // Key events target whatever holds focus. A nested select or button is its
    // own tab stop and owns its keys; only the row's own activation belongs to
    // the row, so a bubbled key press must not toggle it.
    if (event.target !== node) return;
    event.preventDefault();
    onToggle(event);
  });
  return node;
}

// ORB-14495: a row that holds controls (copy-id, selects, actions) cannot itself
// be a button — a screen reader announces one button whose children are
// controls. One cell becomes the real <button> that discloses or opens the row;
// the row stays a plain pointer target so a click anywhere outside its controls
// still toggles. The button's own Enter/Space click bubbles to that same
// listener, so pointer and keyboard share one handler. Nested controls stop
// their clicks from reaching the row themselves.
//
// `expanded`, `controls` and `current` map to aria-expanded, aria-controls and
// aria-current; each is omitted when null.
export function makeDisclosure(host, button, { expanded, controls, current, onToggle } = {}) {
  button.type = "button";
  button.classList.add("disclosure");
  if (expanded != null) button.setAttribute("aria-expanded", String(!!expanded));
  if (controls) button.setAttribute("aria-controls", controls);
  if (current) button.setAttribute("aria-current", "true");
  host.addEventListener("click", onToggle);
  return host;
}

/// `makeDisclosure` for a row in a list that `enableRovingRows` manages: the row
/// and its button are marked so the list can move focus between rows.
export function makeRowDisclosure(row, button, opts = {}) {
  row.dataset.rovingRow = "";
  button.dataset.rowFocus = "";
  return makeDisclosure(row, button, opts);
}

// ORB-14495: a list of rows is one Tab stop. Only the current row's controls
// (its disclosure button first among them, then its selects and actions) are
// in the tab order; Up/Down/Home/End move between rows' disclosure buttons.
// The current row is the one that last held focus, remembered by its keyed
// identity so it survives the rebuild a refresh does, which is also what lets
// `captureFocus` hand focus back to a rebuilt disclosure.
const ROW_CONTROLS = "button, select, input, textarea, a[href]";
const rovingLists = new WeakMap();

function rowIdentity(row) {
  for (let node = row; node; node = node.parentNode) {
    if (node.dataset && node.dataset.key) return node.dataset.key;
  }
  return null;
}

function syncRovingRows(container) {
  const state = rovingLists.get(container);
  if (!state || typeof container.querySelectorAll !== "function") return;
  const rows = Array.from(container.querySelectorAll("[data-roving-row]"));
  const current = rows.find((row) => state.key !== null && rowIdentity(row) === state.key) || rows[0];
  for (const row of rows) {
    const tabIndex = row === current ? 0 : -1;
    for (const control of row.querySelectorAll(ROW_CONTROLS)) {
      if (control.tabIndex !== tabIndex) control.tabIndex = tabIndex;
    }
  }
}

//
// `letterKeys` adds j/k as Down/Up; `onMove(button)` runs after a key moved
// focus to another row's button. Options apply from the first registration.
export function enableRovingRows(container, { letterKeys = false, onMove = null } = {}) {
  if (!container || rovingLists.has(container)) return;
  rovingLists.set(container, { key: null });
  container.addEventListener("focusin", (event) => {
    const row = event.target && event.target.closest ? event.target.closest("[data-roving-row]") : null;
    if (!row || !container.contains(row)) return;
    const key = rowIdentity(row);
    const state = rovingLists.get(container);
    if (state.key === key) return;
    state.key = key;
    syncRovingRows(container);
  });
  container.addEventListener("keydown", (event) => {
    const from = event.target;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (!from || !from.matches || !from.matches("[data-row-focus]")) return;
    const buttons = Array.from(container.querySelectorAll("[data-row-focus]"))
      .filter((button) => button.getClientRects().length > 0);
    const at = buttons.indexOf(from);
    const key = letterKeys && event.key === "j" ? "ArrowDown" : letterKeys && event.key === "k" ? "ArrowUp" : event.key;
    let next;
    if (key === "ArrowDown") next = buttons[at + 1];
    else if (key === "ArrowUp") next = buttons[at - 1];
    else if (key === "Home") next = buttons[0];
    else if (key === "End") next = buttons[buttons.length - 1];
    else return;
    event.preventDefault();
    if (!next) return;
    next.focus();
    if (onMove) onMove(next);
  });
}

// ORB-11655: a panel refresh rebuilds its nodes every 30 s, but disclosure is
// operator state, not payload state — a <details> the operator opened has to
// come back open. Keyed in one store so every rebuilt panel restores the same
// way; `key` must identify the disclosure across renders, not the node.
const expandedDetails = new Set();

export function detailsPanel(key, opts = {}) {
  const panel = el("details", opts);
  panel.open = expandedDetails.has(key);
  panel.addEventListener("toggle", () => {
    if (panel.open) expandedDetails.add(key);
    else expandedDetails.delete(key);
  });
  return panel;
}

export function normalizeTaskStatus(status) {
  return String(status || "unknown").replaceAll("_", "-");
}

// Host and provider resource verdicts use the same marker palette.
export function resourcePillTone(severity) {
  return { critical: "danger", elevated: "warning", ok: "success", stale: "unknown", off: "unknown" }[severity];
}

export function statusPill(status) {
  status = normalizeTaskStatus(status);
  const pill = el("span", { class: "pill", text: status });
  pill.dataset.status = status;
  return pill;
}

export function auditActorLabel(role) {
  return role === "unverified" ? "Unconfirmed caller" : role || "-";
}

// The five failure classes as Health › Incidents names its tiles. Shared, so the
// Analytics failure-categories card and the tiles cannot disagree on a name.
export const INCIDENT_CLASS_TITLES = {
  unexpected: "Unexpected failures",
  expected: "Expected refusals",
  denied: "Policy denials",
  diagnostic: "Lifecycle diagnostics",
  deferred: "Deferred, not failed",
};

export function incidentClassLabel(key, label) {
  return key === "expected" ? "Expected refusal" : label || key || "failure";
}

export function stateCell(state) {
  const node = el("span", { class: "pill", text: state });
  node.dataset.state = state;
  return node;
}

// The async clipboard API exists only in secure contexts (HTTPS or localhost),
// and rejects when the page is not focused. A dashboard served over plain HTTP
// on a LAN address has neither, so fall back to the legacy selection copy.
function legacyCopy(text) {
  if (typeof document.execCommand !== "function") return false;
  const scratch = document.createElement("textarea");
  scratch.value = text;
  scratch.setAttribute("readonly", "");
  scratch.style.position = "fixed";
  scratch.style.opacity = "0";
  const previous = document.activeElement;
  document.body.appendChild(scratch);
  scratch.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch (_) {
    copied = false;
  }
  scratch.remove();
  if (previous && typeof previous.focus === "function") previous.focus();
  return copied;
}

/// Puts `text` on the clipboard. Resolves true only when the browser accepted
/// it, so a caller never reports a copy that did not happen.
export async function copyText(text) {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (_) {
    // Fall through to the legacy path.
  }
  return legacyCopy(text);
}

const COPY_FEEDBACK_MS = 1000;

/// Copies `text` and shows the outcome on `node` for a moment: "copied!" only
/// when the clipboard took it, "copy failed" otherwise. The node's own text is
/// remembered once, so clicking again mid-flash cannot leave the feedback
/// word behind as the node's permanent label.
export async function copyWithFeedback(node, text) {
  if (node.dataset.copyLabel === undefined) node.dataset.copyLabel = node.textContent;
  const copied = await copyText(text);
  node.textContent = copied ? "copied!" : "copy failed";
  node.style.color = copied ? "var(--state-success)" : "var(--state-error)";
  clearTimeout(node.copyFeedbackTimer);
  node.copyFeedbackTimer = setTimeout(() => {
    node.textContent = node.dataset.copyLabel;
    node.style.color = "";
    delete node.dataset.copyLabel;
  }, COPY_FEEDBACK_MS);
}

/// A "click to copy" identifier as a real <button>: it takes a tab stop, Enter
/// and Space activate it natively, and the copied!/copy failed text that
/// `copyWithFeedback` writes into it is announced through its polite live
/// region. The click is kept from reaching a row that toggles on click, and a
/// key press already stays with the button (see `makeToggleRow`).
export function makeCopyButton(value, { class: className = "", text = value, description = "Copy to clipboard" } = {}) {
  const button = el("button", { class: `copy-id ${className}`.trim(), text, "aria-description": description });
  button.type = "button";
  button.setAttribute("aria-live", "polite");
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    copyWithFeedback(button, value);
  });
  return button;
}

export async function fetchJson(path, opts) {
  return (await fetchJsonPage(path, opts)).body;
}

// Like fetchJson, for an endpoint that also answers in response headers (a
// paging cursor). `header(name)` reads one; most callers never need it.
// An optional `{ visit }` pins the host and workspace to that captured visit
// and refuses to start a request once the visit is no longer current.
export async function fetchJsonPage(path, { visit } = {}) {
  if (visit && !visit.isCurrent()) {
    const error = new Error("The host or workspace changed before the request began");
    error.code = "stale_workspace_visit";
    throw error;
  }
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 30000);
  try {
    const target = visit ? visit.path(path) : withWorkspace(path);
    const res = await fetch(target, { headers: { accept: "application/json" }, signal: controller.signal });
    return await dashboardJsonResponse(res, path);
  } catch (error) {
    if (controller.signal.aborted) throw new Error("Request timed out after 30 seconds");
    // Fetch and response-body transport failures are TypeErrors; HTTP and JSON
    // errors describe an available server and must stay local to the panel.
    error.networkFailure = error instanceof TypeError;
    throw error;
  } finally {
    clearTimeout(timeout);
  }
}

// ORB-10400: task-list endpoints answer a paginated envelope
// `{ items, total, limit, truncated }` so a client can tell an empty result from
// a truncated window. Accept either shape for compatibility with non-task list
// call sites that use this helper.
export function listItems(payload) {
  if (Array.isArray(payload)) return payload;
  if (payload && Array.isArray(payload.items)) return payload.items;
  return [];
}

// A supplied visit pins both host and workspace, including the serving host
// whose unprefixed path must not be rewritten for a later host selection.
// Expired visits cannot begin another request. An independent card may also
// provide writeRefusal for its captured host instead of the rail's host.
export function requestJson(path, method, body, visit, { ignoreSuccessBody = false } = {}) {
  if (visit && !visit.isCurrent()) {
    const error = new Error("The host or workspace changed before the request began");
    error.code = "stale_workspace_visit";
    return Promise.reject(error);
  }
  const headers = { accept: "application/json" };
  const opts = {
    method,
    headers,
  };
  if (body !== undefined) {
    headers["content-type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const target = visit ? visit.path(path) : withWorkspace(path);
  const refusal = isHostAddressedPath(target) && method !== "GET"
    ? (visit?.writeRefusal ? visit.writeRefusal() : hostWriteRefusal()) : "";
  if (refusal) {
    const error = new Error(refusal);
    error.code = "authorization_denied";
    return Promise.reject(error);
  }
  let press = {};
  const sent = method === "GET"
    ? fetch(target, opts)
    : pressHeaders().then((sentPress) => {
      press = sentPress;
      return fetch(target, { ...opts, headers: { ...headers, ...press } });
    });
  return sent.then(async (res) => {
    // Some writes need only the status: once accepted, a broken response body
    // must not turn a committed mutation into an apparent failure.
    if (res.ok && ignoreSuccessBody) return {};
    let text;
    try {
      text = await res.text();
    } catch (bodyError) {
      // The status arrived but the body stream failed. A 2xx means the server
      // already committed the mutation (a notice post commits before it
      // constructs HTTP 200), so the write stands even though the reply is
      // unreadable. Mark the rejection so a caller that can proceed
      // conservatively (a host-wide fence) tells it apart from a failure
      // before the status, which must still report and keep the draft.
      if (!res.ok) throw bodyError;
      const error = new Error(`${path}: HTTP ${res.status} (response body unreadable; the write was accepted)`);
      error.status = res.status;
      error.code = "success_body_unreadable";
      error.accepted = true;
      error.cause = bodyError;
      throw error;
    }
    let body = {};
    if (text) {
      try {
        body = JSON.parse(text);
      } catch {
        body = { error: text };
      }
    }
    if (!res.ok) {
      const error = new Error(body.error || `${path}: HTTP ${res.status}`);
      // The typed code is the actionable half of a refusal: a stale conflict is
      // resolved by refreshing, an uncertain one is not. Dropping it left every
      // caller guessing from prose.
      error.status = res.status;
      if (body.code) error.code = body.code;
      if (res.status === 403 && body.code === "press_token_required") pressRefused(press);
      if (body.remedy) error.remedy = body.remedy;
      // A typed refusal can name the resource it conflicts with (a 409's
      // `run_id`); callers read those fields instead of parsing the prose.
      error.body = body;
      throw error;
    }
    return body;
  }, (error) => {
    if (method !== "GET") noteLostWrite(error);
    throw error;
  }).catch((error) => {
    if (method !== "GET") revealFailure(error);
    throw error;
  });
}

export function postJson(path, body, options) {
  return requestJson(path, "POST", body, undefined, options);
}

// A run's captured review layer before landing and what decided it: `run-option`
// is the run's own `--review`, `claim` a claimed leaf's owner, and any other
// source names the policy layer that applied (`workspace policy`, `global policy`).
export function reviewLayerText(layer) {
  if (!layer?.timing) return "";
  const source = layer.source || "unknown";
  const origin = source === "run-option" ? "run option --review"
    : source === "claim" ? "the owner's claim"
    : `${source} policy`;
  if (layer.scope === "supervisor_local") {
    return `${layer.timing} (${origin}; owner decides per claim)`;
  }
  return `${layer.timing} (${origin})`;
}

// A drain or ship receipt's notices, one line each, as `orbit run auto` and
// `orbit run ship` print them: `warning` (host throttle, validation
// environment, backlog for another OS, unset execution.env.pass variables)
// and `note` (no required validation) carry one notice per line.
export function submissionNoticeLines(result) {
  const lines = (value, label) => String(value || "").split("\n").filter(Boolean).map((line) => `${label}: ${line}`);
  return [...lines(result?.warning, "Warning"), ...lines(result?.note, "Note")];
}

export function patchJson(path, body) {
  return requestJson(path, "PATCH", body);
}

// Plain words for a `force_overridable` refusal, from its structured
// `guard` and facts — never from the refusal's message text.
export function forceOverrideGuardText(body) {
  if (!body || typeof body !== "object") return "A guard refused this change.";
  if (body.guard === "run_still_owns_task") {
    const run = body.run_id ? `Run ${body.run_id}` : "A run";
    return body.run_state
      ? `${run} is still ${body.run_state} and owns this task.`
      : `${run} is still running and owns this task.`;
  }
  if (body.guard === "delete_outside_proposed_or_rejected") {
    return body.task_status
      ? `This task is in ${body.task_status}; only proposed or rejected tasks can be deleted without forcing.`
      : "Only proposed or rejected tasks can be deleted without forcing.";
  }
  return "A guard refused this change and forcing would override it.";
}

let modalDialogSequence = 0;

// Wrap keyboard focus inside an open dialog, including from a focused status line.
export function trapDialogFocus(dialog, event) {
  if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) return;
  const controls = [...dialog.querySelectorAll('a[href], button, input, select, textarea, [tabindex]')]
    .filter(node => node.tabIndex >= 0 && !node.matches(":disabled") && !node.closest('[hidden]') && node.getClientRects().length);
  if (!controls.length) return;
  const active = document.activeElement;
  const atStart = active === controls[0] || !controls.some(node => node.compareDocumentPosition(active) & Node.DOCUMENT_POSITION_FOLLOWING);
  if (event.shiftKey ? !atStart : active !== controls[controls.length - 1]) return;
  event.preventDefault();
  (event.shiftKey ? controls[controls.length - 1] : controls[0]).focus();
}

// The builder receives a settle function and returns body, actions and initialFocus.
export function openModalDialog({ title, className = "", label = "Cancel (Esc)", fallback = () => null, build }) {
  if (typeof document === "undefined" || typeof document.createElement !== "function") return Promise.resolve(fallback());
  const dialog = document.createElement("dialog");
  if (!dialog || typeof dialog.showModal !== "function") return Promise.resolve(fallback());
  return new Promise(resolve => {
    const id = `modal-heading-${++modalDialogSequence}`;
    const previous = document.activeElement;
    let settled = false;
    const onEscape = event => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      settle(null);
    };
    const settle = value => {
      if (settled) return;
      settled = true;
      document.removeEventListener("keydown", onEscape, true);
      if (dialog.open) dialog.close();
      dialog.remove();
      if (previous && typeof previous.focus === "function") previous.focus();
      resolve(value);
    };
    const { body, actions, initialFocus } = build(settle);
    const heading = el("h3", { id }, [title].flat());
    dialog.className = `${className} dialog-surface`.trim();
    dialog.setAttribute("aria-labelledby", id);
    if (body) {
      body.id = `modal-body-${modalDialogSequence}`;
      dialog.setAttribute("aria-describedby", body.id);
    }
    dialog.append(el("header", { class: "dialog-header" }, [heading, escCloseButton(label, { onClick: () => settle(null) })]));
    if (body) dialog.append(body);
    if (actions) dialog.append(actions);
    dialog.addEventListener("cancel", event => { event.preventDefault(); settle(null); });
    dialog.addEventListener("close", () => settle(null));
    dialog.addEventListener("keydown", event => trapDialogFocus(dialog, event));
    dialog.addEventListener("click", event => { if (event.target === dialog) settle(null); });
    document.addEventListener("keydown", onEscape, true);
    document.body.appendChild(dialog);
    dialog.showModal();
    initialFocus?.focus();
  });
}

export function confirmForceOverride({ heading, guard, effect }) {
  const fallback = () => typeof window.confirm === "function" ? window.confirm(`${heading}\n\n${guard}\n\n${effect}`) : false;
  return openModalDialog({ title: heading, className: "force-override-dialog", fallback, build: settle => {
    const body = el("div", { class: "dialog-body" }, [el("p", { text: guard }), el("p", { text: effect })]);
    const force = el("button", { class: "action force", text: "Force", type: "button" });
    const cancel = el("button", { class: "action cancel", text: "Cancel", type: "button" });
    force.addEventListener("click", () => settle(true));
    cancel.addEventListener("click", () => settle(false));
    return { body, actions: el("div", { class: "force-override-actions dialog-actions" }, [force, cancel]), initialFocus: cancel };
  } }).then(Boolean);
}

// A control keeps its first class through state changes (`config-chip` gains
// and loses `on`), so that is what identifies it across a rebuild.
const firstClass = (node) => String(node.className || "").split(/\s+/)[0];
const isFocusable = (node) => !!node && typeof node.focus === "function" && node.tabIndex >= 0;

function findKeyed(root, key) {
  for (const child of root.children || []) {
    if (child.dataset && child.dataset.key === key) return child;
    const found = findKeyed(child, key);
    if (found) return found;
  }
  return null;
}

/// A panel refresh or an expand rebuilds nodes rather than mutating them, and a
/// browser drops focus to <body> when the focused node is removed, so a keyboard
/// user loses their place on every Enter. Call this before the rebuild and the
/// function it returns afterwards: it hands focus to the rebuilt counterpart.
///
/// The counterpart is found by the nearest ancestor carrying `data-key` (a
/// stable identity) plus the child-index path below it; a control deeper than
/// the keyed node must also match in tag and leading class, otherwise focus goes to the
/// keyed node itself when that is focusable. Nothing happens when focus was
/// outside `container`, still sits in it, or the user has since moved on.
export function captureFocus(container) {
  const active = document.activeElement;
  if (!container || !active || active === container || !container.contains(active)) return () => {};
  const chain = [];
  for (let node = active; node && node !== container; node = node.parentNode) chain.unshift(node);
  let ownerAt = -1;
  chain.forEach((node, index) => {
    if (node.dataset && node.dataset.key) ownerAt = index;
  });
  const key = ownerAt >= 0 ? chain[ownerAt].dataset.key : null;
  const path = [];
  for (let index = ownerAt + 1; index < chain.length; index++) {
    path.push(Array.prototype.indexOf.call(chain[index].parentNode.children, chain[index]));
  }
  const remembered = {
    tagName: active.tagName,
    kind: firstClass(active),
    selection: typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd] : null,
  };
  return () => {
    if (container.contains(active)) return;
    const now = document.activeElement;
    if (now && now !== active && now !== document.body) return;
    const owner = key === null ? container : findKeyed(container, key);
    if (!owner) return;
    let leaf = owner;
    for (const index of path) {
      const next = leaf.children[index];
      if (!next) break;
      leaf = next;
    }
    const exact = leaf !== owner && leaf.tagName === remembered.tagName && firstClass(leaf) === remembered.kind;
    const target = exact ? leaf : owner;
    if (!isFocusable(target)) return;
    try {
      target.focus({ preventScroll: true });
      if (exact && remembered.selection && typeof target.setSelectionRange === "function") {
        target.setSelectionRange(...remembered.selection);
      }
    } catch (_) {
      // A control that cannot take focus or a selection just keeps the default.
    }
  };
}

export function syncNodes(container, newNodesArr) {
  const restoreFocus = captureFocus(container);
  const state = panelRequests.get(container.id);
  if (state) {
    panelMessage(container.id, state);
    const note = Array.from(container.children).find(node => node.dataset.panelStatus);
    if (note) newNodesArr = [note, ...newNodesArr];
  }
  const oldNodes = Array.from(container.children);
  const oldMap = new Map();
  for (const node of oldNodes) {
    if (node.dataset.key) oldMap.set(node.dataset.key, node);
  }

  const tornDown = new Set();
  const teardownOnce = (node) => {
    if (!node || tornDown.has(node)) return;
    tornDown.add(node);
    teardownNode(node);
  };

  const placed = newNodesArr.map((newNode) => {
    const key = newNode.dataset.key;
    let nodeToPlace = newNode;

    if (key && oldMap.has(key)) {
      const oldNode = oldMap.get(key);
      if (oldNode.dataset.hash === newNode.dataset.hash) {
        if (readsOnThisClock(oldNode, newNode)) nodeToPlace = oldNode;
      } else {
        nodeToPlace.classList.add("data-changed");
      }
    } else if (key) {
      nodeToPlace.classList.add("data-new");
    }

    if (newNode !== nodeToPlace) {
      teardownOnce(newNode);
    }
    if (key && nodeToPlace.dataset.clockZone !== clockZone) nodeToPlace.dataset.clockZone = clockZone;
    return nodeToPlace;
  });

  // Nodes leaving the list, a replaced row's old node among them, go first.
  // Placing then moves only nodes whose order changed, so one changed row is
  // one swap in place rather than a shift of every sibling after it.
  const kept = new Set(placed);
  for (const node of oldNodes) {
    if (!kept.has(node)) {
      container.removeChild(node);
      teardownOnce(node);
      if (node.dataset?.panelStatus) sayReadFailuresOnce();
    }
  }

  placed.forEach((node, i) => {
    const current = container.children[i];
    if (current === node) return;
    if (current) container.insertBefore(node, current);
    else container.appendChild(node);
  });

  if (state) panelMessage(container.id, state);
  syncRovingRows(container);
  restoreFocus();
}

// A row hash covers the data, not the clock it is read on, so a UTC/Local
// switch leaves it alone. A node placed before the switch is kept only while
// it reads the same as its rebuild: one showing a time gives way, one without
// keeps its input and state.
function readsOnThisClock(oldNode, newNode) {
  const placed = oldNode.dataset.clockZone;
  if (!placed || placed === clockZone || oldNode === newNode) return true;
  return clockReading(oldNode) === clockReading(newNode);
}

function clockReading(node) {
  if (typeof node.querySelectorAll !== "function") return null;
  // aria-description can carry a time too (audit event and incident rows), so
  // it reads like a title: a zone switch rebuilds a row whose time changed.
  const described = Array.from(node.querySelectorAll("[title], [aria-description]"), (item) => [item.getAttribute("title"), item.getAttribute("aria-description")]);
  return JSON.stringify([node.textContent, node.getAttribute("title"), node.getAttribute("aria-description"), described]);
}

// One entry per admission a follower's settle-only pass carried (`orbit run
// cancel` / `orbit run auto --stop`). Each outcome maps to a plain-language
// clause; `attention` outcomes are the ones an operator has to act on or wait
// out, so the summary never reports them as plain success.
const SETTLEMENT_CLAUSES = [
  { outcomes: ["settled"], text: (n) => `${n} ${n === 1 ? "settlement" : "settlements"} delivered` },
  { outcomes: ["closed_obsolete"], text: (n) => `${n} closed locally (the owner had already ended ${n === 1 ? "its claim" : "their claims"} — check the ${n === 1 ? "task's" : "tasks'"} status on the owner)` },
  { outcomes: ["leaf_running"], text: (n) => `${n} still running (${n === 1 ? "settles" : "settle"} on ${n === 1 ? "its" : "their"} own when finished)` },
  { outcomes: ["awaiting_drain"], text: (n) => `${n} waiting for a live drain to carry ${n === 1 ? "it" : "them"}` },
  { outcomes: ["idle", "refused", "unanswered_request"], text: (n) => `${n} with nothing held on the owner` },
  { outcomes: ["owner_unreachable"], attention: true, text: (n) => `${n} waiting for the owner (unreachable) — run Stop again once it is reachable` },
  { outcomes: ["pending_delivery", "pending"], attention: true, text: (n) => `${n} recorded but not delivered — run Stop again once the owner is reachable` },
  { outcomes: ["no_owner_route"], attention: true, text: (n) => `${n} without a route to the owner — check the workspace's owner connection` },
  { outcomes: ["launch_uncertain"], attention: true, text: (n) => `${n} launch uncertain — the leaf may still be running; recover the claim on the owner's dashboard and do not start another attempt` },
];
const SETTLEMENT_TASKS_SHOWN = 3;

/// Summarize a `pull_settlements` list as `{ text, attention }`. `text` is ""
/// when nothing was carried. `attention` is true when any outcome still needs
/// the operator (or the owner) before the work is delivered.
export function describePullSettlements(entries) {
  const list = Array.isArray(entries) ? entries.filter((entry) => entry && typeof entry === "object") : [];
  if (list.length === 0) return { text: "", attention: false };
  const known = new Set(SETTLEMENT_CLAUSES.flatMap((clause) => clause.outcomes));
  const clauses = SETTLEMENT_CLAUSES.map((clause) => ({ clause, entries: list.filter((entry) => clause.outcomes.includes(entry.outcome)) }));
  const unrecognized = list.filter((entry) => !known.has(entry.outcome));
  const parts = [];
  let attention = false;
  for (const { clause, entries: matched } of clauses) {
    if (matched.length === 0) continue;
    let part = clause.text(matched.length);
    if (clause.attention) {
      attention = true;
      const tasks = [...new Set(matched.map((entry) => entry.task_id).filter(Boolean))];
      if (tasks.length > 0) {
        const shown = tasks.slice(0, SETTLEMENT_TASKS_SHOWN).join(", ");
        part += ` [${shown}${tasks.length > SETTLEMENT_TASKS_SHOWN ? `, +${tasks.length - SETTLEMENT_TASKS_SHOWN} more` : ""}]`;
      }
    }
    parts.push(part);
  }
  if (unrecognized.length > 0) {
    attention = true;
    parts.push(`${unrecognized.length} in an unrecognized state — run "orbit run auto --stop" in the workspace for details`);
  }
  return { text: parts.join(" · "), attention };
}

// A URL from a manifest, task record, or API payload is assigned straight to
// an anchor, so only the two schemes a hyperlink may carry are drawn; anything
// else (`javascript:`, `data:`) is rendered as text by the caller.
export function isHttpUrl(url) {
  const scheme = String(url || "").trimStart().toLowerCase();
  return scheme.startsWith("http://") || scheme.startsWith("https://");
}

/// Cuts `text` to `max` characters and ends a cut string with an ellipsis.
/// A missing value is empty.
export function truncate(text, max) {
  if (text == null) return "";
  if (text.length <= max) return text;
  return text.slice(0, max) + "\u2026";
}

/// A count for a narrow badge: plain below 10,000, then thousands to one
/// decimal (`12.3k`). A missing value is `-`.
export function formatBigInt(n) {
  if (n == null) return "-";
  if (n >= 10000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

// ---------------------------------------------------------------------------
// Durations use one compact format across dashboard views.

export function fmtDuration(value) {
  if (value == null || value === "") return "-";
  const ms = Number(value);
  if (!Number.isFinite(ms) || ms < 0) return "-";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
  if (ms < 3600000) return `${Math.floor(ms / 60000)}m ${Math.floor((ms % 60000) / 1000)}s`;
  if (ms < 86400000) return `${Math.floor(ms / 3600000)}h ${Math.floor((ms % 3600000) / 60000)}m`;
  return `${Math.floor(ms / 86400000)}d ${Math.floor((ms % 86400000) / 3600000)}h`;
}

// Running records without a final duration show elapsed time at each refresh.
// Completed records and records with unreadable start times keep stored values.
export function elapsedDurationInfo(record, durationMs = record?.duration_ms, now = Date.now()) {
  if ((durationMs == null || durationMs <= 0) && record?.state === "running" && record.started_at) {
    const started = new Date(record.started_at).getTime();
    if (Number.isFinite(started)) return { durationMs: Math.max(0, now - started), isLive: true };
  }
  return { durationMs, isLive: false };
}

// Timestamps. The dashboard reads one clock, UTC unless this browser has
// chosen Local. An absolute instant renders as 24-hour time with its zone
// abbreviation, a relative age carries that absolute instant in its title,
// and values defined in UTC (cron schedules, the Reliability window) stay
// on formatUtcDateTime / formatUtcRange, always labelled UTC. Choosing the
// other zone repaints what `clockStamp` marked in place and rebuilds any
// keyed node whose reading changed (`syncNodes`).

function toDate(value) {
  if (value == null || value === "") return null;
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

const pad2 = (n) => String(n).padStart(2, "0");

function dateParts(date, utc) {
  return utc
    ? { y: date.getUTCFullYear(), mo: date.getUTCMonth() + 1, d: date.getUTCDate(), h: date.getUTCHours(), mi: date.getUTCMinutes(), s: date.getUTCSeconds() }
    : { y: date.getFullYear(), mo: date.getMonth() + 1, d: date.getDate(), h: date.getHours(), mi: date.getMinutes(), s: date.getSeconds() };
}

function clockText(p, seconds) {
  return `${pad2(p.h)}:${pad2(p.mi)}${seconds ? `:${pad2(p.s)}` : ""}`;
}

function dateTimeText(p, seconds) {
  return `${p.y}-${pad2(p.mo)}-${pad2(p.d)} ${clockText(p, seconds)}`;
}

/// The browser's zone abbreviation at `value` ("PDT", "UTC", or "GMT+2"
/// where the locale has no abbreviation), so daylight saving is reflected.
export function zoneName(value = new Date()) {
  const date = toDate(value) || new Date();
  return new Intl.DateTimeFormat("en-US", { timeZoneName: "short" })
    .formatToParts(date)
    .find((part) => part.type === "timeZoneName")?.value || "UTC";
}

// Per browser, so a dashboard time can be lined up with a CLI timestamp
// without converting by hand. Unset storage and a storage refusal both
// stay on UTC.
const CLOCK_ZONE_KEY = "orbit.dashboard.clock";
const clockZoneListeners = new Set();

function storedClockZone() {
  try {
    const stored = window.localStorage.getItem(CLOCK_ZONE_KEY);
    if (stored === "utc" || stored === "local") return stored;
  } catch (_) {
    // Private mode and the vm fixtures have no storage; the default stands.
  }
  return "utc";
}

let clockZone = storedClockZone();

export function getClockZone() {
  return clockZone;
}

/// Selects `utc` or `local`. Returns true when the choice changed.
/// An unknown value is ignored.
export function setClockZone(zone) {
  if (zone !== "utc" && zone !== "local") return false;
  if (zone === clockZone) return false;
  clockZone = zone;
  try {
    window.localStorage.setItem(CLOCK_ZONE_KEY, zone);
  } catch (_) {
    // The choice still applies to this page when storage is refused.
  }
  repaintClockStamps();
  for (const listener of clockZoneListeners) {
    try {
      listener(zone);
    } catch (error) {
      console.error(error);
    }
  }
  return true;
}

export function onClockZoneChange(listener) {
  clockZoneListeners.add(listener);
  return () => clockZoneListeners.delete(listener);
}

/// Marks `node` as showing `value` through `formatDateTime`, in its text or
/// with `title: true` its title, so a UTC/Local switch repaints it in place.
/// A view that keeps a node across renders (an unchanged task detail, one
/// holding a draft) then reads the new zone without a rebuild that would drop
/// its drafts, focus and disclosures. Returns `node`.
export function clockStamp(node, value, { title = false } = {}) {
  if (!node || !toDate(value)) return node;
  node.dataset.clockAt = String(value);
  if (title) node.dataset.clockIn = "title";
  return node;
}

function repaintClockStamps() {
  if (typeof document === "undefined" || typeof document.querySelectorAll !== "function") return;
  for (const node of document.querySelectorAll("[data-clock-at]")) {
    const text = formatDateTime(node.dataset.clockAt);
    if (node.dataset.clockIn === "title") node.title = text;
    else node.textContent = text;
  }
}

function clockIsUtc() {
  return clockZone === "utc";
}

function activeZoneName(date) {
  return clockIsUtc() ? "UTC" : zoneName(date);
}

/// "2026-10-07 06:31 UTC", or the browser's zone when Local is selected.
/// Unparseable input is returned as given, empty as "-".
export function formatDateTime(value, { seconds = false } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  return `${dateTimeText(dateParts(date, clockIsUtc()), seconds)} ${activeZoneName(date)}`;
}

/// "23 min ago", "in 2 h", "just now"; null for a missing or unparseable time.
export function relativeTime(value, now = Date.now()) {
  if (!value) return null;
  const at = new Date(value).getTime();
  if (Number.isNaN(at)) return null;
  const diff = at - now;
  const abs = Math.abs(diff);
  if (abs < 45_000) return diff > 0 ? "in under a minute" : "just now";
  let text;
  if (abs < 86_400_000) {
    // Round the total once; rounding the remainder can carry into a "60 min".
    const totalMinutes = Math.round(abs / 60_000);
    const hours = Math.floor(totalMinutes / 60);
    const minutes = totalMinutes % 60;
    if (hours === 0) text = `${minutes} min`;
    else text = minutes ? `${hours} h ${minutes} min` : `${hours} h`;
  } else {
    text = `${Math.round(abs / 86_400_000)} d`;
  }
  return diff > 0 ? `in ${text}` : `${text} ago`;
}

/// "2026-10-07" on the dashboard clock's calendar.
export function formatDate(value) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const parts = dateParts(date, clockIsUtc());
  return `${parts.y}-${pad2(parts.mo)}-${pad2(parts.d)}`;
}

/// A day heading on the dashboard clock's calendar, "Sat, Oct 24"; a day in
/// another year carries it ("Sat, Oct 24, 2025").
export function formatDayHeading(value) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const utc = clockIsUtc();
  const parts = dateParts(date, utc);
  const thisYear = dateParts(new Date(), utc).y;
  // The calendar day is already resolved on the dashboard clock, so it is
  // spelled from a UTC date built from those parts.
  return new Intl.DateTimeFormat("en-US", {
    timeZone: "UTC",
    weekday: "short",
    month: "short",
    day: "numeric",
    ...(parts.y === thisYear ? {} : { year: "numeric" }),
  }).format(new Date(Date.UTC(parts.y, parts.mo - 1, parts.d)));
}

/// A wall-clock time on the dashboard clock, "06:32:57 UTC"; `zone: false`
/// drops the zone for dense columns whose title or header carries it.
export function formatClock(value, { seconds = true, zone = true } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "" : String(value);
  const text = clockText(dateParts(date, clockIsUtc()), seconds);
  return zone ? `${text} ${activeZoneName(date)}` : text;
}

/// "2026-10-07 06:33 UTC", for values whose meaning is defined in UTC.
export function formatUtcDateTime(value, { seconds = false } = {}) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  return `${dateTimeText(dateParts(date, true), seconds)} UTC`;
}

/// "2026-10-06 06:33 → 2026-10-07 06:33 UTC"; "" when either end is unreadable.
export function formatUtcRange(since, until) {
  const start = toDate(since);
  const end = toDate(until);
  if (!start || !end) return "";
  return `${dateTimeText(dateParts(start, true), false)} → ${dateTimeText(dateParts(end, true), false)} UTC`;
}

/// A compact age ("42s", "5m", "3h", "2d"); pair it with `formatDateTime` in
/// the element's title.
export function formatAge(value, now = Date.now()) {
  const date = toDate(value);
  if (!date) return value == null || value === "" ? "-" : String(value);
  const diff = Math.max(0, (now - date.getTime()) / 1000);
  if (diff < 60) return `${Math.floor(diff)}s`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`;
  return `${Math.floor(diff / 86400)}d`;
}

// Apply the same HTTP/error contract to direct and combined reads.
async function dashboardJsonResponse(res, path) {
  if (!res.ok) {
    const text = await res.text();
    let message = `${path}: HTTP ${res.status}`;
    let code = null;
    let remedy = null;
    // Orbit's own 404s name what is missing. A route this host's Orbit does not
    // serve answers with no error text (an empty body, or `{"error":""}` from
    // json_client_error), so it is read as a host without the view.
    let routeMissing = res.status === 404;
    try {
      const body = JSON.parse(text);
      if (body && body.error) {
        message = body.error;
        routeMissing = false;
      }
      if (body && typeof body.code === "string") code = body.code;
      // A read the server could not serve can name what to do next (wait out
      // a server that ran out of open files); the panel note shows it in
      // place of its default retry advice.
      if (body && typeof body.remedy === "string" && body.remedy) remedy = body.remedy;
    } catch (_) {}
    const error = new Error(message);
    error.status = res.status;
    if (code) error.code = code;
    if (remedy) error.remedy = remedy;
    if (routeMissing) error.routeMissing = true;
    throw error;
  }
  return { body: await res.json(), header: (name) => res.headers.get(name) };
}

// Combine only the due chrome reads. No completed-read cache, timers or retry
// policy lives here: each consumer keeps its existing visit and failure guards.
export function fetchDashboardChrome({ routines, failures, since }) {
  const query = new URLSearchParams({ routines: String(routines), failures: String(failures), since });
  const visit = captureWorkspaceVisit();
  const envelope = fetchJson(`/api/dashboard/chrome?${query}`).catch(error => {
    // Older forwarded hosts keep their original direct-read behavior.
    if (error.routeMissing) return null;
    throw error;
  });
  const component = (name, path) => {
    const request = envelope.then(payload => {
      if (payload === null) {
        if (!visit.isCurrent()) throw new Error("The host or workspace changed before the read began");
        return fetchJson(path);
      }
      const reply = payload[name];
      return dashboardJsonResponse(new Response(reply.body, { status: reply.status }), path).then(page => page.body);
    });
    // A panel already in flight may keep its earlier read. Its unused
    // component must not become an unhandled rejection; consumers still see
    // and handle the original promise and error.
    void request.catch(() => {});
    return request;
  };
  return {
    notices: component("notices", "/api/notices"),
    summary: component("summary", `/api/audit/summary?since=${encodeURIComponent(since)}`),
    routines: routines ? component("routines", "/api/routines") : null,
    failures: failures ? component("failures", "/api/jobs/failure-streaks") : null,
  };
}
