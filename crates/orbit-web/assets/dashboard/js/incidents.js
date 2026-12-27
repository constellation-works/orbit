// Orbit dashboard Health › Incidents [ORB-10871, ORB-15221].
//
// A raw failed audit row is evidence; an incident is one problem. The page
// answers "which failures are happening, how often, and since when":
//
// - class tiles count each failure class over the window and pick the class
//   the list shows (the server filters by class before its row limit);
// - the list rolls a signature up across runs and draws each one's first to
//   last sighting on an axis shared by every row and the selected window;
// - by default it groups signatures under the cause the server derived from
//   their structured evidence [ORB-15434], so one failure seen at several
//   surfaces reads as one problem; By signature restores the flat list;
// - the detail panel shows the selected signature's full message, its runs
//   and its underlying audit events, and links out to both.
//
// The header selects the window; the footer states any list cap. The
// grouping signature is an internal key: it decides which rows roll up and
// which other signatures share a message, but it is never shown as one.
// Counts stay per signature: a cause header counts signatures, never runs or
// events added across them.

import { currentHostToken, incidentClassLabel, INCIDENT_CLASS_TITLES, auditActorLabel, el, fetchJson, syncNodes, getWindow, setWindow, notifyScopeChange, DASHBOARD_WINDOWS, getWorkspace, getHost, getWorkspaceRevision, onWorkspaceChange, syncWindowTabState, windowControlNode, wireWindowSelector, formatAge, formatDateTime, bindRunLink, bindTaskLink, makeCopyButton, truncate } from './common.js';
import { navigateToDrilldown } from './audit.js';
import { createFilterFold } from './filter-fold.js';

const $ = (id) => document.getElementById(id);

const CLASS_ORDER = ["unexpected", "expected", "denied", "diagnostic", "deferred"];
// The class counts share one line on a phone, under these names.
const CLASS_SHORT = { unexpected: "failures", expected: "refusals", denied: "denials", diagnostic: "diagnostics", deferred: "deferred" };
const CLASS_NAMES = {
  unexpected: "Unexpected failure",
  expected: "Expected refusal",
  denied: "Policy denial",
  diagnostic: "Lifecycle diagnostic",
  deferred: "Deferred, not failed",
};
// The shared dashboard windows this page offers, plus 6h, which only it
// offers. 6h is kept here rather than in the shared scope, so it never
// reaches views whose endpoints only know the shared windows.
const INCIDENT_WINDOWS = ["1h", "6h", "24h", "7d"];
const MINUTE_MS = 60 * 1000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;
const INCIDENT_PAGE = 50;
const INCIDENT_PAGE_MAX = 200;
// Signatures listed before the rest sit behind a control, so the pane stays
// about two screens tall however many failures the window holds.
const SIGNATURE_LIST_MAX = 12;
const RELATED_MAX = 5;
// How each cause basis reads after "Grouped by", so a wrong merge can be
// traced to the evidence that made it.
const CAUSE_BASIS_PHRASES = {
  step_code: "the same step and structured code",
  step_message: "the same step and message",
  code: "the same structured code",
};
const GROUP_MODES = [["cause", "By cause"], ["signature", "By signature"]];

let incidentClass = "unexpected";
let windowOverride = null;
let searchQuery = "";
// On a phone the window and the grouping fold behind one button in the header.
let filterFold = null;
let groupMode = "cause";
let selectedKey = null;
let signaturesExpanded = false;
let runsOpen = false;
let evidenceOpen = false;
let lastPayload = null;
let lastPayloadHost = null;
let lastCtx = {};
let layout = null;
// Full messages loaded for the detail panel, by host, workspace and audit row.
// Bounded so a long session cannot accumulate message bodies indefinitely.
const FULL_MESSAGE_CACHE_LIMIT = 50;
const fullMessageLoads = new Map();

function cacheFullMessage(key, value) {
  fullMessageLoads.delete(key);
  fullMessageLoads.set(key, value);
  while (fullMessageLoads.size > FULL_MESSAGE_CACHE_LIMIT) {
    fullMessageLoads.delete(fullMessageLoads.keys().next().value);
  }
}

onWorkspaceChange(() => {
  fullMessageLoads.clear();
  lastPayload = null;
  lastPayloadHost = null;
});

export function getIncidentClass() { return incidentClass; }

/// The window the incidents request covers: the shared dashboard window,
/// unless this page picked 6h since the shared window last changed.
export function getIncidentWindow() {
  if (windowOverride && windowOverride.base === getWindow()) return windowOverride.value;
  windowOverride = null;
  return getWindow();
}

function hasCtx(ctx, key) {
  return ctx && typeof ctx[key] === "function";
}

function asCount(value) {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function plural(count, noun) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

function eventCountLabel(value) {
  return plural(asCount(value), "event");
}

function number(value) {
  return asCount(value).toLocaleString("en-US");
}

function windowPhrase(window) {
  return window === "all" ? "over all time" : `in ${window}`;
}

// ===== Messages. A row with no recorded message says so rather than showing
// the grouping signature (`unexpected|role=…|msg=…`).

const TRAILING_ELLIPSIS = /(?:…|\.\.\.)\s*$/;

function recordedMessage(row) {
  return typeof row.message === "string" ? row.message.trim() : "";
}

function incidentMessageText(row) {
  return recordedMessage(row) || `${row.surface || "unknown surface"} failed; no message recorded`;
}

// The feed bounds every message and flags a cut one `truncated` [ORB-15527];
// `message_event_id` names the audit row the detail panel loads it from. A
// message that ends in an ellipsis was cut before it was stored. The server
// recovers complete copies before bounding the evidence preview; consider
// those messages across runs, plus preview rows from older servers.
function fullMessage(incidents) {
  const sample = incidents[0];
  const recorded = recordedMessage(sample);
  if (!recorded) return { text: incidentMessageText(sample), recorded: false, truncated: false };
  if (sample.truncated === true) {
    const eventId = Number.isSafeInteger(sample.message_event_id) && sample.message_event_id > 0 ? sample.message_event_id : null;
    return { text: recorded, recorded: true, truncated: true, eventId };
  }
  if (!TRAILING_ELLIPSIS.test(recorded)) return { text: recorded, recorded: true, truncated: false };
  const stem = recorded.replace(TRAILING_ELLIPSIS, "");
  for (const incident of incidents) {
    for (const event of [incident, ...incidentEvents(incident)]) {
      const message = recordedMessage(event);
      if (message.length > stem.length && message.startsWith(stem) && !TRAILING_ELLIPSIS.test(message)) {
        if (event.truncated === true) {
          const sourceId = event === incident ? event.message_event_id : event.id;
          const eventId = Number.isSafeInteger(sourceId) && sourceId > 0 ? sourceId : null;
          return { text: message, recorded: true, truncated: true, eventId };
        }
        return { text: message, recorded: true, truncated: false };
      }
    }
  }
  return { text: recorded, recorded: true, truncated: true };
}

// A row title is the message's first line; the detail panel shows all of it.
function headline(text) {
  const first = String(text).split("\n").find(line => line.trim()) || String(text);
  return first.trim();
}

// The normalized message part of a signature, for "same message" matching.
function signatureMessage(incident) {
  const signature = typeof incident.signature === "string" ? incident.signature : "";
  const index = signature.indexOf("|msg=");
  return index >= 0 ? signature.slice(index + 5).trim() : "";
}

function incidentEvents(incident) {
  if (Array.isArray(incident.events) && incident.events.length) return incident.events;
  return [
    ...(Array.isArray(incident.sample_events) ? incident.sample_events : []),
    ...((Array.isArray(incident.propagation) ? incident.propagation : [])
      .flatMap((link) => Array.isArray(link.sample_events) ? link.sample_events : [])),
  ];
}

// ===== Cross-run rollup [ORB-15221]. The store keys an incident by (run
// scope, signature), so the same failure in a later run is a new incident.
// The signature is that shared identity. An incident with no signature stays
// on its own: grouping those would merge rows the server could not identify.

function incidentGroupKey(incident) {
  const signature = typeof incident.signature === "string" ? incident.signature.trim() : "";
  if (!signature) return "";
  return `${incident.class || "unexpected"}|${signature}`;
}

// The cause the server derived for an incident [ORB-15434]. An older server
// sends none, and each signature is then its own cause.
function incidentCause(incident) {
  const cause = incident && incident.cause;
  if (!cause || typeof cause.key !== "string" || !cause.key) return null;
  return {
    key: cause.key,
    label: typeof cause.label === "string" ? cause.label : "",
    basis: typeof cause.basis === "string" ? cause.basis : "signature",
  };
}

// A cause backed by a step or code. The signature fallback groups nothing.
function structuredCause(group) {
  return group.cause && CAUSE_BASIS_PHRASES[group.cause.basis] ? group.cause : null;
}

function causeBasisText(group) {
  const cause = structuredCause(group);
  if (!cause) return "Grouped by its own signature: no step or structured code was recorded.";
  return `Grouped by ${CAUSE_BASIS_PHRASES[cause.basis]}: ${cause.label}`;
}

function incidentInstant(incident, field) {
  const time = Date.parse(incident[field] || "");
  return Number.isFinite(time) ? time : null;
}

function incidentRunIds(incident) {
  if (!Array.isArray(incident.run_ids)) return [];
  return incident.run_ids
    .map(id => (id == null ? "" : String(id).trim()))
    .filter(Boolean);
}

function distinctRunCount(incidents) {
  const ids = new Set();
  for (const incident of incidents) {
    for (const id of incidentRunIds(incident)) ids.add(id);
  }
  return ids.size;
}

function recurrenceCountLabel(incidents) {
  const runs = distinctRunCount(incidents);
  if (runs >= 2) return `${runs} runs`;
  if (runs === 1) return `${incidents.length} incidents · 1 run`;
  return `${incidents.length} incidents`;
}

function formatCadence(ms) {
  if (!Number.isFinite(ms) || ms <= 0) return "";
  if (ms >= DAY_MS * 0.75) {
    const days = Math.max(1, Math.round(ms / DAY_MS));
    if (Math.abs(ms - days * DAY_MS) <= 30 * MINUTE_MS) return `every ${days} d`;
  }
  if (ms >= HOUR_MS * 0.75) {
    const hours = Math.max(1, Math.round(ms / HOUR_MS));
    if (Math.abs(ms - hours * HOUR_MS) <= 90 * 1000) return `every ${hours} h`;
  }
  if (ms >= MINUTE_MS * 0.75) {
    const minutes = Math.max(1, Math.round(ms / MINUTE_MS));
    return `every ${minutes} min`;
  }
  return `every ${Math.max(1, Math.round(ms / 1000))} s`;
}

function medianGap(gaps) {
  const mid = Math.floor(gaps.length / 2);
  if (gaps.length % 2 === 1) return gaps[mid];
  return (gaps[mid - 1] + gaps[mid]) / 2;
}

// Cadence is the median gap between fires. A spread within 25% of that median
// reads as a schedule (`every 20 min`); a wider spread is qualified.
function cadenceLabel(incidents) {
  const times = incidents
    .map(incident => incidentInstant(incident, "last_ts") ?? incidentInstant(incident, "first_ts"))
    .filter(time => time != null)
    .sort((a, b) => a - b);
  const gaps = [];
  for (let index = 1; index < times.length; index += 1) {
    const gap = times[index] - times[index - 1];
    if (gap > 0) gaps.push(gap);
  }
  if (gaps.length === 0) return "";
  gaps.sort((a, b) => a - b);
  const median = medianGap(gaps);
  const phrase = formatCadence(median);
  if (!phrase) return "";
  const tight = gaps[0] >= median * 0.75 && gaps[gaps.length - 1] <= median * 1.25;
  return tight ? phrase : phrase.replace(/^every /, "about every ");
}

function sharedIncidentActor(incidents) {
  const actors = [...new Set(incidents.map(incident => (typeof incident.actor === "string" ? incident.actor : "")))];
  return actors.length === 1 ? actors[0] : null;
}

function actorLabel(incidents) {
  const actor = sharedIncidentActor(incidents);
  if (actor == null) return "several actors";
  return actor ? auditActorLabel(actor) : "unknown actor";
}

function groupBounds(incidents) {
  let first = null;
  let last = null;
  for (const incident of incidents) {
    const start = incidentInstant(incident, "first_ts") ?? incidentInstant(incident, "last_ts");
    const end = incidentInstant(incident, "last_ts") ?? incidentInstant(incident, "first_ts");
    if (start != null && (!first || start < first.time)) first = { time: start, text: incident.first_ts || incident.last_ts };
    if (end != null && (!last || end > last.time)) last = { time: end, text: incident.last_ts || incident.first_ts };
  }
  return { first, last };
}

/// One list row per signature, newest last-seen first. Each run of a recurring
/// signature stays its own incident beneath it, newest first.
function groupIncidents(incidents) {
  const groups = [];
  const byKey = new Map();
  incidents.forEach((incident, index) => {
    const key = incidentGroupKey(incident);
    if (!key) {
      groups.push({ key: `single:${incident.incident_id || index}`, incidents: [incident], order: index });
      return;
    }
    let group = byKey.get(key);
    if (!group) {
      group = { key: `signature:${key}`, incidents: [], order: index };
      byKey.set(key, group);
      groups.push(group);
    }
    group.incidents.push(incident);
  });
  for (const group of groups) {
    group.incidents.sort((a, b) => {
      const byTime = (incidentInstant(b, "last_ts") || 0) - (incidentInstant(a, "last_ts") || 0);
      if (byTime !== 0) return byTime;
      return String(a.incident_id || "").localeCompare(String(b.incident_id || ""));
    });
    const sample = group.incidents[0];
    const bounds = groupBounds(group.incidents);
    const message = fullMessage(group.incidents);
    Object.assign(group, {
      recurring: group.incidents.length > 1,
      sample,
      cls: sample.class || "unexpected",
      first: bounds.first ? bounds.first.text : "",
      last: bounds.last ? bounds.last.text : "",
      firstMs: bounds.first ? bounds.first.time : null,
      lastMs: bounds.last ? bounds.last.time : null,
      events: group.incidents.reduce((sum, incident) => sum + asCount(incident.event_count), 0),
      runs: distinctRunCount(group.incidents),
      message,
      title: headline(message.text),
      sameMessage: signatureMessage(sample) || (message.recorded ? message.text : ""),
      // The newest incident's, as for the title: a signature is filed under
      // the cause it is failing with now.
      cause: incidentCause(sample),
    });
  }
  return groups.sort((a, b) => (b.lastMs ?? 0) - (a.lastMs ?? 0) || a.order - b.order);
}

/// Signature groups under their shared cause. Groups arrive newest first, so
/// each cause sorts by its newest signature and lists its signatures newest
/// first.
function groupCauses(groups) {
  const causes = [];
  const byKey = new Map();
  for (const group of groups) {
    const key = group.cause ? `cause:${group.cause.key}` : `own:${group.key}`;
    let cause = byKey.get(key);
    if (!cause) {
      cause = { key, groups: [] };
      byKey.set(key, cause);
      causes.push(cause);
    }
    cause.groups.push(group);
  }
  return causes;
}

function causeSiblings(group, groups) {
  const cause = structuredCause(group);
  if (!cause) return [];
  return groups.filter(other => other.key !== group.key && other.cause && other.cause.key === cause.key);
}

function listCap(payload) {
  const shown = asCount(payload && payload.shown_incident_count);
  const matching = asCount(payload && payload.matching_incident_count);
  return { capped: matching > shown, shown, matching };
}

function countLabel(group) {
  return group.recurring ? recurrenceCountLabel(group.incidents) : eventCountLabel(group.events);
}

function countTitle(group, cap) {
  const parts = [`${eventCountLabel(group.events)} collapsed into ${plural(group.incidents.length, "incident")}`];
  if (group.recurring && cap.capped) parts.push(`run count is among the newest ${cap.shown} of ${cap.matching} incidents`);
  return parts.join(" · ");
}

// ===== The shared window axis. It runs from the payload's `since` to now;
// a lifetime (`all`) window starts at the oldest first sighting shown.

function windowSpanMs(label) {
  const match = /^(\d+)([mhdw])$/.exec(String(label || ""));
  if (!match) return null;
  return Number(match[1]) * { m: MINUTE_MS, h: HOUR_MS, d: DAY_MS, w: 7 * DAY_MS }[match[2]];
}

function incidentAxis(payload, groups, now) {
  let start = Date.parse(payload.since || "");
  if (!Number.isFinite(start)) {
    const span = windowSpanMs(payload.window || getIncidentWindow());
    if (span) start = now - span;
  }
  if (!Number.isFinite(start)) {
    const firsts = groups.map(group => group.firstMs).filter(Number.isFinite);
    start = firsts.length ? Math.min(...firsts) : now - DAY_MS;
  }
  const end = Math.max(now, start + MINUTE_MS);
  return { start, end, span: end - start };
}

function spanLabel(ms) {
  const tenth = (value) => String(Math.round(value * 10) / 10);
  if (ms < HOUR_MS) return `${Math.round(ms / MINUTE_MS)}m`;
  if (ms < 2 * DAY_MS) return `${tenth(ms / HOUR_MS)}h`;
  return `${tenth(ms / DAY_MS)}d`;
}

function axisLabels(axis, parts) {
  const labels = [];
  for (let index = 0; index <= parts; index += 1) {
    const ago = axis.span * (parts - index) / parts;
    labels.push(index === 0 ? `${spanLabel(ago)} ago` : index === parts ? "now" : spanLabel(ago));
  }
  return labels;
}

// Percent offsets from the axis start. A lifespan narrower than 1% of the
// axis is a single burst and draws as a dot at its midpoint.
function lifespanMark(group, axis) {
  const clamp = (value) => Math.min(100, Math.max(0, value));
  const at = (time) => clamp(((time ?? axis.end) - axis.start) / axis.span * 100);
  const left = at(group.firstMs ?? group.lastMs);
  const right = at(group.lastMs ?? group.firstMs);
  const width = Math.max(0, right - left);
  return width < 1 ? { left: (left + right) / 2, width: 0, dot: true } : { left, width, dot: false };
}

function isLive(group, now) {
  return group.lastMs != null && now - group.lastMs < HOUR_MS;
}

// The axis moves with the clock, so a bar is placed in place on every render
// rather than through its row's hash: a poll then never rebuilds a row (and
// flashes it) only because "now" advanced.
function placeMark(node, group, axis, now) {
  const mark = lifespanMark(group, axis);
  node.className = `incident-mark ${isLive(group, now) ? "live" : "quiet"}${mark.dot ? " dot" : ""}`;
  node.style.left = `${mark.left.toFixed(2)}%`;
  node.style.width = mark.dot ? "" : `${mark.width.toFixed(2)}%`;
}

function trackNode(group, axis, now, className) {
  const node = el("span", { class: "incident-mark" });
  placeMark(node, group, axis, now);
  const track = el("span", { class: className, "aria-hidden": "true" }, [node]);
  track.incidentMark = node;
  return track;
}

function replaceMarks(container, groups, axis, now) {
  const byKey = new Map(groups.map(group => [group.key, group]));
  for (const node of Array.from(container.children)) {
    for (const [key, mark] of node.incidentCauseMarks || []) {
      const member = byKey.get(key);
      if (member) placeMark(mark, member, axis, now);
    }
    const group = byKey.get(node.incidentGroupKey);
    if (group && node.incidentTrack) placeMark(node.incidentTrack.incidentMark, group, axis, now);
  }
}

// syncNodes flashes a node it inserts or replaces, which marks data that
// arrived. A render the operator caused (a click, a filter) only flashes noise.
function settle(container) {
  for (const node of Array.from(container.children)) {
    if (node.classList && typeof node.classList.remove === "function") node.classList.remove("data-new", "data-changed");
  }
}

function axisNode(axis, parts, className) {
  return el("span", { class: className }, axisLabels(axis, parts).map(text => el("span", { text })));
}

// ===== Header window control and class tiles.

// Six hours is this page's own window; the others are the dashboard's.
const WINDOW_TABS = [...new Set([...INCIDENT_WINDOWS, ...DASHBOARD_WINDOWS])];

function incidentWindowNode() {
  const current = getIncidentWindow();
  const values = INCIDENT_WINDOWS.includes(current) ? INCIDENT_WINDOWS : [...INCIDENT_WINDOWS, current];
  const group = windowControlNode("incident-window-selector", values, (value) => `Show incidents ${windowPhrase(value)}`);
  group.id = "incident-window";
  group.dataset.foldRegion = "";
  group.dataset.key = "incident-window";
  group.dataset.hash = values.join(" ");
  return group;
}

// The group is kept across redraws, so the choice is marked on what is on screen.
function wireIncidentWindow() {
  const selector = $("incident-window-selector");
  if (!selector) return;
  syncWindowTabState(selector, getIncidentWindow());
  wireWindowSelector("incident-window-selector", {
    panelWindows: WINDOW_TABS,
    onPanelWindow: (value) => { selectWindow(value); return false; },
  });
}

// Keep the control available during loading and errors, independently of
// the shared count resets. Routing retires it before another view renders.
export function renderIncidentWindowHeader(visible) {
  const slot = $("diag-window");
  const count = $("diag-count");
  if (count) {
    count.hidden = visible;
    if (visible) {
      count.textContent = "";
      count.removeAttribute("title");
    }
  }
  if (!slot) return;
  slot.hidden = !visible;
  syncNodes(slot, visible ? [foldButtonNode(), incidentWindowNode()] : []);
  if (visible) wireIncidentWindow();
  settle(slot);
}

// The button stands with the window control, so it is there while a read is
// running or has failed.
function foldButtonNode() {
  filterFold ??= createFilterFold($("diagnostics-panel"));
  filterFold.summarize([getIncidentWindow(), GROUP_MODES.find(([mode]) => mode === groupMode)[1].toLowerCase()]);
  const button = filterFold.button(["incident-window", "incident-modes"]);
  button.dataset.key = "incident-fold";
  button.dataset.hash = "incident-fold";
  return button;
}

function selectWindow(value) {
  if (value === getIncidentWindow()) return;
  signaturesExpanded = false;
  if (DASHBOARD_WINDOWS.includes(value)) {
    windowOverride = null;
    if (value !== getWindow()) {
      // A shared window moves every view; the scope listener refreshes them.
      setWindow(value);
      rerender();
      notifyScopeChange();
      return;
    }
  } else {
    windowOverride = { value, base: getWindow() };
  }
  rerender();
  if (hasCtx(lastCtx, "refreshDiagnostics")) lastCtx.refreshDiagnostics();
}

function classTilesNode(payload, window) {
  const categories = payload.failure_categories || {};
  const byClass = payload.incidents_by_class || {};
  const eventsByClass = payload.raw_events_by_class || {};
  const runsByClass = payload.affected_runs_by_class || {};
  const row = el("div", {
    class: "stat-tiles-row",
    "data-select": "single",
    role: "group",
    "aria-label": "Incident class",
  });
  const facts = [];
  for (const key of CLASS_ORDER) {
    const category = categories[key] || {};
    const incidents = asCount(category.incidents ?? byClass[key]);
    const events = asCount(category.raw_events ?? eventsByClass[key]);
    const runs = asCount(category.affected_runs ?? runsByClass[key]);
    facts.push([key, incidents, events, runs]);
    const on = incidentClass === key;
    const tile = el("button", {
      class: `stat-tile incident-${key}`,
      type: "button",
      "aria-pressed": on ? "true" : "false",
      "aria-description": `${incidentClassLabel(key, (payload.class_labels || {})[key])}: ${plural(incidents, "incident")} ${windowPhrase(window)}`,
    }, [
      el("span", { class: "stat-tile-label" }, [
        el("span", { class: "incident-dot", "aria-hidden": "true" }),
        el("span", { class: "stat-tile-label-text", text: INCIDENT_CLASS_TITLES[key] }),
        el("span", { class: "incident-tile-short", text: CLASS_SHORT[key] }),
      ]),
      el("span", { class: "stat-tile-figure", text: number(incidents) }),
      el("span", { class: "stat-tile-compare", text: `${plural(events, "event")} · ${plural(runs, "run")}` }),
      key === "diagnostic" ? el("span", { class: "stat-tile-note", text: "excluded from tool rates" }) : null,
    ]);
    tile.dataset.class = key;
    if (incidents === 0) tile.dataset.zero = "";
    tile.addEventListener("click", () => selectClass(key));
    row.appendChild(tile);
  }

  const children = [el("div", { class: "stat-tiles" }, [row])];
  if (payload.truncated) {
    children.push(el("p", {
      class: "incident-scan-note",
      text: "Scan limit reached — older failed events in this window may be missing from these counts. Narrow the window to check.",
    }));
  }
  const section = el("section", { class: "incident-classes", "aria-label": "Incident classes" }, children);
  section.dataset.key = "incident-classes";
  section.dataset.hash = JSON.stringify([incidentClass, window, facts, payload.truncated]);
  return section;
}

function selectClass(key) {
  if (incidentClass === key) return;
  incidentClass = key;
  selectedKey = null;
  signaturesExpanded = false;
  rerender();
  if (hasCtx(lastCtx, "refreshDiagnostics")) lastCtx.refreshDiagnostics();
}

// ===== List (master).

function matchesSearch(group, query) {
  if (!query) return true;
  const haystack = group.incidents.flatMap(incident => [
    incident.message, incident.surface, incident.actor, incident.activity_id, incident.incident_id,
    ...incidentRunIds(incident), ...(Array.isArray(incident.task_ids) ? incident.task_ids : []),
  ]).concat(group.message.text, structuredCause(group) ? group.cause.label : "").filter(Boolean).join("\n").toLowerCase();
  return haystack.includes(query);
}

function visibleGroups(groups) {
  const query = searchQuery.trim().toLowerCase();
  return groups.filter(group => matchesSearch(group, query));
}

function causeCodeNode(cause) {
  // The label is already the visible text. A title restates it, and inside a
  // signature row that title is a native tooltip on the row button (STD-07 §R41).
  return el("span", { class: "incident-code", text: cause.label });
}

// A signature row. Beneath a cause header it is indented (`child`); a cause
// with one signature is that row alone and carries the cause code; the flat
// list names the cause after surface and actor.
function rowNode(group, axis, now, cap, { child = false, flat = false } = {}) {
  const selected = group.key === selectedKey;
  const live = isLive(group, now);
  const track = trackNode(group, axis, now, "incident-track");
  const cadence = group.recurring ? cadenceLabel(group.incidents) : "";
  const lastLabel = group.last ? formatAge(group.last) : "-";
  const cause = structuredCause(group);
  const row = el("button", {
    class: `incident-row ${group.cls}${selected ? " selected" : ""}${child ? " child" : ""}`,
    type: "button",
    "aria-pressed": selected ? "true" : "false",
  }, [
    el("span", { class: "incident-main" }, [
      el("span", { class: "incident-title" }, [
        el("span", { class: "incident-headline", text: truncate(group.title, 240) }),
        cause && !child && !flat ? causeCodeNode(cause) : null,
        group.message.recorded ? null : el("span", { class: "incident-flag", text: "no message" }),
      ]),
      el("span", {
        class: "incident-sub",
        text: [group.sample.surface || "unknown surface", actorLabel(group.incidents), cadence, flat && cause ? cause.label : ""].filter(Boolean).join(" · "),
      }),
    ]),
    track,
    el("span", { class: "incident-count", text: countLabel(group) }),
    el("span", { class: `incident-last${live ? " live" : ""}`, text: lastLabel }),
  ]);
  const described = [
    countTitle(group, cap),
    group.last ? `Last seen ${formatDateTime(group.last)}` : "",
  ].filter(Boolean).join(". ");
  if (described) row.setAttribute("aria-description", described);
  row.dataset.key = `incident-${group.key}`;
  row.dataset.hash = JSON.stringify([selected, live, child, lastLabel, group.events, group.incidents.length, row.textContent]);
  row.incidentGroupKey = group.key;
  row.incidentTrack = track;
  row.addEventListener("click", () => selectGroup(group.key, { reveal: true }));
  return row;
}

// The header over a cause's signatures. It counts signatures only: their runs
// and events are different units per signature and are never added up. It
// is a label, not a control; each signature below it is selectable.
function causeHeadNode(cause, axis, now) {
  const groups = cause.groups;
  const newest = groups[0];
  const bounds = groupBounds(groups.flatMap(group => group.incidents));
  const live = groups.some(group => isLive(group, now));
  const lastLabel = bounds.last ? formatAge(bounds.last.text) : "-";
  const marks = groups.map(group => {
    const mark = el("span", { class: "incident-mark" });
    placeMark(mark, group, axis, now);
    return [group.key, mark];
  });
  const node = el("div", { class: `incident-cause-head ${newest.cls}` }, [
    el("span", { class: "incident-main" }, [
      el("span", { class: "incident-title" }, [
        el("span", { class: "incident-headline", text: truncate(newest.title, 240) }),
        causeCodeNode(newest.cause),
      ]),
      el("span", {
        class: "incident-sub",
        text: [plural(groups.length, "signature"), bounds.first ? `first ${formatAge(bounds.first.text)} ago` : ""].filter(Boolean).join(" · "),
      }),
    ]),
    el("span", { class: "incident-track", "aria-hidden": "true" }, marks.map(([, mark]) => mark)),
    el("span", {
      class: "incident-count",
      text: `${groups.length} sigs`,
      title: `${plural(groups.length, "signature")} share this cause; each keeps its own run and event count`,
    }),
    el("span", { class: `incident-last${live ? " live" : ""}`, text: lastLabel, title: bounds.last ? `last seen ${formatDateTime(bounds.last.text)}` : "" }),
  ]);
  node.dataset.key = `cause-${cause.key}`;
  node.dataset.hash = JSON.stringify([live, groups.map(group => group.key), node.textContent]);
  node.incidentCauseMarks = marks;
  return node;
}

// The signatures the list shows, in the order it draws them: by cause the
// causes' members in turn, else newest last-seen first. Past the cap the rest
// wait behind the footer control; the selected one is always listed.
function listedGroups(groups, visible) {
  if (signaturesExpanded || visible.length <= SIGNATURE_LIST_MAX) return visible;
  const shown = new Set(visible.map(group => group.key));
  const ordered = groupMode === "cause"
    ? groupCauses(groups).flatMap(cause => cause.groups.filter(group => shown.has(group.key)))
    : visible;
  const listed = new Set(ordered.slice(0, SIGNATURE_LIST_MAX).map(group => group.key));
  if (selectedKey) listed.add(selectedKey);
  return visible.filter(group => listed.has(group.key));
}

function listRows(groups, visible, axis, now, cap) {
  if (groupMode !== "cause") return visible.map(group => rowNode(group, axis, now, cap, { flat: true }));
  const shown = new Set(visible.map(group => group.key));
  const nodes = [];
  for (const cause of groupCauses(groups)) {
    const members = cause.groups.filter(group => shown.has(group.key));
    if (members.length === 0) continue;
    if (cause.groups.length > 1) {
      nodes.push(causeHeadNode(cause, axis, now));
      for (const group of members) nodes.push(rowNode(group, axis, now, cap, { child: true }));
    } else {
      nodes.push(rowNode(members[0], axis, now, cap));
    }
  }
  return nodes;
}

function causeCount(groups, visible) {
  const shown = new Set(visible.map(group => group.key));
  return groupCauses(groups).filter(cause => cause.groups.some(group => shown.has(group.key))).length;
}

function selectGroup(key, { reveal = false } = {}) {
  selectedKey = key;
  rerender();
  if (!reveal || !layout) return;
  // Stacked on a phone, the panel sits below the list: bring it into view.
  const { master, detail } = layout;
  if (typeof detail.getBoundingClientRect !== "function" || typeof detail.scrollIntoView !== "function") return;
  if (detail.getBoundingClientRect().top >= master.getBoundingClientRect().bottom - 1) {
    detail.scrollIntoView({ block: "start" });
  }
}

function ensureLayout(body) {
  if (layout && body.contains(layout.root)) return layout;
  const heading = el("h3", { class: "incident-list-title" });
  const search = el("input", { class: "incident-search", type: "search" });
  search.id = "incident-search";
  search.placeholder = "Filter by message, surface, actor, run";
  search.value = searchQuery;
  search.addEventListener("input", () => { searchQuery = search.value; rerender(); });
  const searchLabel = el("label", { class: "visually-hidden", text: "Filter incidents" });
  searchLabel.htmlFor = "incident-search";
  const modes = el("div", { class: "mx-seg mx-seg-wrap incident-modes", role: "group", "aria-label": "Group rows", id: "incident-modes", "data-fold-region": "" });
  const modeButtons = GROUP_MODES.map(([mode, text]) => {
    const button = el("button", { class: "mx-seg-btn", type: "button", text });
    button.dataset.mode = mode;
    button.addEventListener("click", () => {
      if (groupMode === mode) return;
      groupMode = mode;
      rerender();
    });
    modes.appendChild(button);
    return button;
  });
  const toolbar = el("div", { class: "incident-toolbar" }, [
    heading,
    el("div", { class: "incident-search-wrap" }, [searchLabel, search]),
    modes,
  ]);
  const axisHead = el("div", { class: "incident-axis-head", "aria-hidden": "true" });
  const rows = el("div", { class: "incident-rows", role: "group", "aria-label": "Incident signatures" });
  const footer = el("div", { class: "incident-footer" });
  const master = el("section", { class: "incident-master", "aria-label": "Incident list" }, [toolbar, axisHead, rows, footer]);
  const detail = el("aside", { class: "incident-detail-panel", "aria-label": "Selected incident" });
  const root = el("div", { class: "incident-layout" }, [master, detail]);
  root.dataset.key = "incident-layout";
  root.dataset.hash = "incident-layout";
  layout = { root, heading, search, modeButtons, axisHead, rows, footer, master, detail };
  return layout;
}

function clearIncidentSearch() {
  searchQuery = "";
  if (layout) layout.search.value = "";
}

function emptyNode(text, { clear = false, status = false } = {}) {
  const children = [el("span", { text })];
  if (clear) {
    const button = el("button", { class: "incident-link-button", type: "button", text: "Clear filters" });
    button.addEventListener("click", () => {
      clearIncidentSearch();
      rerender();
    });
    children.push(button);
  }
  const node = el("div", { class: "incident-empty", role: status ? "status" : null }, children);
  node.dataset.key = `incident-empty-${text}`;
  node.dataset.hash = text;
  return node;
}

// The control that reveals the signatures past the cap, or folds them again.
function signatureToggleNode(total, listed) {
  const hidden = total - listed;
  if (total <= SIGNATURE_LIST_MAX || (hidden <= 0 && !signaturesExpanded)) return null;
  const text = signaturesExpanded
    ? `Show first ${SIGNATURE_LIST_MAX} signatures`
    : `Show ${hidden} more ${hidden === 1 ? "signature" : "signatures"}`;
  const button = el("button", {
    class: "incident-link-button incident-show-more",
    type: "button",
    text,
    "aria-expanded": signaturesExpanded ? "true" : "false",
  });
  button.addEventListener("click", () => {
    signaturesExpanded = !signaturesExpanded;
    rerender();
    // The footer row is rebuilt on each render, so hand focus to the new button.
    if (layout) {
      const next = layout.footer.querySelector(".incident-show-more");
      if (next && typeof next.focus === "function") next.focus({ preventScroll: true });
    }
  });
  return button;
}

function footerNodes(payload, cap, ctx, toggle) {
  const nodes = toggle ? [toggle] : [];
  if (!cap.capped) return nodes;
  const label = INCIDENT_CLASS_TITLES[incidentClass].toLowerCase();
  nodes.push(el("span", { text: `Rows roll up the newest ${number(cap.shown)} of ${number(cap.matching)} ${label}. Sorted by last seen.` }));
  const current = asCount(payload.limit) || INCIDENT_PAGE;
  const next = Math.min(current + INCIDENT_PAGE, INCIDENT_PAGE_MAX);
  if (next > current && hasCtx(ctx, "loadMoreIncidents")) {
    const more = el("button", { class: "incident-link-button", type: "button", text: "Load older", "aria-description": `Load up to ${next} incidents` });
    more.addEventListener("click", () => ctx.loadMoreIncidents(next));
    nodes.push(more);
  }
  return nodes;
}

// ===== Detail panel.

function incidentPill(text, tone) {
  return el("span", { class: "pill", "data-tone": tone, text, title: text });
}

function summarySentence(group) {
  const count = group.runs >= 2 ? `${group.runs} runs` : eventCountLabel(group.events);
  const last = formatAge(group.last);
  const first = group.first ? formatAge(group.first) : last;
  // A burst whose first and last sightings read the same is one moment.
  if (first === last) return `${count}, all ${last} ago.`;
  const cadence = group.recurring ? cadenceLabel(group.incidents) : "";
  return `${count} since ${first} ago${cadence ? `, ${cadence}` : ""}. Last seen ${last} ago.`;
}

function factsNode(group) {
  const facts = el("dl", { class: "incident-facts" });
  const fact = (label, value, { mono = false, title = "", wide = false } = {}) => {
    facts.appendChild(el("div", { class: wide ? "wide" : "" }, [
      el("dt", { text: label }),
      el("dd", { class: mono ? "mono" : "", text: value, title }),
    ]));
  };
  const steps = [...new Set(group.incidents.map(incident => incident.activity_id).filter(Boolean))];
  const cause = structuredCause(group);
  fact("Surface", group.sample.surface || "-", { mono: true });
  fact("Actor", actorLabel(group.incidents), { title: sharedIncidentActor(group.incidents) || "" });
  fact("Step", steps.length ? steps.join(" · ") : "-", { mono: true });
  fact("Count", [eventCountLabel(group.events), group.runs ? plural(group.runs, "run") : "no run recorded"].join(" · "));
  fact("First seen", group.first ? `${formatAge(group.first)} ago` : "-", { title: formatDateTime(group.first) });
  fact("Last seen", group.last ? `${formatAge(group.last)} ago` : "-", { title: formatDateTime(group.last) });
  fact("Cause code", cause ? cause.label : "none recorded", { mono: Boolean(cause), title: causeBasisText(group), wide: true });
  return facts;
}

function groupEventIds(group) {
  const ids = group.incidents.flatMap(incident => Array.isArray(incident.event_ids)
    ? incident.event_ids
    : (Array.isArray(incident.events) ? incident.events.map(event => event.id) : []))
    .filter(id => Number.isSafeInteger(id) && id > 0);
  return ids.length > 0 && ids.length === group.events ? ids : null;
}

// The complete ID list survives a bounded evidence preview. Older servers
// carry IDs only in events; otherwise actor and surface narrow the population.
function openAuditEvents(group) {
  const eventIds = groupEventIds(group);
  const sample = group.sample;
  navigateToDrilldown({
    role: eventIds ? null : (sharedIncidentActor(group.incidents) || null),
    tool: eventIds || sample.has_tool_identity === false ? null : (sample.surface || null),
    eventIds,
    eventHost: eventIds ? (lastPayloadHost || currentHostToken()) : null,
  });
}

function auditButton(group, text, className) {
  const button = el("button", { class: className, type: "button", text, "aria-description": "Open the underlying events in Health › Incidents › Events" });
  button.addEventListener("click", () => openAuditEvents(group));
  return button;
}

function runLink(runId, workspaceId) {
  const link = el("a", { class: "mono", text: runId, title: `Open ${runId}` });
  bindRunLink(link, runId, { workspace: workspaceId || getWorkspace() });
  return link;
}

function taskLink(taskId, workspaceId) {
  const link = el("a", { class: "mono", text: taskId, title: `Open ${taskId}` });
  bindTaskLink(link, taskId, { workspace: workspaceId });
  return link;
}

function joined(nodes) {
  const out = [];
  nodes.forEach((node, index) => {
    if (index) out.push(" · ");
    out.push(node);
  });
  return out;
}

// Each run of the signature keeps its own incident: id, run, tasks, count.
function runsNode(group) {
  const details = el("details", { class: "incident-disclosure incident-runs" });
  details.open = runsOpen;
  details.addEventListener("toggle", () => { if (details.isConnected !== false) runsOpen = details.open; });
  details.appendChild(el("summary", { text: `Runs (${group.runs || 0} across ${plural(group.incidents.length, "incident")})` }));
  const list = el("ul", { class: "incident-run-list" });
  for (const incident of group.incidents) {
    const workspaceId = getWorkspace();
    const runIds = incidentRunIds(incident);
    const tasks = Array.isArray(incident.task_ids) ? incident.task_ids.filter(Boolean) : [];
    const item = el("li", { class: "incident-run" }, [
      incident.incident_id ? makeCopyButton(incident.incident_id, { class: "mono", description: "Copy incident ID" }) : null,
      el("span", { class: "incident-run-links" }, runIds.length ? joined(runIds.map(id => runLink(id, workspaceId))) : ["no run recorded"]),
      el("span", { class: "incident-run-meta", text: `${eventCountLabel(incident.event_count)} · ${formatAge(incident.last_ts)} ago`, title: formatDateTime(incident.last_ts) }),
      tasks.length ? el("span", { class: "incident-run-tasks" }, joined(tasks.map(id => taskLink(id, workspaceId)))) : null,
    ]);
    item.dataset.incident = incident.incident_id || "";
    item.title = `Incident ${incident.incident_id || "-"}`;
    list.appendChild(item);
  }
  details.appendChild(list);
  return details;
}

function evidenceTable(events) {
  const table = el("table", { class: "incident-evidence" });
  const headRow = el("tr");
  for (const label of ["event", "execution", "time", "status", "actor", "surface", "tool", "run", "task", "message"]) {
    headRow.appendChild(el("th", { text: label }));
  }
  table.appendChild(el("thead", {}, [headRow]));
  const tbody = el("tbody");
  for (const event of events) {
    const workspaceId = event.workspace_id || getWorkspace();
    const tr = el("tr");
    tr.appendChild(el("td", { class: "mono", text: event.id == null ? "-" : `#${event.id}` }));
    tr.appendChild(el("td", { class: "mono", text: event.execution_id || "-" }));
    // ORB-10871: the time column states the absolute instant so the evidence
    // can be found in Events.
    tr.appendChild(el("td", { text: formatDateTime(event.ts) }));
    tr.appendChild(el("td", { text: event.status || "-" }));
    tr.appendChild(el("td", { text: event.actor || "-" }));
    tr.appendChild(el("td", { class: "mono", text: event.surface || "-" }));
    tr.appendChild(el("td", { class: "mono", text: event.tool || "-" }));
    tr.appendChild(el("td", { class: "mono" }, [event.run_id ? runLink(event.run_id, workspaceId) : "-"]));
    tr.appendChild(el("td", { class: "mono" }, [event.task_id ? taskLink(event.task_id, workspaceId) : "-"]));
    const message = el("td", { class: "stderr", text: truncate(event.message || "", 160) });
    message.title = event.message || "";
    tr.appendChild(message);
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  return table;
}

// The forensic record: the grouping signature and propagation chain, plus a
// five-row-per-incident audit evidence preview. When events_omitted is
// positive, the panel shows that count and offers an Open all events action;
// otherwise it still offers the scoped Events drilldown to the raw records.
function evidenceNode(group) {
  const details = el("details", { class: "incident-disclosure incident-evidence-details" });
  details.open = evidenceOpen;
  details.addEventListener("toggle", () => { if (details.isConnected !== false) evidenceOpen = details.open; });
  const events = group.incidents.flatMap(incidentEvents);
  details.appendChild(el("summary", { text: `Audit evidence (${events.length} of ${eventCountLabel(group.events)} shown)` }));
  const omitted = group.incidents.reduce((sum, incident) => sum + asCount(incident.events_omitted), 0);
  if (omitted > 0) {
    details.appendChild(el("p", { class: "incident-message-note incident-evidence-note" }, [
      `This list shows an evidence preview; ${eventCountLabel(omitted)} omitted. `,
      auditButton(group, `Open all ${eventCountLabel(group.events)}`, "incident-link-button"),
      " to read the complete records.",
    ]));
  } else {
    // Every row fits, but the raw record lives in Events: keep the scoped
    // drilldown inside the disclosure.
    details.appendChild(el("p", { class: "incident-message-note incident-evidence-note" }, [
      auditButton(group, `Open ${eventCountLabel(group.events)} in Events`, "incident-link-button"),
      " to expand each raw audit record.",
    ]));
  }
  const signatures = [...new Set(group.incidents.map(incident => incident.signature).filter(Boolean))];
  details.appendChild(el("dl", { class: "incident-signature" }, [
    el("dt", { text: "Grouping signature" }),
    el("dd", { class: "mono", text: signatures.length ? signatures.join("\n") : "none recorded" }),
  ]));
  const propagation = group.incidents.flatMap(incident => Array.isArray(incident.propagation) ? incident.propagation : []);
  if (propagation.length > 0) {
    const chain = el("div", { class: "incident-propagation" }, [el("div", {
      class: "incident-section-title",
      text: `Propagation from this root (${propagation.length} downstream failures, not independent root causes)`,
    })]);
    for (const link of propagation) {
      chain.appendChild(el("div", { class: "incident-propagation-link" }, [
        el("span", { class: "chain-mark", text: "↳" }),
        el("span", { class: "chain-surface mono", text: link.surface || "-" }),
        el("span", { class: "chain-count", text: eventCountLabel(link.event_count) }),
        el("span", { class: "chain-message", text: truncate(incidentMessageText(link), 140) }),
      ]));
    }
    details.appendChild(chain);
  }
  if (events.length > 0) {
    details.appendChild(el("div", { class: "incident-evidence-wrap" }, [evidenceTable(events)]));
  }
  return details;
}

function relatedItems(section, related, noun) {
  for (const other of related.slice(0, RELATED_MAX)) {
    const button = el("button", { class: "incident-related-item", type: "button" }, [
      el("span", { class: "mono", text: `${other.sample.surface || "unknown surface"} · ${actorLabel(other.incidents)}` }),
      el("span", { class: "incident-related-meta", text: `${countLabel(other)} · ${formatAge(other.last)}` }),
    ]);
    button.addEventListener("click", () => {
      if (!matchesSearch(other, searchQuery.trim().toLowerCase())) clearIncidentSearch();
      selectGroup(other.key);
    });
    section.appendChild(button);
  }
  if (related.length > RELATED_MAX) {
    const more = related.length - RELATED_MAX;
    section.appendChild(el("p", { class: "incident-related-more", text: `${plural(more, "more signature")} ${more === 1 ? "shares" : "share"} this ${noun}.` }));
  }
  return section;
}

// Other signatures with this signature's cause, and the evidence that
// grouped them, so a wrong merge is visible where it is read.
function sameCauseNode(group, groups) {
  const siblings = causeSiblings(group, groups);
  if (siblings.length === 0) return null;
  const section = el("section", { class: "incident-related incident-same-cause", "aria-label": "Other signatures with this cause" }, [
    el("h4", { class: "incident-eyebrow", text: "Same cause, other signatures" }),
    el("p", { class: "incident-cause-basis", text: causeBasisText(group) }),
  ]);
  return relatedItems(section, siblings, "cause");
}

// Signatures with the same normalized message that the cause did not
// already list: the same text with no structured evidence tying it together.
function relatedNode(group, groups) {
  if (!group.sameMessage) return null;
  const siblings = new Set(causeSiblings(group, groups).map(other => other.key));
  const related = groups.filter(other => other.key !== group.key && !siblings.has(other.key) && other.sameMessage === group.sameMessage);
  if (related.length === 0) return null;
  const section = el("section", { class: "incident-related", "aria-label": "Other signatures with this message" }, [
    el("h4", { class: "incident-eyebrow", text: "Same message, other signatures" }),
  ]);
  return relatedItems(section, related, "message");
}

function fullMessageKey(eventId) {
  return JSON.stringify([getHost(), getWorkspace(), eventId]);
}

function loadFullMessage(eventId) {
  const key = fullMessageKey(eventId);
  const current = fullMessageLoads.get(key);
  if (current && current.state !== "error") return;
  const revision = getWorkspaceRevision();
  cacheFullMessage(key, { state: "loading" });
  rerender();
  fetchJson(`/api/audit/events/${encodeURIComponent(eventId)}/message`).then(body => {
    if (revision !== getWorkspaceRevision()) return;
    cacheFullMessage(key, { state: "done", text: body && typeof body.message === "string" ? body.message : "" });
  }, error => {
    if (revision !== getWorkspaceRevision()) return;
    cacheFullMessage(key, { state: "error", error: (error && error.message) || String(error) });
  }).finally(() => {
    if (revision !== getWorkspaceRevision()) return;
    // Another Health tab may own the panel by now; only repaint this one.
    if (layout && layout.root && layout.root.isConnected !== false) rerender();
  });
}

// A message the feed cut short: the excerpt, and a button that loads the
// rest from its audit row.
function clippedMessageNote(message, load, group) {
  if (load && load.state === "done") return null;
  if (load && load.state === "error") {
    return el("p", { class: "incident-message-note" }, [
      `The full message did not load: ${load.error}. `,
      auditButton(group, "Open the audit events", "incident-link-button"),
      " to read each underlying record.",
    ]);
  }
  const loading = Boolean(load && load.state === "loading");
  const button = el("button", { class: "incident-link-button", type: "button", text: loading ? "Loading the full message…" : "Load the full message" });
  button.disabled = loading;
  button.addEventListener("click", () => loadFullMessage(message.eventId));
  return el("p", { class: "incident-message-note" }, ["The feed shows the start of this long message. ", button, "."]);
}

function detailNode(group, groups, axis, now) {
  const live = isLive(group, now);
  const track = trackNode(group, axis, now, "incident-wide-track");
  const message = group.message;
  const load = message.eventId ? fullMessageLoads.get(fullMessageKey(message.eventId)) : null;
  const text = load && load.state === "done" ? load.text : message.text;
  const messageChildren = [
    el("div", { class: "incident-message-head" }, [
      el("h4", { class: "incident-eyebrow", text: "Message" }),
      makeCopyButton(text, { class: "incident-copy", text: "Copy", description: "Copy the full message" }),
    ]),
    el("pre", { class: `incident-full-message${message.recorded ? "" : " missing"}`, text }),
  ];
  if (message.eventId) {
    messageChildren.push(clippedMessageNote(message, load, group));
  } else if (message.truncated) {
    messageChildren.push(el("p", { class: "incident-message-note" }, [
      "This message was cut short before it reached the incidents feed. ",
      auditButton(group, "Open the audit events", "incident-link-button"),
      " to read each underlying record.",
    ]));
  }
  const node = el("div", { class: "incident-detail" }, [
    el("div", { class: "incident-detail-meta" }, [
      incidentPill(CLASS_NAMES[group.cls] || incidentClassLabel(group.cls, group.sample.class_label),
        { unexpected: "danger", expected: "warning", denied: "accent", deferred: "held" }[group.cls]),
      incidentPill(live ? "Failed in the last hour" : `Quiet for ${formatAge(group.last)}`, live ? "danger" : "muted"),
    ]),
    el("div", { class: "incident-detail-head" }, [
      el("h3", { class: "incident-detail-title", text: truncate(group.title, 240) }),
      el("p", { class: "incident-sentence", text: summarySentence(group) }),
    ]),
    el("div", { class: "incident-lifespan" }, [
      track,
      axisNode(axis, 4, "incident-wide-axis"),
    ]),
    el("div", { class: "incident-facts-panel" }, [factsNode(group)]),
    el("section", { class: "incident-message", "aria-label": "Message" }, messageChildren),
    sameCauseNode(group, groups),
    relatedNode(group, groups),
    group.incidents.some(incident => incidentRunIds(incident).length) ? runsNode(group) : null,
    evidenceNode(group),
  ]);
  node.dataset.key = `detail-${group.key}`;
  node.dataset.hash = JSON.stringify([runsOpen, evidenceOpen, live, node.textContent]);
  node.incidentGroupKey = group.key;
  node.incidentTrack = track;
  return node;
}

// ===== Render.

function rerender() {
  if (lastPayload) renderIncidents(lastPayload, lastCtx, { interactive: true });
}

export function renderIncidents(payload, ctx = {}, { interactive = false } = {}) {
  lastPayload = payload || {};
  lastPayloadHost = currentHostToken();
  lastCtx = ctx;
  const body = $("diag-body");
  if (!body) return;
  payload = lastPayload;
  const now = Date.now();
  const window = getIncidentWindow();
  // The server filters by class and window. A payload for another class or
  // window is the previous answer still on screen while the new one loads.
  const pending = (payload.class !== undefined && payload.class !== incidentClass)
    || (typeof payload.window === "string" && payload.window !== window);
  const incidents = pending ? [] : (Array.isArray(payload.incidents) ? payload.incidents : [])
    .filter(incident => (incident.class || "unexpected") === incidentClass);
  const groups = groupIncidents(incidents);
  const visible = visibleGroups(groups);
  if (!visible.some(group => group.key === selectedKey)) selectedKey = visible.length ? visible[0].key : null;
  const cap = listCap(payload);
  const axis = incidentAxis(payload, groups, now);

  renderIncidentWindowHeader(true);

  const view = ensureLayout(body);
  const label = INCIDENT_CLASS_TITLES[incidentClass];
  view.heading.textContent = label;
  const byCause = groupMode === "cause";
  view.heading.appendChild(el("span", {
    class: "incident-list-count",
    text: pending ? "" : ` ${plural(visible.length, "signature")}${visible.length === groups.length ? "" : ` of ${groups.length}`}${byCause ? ` in ${plural(causeCount(groups, visible), "cause")}` : ""}`,
  }));
  // A phone's class counts have no room for the events and runs behind them, so
  // the list's heading says them for the class on screen.
  const category = (payload.failure_categories || {})[incidentClass] || {};
  const events = asCount(category.raw_events ?? (payload.raw_events_by_class || {})[incidentClass]);
  const runs = asCount(category.affected_runs ?? (payload.affected_runs_by_class || {})[incidentClass]);
  if (!pending && events > 0) {
    // A figure keeps its unit, and the space before each dot does not break, so
    // no line starts with one.
    const facts = [plural(events, "event"), plural(runs, "run")].map(fact => fact.replace(" ", "\u00a0"));
    if (incidentClass === "diagnostic") facts.push("excluded from tool rates");
    view.heading.appendChild(el("span", { class: "incident-list-facts", text: facts.map(fact => `\u00a0· ${fact}`).join("") }));
  }
  for (const button of view.modeButtons) {
    const on = button.dataset.mode === groupMode;
    button.className = `mx-seg-btn${on ? " on" : ""}`;
    button.setAttribute("aria-pressed", on ? "true" : "false");
  }
  const axisHead = el("div", { class: "incident-axis-row" }, [
    el("span", { class: "incident-main", text: byCause ? "Cause · signature" : "Signature" }),
    axisNode(axis, 2, "incident-track incident-axis"),
    el("span", { class: "incident-count", text: "Count" }),
    el("span", { class: "incident-last", text: "Last" }),
  ]);
  axisHead.dataset.key = "incident-axis";
  axisHead.dataset.hash = axisHead.textContent;
  syncNodes(view.axisHead, [axisHead]);

  let rows;
  let listed = visible;
  if (pending) rows = [emptyNode(`Loading ${label.toLowerCase()} ${windowPhrase(window)}…`, { status: true })];
  else if (groups.length === 0) rows = [emptyNode(`No ${label.toLowerCase()} ${windowPhrase(window)}.`)];
  else if (visible.length === 0) rows = [emptyNode("No incident matches these filters.", { clear: true })];
  else {
    listed = listedGroups(groups, visible);
    rows = listRows(groups, listed, axis, now, cap);
  }
  syncNodes(view.rows, rows);
  replaceMarks(view.rows, groups, axis, now);
  const footer = el("div", { class: "incident-footer-row" }, pending ? [] : footerNodes(payload, cap, ctx, signatureToggleNode(visible.length, listed.length)));
  footer.dataset.key = "incident-footer";
  footer.dataset.hash = JSON.stringify([footer.textContent, pending]);
  syncNodes(view.footer, [footer]);

  const selected = visible.find(group => group.key === selectedKey);
  let detail;
  if (selected) {
    detail = detailNode(selected, groups, axis, now);
  } else {
    detail = el("p", { class: "incident-detail-empty", text: "Select a signature to see its full message, runs and audit events." });
    detail.dataset.key = "detail-empty";
    detail.dataset.hash = "detail-empty";
  }
  syncNodes(view.detail, [detail]);
  replaceMarks(view.detail, groups, axis, now);

  syncNodes(body, [
    classTilesNode(payload, payload.window || window),
    view.root,
  ]);
  if (interactive) [body, view.axisHead, view.rows, view.footer, view.detail].forEach(settle);
}
