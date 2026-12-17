// Orbit dashboard run-detail (Run Detail tab: meta header, steps list, knowledge-pack panel,
// Gantt timeline, event log, per-step stdout/stderr blocks).
// Pure vanilla JS, split into ES module with no build step.
//
// Extracted from app.js (ORB-00181). Owns run-detail state and limits,
// RUN_EVENT_COLUMNS, renderRunDetail*, renderRunSteps*, renderRunKnowledge, renderRunGantt +
// tooltip fns, logsForStep/build*, renderRunEvents, eventFields.
// Fetch orchestrators (fetchAndRenderRun*) and refresh wiring remain in app.js as the
// cross-domain shell. Gantt retry data is independent of the Events table page.
//
// Receives one-time context via initRunDetail(runDetailContext()): the router
// callbacks (return and back label, setActiveTab, setRunDetailSubtab for the
// Gantt click-to-steps behavior) and fetchAndRenderRunEvents for event paging.
// The run-action builders come straight from runs.js.

import { recordActorValue } from './record-actor.js';
import { el, syncNodes, stateCell, positiveIntParam, makeToggleRow, getWorkspace, getWorkspaceRevision, onWorkspaceChange, fmtDuration, formatDate, formatDateTime, formatClock, elapsedDurationInfo, bindRunLink, bindTaskLink, reviewLayerText, infoHint } from './common.js';
import { buildExecutionProvenance } from './distributed.js';
import { drainWaitBadge } from './drain-waits.js';
import { buildCancelRunButton, buildReplayRunButton, runIsCancellable, runTaskLinks } from './runs.js';

const $ = (id) => document.getElementById(id);

const RUN_EVENTS_LIMIT = positiveIntParam("events", 100);  // re-export for app orchestrators
const RUN_RETRIES_LIMIT = 100;
const LIVE_RUN_STATES = new Set(["pending", "running", "retrying"]);
const TERMINAL_RUN_STATES = new Set(["success", "failed", "timeout", "cancelled", "interrupted", "held", "skipped"]);

// Run detail module-scoped state (was in app.js)
let activeRunId = null;
let activeRunDetail = null;
let activeRunDetailError = null;
let activeRunEvents = [];
let activeRunEventsTotal = 0;
let activeRunEventsOffset = 0;
let activeRunEventsLoading = false;
let activeRunEventsError = null;
let activeRunRetries = [];
let activeRunRetriesLoaded = false;
let activeRunRetriesTruncated = false;
let activeRunRetriesError = null;
let activeRunLogs = [];
let activeRunLogsLoaded = false;
let activeRunLogsError = null;
let activeRunSubtab = "steps";
let expandedStepIndices = new Set();
let expandedRunEvents = new Set();
// The Step Timeline is drawn at the panel's pixel width; this observer
// redraws it when that width changes.
let ganttResizeObserver = null;
let ganttObservedPanel = null;
let ganttDrawnWidth = 0;

let _runDetailCtx = null;

function hasCtx(key) {
  const c = _runDetailCtx;
  return !!(c && typeof c[key] === "function");
}

// --- wrappers for ctx-provided callbacks and builders ---

function recordDurationText(record) {
  const { durationMs, isLive } = elapsedDurationInfo(record);
  const text = fmtDuration(durationMs);
  return isLive && text !== "-" ? `${text} ↻` : text;
}

function setRunDetailSubtab(name) {
  if (hasCtx("setRunDetailSubtab")) {
    try { _runDetailCtx.setRunDetailSubtab(name); } catch (_) {}
  }
}


function setActiveTab(tab, opts) {
  if (hasCtx("setActiveTab")) {
    try { _runDetailCtx.setActiveTab(tab, opts); } catch (_) {}
  }
}

// Replay is offered on every run but only works once the run has finished.
function buildFinishedReplayButton(run, host) {
  const button = buildReplayRunButton(run, host);
  if (!TERMINAL_RUN_STATES.has(run.state)) {
    button.disabled = true;
    button.setAttribute("aria-description", "Replay is available after this run finishes.");
  }
  return button;
}

// --- public state accessors (re-exported by app.js routerContext) ---

// One generation per fetch channel. Navigation and a newer fetch of the same
// channel both move it, so a response is applied only when the run, workspace,
// revision, and generation it captured are still the ones on screen. A return
// to the same run (A → B → A) and a workspace change that keeps the run id
// both miss that check.
const runDetailFetchGeneration = { detail: 0, events: 0, retries: 0, logs: 0 };
// Supplementary reads started before the parent and its provider processes
// finish may precede final audit writes. Each channel needs one settled read.
const terminalRunReads = new Set();

function bumpRunDetailFetches() {
  runDetailFetchGeneration.detail += 1;
  runDetailFetchGeneration.events += 1;
  runDetailFetchGeneration.retries += 1;
  runDetailFetchGeneration.logs += 1;
}

export function beginRunDetailFetch(channel) {
  terminalRunReads.delete(channel);
  return {
    runId: activeRunId,
    workspace: getWorkspace(),
    revision: getWorkspaceRevision(),
    generation: ++runDetailFetchGeneration[channel],
    terminalAudit: loadedRunDetailIsTerminal(activeRunId)
      && !(activeRunDetail.provider_processes || []).some(process => !process.finished),
  };
}

export function completeRunDetailFetch(channel, token) {
  if (runDetailFetchCurrent(channel, token) && token.terminalAudit && !activeRunDetailError) terminalRunReads.add(channel);
}

export function runDetailFetchCurrent(channel, token) {
  return !!token
    && runDetailFetchGeneration[channel] === token.generation
    && activeRunId === token.runId
    && getWorkspace() === token.workspace
    && getWorkspaceRevision() === token.revision;
}

// Drop the previous run's data and action buttons before the next paint.
// Waiting for the in-flight response would leave its cancel/replay targets
// mounted under the new run or workspace.
function retireRunDetailView() {
  bumpRunDetailFetches();
  terminalRunReads.clear();
  activeRunDetail = null;
  activeRunDetailError = null;
  activeRunEvents = [];
  activeRunEventsTotal = 0;
  activeRunEventsOffset = 0;
  activeRunEventsLoading = false;
  activeRunEventsError = null;
  activeRunRetries = [];
  activeRunRetriesLoaded = false;
  activeRunRetriesTruncated = false;
  activeRunRetriesError = null;
  activeRunLogs = [];
  activeRunLogsLoaded = false;
  activeRunLogsError = null;
  expandedStepIndices = new Set();
  expandedRunEvents = new Set();
  if (typeof document !== "undefined" && document.getElementById("run-detail-meta")) {
    renderRunDetailEmpty(activeRunId ? "Loading run…" : "No run selected.", { preserveFeedback: false });
    renderRunSteps();
    renderRunGantt();
  }
}

export function getActiveRunId() { return activeRunId; }
export function setActiveRunId(v) {
  if (v === activeRunId) return;
  activeRunId = v;
  retireRunDetailView();
}

onWorkspaceChange(retireRunDetailView);

/// Whether the loaded detail is the terminal record of the given run.
/// Joined child state and provider liveness can still change after this.
function loadedRunDetailIsTerminal(runId) {
  const run = activeRunDetail?.run;
  return Boolean(runId) && run?.run_id === runId && TERMINAL_RUN_STATES.has(run.state);
}

// Audit channels settle independently of the parent detail's live joins.
// Unknown child state remains retryable rather than freezing an unreadable run.
export function runDetailPollNeeded(channel, runId) {
  if (!loadedRunDetailIsTerminal(runId)) return true;
  const unfinishedProviders = (activeRunDetail.provider_processes || []).some(process => !process.finished);
  if (channel !== "detail") return unfinishedProviders || !terminalRunReads.has(channel);
  return Boolean(activeRunDetailError)
    || (activeRunDetail.run.child_dispatches || []).some(child => !TERMINAL_RUN_STATES.has(child.state))
    || unfinishedProviders;
}

export function setActiveRunDetail(v) {
  activeRunDetail = v;
  activeRunDetailError = null;
  if (!loadedRunDetailIsTerminal(activeRunId)) terminalRunReads.clear();
}
export function setActiveRunDetailError(v) {
  activeRunDetailError = v;
  if (v) terminalRunReads.clear();
}

export function setActiveRunEvents(v) {
  activeRunEvents = Array.isArray(v) ? v : (v?.events || []);
  activeRunEventsTotal = Array.isArray(v) ? v.length : (v?.total || 0);
  activeRunEventsOffset = Array.isArray(v) ? 0 : (v?.offset || 0);
  activeRunEventsLoading = false;
  activeRunEventsError = null;
}
export function getActiveRunEventsOffset() { return activeRunEventsOffset; }
export function setActiveRunEventsLoading(v) { activeRunEventsLoading = v; }

export function setActiveRunEventsError(v) { activeRunEventsError = v || null; }

export function setActiveRunRetries(events) {
  activeRunRetries = events.slice(0, RUN_RETRIES_LIMIT);
  activeRunRetriesLoaded = true;
  activeRunRetriesTruncated = events.length > RUN_RETRIES_LIMIT;
  activeRunRetriesError = null;
}

export function setActiveRunRetriesError(message) {
  activeRunRetries = [];
  activeRunRetriesLoaded = false;
  activeRunRetriesTruncated = false;
  activeRunRetriesError = message;
}

export function setActiveRunLogs(v) {
  activeRunLogs = v || [];
  activeRunLogsLoaded = true;
  activeRunLogsError = null;
}

export function setActiveRunLogsError(v) {
  activeRunLogsError = v || null;
  if (v) activeRunLogsLoaded = false;
}

export function getActiveRunSubtab() { return activeRunSubtab; }
export function setActiveRunSubtab(v) { activeRunSubtab = v || "steps"; }

export function getExpandedStepIndices() { return expandedStepIndices; }
export function setExpandedStepIndices(v) {
  if (v instanceof Set) {
    expandedStepIndices = v;
  } else {
    expandedStepIndices = new Set(v || []);
  }
}

export function initRunDetail(ctx) {
  _runDetailCtx = ctx;
}

export { RUN_EVENTS_LIMIT, RUN_RETRIES_LIMIT };

// --- renderers (exported for app orchestrators and runDetailContext) ---

export function renderRunDetailEmpty(message, { preserveFeedback = true } = {}) {
  const meta = $("run-detail-meta");
  const feedback = preserveFeedback && meta?.querySelector('[data-key="run-detail-feedback"]');
  if (meta) syncNodes(meta, [el("div", { class: "empty-state" }, [
    el("div", { class: "icon", text: "✧" }),
    el("div", { class: "text", text: message }),
  ]), ...(feedback ? [feedback] : [])]);
  const title = $("run-detail-title");
  if (title) title.textContent = "Run detail";
  const count = $("run-detail-count");
  if (count) count.textContent = "-";
  const steps = $("run-steps-body");
  if (steps) steps.innerHTML = "";
  const events = $("run-events-body");
  if (events) events.innerHTML = "";
  const knowledge = $("run-knowledge-panel");
  const gantt = $("run-gantt-panel");
  if (knowledge) knowledge.style.display = "none";
  if (gantt) gantt.style.display = "none";
}

export function renderRunDetailMeta() {
  const meta = $("run-detail-meta");
  if (!meta) return;
  const detail = activeRunDetail || {};
  const run = { ...detail.run, workspace_id: detail.workspace_id || detail.run?.workspace_id };
  $("run-detail-title").textContent = `Run ${run.run_id || activeRunId || "?"}`;
  const stepCount = Array.isArray(detail.steps) ? detail.steps.length : 0;
  $("run-detail-count").textContent = `${stepCount} ${stepCount === 1 ? "step" : "steps"}`;

  const grid = el("div", { class: "run-meta-grid" });
  const addCell = (label, value) => {
    const cell = el("div");
    cell.appendChild(el("div", { class: "label", text: label }));
    cell.appendChild(el("div", { class: label === "duration" ? "value duration" : "value", text: value == null ? "-" : String(value) }));
    grid.appendChild(cell);
  };
  addCell("job", run.job_id);
  {
    const cell = el("div", { class: "run-meta-task" }, [
      el("div", { class: "label", text: "task" }),
      runTaskLinks(run),
    ]);
    grid.appendChild(cell);
  }
  {
    const cell = el("div");
    cell.appendChild(el("div", { class: "label", text: "state" }));
    cell.appendChild(el("div", { class: "value" }, [stateCell(run.state || "unknown")]));
    grid.appendChild(cell);
  }
  addCell("attempt", run.attempt);
  const launches = Array.isArray(run.agent_executions) ? run.agent_executions : [];
  addCell("reasoning effort", launches.length ? [...new Set(launches.map(launch =>
    `${launch.crew || launch.provider || "agent"} · ${launch.model || "unknown model"} · ${launch.reasoning_effort === null ? "provider default" : launch.reasoning_effort || "unknown"}`))].join("; ") : "unknown");
  if (run.trigger?.actor) {
    grid.appendChild(el("div", {}, [
      el("div", { class: "label", text: "Started by" }),
      recordActorValue(run.trigger.actor),
    ]));
  }
  addCell("started", run.started_at ? formatDateTime(run.started_at) : "-");
  addCell("finished", run.finished_at ? formatDateTime(run.finished_at) : "-");
  addCell("duration", recordDurationText(run));
  // ORB-16572: a delivery run's captured review layer and whether workspace
  // policy, the run's own `--review`, or the owner's claim decided it. Pull
  // supervisors tag their snapshot as `supervisor_local`; legacy claimed
  // leaves without `review_layer` fall back to `pull_claim.owner_review_timing`.
  if (run.review_layer) {
    addCell(run.review_layer.scope === "supervisor_local" ? "local review" : "review", reviewLayerText(run.review_layer));
  } else if (detail.pull_claim?.owner_review_timing) {
    addCell("review", reviewLayerText({ timing: detail.pull_claim.owner_review_timing, source: "claim" }));
  }
  // ORB-12516: with more than one execution host, a run id alone no longer says
  // where it ran. The store field is the truth; a row without one is *unknown*,
  // never assumed to be this machine. The value already reads "on <host>", so
  // the label stops at "executed" (ORB-17188).
  {
    const cell = el("div");
    cell.appendChild(el("div", { class: "label", text: "executed" }));
    const value = el("div", { class: "value" });
    value.appendChild(buildExecutionProvenance(runExecutionLocation(run)));
    cell.appendChild(value);
    grid.appendChild(cell);
  }
  // The server found the run's records under a workspace that is no longer
  // registered on this host (a removed follower workspace), so the workspace
  // selector cannot name it. Say where the records are.
  if (detail.recorded_workspace) {
    const cell = el("div");
    cell.appendChild(el("div", { class: "label", text: "workspace" }));
    const value = el("div", { class: "value mono", text: detail.recorded_workspace.workspace_id });
    value.appendChild(infoHint("Recorded under a workspace that is no longer registered on this host. The run is shown read-only from this host's store."));
    cell.appendChild(value);
    grid.appendChild(cell);
  }

  // Actions retain this host even while their response refreshes the header.
  // Reuse the mounted node when wiring new buttons: a fresh keyed node would
  // be discarded by syncNodes, leaving their callbacks with a detached host.
  // Changing run or workspace retires it through retireRunDetailView.
  const feedback = meta.querySelector('[data-key="run-detail-feedback"]')
    || el("div");
  feedback.dataset.key = "run-detail-feedback";
  const wrap = el("div");
  const back = el("button", { class: "back-action", text: _runDetailCtx.runDetailBackLabel() });
  back.addEventListener("click", () => _runDetailCtx.returnFromRunDetail());
  const actions = el("div", { class: "run-detail-actions" }, [back]);
  if (run.retry_source_run_id) {
    const sourceId = run.retry_source_run_id;
    const lineage = el("a", {
      class: "back-action replay-source",
      text: `Replayed from ${sourceId}`,
      title: `Open ${sourceId}`,
    });
    bindRunLink(lineage, sourceId, { workspace: run.workspace_id || getWorkspace() });
    actions.appendChild(lineage);
  }
  // A run recorded under a workspace this host no longer registers is
  // read-only history: no runtime there could replay or cancel it.
  const recorded = detail.recorded_workspace || null;
  const replay = run.run_id && !recorded ? buildFinishedReplayButton(run, feedback) : null;
  if (replay) actions.appendChild(replay);
  // The claim rides beside the run in the detail payload; the cancel
  // confirmation reads it off the run it is handed.
  if (!recorded && runIsCancellable(run)) actions.appendChild(buildCancelRunButton({ ...run, pull_claim: detail.pull_claim }, feedback));
  wrap.appendChild(actions);
  const steps = Array.isArray(detail.steps) ? detail.steps : [];
  const failure = buildRunFailure(run, steps);
  if (failure) wrap.appendChild(failure);
  const cancelled = buildRunCancellation(run);
  if (cancelled) wrap.appendChild(cancelled);
  if (run.state === "held") wrap.appendChild(buildRunHold(run, steps));
  wrap.appendChild(grid);
  const leaves = buildClaimedLeaves(run, Array.isArray(detail.claimed_leaves) ? detail.claimed_leaves : []);
  if (leaves) wrap.appendChild(leaves);
  const crews = buildCrewWindow(detail.crew_window || null);
  if (crews) wrap.appendChild(crews);
  const requestsHeld = buildRequestsHeld(detail);
  if (requestsHeld) wrap.appendChild(requestsHeld);
  const unsetEnv = buildUnsetEnvPass(run.env_pass_unset);
  if (unsetEnv) wrap.appendChild(unsetEnv);
  const unsetCrewEnv = buildUnsetCrewEnv(run.crew_env_unset);
  if (unsetCrewEnv) wrap.appendChild(unsetCrewEnv);
  const passWarning = buildPassWarning(run);
  if (passWarning) wrap.appendChild(passWarning);
  const pilotWarning = buildPilotWarning(run);
  if (pilotWarning) wrap.appendChild(pilotWarning);
  const waiting = buildStillWaiting(run.drain_last_pass || null, run);
  if (waiting) wrap.appendChild(waiting);
  const children = buildChildDispatches(run);
  if (children) wrap.appendChild(children);
  const processes = buildProviderProcesses(detail.provider_processes);
  if (processes) wrap.appendChild(processes);
  syncNodes(meta, [wrap, feedback]);
}

// Match the CLI's Requests held, Breaker and Settlement refused lines. The
// pass refusal is already operator-facing text; render it and remedies as text.
function buildRequestsHeld(detail) {
  const pass = detail.run?.drain_last_pass;
  const refusal = pass?.admission_refusal;
  const breaker = detail.pull_breaker;
  const settlements = Array.isArray(detail.refused_settlements) ? detail.refused_settlements : [];
  if (!refusal && !breaker && !settlements.length) return null;
  const panel = el("section", { class: "child-dispatch-panel requests-held", "aria-label": "Requests held" });
  const line = (label, text, className = "") => panel.appendChild(el("div", {
    class: `child-dispatch-notice ${className}`,
  }, [el("strong", { text: `${label}: ` }), el("span", { text })]));
  line("Requests held", refusal
    ? `${refusal}${pass.recorded_at ? ` (last pass ${formatDateTime(pass.recorded_at)})` : ""}`
    : "See the breaker or refused settlements below.");
  if (breaker) {
    const remaining = Math.max(0, Math.ceil((Date.parse(breaker.half_open_at) - Date.now()) / 1000));
    const classes = breaker.failure_classes?.length ? ` (${breaker.failure_classes.join(", ")})` : "";
    const next = remaining > 0
      ? `half-opens at ${formatDateTime(breaker.half_open_at)} (in ${Math.floor(remaining / 60)}m ${remaining % 60}s) to admit one probe claim`
      : `half-open since ${formatDateTime(breaker.half_open_at)}: admits one probe claim once nothing this drain claimed is unsettled`;
    line("Breaker", `open after ${breaker.failures} consecutive failed claims${classes} since ${formatDateTime(breaker.opened_at)}; ${next}`, "pull-breaker");
  }
  for (const settlement of settlements) {
    line("Settlement refused", `leaf ${settlement.leaf_run_id || "-"} owner ${settlement.owner} refused it ${settlement.refusals} time(s) since ${formatDateTime(settlement.first_refused_at)}: ${settlement.reason}; next attempt after ${formatDateTime(settlement.retry_after)}`, "refused-settlement");
    panel.appendChild(el("p", { class: "settlement-remedy", text: settlement.remedy }));
  }
  return panel;
}

// Provider children of this run's agent steps. Each object is
// `RunProviderProcess::to_json`: the page already knows the run, so these
// rows have no `run_id`. Mirrors the `Agent:` lines of `orbit run show`.
function buildProviderProcesses(processes) {
  if (!Array.isArray(processes) || processes.length === 0) return null;
  const panel = el("div", { class: "child-dispatch-panel provider-processes" });
  panel.appendChild(el("div", { class: "label", text: `provider processes (${processes.length})` }));
  for (const process of processes) {
    const blocked = process.blocked_on_stopped_descendant;
    const parts = [
      `provider ${process.provider || "-"}`,
      `pid ${process.pid == null ? "-" : process.pid}`,
      `step ${process.step_id || "-"}`,
      `liveness ${process.liveness || "-"}`,
    ];
    if (blocked) parts.push("blocked=stopped-descendant");
    if (process.finished) parts.push("finished");
    if (process.last_activity_at) parts.push(`last activity ${formatDateTime(process.last_activity_at)}`);
    panel.appendChild(el("div", { class: "child-dispatch-row provider-process" }, [
      el("span", { class: "child-dispatch-meta", text: parts.join(" · ") }),
    ]));
    if (process.latest_message) {
      panel.appendChild(el("div", {
        class: "child-dispatch-row provider-process-message",
        text: process.latest_message,
      }));
    }
    for (const descendant of Array.isArray(process.stopped_descendants) ? process.stopped_descendants : []) {
      const outcome = descendant.ended
        ? "ended by the supervisor"
        : `the supervisor could not end it (${descendant.error || "no reason recorded"})`;
      const still = descendant.still_stopped ? "; still stopped" : "";
      panel.appendChild(el("div", {
        class: "child-dispatch-row stopped-descendant",
        text: `stopped descendant: pid=${descendant.pid} command=\`${descendant.command || "-"}\`; ${outcome}${still}`,
      }));
    }
  }
  return panel;
}

// `execution.env.pass` names the submitting process did not hold when the run
// was submitted. Mirrors the `Unset env:` line of `orbit run show`; names only.
function buildUnsetEnvPass(names) {
  if (!Array.isArray(names) || names.length === 0) return null;
  const panel = el("div", { class: "child-dispatch-panel" });
  panel.appendChild(el("div", { class: "child-dispatch-notice" }, [
    el("strong", { text: "Unset env: " }),
    el("span", { text: `${names.join(", ")} (listed in execution.env.pass but not set where this run was submitted, so its agents did not receive them)` }),
  ]));
  return panel;
}

// Crews whose `[crews.<name>] env` sources were unset where this run was
// submitted (names only), matching the CLI's `Unset crew env:` line.
function buildUnsetCrewEnv(crews) {
  if (!Array.isArray(crews) || crews.length === 0) return null;
  const describe = (crew) => {
    const sources = (Array.isArray(crew?.env) ? crew.env : []).map((entry) => {
      const [name, source] = String(entry).split("=");
      return source ? `${source} (for ${name})` : name;
    });
    return `crew \`${crew?.crew ?? "?"}\` env source ${sources.join(", ")}`;
  };
  const panel = el("div", { class: "child-dispatch-panel" });
  panel.appendChild(el("div", { class: "child-dispatch-notice" }, [
    el("strong", { text: "Unset crew env: " }),
    el("span", { text: `${crews.map(describe).join("; ")} (unset where this run was submitted: a drain leaves such a crew out of its window, and its activities are refused)` }),
  ]));
  return panel;
}

// A pull drain's launched leaves that are still running, and whether a
// graceful cancel is waiting for them (`run.drain_cancel`), each implementing
// or reviewing. Mirrors the `Cancelling:` and `Claimed leaves:` lines of
// `orbit run show`.
function buildClaimedLeaves(run, leaves) {
  const cancel = run.drain_cancel || null;
  if (leaves.length === 0 && !cancel) return null;
  const panel = el("div", { class: "child-dispatch-panel" });
  if (cancel) {
    const by = cancel.actor ? ` (requested by ${cancel.actor}${cancel.reason ? `: ${cancel.reason}` : ""})` : "";
    const text = run.state === "running"
      ? `Cancelling: waiting for ${leaves.length} leaves to finish and settle${by}. Cancel again and choose to stop them to end it now.`
      : `Cancelled gracefully${by}.`;
    panel.appendChild(el("div", { class: "label", text }));
  }
  if (leaves.length > 0) {
    // A reviewing leaf is in the before-landing review of its open PR; the
    // drain admits a replacement beside it, up to its concurrency.
    const reviewing = leaves.filter(leaf => leaf.stage === "reviewing").length;
    panel.appendChild(el("div", {
      class: "label",
      text: `claimed leaves (${leaves.length} running: ${leaves.length - reviewing} implementing, ${reviewing} reviewing)`,
    }));
    for (const leaf of leaves) {
      const parts = [`task ${leaf.task_id || "?"}`, `owner ${leaf.owner || "?"}`];
      if (leaf.leaf_state) parts.push(`state ${leaf.leaf_state}`);
      if (leaf.stage) parts.push(leaf.stage);
      if (leaf.settlement_phase) parts.push(`claim ${leaf.settlement_phase}`);
      const link = el("a", {
        class: "back-action",
        text: leaf.leaf_run_id,
        title: `Open ${leaf.leaf_run_id}`,
      });
      bindRunLink(link, leaf.leaf_run_id, { workspace: run.workspace_id || getWorkspace() });
      panel.appendChild(el("div", { class: "child-dispatch-row" }, [
        link,
        el("span", { class: "child-dispatch-meta", text: parts.join(" · ") }),
      ]));
    }
  }
  return panel;
}

const CREW_EXCLUSION_SOURCES = {
  provider_unavailable: "provider unavailable",
  leaf_released: "leaf released",
  provider_limit: "provider limit",
};

// A pull drain's crew window: host suppression, busy-owner backoff,
// `--allow-crew` restriction, runnable crews, and each excluded crew with the
// source and reason; a provider-limit exclusion lasts only until its `until`.
// Mirrors the `Crews:` lines of `orbit run show`.
function buildCrewWindow(window) {
  if (!window) return null;
  const excluded = Array.isArray(window.excluded) ? window.excluded : [];
  const runnable = Array.isArray(window.runnable) ? window.runnable : null;
  const auth = Array.isArray(window.auth_exclusions) ? window.auth_exclusions : [];
  const hostSuppressed = typeof window.host_suppressed === "string" && window.host_suppressed ? window.host_suppressed : null;
  const backoff = window.owner_busy_backoff && typeof window.owner_busy_backoff === "object" ? window.owner_busy_backoff : null;
  const allowed = Array.isArray(window.allowed) ? window.allowed : null;
  if (!runnable && excluded.length === 0 && auth.length === 0 && !hostSuppressed && !backoff && !allowed) return null;
  const panel = el("div", { class: "child-dispatch-panel crew-window" });
  const summary = runnable
    ? `crews runnable: ${runnable.length > 0 ? runnable.join(", ") : "none"}`
    : "crews: no preflight recorded";
  panel.appendChild(el("div", { class: "label", text: summary }));
  const addRow = (className, text) => panel.appendChild(el("div", { class: `child-dispatch-row ${className}` }, [
    el("span", { class: "child-dispatch-meta", text }),
  ]));
  if (hostSuppressed) addRow("crew-host-suppressed", `host suppressed: ${hostSuppressed}`);
  if (backoff) {
    const until = backoff.until ? formatDateTime(backoff.until) : "-";
    const episodes = backoff.episodes != null ? ` (${backoff.episodes} of 3 episodes)` : "";
    const reason = backoff.reason ? `: ${backoff.reason}` : "";
    addRow("crew-owner-backoff", `owner busy: backed off until ${until}${episodes}${reason}`);
  }
  if (allowed) addRow("crew-allowed", `allowed (--allow-crew): ${allowed.length > 0 ? allowed.join(", ") : "none"}`);
  for (const exclusion of excluded) {
    const source = CREW_EXCLUSION_SOURCES[exclusion.source] || "preflight";
    const until = exclusion.until ? ` until ${formatDateTime(exclusion.until)}` : "";
    addRow("crew-exclusion", `excluded ${exclusion.crew} (${source})${until}: ${exclusion.reason}`);
  }
  for (const exclusion of auth) {
    addRow("auth-exclusion",
      `${exclusion.provider}${exclusion.account ? `/${exclusion.account}` : ""} auth failed on ${exclusion.host} at ${exclusion.excluded_at} (${exclusion.error_class}; credentials: ${exclusion.credential_source}); ${exclusion.relogin_hint}; next probe: ${exclusion.next_probe_at || "not declared; start a new drain after re-login"}`);
  }
  return panel;
}

// Reason codes whose `detail` adds useful context to the shared Drain card label.
const WAITING_DETAIL_REASONS = new Set([
  "host_os_mismatch", "browser_kit_missing", "native_os_required", "local_route_before_pr", "local_route_before_landing", "crew_unavailable", "provider_limit", "owner_hold",
  "invalid_candidate",
]);

const KEPT_OFF_CAUSES = {
  context_lock_conflict: "footprint holds",
  dependency_not_done: "unmet dependencies",
  host_os_mismatch: "for another OS",
  browser_kit_missing: "needing a host with the browser kit",
  native_os_required: "needing native evidence from another OS",
  crew_unavailable: "needing a crew this host cannot run",
  provider_limit: "waiting for a provider usage limit to reset",
  owner_hold: "held on the owner",
  invalid_candidate: "invalid",
};

// Consecutive idle owner answers after which a pull drain says why it claims
// nothing. Mirrors the CLI's `idle:` line.
const IDLE_SUMMARY_PASSES = 3;

function waitingTaskLink(taskId, workspaceId) {
  const link = el("a", { class: "waiting-task-link", text: taskId, title: `Open ${taskId}` });
  bindTaskLink(link, taskId, { workspace: workspaceId || getWorkspace() });
  return link;
}

function waitingTaskRow(task, fallback, workspaceId) {
  const taskId = typeof task.task_id === "string" && task.task_id.trim() ? task.task_id : null;
  const reason = typeof task.reason === "string" && task.reason.trim() ? task.reason : fallback;
  const row = el("div", { class: "child-dispatch-row waiting-task" }, [
    el("span", { text: "Task " }),
    taskId ? waitingTaskLink(taskId, workspaceId) : el("span", { text: "?" }),
    el("span", { class: "waiting-task-reason", text: `: ${drainWaitBadge({ ...task, reason }).text}` }),
  ]);
  const blockedBy = Array.isArray(task.blocked_by) ? task.blocked_by.filter(id => typeof id === "string" && id.trim()) : [];
  if (blockedBy.length > 0) {
    row.appendChild(el("span", { text: " · blocked by " }));
    blockedBy.forEach((id, index) => {
      if (index > 0) row.appendChild(el("span", { text: ", " }));
      row.appendChild(waitingTaskLink(id, workspaceId));
    });
  }
  if (WAITING_DETAIL_REASONS.has(reason) && task.detail) {
    row.appendChild(el("span", { class: "waiting-task-detail", text: ` (${task.detail})` }));
  }
  return row;
}

// The backlog a drain's last admission pass left unstarted, for local and pull
// drains alike: each task with its reason and the tasks it waits on. A pull
// drain's list is the owner's last answer, so it is dated. Mirrors the
// `Still waiting:` lines of `orbit run show`.
function buildStillWaiting(pass, run = {}) {
  if (!pass) return null;
  const deferred = Array.isArray(pass.deferred) ? pass.deferred : [];
  const excluded = Array.isArray(pass.excluded) ? pass.excluded : [];
  const deferredTotal = Math.max(pass.deferred_total || 0, deferred.length);
  const queued = pass.queued || 0;
  const excludedTotal = Math.max(pass.excluded_total || 0, excluded.length);
  if (queued === 0 && deferredTotal === 0 && excludedTotal === 0) return null;
  const panel = el("div", { class: "child-dispatch-panel still-waiting" });
  const pullDrain = run.job_id === "workspace_pull_pipeline";
  // A local drain dates its lists only when it deferred a pass on a busy
  // lock, which keeps the last completed pass's lists.
  const answered = !pass.waiting_recorded_at ? ""
    : pullDrain ? ` (the owner answered ${formatDateTime(pass.waiting_recorded_at)})`
    : ` (as of the last completed pass at ${formatDateTime(pass.waiting_recorded_at)})`;
  const reasonTaskTotal = deferredTotal + excludedTotal;
  const additionalAdmissible = pullDrain ? queued : Math.max(0, queued - deferredTotal);
  const additionalSummary = additionalAdmissible === 1
    ? "1 additional admissible task was not started and is not listed below"
    : `${additionalAdmissible} additional admissible tasks were not started and are not listed below`;
  const summary = reasonTaskTotal > 0
    ? `${reasonTaskTotal} backlog ${reasonTaskTotal === 1 ? "task has" : "tasks have"} recorded wait reasons (${deferredTotal} deferred, ${excludedTotal} excluded)${additionalAdmissible > 0 ? `; ${additionalSummary}` : ""}${answered}`
    : `${queued === 1 ? "1 admissible task was" : `${queued} admissible tasks were`} not started and not listed individually${answered}`;
  panel.appendChild(el("div", { class: "child-dispatch-notice" }, [
    el("strong", { text: "Still waiting: " }),
    el("span", { text: summary }),
  ]));
  const workspaceId = run.workspace_id || getWorkspace();
  for (const task of deferred) panel.appendChild(waitingTaskRow(task, "lock conflict", workspaceId));
  if (deferredTotal > deferred.length) {
    panel.appendChild(el("div", { class: "child-dispatch-row waiting-task" }, [
      el("span", { class: "child-dispatch-meta", text: `... and ${deferredTotal - deferred.length} more deferred` }),
    ]));
  }
  for (const task of excluded) panel.appendChild(waitingTaskRow(task, "excluded", workspaceId));
  if (excludedTotal > excluded.length) {
    panel.appendChild(el("div", { class: "child-dispatch-row waiting-task" }, [
      el("span", { class: "child-dispatch-meta", text: `... and ${excludedTotal - excluded.length} more excluded` }),
    ]));
  }
  const byReason = pass.waiting_by_reason || {};
  const keptOff = Object.values(byReason).reduce((sum, count) => sum + count, 0);
  if ((pass.consecutive_idle_passes || 0) >= IDLE_SUMMARY_PASSES && keptOff > 0) {
    const causes = Object.entries(byReason)
      .sort(([a, x], [b, y]) => y - x || a.localeCompare(b))
      .map(([reason, count]) => `${count} ${KEPT_OFF_CAUSES[reason] || reason}`)
      .join(", ");
    panel.appendChild(el("div", {
      class: "child-dispatch-row waiting-idle",
      text: `idle: ${keptOff} backlog task(s) kept off this host for ${pass.consecutive_idle_passes} consecutive passes (${causes})`,
    }));
  }
  return panel;
}

// A drain still live whose last admission pass failed: a local drain's pass
// deferred on a busy lock (retried next pass), or a pull drain's failed pass.
// A failed run reports the same error in its failure box instead, and a
// cancelled or finished one has no next pass.
// Mirrors the `Admission pass deferred:` / `Pull pass warning:` line of
// `orbit run show`.
function buildPassWarning(run) {
  const pass = run.drain_last_pass;
  if (!pass || !pass.last_pass_error || !LIVE_RUN_STATES.has(run.state)) return null;
  const pullDrain = run.job_id === "workspace_pull_pipeline";
  const failures = pass.consecutive_pass_failures || 0;
  const what = pullDrain ? "Pull pass warning: " : "Admission pass deferred: ";
  const count = pullDrain
    ? `${failures} consecutive failed ${failures === 1 ? "pass" : "passes"}`
    : `${failures} consecutive deferred ${failures === 1 ? "pass" : "passes"}; the next pass retries`;
  const panel = el("div", { class: "child-dispatch-panel pass-warning" });
  panel.appendChild(el("div", { class: "child-dispatch-notice" }, [
    el("strong", { text: what }),
    el("span", { text: `${count} (last pass ${formatDateTime(pass.recorded_at)})` }),
  ]));
  const message = el("pre", { class: "run-failure-message mono" });
  appendLinkified(message, pass.last_pass_error, run.workspace_id || getWorkspace());
  panel.appendChild(message);
  return panel;
}

// A live local drain whose latest pass found no task pilot enabled on this
// machine: its tasks that need an assessment wait for one that never comes.
// The sentence names the workspace, the machine and the fix.
function buildPilotWarning(run) {
  const warning = run.drain_last_pass?.task_pilot_warning;
  if (typeof warning !== "string" || !warning || !LIVE_RUN_STATES.has(run.state)) return null;
  const panel = el("div", { class: "child-dispatch-panel pilot-warning" });
  panel.setAttribute("role", "status");
  panel.appendChild(el("div", { class: "child-dispatch-notice" }, [
    el("strong", { text: "Warning: " }),
    el("span", { text: warning }),
  ]));
  return panel;
}

const FAILED_RUN_STATES = new Set(["failed", "timeout", "interrupted"]);
const FAILED_STEP_STATES = new Set(["error", "failed", "timeout", "interrupted"]);
// Task ids are a 2–5 letter prefix plus digits, outside the ADR artifact
// namespace. Anything else that looks similar has no task to open.
const NON_TASK_PREFIX = new Set(["ADR"]);
const FAILURE_ID = /\bjrun-[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*\b|\b[A-Z]{2,5}-\d+\b/g;

function navigableTaskId(token) {
  const match = /^([A-Z]{2,5})-(\d+)$/.exec(token);
  return Boolean(match) && !NON_TASK_PREFIX.has(match[1]);
}

function failureRunLink(runId, workspaceId) {
  const link = el("a", {
    class: "failure-id-link",
    text: runId,
    title: `Open ${runId}`,
  });
  bindRunLink(link, runId, { workspace: workspaceId || getWorkspace() });
  return link;
}

function failureTaskLink(taskId, workspaceId) {
  const link = el("a", { class: "failure-id-link", text: taskId, title: `Open ${taskId}` });
  bindTaskLink(link, taskId, { workspace: workspaceId || getWorkspace() });
  return link;
}

// Run and task ids become links. A token with no run or task target (an ADR
// id, a lowercase task lookalike) stays plain text. Strings are text nodes,
// never HTML.
function linkifyFailureText(text, workspaceId) {
  const source = text == null ? "" : String(text);
  const nodes = [];
  const pattern = new RegExp(FAILURE_ID.source, "g");
  let cursor = 0;
  for (const match of source.matchAll(pattern)) {
    const token = match[0];
    const start = match.index;
    if (start > cursor) nodes.push(source.slice(cursor, start));
    if (token.startsWith("jrun-")) nodes.push(failureRunLink(token, workspaceId));
    else if (navigableTaskId(token)) nodes.push(failureTaskLink(token, workspaceId));
    else nodes.push(token);
    cursor = start + token.length;
  }
  if (cursor < source.length) nodes.push(source.slice(cursor));
  if (nodes.length === 0) nodes.push("");
  return nodes;
}

function appendLinkified(parent, text, workspaceId) {
  for (const node of linkifyFailureText(text, workspaceId)) parent.append(node);
}

function buildFailureRoot(root, workspaceId) {
  if (!root || typeof root.run_id !== "string" || root.run_id === "") return null;
  const line = el("p", { class: "run-failure-root" });
  line.append(el("strong", { text: "Root cause: " }));
  line.append(failureRunLink(root.run_id, workspaceId));
  if (root.state) line.append(` ${root.state}`);
  if (root.step) line.append(` at ${root.step}`);
  if (root.message) {
    line.append(" - ");
    appendLinkified(line, root.message, workspaceId);
  }
  return line;
}

// A failed run leads with why: the step it stopped at and the error it
// recorded, above the metadata, so nobody has to open Errors or expand every
// step to find the one line that matters. The run-level message wins; a
// failed step's own message stands in when the run carries none.
function buildRunFailure(run, steps) {
  if (!FAILED_RUN_STATES.has(run.state)) return null;
  const step = steps.slice().reverse().find((candidate) => FAILED_STEP_STATES.has(candidate.state)) || null;
  const pass = run.drain_last_pass || {};
  const code = run.error_code || (step && step.error_code) || pass.last_pass_error_code;
  const message = run.error_message || (step && step.error_message) || pass.last_pass_error || "";
  const where = step
    ? `at step ${Number(step.step_index) + 1} of ${steps.length} · ${step.target_id || step.target_type || "step"}`
    : "";
  const verb = run.state === "timeout" ? "Timed out" : run.state === "interrupted" ? "Interrupted" : "Failed";
  const head = el("div", { class: "run-failure-head" }, [
    el("strong", { text: verb }),
    where ? el("span", { class: "run-failure-where", text: ` ${where}` }) : null,
    code ? el("span", { class: "run-failure-code mono", text: code }) : null,
  ]);
  const box = el("section", { class: "run-failure" }, [head]);
  box.setAttribute("aria-label", "Why this run failed");
  const workspaceId = run.workspace_id || getWorkspace();
  if (message) {
    const pre = el("div", { class: "run-failure-message" });
    appendLinkified(pre, message, workspaceId);
    box.appendChild(pre);
  }
  const diagnostic = run.error_diagnostic || (step && step.error_diagnostic);
  if (diagnostic) {
    const raw = el("details", { class: "run-failure-diagnostic" }, [
      el("summary", { text: "Diagnostic", "aria-description": "Show the structured failure details" }),
      el("pre", { class: "mono", text: JSON.stringify(diagnostic, null, 2) }),
    ]);
    box.appendChild(raw);
  }
  const root = buildFailureRoot(run.failure_root, workspaceId);
  if (root) box.appendChild(root);
  if (code === "protocol_skew") box.appendChild(el("p", { text: "Deploy matching Orbit builds on the owner and follower, restart their long-lived processes, then start a new pull drain." }));
  return box;
}

// A cancelled run says who cancelled it, when, and why. The reason is the
// recorded text, or the explicit phrase when the cancel record has none.
function buildRunCancellation(run) {
  if (run.state !== "cancelled") return null;
  const record = run.cancellation || {};
  const actor = typeof record.actor === "string" ? record.actor.trim() : "";
  const at = record.at || "";
  const reason = typeof record.reason === "string" && record.reason.trim() ? record.reason : "no reason recorded";
  const head = el("div", { class: "run-failure-head" }, [
    el("strong", { text: "Cancelled" }),
    actor ? el("span", { class: "run-failure-where", text: ` by ${actor}` }) : null,
    at ? el("span", { class: "run-cancelled-when", text: ` at ${formatDateTime(at)}` }) : null,
  ]);
  const box = el("section", { class: "run-failure run-cancelled" }, [head]);
  box.setAttribute("aria-label", "Why this run was cancelled");
  const workspaceId = run.workspace_id || getWorkspace();
  const reasonNode = el("p", { class: "run-cancelled-reason" });
  appendLinkified(reasonNode, reason, workspaceId);
  box.appendChild(reasonNode);
  const root = buildFailureRoot(run.failure_root, workspaceId);
  if (root) box.appendChild(root);
  return box;
}

function buildRunHold(run, steps) {
  const heldStep = steps.findLast(step => step.state === "held" && step.error_code);
  const cause = heldStep?.error_code || run.error_code;
  const guidance = cause === "forge_unavailable"
    ? "The scheduler retries the push with the reviewed candidate. If the retry window expires, resume the held run when the forge is available."
    : cause === "review_awaiting_evidence"
      ? "Record the required external evidence for this task. Its receipt queues a fresh review."
      : "";
  const message = heldStep?.error_message || run.error_message || (guidance ? "" : "No hold reason was recorded.");
  const box = el("section", { class: "run-hold" }, [
    el("strong", { text: "Delivery held" }),
    message ? el("pre", { class: "run-hold-message mono", text: message }) : null,
    guidance ? el("p", { text: guidance }) : null,
  ]);
  box.setAttribute("aria-label", "Why this run is held");
  return box;
}

/// Normalize the run's stored `executed_on` into the shape the shared
/// provenance renderer reads. An absent field is explicitly unknown.
function runExecutionLocation(run) {
  const location = run && run.executed_on;
  if (!location || !location.machine_id) return { known: false };
  return { known: true, machine_id: location.machine_id, machine_name: location.machine_name || null };
}

// Child lineage comes from the durable dispatch checkpoint; state and timing
// come from the live child run joined into the same detail response.
//
// This is the answer to "the parent has been sitting on a dispatch step for an
// hour — did it actually submit anything?", so it is rendered from the moment
// the child is submitted rather than only once the parent's wait returns, and
// it stays visible after the parent terminalizes.
function buildChildDispatches(run) {
  const dispatches = Array.isArray(run.child_dispatches) ? run.child_dispatches : [];
  if (dispatches.length === 0) return null;

  const outcomes = [
    ["running", "running"], ["pending", "pending"], ["retrying", "retrying"],
    ["failed", "failed"], ["timeout", "timed out"], ["interrupted", "interrupted"],
    ["held", "held"], ["success", "succeeded"], ["cancelled", "cancelled"],
    ["skipped", "skipped"], ["unknown", "unknown"],
  ];
  const stateOf = (dispatch) => outcomes.some(([state]) => state === dispatch.state) ? dispatch.state : "unknown";
  const counts = new Map(outcomes.map(([state]) => [state, 0]));
  for (const dispatch of dispatches) {
    const state = stateOf(dispatch);
    counts.set(state, counts.get(state) + 1);
  }
  const tally = outcomes.filter(([state]) => counts.get(state) > 0)
    .map(([state, label]) => `${counts.get(state)} ${label}`).join(", ");
  const rank = (dispatch) => outcomes.findIndex(([state]) => state === stateOf(dispatch));
  const rows = [...dispatches].sort((a, b) => rank(a) - rank(b)).map((d) => {
    const state = stateOf(d);
    const parts = [`job ${d.job_name || "?"}`, `dispatch ${d.phase || "?"}`];
    if (d.parent_step_id) parts.push(`step ${d.parent_step_id}`);
    if (d.queued) parts.push("queued");
    if (d.child_status) parts.push(`checkpoint status ${d.child_status}`);
    if (d.cancellation) parts.push(`cancel ${d.cancellation.policy}/${d.cancellation.outcome}`);

    const link = el("a", {
      class: "back-action",
      text: d.child_run_id,
      title: `Open ${d.child_run_id}`,
    });
    bindRunLink(link, d.child_run_id, { workspace: run.workspace_id || getWorkspace() });

    const row = el("div", { class: "child-dispatch-row" }, [
      stateCell(state),
      link,
      runTaskLinks({ ...d, workspace_id: run.workspace_id }),
      el("span", { class: "duration", text: recordDurationText(d) }),
      el("span", { class: "child-dispatch-meta", text: parts.join(" · ") }),
    ]);
    row.dataset.state = state;
    if (d.error) {
      row.appendChild(el("span", { class: "child-dispatch-error", text: d.error }));
    }
    return row;
  });

  return el("div", { class: "child-dispatch-panel" }, [
    el("div", { class: "label", text: `child runs (${dispatches.length})` }),
    el("div", { class: "child-dispatch-summary", text: `${dispatches.length} admitted: ${tally}` }),
    ...rows,
  ]);
}

export function renderRunSteps() {
  const body = $("run-steps-body");
  if (!body) return;
  if (!activeRunDetail || activeRunDetailError) {
    if (activeRunDetailError || !activeRunId) {
      syncNodes(body, [el("div", { class: "empty-state", text: activeRunDetailError || "No run selected." })]);
    } else {
      syncNodes(body, [el("div", { class: "skeleton-state", role: "status", "aria-label": "Loading steps" }, [
        ...Array.from({ length: 3 }, () => el("div", { class: "skeleton skeleton-row", "aria-hidden": "true" })),
      ])]);
    }
    return;
  }
  const notices = activeRunLogsError ? [el("div", {
    class: "action-error",
    role: "alert",
    text: `Unable to load agent logs: ${activeRunLogsError}. Retrying automatically.`,
  })] : [];
  const steps = (activeRunDetail && activeRunDetail.steps) || [];
  if (steps.length === 0) {
    syncNodes(body, [...notices, el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: "No steps recorded for this run." }),
    ])]);
    return;
  }
  const header = el("div", { class: "step-header" }, [
    el("span", { class: "idx", text: "Step" }),
    el("span", { class: "target", text: "Target" }),
    el("span", { text: "State" }),
    el("span", { class: "duration", text: "Duration" }),
    el("span", { class: "exit", text: "Exit code" }),
  ]);
  const frag = document.createDocumentFragment();
  for (const step of steps) {
    const exit = step.exit_code;
    const exitClass = exit != null && exit !== 0 ? "exit fail" : "exit";
    const duration = recordDurationText(step);
    const row = el("div", { class: "step-row" }, [
      el("span", { class: "idx", text: `#${Number(step.step_index) + 1}` }),
      el("span", { class: "target" }, [
        el("span", { text: `${step.target_type}:${step.target_id}` }),
        ...(step.agent_executions || []).map(launch => el("small", { class: "run-agent-effort", text:
          `${launch.crew || launch.provider || "agent"} · ${launch.model || "unknown model"} · effort ${launch.reasoning_effort === null ? "provider default" : launch.reasoning_effort || "unknown"}` })),
      ]),
      el("span", {}, [stateCell(step.state)]),
      el("span", { class: "duration", text: duration }),
      el("span", { class: exitClass, text: exit == null ? "-" : String(exit), title: exit == null ? "No exit code recorded" : `Exit code ${exit}` }),
    ]);
    row.dataset.key = `step-${step.step_index}`;
    // Expansion is part of the row's identity: without it the keyed diff reuses
    // the collapsed node and drops the `expanded` class and `aria-expanded`
    // the toggle just set.
    row.dataset.hash = `${step.step_index}-${step.state}-${exit}-${duration}-${JSON.stringify(step.agent_executions)}-${expandedStepIndices.has(step.step_index)}`;
    if (expandedStepIndices.has(step.step_index)) row.classList.add("expanded");
    makeToggleRow(row, {
      expanded: expandedStepIndices.has(step.step_index),
      onToggle: () => {
        if (expandedStepIndices.has(step.step_index)) expandedStepIndices.delete(step.step_index);
        else expandedStepIndices.add(step.step_index);
        renderRunSteps();
      },
    });
    frag.appendChild(row);
    if (expandedStepIndices.has(step.step_index)) {
      frag.appendChild(buildStepDetail(step));
    }
  }
  syncNodes(body, [...notices, header, ...Array.from(frag.children)]);
}

export function renderRunKnowledge() {
  const panel = $("run-knowledge-panel");
  if (!panel) return;
  const km = activeRunDetail && activeRunDetail.run && activeRunDetail.run.knowledge_metrics;
  panel.innerHTML = "";
  panel.style.display = km == null || Object.keys(km).length === 0 ? "none" : "block";
  if (panel.style.display === "none") return;
  const header = el("div", { class: "knowledge-header section-title", text: "Knowledge pack" });
  panel.appendChild(header);
  const grid = el("div", { class: "knowledge-grid" });
  const baseline = Number(km.raw_read_token_baseline || 0);
  const packTokens = km.knowledge_pack_tokens == null ? null : Number(km.knowledge_pack_tokens);
  const totalLlm = km.total_llm_input_tokens == null ? null : Number(km.total_llm_input_tokens);
  const ratioText = baseline === 0 || packTokens == null
    ? "n/a"
    : `${((packTokens / baseline) * 100).toFixed(1)}%`;
  const addCell = (label, value, extra = "") => {
    const cell = el("div");
    cell.appendChild(el("div", { class: "label", text: label }));
    cell.appendChild(el("div", { class: `value${extra ? " " + extra : ""}`, text: value }));
    grid.appendChild(cell);
  };
  addCell("raw_read_token_baseline", String(baseline));
  addCell("knowledge_pack_tokens", packTokens == null ? "-" : String(packTokens));
  addCell("total_llm_input_tokens", totalLlm == null ? "-" : String(totalLlm));
  addCell("compression_ratio", ratioText, "ratio");
  panel.appendChild(grid);
}

/** The panel's content-box width in CSS pixels, with a floor for layouts that
 * have not measured yet (a hidden panel reports 0). */
function ganttContentWidth(panel) {
  const style = getComputedStyle(panel);
  const padding = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
  const width = Math.round(panel.clientWidth - padding);
  ganttDrawnWidth = width > 0 ? width : 0;
  return Math.max(360, width > 0 ? width : 1000);
}

function observeGanttWidth(panel) {
  if (typeof ResizeObserver === "undefined" || ganttObservedPanel === panel) return;
  if (!ganttResizeObserver) {
    ganttResizeObserver = new ResizeObserver((entries) => {
      const width = Math.round(entries[entries.length - 1].contentRect.width);
      if (width > 0 && Math.abs(width - ganttDrawnWidth) > 1) renderRunGantt();
    });
  }
  if (ganttObservedPanel) ganttResizeObserver.unobserve(ganttObservedPanel);
  ganttResizeObserver.observe(panel);
  ganttObservedPanel = panel;
}

export function renderRunGantt() {
  const panel = $("run-gantt-panel");
  if (!panel) return;
  const activeEl = typeof document !== "undefined" ? document.activeElement : null;
  const focusedStepIndex = activeEl && panel.contains(activeEl) && activeEl.classList?.contains("gantt-bar")
    ? activeEl.dataset.stepIndex
    : null;
  const detail = activeRunDetail || {};
  const run = detail.run || {};
  const steps = Array.isArray(detail.steps) ? detail.steps : [];
  if (steps.length === 0) {
    panel.style.display = "none";
    panel.innerHTML = "";
    hideGanttTooltip();
    return;
  }
  panel.style.display = "block";
  panel.innerHTML = "";
  panel.appendChild(el("div", { class: "gantt-header section-title", text: "Step timeline" }));

  const startMs = run.started_at ? new Date(run.started_at).getTime() : null;
  let endMs = run.finished_at ? new Date(run.finished_at).getTime() : null;
  // Walk steps for tighter bounds when run-level timestamps are missing.
  let derivedStart = startMs;
  let derivedEnd = endMs;
  for (const s of steps) {
    if (s.started_at) {
      const t = new Date(s.started_at).getTime();
      if (derivedStart == null || t < derivedStart) derivedStart = t;
    }
    if (s.finished_at) {
      const t = new Date(s.finished_at).getTime();
      if (derivedEnd == null || t > derivedEnd) derivedEnd = t;
    }
  }
  // A live run's timeline runs to now even after a step has finished, so the
  // active step's bar keeps growing. Terminal runs keep their recorded bounds
  // and fall back to now only when no finish timestamp exists at all.
  const now = Date.now();
  if (derivedEnd == null || (LIVE_RUN_STATES.has(run.state) && derivedEnd < now)) derivedEnd = now;
  if (derivedStart == null) derivedStart = derivedEnd - 1000;
  if (derivedEnd <= derivedStart) derivedEnd = derivedStart + 1000;

  const PAD_LEFT = 230;  // step-name gutter
  const PAD_RIGHT = 12;
  const PAD_TOP = 18;
  const ROW_H = 22;
  const BAR_H = 14;
  // One viewBox unit per CSS pixel, so labels keep their font metrics at any
  // panel width. A stretched fixed-width viewBox distorted the text.
  const W_TOTAL = ganttContentWidth(panel);
  observeGanttWidth(panel);
  const innerW = W_TOTAL - PAD_LEFT - PAD_RIGHT;
  const totalH = PAD_TOP + steps.length * ROW_H + 18;
  const span = derivedEnd - derivedStart;
  const xOf = (ms) => PAD_LEFT + ((ms - derivedStart) / span) * innerW;

  const svgNS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(svgNS, "svg");
  svg.setAttribute("class", "gantt-svg");
  svg.setAttribute("viewBox", `0 0 ${W_TOTAL} ${totalH}`);
  svg.style.height = `${totalH}px`;

  // Lane backgrounds + step-index labels.
  steps.forEach((step, i) => {
    const y = PAD_TOP + i * ROW_H;
    const bg = document.createElementNS(svgNS, "rect");
    bg.setAttribute("class", `gantt-lane-bg${i % 2 === 0 ? "" : " alt"}`);
    bg.setAttribute("x", String(0));
    bg.setAttribute("y", String(y));
    bg.setAttribute("width", String(W_TOTAL));
    bg.setAttribute("height", String(ROW_H));
    svg.appendChild(bg);
    const label = document.createElementNS(svgNS, "text");
    label.setAttribute("class", "gantt-lane-label");
    label.setAttribute("x", String(8));
    label.setAttribute("y", String(y + ROW_H / 2 + 3));
    const name = ganttStepName(step);
    label.textContent = name.length > 34 ? `${name.slice(0, 33)}…` : name;
    svg.appendChild(label);
  });

  // Axis: start and end labels.
  const axisY = PAD_TOP + steps.length * ROW_H + 6;
  const axisLine = document.createElementNS(svgNS, "line");
  axisLine.setAttribute("class", "gantt-axis-line");
  axisLine.setAttribute("x1", String(PAD_LEFT));
  axisLine.setAttribute("y1", String(axisY));
  axisLine.setAttribute("x2", String(W_TOTAL - PAD_RIGHT));
  axisLine.setAttribute("y2", String(axisY));
  svg.appendChild(axisLine);
  const axisStart = document.createElementNS(svgNS, "text");
  axisStart.setAttribute("class", "gantt-axis-label");
  axisStart.setAttribute("x", String(PAD_LEFT));
  axisStart.setAttribute("y", String(axisY + 12));
  axisStart.textContent = formatClock(derivedStart, { zone: false });
  svg.appendChild(axisStart);
  const axisEnd = document.createElementNS(svgNS, "text");
  axisEnd.setAttribute("class", "gantt-axis-label");
  axisEnd.setAttribute("x", String(W_TOTAL - PAD_RIGHT));
  axisEnd.setAttribute("y", String(axisY + 12));
  axisEnd.setAttribute("text-anchor", "end");
  axisEnd.textContent = formatClock(derivedEnd);
  svg.appendChild(axisEnd);

  // Bars per step.
  let refocusBar = null;
  steps.forEach((step, i) => {
    const sStart = step.started_at ? new Date(step.started_at).getTime() : derivedStart;
    const sEnd = step.finished_at ? new Date(step.finished_at).getTime() : derivedEnd;
    const x1 = xOf(sStart);
    const x2 = xOf(sEnd);
    const w = Math.max(2, x2 - x1);
    const y = PAD_TOP + i * ROW_H + (ROW_H - BAR_H) / 2;
    const bar = document.createElementNS(svgNS, "rect");
    bar.setAttribute("class", "gantt-bar");
    bar.dataset.stepIndex = String(step.step_index);
    if (focusedStepIndex != null && bar.dataset.stepIndex === focusedStepIndex) refocusBar = bar;
    bar.setAttribute("x", String(x1));
    bar.setAttribute("y", String(y));
    bar.setAttribute("width", String(w));
    bar.setAttribute("height", String(BAR_H));
    bar.setAttribute("data-state", step.state);
    bar.setAttribute("fill", "var(--dot)");
    bar.addEventListener("mousemove", (e) => showGanttTooltip(e, step));
    bar.addEventListener("mouseleave", hideGanttTooltip);
    // A bar is a control: reachable by keyboard, named, and showing the same
    // tooltip on focus as on hover (STD-07 §R34).
    bar.setAttribute("tabindex", "0");
    bar.setAttribute("role", "button");
    bar.setAttribute("aria-label", `${ganttStepName(step)}: ${ganttTooltipLines(step).join(", ")}. Open in Steps`);
    bar.addEventListener("focus", () => {
      const rect = bar.getBoundingClientRect();
      showGanttTooltip({ clientX: rect.left, clientY: rect.bottom }, step);
    });
    bar.addEventListener("blur", hideGanttTooltip);
    bar.addEventListener("keydown", (e) => {
      if (e.key !== "Enter" && e.key !== " ") return;
      e.preventDefault();
      bar.dispatchEvent(new MouseEvent("click"));
    });
    bar.addEventListener("click", () => {
      // Reuse the per-step expand/collapse panel from the Steps sub-tab.
      if (expandedStepIndices.has(step.step_index)) {
        expandedStepIndices.delete(step.step_index);
      } else {
        expandedStepIndices.add(step.step_index);
      }
      setRunDetailSubtab("steps");
      // Events to Steps is one run's views, as with the Steps button: rewrite
      // the run's entry so Back still returns to the Jobs or task view that
      // opened the run. renderRunSteps below paints the change, so no refetch.
      if (activeRunId) setActiveTab(`runs/${encodeURIComponent(activeRunId)}`, { refresh: false, replace: true });
      renderRunSteps();
      const target = document.querySelector(`[data-key="step-${step.step_index}"]`);
      if (target && target.scrollIntoView) {
        target.scrollIntoView({ block: "nearest", behavior: "smooth" });
      }
    });
    svg.appendChild(bar);
  });

  // Retry markers from StepRetry events. step_id is the activity name (or
  // step.id); the step file stores it as target_id. A target can run in more
  // than one lane, so a marker goes on the lane whose span holds its time,
  // else that target's last lane. Lanes are positions in `steps`, not
  // step indices.
  const lanesByStepId = new Map();
  steps.forEach((s, lane) => {
    if (s.target_id == null) return;
    const key = String(s.target_id);
    if (!lanesByStepId.has(key)) lanesByStepId.set(key, []);
    lanesByStepId.get(key).push(lane);
  });
  for (const ev of activeRunRetries) {
    if (ev.body_kind !== "step_retry") continue;
    const lanes = lanesByStepId.get(ev.step_id);
    if (!lanes) continue;
    const tsMs = ev.ts ? new Date(ev.ts).getTime() : null;
    if (!tsMs || isNaN(tsMs)) continue;
    const index = lanes.find((lane) => {
      const s = steps[lane];
      const from = s.started_at ? new Date(s.started_at).getTime() : derivedStart;
      const to = s.finished_at ? new Date(s.finished_at).getTime() : derivedEnd;
      return tsMs >= from && tsMs <= to;
    }) ?? lanes[lanes.length - 1];
    const cx = xOf(Math.max(derivedStart, Math.min(derivedEnd, tsMs)));
    const cy = PAD_TOP + index * ROW_H + ROW_H / 2;
    const marker = document.createElementNS(svgNS, "circle");
    marker.setAttribute("class", "gantt-retry-marker");
    marker.setAttribute("cx", String(cx));
    marker.setAttribute("cy", String(cy));
    marker.setAttribute("r", "3.5");
    const title = document.createElementNS(svgNS, "title");
    title.textContent = `retry attempt=${ev.attempt} backoff=${ev.next_backoff_ms}ms`;
    marker.appendChild(title);
    svg.appendChild(marker);
  }

  panel.appendChild(svg);
  const legend = el("div", { class: "gantt-legend" });
  legend.setAttribute("aria-label", "Timeline legend");
  for (const state of [...new Set(steps.map(step => step.state))]) {
    legend.appendChild(stateCell(state));
  }
  if (activeRunRetries.some(event => event.body_kind === "step_retry")) {
    legend.appendChild(el("span", { class: "gantt-retry-key", text: "● Retry" }));
  }
  panel.appendChild(legend);
  const retryNotice = activeRunRetriesError
    ? `Retry markers unavailable: ${activeRunRetriesError}. Retrying automatically.`
    : activeRunRetriesTruncated
      ? `Showing the first ${RUN_RETRIES_LIMIT} retries; later retry markers are omitted.`
      : !activeRunRetriesLoaded ? "Loading retry markers…" : null;
  if (retryNotice) panel.appendChild(el("div", {
    class: "gantt-retry-status muted", role: "status", text: retryNotice,
  }));
  if (refocusBar && typeof refocusBar.focus === "function") {
    refocusBar.focus({ preventScroll: true });
  } else if (focusedStepIndex != null) {
    hideGanttTooltip();
  }
}

function ganttStepName(step) {
  return String(step.target_id || `#${Number(step.step_index) + 1}`);
}

function ganttTooltipLines(step) {
  return [
    `step: ${Number(step.step_index) + 1}`,
    `state: ${step.state}`,
    `exit_code: ${step.exit_code == null ? "-" : step.exit_code}`,
    `duration_ms: ${step.duration_ms == null ? "-" : step.duration_ms}`,
  ];
}

function showGanttTooltip(e, step) {
  const tip = $("gantt-tooltip");
  if (!tip) return;
  tip.textContent = ganttTooltipLines(step).join("\n");
  tip.style.display = "block";
  tip.setAttribute("aria-hidden", "false");
  // Position relative to viewport; clamp to keep the tooltip on-screen.
  const x = Math.min(window.innerWidth - 220, e.clientX + 12);
  const y = Math.min(window.innerHeight - 80, e.clientY + 12);
  tip.style.left = `${x}px`;
  tip.style.top = `${y}px`;
}

function hideGanttTooltip() {
  const tip = $("gantt-tooltip");
  if (!tip) return;
  tip.style.display = "none";
  tip.setAttribute("aria-hidden", "true");
}

function logsForStep(step) {
  const stepId = step.target_id == null ? null : String(step.target_id);
  return (activeRunLogs || []).filter((record) => {
    if (record.step_index != null) return Number(record.step_index) === Number(step.step_index);
    return stepId != null && record.step_id === stepId;
  });
}

function buildLogBlock(record, stream) {
  const isErr = stream === "stderr";
  const preview = record[`${stream}_preview`] || "";
  if (!preview) return null;
  const block = el("div", { class: `step-log-block ${isErr ? "stderr" : "stdout"}` });
  const meta = [
    record.provider || "cli",
    record.exit_code == null ? "exit -" : `exit ${record.exit_code}`,
    record.timed_out ? "timeout" : null,
    record[`${stream}_truncated`] ? "truncated" : null,
  ].filter(Boolean).join(" · ");
  const toggle = el("button", { class: "back-action log-wrap-toggle", text: "Wrap lines", "aria-description": "Toggle line wrapping" });
  toggle.setAttribute("aria-pressed", "true");
  block.appendChild(el("div", { class: "step-log-head" }, [
    el("span", { class: "label", text: stream }),
    el("span", { class: "meta", text: meta }),
    toggle,
  ]));
  const pre = el("pre", { class: "wrap" });
  toggle.addEventListener("click", () => {
    const wrapped = pre.classList.toggle("wrap");
    toggle.setAttribute("aria-pressed", String(wrapped));
  });
  const formatted = isErr ? preview : preview.split("\n").map(line => {
    // Logs may mix JSON frames, plain text and a truncated final frame.
    // Preserve unrecognized lines and render every value as text, never HTML.
    try {
      const value = JSON.parse(line);
      return value && typeof value === "object" ? JSON.stringify(value, null, 2) : line;
    } catch (_) {
      return line;
    }
  }).join("\n");
  for (const line of formatted.split("\n")) {
    const row = el("span", {
      class: isErr && /\bERROR\s+[^:]+:/.test(line) ? "step-log-line error-line" : "step-log-line",
      text: line || " ",
    });
    pre.appendChild(row);
  }
  block.appendChild(pre);
  return block;
}

function knowledgeMetricsForStep(step) {
  if (!step || step.step_index !== 0) return null;
  const metrics = activeRunDetail && activeRunDetail.run && activeRunDetail.run.knowledge_metrics;
  return metrics || null;
}

// Log blocks and step 0's knowledge metrics are not fields of `step`.
// Keyed reconciliation retains the previous detail node while this hash
// matches, so a late /logs payload never paints unless those inputs are in it.
function stepDetailHash(step, logs) {
  return JSON.stringify({
    step,
    logs,
    logsLoaded: activeRunLogsLoaded,
    logsError: activeRunLogsError,
    knowledge: knowledgeMetricsForStep(step),
  });
}

function buildStepDetail(step) {
  const logs = logsForStep(step);
  const wrap = el("div", { class: "step-detail" });
  wrap.dataset.key = `step-detail-${step.step_index}`;
  wrap.dataset.hash = stepDetailHash(step, logs);
  wrap.addEventListener("click", (e) => e.stopPropagation());

  const addBlock = (label, raw) => {
    const v = raw == null ? "" : (typeof raw === "string" ? raw : JSON.stringify(raw, null, 2));
    if (!v) return;
    const block = el("div", { class: "audit-detail-block" });
    block.appendChild(el("div", { class: "label", text: label }));
    block.appendChild(el("pre", { text: v }));
    wrap.appendChild(block);
  };

  if (step.error_message) addBlock("error", `${step.error_code || ""} ${step.error_message}`);
  addBlock("agent_response", step.agent_response_json);
  const blocks = logs.flatMap(record => [buildLogBlock(record, "stdout"), buildLogBlock(record, "stderr")]).filter(Boolean);
  if (blocks.length > 0) {
    const section = el("div", { class: "step-log-section" });
    section.appendChild(el("div", { class: "label", text: "agent logs" }));
    for (const block of blocks) section.appendChild(block);
    wrap.appendChild(section);
  } else if (activeRunLogsError) {
    wrap.appendChild(el("div", { class: "step-logs-empty", text: "Logs unavailable; retrying automatically." }));
  } else if (!activeRunLogsLoaded) {
    wrap.appendChild(el("div", { class: "step-logs-empty", role: "status", text: "Loading logs…" }));
  } else {
    wrap.appendChild(el("div", { class: "step-logs-empty", text: "No logs recorded for this step" }));
  }
  const km = knowledgeMetricsForStep(step);
  if (km) addBlock("knowledge_metrics (run)", km);
  return wrap;
}

// `event_type` is the dotted spelling of `body_kind`, so it gets no column.
const RUN_EVENT_COLUMNS = [
  { key: "ts", label: "time" },
  { key: "body_kind", label: "kind" },
  { key: "agent_identity", label: "agent" },
  { key: "summary", label: "detail" },
];
const ACTIVITY_SAMPLE_KIND = "cli_invocation_activity";

// The supervisor samples a running agent every interval its output grows, and
// each sample repeats the newest assistant message. Fold each consecutive run
// of samples from one identified invocation that carry one message into a row.
// A sample whose output tail held no message keeps that invocation's previous
// one. Without a parent identity, legacy samples remain separate rows.
function groupRunEvents(events) {
  const groups = [];
  for (const ev of events) {
    const last = groups[groups.length - 1];
    const head = last?.events[0];
    if (head && ev.body_kind === ACTIVITY_SAMPLE_KIND && head.body_kind === ACTIVITY_SAMPLE_KIND
        && ev.parent_event_id && ev.parent_event_id === head.parent_event_id
        && ev.agent_identity === head.agent_identity
        && ev.provider === head.provider
        && (ev.latest_message == null || ev.latest_message === last.message)) {
      last.events.push(ev);
    } else {
      groups.push({ events: [ev], message: ev.latest_message, truncated: ev.latest_message_truncated });
    }
  }
  return groups;
}

function eventTime(ts, previousDay) {
  const date = new Date(ts);
  const day = Number.isFinite(date.getTime()) ? formatDate(ts) : null;
  const clock = formatClock(ts);
  return { day, text: day && day !== previousDay ? `${day} ${clock}` : (clock || "-") };
}

// A one-line preview that opens to every field on its own line.
function buildEventDetail(key, fields) {
  const td = el("td", { class: "stderr run-event-detail" });
  if (fields.length === 0) {
    td.textContent = "-";
    return td;
  }
  const details = el("details");
  details.open = expandedRunEvents.has(key);
  details.addEventListener("toggle", () => {
    if (details.open) expandedRunEvents.add(key);
    else expandedRunEvents.delete(key);
  });
  details.appendChild(el("summary", { text: fields.join(" ") }));
  details.appendChild(el("pre", { class: "run-event-fields", text: fields.join("\n") }));
  td.appendChild(details);
  return td;
}

export function renderRunEvents() {
  const body = $("run-events-body");
  if (!body) return;
  if (activeRunEventsError) {
    syncNodes(body, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "!" }),
      el("div", { class: "text", text: activeRunEventsError }),
      el("div", { class: "text", text: "Retrying automatically." }),
    ])]);
    return;
  }
  const events = activeRunEvents || [];
  if (events.length === 0) {
    syncNodes(body, [el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", role: "status", text: activeRunEventsLoading ? "Loading events…" : `Showing 0 of ${activeRunEventsTotal} events.` }),
    ])]);
    return;
  }
  const start = Math.max(0, activeRunEventsTotal - activeRunEventsOffset - events.length) + 1;
  const end = Math.max(0, activeRunEventsTotal - activeRunEventsOffset);
  const controls = el("div", { class: "run-detail-actions run-events-pagination" }, [
    el("span", { role: "status", text: `Showing events ${start}–${end} of ${activeRunEventsTotal}` }),
  ]);
  for (const [label, offset, disabled] of [
    ["Load earlier", activeRunEventsOffset + events.length, start <= 1],
    ["Newest events", 0, activeRunEventsOffset === 0],
  ]) {
    const button = el("button", { class: "back-action", text: label });
    button.disabled = disabled || activeRunEventsLoading;
    button.addEventListener("click", () => {
      _runDetailCtx?.fetchAndRenderRunEvents(offset).catch(() => {});
    });
    controls.appendChild(button);
  }
  let table = body.querySelector("table.scoreboard-table");
  let tbody;
  if (!table) {
    table = el("table", { class: "scoreboard-table" });
    const thead = el("thead");
    const headRow = el("tr");
    for (const col of RUN_EVENT_COLUMNS) {
      headRow.appendChild(el("th", { text: col.label }));
    }
    thead.appendChild(headRow);
    table.appendChild(thead);
    tbody = el("tbody");
    table.appendChild(tbody);
  } else {
    tbody = table.querySelector("tbody");
  }
  syncNodes(body, [controls, table]);
  const rows = [];
  let previousDay = null;
  groupRunEvents(events).forEach((group, i) => {
    const first = group.events[0];
    const last = group.events[group.events.length - 1];
    const start = eventTime(first.ts, previousDay);
    let time = start.text;
    previousDay = start.day;
    let kind = first.body_kind || "-";
    let title = first.ts || "";
    let fields = eventFields(last);
    if (first.body_kind === ACTIVITY_SAMPLE_KIND) {
      // The message leads: it is what the row is read for.
      fields = fields.filter(field => !field.startsWith("latest_message"));
      if (group.truncated) fields.unshift("latest_message_truncated=true");
      if (group.message != null) fields.unshift(`latest_message=${group.message}`);
    }
    if (group.events.length > 1) {
      const end = eventTime(last.ts, previousDay);
      previousDay = end.day;
      time = `${time} – ${end.text}`;
      title = `${first.ts} – ${last.ts}`;
      kind = `${kind} ×${group.events.length}`;
      const bytes = fields.findIndex(field => field.startsWith("observed_bytes="));
      if (bytes >= 0) fields[bytes] = `observed_bytes=${first.observed_bytes}→${last.observed_bytes}`;
    }
    const key = `runev-${first.event_id || i}`;
    const tr = el("tr");
    tr.appendChild(el("td", { text: time, title }));
    tr.appendChild(el("td", { text: kind }));
    tr.appendChild(el("td", { text: first.agent_identity || "-" }));
    tr.appendChild(buildEventDetail(key, fields));
    tr.dataset.key = key;
    tr.dataset.hash = `${first.event_id || i}-${last.event_id || i}-${kind}-${time}`;
    rows.push(tr);
  });
  syncNodes(tbody, rows);
}

const EVENT_DETAIL_IGNORED_KEYS = new Set([
  "schemaVersion", "event_type", "event_id", "ts", "run_id",
  "agent_identity", "parent_event_id", "workspace_path", "body_kind",
]);

function eventFields(ev) {
  const fields = [];
  for (const [k, v] of Object.entries(ev)) {
    if (EVENT_DETAIL_IGNORED_KEYS.has(k) || v == null) continue;
    fields.push(`${k}=${typeof v === "object" ? JSON.stringify(v) : v}`);
  }
  return fields;
}
