import { cpuReadingLabel, cpuReadingValue } from './host-resources.js';
import { drainReason, DRAIN_LOCK_REASONS } from './drain-waits.js';
import { drainCheckout } from './drain-start.js';
import { autoDrainNumber, $, runLink, time, workspaceReadOnlyReason, workspaceSelectionReason } from './operations-shared.js';
import { el, infoHint, isAggregateView, pinnedInfoHint } from './common.js';

// ORB-11250: bounded backlog auto-drain window ("orbit run auto --for
// <duration> [--complete]" from the dashboard). One workspace-scoped action,
// not a per-row one, so it follows the mint/clock in-flight idiom (a single
// fixed `pendingOperations` key, guard released in `finally`) rather than
// tasks.js's per-task Ship guard.
//
// [ORB-12728] The live coordinator readiness reports, if any. The server
// nests it under `capacity` (where the slot picture comes from); an older
// payload shape with the fields at the top level is read the same way so a
// mixed-version dashboard never hides a running window.
export function autoDrainLiveWindow(payload) {
  const capacity = payload.capacity || {};
  const source = payload.capacity && "drain_run_id" in payload.capacity ? payload.capacity : payload;
  const runId = source?.drain_run_id ? String(source.drain_run_id) : "";
  return {
    runId,
    admissionsStopped: source?.admissions_stopped === true,
    stop: source?.admissions_stop && typeof source.admissions_stop === "object" ? source.admissions_stop : null,
    // A replica's pull drain is a second coordinator the same Stop acts on. It
    // is reported beside `drain_run_id`, never in place of it.
    pullRunId: capacity.pull_drain_run_id ? String(capacity.pull_drain_run_id) : "",
    pullAdmissionsStopped: capacity.pull_drain_admissions_stopped === true,
    pullStop: capacity.pull_drain_admissions_stop && typeof capacity.pull_drain_admissions_stop === "object" ? capacity.pull_drain_admissions_stop : null,
  };
}

// The status card and Start card share workspace and authority refusals.
export function autoDrainReasons(payload, workspaceReason = workspaceReadOnlyReason()) {
  return {
    submit: workspaceReason,
    complete: workspaceReason || (drainCheckout(payload).replica
      ? "A pull replica does not complete work; its owner completes what it ships."
      : payload.controls_authorized === false
      ? "Automatic completion requires an authorized operator session; the window can still start with default review completion."
      : ""),
    // A pull replica cannot approve (`--pull` conflicts with
    // `--approve-proposed`): the owner's window does that.
    approve: workspaceReason || (payload.replica === true
      ? "A pull replica cannot approve proposed tasks; start the window on the owner machine."
      : payload.controls_authorized === false
        ? "Approving proposed tasks requires an authorized operator session; the window can still start and leave them for you."
        : ""),
    autoFix: workspaceReason || (payload.replica === true
      ? "A pull replica cannot repair owner pull requests; start the window on the owner machine."
      : payload.controls_authorized !== true
        ? "Auto-fix requires an authorized operator session."
        : ""),
    // A pull replica's owner decides the review of the claims it hands out
    // (`--pull` refuses `--review`).
    review: workspaceReason || (payload.replica === true
      ? "A pull replica's owner decides the review of its claims; add review on the owner machine."
      : ""),
    // Stop is also the settle-only pass (`orbit run auto --stop`): it delivers
    // recorded settlements and needs no live window, so only a read-only view
    // or a missing operator session blocks it.
    stop: workspaceReason || (payload.controls_authorized === false
      ? "Stopping admissions and settling requires an authorized operator session."
      : ""),
  };
}

export function autoDrainCounts(payload) {
  const tasks = Array.isArray(payload.tasks) ? payload.tasks : [];
  const eligible = tasks.filter((task) => task.eligible === true).length;
  return { eligible, waiting: tasks.length - eligible };
}

export function autoDrainBlocked(payload) {
  const tasks = Array.isArray(payload.tasks) ? payload.tasks : [];
  return tasks.filter((task) => task.eligible !== true && DRAIN_LOCK_REASONS.has(drainReason(task)));
}

export function autoDrainShortRunId(runId) {
  const match = /^jrun-\d{8}-(.+)$/.exec(runId);
  return match ? `jrun-…${match[1]}` : runId;
}

// The server-stamped window deadline is shared by CLI and browser starts.
export function autoDrainTimeLeft(endsAt) {
  const deadline = Date.parse(endsAt || "");
  if (!Number.isFinite(deadline)) return "";
  const minutes = Math.max(0, Math.ceil((deadline - Date.now()) / 60_000));
  if (minutes === 0) return "window closed";
  return minutes < 60 ? `${minutes}m left` : `${Math.floor(minutes / 60)}h ${String(minutes % 60).padStart(2, "0")}m left`;
}

export function updateDrainIndicators(phase, label) {
  const indicatorPhase = phase;
  const indicatorLabel = label;
  const tab = document.querySelector?.('#dock-mode-toggle [data-mode="drain"]');
  const tabState = $("dock-drain-state");
  if (tab) {
    tab.dataset.drainState = indicatorPhase;
    // The tab's own name differs by page (Overview on Drain, Drain on Tasks);
    // the dock relabels from `drainLabel` when it moves.
    tab.dataset.drainLabel = indicatorLabel;
    const name = tab.querySelector?.(".dock-seg-label")?.textContent || "Overview";
    tab.setAttribute("aria-label", `${name}: ${indicatorLabel}`);
    tab.removeAttribute("title");
  }
  if (tabState) tabState.textContent = phase === "winding_down" ? label : "";
}

// The card and dock tab describe the selected workspace.
export function autoDrainPhase(payload) {
  const live = autoDrainLiveWindow(payload);
  const capacity = payload.capacity || {};
  const phase = capacity.drain_phase || (live.runId && !live.admissionsStopped ? "draining" : "idle");
  const running = Number(capacity.running_admitted_workers) || 0;
  const label = phase === "draining" ? "Draining"
    : phase === "winding_down" ? "Winding down"
    : phase === "unreachable" ? "Unreachable" : "idle";
  // A replica's pull drain has its own indicator; the owner's phase stays
  // "idle" here, so the header and the announcement below keep their wording.
  const pulling = phase === "idle" && Boolean(live.pullRunId) && (isAggregateView() || !workspaceSelectionReason());
  const pullLabel = live.pullAdmissionsStopped ? "Pull drain · admissions stopped" : "Pull drain";
  return { live, capacity, phase, running, label, pulling, pullLabel };
}

// Why nothing more is starting: `summary`, with `detail` behind it. Both are
// empty while eligible work has free slots.
export function autoDrainWhy(capacity, counts, blocked, { pull = false } = {}) {
  const workspaceBusy = autoDrainNumber(capacity.active_leaf_runs ?? capacity.occupancy?.active_leaf_runs);
  const workspaceLimit = autoDrainNumber(capacity.max_active_leaf_runs);
  const workspaceKnown = Number.isFinite(workspaceBusy) && Number.isFinite(workspaceLimit) && workspaceLimit > 0;
  const free = autoDrainNumber(capacity.free_slots);
  // Each message is short enough for one line at the 336px dock and the 375px
  // phone dock. Detail the short wording drops is `detail`: it shows as focusable
  // hover help beside the message, so it reads without a mouse. With eligible work
  // and free slots there is nothing to explain, so no line shows.
  let summary = "";
  let detail = "";
  const hold = autoDrainAdmissionHold(capacity, { pull });
  if (hold) {
    summary = hold.summary;
    detail = hold.detail;
  } else if (Number.isFinite(free) && free <= 0 && workspaceKnown && workspaceBusy >= workspaceLimit) {
    const toClear = workspaceBusy - workspaceLimit + 1;
    summary = `Leaf limit: ${autoDrainPlural(toClear, "slot")} must clear.`;
    detail = `The workspace leaf limit is reached; ${autoDrainPlural(toClear, "occupied slot")} must clear before another task can start.`;
  } else if (Number.isFinite(free) && free <= 0) {
    summary = "No admissions in this snapshot.";
  } else if (counts.eligible === 0) {
    if (blocked > 0) {
      summary = `${autoDrainPlural(blocked, "task")} ${blocked === 1 ? "waits" : "wait"} on locks or claims.`;
    } else {
      summary = counts.waiting > 0
      ? `None eligible; ${autoDrainPlural(counts.waiting, "task")} waiting.`
      : "Backlog is empty.";
    }
  }
  return { summary, detail };
}

export function autoDrainCapacity(capacity, counts, blocked, { pull = false, approvalSummary = null, phone = false, agents = [] } = {}) {
  const workspaceBusy = autoDrainNumber(capacity.active_leaf_runs ?? capacity.occupancy?.active_leaf_runs);
  const workspaceLimit = autoDrainNumber(capacity.max_active_leaf_runs);
  const drainBusy = autoDrainNumber(capacity.drain_running_tasks);
  const drainLimit = autoDrainNumber(capacity.drain_concurrency);
  const drainRunning = !pull && (capacity.drain_phase === "draining" || capacity.drain_phase === "winding_down")
    && Number.isFinite(drainBusy) && Number.isFinite(drainLimit) && drainLimit > 0;
  const busy = drainRunning ? drainBusy : workspaceBusy;
  const limit = drainRunning ? drainLimit : workspaceLimit;
  const free = autoDrainNumber(capacity.free_slots);
  const known = Number.isFinite(busy) && Number.isFinite(limit) && limit > 0;
  const { summary, detail } = autoDrainWhy(capacity, counts, blocked, { pull });
  const label = known
    ? drainRunning
      ? `Drain: ${busy} of ${limit} task slots in use`
      : `Workspace: ${busy} of ${limit} leaf slots in use`
    : drainRunning ? "Drain: task capacity unknown" : "Workspace: capacity unknown";
  const full = Number.isFinite(free) && free <= 0;
  const bar = el("div", { class: "drain-capacity-bar" });
  bar.setAttribute("role", "img");
  bar.setAttribute("aria-label", label);
  if (known) {
    const scale = Math.max(limit, busy);
    // One segment per slot while they stay wide enough to count at a glance;
    // past that a continuous fill reads better than slivers.
    if (scale <= 24) {
      bar.classList.add("segmented");
      for (let slot = 0; slot < scale; slot += 1) {
        const state = slot >= limit ? " over" : slot < busy ? " used" : "";
        bar.appendChild(el("span", { class: `drain-capacity-seg${state}` }));
      }
    } else {
      const within = Math.min(busy, limit);
      bar.append(
        el("span", { class: "drain-capacity-used", style: { width: `${(within / scale) * 100}%` } }),
        el("span", { class: "drain-capacity-over", style: { width: `${(Math.max(0, busy - limit) / scale) * 100}%` } }),
      );
    }
  }
  const pipelineCounts = Object.entries(capacity.leaf_occupancy_by_pipeline || {})
    .filter(([, count]) => Number(count) > 0);
  const pipelines = pipelineCounts.map(([pipeline, count]) => [pipeline, Number(count)]);
  // Legacy wrappers can occupy slots without appearing in the pipeline map.
  const other = workspaceBusy - pipelineCounts.reduce((sum, [, count]) => sum + Number(count), 0);
  if (pipelines.length && other > 0) pipelines.push(["other", other]);
  const byPipeline = pipelines.map(([pipeline, count]) => `${pipeline}: ${autoDrainPlural(count, "slot")}`);
  // A shortfall the operator should notice reads amber; a stopped window is
  // the operator's own choice and does not.
  const held = full && capacity.admissions_stopped !== true;
  // The slot bar opens the free-slot and per-pipeline breakdown on hover, focus and tap.
  const workspaceBreakdown = drainRunning && Number.isFinite(workspaceBusy) && Number.isFinite(workspaceLimit)
    ? `Workspace: ${workspaceBusy} of ${workspaceLimit} leaf slots in use${Number.isFinite(free) ? ` (${Math.max(0, free)} free)` : ""}`
    : Number.isFinite(free) ? `${Math.max(0, free)} free` : "";
  const breakdown = pinnedInfoHint([label, workspaceBreakdown, ...byPipeline].filter(Boolean).join("\n"));
  breakdown.classList.add("drain-capacity-hint");
  breakdown.prepend(bar);
  // A phone gives the bar its words and the live agents, and draws neither
  // with nothing in flight; its sentence says why.
  let band = [breakdown];
  if (phone) {
    const words = [known && busy > 0 ? `${busy} of ${limit} slots in use` : "", ...agents].filter(Boolean).join(" · ");
    band = [busy > 0 ? breakdown : null, words ? el("p", { class: "drain-slot-words", text: words }) : null].filter(Boolean);
  }
  const result = el("div", { class: "drain-capacity" }, band);
  const notices = el("div", { class: "drain-notices" }, approvalSummary ? [approvalSummary] : []);
  if (summary && !phone) {
    const message = el("p", { class: `drain-slots${held ? " held" : ""}`, text: summary });
    notices.appendChild(el("div", { class: "drain-slots-row" }, detail ? [message, infoHint(detail)] : [message]));
  }
  if (notices.childElementCount) result.appendChild(notices);
  // One pipeline holding every slot is already in the bar's breakdown; a mix
  // is worth a visible line.
  if (pipelines.length > 1) {
    const list = el("ul", { class: "drain-pipeline-occupancy" }, byPipeline.map(text => el("li", { class: "drain-pipeline mono", text })));
    list.setAttribute("aria-label", "Workspace slots by pipeline");
    result.appendChild(list);
  }
  return result.childElementCount ? result : null;
}

export function autoDrainPlural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

// A throttled resource's reading in the unit the rail block uses: CPU per the
// host's CPU source (load per core, "load 1.6× cores", or utilization, "cpu
// 92%"), memory and disk as percentages. A threshold is bare (no leading
// label) and keeps two decimals so 0.75× does not round to 0.8×.
function throttleReading(item, percent, threshold = false) {
  if (item.resource === "cpu") {
    const value = cpuReadingValue(percent, item.cpu_source, threshold);
    return threshold ? value : `${throttleName(item)} ${value}`;
  }
  return threshold ? `${percent}%` : `${item.resource} ${Math.round(Number(percent))}%`;
}

// The resources a throttle holds, or an empty list. Each carries the host's
// CPU source, which names and scales a CPU reading.
export function throttledResources(capacity) {
  const resources = capacity?.resource_throttle?.resources;
  return Array.isArray(resources)
    ? resources.filter(item => item && item.resource).map(item => ({ ...item, cpu_source: capacity.resource_cpu_source }))
    : [];
}

// A throttled resource by the name the rail block gives it.
function throttleName(item) {
  return item.resource === "cpu" ? cpuReadingLabel(item.cpu_source) : String(item.resource);
}

export function throttleNames(resources) {
  const names = [...new Set(resources.map(throttleName))];
  return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}` : names[0] || "";
}

// Explain what the current throttle allows for this admission route. Readiness
// sets `applies` only for the local CPU-only light gate; pull drains never use
// that budget, even when the same host snapshot has reserved slots available.
export function autoDrainThrottleCopy(capacity, { pull = false } = {}) {
  const resources = throttledResources(capacity);
  const names = throttleNames(resources);
  const cpuOnly = resources.length === 1 && resources[0].resource === "cpu";
  if (pull) {
    return {
      summary: `Pull drain held by ${names} throttle.`,
      detail: `New pull tasks cannot start until the host ${names} throttle clears. Pull drains do not use reserved CPU-light slots.`,
    };
  }
  if (cpuOnly) {
    const budget = capacity?.cpu_light_budget || {};
    const remaining = autoDrainNumber(budget.remaining);
    const reserved = autoDrainNumber(budget.reserved);
    const free = autoDrainNumber(capacity?.free_slots);
    if (budget.applies === true && remaining > 0 && free > 0) {
      const available = Math.min(remaining, free);
      return {
        summary: "CPU throttle: eligible CPU-light tasks may start.",
        detail: `CPU pressure holds other tasks. Eligible CPU-light tasks may use up to ${autoDrainPlural(available, "free reserved slot")} while workspace capacity is available.`,
      };
    }
    if (budget.applies === true && remaining <= 0) {
      return {
        summary: "CPU throttle: CPU-light budget exhausted.",
        detail: `All ${Number.isFinite(reserved) ? reserved : "reserved"} CPU-light slots are in use. New tasks wait until a slot frees or CPU pressure clears.`,
      };
    }
    if (budget.applies === true && free === 0) {
      return {
        summary: "CPU throttle: no free leaf slots.",
        detail: "CPU pressure holds ordinary tasks, and no workspace leaf slots are free for CPU-light tasks.",
      };
    }
    if (Number.isFinite(reserved) && reserved === 0) {
      return {
        summary: "CPU throttle: CPU-light admission disabled.",
        detail: "The CPU-light budget is disabled, so new tasks wait until CPU pressure clears.",
      };
    }
  }
  const compactNames = names.replace(/ and /g, "/");
  return {
    summary: `${compactNames} throttle holds new tasks.`,
    detail: `New tasks cannot start until the host ${names} throttle clears.`,
  };
}

// Holds that apply to the current capacity view. Shutdown and explicit stops
// precede resource pressure so a secondary throttle cannot hide the real hold.
export function autoDrainAdmissionHold(capacity, { pull = false } = {}) {
  if (capacity?.host_shutdown && capacity.host_shutdown_holding !== false) {
    return {
      summary: "Host shutdown holds new tasks.",
      detail: "The host shutdown hold prevents new tasks from starting.",
    };
  }
  if (pull && capacity?.pull_drain_admissions_stopped === true) {
    return {
      summary: "Pull drain admissions stopped.",
      detail: "This pull drain has stopped claiming new tasks. Tasks already claimed keep running.",
    };
  }
  if (!pull && capacity?.admissions_stopped === true) {
    return {
      summary: "Window admissions stopped.",
      detail: "This window has stopped starting new tasks. Tasks already admitted keep running.",
    };
  }
  if (capacity?.resource_throttle) return autoDrainThrottleCopy(capacity, { pull });
  if (capacity?.host_shutdown) {
    const mode = capacity.host_shutdown.mode || "shutdown";
    const at = capacity.host_shutdown.scheduled_at || "a later time";
    return {
      summary: `Host ${mode}; holds later.`,
      detail: `A host ${mode} is scheduled for ${at}. Admissions continue until the hold horizon.`,
    };
  }
  return null;
}

// The current readings, stop thresholds and resume thresholds of a throttle.
function throttleSentence(resources) {
  const held = resources
    .map(item => `${throttleReading(item, item.percent)} (throttled at ≥ ${throttleReading(item, item.high_percent, true)} since ${time(item.since)}; resumes below ${throttleReading(item, item.resume_percent, true)})`)
    .join("; ");
  return `Admissions throttled: ${held}. Running tasks are not touched.`;
}

export function autoDrainThrottleWords(capacity) {
  const resources = throttledResources(capacity);
  return resources.length ? throttleSentence(resources) : "";
}

export function autoDrainThrottleLine(capacity) {
  const words = autoDrainThrottleWords(capacity);
  if (!words) return null;
  const note = el("p", { class: "operation-control-note drain-throttle-line", text: words });
  note.setAttribute("role", "status");
  return note;
}

// A dismissed provider-limit note stays hidden in this browser until its set
// of gated windows changes: another provider, account, scope or window gates,
// a reset time moves, or the skipped crews change. Only the most recent few
// are kept, so the list cannot grow without bound.
const DISMISSED_PROVIDER_LIMITS_KEY = "orbit.dashboard.dismissedProviderLimits";
const DISMISSED_PROVIDER_LIMITS_MAX = 20;

function providerLimitNoteKey(gated) {
  return JSON.stringify(gated.map(reading => [
    reading.provider, reading.account || "", reading.scope || "", reading.window || "", reading.until || "",
    Array.isArray(reading.crews) ? [...reading.crews].sort() : [],
  ]).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b))));
}

function dismissedProviderLimits() {
  try {
    const stored = JSON.parse(window.localStorage.getItem(DISMISSED_PROVIDER_LIMITS_KEY) || "[]");
    return Array.isArray(stored) ? stored.filter(key => typeof key === "string") : [];
  } catch {
    return [];
  }
}

function dismissProviderLimits(key) {
  const kept = dismissedProviderLimits().filter(existing => existing !== key);
  kept.push(key);
  try {
    window.localStorage.setItem(DISMISSED_PROVIDER_LIMITS_KEY, JSON.stringify(kept.slice(-DISMISSED_PROVIDER_LIMITS_MAX)));
  } catch {
    /* localStorage unavailable: the note stays dismissed until the next repaint */
  }
}

// The warning disclosures the operator has open. A poll rebuilds the card, so
// their state lives here and their summaries carry `data-drain-focus`.
const openDrainWarnings = new Set();

// A focus key that is safe inside the card's quoted attribute selector.
function drainWarningFocusKey(key) {
  return encodeURIComponent(key);
}

function drainWarningDisclosure(key, summary, items) {
  const details = el("details", { class: "drain-warning-more" }, [
    el("summary", { class: "drain-warning-summary", "data-drain-focus": drainWarningFocusKey(key) }, summary),
    el("ul", { class: "drain-warning-list" }, items),
  ]);
  details.open = openDrainWarnings.has(key);
  details.addEventListener("toggle", () => {
    if (details.open) openDrainWarnings.add(key);
    else openDrainWarnings.delete(key);
  });
  return details;
}

// A name or time that moves to the next line whole instead of breaking.
function drainWarningWhole(text) {
  return el("span", { class: "drain-warning-whole", text });
}

// One held account as a short line: who, and when it resets. With windows that
// reset at different times, the line names the time all of them have reset by.
function providerHoldSummary(account, readings) {
  const resets = readings.map(reading => reading.until).filter(until => Number.isFinite(Date.parse(until)));
  if (resets.length < readings.length) return [drainWarningWhole(account), " limit, reset time unknown"];
  const latest = resets.reduce((last, until) => (Date.parse(until) > Date.parse(last) ? until : last));
  const verb = readings.length === 1 ? "limit resets" : new Set(resets).size === 1 ? "limits reset" : "limits reset by";
  // The year is dropped for width; the disclosure repeats the full time.
  return [drainWarningWhole(account), ` ${verb} `, drainWarningWhole(time(latest).replace(/^\d{4}-/, ""))];
}

// [ORB-14698] Each provider account whose usage windows keep crews out of
// admission: one line with its reset, opening to each window's use, threshold,
// reset and the crews skipped until then. Readings below their threshold do not
// hold anything, so they are not shown here. The note can be dismissed; see
// dismissedProviderLimits.
export function autoDrainProviderLimitNote(readings) {
  const gated = (Array.isArray(readings) ? readings : []).filter(reading => reading?.gated === true);
  if (gated.length === 0) return null;
  const key = providerLimitNoteKey(gated);
  if (dismissedProviderLimits().includes(key)) return null;
  const accounts = new Map();
  for (const reading of gated) {
    // A crew that sets `env` is its own account, named `provider/crew`.
    const account = reading.account ? `${reading.provider}/${reading.account}` : reading.provider;
    accounts.set(account, [...(accounts.get(account) || []), reading]);
  }
  const rows = [...accounts].map(([account, held]) => {
    const windows = held.map((reading) => {
      const label = `${reading.scope ? `[${reading.scope}] ` : ""}${reading.window || "usage window"}`;
      const used = reading.used_percent == null ? "exhausted" : `${reading.used_percent}% ≥ ${reading.threshold}%`;
      // A ledger budget in dollars leaves out invocations that recorded no cost.
      const usage = reading.partial === true ? `${used} (partial: some invocations report no cost)` : used;
      const crews = Array.isArray(reading.crews) && reading.crews.length ? reading.crews.join(", ") : "no configured crew";
      return el("li", {}, [`${label} ${usage} until `, drainWarningWhole(time(reading.until)), `: ${crews} skipped`]);
    });
    return el("li", {}, [drainWarningDisclosure(`limit:${account}`, providerHoldSummary(account, held), windows)]);
  });
  const list = el("ul", { class: "drain-provider-limit-list" }, rows);
  list.setAttribute("aria-label", "Provider limits");
  const note = el("div", { class: "operation-control-note drain-provider-limit-note" }, [list]);
  note.setAttribute("role", "status");
  const dismiss = el("button", {
    class: "drain-note-dismiss", type: "button", "aria-description": "Dismiss until these limits change",
    "aria-label": "Dismiss provider limits until they change",
  });
  dismiss.addEventListener("click", () => {
    dismissProviderLimits(key);
    note.remove();
  });
  note.append(dismiss);
  return note;
}

// A dismissed provider-auth warning stays hidden in this browser for that
// workspace, host, provider, account and set of failing runs. Any fresh failure
// (a new run_id or newer timestamp) makes the group reappear. Only the most
// recent entries are kept, so storage cannot grow without bound; groups larger
// than DISMISSED_PROVIDER_AUTH_RUNS_MAX also store a fixed-size digest of the
// sorted run keys so an unchanged large group stays dismissed on refresh.
const DISMISSED_PROVIDER_AUTH_KEY = "orbit.dashboard.dismissedProviderAuth";
const DISMISSED_PROVIDER_AUTH_MAX = 50;
const DISMISSED_PROVIDER_AUTH_RUNS_MAX = 200;

function providerAuthRunSetDigest(runKeys) {
  const canonical = JSON.stringify([...runKeys].sort());
  // Four 32-bit mixing lanes yield a fixed-width 128-bit digest synchronously
  // without growing localStorage with the number of failing runs.
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  let h3 = 0x9e3779b9;
  let h4 = 0x85ebca6b;
  for (let i = 0; i < canonical.length; i++) {
    const ch = canonical.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 0x01000193);
    h2 = Math.imul(h2 ^ ch, 0x85ebca6b);
    h3 = Math.imul(h3 ^ (ch + i), 0xc2b2ae35);
    h4 = Math.imul(h4 ^ (ch ^ (i << 1)), 0x27d4eb2f);
  }
  h1 ^= canonical.length;
  h2 ^= h1;
  h3 ^= h2;
  h4 ^= h3;
  h1 = Math.imul(h1 ^ (h1 >>> 16), 0x85ebca6b);
  h1 = Math.imul(h1 ^ (h1 >>> 13), 0xc2b2ae35);
  h1 ^= h1 >>> 16;
  h2 = Math.imul(h2 ^ (h2 >>> 16), 0x85ebca6b);
  h2 = Math.imul(h2 ^ (h2 >>> 13), 0xc2b2ae35);
  h2 ^= h2 >>> 16;
  h3 = Math.imul(h3 ^ (h3 >>> 16), 0x85ebca6b);
  h3 = Math.imul(h3 ^ (h3 >>> 13), 0xc2b2ae35);
  h3 ^= h3 >>> 16;
  h4 = Math.imul(h4 ^ (h4 >>> 16), 0x85ebca6b);
  h4 = Math.imul(h4 ^ (h4 >>> 13), 0xc2b2ae35);
  h4 ^= h4 >>> 16;
  return `v1:${runKeys.length}:${[h1, h2, h3, h4]
    .map(word => (word >>> 0).toString(16).padStart(8, "0"))
    .join("")}`;
}

function providerAuthScopeKey(workspaceId, item) {
  return JSON.stringify([
    workspaceId || "",
    item.host || "",
    item.provider || "",
    item.account || "",
  ]);
}

function providerAuthRunKeys(item) {
  const runs = Array.isArray(item.runs) ? item.runs : [];
  const keys = runs
    .filter(run => run && run.run_id)
    .map(run => `${run.run_id}@${run.at || ""}`);
  return [...new Set(keys)];
}

function dismissedProviderAuth() {
  try {
    const stored = JSON.parse(window.localStorage.getItem(DISMISSED_PROVIDER_AUTH_KEY) || "{}");
    if (!stored || typeof stored !== "object" || Array.isArray(stored)) return {};
    return stored;
  } catch {
    return {};
  }
}

function isProviderAuthDismissed(dismissedMap, scopeKey, runKeys) {
  if (!Object.hasOwn(dismissedMap, scopeKey)) return false;
  const saved = dismissedMap[scopeKey];
  if (Array.isArray(saved)) {
    const seen = new Set(saved.filter(entry => typeof entry === "string"));
    if (runKeys.length === 0) return seen.has("");
    return runKeys.every(key => seen.has(key));
  }
  if (!saved || typeof saved !== "object") return false;
  if (runKeys.length === 0) return false;
  if (typeof saved.digest === "string" && saved.digest === providerAuthRunSetDigest(runKeys)) {
    return true;
  }
  if (!Array.isArray(saved.runs)) return false;
  const seen = new Set(saved.runs.filter(entry => typeof entry === "string"));
  return runKeys.every(key => seen.has(key));
}

function dismissProviderAuth(scopeKey, runKeys) {
  const stored = dismissedProviderAuth();
  delete stored[scopeKey];
  let entry;
  if (runKeys.length === 0) {
    entry = [""];
  } else if (runKeys.length <= DISMISSED_PROVIDER_AUTH_RUNS_MAX) {
    entry = runKeys;
  } else {
    entry = {
      digest: providerAuthRunSetDigest(runKeys),
      runs: runKeys.slice(-DISMISSED_PROVIDER_AUTH_RUNS_MAX),
    };
  }
  stored[scopeKey] = entry;
  const keys = Object.keys(stored);
  const trimmed = {};
  for (const key of keys.slice(-DISMISSED_PROVIDER_AUTH_MAX)) trimmed[key] = stored[key];
  try {
    window.localStorage.setItem(DISMISSED_PROVIDER_AUTH_KEY, JSON.stringify(trimmed));
  } catch {
    /* localStorage unavailable: the warning stays dismissed until the next repaint */
  }
}

// The fix hint is a sentence whose commands are backtick-quoted (the
// provider and executor relogin hints), not a bare command: render only the
// quoted spans as code and the rest as ordinary text, with no literal
// backticks. A hint with no quoted span is a bare command and stays code as
// a whole. An unmatched backtick is dropped rather than shown.
function providerAuthFixNodes(text) {
  const value = String(text);
  const parts = value.split(/(`[^`]+`)/g);
  const isSpan = part => part.length > 2 && part.startsWith("`") && part.endsWith("`");
  if (!parts.some(isSpan)) {
    const stripped = value.replaceAll("`", "");
    if (!stripped) return [];
    // No backticks at all: the whole hint is a bare command. With only an
    // unmatched backtick, the markup is broken, so the text reads plain.
    return value.includes("`") ? [stripped] : [el("code", { class: "drain-provider-auth-fix", text: stripped })];
  }
  const nodes = [];
  for (const part of parts) {
    if (!part) continue;
    if (isSpan(part)) {
      nodes.push(el("code", { class: "drain-provider-auth-fix", text: part.slice(1, -1) }));
    } else {
      const plain = part.replaceAll("`", "");
      if (plain) nodes.push(plain);
    }
  }
  return nodes;
}

// One row per host and provider account whose login is still failing: the
// provider's default login, or a crew that sets `env` (`provider/crew`). The
// row leads with the fix, then shows the latest failed run; earlier ones open
// on demand. A later successful run of that account on that host drops the row.
// Operators may dismiss a grouped warning in this browser without altering
// drains, credentials, audit history or genuine holds; any fresh failure
// reappears.
export function autoDrainProviderAuth(failures, { workspaceId = "" } = {}) {
  const items = Array.isArray(failures) ? failures : [];
  if (items.length === 0) return null;
  const dismissedMap = dismissedProviderAuth();
  const list = el("ul", { class: "drain-provider-auth" });
  list.setAttribute("aria-label", "Provider authentication failures");
  for (const item of items) {
    const scopeKey = providerAuthScopeKey(workspaceId, item);
    const runKeys = providerAuthRunKeys(item);
    if (isProviderAuthDismissed(dismissedMap, scopeKey, runKeys)) continue;
    const accountLabel = `${item.provider || "provider"}${item.account ? `/${item.account}` : ""}`;
    const hostLabel = item.host || "this host";
    const body = el("div", { class: "drain-provider-auth-body" });
    const fixNodes = item.fix_command ? providerAuthFixNodes(item.fix_command) : [];
    if (fixNodes.length) body.append(el("p", {}, fixNodes));
    body.append(el("p", {}, [drainWarningWhole(accountLabel), " auth failed on ", drainWarningWhole(hostLabel)]));
    // The server lists failures oldest first.
    const [latest, ...earlier] = (Array.isArray(item.runs) ? item.runs : []).filter(run => run?.run_id).reverse();
    if (latest) {
      const link = (run) => {
        const anchor = runLink(run.run_id);
        anchor.dataset.drainFocus = drainWarningFocusKey(`auth-run:${scopeKey}:${run.run_id}`);
        return anchor;
      };
      const history = el("div", { class: "drain-provider-auth-runs" }, [link(latest)]);
      if (earlier.length) {
        history.append(drainWarningDisclosure(`auth:${scopeKey}`, [autoDrainPlural(earlier.length, "earlier run")],
          earlier.map(run => el("li", {}, [link(run)]))));
      }
      body.append(history);
    }
    const dismiss = el("button", {
      class: "drain-note-dismiss",
      type: "button",
      "aria-description": "Dismiss until a new failure occurs",
      "aria-label": `Dismiss ${accountLabel} authentication warning on ${hostLabel}`,
    });
    const row = el("li", { class: "drain-provider-auth-item" }, [body, dismiss]);
    dismiss.addEventListener("click", () => {
      dismissProviderAuth(scopeKey, runKeys);
      const nextFocus = row.nextElementSibling?.querySelector(".drain-note-dismiss")
        || row.previousElementSibling?.querySelector(".drain-note-dismiss");
      row.remove();
      if (list.childElementCount === 0) list.remove();
      else nextFocus?.focus();
    });
    list.append(row);
  }
  return list.childElementCount ? list : null;
}

// [ORB-25965] The workspace's drain intent: a hand Stop records "paused" with
// who stopped it and when, a hand Start records "on". A pause always shows;
// "on" and "off" show only while no drain is live, where they explain the
// idle card. Older payloads without the field show nothing.
export function autoDrainIntentWords(payload) {
  const intent = payload?.drain_intent;
  if (!intent || typeof intent !== "object" || typeof intent.intent !== "string") return null;
  const { phase, pulling } = autoDrainPhase(payload);
  const idle = phase === "idle" && !pulling;
  const who = typeof intent.by === "string" && intent.by ? intent.by : "unknown";
  const when = intent.at ? time(intent.at) : "";
  let text = "";
  let detail = "";
  if (intent.intent === "paused") {
    text = `Paused by ${who}${when ? ` · ${when}` : ""}`;
    detail = [
      `Drain intent: paused from ${intent.source || "an unknown surface"}.`,
      typeof intent.reason === "string" && intent.reason ? `Reason: ${intent.reason}` : "",
      "Starting a drain by hand lifts the pause.",
    ].filter(Boolean).join("\n");
  } else if (!idle) {
    return null;
  } else if (intent.intent === "on") {
    text = `Intent on · last started by ${who}${when ? ` · ${when}` : ""}`;
    detail = "The last hand action started a drain; none is live now.";
  } else if (intent.intent === "off") {
    text = "Intent off";
    detail = "No drain has been started or stopped by hand since the intent was recorded.";
  } else {
    text = "Drain intent unreadable";
    detail = typeof intent.error === "string" ? intent.error : "";
  }
  // The line ellipsizes at the phone dock width; the hint repeats it whole.
  detail = [text, detail].filter(Boolean).join("\n");
  return { text, detail };
}

export function autoDrainIntentNote(payload) {
  const words = autoDrainIntentWords(payload);
  if (!words) return null;
  const message = el("p", { class: "drain-slots", text: words.text });
  return el("div", { class: "drain-slots-row" }, [message, infoHint(words.detail)]);
}
