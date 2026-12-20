// Why a backlog task is not starting: the drain readiness snapshot, shared by
// the Tasks dock (operations.js) and the Tasks list (tasks.js).
// The Drain card owns the fetch and hands each payload to `setDrainReadiness`;
// the Tasks list reads each task's pool and wait back for its readiness dot and
// the Backlog card's readiness strip, and repaints on a change. A task detail's
// Readiness card asks for its own task's entry and words it with the same
// `drainReadinessView`, so the dot and the card never disagree.

import { detailsPanel, el, getWorkspace, onWorkspaceChange } from './common.js';
import { taskDispatchIdentity } from './task-shared.js';

// Readiness reasons that mean "waiting on another task or run": a context lock, a
// grouped member, a reserved surface, a same-wave deferral or a live child's claim.
// A task with no footprint waiting for its pilot (`awaiting_footprint`) or for
// an exclusive slot (`awaiting_exclusive_slot`) has no lock holder, so it
// waits in "other" under its own words.
export const DRAIN_LOCK_REASONS = new Set(["context_lock_conflict", "group_member_conflict", "surface_reserved", "conflict_deferred", "claimed_by_live_child"]);

// Readiness reasons that mean "waiting on slots or host pressure": a full
// workspace, a throttle, a scheduled shutdown or stopped admissions.
const DRAIN_CAPACITY_REASONS = new Set(["capacity_saturated", "resource_throttled", "host_shutdown_scheduled", "admissions_stopped", "cpu_light_budget_full"]);

// A task whose `os:` tags this host's OS does not satisfy waits for a host of
// its own (a pull-drain follower on that OS, say), and one a pilot found needs
// native evidence from another OS waits for the `os:` tag readiness names.
const DRAIN_HOST_WAIT_REASONS = new Set(["host_os_mismatch", "native_os_required"]);

export function drainReason(task) {
  return typeof task.reason === "string" && task.reason.trim() ? task.reason : "unknown";
}

// Holder ids for a lock-blocked row. Context locks report
// `conflicts[].locking_task_id`; same-wave deferrals report
// `conflicts[].blocking_task_id` plus `blocking_task_ids`; live-child claims
// report only `run_ids`, which have no task holder.
function drainHolders(task) {
  const holders = new Set();
  for (const conflict of Array.isArray(task.conflicts) ? task.conflicts : []) {
    for (const holder of [conflict?.locking_task_id, conflict?.blocking_task_id]) {
      if (typeof holder === "string" && holder) holders.add(holder);
    }
  }
  for (const holder of Array.isArray(task.blocking_task_ids) ? task.blocking_task_ids : []) {
    if (typeof holder === "string" && holder) holders.add(holder);
  }
  return [...holders].sort();
}

// Which pool group a readiness entry falls in. Every entry lands in exactly one.
function drainPoolKey(task) {
  const reason = drainReason(task);
  return task.eligible === true ? "eligible"
    : DRAIN_LOCK_REASONS.has(reason) ? "locks"
    : DRAIN_CAPACITY_REASONS.has(reason) ? "capacity" : "other";
}

const WAIT_LABELS = {
  capacity_saturated: "no free slot",
  resource_throttled: "throttled",
  host_shutdown_scheduled: "shutdown scheduled",
  admissions_stopped: "admissions stopped",
  cpu_light_budget_full: "cpu budget full",
  provider_limit: "provider limit",
  provider_backoff: "provider backoff",
  active_pilot_preparation: "pilot preparing",
  task_pilot_preparation_required: "needs pilot",
  unmet_dependency: "waits on deps",
  // No context files: the drain waits for the pilot to prepare a footprint,
  // or for no other leaf to be in flight so it runs alone.
  awaiting_footprint: "awaiting footprint",
  awaiting_exclusive_slot: "awaiting exclusive slot",
  follower_admission_pending: "waiting for follower admission",
  baseline_red_hold: "base red",
  // A `ui` task on a host without a verified browser kit; the badge's title
  // carries the detail, which names the install command.
  browser_kit_missing: "needs browser kit",
};

// Dependencies an `unmet_dependency` entry names, each with its status.
function drainDependencies(entry) {
  return (Array.isArray(entry.dependencies) ? entry.dependencies : [])
    .filter((dependency) => typeof dependency?.task_id === "string" && dependency.task_id)
    .map((dependency) => ({ taskId: dependency.task_id, status: typeof dependency.status === "string" ? dependency.status : "" }));
}

// The compact badge for one waiting readiness entry: `text` fits a row, `title`
// carries its cause without raw lock metadata. Structured task and run ids
// let the Readiness card link every blocker without interpreting file names.
export function drainWaitBadge(entry) {
  const reason = drainReason(entry);
  const detail = typeof entry.detail === "string" ? entry.detail.trim() : "";
  const lines = [];
  let text;
  let holders = [];
  let runIds = [];
  let dependencies = [];
  const selectors = entry.host_scope === "local" ? (Array.isArray(entry.conflicts) ? entry.conflicts : [])
    .map(conflict => ({ requested: conflict.requested_file || conflict.requested_selector, held: conflict.blocking_selector }))
    .filter(conflict => typeof conflict.requested === "string" && conflict.requested) : [];
  let message = DRAIN_LOCK_REASONS.has(reason) ? "" : detail;
  if (entry.host_scope === "local") message = entry.host_os_wait || message;
  if (DRAIN_LOCK_REASONS.has(reason)) {
    holders = drainHolders(entry);
    runIds = [...new Set((Array.isArray(entry.run_ids) ? entry.run_ids : [])
      .filter(id => typeof id === "string" && id))];
    text = holders.length ? `waits on ${holders.join(", ")}` : runIds.length ? "waits on live run" : "waits on lock";
    const blockers = [...holders, ...runIds];
    lines.push(blockers.length ? `Waits on ${blockers.join(", ")}` : "Lock holder unavailable");
    for (const selector of selectors) if (selector.held === selector.requested) selector.held = "";
    for (const selector of selectors) lines.push(`${selector.requested}${selector.held ? ` overlaps ${selector.held}` : ""}`);
  } else if (DRAIN_HOST_WAIT_REASONS.has(reason)) {
    const os = /\bos:([a-z0-9_-]+)/i.exec(detail)?.[1] || /\b(macos|linux|windows)\b/i.exec(detail)?.[1];
    text = os ? `needs ${os.toLowerCase()} host` : "needs other host";
    if (entry.executor_evidence?.status === "unavailable") text = "executor evidence unavailable";
    else if (entry.executor_evidence?.status === "no_compatible_recent") text = "no recent compatible executor";
  } else if (reason === "not_backlog") {
    // Only an explicit request names a task outside the backlog; a proposed
    // one waits for approval before any drain can take it.
    text = entry.status === "proposed" ? "awaits approval" : "not in backlog";
  } else if (reason === "human_crew") {
    // Operator work: no drain takes it, whatever its allowlist says.
    const crew = typeof entry.crew === "string" && entry.crew ? entry.crew : "";
    text = crew ? `human crew ${crew}` : "human crew";
  } else if (reason === "crew_not_allowed") {
    // The live drain's `--allow-crew` set leaves out the crew this task
    // would run as; another drain, or reassigning the task, takes it.
    const crew = typeof entry.crew === "string" && entry.crew ? entry.crew : "";
    const allowed = drainCrewNames(entry.allowed_crews);
    text = crew ? `crew ${crew} not allowed` : "crew not allowed";
    const refusal = crew ? `Runs as ${crew}, which this drain does not allow` : "Runs as a crew this drain does not allow";
    message ||= `${refusal}${allowed.length ? `; it allows only ${allowed.join(", ")}` : ""}.`;
  } else if (reason === "provider_limit") {
    // The crew is over a provider usage limit on every host that would take
    // the task; the row names the reset, the title the reading.
    const resets = providerLimitReset(entry.provider_limit?.resets_at);
    text = resets ? `provider limit · resets ${resets}` : WAIT_LABELS[reason];
    const limit = entry.provider_limit;
    if (limit && typeof limit.crew === "string" && limit.crew) {
      const provider = typeof limit.provider === "string" && limit.provider ? ` (${limit.provider})` : "";
      lines.push(`Crew ${limit.crew}${provider} waits for its limit to reset${resets ? ` at ${resets}` : ""}`);
      lines.push(limit.pool_drawn
        ? "Wait for the reset, or clear the crew so the next pass draws again from its pool."
        : "Wait for the reset, or set another crew.");
    }
  } else {
    text = WAIT_LABELS[reason] || reason.replaceAll("_", " ");
    if (reason === "unmet_dependency") {
      dependencies = drainDependencies(entry);
      if (dependencies.length > 0) {
        lines.push(`Waits on ${dependencies.map(({ taskId, status }) => (status ? `${taskId} (${status})` : taskId)).join(", ")}`);
      }
    }
  }
  const notes = [message, entry.host_os_wait, entry.executor_evidence?.detail]
    .filter(note => typeof note === "string" && note.trim());
  message = [...new Set(notes)].join("\n");
  if (!lines.length) lines.push(text);
  if (message && !lines.includes(message)) lines.push(message);
  return { text, title: lines.join("\n"), pool: drainPoolKey(entry), holders, runIds, dependencies, selectors, detail: message, reason };
}

// A provider-limit reset as `HH:MMZ`, with the month and day when it is not
// today (UTC). Empty for a missing or unreadable time.
function providerLimitReset(at) {
  const reset = typeof at === "string" ? new Date(at) : null;
  if (!reset || Number.isNaN(reset.getTime())) return "";
  const iso = reset.toISOString();
  const time = `${iso.slice(11, 16)}Z`;
  return iso.slice(0, 10) === new Date().toISOString().slice(0, 10) ? time : `${iso.slice(5, 10)} ${time}`;
}

function drainCrewNames(crews) {
  return (Array.isArray(crews) ? crews : []).filter(crew => typeof crew === "string" && crew);
}

// The Drain card's note on a crew-restricted window: the crews the live drain
// allows and the backlog tasks it leaves out for running as another crew.
// Null when no restriction applies.
export function drainCrewNote(payload) {
  const allowed = drainCrewNames(payload?.capacity?.allowed_crews);
  if (allowed.length === 0) return null;
  const excluded = (Array.isArray(payload.tasks) ? payload.tasks : [])
    .filter(entry => entry?.eligible !== true && drainReason(entry) === "crew_not_allowed" && typeof entry.task_id === "string");
  const shown = excluded.slice(0, 5).map(entry => (typeof entry.crew === "string" && entry.crew ? `${entry.task_id} (${entry.crew})` : entry.task_id));
  const more = excluded.length > shown.length ? `, +${excluded.length - shown.length} more` : "";
  const waiting = excluded.length === 0 ? ""
    : ` ${excluded.length} backlog ${excluded.length === 1 ? "task runs" : "tasks run"} as another crew and ${excluded.length === 1 ? "waits" : "wait"}: ${shown.join(", ")}${more}.`;
  const note = el("p", { class: "operation-control-note drain-crew-note", text: `Allowed crews: ${allowed.join(", ")}.${waiting}` });
  note.setAttribute("role", "status");
  return note;
}

// The Drain card's warning that the open drain's latest pass found no task
// pilot enabled on this machine: tasks that need an assessment wait for one
// that never comes. The sentence names the workspace, machine and fix. Null
// when a pilot runs or no drain is open.
export function drainPilotNote(payload) {
  const warning = payload?.capacity?.task_pilot_warning;
  if (typeof warning !== "string" || !warning) return null;
  const note = el("p", { class: "operation-control-note drain-pilot-note", text: warning });
  note.setAttribute("role", "status");
  return note;
}

// The Drain card's pilot-off state: no enabled preparation routine, so the
// pilot-off waiver covers unprepared backlog tasks' readiness without an
// assessment. The count is that current backlog readiness, not admissions
// that happened. The status line carries the state and count in one line
// (STD-07 R14); the waiver sentence and the lock policy sit behind its
// disclosure (R13), scoped so the no-lock claim covers only tasks with no
// context files — tasks with selectors keep their file locks. The server
// sends the block only while the pilot is off; null otherwise.
export function drainTaskPilotOffNote(payload) {
  const block = payload?.task_pilot;
  if (!block || block.state !== "off") return null;
  const total = Number(block.unprepared?.total) || 0;
  const lockPolicy = "Tasks with no context files run beside other work without file locks; tasks with selectors keep their file locks.";
  const status = total > 0 ? `Task pilot off: ${total} unprepared.` : "Task pilot off.";
  const detail = total > 0
    ? `The pilot-off waiver applies to ${total} unprepared backlog ${total === 1 ? "task" : "tasks"}. ${lockPolicy}`
    : lockPolicy;
  const summary = el("summary", {
    class: "drain-pilot-off-summary",
    text: "Details",
    "aria-label": "Task pilot lock policy details",
    "data-drain-focus": "drain-pilot-off-details",
  });
  const disclosure = detailsPanel("drain-pilot-off-note", { class: "drain-pilot-off-detail" });
  disclosure.append(summary, el("span", { class: "drain-pilot-off-policy", text: detail }));
  const note = el("div", { class: "operation-control-note drain-pilot-off-note" }, [
    el("span", { class: "drain-pilot-off-status", text: status }),
    disclosure,
  ]);
  note.setAttribute("role", "status");
  return note;
}

// The readiness pools in the order the Backlog card lists them, each with the
// words its dot stands for.
export const DRAIN_POOLS = [
  { key: "eligible", label: "Eligible now" },
  { key: "locks", label: "Waiting on locks" },
  { key: "capacity", label: "Waiting on capacity" },
  { key: "other", label: "Waiting, other" },
];

const POOL_LABELS = Object.fromEntries(DRAIN_POOLS.map(({ key, label }) => [key, label]));

// How one readiness entry reads, for the row dot and the Readiness card alike:
// its pool, the pool's words (`poolLabel`), the badge text after them
// (`label`), the full wait (`title`), the badge parts for a waiting entry
// (null when eligible), and `published` for a task resuming its published
// delivery (null otherwise), whose words follow the pool's when eligible.
export function drainReadinessView(entry) {
  const pool = drainPoolKey(entry);
  const poolLabel = POOL_LABELS[pool];
  const badge = entry.eligible === true ? null : drainWaitBadge(entry);
  const published = drainPublishedDelivery(entry);
  const eligibleTitle = published ? published.title : "Nothing holds it: Ship it now, or the next drain window picks it up";
  return {
    pool,
    poolLabel,
    label: badge ? `${poolLabel}: ${badge.text}` : published ? `${poolLabel}: ${published.text}` : poolLabel,
    title: badge ? (published ? `${badge.title}\n${published.title}` : badge.title) : eligibleTitle,
    badge,
    published,
  };
}

// A task whose next run resumes the delivery a requeue kept: it adopts the
// existing branch and pull request before it edits, so no other task's
// context lock holds it back. Null for any other entry.
function drainPublishedDelivery(entry) {
  const delivery = entry?.published_delivery;
  if (!delivery || typeof delivery !== "object") return null;
  const number = typeof delivery.pull_request === "string" && delivery.pull_request ? delivery.pull_request : "";
  const pr = number ? ` (PR #${number})` : "";
  return {
    text: `resuming published delivery${pr}`,
    title: `Resuming its published delivery${pr}: the next run adopts the existing pull request before it edits, so other tasks' context locks do not hold it back. It takes them before any edit.`,
  };
}

let waits = new Map();
let readinessErrors = new Map();
let haveSnapshot = false;
let signature = "";
const listeners = new Set();

function clearWaits() {
  const changed = haveSnapshot || waits.size > 0 || readinessErrors.size > 0;
  waits = new Map();
  readinessErrors = new Map();
  haveSnapshot = false;
  signature = "";
  if (!changed) return;
  for (const listener of listeners) listener();
}

// Take the latest readiness payload (the Drain card's, one workspace's).
// Listeners fire only when what a task row shows changed, so the 30 s poll
// does not repaint the list for nothing.
export function setDrainReadiness(payload) {
  const tasks = [
    ...(Array.isArray(payload?.tasks) ? payload.tasks : []),
    ...(Array.isArray(payload?.detail_tasks) ? payload.detail_tasks : []),
  ];
  const next = new Map();
  for (const entry of tasks) {
    if (typeof entry?.task_id !== "string" || !entry.task_id) continue;
    next.set(taskDispatchIdentity({ id: entry.task_id, workspace_id: getWorkspace() }), { entry, view: drainReadinessView(entry) });
  }
  const nextSignature = [...next].map(([id, { view }]) => `${id}:${view.pool}:${view.label}|${view.title}`).join("\n");
  const changed = nextSignature !== signature || readinessErrors.size > 0;
  waits = next;
  readinessErrors = new Map();
  signature = nextSignature;
  haveSnapshot = Array.isArray(payload?.tasks);
  if (changed) for (const listener of listeners) listener();
}

// Replace one task's snapshot entry with a fresher read, as after an operator
// write that changes its admission, so the row dot and the Readiness card show
// the new state before the next poll.
export function replaceDrainReadinessEntry(entry, task) {
  if (typeof entry?.task_id !== "string" || !entry.task_id) return;
  waits.set(taskDispatchIdentity(task), { entry, view: drainReadinessView(entry) });
  readinessErrors.delete(taskDispatchIdentity(task));
  signature = [...waits].map(([id, { view }]) => `${id}:${view.pool}:${view.label}|${view.title}`).join("\n");
  for (const listener of listeners) listener();
}

export function setDrainReadinessFailure(task, error) {
  if (!task?.id) return;
  const taskId = taskDispatchIdentity(task);
  const message = typeof error === "string" && error.trim() ? error : "readiness unavailable";
  if (readinessErrors.get(taskId) === message) return;
  readinessErrors.set(taskId, message);
  // The snapshot entry stands in until a later poll succeeds: keep `waits`
  // so the detail Readiness row and the backlog row dot keep showing it.
  for (const listener of listeners) listener();
}

export function onDrainReadinessChange(listener) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function drainWaitSignature(task) {
  const item = waits.get(taskDispatchIdentity(task));
  if (!item) return "";
  const { view } = item;
  return `${view.pool}|${view.label}|${view.title}`;
}

// The readiness dot for a backlog task: its `drainReadinessView`. Null when
// there is no snapshot or it does not mention the task, so a row never claims
// a readiness it does not know.
export function drainReadinessFor(task) {
  return waits.get(taskDispatchIdentity(task))?.view || null;
}

// The snapshot's raw entry for a task, or null; a Readiness card falls back to
// it until its own read answers, and it stands in when that read fails.
export function drainReadinessEntry(task) {
  return waits.get(taskDispatchIdentity(task))?.entry || null;
}

export function drainReadinessFailure(task) {
  return readinessErrors.get(taskDispatchIdentity(task)) || null;
}

// How the Backlog group's rows split across the pools. `known` is false until
// a snapshot arrives; a row the snapshot does not mention counts as `unknown`.
export function backlogReadiness(tasks) {
  const counts = { eligible: 0, locks: 0, capacity: 0, other: 0, unknown: 0 };
  for (const task of tasks) {
    const item = waits.get(taskDispatchIdentity(task));
    counts[item ? item.view.pool : "unknown"] += 1;
  }
  return { known: haveSnapshot, counts };
}

// A snapshot belongs to one workspace; drop it when the scope moves so another
// workspace's rows never wear it.
onWorkspaceChange(clearWaits);
