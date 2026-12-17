// Operations render orchestration, refresh wiring and re-exports [ORB-10875, ORB-10876].

import { fetchJson, pinnedInfoHint, requestPanel } from './common.js';
import { editingIn } from './schedule-editor.js';

import {
  $,
  configureOperationsRefresh,
  noteCronZone,
  operationsState,
  selectedWorkspace,
  selectedWorkspaceName,
  setRailSubtabCount,
  withInactivePlugins
} from './operations-shared.js';
import { configureOperationsRoutines, renderClock, renderRoutineRows, scopedRoutines, updateRoutineFailureBadge } from './operations-routines.js';
import { fetchAndRenderAutoTasks, syncAutoTaskSchedulerNote } from './operations-auto-tasks.js';
import { fetchAndRenderScripts } from './operations-scripts.js';
import { lastJobs, renderJobs } from './operations-jobs.js';
import { startFleetIndicatorRefresh } from './operations-fleet.js';

export { OPERATION_FEEDBACK_CLEAR_MS, initOperations, triggerFeedbackClear } from './operations-shared.js';
export { startFleetIndicatorRefresh };
export { fetchAndRenderAutoDrainPane } from './operations-drain.js';
export { peekRoutineFailures } from './operations-routines.js';
export { fetchAndRenderJobs, peekJobFailures } from './operations-jobs.js';

const OPERATIONS_SESSION_FALLBACK = "Operations actions require the capabilities granted to this dashboard server. Reload the page to load session access details.";

// Session access reads as a status note only when the operator must act on
// it. With operator authority the explanation sits behind an info icon on the
// Sweep clock header (hover, keyboard focus and tap), so the page opens on
// the clock with no full-width sentence above it.
function renderSessionAccess(payload) {
  const note = $("operations-session");
  if (!note) return;
  const explanation = payload.session_explanation || OPERATIONS_SESSION_FALLBACK;
  const authorized = payload.controls_authorized === true;
  const existing = document.getElementById("operations-session-hint");
  if (authorized) {
    note.textContent = "";
    note.hidden = true;
    const title = document.querySelector("#clock-panel > header > span:first-child");
    if (!title) {
      existing?.remove();
      return;
    }
    const existingText = existing?.querySelector(".info-hint-text")?.textContent;
    if (existing && existingText === explanation) {
      if (existing.parentElement !== title) title.appendChild(existing);
      return;
    }
    existing?.remove();
    const hint = pinnedInfoHint(explanation);
    hint.id = "operations-session-hint";
    title.appendChild(hint);
    return;
  }
  existing?.remove();
  note.textContent = explanation;
  note.hidden = false;
}

function renderOperations(payload, { force = false, clock = true } = {}) {
  noteCronZone(payload);
  operationsState.lastOperations = payload;
  renderSessionAccess(payload);
  const workspace = selectedWorkspaceName();
  const workspaceId = selectedWorkspace()?.id || null;
  const routines = scopedRoutines(payload);
  updateRoutineFailureBadge(routines);
  const inactive = workspace
    ? (payload.retired || []).filter((routine) => routine.plugin_inactive && routine.source === workspace)
    : [];
  // A replica schedules only worktree GC and store GC on a cron trigger; its owner schedules the rest.
  const ownerOnly = workspace
    ? (payload.owner_only || []).filter((routine) => routine.source === workspace)
    : [];
  const body = $("routines-body");
  // An open trigger editor holds a draft: a background refresh leaves the
  // rows alone until it closes.
  const frozen = !force && editingIn("routine") && body.querySelector(".schedule-editor");
  if (!frozen) renderRoutineRows(payload, body, { workspace, workspaceId, routines, inactive, ownerOnly });
  const activeCount = routines.filter((routine) => routine.enabled).length;
  $("routines-count").textContent = workspace ? `${activeCount} active of ${routines.length} · ${workspace}` : "read-only";
  setRailSubtabCount("rail-count-ops-routines", workspace && routines.length ? `${activeCount}/${routines.length}` : "");
  if (clock) renderClock(payload);
  syncAutoTaskSchedulerNote();
  if (lastJobs) renderJobs(lastJobs);
}

// The chrome always names the fleet, including when an idle default workspace
// is selected. The status card describes the selected workspace.
function throwFirstPanelError(results) {
  const errors = results.filter(result => result.status === "rejected").map(result => result.reason);
  // Preserve transport classification even if a different panel also fails.
  if (errors.length) throw errors.find(error => error.networkFailure) || errors[0];
}

export async function fetchAndRenderOperations(subtab = operationsState.context.getOperationsSubtab()) {
  if (subtab === "auto-tasks") {
    await fetchAndRenderAutoTasks();
    return;
  }
  if (subtab === "scripts") {
    await fetchAndRenderScripts();
    return;
  }
  const routines = fetchJson(withInactivePlugins("/api/routines"));
  throwFirstPanelError(await Promise.allSettled([
    requestPanel("routines-body", "routines", () => routines, (payload) => renderOperations(payload, { clock: false }), "routines-count"),
    requestPanel("clock-body", "clock", () => routines, (payload) => {
      noteCronZone(payload);
      renderClock(payload);
    }, "clock-host"),
  ]));
}

configureOperationsRoutines({ renderOperations, fetchOperations: fetchAndRenderOperations });
configureOperationsRefresh(fetchAndRenderOperations);
