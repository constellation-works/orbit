// Routine-definition and host clock operations [ORB-10875].

import { captureWorkspaceVisit, el, fetchJson, isAggregateView, postJson, relativeTime, setBadgeDescription, setRailCountText } from './common.js';
import { conditionStateLabel, renderAutomation } from './automation.js';
import { createRoutineCatalogue, resetRoutineCatalogue } from './operations-routines-catalogue.js';
import { closeRoutineEditors, routineEditButton, routineEditorElement, routineEditorOpen } from './operations-routines-editor.js';
import { breakable, holdRowFocus, listPair, listRow, openListRow, phoneRows } from './list-row.js';

import {
  $,
  actionReason,
  cadenceText,
  clockHm,
  clockServiceText,
  clockTickText,
  clockUnavailable,
  clockUnavailableReason,
  controlReason,
  cronText,
  durationText,
  explainUnavailable,
  field,
  inactivePluginGroup,
  inactivePluginToggle,
  nextEvaluationText,
  operationCell,
  operationDetails,
  operationFact,
  operationSwitch,
  operationsState,
  orbitDefaultBadge,
  outcomeDot,
  pendingOperations,
  registerOperationsReset,
  routineEventDriven,
  routineScheduleText,
  runLink,
  runOperation,
  selectedWorkspace,
  selectedWorkspaceName,
  selectionSnapshot,
  time,
  whenCell
} from './operations-shared.js';

let routinesRenderOperations = null;
let routinesFetchOperations = null;

export function configureOperationsRoutines(callbacks) {
  routinesRenderOperations = callbacks.renderOperations;
  routinesFetchOperations = callbacks.fetchOperations;
}

let routineFailureRequest = 0;
// The operator's unapplied cadence choice, held outside the rebuilt <select>
// so a background refresh cannot revert it. Keyed by host (machine_name), like
// the clock itself: a draft made on one host never shows on another, while a
// workspace switch on the same host keeps it.
const pendingCadenceByHost = new Map();
let timelineResizeObserver = null;
let observedTimelineBody = null;

// ---------------------------------------------------------------------------
// Routines
registerOperationsReset(() => {
  closeRoutineEditors();
  resetRoutineCatalogue();
  resetRoutineFailureBadge();
});

function routineButton(payload, routine) {
  const selection = selectionSnapshot();
  const nextEnabled = !routine.enabled;
  const key = `routine:${selection.workspace}:${routine.name}`;
  const reason = controlReason(payload);
  const pending = pendingOperations.has(key);
  const button = operationSwitch({
    name: `Routine: ${routine.name}`,
    on: Boolean(routine.enabled),
    text: pending ? "Pending…" : nextEnabled ? "Enable" : "Disable",
    pending,
    reason: reason || "",
  });
  if (!reason) button.setAttribute("aria-description", `${nextEnabled ? "Enable" : "Disable"} ${routine.name} → ${routine.target}`);
  button.addEventListener("click", () => {
    if (reason || !selection.current()) return;
    return runOperation({
      selection, key, feedbackId: "routine-operation-feedback",
      pending: `Updating ${routine.name} → ${routine.target}…`, failure: "Routine change failed",
      render: () => { if (operationsState.lastOperations && routinesRenderOperations) routinesRenderOperations(operationsState.lastOperations); },
      request: () => postJson("/api/routines/toggle", {
        name: routine.name, source: routine.source, target: routine.target,
        machine_name: payload.machine_name, expected_enabled: routine.enabled, enabled: nextEnabled,
      }),
      refresh: () => routinesFetchOperations(),
      success: (result) => `${result.message}: ${routine.name} → ${routine.target}.`,
    });
  });
  return explainUnavailable(button, reason);
}

// The routine's open circuit breaker, or null [ORB-25103]: the scheduler has
// stopped firing it after repeated identical failures.
function trippedBreaker(routine) {
  return routine.breaker?.tripped ? routine.breaker : null;
}

// What the breaker's trial is doing, from the server's trial_phase and
// trial_expected_at, as the timeline reads them. trial_expected_at is the only
// expected firing. next_trial_at is not read: the server fills it with the
// update time while a trial runs or a bypass is pending, and an event trial
// keeps a backoff time that has already passed.
function breakerTrial(routine, breaker) {
  if (breaker.trial_phase === "in_flight") return { kind: "running" };
  if (routineState(routine) !== "active") return { kind: "idle" };
  if (breaker.trial_phase !== "armed") return { kind: "none" };
  const at = Date.parse(breaker.trial_expected_at);
  if (!Number.isFinite(at)) return { kind: "event" };
  return { kind: at > Date.now() ? "timed" : "due", at: breaker.trial_expected_at };
}

function trialText(trial) {
  if (trial.kind === "running") return "trial running";
  if (trial.kind === "timed") return `next trial ${relativeTime(trial.at)}`;
  if (trial.kind === "due") return "trial due";
  if (trial.kind === "event") return "armed for its next event";
  if (trial.kind === "none") return "no trial armed";
  return "";
}

// The history line of a tripped routine. The error class is named only when
// it adds to "failed", so the line never repeats the word.
function trippedText(routine, { includeTrial = true } = {}) {
  const breaker = trippedBreaker(routine);
  const cause = breaker.error_class && breaker.error_class !== "failed" ? ` (${breaker.error_class})` : "";
  const trial = includeTrial ? trialText(breakerTrial(routine, breaker)) : "";
  return `Tripped after repeated failures${cause}${trial ? ` · ${trial}` : ""}`;
}

// The row's Next trial cell for a tripped, active routine.
function trialCell(trial) {
  const timed = trial.kind === "timed" || trial.kind === "due";
  const main = { running: "Trial running", timed: `Trial ${relativeTime(trial.at)}`, due: "Trial due", event: "Armed", none: "No trial armed" }[trial.kind];
  const sub = timed ? `${clockHm(trial.at)} · tripped` : trial.kind === "event" ? "waits for its next event" : "tripped";
  return operationCell("Next trial", [
    el("span", { class: "operation-cell-main", text: main, title: timed ? time(trial.at) : "" }),
    el("span", { class: "operation-cell-sub", text: sub }),
  ]);
}

function trialDetail(trial) {
  if (trial.kind === "timed") return `Expected ${time(trial.at)}`;
  if (trial.kind === "due") return `Expected ${time(trial.at)}, not fired yet`;
  return "Not armed: the routine is not active";
}

function routineBreakerButton(payload, routine, action) {
  const selection = selectionSnapshot();
  const key = `routine-breaker:${selection.workspace}:${routine.name}`;
  const reason = actionReason(payload, "routine_breaker") || "";
  const pending = pendingOperations.has(key);
  const reset = action === "reset";
  const button = el("button", {
    class: `operation-button ${reset ? "primary" : "secondary"}`,
    text: pending ? "Pending…" : reset ? "Reset breaker" : "Fire once",
    "aria-description": reason || (reset
      ? `Close the breaker: ${routine.name} fires as scheduled again`
      : `Let ${routine.name} fire once on the next scheduler tick`),
  });
  button.type = "button";
  button.disabled = Boolean(reason) || pending;
  button.addEventListener("click", () => {
    if (reason || !selection.current() || pendingOperations.has(key)) return;
    return runOperation({
      selection, key, feedbackId: "routine-operation-feedback",
      pending: `${reset ? "Resetting" : "Bypassing"} the breaker of ${routine.name}…`, failure: "Breaker change failed",
      render: () => { if (operationsState.lastOperations && routinesRenderOperations) routinesRenderOperations(operationsState.lastOperations); },
      request: () => postJson("/api/routines/breaker", {
        name: routine.name, source: routine.source, action, machine_name: payload.machine_name,
      }),
      refresh: () => routinesFetchOperations(),
      success: (result) => `${result.message}: ${routine.name}.`,
    });
  });
  return explainUnavailable(button, reason);
}

function routineNextAt(routine) {
  return routine.next_evaluation?.at || routine.next_due || null;
}

function routineState(routine) {
  if (!routine.enabled) return "paused";
  return routine.effective === false ? "blocked" : "active";
}

export function jobIdFromTarget(target) {
  const match = /^job:(.+)$/.exec(String(target || ""));
  return match ? match[1] : null;
}

function jobLink(target) {
  const jobId = jobIdFromTarget(target);
  if (!jobId) return el("span", { class: "mono", text: target || "—" });
  const link = el("a", { class: "mono operation-run-link operation-job-link operation-link", text: jobId, title: `Open ${jobId} under Jobs` });
  link.href = "#jobs/catalogue";
  return link;
}

// One cron field as a membership test, or null for a shape this does not
// read (names, `L`, `?`): the caller then plots only the slot the server named.
function cronFieldMatcher(field, min, max) {
  const accepted = new Set();
  for (const part of String(field).split(",")) {
    const match = /^(?:\*|(\d+)(?:-(\d+))?)(?:\/(\d+))?$/.exec(part);
    if (!match) return null;
    const step = match[3] === undefined ? 1 : Number(match[3]);
    if (step < 1) return null;
    const ranged = part.startsWith("*") ? [min, max] : [Number(match[1]), match[2] === undefined ? (match[3] === undefined ? Number(match[1]) : max) : Number(match[2])];
    if (ranged[0] < min || ranged[1] > max || ranged[0] > ranged[1]) return null;
    for (let value = ranged[0]; value <= ranged[1]; value += step) accepted.add(value);
  }
  return (value) => accepted.has(value);
}

const cronZoneFormatters = new Map();
const CRON_WEEKDAYS = { Sun: 0, Mon: 1, Tue: 2, Wed: 3, Thu: 4, Fri: 5, Sat: 6 };

// Wall-clock fields of an instant in the host's IANA zone, or null when this
// browser cannot resolve that zone. Seasonal offsets come from Intl, so a
// window crossing a DST change is read in the offset in force at each minute,
// not the host's current offset.
function cronLocalParts(at, zoneName) {
  if (!zoneName) return null;
  try {
    let formatter = cronZoneFormatters.get(zoneName);
    if (!formatter) {
      formatter = new Intl.DateTimeFormat("en-US", {
        timeZone: zoneName, hourCycle: "h23",
        year: "numeric", month: "numeric", day: "numeric",
        hour: "numeric", minute: "numeric", weekday: "short",
      });
      cronZoneFormatters.set(zoneName, formatter);
    }
    const parts = {};
    for (const part of formatter.formatToParts(new Date(at))) parts[part.type] = part.value;
    const weekday = CRON_WEEKDAYS[parts.weekday];
    if (weekday === undefined) return null;
    return {
      minute: Number(parts.minute), hour: Number(parts.hour) % 24,
      date: Number(parts.day), month: Number(parts.month), weekday,
    };
  } catch {
    return null;
  }
}

// Every fire of a cron routine from its next slot to the end of the window.
// The server names only the next slot; the rest are the minutes after it that
// the cron expression matches, read in the host's cron zone. A zone-sensitive
// expression on a host whose zone is unknown keeps just the named slot.
function routineFireTimes(routine, first, until) {
  const fields = String(routine.cron || "").trim().split(/\s+/);
  if (fields.length !== 5 || routineEventDriven(routine)) return [first];
  const matchers = [
    cronFieldMatcher(fields[0], 0, 59), cronFieldMatcher(fields[1], 0, 23), cronFieldMatcher(fields[2], 1, 31),
    cronFieldMatcher(fields[3], 1, 12), cronFieldMatcher(fields[4], 0, 7),
  ];
  const zoneName = operationsState.hostCronZone?.name || null;
  const zoned = zoneName ? cronLocalParts(first, zoneName) : null;
  const offset = Number(operationsState.hostCronZone?.offset_seconds);
  if (matchers.includes(null) || (!zoned && !Number.isFinite(offset) && fields.slice(1).some((f) => f !== "*"))) return [first];
  const [minute, hour, dom, month, dow] = matchers;
  const zoneOffset = Number.isFinite(offset) ? offset * 1000 : 0;
  const times = [first];
  for (let at = Math.floor(first / 60_000) * 60_000 + 60_000; at <= until; at += 60_000) {
    const local = zoned ? cronLocalParts(at, zoneName) : null;
    const fieldsAt = local || (() => {
      const shifted = new Date(at + zoneOffset);
      return {
        minute: shifted.getUTCMinutes(), hour: shifted.getUTCHours(),
        date: shifted.getUTCDate(), month: shifted.getUTCMonth() + 1, weekday: shifted.getUTCDay(),
      };
    })();
    if (!fieldsAt) continue;
    const weekday = fieldsAt.weekday;
    // Day-of-month and day-of-week combine with OR unless one is a wildcard.
    const days = fields[2] !== "*" && fields[4] !== "*"
      ? dom(fieldsAt.date) || dow(weekday) || (weekday === 0 && dow(7))
      : dom(fieldsAt.date) && (dow(weekday) || (weekday === 0 && dow(7)));
    if (minute(fieldsAt.minute) && hour(fieldsAt.hour) && month(fieldsAt.month) && days) times.push(at);
  }
  return times;
}

// Measure the real label boxes after rendering; their font metrics and track width vary by viewport.
function layoutRoutineTimelineLabels(track) {
  const width = track.clientWidth;
  if (width <= 0) return;

  // A phone draws no names under the line, so none takes a row of its own.
  const labels = Array.from(track.querySelectorAll(".operation-timeline-label")).filter((label) => label.getClientRects().length);
  for (const label of labels) label.style.maxWidth = `${width}px`;

  const placements = labels.map((label) => {
    const tick = label.closest(".operation-timeline-tick");
    const tickPosition = ((Number.parseFloat(tick.style.left) || 0) / 100) * width;
    const labelWidth = label.getBoundingClientRect().width;
    const center = Math.min(width - labelWidth / 2, Math.max(labelWidth / 2, tickPosition));
    return { label, labelWidth, labelHeight: label.getBoundingClientRect().height, tickPosition, center };
  }).sort((a, b) => a.center - b.center);

  const rows = [];
  for (const placement of placements) {
    const left = placement.center - placement.labelWidth / 2;
    const right = placement.center + placement.labelWidth / 2;
    let row = rows.findIndex((placed) => placed.intervals.every((interval) => right + 4 <= interval.left || interval.right + 4 <= left));
    if (row < 0) row = rows.push({ intervals: [], placements: [], height: 0 }) - 1;
    rows[row].intervals.push({ left, right });
    rows[row].placements.push(placement);
    rows[row].height = Math.max(rows[row].height, placement.labelHeight);
    placement.label.style.marginTop = "";
    placement.label.style.transform = `translateX(${placement.center - placement.tickPosition}px)`;
  }

  let rowTop = 0;
  for (const row of rows) {
    for (const placement of row.placements) placement.label.style.marginTop = `${rowTop}px`;
    rowTop += row.height + 4;
  }
  track.style.height = `${Math.max(39, 18 + rowTop)}px`;
  track.dataset.labelLayoutWidth = String(width);
}

function watchRoutineTimelineSize(track) {
  const body = $("routines-body");
  if (typeof ResizeObserver === "function" && body && observedTimelineBody !== body) {
    timelineResizeObserver ||= new ResizeObserver(() => {
      const current = body.querySelector(".operation-timeline-track");
      if (current) layoutRoutineTimelineLabels(current);
    });
    timelineResizeObserver.observe(body);
    observedTimelineBody = body;
  }
  if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => layoutRoutineTimelineLabels(track));
}

// The next hour as a strip: where each routine's slots land. An unguarded
// active routine's slot will fire; a slot of a routine with a `when` guard is
// conditional, because the sweep holds or skips it while the guard is closed
// and the status read does not evaluate the guard; paused routines are drawn
// apart so an operator sees skipped slots, not only live ones. A routine due
// several times in the hour is drawn at each of its slots.
function routineTimeline(routines, now = Date.now()) {
  const horizon = 60 * 60_000;
  const due = routines
    .flatMap(routine => {
      const breaker = trippedBreaker(routine);
      const active = routineState(routine) === "active";
      if (breaker) {
        if (!active || breaker.trial_phase !== "armed") return [];
        const at = Date.parse(breaker.trial_expected_at);
        if (!Number.isFinite(at) || at < now - 60_000 || at > now + horizon) return [];
        return [{ routine, kind: "trial", at, repeat: false }];
      }
      const first = Date.parse(routineNextAt(routine));
      if (!Number.isFinite(first) || first < now - 60_000 || first > now + horizon) return [];
      const kind = !active ? "skipped" : routine.trigger?.when ? "guarded" : "fires";
      const times = routineFireTimes(routine, first, now + horizon);
      return times.map((at, index) => ({ routine, kind, at, repeat: index > 0 }));
    })
    .sort((a, b) => a.at - b.at);
  const strip = el("section", { class: "operation-timeline" });
  strip.setAttribute("aria-label", "Next hour");
  const fires = due.filter(slot => slot.kind === "fires");
  const guarded = due.filter(slot => slot.kind === "guarded");
  const trials = due.filter(slot => slot.kind === "trial").length;
  const active = new Set(fires.map(slot => slot.routine)).size;
  const summary = [
    fires.length ? `${fires.length} fire${fires.length === 1 ? "" : "s"} from ${active} active routine${active === 1 ? "" : "s"}` : "",
    guarded.length ? `${guarded.length} conditional on a guard` : "",
    trials ? `${trials} breaker trial${trials === 1 ? "" : "s"}` : "",
  ].filter(Boolean).join(" · ");
  strip.appendChild(el("div", { class: "operation-timeline-head" }, [
    el("strong", { text: "Next hour" }),
    el("span", { class: "operation-timeline-range mono", text: `${clockHm(now, { zone: false })} → ${clockHm(now + horizon)}` }),
    el("span", { class: "operation-timeline-summary", text: summary || (due.length ? "all slots paused" : "nothing is due in the next hour") }),
    el("span", { class: "operation-timeline-legend" }, [
      fires.length ? el("span", { class: "operation-timeline-key fires", text: "will fire" }) : null,
      guarded.length ? el("span", { class: "operation-timeline-key guarded", text: "when guard is open" }) : null,
      trials ? el("span", { class: "operation-timeline-key trial", text: "breaker trial" }) : null,
      due.some(slot => slot.kind === "skipped") ? el("span", { class: "operation-timeline-key skipped", text: "paused · slot skipped" }) : null,
    ]),
  ]));
  const track = el("div", { class: "operation-timeline-track" });
  track.appendChild(el("div", { class: "operation-timeline-axis" }));
  // Label rows are assigned from their rendered pixel widths after the track
  // enters the DOM. Repeated fires keep their tick marks but do not add labels.
  due.forEach(({ routine, at, repeat, kind }) => {
    const pct = Math.min(100, Math.max(0, ((at - now) / horizon) * 100));
    const label = repeat ? null : el("span", { class: "operation-timeline-label mono", text: routine.name });
    const tick = el("div", { class: `operation-timeline-tick ${kind}` }, [
      el("span", { class: "operation-timeline-mark" }),
      label,
    ]);
    tick.style.left = `${pct}%`;
    tick.title = `${routine.name} · ${clockHm(at)}${kind === "trial" ? " · breaker trial" : kind === "skipped" ? " · paused" : kind === "guarded" ? " · fires only if its when guard is open" : ""}`;
    tick.setAttribute("aria-label", tick.title);
    tick.tabIndex = 0;
    track.appendChild(tick);
  });
  watchRoutineTimelineSize(track);
  strip.appendChild(track);
  return strip;
}

function routineFailureText(routine) {
  const breaker = trippedBreaker(routine);
  if (breaker) return trippedText(routine);
  const streak = routine.failure_streak;
  if (!streak?.count) return "";
  return `Failing ${streak.truncated ? "at least " : ""}${streak.count} fire${streak.count === 1 ? "" : "s"} in a row since ${time(streak.since)}${streak.truncated ? " or earlier" : ""}`;
}

// Failing repeatedly but still firing: a tripped routine is reported as
// tripped instead.
function failingRoutines(routines) {
  return routines.filter(routine => !trippedBreaker(routine) && routine.failure_streak?.count >= 3);
}

function trippedRoutines(routines) {
  return routines.filter(routine => trippedBreaker(routine));
}

// Everything the Health rail warns about: tripped and failing routines.
function routinesNeedingAttention(routines) {
  return [...trippedRoutines(routines), ...failingRoutines(routines)];
}

export function scopedRoutines(payload) {
  const workspace = selectedWorkspaceName();
  return workspace ? (payload.routines || []).filter(routine => routine.source === workspace) : [];
}

// The last successfully read failing list for the current host/workspace
// visit, or null when no read has succeeded since the last scope reset. A
// failed read consults it: unknown must not read as "no failing routines".
let knownFailingRoutines = null;

function paintRoutineFailureBadge(failures, { unavailable = false } = {}) {
  const node = $("rail-count-routine-failures");
  if (!node) return;
  node.hidden = failures.length === 0 && !unavailable;
  node.dataset.stale = unavailable ? "true" : "false";
  if (failures.length) {
    const full = `${failures.length} routine${failures.length === 1 ? "" : "s"}${unavailable ? " (stale)" : ""}`;
    setRailCountText(node, full, String(failures.length));
    setBadgeDescription(node, `${failures.map(routine => `${routine.name}: ${routineFailureText(routine)}`).join("; ")}. ${unavailable ? "The latest refresh failed, so this is the last known state. " : ""}See Automation › Routines.`);
  } else if (unavailable) {
    setRailCountText(node, "routines ?", "?");
    setBadgeDescription(node, "Routine failure status is unavailable: the read failed. It retries on the next refresh.");
  } else {
    node.textContent = "";
    setBadgeDescription(node, "");
  }
}

// A successful payload (or a scope reset): paint it and remember it.
export function updateRoutineFailureBadge(routines) {
  routineFailureRequest += 1;
  knownFailingRoutines = routinesNeedingAttention(routines);
  paintRoutineFailureBadge(knownFailingRoutines);
}

// A host/workspace switch forgets the prior scope entirely: nothing is known
// about the new one until a read succeeds.
function resetRoutineFailureBadge() {
  routineFailureRequest += 1;
  knownFailingRoutines = null;
  paintRoutineFailureBadge([]);
}

// A failed read observes nothing. Keep the last known warning and mark it
// stale; with no prior read for this scope show the status as unavailable.
// A last known empty list stays hidden, as for the Jobs pill.
function markRoutineFailuresUnavailable() {
  if (knownFailingRoutines && knownFailingRoutines.length === 0) return;
  paintRoutineFailureBadge(knownFailingRoutines || [], { unavailable: true });
}

// Keep Health's warning visible from every tab, including before Routines is
// opened. A reply from an earlier host/workspace visit must not restore it.
export async function peekRoutineFailures(read = null) {
  if (isAggregateView() || !selectedWorkspaceName()) {
    updateRoutineFailureBadge([]);
    return;
  }
  const visit = captureWorkspaceVisit();
  const request = ++routineFailureRequest;
  try {
    const payload = await (read || fetchJson("/api/routines"));
    if (visit.isCurrent() && request === routineFailureRequest) updateRoutineFailureBadge(scopedRoutines(payload));
  } catch (_) {
    if (visit.isCurrent() && request === routineFailureRequest) markRoutineFailuresUnavailable();
  }
}

function routineFireStrip(routine, workspaceId) {
  const fires = routine.recent_fires || (routine.last_fire ? [routine.last_fire] : []);
  if (!fires.length) return null;
  const strip = el("div", { class: "routine-fire-strip", role: "group", "aria-label": "Recent fires, oldest to newest" });
  for (const fire of [...fires].reverse()) {
    const label = `${fire.state || "unknown"} · ${time(fire.slot || fire.started_at)} · attempt ${fire.attempt || 1}${fire.run_id ? ` · Open run ${fire.run_id}` : " · No run was dispatched"}`;
    const node = fire.run_id ? runLink(fire.run_id, workspaceId, "") : el("span");
    node.className = "routine-fire";
    node.title = label;
    node.setAttribute("aria-label", label);
    node.appendChild(outcomeDot(fire.state));
    strip.appendChild(node);
  }
  return strip;
}

function routineFailureSummary(routines) {
  const tripped = trippedRoutines(routines);
  const failures = failingRoutines(routines);
  if (!tripped.length && !failures.length) return null;
  const heading = [
    tripped.length ? `${tripped.length} routine${tripped.length === 1 ? "" : "s"} tripped` : null,
    failures.length ? `${failures.length} routine${failures.length === 1 ? "" : "s"} failing repeatedly` : null,
  ].filter(Boolean).join(" · ");
  return el("aside", { class: "routine-failures", role: "status" }, [
    el("strong", { text: heading }),
    ...[...tripped, ...failures].map(routine => el("div", { text: `${routine.name} · ${routineFailureText(routine)}` })),
  ]);
}

// What stands at the right of a phone row: why the routine will not fire, or
// when it next does.
function routineFigure(routine, trial) {
  const failed = (text) => el("span", { class: "list-row-failed", text });
  if (!routine.enabled) return el("span", { class: "muted", text: "paused" });
  if (routineState(routine) === "blocked") return failed("blocked");
  if (trial.kind !== "idle") return failed("tripped");
  if (routine.automation?.condition?.stall) return failed("stalled");
  const at = routineNextAt(routine);
  return at ? relativeTime(at) : (routine.next_evaluation?.state || "").replaceAll("_", " ");
}

function routineRowKey(workspaceId, routine) {
  return `routine:${workspaceId}:${routine.name}`;
}

function routineEditor(payload, routine) {
  return routineEditorElement({ payload, routine, nextAt: routineNextAt(routine), onClose: (saved) => {
    if (saved) routinesFetchOperations().catch(() => {});
    else if (operationsState.lastOperations && routinesRenderOperations) routinesRenderOperations(operationsState.lastOperations, { force: true });
  } });
}

// The phone form: name and next fire, then cadence and job. A stall, a tripped
// breaker and a failure streak are said in full on the closed row.
function routinePhoneRow(payload, routine, workspaceId) {
  const fire = routine.last_fire;
  const state = routineState(routine);
  const breaker = trippedBreaker(routine);
  const trial = breaker ? breakerTrial(routine, breaker) : { kind: "idle" };
  const condition = routine.automation?.condition;
  const detailsKey = `routine:${routine.name}`;
  const nextAt = routineNextAt(routine);
  // The Guard pair below shows trigger.when, as it already does for cron
  // (whose cadence text carries no guard), so the phone cadence omits it and
  // the predicate appears once when the row is opened.
  const cadence = routineEventDriven(routine) ? routineScheduleText(routine, { includeGuard: false }) : cronText(routine.cron, nextAt);
  const failure = breaker ? trippedText(routine, { includeTrial: false }) : routineFailureText(routine);
  const stall = condition?.stall ? `Stalled ${time(condition.stall.at)}: ${condition.stall.detail}. Nothing fires until the stall is cleared.` : "";
  const alerts = [stall, failure].filter(Boolean);
  const next = trial.kind !== "idle" ? trialText(trial)
    : !routine.enabled || state === "blocked" ? (nextAt ? `would be ${clockHm(nextAt)}` : "Not scheduled")
    : stall ? "Stalled"
    : nextAt ? `${relativeTime(nextAt) || ""} · ${clockHm(nextAt)}`
    : nextEvaluationText(routine.next_evaluation, routine.next_due, routine.trigger);
  const fires = routineFireStrip(routine, workspaceId);
  const edit = routineEditButton({ payload, routine, onOpened: () => { if (routinesRenderOperations) routinesRenderOperations(operationsState.lastOperations || payload, { force: true }); } });
  const job = jobIdFromTarget(routine.target) || routine.target;
  const runs = jobLink(routine.target);
  runs.replaceChildren(...breakable(job));
  const row = listRow({
    key: routineRowKey(workspaceId, routine),
    title: routine.name,
    figure: routineFigure(routine, trial),
    facts: [cadence, job],
    alert: alerts.length ? el("div", { class: "list-row-alert" }, alerts.map((text) => el("p", { text }))) : null,
    body: [
      listPair("Enabled", routineButton(payload, routine)),
      listPair("Runs", runs),
      listPair("Cadence", [el("span", { class: "list-row-text" }, [
        el("span", { text: [cadence, condition ? conditionStateLabel(condition) : null].filter(Boolean).join(" · ") }),
        !routineEventDriven(routine) && routine.cron && cadence !== routine.cron ? el("span", { class: "mono", text: ` · ${routine.cron}` }) : null,
      ]), edit]),
      !routine.trigger?.condition && routine.trigger?.when ? listPair("Guard", el("span", { class: "mono", text: routine.trigger.when })) : null,
      routineEditor(payload, routine),
      listPair(trial.kind !== "idle" ? "Next trial" : "Next fire", el("span", { text: next })),
      breaker && ["timed", "due", "idle"].includes(trial.kind) ? listPair("Trial", el("span", { text: trialDetail(trial) })) : null,
      listPair("Last run", fire ? [
        el("span", { class: "operation-outcome" }, [
          outcomeDot(fire.state),
          el("span", { text: `${fire.state || "unknown"} ${relativeTime(fire.finished_at || fire.started_at) || ""}`.trim(), title: time(fire.finished_at || fire.started_at) }),
        ]),
        durationText(fire.duration_ms) ? el("span", { class: "mono", text: durationText(fire.duration_ms) }) : null,
        fire.run_id ? runLink(fire.run_id, workspaceId) : null,
      ] : el("span", { class: "muted", text: "Never" })),
      fires ? listPair("Recent fires", fires) : null,
      breaker ? el("div", { class: "routine-breaker-actions" }, [
        routineBreakerButton(payload, routine, "reset"),
        routineBreakerButton(payload, routine, "bypass"),
      ]) : null,
      breaker ? listPair("Breaker", el("span", { text: `Tripped ${time(breaker.tripped_at)} · ${breaker.error_class || "failed"} · trip ${breaker.trips}${breaker.last_run_id ? ` · run ${breaker.last_run_id}` : ""}` })) : null,
      listPair("Workspace", el("span", { text: routine.source })),
      listPair("Last check", el("span", { text: time(routine.last_evaluated_slot || routine.first_observed_at) || "—" })),
      routine.orbit_default ? listPair("Source", orbitDefaultBadge()) : null,
      renderAutomation(routine.automation, `${detailsKey}:automation`, { kind: "routine", name: routine.name, workspace: workspaceId }),
      routine.description ? el("p", { class: "operation-description", text: routine.description }) : null,
    ],
  });
  row.classList.add("routine-card", state);
  return row;
}

function routineRow(payload, routine, workspaceId) {
  if (phoneRows.matches) return routinePhoneRow(payload, routine, workspaceId);
  const fire = routine.last_fire;
  const state = routineState(routine);
  const breaker = trippedBreaker(routine);
  const trial = breaker ? breakerTrial(routine, breaker) : { kind: "idle" };
  const detailsKey = `routine:${routine.name}`;
  const nextAt = routineNextAt(routine);
  const card = el("article", { class: `operation-row routine-card ${state}` });
  const identity = el("div", { class: "operation-identity" }, [
    el("strong", { text: routine.name }),
    state === "blocked" ? el("span", { class: "operation-state blocked", text: "blocked" }) : null,
    breaker ? el("span", { class: "operation-state blocked", text: "tripped" }) : null,
    routine.automation?.condition?.stall ? el("span", { class: "operation-state blocked", text: "stalled" }) : null,
  ]);
  const condition = routine.automation?.condition;
  const cadence = routineEventDriven(routine)
    ? [
      el("span", { class: "operation-cell-main", text: routineScheduleText(routine) }),
      condition ? el("span", { class: "operation-cell-sub", text: conditionStateLabel(condition) }) : null,
    ]
    : (() => {
      const cadenceLabel = cronText(routine.cron, nextAt);
      return [
        el("span", { class: "operation-cell-main", text: cadenceLabel }),
        routine.cron && cadenceLabel !== routine.cron ? el("span", { class: "operation-cell-sub mono", text: routine.cron }) : null,
      ];
    })();
  const lastRun = fire
    ? [
      el("span", { class: "operation-cell-main operation-outcome" }, [
        outcomeDot(fire.state),
        el("span", { text: `${fire.state || "unknown"} ${relativeTime(fire.finished_at || fire.started_at) || ""}`.trim(), title: time(fire.finished_at || fire.started_at) }),
      ]),
      el("span", { class: "operation-cell-sub" }, [
        durationText(fire.duration_ms) ? el("span", { class: "mono", text: durationText(fire.duration_ms) }) : null,
        fire.run_id ? runLink(fire.run_id, workspaceId) : null,
      ].filter(Boolean)),
    ]
    : [el("span", { class: "operation-cell-main muted", text: "Never" })];
  lastRun.push(routineFireStrip(routine, workspaceId));
  if (breaker || routine.failure_streak?.count) {
    lastRun.push(el("span", { class: "operation-cell-sub routine-failure-streak", text: breaker ? trippedText(routine, { includeTrial: false }) : routineFailureText(routine) }));
  }
  card.append(...[
    el("div", { class: "operation-row-head" }, [
      operationCell("", [routineButton(payload, routine)], "operation-cell-control"),
      operationCell("Routine", [
        identity,
        routine.orbit_default ? el("span", { class: "operation-cell-sub operation-chips" }, [orbitDefaultBadge()]) : null,
        el("span", { class: "operation-cell-sub" }, [el("span", { text: "runs " }), jobLink(routine.target)]),
      ], "operation-cell-identity"),
      operationCell("Cadence", [...cadence, routineEditButton({ payload, routine, onOpened: () => { if (routinesRenderOperations) routinesRenderOperations(operationsState.lastOperations || payload, { force: true }); } })]),
      trial.kind !== "idle"
        ? trialCell(trial)
        : breaker && state !== "active"
        ? operationCell("Next fire", [
          el("span", { class: "operation-cell-main muted", text: nextAt ? `would be ${clockHm(nextAt)}` : "Paused", title: nextAt ? time(nextAt) : "" }),
          el("span", { class: "operation-cell-sub", text: nextAt ? "paused · hypothetical" : "no scheduled fire" }),
        ])
        : routine.enabled
        ? whenCell("Next fire", nextAt, { fallback: nextEvaluationText(routine.next_evaluation, routine.next_due, routine.trigger) })
        : operationCell("Next fire", [el("span", { class: "operation-cell-main muted", text: nextAt ? `would be ${clockHm(nextAt)}` : "Paused" })]),
      operationCell("Last run", lastRun),
    ]),
    breaker ? el("div", { class: "routine-breaker-actions" }, [
      routineBreakerButton(payload, routine, "reset"),
      routineBreakerButton(payload, routine, "bypass"),
    ]) : null,
    operationDetails(detailsKey, [
      el("div", { class: "operation-target mono", text: routine.target }),
      el("div", { class: "operation-grid" }, [
        field("Source workspace", routine.source),
        field("Schedule", routineScheduleText(routine)),
        field("Last evaluation", time(routine.last_evaluated_slot || routine.first_observed_at)),
        field("Next evaluation", nextEvaluationText(routine.next_evaluation, routine.next_due, routine.trigger)),
        field("Last fire", fire ? time(fire.finished_at || fire.started_at) : "Never"),
        field("Linked run / outcome", fire ? `${fire.run_id || "No run"} · ${fire.state}` : "No fire recorded"),
        breaker ? field("Circuit breaker", `Tripped ${time(breaker.tripped_at)} · ${breaker.error_class || "failed"} · trip ${breaker.trips}${breaker.last_run_id ? ` · run ${breaker.last_run_id}` : ""}`) : null,
        breaker && ["timed", "due", "idle"].includes(trial.kind) ? field("Trial", trialDetail(trial)) : null,
      ].filter(Boolean)),
      renderAutomation(routine.automation, `${detailsKey}:automation`, { kind: "routine", name: routine.name, workspace: workspaceId }),
      routine.description ? el("p", { class: "operation-description", text: routine.description }) : null,
    ]),
  ].filter(Boolean));
  const editor = routineEditor(payload, routine);
  if (editor) card.insertBefore(editor, card.lastChild);
  return card;
}

function openEditedRoutineRows(payload) {
  const workspaceId = selectedWorkspace()?.id || null;
  if (!workspaceId) return;
  for (const routine of scopedRoutines(payload)) {
    if (routineEditorOpen(routine)) openListRow(routineRowKey(workspaceId, routine));
  }
}

phoneRows.addEventListener("change", () => {
  if (!operationsState.lastOperations || !routinesRenderOperations) return;
  if (operationsState.lastOperations.clock) placeClockPanel(operationsState.lastOperations.clock);
  if (phoneRows.matches) openEditedRoutineRows(operationsState.lastOperations);
  routinesRenderOperations(operationsState.lastOperations, { force: true, clock: false });
});

export function renderRoutineRows(payload, body, { workspace, workspaceId, routines, inactive, ownerOnly }) {
  const focused = body.contains(document.activeElement) ? document.activeElement?.dataset?.routineFocus : null;
  const selection = focused === "filter" ? [document.activeElement.selectionStart, document.activeElement.selectionEnd] : null;
  const restoreRowFocus = holdRowFocus(body);
  body.textContent = "";
  if (!workspace) {
    body.appendChild(el("div", { class: "operations-readonly-note", text: `All-workspace mode is read-only. Select one workspace; this machine is already resolved as ${payload.machine_name}.` }));
  }
  if (routines.length === 0 && inactive.length === 0 && ownerOnly.length === 0) {
    body.appendChild(el("div", { class: "empty-state", text: workspace ? "No routines are defined by this workspace." : "Select a workspace to list its routines." }));
  } else if (routines.length) {
    const warning = routineFailureSummary(routines);
    if (warning) body.appendChild(warning);
    body.appendChild(createRoutineCatalogue({ payload, routines, workspaceId, renderRow: routineRow, renderTimeline: routineTimeline, routineState, failingRoutines }));
  }
  if (inactive.length) {
    body.appendChild(inactivePluginGroup(inactive.map((routine) => ({ name: routine.name, detail: routine.target, reason: routine.reason })), "fires"));
  }
  if (ownerOnly.length) {
    body.appendChild(inactivePluginGroup(
      ownerOnly.map((routine) => ({ name: routine.name, detail: routine.target, reason: routine.reason, state: "owner-only", orbitDefault: routine.orbit_default })),
      "fires", "Owner only", "this replica schedules only worktree GC and store GC on a cron trigger · enable these on the owner machine",
    ));
  }
  if (workspace) {
    const toggle = inactivePluginToggle(payload.inactive_plugin_counts?.[workspace] || 0);
    if (toggle) body.appendChild(toggle);
  }
  restoreRowFocus();
  if (focused) {
    const control = body.querySelector(`[data-routine-focus="${focused}"]`);
    control?.focus({ preventScroll: true });
    if (selection) control?.setSelectionRange(...selection);
  }
}

function clockButton(payload, action, label) {
  const selection = selectionSnapshot();
  const key = `clock:${payload.machine_name}`;
  const unavailable = clockUnavailable(payload.clock);
  const reason = unavailable
    ? clockUnavailableReason(payload.clock)
    : controlReason(payload, "clock_service");
  const button = el("button", { class: "operation-button", text: pendingOperations.has(key) ? "Pending…" : label, "aria-description": reason });
  button.type = "button";
  button.disabled = Boolean(reason) || pendingOperations.has(key);
  button.addEventListener("click", () => {
    if (reason || unavailable || !selection.current() || pendingOperations.has(key)) return;
    const verb = action === "enable" ? "Start" : "Stop";
    if (!window.confirm(`${verb} the ${payload.clock.provider} clock on ${payload.machine_name}? This does not change any routine definition.`)) return;
    return runOperation({
      selection, key, feedbackId: "clock-operation-feedback",
      pending: `${verb} host clock…`, failure: "Clock service change failed",
      render: () => { if (operationsState.lastOperations) renderClock(operationsState.lastOperations); },
      request: () => postJson("/api/routines/clock", {
        action, machine_name: payload.machine_name, expected_enabled: payload.clock.enabled,
        expected_cadence_seconds: payload.clock.configured_cadence_seconds,
      }),
      refresh: () => routinesFetchOperations(),
      success: (result) => `${result.message} on ${payload.machine_name}.`,
    });
  });
  return explainUnavailable(button, reason);
}

// The clock is one host-wide fact that governs every routine, so it reads as
// a status bar above the list rather than a card beside it.
// On a phone the routines come first and the clock follows them. A clock that
// is not healthy is part of what is failing, so it keeps its place above.
function placeClockPanel(clock) {
  const panel = $("clock-panel");
  const routines = $("routines-panel");
  if (!panel || !routines) return;
  const after = phoneRows.matches && clock.health === "healthy";
  const placed = Boolean(panel.compareDocumentPosition(routines) & Node.DOCUMENT_POSITION_PRECEDING);
  if (placed === after) return;
  // Moving a panel drops the focus it holds.
  const focused = panel.contains(document.activeElement) ? document.activeElement : null;
  if (after) routines.after(panel);
  else routines.before(panel);
  focused?.focus({ preventScroll: true });
}

export function renderClock(payload) {
  const clock = payload.clock;
  const body = $("clock-body");
  body.textContent = "";
  const unavailable = clockUnavailable(clock);
  const reason = unavailable
    ? clockUnavailableReason(clock)
    : controlReason(payload, "clock_cadence");
  const selection = selectionSnapshot();
  const key = `clock:${payload.machine_name}`;
  const active = clock.enabled || clock.running === true;
  const serviceLabel = `service ${clockServiceText(clock)}`;
  const cadenceLabel = unavailable ? "Unknown" : cadenceText(clock.configured_cadence_seconds);
  const effectiveCadenceLabel = unavailable ? "Unknown" : cadenceText(clock.effective_cadence_seconds);
  const actions = el("div", { class: "operation-clock-actions" });
  actions.appendChild(clockButton(
    payload,
    unavailable ? "enable" : (active ? "disable" : "enable"),
    unavailable ? "Clock unavailable" : (active ? "Pause clock" : "Enable clock"),
  ));
  // A cadence the operator picked but has not applied yet outlives this render;
  // it clears once its own host reports that value as configured, whoever
  // applied it. Another host's draft is neither shown nor applied here.
  const cadenceHost = payload.machine_name || "";
  let pendingCadenceSeconds = pendingCadenceByHost.get(cadenceHost) ?? null;
  if (pendingCadenceSeconds === clock.configured_cadence_seconds) {
    pendingCadenceByHost.delete(cadenceHost);
    pendingCadenceSeconds = null;
  }
  const selectedCadence = pendingCadenceSeconds ?? clock.configured_cadence_seconds;
  const cadence = el("select", { class: "operation-cadence", title: "Clock cadence" });
  const cadences = new Set([60, 300, 900, 1800, 3600]);
  if (Number.isFinite(selectedCadence)) cadences.add(selectedCadence);
  for (const seconds of [...cadences].sort((a, b) => a - b)) {
    const option = el("option", { text: seconds === 60 ? "Every minute" : `Every ${seconds / 60} minutes` });
    option.value = String(seconds);
    option.selected = seconds === selectedCadence;
    cadence.appendChild(option);
  }
  cadence.disabled = Boolean(reason) || pendingOperations.has(key);
  const apply = el("button", { class: "operation-button secondary", text: pendingOperations.has(key) ? "Pending…" : "Apply cadence", "aria-description": "Reload cadence without changing whether the clock is enabled" });
  apply.type = "button";
  const syncApplyState = (chosen) => {
    apply.disabled = Boolean(reason) || pendingOperations.has(key) || chosen === clock.configured_cadence_seconds;
  };
  syncApplyState(selectedCadence);
  cadence.addEventListener("change", () => {
    pendingCadenceSeconds = Number(cadence.value);
    pendingCadenceByHost.set(cadenceHost, pendingCadenceSeconds);
    syncApplyState(pendingCadenceSeconds);
  });
  apply.addEventListener("click", () => {
    if (reason || unavailable || !selection.current()) return;
    return runOperation({
      selection, key, feedbackId: "clock-operation-feedback",
      pending: `Changing cadence to ${cadence.value}s…`, failure: "Cadence change failed",
      render: () => { if (operationsState.lastOperations) renderClock(operationsState.lastOperations); },
      request: () => postJson("/api/routines/clock", {
        action: "set_cadence", machine_name: payload.machine_name, expected_enabled: clock.enabled,
        expected_cadence_seconds: clock.configured_cadence_seconds, cadence_seconds: Number(cadence.value),
      }),
      refresh: () => routinesFetchOperations(),
      success: (result) => `${result.message}; service is ${clockServiceText(result.clock)}.`,
    });
  });
  actions.append(cadence, explainUnavailable(apply, reason));

  body.append(
    el("div", { class: "operation-clock-bar" }, [
      el("div", { class: "operation-clock-summary" }, [
        el("span", { class: `operation-state ${clock.health}`, text: clock.health }),
        el("span", { class: "mono", text: unavailable ? (clock.provider || "unknown") : clock.provider }),
        el("span", { text: serviceLabel }),
      ]),
      el("div", { class: "operation-row-facts operation-clock-facts" }, [
        operationFact("Cadence", cadenceLabel),
        operationFact("Last tick", clock.last_tick_at ? (relativeTime(clock.last_tick_at) || time(clock.last_tick_at)) : unavailable ? "Unknown" : "Not exposed", clock.last_tick_at ? time(clock.last_tick_at) : ""),
        operationFact("Next tick", clockTickText(clock.next_tick_at, clock)),
      ]),
      actions,
    ]),
    operationDetails("clock", [
      el("div", { class: "operation-grid" }, [
        field("Configured cadence", cadenceLabel),
        field("Effective cadence", effectiveCadenceLabel),
        field("Loaded", unavailable ? "Unknown" : clock.loaded ? "Yes" : "No"),
        field("Running / waiting", unavailable ? "Unknown" : clock.running == null ? "Provider does not expose" : clock.running ? "Yes" : "No"),
        field("Last tick", clock.last_tick_at ? time(clock.last_tick_at) : unavailable ? "Unknown" : "Provider does not expose"),
        field("Next expected tick", clockTickText(clock.next_tick_at, clock)),
      ]),
    ]),
  );
  if (clock.health_issue) body.appendChild(el("p", { class: "operation-control-note error", text: clock.health_issue }));
  $("clock-host").textContent = payload.machine_name || "unknown machine";
  placeClockPanel(clock);
}
