import { captureWorkspaceVisit, compareWorkspacePickerOrder, requestPanel, el, fetchJson, formatDateTime, getHost, getServingHost, getWorkspaceRevision, postJson, isAggregateView, workspaceCatalogEntries, workspaceDisplayName, findRegisteredHost, hostWriteRefusal, writeFailureText } from './common.js';
import { drainCrewNote, drainPilotNote, drainTaskPilotOffNote, setDrainReadiness, setDrainReadinessFailure } from './drain-waits.js';
import { drainCheckout } from './drain-start.js';
import { autoDrainForecast, captureBacklogForecastFocus, placeBacklogForecast, refreshBacklogForecast, restoreBacklogForecastFocus } from './operations-forecast.js';
import { loadFleetSnapshot, paintRailDrainReading, repaintRailDrainFromFleet } from './operations-fleet.js';
import { $, feedback, operationsState, pendingOperations, registerOperationsReset, runLink, selectedWorkspace, workspaceReadOnlyReason } from './operations-shared.js';
import { taskList, taskState } from './task-shared.js';
import { configureOperationsDrainControls, autoDrainConcurrencyValue, autoDrainStopButton, autoDrainStopNote, refreshDrainAfterAction, renderAutoDrainStart } from './operations-drain-controls.js';
import { drainOnPhone, drainPhoneNow, drainPhoneUnanswered, noteDrainAnswer, refreshDrainPhoneFacts } from './operations-drain-phone.js';
import { phoneRows } from './list-row.js';
import { autoDrainBlocked, autoDrainCapacity, autoDrainCounts, autoDrainIntentNote, autoDrainPhase, autoDrainPlural, autoDrainProviderAuth, autoDrainProviderLimitNote, autoDrainReasons, autoDrainShortRunId, autoDrainThrottleLine, autoDrainTimeLeft, updateDrainIndicators } from './operations-drain-capacity.js';

let announcedDrainState = null;
// Set while Start or Stop is refreshing the card after reporting its result, so
// the state change that result caused is not announced over the result.
let holdDrainAnnouncement = false;
// Bumped on every host or workspace reset. A readiness read captures the value
// it started with and will not paint after a newer scope has taken the card.
let drainScopeGeneration = 0;
// What the card shows: resolved from the operator's stored pick on each paint.
let aggregateDrainHost = null;
let aggregateDrainWorkspace = null;
// The operator's own picks, held here for a page whose storage refuses them.
let chosenAggregateHost = null;
let chosenAggregateWorkspace = null;
// On an owner's concrete board, a follower pick (null means the board's own
// host, which keeps today's request path). Storage is separate from the All
// workspaces pick, so opening the board still starts on the owner.
let boardDrainHost = null;
let chosenBoardHost = null;
let chosenBoardWorkspace = null;
const aggregateDrainScopes = new WeakMap();
const PULL_OWNER_UNAVAILABLE = "The owner's host and workspace are unavailable. Reload the page before starting a pull window.";

// A card selection is a separate visit from the rail's host/workspace. Polls
// keep that visit; switching the drain-target select retires actions and readbacks.
function resetAggregateDrainSelection() {
  drainScopeGeneration += 1;
  operationsState.lastAutoDrain = null;
  announcedDrainState = null;
  clearDrainChrome();
  clearStartCard("auto-drain-quick-start");
  feedback("auto-drain-operation-feedback", "", "");
}

// A failed readiness poll retires the card's authority (actions, readbacks
// and its write controls) but keeps what the operator was told: the last
// action's feedback and the failure the phase label now reports.
function retireFailedDrainReadiness() {
  drainScopeGeneration += 1;
  operationsState.lastAutoDrain = null;
  announcedDrainState = null;
  clearStartCard("auto-drain-quick-start");
  for (const button of $("auto-drain-body")?.querySelectorAll("button") || []) button.disabled = true;
}

// The readiness answer the card holds, or why its last read failed, for a view
// that says how the drain is. Either counts only for the visit it was read in.
let drainAnswer = null;
const drainListeners = new Set();

/// Run `listener` after each readiness read of the card's drain.
export function onDrainRead(listener) {
  drainListeners.add(listener);
}

/// The drain the card shows: its `payload` and `scope`, or the `failure` of
/// the last read, and the `host` name it is asked of, the serving host's name
/// included. The caller compares it with the header's host. All are empty
/// before the first read of a visit.
export function drainRead() {
  const answer = drainAnswer?.visit.isCurrent() && drainAnswer.scope?.isCurrent() !== false ? drainAnswer : null;
  const name = answer?.scope?.hostName || answer?.payload?.host_name || answer?.failure?.hostName || "";
  return {
    payload: answer?.payload || null,
    scope: answer?.scope || null,
    failure: answer?.failure || null,
    host: name,
  };
}

function tellDrainListeners(answer) {
  drainAnswer = answer ? { ...answer, visit: captureWorkspaceVisit() } : null;
  for (const listener of drainListeners) listener();
}

function aggregateDrainScope(workspace, hostName, connection, generation, checkoutUnavailable, mode = "aggregate") {
  const host = findRegisteredHost(hostName)?.local ? "" : hostName;
  const revision = getWorkspaceRevision();
  const refusal = hostWriteRefusal(host, connection?.forward_writes) || (checkoutUnavailable ? PULL_OWNER_UNAVAILABLE : "");
  return {
    workspace, host, hostName, refusal, revision,
    isCurrent: () => {
      if (generation !== drainScopeGeneration || revision !== getWorkspaceRevision()) return false;
      if (mode === "board") {
        return !isAggregateView() && selectedWorkspace()?.id === workspace.id && boardDrainHost === hostName;
      }
      return isAggregateView() && aggregateDrainWorkspace === workspace.id && aggregateDrainHost === hostName;
    },
    writeRefusal: () => refusal,
    path: path => `${host ? `/api/on/${encodeURIComponent(host)}` : "/api"}/${path.slice("/api/".length)}?workspace=${encodeURIComponent(workspace.id)}`,
  };
}
// The card's chosen workspace and host survive a reload like the dock's other
// selections. Only an operator's change is stored. Each paint resolves the card
// from the stored pick, falling back to the defaults without storing them, so a
// default keeps following the fleet until the operator chooses. Storage can
// refuse; the in-memory choice then serves this page.
const AGGREGATE_WORKSPACE_STORAGE_KEY = "orbit.dashboard.autoDrainWorkspace";
const AGGREGATE_HOST_STORAGE_KEY = "orbit.dashboard.autoDrainHost";
const LIVE_DRAIN_PHASES = ["draining", "pulling", "winding_down"];
function rememberedAggregateWorkspace() {
  try { return window.localStorage.getItem(AGGREGATE_WORKSPACE_STORAGE_KEY) || chosenAggregateWorkspace; } catch { return chosenAggregateWorkspace; }
}
function chooseAggregateWorkspace(id) {
  chosenAggregateWorkspace = id || null;
  try {
    if (id) window.localStorage.setItem(AGGREGATE_WORKSPACE_STORAGE_KEY, id);
    else window.localStorage.removeItem(AGGREGATE_WORKSPACE_STORAGE_KEY);
  } catch { /* the in-memory choice serves */ }
}
function rememberedAggregateHost() {
  try { return window.localStorage.getItem(AGGREGATE_HOST_STORAGE_KEY) || chosenAggregateHost; } catch { return chosenAggregateHost; }
}
function chooseAggregateHost(name) {
  chosenAggregateHost = name || null;
  try {
    if (name) window.localStorage.setItem(AGGREGATE_HOST_STORAGE_KEY, name);
    else window.localStorage.removeItem(AGGREGATE_HOST_STORAGE_KEY);
  } catch { /* the in-memory choice serves */ }
}
// A follower chosen on the concrete board, remembered with the workspace it
// belongs to. The owner is the default and is not stored, so the board keeps
// today's path until the operator picks a follower here.
const BOARD_HOST_STORAGE_KEY = "orbit.dashboard.concreteDrainHost";
function rememberedBoardHost(workspaceId) {
  try {
    const parsed = JSON.parse(window.localStorage.getItem(BOARD_HOST_STORAGE_KEY) || "null");
    if (parsed && parsed.workspace === workspaceId && parsed.host) return parsed.host;
  } catch { /* storage refused; the in-memory choice follows */ }
  return chosenBoardWorkspace === workspaceId ? chosenBoardHost : null;
}
function chooseBoardHost(workspaceId, host) {
  chosenBoardWorkspace = workspaceId || null;
  chosenBoardHost = host || null;
  try {
    if (workspaceId && host) window.localStorage.setItem(BOARD_HOST_STORAGE_KEY, JSON.stringify({ workspace: workspaceId, host }));
    else window.localStorage.removeItem(BOARD_HOST_STORAGE_KEY);
  } catch { /* the in-memory choice serves */ }
}
// The host this board already addresses. The serving host has no rail host.
function boardHostName() {
  return getHost() || getServingHost()?.name || "";
}
// The selected host's owned workspaces, in picker order (alphabetical by the
// name shown). All workspaces is the whole aggregate board, so the Tasks chip
// filter does not narrow this select. Replicas are never in the catalog.
function aggregateWorkspaceOptions(fleet) {
  const names = new Map();
  for (const row of fleet?.items || []) {
    if (row.workspace_id && row.workspace_name && !names.has(row.workspace_id)) names.set(row.workspace_id, row.workspace_name);
  }
  return workspaceCatalogEntries()
    .filter(workspace => workspace.status === "active" && workspace.id)
    .map(workspace => ({ id: workspace.id, name: names.get(workspace.id) || workspaceDisplayName(workspace.id) || workspace.id }))
    .sort(compareWorkspacePickerOrder);
}
// The hosts that can show this workspace's drain, each with its role: the
// owner first, then the follower hosts holding a replica of it. A fleet row
// names its owner only on a replica (`owner_machine_id`); the owner's own row
// names none. When no healthy row names the owner, the host whose catalog
// listed the workspace (`ownerFallback`) is the owner, so a failed fleet read
// still lists it. A replica whose row failed, and a host whose fleet read
// failed outright (one row with no workspace), are kept with the role
// "unknown": either may hold the workspace and the card must be able to show
// its error. A host known unreachable stays listed as "unreachable" and is
// not read again here. A host with no row for the workspace holds no replica
// and is not listed.
function aggregateWorkspaceHosts(fleet, workspaceId, ownerFallback) {
  const items = fleet?.items || [];
  const rows = items.filter(row => row.workspace_id === workspaceId && !row.pending);
  let owner = rows.find(row => row.host && !row.error && !row.owner_machine_id)?.host || null;
  if (!owner) {
    for (const row of rows) {
      owner = findRegisteredHost(row.owner_machine_id)?.name || null;
      if (owner) break;
    }
  }
  const unreachable = new Set(items.filter(hostUnreachable).map(row => row.host));
  const entries = [];
  const add = (host, role) => {
    if (host && !entries.some(entry => entry.host === host)) {
      entries.push({ host, role: unreachable.has(host) ? "unreachable" : role });
    }
  };
  add(owner || ownerFallback, "owner");
  for (const row of rows) add(row.host, row.error ? "unknown" : "pull");
  for (const row of items) {
    if (hostUnreachable(row)) add(row.host, "unreachable");
    else if (hostFleetFailure(row)) add(row.host, "unknown");
  }
  return entries;
}
// The host-level error row of a host whose fleet read failed. Workspace rows
// carry their own `error` and are left to the readiness read.
function hostFleetFailure(row) {
  return Boolean(row?.host && row.error && !row.workspace_id && !row.pending);
}
// A known-unreachable host: state, not a failed request. It has no workspace rows.
function hostUnreachable(row) {
  return Boolean(row?.host && row.unreachable && !row.workspace_id && !row.pending);
}
// One option per workspace-host pair, so a pair with no replica cannot be
// formed. The workspace name is the part shortened (the group label and the
// title carry it in full), and the select clips the head of its text, so the
// host and role stay visible.
const DRAIN_TARGET_SEPARATOR = "\u001f";
const DRAIN_TARGET_NAME_CHARS = 18;
function drainTargetValue(workspaceId, host) {
  return `${workspaceId}${DRAIN_TARGET_SEPARATOR}${host}`;
}
function parseDrainTarget(value) {
  const at = String(value || "").indexOf(DRAIN_TARGET_SEPARATOR);
  return at < 0 ? null : { workspaceId: value.slice(0, at), host: value.slice(at + 1) };
}
// A name that starts with a digit or punctuation needs a leading left-to-right
// mark, or the bidi algorithm in the right-to-left select moves those characters
// to the visual end (in the option text and in the group label). A letter already
// reads correctly, and a leading mark stops type-ahead from matching the first
// character, so only the names that need it get one.
function drainTargetName(name) {
  return /^\p{L}/u.test(name) ? name : "\u200E" + name;
}
function drainTargetText(name, host, role) {
  const short = name.length > DRAIN_TARGET_NAME_CHARS ? `${name.slice(0, DRAIN_TARGET_NAME_CHARS - 1)}…` : name;
  // The closing mark keeps the right-to-left select from moving the ")" when
  // the head of the text is clipped.
  return `${drainTargetName(short)} · ${host} (${role})\u200E`;
}
// The header row keeps every member at full size while it fits (STD-07 R39).
// A fixed breakpoint cannot tell fitting from overflowing rows, so the row's
// natural width (title, phase with its word, select at its floor) is measured
// against the header: the title goes, never the state's word. The select has
// already given up its spare width by then.
let drainHeadFitWired = false;
function drainTargetFloorWidth(select) {
  let tail = 0;
  const style = getComputedStyle(select);
  const canvas = drainTargetFloorWidth.canvas || (drainTargetFloorWidth.canvas = document.createElement("canvas"));
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  ctx.font = style.font;
  for (const option of select.options) {
    const { host, role } = option.dataset;
    if (host) tail = Math.max(tail, ctx.measureText(`\u2026${host} (${role})`).width);
  }
  if (!tail) return null;
  const chrome = ["paddingLeft", "paddingRight", "borderLeftWidth", "borderRightWidth"]
    .reduce((sum, key) => sum + (parseFloat(style[key]) || 0), 0);
  return Math.ceil(tail + chrome);
}
function setDrainTargetFloor(select) {
  const floor = drainTargetFloorWidth(select);
  if (floor) select.style.setProperty("--drain-target-floor", `${floor}px`);
  else select.style.removeProperty("--drain-target-floor");
}
function drainHeadNaturalWidth(header) {
  const gap = parseFloat(getComputedStyle(header).columnGap) || 0;
  const members = [...header.children].filter(node => node.id !== "auto-drain-target" && node.offsetWidth > 1);
  const select = $("auto-drain-target");
  let width = members.reduce((sum, node) => sum + node.offsetWidth, 0);
  let count = members.length;
  if (select) { width += parseFloat(getComputedStyle(select).minWidth) || 0; count += 1; }
  return width + gap * Math.max(0, count - 1);
}
function fitDrainHeader() {
  const header = document.querySelector("#auto-drain-panel > header");
  if (!header || !header.clientWidth) return;
  const style = getComputedStyle(header);
  const room = header.clientWidth - (parseFloat(style.paddingLeft) || 0) - (parseFloat(style.paddingRight) || 0);
  header.classList.remove("drain-head-notitle", "drain-head-tight");
  if (drainHeadNaturalWidth(header) <= room) return;
  header.classList.add("drain-head-notitle");
  if (drainHeadNaturalWidth(header) > room) header.classList.add("drain-head-tight");
}
function wireDrainHeaderFit() {
  if (drainHeadFitWired) return;
  const header = document.querySelector("#auto-drain-panel > header");
  if (!header) return;
  drainHeadFitWired = true;
  // The header gains a box when the Drain tab is shown, which is when a phone's
  // run reads are first wanted.
  new ResizeObserver(() => {
    fitDrainHeader();
    const payload = operationsState.lastAutoDrain;
    if (payload) refreshDrainPhone(payload, aggregateDrainScopes.get(payload) || null);
  }).observe(header);
  // The floor is measured in the select's font, so it is taken again once the
  // web font has loaded.
  document.fonts?.ready.then(() => {
    const select = $("auto-drain-target");
    if (select) setDrainTargetFloor(select);
    fitDrainHeader();
  });
}
// The Drain target select shared by All workspaces (every owned workspace, as
// groups) and an owner's concrete board (its one workspace). One listener
// covers both: the select is removed when the scope resets. `groups` are
// `{id, name, hosts: [{host, role}]}`; `selected` is `{workspaceId, host}`.
function paintDrainTargetSelect(groups, selected) {
  const phase = $("auto-drain-phase");
  if (!phase) return;
  let select = $("auto-drain-target");
  if (!select) {
    select = el("select", { id: "auto-drain-target", class: "workspace-select", "aria-label": "Drain target (workspace and host)" });
    select.addEventListener("change", () => {
      const option = select.selectedOptions[0];
      const target = parseDrainTarget(select.value);
      if (target) onDrainTargetChanged(target, option?.dataset.role);
    });
    phase.after(select);
  }
  const shown = groups.filter(group => group.hosts.length);
  const signature = JSON.stringify(shown);
  if (select.dataset.targets !== signature) {
    select.replaceChildren(...shown.map(group => {
      const node = el("optgroup");
      node.label = drainTargetName(group.name);
      node.append(...group.hosts.map(({ host, role }) => {
        const option = el("option", { text: drainTargetText(group.name, host, role) });
        option.value = drainTargetValue(group.id, host);
        option.dataset.role = role;
        option.dataset.host = host;
        option.title = `${group.name} · ${host} (${role})`;
        return option;
      }));
      return node;
    }));
    select.dataset.targets = signature;
    setDrainTargetFloor(select);
  }
  select.value = selected ? drainTargetValue(selected.workspaceId, selected.host) : "";
  const option = select.selectedOptions[0];
  select.dataset.host = selected?.host || "";
  select.title = option?.value ? `Drain target: ${option.title}` : "Drain target";
  wireDrainHeaderFit();
  fitDrainHeader();
}
function onDrainTargetChanged({ workspaceId, host }, role) {
  if (isAggregateView()) {
    chooseAggregateWorkspace(workspaceId);
    // The owner is the default and is not stored, so it keeps following the
    // fleet; a follower or unknown host is the operator's own pick.
    chooseAggregateHost(role === "owner" ? null : host);
    // The panel's scope key reads the shown selection, so the pick is shown
    // now; the next paint resolves it the same way from storage.
    aggregateDrainWorkspace = workspaceId;
    aggregateDrainHost = host;
  } else {
    const workspace = selectedWorkspace();
    const follower = Boolean(host) && Boolean(boardHostName()) && host !== boardHostName();
    if (workspace) chooseBoardHost(workspace.id, follower ? host : null);
    boardDrainHost = follower ? host : null;
  }
  resetAggregateDrainSelection();
  fetchAndRenderAutoDrain().catch(error => console.error(error));
}
function drainReadinessPath(hostName, workspaceId, detailTaskId) {
  const host = hostName ? (findRegisteredHost(hostName)?.local ? "" : hostName) : getHost() || "";
  const concurrency = autoDrainConcurrencyValue(host);
  const params = new URLSearchParams();
  if (workspaceId) params.set("workspace", workspaceId);
  if (concurrency) params.set("concurrency", concurrency);
  if (detailTaskId) params.set("also_task", detailTaskId);
  const path = hostName ? `/api/on/${encodeURIComponent(hostName)}/workflows/auto/readiness` : "/api/workflows/auto/readiness";
  return `${path}${params.size ? `?${params}` : ""}`;
}

// Readiness, connection and refusal for one chosen host. All workspaces and a
// concrete board's follower use this; the owner's own board does not.
async function loadScopedDrainReadiness({ fleet, workspace, hostName, generation, mode, stillCurrent }) {
  const down = (fleet?.items || []).find(item => item.host === hostName && hostUnreachable(item));
  if (down) return { capacity: { drain_phase: "unreachable" }, host_unreachable: true, host_name: hostName };
  const failure = (fleet?.items || []).find(item => item.host === hostName && hostFleetFailure(item));
  if (failure) throw new Error(failure.error);
  const row = (fleet?.items || []).find(item => item.host === hostName && item.workspace_id === workspace.id);
  let checkoutUnavailable = !row || row.pending;
  const unavailable = () => ({ capacity: { drain_phase: "idle" }, replica: true,
    start_options: { checkout: "replica", workspace_id: workspace.id, pull_refusal: PULL_OWNER_UNAVAILABLE } });
  const [connection, readiness] = await Promise.all([
    findRegisteredHost(hostName)?.local ? null : fetchJson(`/api/hosts/${encodeURIComponent(hostName)}/connection`),
    checkoutUnavailable ? unavailable() : fetchJson(drainReadinessPath(hostName, workspace.id))
      .catch(error => {
        // Only a replica reads as an unavailable owner; an owner whose
        // workspace is inactive keeps the error its readiness returned.
        if (error.code !== "workspace_unavailable" || !row?.owner_machine_id) throw error;
        checkoutUnavailable = true;
        return unavailable();
      }),
  ]);
  if (stillCurrent && !stillCurrent()) return null;
  const scope = aggregateDrainScope(workspace, hostName, connection, generation, checkoutUnavailable, mode);
  // A failed connection read must never leave a usable forwarded control.
  if (connection && !connection.reachable) throw new Error(connection.error?.message || "Host unavailable");
  aggregateDrainScopes.set(readiness, scope);
  return readiness;
}
// Hosts for this workspace once a fleet row places it. Before that, only the
// workspace's own board host is known, so no pair is offered.
function concreteHostOptions(fleet, workspaceId) {
  const items = fleet?.items || [];
  if (!items.some(row => row.workspace_id === workspaceId && !row.pending)) return null;
  return aggregateWorkspaceHosts(fleet, workspaceId, boardHostName());
}
function paintConcreteHostSelect(fleet, workspace) {
  if (!workspace || isAggregateView()) return null;
  const entries = concreteHostOptions(fleet, workspace.id);
  const ordered = (entries || []).map(entry => entry.host);
  if (!ordered.length) {
    $("auto-drain-target")?.remove();
    fitDrainHeader();
    return null;
  }
  const own = boardHostName();
  const remembered = rememberedBoardHost(workspace.id);
  // The board's own host stays the default even when the fleet lists it after
  // a failed read. A stored follower applies only while it is still listed.
  const selected = ordered.includes(remembered) ? remembered : ordered.includes(own) ? own : ordered[0];
  paintDrainTargetSelect([{ id: workspace.id, name: workspaceDisplayName(workspace.id), hosts: entries }], { workspaceId: workspace.id, host: selected });
  return { ordered, selected, follower: Boolean(own) && selected !== own };
}
function renderAutoDrainHead(payload) {
  const { capacity, phase, running, label, pulling, pullLabel } = autoDrainPhase(payload);
  updateDrainIndicators(pulling ? "pulling" : phase, pulling ? pullLabel : label);
  // The rail reads the board's own host. A follower picked in the card, like
  // an aggregate card, shows its state in the card only; the fleet poll keeps
  // the rail on the board's row, so a card poll never overwrites it.
  if (!isAggregateView() && !boardDrainHost) paintRailDrainReading({
    phase: pulling ? "pulling" : phase,
    used: capacity.active_leaf_runs ?? capacity.occupancy?.active_leaf_runs ?? null,
    ceiling: capacity.max_active_leaf_runs ?? null,
    held: Boolean(capacity.resource_throttle || (capacity.host_shutdown && capacity.host_shutdown_holding !== false)),
  });
  const card = $("auto-drain-panel");
  if (card) {
    card.dataset.drainState = pulling ? "pulling" : phase;
    const title = card.querySelector('.drain-title');
    if (title) title.textContent = isAggregateView() ? 'Auto-draining' : 'Auto-drain';
  }
  const pill = $("auto-drain-phase");
  if (pill) {
    pill.dataset.drainState = pulling ? "pulling" : phase;
    const pillLabel = pulling ? pullLabel : phase === "idle" ? "Idle" : label;
    pill.setAttribute("aria-label", pillLabel);
    pill.title = pillLabel;
  }
  const dot = $("auto-drain-dot");
  if (dot) dot.className = `drain-dot ${pulling ? "pulling" : phase}`;
  const text = $("auto-drain-phase-label");
  if (text) {
    text.textContent = pulling ? pullLabel
      : phase === "idle" ? (!isAggregateView() && workspaceReadOnlyReason() ? "Read-only" : "Idle") : label;
  }
  // Full header values stay in the row's name/title when members shrink or drop.
  const header = card?.querySelector(":scope > header");
  if (header) {
    const parts = [isAggregateView() ? "Auto-draining" : "Auto-drain"];
    const hostName = $("auto-drain-target")?.dataset.host;
    if (hostName) parts.push(hostName);
    const phaseText = text?.textContent?.trim();
    if (phaseText) parts.push(phaseText);
    const summary = parts.join(" · ");
    header.setAttribute("aria-label", summary);
    header.title = summary;
    if (pill && phaseText) { pill.setAttribute("aria-label", phaseText); pill.title = phaseText; }
  }
  wireDrainHeaderFit();
  fitDrainHeader();
  const stateKey = `${phase}:${phase === "winding_down" ? running : ""}`;
  if (announcedDrainState !== null && announcedDrainState !== stateKey && !holdDrainAnnouncement
      && !$('auto-drain-operation-feedback')?.matches(".pending, .success, .error")) {
    feedback("auto-drain-operation-feedback", "", `Auto-drain ${label}${phase === "winding_down" ? ` · this window: ${running} still running` : ""}.`);
  }
  announcedDrainState = stateKey;
}

// What each live-agent figure counts. The title is the definition; the visible
// word is only the group.
const LIVE_AGENT_FIGURES = [
  ["pilots", "Agent processes running now that pilot tasks"],
  ["recovery", "Agent processes running now that fix or recover work"],
  ["reviewers", "Agent processes running now that review work"],
];

// A non-negative integer, or null when this payload does not carry the figure.
function liveAgentInteger(live, key) {
  if (!live || typeof live !== "object") return null;
  const value = live[key];
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) return null;
  return value;
}

// "1 reviewer", for each kind of live agent there is one of or more.
function liveAgentWords(payload) {
  return LIVE_AGENT_FIGURES.map(([key]) => {
    const value = liveAgentInteger(payload.live_agents, key);
    return value > 0 ? `${value} ${value === 1 ? key.replace(/s$/, "") : key}` : "";
  }).filter(Boolean);
}

// The three live-agent figures, or null when the payload has no complete
// count object. A missing object leaves the row off; zeros still render.
function liveAgentStats(live, { nonzero = false } = {}) {
  let figures = LIVE_AGENT_FIGURES.map(([key, title]) => {
    const value = liveAgentInteger(live, key);
    return value === null ? null : { key, title, value };
  });
  if (figures.some(figure => figure === null)) return null;
  if (nonzero) figures = figures.filter(figure => figure.value > 0);
  if (!figures.length) return null;
  const stats = el("dl", { class: "drain-window-stats" });
  stats.id = "auto-drain-live";
  for (const figure of figures) {
    const row = el("div", { class: "drain-window-stat", title: figure.title }, [
      el("dt", { text: nonzero && figure.value === 1 ? figure.key.replace(/s$/, "") : figure.key }),
      el("dd", { text: String(figure.value) }),
    ]);
    row.dataset.stat = figure.key;
    stats.appendChild(row);
  }
  // Full counts stay in the row's name/title when members shrink or drop.
  const countSummary = `This window: ${figures.map(figure => `${figure.value} ${figure.key}`).join(", ")}`;
  stats.setAttribute("aria-label", countSummary);
  stats.title = countSummary;
  return stats;
}

// Counts and deadline share one row. Older payloads may omit the counts;
// their deadline still renders, without inventing zero figures.
function autoDrainWindow(payload) {
  const { phase, pulling, capacity } = autoDrainPhase(payload);
  if (pulling || phase === "idle") return null;
  const phone = drainOnPhone();
  const stats = liveAgentStats(payload && payload.live_agents, { nonzero: phone });
  const timeLeft = phase === "draining" && !phone ? autoDrainTimeLeft(capacity.ends_at) : "";
  if (!stats && !timeLeft) return null;
  const row = el("div", { class: "drain-window-summary" }, stats ? [stats] : []);
  if (timeLeft) row.append(el("span", { class: "drain-when", id: "auto-drain-when", text: timeLeft }));
  const summary = [stats?.getAttribute("aria-label"), timeLeft].filter(Boolean).join(" · ");
  row.setAttribute("aria-label", summary);
  row.title = summary;
  return row;
}

// Approval holds belong beside the capacity summary, below the slot bar.
function autoDrainApprovalSummary(payload) {
  const { phase, pulling } = autoDrainPhase(payload);
  if (pulling || phase === "idle") return null;
  const approvals = autoDrainApprovals(payload.approvals);
  if (!approvals || !approvals.reasons.length) return null;
  const summary = el("div", { class: "drain-approval-summary" });
  approvals.reasons.forEach(([reason, count], index) => {
    if (index) summary.append(" · ");
    const label = reason === "warnings" ? "held for pilot warnings" : (reason || "unclassified").replaceAll("_", " ");
    const item = el(reason === "warnings" ? "a" : "span", { text: `${count} ${label}` });
    if (reason === "warnings") {
      item.href = "#tasks?status=proposed&pilot=warnings";
      item.title = "Show proposed tasks with pilot warnings";
    }
    summary.append(item);
  });
  return summary;
}

// The card's last row: the coordinator run (or the replica's pull drain), the
// window's auto-concurrency, and Stop. Its help line follows.
function autoDrainFoot(payload) {
  const { live, capacity, phase, pulling } = autoDrainPhase(payload);
  const runId = pulling ? live.pullRunId : phase === "idle" ? "" : capacity.drain_status_run_id || live.runId;
  if (isAggregateView() && !runId && !drainCheckout(payload).replica) return null;
  const meta = el("div", { class: "drain-foot-meta" });
  meta.id = "auto-drain-run";
  if (runId) meta.appendChild(runLink(runId, selectedWorkspace()?.id, autoDrainShortRunId(runId)));
  const mode = !pulling && phase !== "idle" ? payload.auto_concurrency?.mode : "";
  if (mode) {
    meta.appendChild(el("span", {
      class: "drain-foot-concurrency",
      text: `auto-concurrency ${mode}`,
      title: `Auto-concurrency: ${mode} (${payload.auto_concurrency.source}).`,
    }));
  }
  const stop = autoDrainStopButton(payload);
  // With no window and nothing to stop, a phone draws no empty footer band.
  if (drainOnPhone() && !meta.childElementCount && !stop) return null;
  return el("div", { class: "drain-foot" }, [
    el("div", { class: "drain-foot-row" }, [meta, stop]),
    autoDrainStopNote(payload),
  ]);
}

// A queued window's length: `for_seconds` 0 is a single pass.
function autoDrainWindowLength(seconds) {
  const total = Number(seconds);
  if (!Number.isFinite(total) || total <= 0) return "single pass";
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  if (!hours) return minutes ? `${minutes}m window` : `${total}s window`;
  return `${hours}h${minutes ? ` ${String(minutes).padStart(2, "0")}m` : ""} window`;
}

// Windows started while another runs wait to start (one coordinator per
// workspace). Each is listed under the live window with what it will admit,
// when it starts and, when its start lacked every Claude credential, the
// Claude crews in its window that will run without one. Null when none wait,
// so the card is unchanged.
function autoDrainQueued(payload) {
  const capacity = payload.capacity || {};
  const queued = (Array.isArray(capacity.queued_drains) ? capacity.queued_drains : []).filter(drain => drain?.run_id);
  if (!queued.length) return null;
  const section = el("section", { class: "drain-queued" });
  section.id = "auto-drain-queued";
  section.setAttribute("aria-label", "Queued windows");
  section.append(el("h4", { class: "drain-queued-title", text: `Queued · ${autoDrainPlural(queued.length, "window")}` }));
  const list = el("ul", { class: "drain-queued-list" });
  for (const drain of queued) list.append(autoDrainQueuedRow(payload, drain));
  section.append(list);
  return section;
}

// A queued drain's wait, read from its own `wait_reason` and `blocking_run_id`
// as `orbit run readiness` reads them. Only a drain blocked by the live window
// itself waits for that window's end (`startsAfterLive`); any other blocker is
// named by its run ID alone, so the live window and its deadline never describe
// a different drain.
function autoDrainQueuedWait(capacity, drain) {
  const blocker = drain.blocking_run_id ? String(drain.blocking_run_id) : "";
  const live = capacity.drain_run_id ? String(capacity.drain_run_id) : "";
  const behind = (suffix = "") => ({ state: `Waiting behind ${autoDrainShortRunId(blocker)}${suffix}`, title: blocker });
  switch (drain.wait_reason) {
    case "live_predecessor":
      if (blocker && blocker === live) return { state: "Waiting for the live window", startsAfterLive: true };
      return blocker ? behind() : { state: "Liveness unknown" };
    case "slot_free":
      return { state: "Slot free, starting" };
    case "stalled_launcher":
      return { state: "Launcher stopped before starting" };
    default:
      return blocker ? behind(", liveness unknown") : { state: "Liveness unknown" };
  }
}

function autoDrainQueuedRow(payload, drain) {
  const capacity = payload.capacity || {};
  const runId = String(drain.run_id);
  const wait = autoDrainQueuedWait(capacity, drain);
  const row = el("li", { class: "drain-queued-row" });
  row.dataset.runId = runId;
  const head = el("div", { class: "drain-queued-head" }, [
    runLink(runId, selectedWorkspace()?.id, autoDrainShortRunId(runId)),
    el("span", { class: "drain-queued-state", text: wait.state, title: wait.title }),
    isAggregateView() || boardDrainHost ? null : autoDrainQueuedCancel(payload, runId),
  ]);
  const crews = Array.isArray(drain.allowed_crews) && drain.allowed_crews.length ? drain.allowed_crews.join(", ") : "all crews";
  const facts = el("div", { class: "drain-queued-facts" }, [
    ["ceiling", `${drain.max_active_leaf_runs ?? "default"} parallel`],
    ["completion", drain.completion === "done" ? "completes to done" : "completes to review"],
    ["crews", crews],
    ["window", autoDrainWindowLength(drain.for_seconds)],
  ].map(([key, text]) => {
    const fact = el("span", { class: "drain-queued-fact", text });
    fact.dataset.field = key;
    return fact;
  }));
  row.append(head, facts);
  if (wait.startsAfterLive) {
    const left = autoDrainTimeLeft(capacity.ends_at);
    const ends = Date.parse(capacity.ends_at || "");
    row.append(el("div", {
      class: "drain-queued-start",
      text: `Starts when ${autoDrainShortRunId(String(capacity.drain_run_id))} ends${left && left !== "window closed" ? ` · ${left}` : ""}`,
      title: Number.isFinite(ends) ? `The live window closes ${formatDateTime(capacity.ends_at)}` : "",
    }));
  }
  const unset = Array.isArray(drain.env_pass_unset) ? drain.env_pass_unset.filter(Boolean) : [];
  const uncredentialed = Array.isArray(drain.uncredentialed_crews) ? drain.uncredentialed_crews.filter(Boolean) : [];
  if (uncredentialed.length) {
    const flag = el("div", {
      class: "drain-queued-flag",
      text: `No Claude credential for ${uncredentialed.join(", ")}: this window was started without ${unset.join(", ")}.`,
    });
    flag.setAttribute("role", "note");
    row.append(flag);
  } else if (unset.length) {
    row.append(el("div", { class: "drain-queued-env", text: `Started without ${unset.join(", ")}` }));
  }
  return row;
}

// Cancels this queued run alone through the run cancel path; a never-started
// window has admitted nothing, and the live window is not touched. The request
// is queued-only: a window that started after this card rendered is refused
// (409) by the server and keeps running.
function autoDrainQueuedCancel(payload, runId) {
  const key = `auto-drain:cancel-queued:${runId}`;
  const refusal = workspaceReadOnlyReason();
  const pending = pendingOperations.has(key);
  const button = el("button", {
    class: "operation-button drain-queued-cancel",
    text: pending ? "Cancelling…" : "Cancel",
    "aria-description": refusal || `Cancel queued window ${runId} before it starts`,
  });
  button.type = "button";
  button.dataset.drainFocus = `cancel-queued:${runId}`;
  button.setAttribute("aria-label", `Cancel queued window ${runId}`);
  button.disabled = Boolean(refusal) || pending;
  button.addEventListener("click", async () => {
    const visit = captureWorkspaceVisit();
    if (pendingOperations.has(key)) return;
    const workspace = selectedWorkspace();
    if (!window.confirm(`Cancel queued window ${runId}? It has not started and has admitted no work; the live window keeps running.\n\nWorkspace "${workspace?.name || workspace?.id}"`)) return;
    pendingOperations.add(key);
    feedback("auto-drain-operation-feedback", "pending", `Cancelling queued window ${runId}…`);
    renderAutoDrain(payload);
    try {
      const result = await postJson(visit.path(`/api/runs/${encodeURIComponent(runId)}/cancel`), { reason: null, force: false, queued_only: true });
      if (!visit.isCurrent()) return;
      feedback("auto-drain-operation-feedback", "success", result?.outcome === "already_terminal"
        ? `Queued window ${runId} had already ended.`
        : `Queued window ${runId} cancelled.`);
      await refreshDrainAfterAction();
    } catch (error) {
      if (!visit.isCurrent()) return;
      feedback("auto-drain-operation-feedback", "error", error.status === 409
        ? `Queued window ${runId} has already started, so it was not cancelled. Stop it from the live window's controls if you mean to.`
        : writeFailureText(error, `Cancelling queued window ${runId} failed: ${error.message}`));
      if (error.status === 409) await refreshDrainAfterAction();
    } finally {
      pendingOperations.delete(key);
      if (operationsState.lastAutoDrain) renderAutoDrain(operationsState.lastAutoDrain);
    }
  });
  return button;
}

// Whether the live window was started with approve-proposed, and what its
// passes have done so far. The payload's `approvals` reports the status
// drain's own input; findings live on each task. The `pilot_running` hold is
// left out: the live-agent figures above already count running pilots, so
// listing it again would duplicate that row from a different count source.
function autoDrainApprovals(approvals) {
  if (!approvals || approvals.enabled !== true) return null;
  const reasons = Object.entries(approvals.held_by_reason || {})
    .filter(([reason]) => reason !== "pilot_running");
  return {
    reasons,
  };
}

// Run and task links follow the host the card is showing, including a
// modified click or a new tab. The owner's own board leaves them on the rail.
function retargetDrainLinks(body, scope) {
  const hostName = scope?.hostName;
  const workspaceId = scope?.workspace?.id;
  if (!hostName || !workspaceId) return;
  for (const anchor of body.querySelectorAll("a[href]")) {
    // The backlog forecast line keeps its own (rail) scope; see placeBacklogForecast.
    if (anchor.dataset.drainScope === "rail") continue;
    const url = new URL(anchor.href, window.location.href);
    if (url.origin !== window.location.origin) continue;
    url.searchParams.set("host", hostName);
    url.searchParams.set("workspace", workspaceId);
    url.searchParams.delete("workspaces");
    anchor.href = url.href;
    anchor.addEventListener("click", event => event.stopImmediatePropagation(), { capture: true });
  }
}

function renderUnreachableDrain(payload) {
  const body = $("auto-drain-body");
  if (!body) return;
  body.textContent = "";
  delete body.dataset.drainFollower;
  renderAutoDrainHead(payload);
  body.append(drainOnPhone() ? drainPhoneNow(payload, null) : el("p", { class: "operations-readonly-note", text: "Unreachable. This host stays registered and is checked again later." }));
  clearStartCard("auto-drain-quick-start");
}

// The status card reads top to bottom: the live window's figures and deadline
// (`autoDrainWindow`), the slots it competes for and why nothing more starts,
// any provider or crew hold, the last admission forecast, the run and Stop,
// the queued windows, then the backlog forecast summary, which is read last so
// it moves nothing above it [ORB-31466]. Start a window is its own card,
// hidden in a read-only view.
function renderAutoDrain(payload, generation = drainScopeGeneration) {
  const scope = aggregateDrainScopes.get(payload) || null;
  if (generation !== drainScopeGeneration || scope?.isCurrent() === false) return;
  noteDrainAnswer(payload, scope);
  tellDrainListeners({ payload, scope });
  if (payload?.host_unreachable) {
    operationsState.lastAutoDrain = payload;
    setDrainReadiness({});
    renderUnreachableDrain(payload);
    return;
  }
  operationsState.lastAutoDrain = payload;
  // A scoped card (All workspaces, or a follower on the owner's board) is that
  // host's drain, not the task list's readiness snapshot.
  setDrainReadiness(scope ? {} : payload);
  const body = $("auto-drain-body");
  if (!body) return;
  // A poll or a control click rebuilds both cards; keep keyboard focus on the
  // control that had it.
  const focusKey = document.activeElement?.dataset?.drainFocus;
  const forecastFocus = captureBacklogForecastFocus(body);
  body.textContent = "";
  // A card scoped to another host tells the rail-scoped backlog line so.
  if (scope?.hostName && !isAggregateView()) body.dataset.drainFollower = scope.hostName;
  else delete body.dataset.drainFollower;
  renderAutoDrainHead(payload);
  const phone = drainOnPhone();
  const now = phone ? drainPhoneNow(payload, scope) : null;
  const reasons = autoDrainReasons(payload, scope?.refusal);
  const holds = [
    // A phone's sentence says these, and keeps the rest behind its hint.
    phone ? null : autoDrainIntentNote(payload),
    phone ? null : autoDrainThrottleLine(payload.capacity),
    autoDrainProviderLimitNote(payload.provider_limits),
    autoDrainProviderAuth(payload.provider_auth_failures, {
      workspaceId: scope?.workspace?.id || selectedWorkspace()?.id || "",
    }),
    drainCrewNote(payload),
    drainPilotNote(payload),
    drainTaskPilotOffNote(payload),
  ].filter(Boolean);
  // A follower scope keeps Start and Stop on the card, disabled, the way All
  // workspaces does. Only the board's own read-only reason replaces the body.
  if (reasons.submit && !isAggregateView() && !scope) {
    body.append(...[now, autoDrainWindow(payload), autoDrainForecast(payload), ...holds, autoDrainQueued(payload)].filter(Boolean), el("div", { class: "operations-readonly-note", text: reasons.submit }));
    retargetDrainLinks(body, scope);
    renderAutoDrainStart(payload, reasons);
    if (focusKey) document.querySelector?.(`[data-drain-focus="${focusKey}"]`)?.focus();
    // Last, so the optional summary's settle moves nothing above it [ORB-31466].
    placeBacklogForecast(body);
    restoreBacklogForecastFocus(body, forecastFocus);
    refreshDrainPhone(payload, scope);
    return;
  }
  body.append(...[
    now,
    // On a phone the live agents join the slot bar's words.
    phone ? null : autoDrainWindow(payload),
    autoDrainCapacity(payload.capacity || {}, autoDrainCounts(payload), autoDrainBlocked(payload).length, { pull: drainCheckout(payload).replica, approvalSummary: autoDrainApprovalSummary(payload), phone, agents: phone ? liveAgentWords(payload) : [] }),
    ...holds,
    autoDrainForecast(payload),
    autoDrainFoot(payload),
    autoDrainQueued(payload),
  ].filter(Boolean));
  retargetDrainLinks(body, scope);
  if (!isAggregateView() || scope) renderAutoDrainStart(payload, reasons);
  else clearStartCard("auto-drain-quick-start");
  if (focusKey) document.querySelector?.(`[data-drain-focus="${focusKey}"]`)?.focus();
  // Last, so the optional summary's settle moves nothing above it [ORB-31466].
  placeBacklogForecast(body);
  restoreBacklogForecastFocus(body, forecastFocus);
  refreshDrainPhone(payload, scope);
}

// Since when and the runs in flight land after the card; only their section
// is drawn again, and keeps the focus it had.
function refreshDrainPhone(payload, scope) {
  refreshDrainPhoneFacts(payload, scope, () => {
    const body = $("auto-drain-body");
    const old = body?.querySelector(":scope > .drain-now");
    if (!old || operationsState.lastAutoDrain !== payload) return;
    const focusKey = old.contains(document.activeElement) ? document.activeElement.dataset.drainFocus : null;
    const section = drainPhoneNow(payload, scope);
    old.replaceWith(section);
    retargetDrainLinks(section, scope);
    if (focusKey) section.querySelector(`[data-drain-focus="${focusKey}"]`)?.focus();
  });
}

function clearStartCard(id) {
  const body = $(`${id}-body`);
  if (body) body.textContent = "";
  const card = $(id);
  if (card) card.hidden = true;
}

// The shared panel reset clears the body and shows Loading. The phase pill
// and its dot sit outside that body, so clear them
// here or the previous host's drain stays on the card until the next paint.
function clearDrainChrome() {
  const card = $("auto-drain-panel");
  if (card) {
    delete card.dataset.drainState;
    const title = card.querySelector(".drain-title");
    if (title) title.textContent = "Auto-drain";
  }
  const pill = $("auto-drain-phase");
  if (pill) delete pill.dataset.drainState;
  const dot = $("auto-drain-dot");
  if (dot) dot.className = "drain-dot";
  const text = $("auto-drain-phase-label");
  if (text) text.textContent = "—";
}

registerOperationsReset(() => {
  drainScopeGeneration += 1;
  announcedDrainState = null;
  aggregateDrainHost = null;
  aggregateDrainWorkspace = null;
  chosenAggregateHost = null;
  chosenAggregateWorkspace = null;
  boardDrainHost = null;
  chosenBoardHost = null;
  chosenBoardWorkspace = null;
  $("auto-drain-target")?.remove();
  clearDrainChrome();
  updateDrainIndicators("idle", "idle");
  repaintRailDrainFromFleet();
  clearStartCard("auto-drain-quick-start");
  tellDrainListeners(null);
});

// How long a drain panel waits for every host before it paints the hosts that
// answered: the all-workspaces panel, and a concrete board's remembered follower.
// The owner's own board does not wait for the fleet.
const FLEET_SETTLE_MS = 3000;

function fetchAndRenderAutoDrain({ detailTaskId = null, forecast = true } = {}) {
  const generation = drainScopeGeneration;
  const workspace = selectedWorkspace();
  if (!workspace) {
    const token = ++operationsState.aggregateFleetToken;
    const revision = getWorkspaceRevision();
    const guard = () => generation === drainScopeGeneration && token === operationsState.aggregateFleetToken && revision === getWorkspaceRevision() && !selectedWorkspace();
    // Key the panel by drainScopeGeneration rather than the lazily-resolved
    // default host/workspace, so resolving defaults on the first paint does
    // not look like a scope change and blank the card on the next 30 s poll.
    return requestPanel("auto-drain-body", `aggregate:${generation}`, async () => {
      const fleet = await loadFleetSnapshot({ refreshWhenStale: true, settleMs: FLEET_SETTLE_MS });
      if (!guard()) return null;
      const options = aggregateWorkspaceOptions(fleet);
      const rememberedWorkspace = rememberedAggregateWorkspace();
      const liveDefault = options.find(option => (fleet.items || []).some(row => row.workspace_id === option.id && !row.error && LIVE_DRAIN_PHASES.includes(row.phase)));
      aggregateDrainWorkspace = options.some(option => option.id === rememberedWorkspace)
        ? rememberedWorkspace
        : (liveDefault || options[0])?.id || null;
      // This select lists the selected host's owned workspaces, so that host
      // is each one's owner whenever no healthy fleet row says otherwise.
      const catalogHost = boardHostName();
      const groups = options.map(option => ({ id: option.id, name: option.name, hosts: aggregateWorkspaceHosts(fleet, option.id, catalogHost) }));
      const ordered = (groups.find(group => group.id === aggregateDrainWorkspace)?.hosts || []).map(entry => entry.host);
      // A remembered host applies only to the workspace it was picked with. One
      // missing from this paint's list (its fleet read is briefly unreachable)
      // shows the owner for now and stays stored.
      const rememberedHost = aggregateDrainWorkspace === rememberedWorkspace ? rememberedAggregateHost() : null;
      aggregateDrainHost = ordered.includes(rememberedHost) ? rememberedHost : ordered[0] || null;
      paintDrainTargetSelect(groups, aggregateDrainWorkspace && aggregateDrainHost ? { workspaceId: aggregateDrainWorkspace, host: aggregateDrainHost } : null);
      if (!aggregateDrainWorkspace || !aggregateDrainHost) return { capacity: { drain_phase: "idle" } };
      const chosenWorkspace = options.find(option => option.id === aggregateDrainWorkspace);
      if (!chosenWorkspace) return { capacity: { drain_phase: "idle" } };
      // Idle hosts need readiness too: checkout and owner information are
      // required to start the same window their concrete board would.
      return loadScopedDrainReadiness({
        fleet, workspace: chosenWorkspace, hostName: aggregateDrainHost, generation, mode: "aggregate", stillCurrent: guard,
      });
    }, payload => {
      if (guard() && payload) renderAutoDrain(payload, generation);
    }, "auto-drain-phase-label").catch(error => {
      if (guard()) {
        // Retire any retained controls too: a failed connection/readiness
        // refresh cannot leave a write enabled with stale authority.
        retireFailedDrainReadiness();
        tellDrainListeners({ failure: { error, hostName: aggregateDrainHost, workspaceId: aggregateDrainWorkspace } });
        drainPhoneUnanswered($("auto-drain-body"), error, aggregateDrainHost, aggregateDrainWorkspace);
      }
      throw error;
    });
  }
  const visit = captureWorkspaceVisit();
  const remembered = rememberedBoardHost(workspace.id);
  // The owner's panel key stays the readiness path, so a poll does not reset
  // the card. A remembered follower is a different read and resets on switch.
  const panelScope = remembered ? `board:${workspace.id}:${remembered}` : "/api/workflows/auto/readiness";
  const fleet = loadFleetSnapshot({ refreshWhenStale: false });
  const readiness = requestPanel("auto-drain-body", panelScope, async () => {
    if (!remembered) {
      if (generation !== drainScopeGeneration) return null;
      boardDrainHost = null;
      void fleet.then(snapshot => {
        if (generation !== drainScopeGeneration || selectedWorkspace()?.id !== workspace.id) return;
        paintConcreteHostSelect(snapshot, workspace);
      }).catch(error => console.error(error));
      return fetchJson(drainReadinessPath(null, null, detailTaskId));
    }
    // Bounded, so a host that does not answer cannot hold the panel. A follower
    // whose row has not landed by then resolves to the owner below.
    const snapshot = await loadFleetSnapshot({ refreshWhenStale: false, settleMs: FLEET_SETTLE_MS });
    if (generation !== drainScopeGeneration) return null;
    const resolved = paintConcreteHostSelect(snapshot, workspace);
    if (!resolved?.follower) {
      boardDrainHost = null;
      return fetchJson(drainReadinessPath(null, null, detailTaskId));
    }
    boardDrainHost = resolved.selected;
    return loadScopedDrainReadiness({
      fleet: snapshot,
      workspace,
      hostName: resolved.selected,
      generation,
      mode: "board",
      stillCurrent: () => generation === drainScopeGeneration && selectedWorkspace()?.id === workspace.id && boardDrainHost === resolved.selected,
    });
  }, payload => {
    if (payload && generation === drainScopeGeneration) renderAutoDrain(payload, generation);
  }, "auto-drain-phase-label").catch(error => {
    if (detailTaskId && visit.isCurrent() && generation === drainScopeGeneration && !boardDrainHost) {
      setDrainReadinessFailure({ id: detailTaskId, workspace_id: workspace.id }, error.message || String(error));
    }
    // Asked before the retire below, which moves the generation on.
    const current = generation === drainScopeGeneration && visit.isCurrent();
    if (remembered && current) retireFailedDrainReadiness();
    if (current) {
      tellDrainListeners({ failure: { error, hostName: boardDrainHost, workspaceId: workspace.id } });
      drainPhoneUnanswered($("auto-drain-body"), error, boardDrainHost, workspace.id);
    }
    throw error;
  });
  // The optional summary paints itself and contains its failures. A slow
  // forecast must not delay dashboard refresh or release of action controls.
  // The Tasks page's 30 s tick leaves it to the page's slow reads.
  if (forecast) void refreshBacklogForecast();
  // The fleet read covers every registered host, so one that does not answer
  // would hold the dashboard status on "fetching…" for its whole timeout. The
  // owner's panel needs only its own readiness, and a remembered follower waits
  // at most FLEET_SETTLE_MS. The host select and Fleet views paint from the
  // snapshot as it lands, and an unreachable host shows there.
  fleet.catch(error => console.error(error));
  return readiness.then(() => {});
}


phoneRows.addEventListener("change", () => {
  if (operationsState.lastAutoDrain) renderAutoDrain(operationsState.lastAutoDrain);
});

configureOperationsDrainControls({
  scope: payload => aggregateDrainScopes.get(payload) || null,
  render: renderAutoDrain,
  fetch: () => {
    // Action refreshes replace the shared snapshot just like a poll. Keep
    // the selected task in it even when it is outside the bounded backlog.
    const selectedTask = !taskState.pinnedExternalTask
      ? taskList(taskState.paneContext).find(task => task.id === taskState.selectedTaskId)
      : null;
    const detailTaskId = ["proposed", "backlog"].includes(selectedTask?.status) ? selectedTask.id : null;
    return fetchAndRenderAutoDrain({ detailTaskId });
  },
  holdAnnouncement: held => { holdDrainAnnouncement = held; },
});

// Readiness refreshes on every page to feed the chip and task readiness;
// `forecast: false` skips the backlog forecast read.
export async function fetchAndRenderAutoDrainPane({ detailTaskId = null, forecast = true } = {}) {
  await fetchAndRenderAutoDrain({ detailTaskId, forecast });
}
