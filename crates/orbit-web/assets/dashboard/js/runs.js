// Orbit dashboard runs-domain (Recent Runs table, cancel/replay, friction badges, sort).
// Pure vanilla JS, split into ES module with no build step.
//
// Extracted from app.js (ORB-00180). Owns the runSort state, all friction-row
// classification helpers (coerce*, first*, frictionRow*, empty*, add*), merge*,
// sort*, header/cell renderers, and the table renderer.
// Also owns the action button builders and cancel/replay/resume fns (used by both the
// runs table and run-detail.js).
//
// Receives one-time context via initRuns(runsContext()) containing the
// callbacks (fetchAndRender*, navigateToRun) and getters (activeRunId, lastRuns)
// that the actions and render depend on. No direct import from app.js.

import { renderRunDetailMeta } from './run-detail.js';
import { captureWorkspaceVisit, getWorkspace, hostWriteRefusal, onWorkspaceChange, panelCanRender, describePullSettlements, makeCopyButton, el, stateCell, syncNodes, postJson, fetchJson, makeDisclosure, makeRowDisclosure, enableRovingRows, fmtDuration, formatAge, formatDateTime, elapsedDurationInfo, getWindow, setWindow, persistScopeToUrl, notifyScopeChange, DASHBOARD_WINDOWS, bindRunLink, bindTaskLink } from './common.js';

const $ = (id) => document.getElementById(id);

const CANCELLABLE_RUN_STATES = new Set(["pending", "running"]);
const RESUMABLE_RUN_STATES = new Set(["failed", "interrupted", "timeout"]);
const RUN_FILTERS = new Set(["running", "all", "failed"]);
// Opening History shows what is in flight; All and Failed are the operator's choice.
const DEFAULT_RUN_FILTER = "running";
const RUN_FILTER_LABELS = [["running", "Running"], ["all", "All"], ["failed", "Failed"]];
// Running lists pending and running runs: the API's `active` state.
const IN_FLIGHT_RUN_STATES = new Set(["pending", "running"]);
// One delivered task runs these three pipelines back to back; the list folds
// them into one group per task.
const PIPELINE_GROUP_JOBS = new Set(["task_auto_pipeline", "task_gate_pipeline", "task_pr_pipeline"]);
// Worst first: a group reads as the most urgent state among its runs.
const GROUP_STATE_PRIORITY = ["failed", "timeout", "interrupted", "running", "pending"];

const RUN_SORT_DEFAULT_DIR = {
  when: "desc",
  job: "asc",
  task: "asc",
  run_id: "asc",
  duration: "desc",
  state: "asc",
};

let runSort = { key: "when", dir: "desc" };
const resumedRunIdsBySource = new Map();
// Resume requests awaiting a response, by run identity. The server refuses a
// second live resume of a lineage; this keeps the button disabled even when
// the row re-renders mid-request.
const resumeRequestsInFlight = new Set();
const cancelRequestsInFlight = new Set();
// Pipeline groups the operator has opened, by group key. Groups start folded.
const expandedRunGroups = new Set();
// Phone entries (single runs and groups) the operator has opened in place.
// Entries start closed, including under Running, and stay open through polls.
const expandedPhoneEntries = new Set();
const RUNS_PHONE_QUERY = "(max-width: 600px)";
const PHONE_SORT_OPTIONS = [
  { value: "when:desc", label: "Newest first" },
  { value: "when:asc", label: "Oldest first" },
  { value: "duration:desc", label: "Longest first" },
  { value: "duration:asc", label: "Shortest first" },
  { value: "state:asc", label: "State" },
  { value: "job:asc", label: "Job" },
  { value: "task:asc", label: "Task" },
  { value: "run_id:asc", label: "Run ID" },
];
let runsPhoneMediaBound = false;

function isPhoneRunsLayout() {
  return typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia(RUNS_PHONE_QUERY).matches;
}

function bindPhoneRunsMedia() {
  if (runsPhoneMediaBound || typeof window === "undefined" || typeof window.matchMedia !== "function") return;
  runsPhoneMediaBound = true;
  const query = window.matchMedia(RUNS_PHONE_QUERY);
  const onChange = () => renderRuns(currentRuns());
  if (typeof query.addEventListener === "function") query.addEventListener("change", onChange);
  else if (typeof query.addListener === "function") query.addListener(onChange);
}
const replayRequestsInFlight = new Set();
// The address owns these three filters: the query string names the state
// (`run_state`) and the task or job id, so a reload, a copied link, Back and
// Forward all read them from there (adoptRunFiltersFromAddress).
const initialRunFilters = runFiltersFromAddress();
let runFilter = initialRunFilters.state;
// A hand-built URL may set both. The search field edits one of them and
// clears the other; until that edit, the API applies them together.
let runTaskId = initialRunFilters.taskId;
let runJobId = initialRunFilters.jobId;
let runQueryTimer = null;

// Ids in an address are untrusted input: keep only id-shaped values.
function parseRunIdParam(value) {
  const id = String(value || "").trim();
  return /^[\w.:@/-]{1,128}$/.test(id) ? id : "";
}

function runFiltersFromAddress() {
  const params = new URLSearchParams(window.location.search);
  const state = params.get("run_state") || DEFAULT_RUN_FILTER;
  return {
    state: RUN_FILTERS.has(state) ? state : DEFAULT_RUN_FILTER,
    taskId: parseRunIdParam(params.get("task_id")),
    jobId: parseRunIdParam(params.get("job_id")),
  };
}

function applyRunFilters({ state, taskId, jobId }) {
  const changed = state !== runFilter || taskId !== runTaskId || jobId !== runJobId;
  runFilter = state;
  runTaskId = taskId;
  runJobId = jobId;
  persistRunFilters();
  if (!changed) return;
  clearRunsFetchTimer();
  const input = document.querySelector(".runs-toolbar .runs-query");
  if (input && input.value !== (runTaskId || runJobId)) input.value = runTaskId || runJobId;
  if (hasCtx("markRunsLoading")) showRunsLoading();
}

/// Take the state filter and the task or job id filter from the address, for
/// a load, Back or Forward onto Jobs › History. The chips, search field, list
/// and address then agree: a change reloads the list, and an address that
/// named something unusable is rewritten in place to what is shown.
export function adoptRunFiltersFromAddress() {
  applyRunFilters(runFiltersFromAddress());
}

// Task ids are PREFIX-digits with a 2-5 letter prefix outside the ADR artifact
// namespace. Anything else in the search field is a job id.
function isTaskId(value) {
  const match = /^([A-Z]{2,5})-(\d+)$/.exec(value);
  return Boolean(match) && match[1] !== "ADR";
}

/// Show the unfiltered Running filter and write it to the address: the retired
/// Jobs › Live links and the rail's in-flight count open History through this.
export function selectRunningRunFilter() {
  applyRunFilters({ state: DEFAULT_RUN_FILTER, taskId: "", jobId: "" });
}

// The `state` the job-runs API takes for the selected filter.
function runStateParam() {
  return runFilter === "running" ? "active" : runFilter;
}

export function runsQueryKey() {
  return `${runFilter}\n${runTaskId}\n${runJobId}\n${getWindow()}`;
}

// Query string for /api/job-runs and /api/job-runs/all. `all` omits since
// so the list is not time-bounded, matching the rail's window.
export function jobRunsQuery(limit) {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  params.set("state", runStateParam());
  if (runTaskId) params.set("task_id", runTaskId);
  if (runJobId) params.set("job_id", runJobId);
  // What is in flight now is not bounded by the history window.
  const selected = getWindow();
  if (runFilter !== "running" && selected && selected !== "all") params.set("since", selected);
  return params.toString();
}

let _runsCtx = null;

function hasCtx(key) {
  const c = _runsCtx;
  return !!(c && typeof c[key] === "function");
}

function getActiveRunId() {
  return hasCtx("getActiveRunId") ? _runsCtx.getActiveRunId() : null;
}

function doNavigateToRun(runId, workspaceId = null) {
  if (hasCtx("navigateToRun")) {
    try { _runsCtx.navigateToRun(runId, workspaceId); } catch (_) {}
  }
}

function doFetchAndRenderRuns() {
  if (hasCtx("fetchAndRenderRuns")) {
    try { return _runsCtx.fetchAndRenderRuns(); } catch (_) { return Promise.resolve(); }
  }
  return Promise.resolve();
}

function doFetchAndRenderRunDetail() {
  if (hasCtx("fetchAndRenderRunDetail")) {
    try { return _runsCtx.fetchAndRenderRunDetail(); } catch (_) { return Promise.resolve(); }
  }
  return Promise.resolve();
}

function doFetchAndRenderRunEvents() {
  if (hasCtx("fetchAndRenderRunEvents")) {
    try { return _runsCtx.fetchAndRenderRunEvents(); } catch (_) { return Promise.resolve(); }
  }
  return Promise.resolve();
}

export function initRuns(ctx) {
  _runsCtx = ctx;
}

function runIsCancellable(run) {
  return CANCELLABLE_RUN_STATES.has(run && run.state);
}

function runIsResumable(run) {
  return RESUMABLE_RUN_STATES.has(run && run.state);
}

// A row's button reads "cancel" or "Resume", which names nothing once a screen
// reader lists the controls on their own; the run (and its workspace, when the
// table spans several) makes each one distinguishable.
function runActionLabel(verb, run) {
  const workspace = run && (run.workspace_name || run.workspace_id);
  return `${verb} run ${run && run.run_id}${workspace ? ` in ${workspace}` : ""}`;
}

// A selected host that refuses forwarded writes disables every run action
// and says why, rather than letting the click fail.
function refuseOnReadOnlyHost(btn) {
  const refusal = hostWriteRefusal();
  if (!refusal) return;
  btn.disabled = true;
  btn.setAttribute("aria-description", refusal);
}

function buildCancelRunButton(run, host) {
  const btn = el("button", {
    class: "action reject run-cancel",
    text: "Cancel",
    "aria-description": `Cancel ${run.run_id}`,
  });
  btn.disabled = !runIsCancellable(run) || cancelRequestsInFlight.has(runIdentity(run));
  btn.setAttribute("aria-label", runActionLabel("Cancel", run));
  refuseOnReadOnlyHost(btn);
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    cancelRun(run, btn, host);
  });
  return btn;
}

function buildReplayRunButton(run, host) {
  const btn = el("button", {
    class: "action archive run-replay",
    text: "Replay run",
    "aria-description": `Replay ${run.run_id}`,
  });
  btn.disabled = replayRequestsInFlight.has(runIdentity(run));
  btn.setAttribute("aria-label", runActionLabel("Replay", run));
  refuseOnReadOnlyHost(btn);
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    replayRun(run, btn, host);
  });
  return btn;
}

function buildResumeRunButton(run, host) {
  const btn = el("button", {
    class: "action approve run-resume",
    text: "Resume",
    "aria-description": `Resume ${run.run_id} from its first non-successful step`,
  });
  btn.disabled = resumeRequestsInFlight.has(runIdentity(run));
  btn.setAttribute("aria-label", runActionLabel("Resume", run));
  refuseOnReadOnlyHost(btn);
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    resumeRun(run, btn, host);
  });
  return btn;
}

function runScopedPath(path, run) {
  if (!run || !run.workspace_id) return path;
  const separator = path.includes("?") ? "&" : "?";
  return `${path}${separator}workspace=${encodeURIComponent(run.workspace_id)}`;
}

function runIdentity(run) {
  return `${run && run.workspace_id ? run.workspace_id : getWorkspace() || ""}:${run && run.run_id ? run.run_id : ""}`;
}

// Jobs whose runs are drain coordinators: the local `auto` window and a
// follower's pull drain. Cancelling one ends the coordinator, not just the
// admissions, so it gets its own prompt and settlement report.
const DRAIN_JOB_IDS = new Set(["workspace_auto_pipeline", "workspace_pull_pipeline"]);

function runIsPullDrain(run) {
  return run && run.job_id === "workspace_pull_pipeline";
}

function runIsDrain(run) {
  return !!run && DRAIN_JOB_IDS.has(run.job_id);
}

// Leaf definitions only a follower's claim may run. Their run rows come from
// list endpoints that carry no claim (a per-row admission read would make every
// list an N+1), so the cancel action asks the run detail for the claim instead.
const CLAIMED_LEAF_JOB_IDS = new Set(["task_claimed_local_pipeline", "task_claimed_pr_pipeline"]);

// A claimed leaf executes another machine's task, and cancelling it fails that
// claim on the owner and blocks the owner's task. `claim` is the run detail's
// `pull_claim`; null or absent means the run executes no owner claim.
function claimedLeafSentence(claim) {
  if (!claim) return "";
  const task = claim.task_id ? ` (task ${claim.task_id})` : "";
  const owner = claim.owner ? ` on ${claim.owner}` : " on the owner machine";
  return `This run executes a claimed task${task} for its owner. Cancelling it fails that claim${owner} and the owner's task is blocked.`;
}

// The claim to warn about: the row's own when the payload carried one (run
// detail), else one detail read for a claimed-leaf row of a list. A failed read
// shows no warning rather than blocking the cancel, like `orbit run show`.
async function resolvePullClaim(run) {
  if (run.pull_claim !== undefined) return run.pull_claim;
  if (!CLAIMED_LEAF_JOB_IDS.has(run.job_id)) return null;
  try {
    const detail = await fetchJson(runScopedPath(`/api/runs/${encodeURIComponent(run.run_id)}`, run));
    return (detail && detail.pull_claim) || null;
  } catch (e) {
    console.error(e);
    return null;
  }
}

function cancelPromptText(run) {
  const runId = run.run_id;
  if (!runIsDrain(run)) {
    const claimed = claimedLeafSentence(run.pull_claim);
    if (!claimed) return `Cancel ${runId}? Add a reason (optional):`;
    return [`Cancel ${runId}?`, claimed, "Add a reason (optional):"].join("\n\n");
  }
  const consequence = runIsPullDrain(run)
    ? "Cancelling stops new requests now and returns claims it has not launched to the owner's backlog. Leaves already running finish and deliver their result; the drain ends once they have. You choose next whether to stop them instead."
    : "Cancelling ends the drain coordinator now instead of letting admitted work wind down. Task runs it started keep going unless you choose next to stop them too.";
  return [
    `Cancel drain ${runId}?`,
    consequence,
    "To only stop taking new work, press Stop on the Auto-drain card (Tasks tab) instead — nothing is wasted.",
    "Enter a reason (optional) and press OK to cancel the drain, or press Cancel to leave it running:",
  ].join("\n\n");
}

// A drain's cancel can also stop the work already in flight (`force`): a pull
// drain's running leaves, whose claims go back to the owner's backlog, or a
// local drain's task runs. Asked only for a drain; OK forces.
function confirmForceText(run) {
  if (runIsPullDrain(run)) {
    return [
      `Also stop the leaves ${run.run_id} has running?`,
      "OK stops them now and returns their tasks to the owner's backlog with a comment naming this drain.",
      "Cancel lets them finish and deliver first; the drain shows as cancelling until then.",
    ].join("\n\n");
  }
  return [
    `Also cancel the task runs ${run.run_id} started?`,
    "OK cancels them now. Cancel leaves them running to finish on their own.",
  ].join("\n\n");
}

// The latest failed action on the runs table. The table is re-synced from
// keyed nodes on every poll, and a node appended to it without a key is
// dropped by the next one, so an error written straight into the host would
// vanish within seconds, usually before it was read. It is held here and
// rendered with the rows until dismissed or the next action starts. Run detail
// supplies a stable feedback host separate from its rebuilt header.
let runActionError = null;
const RUN_ACTION_ERROR_KEY = "run-action-error";

function runActionErrorNode(build, dismiss) {
  const node = build();
  node.setAttribute("role", "alert");
  node.dataset.key = RUN_ACTION_ERROR_KEY;
  if (dismiss) {
    const button = el("button", { class: "action", text: "dismiss", "aria-description": "Dismiss this error" });
    button.addEventListener("click", (e) => {
      e.stopPropagation();
      dismiss();
    });
    node.appendChild(button);
  }
  return node;
}

function currentRuns() {
  return hasCtx("getLastRuns") ? _runsCtx.getLastRuns() : [];
}

function showRunActionError(host, text, build = () => el("div", { class: "action-error", text })) {
  if (host && host.id === "runs-body") {
    runActionError = { hash: text, build };
    renderRuns(currentRuns());
    return;
  }
  if (host) {
    const node = runActionErrorNode(build, () => node.remove());
    host.appendChild(node);
  }
}

function clearRunActionError(host) {
  runActionError = null;
  if (!host) return;
  for (const node of Array.from(host.children || [])) {
    if (node.dataset && node.dataset.key === RUN_ACTION_ERROR_KEY) node.remove();
  }
}

// The latest cancel's settlement report, kept across re-renders of the runs
// table so the poll that follows a cancel does not wipe it before it is read.
let cancelNotice = null;
onWorkspaceChange(() => {
  runActionError = null;
  cancelNotice = null;
  cancelRequestsInFlight.clear();
  replayRequestsInFlight.clear();
  resumeRequestsInFlight.clear();
  resumedRunIdsBySource.clear();
});

function cancelNoticeFor(run, result) {
  const settlements = describePullSettlements(result && result.pull_settlements);
  const waiting = Array.isArray(result && result.waiting_leaves) ? result.waiting_leaves.length : 0;
  const forced = Array.isArray(result && result.forced_runs) ? result.forced_runs.length : 0;
  const unstopped = Array.isArray(result && result.unstopped_leaves) ? result.unstopped_leaves.length : 0;
  const children = Array.isArray(result && result.unstopped_children) ? result.unstopped_children : [];
  const cancelling = result && result.outcome === "cancelling";
  if (!settlements.text && !cancelling && forced === 0 && unstopped === 0 && children.length === 0) return null;
  const notStopped = (unstopped > 0
    ? ` Could not confirm ${unstopped} leaves stopped; their claims stay with the owner.`
    : "") + (children.length > 0
      ? ` Could not confirm detached children stopped: ${children.map((child) => `${child.child_run_id}: ${child.reason}`).join("; ")}.`
      : "");
  const head = cancelling
    ? `${run.run_id} cancelling: waiting for ${waiting} leaves.`
    : `${run.run_id} cancelled.${forced > 0 ? ` Stopped ${forced} running.` : ""}${notStopped}`;
  return {
    key: runIdentity(run),
    text: settlements.text ? `${head} Settlements: ${settlements.text}.` : head,
    attention: settlements.attention || unstopped > 0 || children.length > 0,
  };
}

function buildCancelNotice(notice, onDismiss) {
  const dismiss = el("button", { class: "action", text: "dismiss", "aria-description": "Dismiss this settlement report" });
  dismiss.addEventListener("click", (e) => {
    e.stopPropagation();
    onDismiss();
  });
  const node = el("div", { class: `operation-feedback run-cancel-notice ${notice.attention ? "error" : "success"}` }, [
    el("span", { text: notice.text }),
    dismiss,
  ]);
  node.setAttribute("role", "status");
  node.dataset.key = "run-cancel-notice";
  node.dataset.hash = `${notice.key}-${notice.text}`;
  return node;
}

async function cancelRun(run, btn, host) {
  if (!run || !run.run_id) return;
  const key = runIdentity(run);
  if (cancelRequestsInFlight.has(key)) return;
  const visit = captureWorkspaceVisit();
  cancelRequestsInFlight.add(key);
  try {
    await cancelRunInVisit(run, btn, host, visit);
  } finally {
    if (visit.isCurrent()) {
      cancelRequestsInFlight.delete(key);
      renderRuns(currentRuns());
      if (getActiveRunId() === run.run_id) renderRunDetailMeta();
    }
  }
}

async function cancelRunInVisit(run, btn, host, visit) {
  const runId = run && run.run_id;
  if (!runId) return;
  const requestPath = visit.path(runScopedPath(`/api/runs/${encodeURIComponent(runId)}/cancel`, run));
  const old = btn.textContent;
  btn.disabled = true;
  const pullClaim = await resolvePullClaim(run);
  if (!visit.isCurrent()) return;
  btn.disabled = !runIsCancellable(run);
  const reason = window.prompt(cancelPromptText({ ...run, pull_claim: pullClaim }), "");
  if (reason === null) return;
  const force = runIsDrain(run) && window.confirm(confirmForceText(run));
  let cancelled = false;
  btn.disabled = true;
  btn.innerHTML = `<span class="spinner"></span>cancel`;
  clearRunActionError(host);
  let notice = null;
  try {
    const result = await postJson(requestPath,
      { reason: reason.trim() || null, force });
    cancelled = true;
    if (!visit.isCurrent()) return;
    // The button must not offer a second cancel while the refresh is in flight.
    btn.textContent = result && result.outcome === "cancelling" ? "cancelling" : "cancelled";
    notice = cancelNoticeFor(run, result);
    // On the runs table the report renders at the top of the list (below);
    // elsewhere (run detail) it is appended to the host once the view refreshes.
    if (notice && host && host.id === "runs-body") cancelNotice = notice;
  } catch (e) {
    if (!visit.isCurrent()) return;
    showRunActionError(host, e.message || "cancel failed");
    console.error(e);
  } finally {
    // A cancelled run stays marked cancelled; only a failed attempt re-arms.
    if (!cancelled) {
      btn.disabled = false;
      btn.textContent = old;
    }
  }
  if (!cancelled) return;
  // The cancel is done. A refresh that then fails is a stale list, not a
  // failed cancel, and must not read as one: an operator who believes the
  // run is still live would cancel it again or go looking for what it wastes.
  try {
    const refreshActiveDetail = getActiveRunId() === runId;
    await Promise.all([
      doFetchAndRenderRuns(),
      refreshActiveDetail ? doFetchAndRenderRunDetail() : Promise.resolve(),
      refreshActiveDetail ? doFetchAndRenderRunEvents() : Promise.resolve(),
    ]);
  } catch (e) {
    if (!visit.isCurrent()) return;
    showRunActionError(host, `${runId} was cancelled, but the view could not refresh: ${e.message || e}. Reload the page to update it.`);
    console.error(e);
  }
  if (visit.isCurrent() && notice && host && host.id !== "runs-body") {
    const node = buildCancelNotice(notice, () => node.remove());
    host.appendChild(node);
  }
}

async function replayRun(run, btn, host) {
  if (!run || !run.run_id) return;
  const key = runIdentity(run);
  if (replayRequestsInFlight.has(key)) return;
  const visit = captureWorkspaceVisit();
  replayRequestsInFlight.add(key);
  try {
    await replayRunInVisit(run, btn, host, visit);
  } finally {
    if (visit.isCurrent()) {
      replayRequestsInFlight.delete(key);
      renderRuns(currentRuns());
      if (getActiveRunId() === run.run_id) renderRunDetailMeta();
    }
  }
}

function runTaskIds(run) {
  const ids = Array.isArray(run && run.task_ids) ? run.task_ids : [];
  const taskRows = Array.isArray(run && run.tasks) ? run.tasks : [];
  return [...new Set([
    ...ids,
    ...taskRows.map((task) => task && task.id),
    run && run.task_id,
  ].filter((id) => typeof id === "string" && id.trim()).map((id) => id.trim()))];
}

function runTaskLabels(run, taskIds = runTaskIds(run)) {
  const tasks = Array.isArray(run && run.tasks) ? run.tasks : [];
  return taskIds.map((id) => {
    const title = tasks.find((task) => task && task.id === id)?.title;
    return typeof title === "string" && title.trim() ? `${title.trim()} (${id})` : id;
  });
}

function activeRunForTask(run, taskIds, activeRuns) {
  if (taskIds.length === 0) return null;
  const matchingTasks = new Set(taskIds);
  return activeRuns.find((candidate) => candidate
    && candidate.run_id !== run.run_id
    && ["pending", "running", "retrying"].includes(candidate.state)
    && runTaskIds(candidate).some((id) => matchingTasks.has(id))) || null;
}

async function replayRunInVisit(run, btn, host, visit) {
  const runId = run && run.run_id;
  if (!runId) return;
  let activeRuns;
  try {
    const payload = await fetchJson(visit.path(runScopedPath("/api/job-runs?limit=200&state=active", run)));
    if (!Array.isArray(payload && payload.items) || payload.truncated) {
      throw new Error("the active run list is incomplete");
    }
    activeRuns = payload.items;
  } catch (e) {
    if (!visit.isCurrent()) return;
    showRunActionError(host, `Could not check for another live run, so replay was not started. ${e.message || e}`);
    console.error(e);
    return;
  }
  if (!visit.isCurrent()) return;
  const taskIds = runTaskIds(run);
  const task = runTaskLabels(run, taskIds).join(", ") || `the task recorded for ${runId}`;
  const job = run.job_id || "unknown job";
  let message = `Start a new ${job} run for ${task}? The original run ${runId} stays as is.`;
  const liveRun = activeRunForTask(run, taskIds, activeRuns);
  if (liveRun) {
    message += `\n\nThis task already has live run ${liveRun.run_id}; replay will start another run for the same task.`;
  }
  if (!window.confirm(message)) return;
  const old = btn.textContent;
  btn.disabled = true;
  btn.innerHTML = `<span class="spinner"></span>Replay run`;
  clearRunActionError(host);
  try {
    const payload = await postJson(visit.path(runScopedPath(`/api/runs/${encodeURIComponent(runId)}/replay`, run)));
    if (!payload.run_id) throw new Error("replay response did not include run_id");
    if (!visit.isCurrent()) return;
    doNavigateToRun(payload.run_id, run.workspace_id || visit.workspace);
    doFetchAndRenderRuns().catch(console.error);
  } catch (e) {
    if (!visit.isCurrent()) return;
    showRunActionError(host, e.message || "replay failed");
    console.error(e);
  } finally {
    btn.disabled = false;
    btn.textContent = old;
  }
}

// A 409 `resume_run_in_flight` names the run already carrying this lineage;
// link to it rather than showing the refusal as a bare failure.
function resumeErrorNode(error, run) {
  const liveRunId = error && error.code === "resume_run_in_flight" && error.body && error.body.run_id;
  if (!liveRunId) {
    return el("div", { class: "action-error", text: (error && error.message) || "resume failed" });
  }
  const open = el("button", {
    class: "action approve resume-live-run",
    text: `Open ${liveRunId}`,
    "aria-description": `Open live run ${liveRunId}`,
  });
  open.addEventListener("click", (e) => {
    e.stopPropagation();
    doNavigateToRun(liveRunId, run.workspace_id);
  });
  return el("div", { class: "action-error resume-conflict" }, [
    `Not resumed: ${liveRunId} is already resuming this run and is still live. `,
    open,
  ]);
}

async function resumeRun(run, btn, host) {
  const visit = captureWorkspaceVisit();
  const runId = run && run.run_id;
  if (!runId) return;
  const key = runIdentity(run);
  if (resumeRequestsInFlight.has(key)) return;
  const message = `Resume ${runId}? This creates a new run that re-runs the failed step and all subsequent steps. It succeeds only if the underlying cause is resolved.`;
  if (!window.confirm(message)) return;
  resumeRequestsInFlight.add(key);
  const old = btn.textContent;
  btn.disabled = true;
  btn.innerHTML = `<span class="spinner"></span>Resume`;
  clearRunActionError(host);
  let resumed = false;
  try {
    const payload = await postJson(visit.path(runScopedPath(`/api/job-runs/${encodeURIComponent(runId)}/resume`, run)));
    if (!payload.run_id) throw new Error("resume response did not include run_id");
    if (!visit.isCurrent()) return;
    resumedRunIdsBySource.set(key, payload.run_id);
    resumed = true;
  } catch (e) {
    if (!visit.isCurrent()) return;
    showRunActionError(host, (e && e.message) || "resume failed", () => resumeErrorNode(e, run));
    console.error(e);
  } finally {
    if (visit.isCurrent()) {
      resumeRequestsInFlight.delete(key);
      renderRuns(currentRuns());
    }
    btn.disabled = false;
    btn.textContent = old;
  }
  if (!resumed) return;
  try {
    await doFetchAndRenderRuns();
  } catch (e) {
    if (!visit.isCurrent()) return;
    // The resume was accepted; only the list is stale.
    showRunActionError(host, `${runId} was resumed, but the list could not refresh: ${(e && e.message) || e}. Reload the page to update it.`);
    console.error(e);
  }
}

function coerceNumber(value) {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value !== "string" || value.trim() === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function firstNumericField(row, keys) {
  for (const key of keys) {
    const value = coerceNumber(row && row[key]);
    if (value != null) return value;
  }
  return null;
}

function firstBooleanField(row, keys) {
  for (const key of keys) {
    const value = row && row[key];
    if (typeof value === "boolean") return value;
    if (typeof value === "string") {
      const normalized = value.trim().toLowerCase();
      if (normalized === "true") return true;
      if (normalized === "false") return false;
    }
  }
  return false;
}

function frictionRunId(row) {
  return (
    (row && (row.run_id || row.job_run || row.runId || row.jobRun)) ||
    ""
  );
}

function frictionRowText(row) {
  return [
    row && (row.kind || row.body_kind || row.event_kind || row.type || row.category),
    row && (row.command || row.tool || row.tool_name || row.status || row.outcome),
    row && (row.stderr || row.message || row.reason || row.error),
  ]
    .filter(Boolean)
    .join(" ")
    .toLowerCase();
}

function frictionRowLooksLongRun(row) {
  if (firstBooleanField(row, ["long_run", "is_long_run", "long_running"])) return true;
  const text = frictionRowText(row).replace(/[_-]/g, " ");
  return text.includes("long run") || text.includes("long running");
}

function emptyRunFrictionSummary(run) {
  return {
    durationMs: coerceNumber(run && run.duration_ms),
    longRun: false,
  };
}

function addFrictionRowToSummary(summary, row) {
  const durationMs = firstNumericField(row, [
    "duration_ms",
    "run_duration_ms",
    "wall_clock_ms",
    "elapsed_ms",
  ]);
  if (durationMs != null) {
    summary.durationMs = Math.max(summary.durationMs || 0, durationMs);
  }
  summary.longRun = summary.longRun || frictionRowLooksLongRun(row);
}

// `frictionRows === null` means the diagnostics friction read failed: the runs
// stay listed and long-run flags are marked unavailable.
export function mergeRunsWithFriction(runs, frictionRows) {
  if (frictionRows === null) {
    return (runs || []).map((run) => ({
      ...run,
      diagnostics_friction: { ...emptyRunFrictionSummary(run), unavailable: true },
    }));
  }
  const byRun = new Map();
  for (const row of frictionRows || []) {
    const runId = frictionRunId(row);
    if (!runId) continue;
    if (!byRun.has(runId)) byRun.set(runId, emptyRunFrictionSummary());
    addFrictionRowToSummary(byRun.get(runId), row);
  }
  return (runs || []).map((run) => ({
    ...run,
    diagnostics_friction: mergeRunFrictionSummary(run, byRun.get(run.run_id)),
  }));
}

function mergeRunFrictionSummary(run, friction) {
  const base = emptyRunFrictionSummary(run);
  if (!friction) return base;
  return {
    ...base,
    ...friction,
    durationMs: friction.durationMs == null ? base.durationMs : friction.durationMs,
  };
}

function runTimestampValue(run) {
  const ts = run.finished_at || run.started_at || run.scheduled_at || run.created_at;
  const time = ts ? new Date(ts).getTime() : 0;
  return Number.isFinite(time) ? time : 0;
}

function runFriction(run) {
  return run.diagnostics_friction || emptyRunFrictionSummary(run);
}

function runDurationInfo(run) {
  const friction = runFriction(run);
  return { ...elapsedDurationInfo(run, friction.durationMs), longRun: friction.longRun };
}

function runSortValue(run, key) {
  switch (key) {
    case "when":
      return runTimestampValue(run);
    case "job":
      return run.job_id || "";
    case "task":
      return (run.task_ids || []).join(" ");
    case "run_id":
      return run.run_id || "";
    case "duration": {
      const { durationMs } = runDurationInfo(run);
      return durationMs || 0;
    }
    case "state":
      return run.state || "";
    default:
      return "";
  }
}

function compareRunValues(left, right) {
  if (typeof left === "number" && typeof right === "number") return left - right;
  return String(left).localeCompare(String(right));
}

function sortedRunsForDisplay(runs) {
  const rows = (runs || []).slice();
  rows.sort((a, b) => {
    const primary = compareRunValues(runSortValue(a, runSort.key), runSortValue(b, runSort.key));
    const directed = runSort.dir === "asc" ? primary : -primary;
    if (directed !== 0) return directed;
    return runTimestampValue(b) - runTimestampValue(a);
  });
  return rows;
}

function runMatchesFilter(run) {
  if (runFilter === "failed") return RESUMABLE_RUN_STATES.has(run && run.state);
  if (runFilter === "running") return IN_FLIGHT_RUN_STATES.has(run && run.state);
  return true;
}

function persistRunFilters() {
  const url = new URL(window.location.href);
  if (runFilter === DEFAULT_RUN_FILTER) url.searchParams.delete("run_state");
  else url.searchParams.set("run_state", runFilter);
  if (runTaskId) url.searchParams.set("task_id", runTaskId);
  else url.searchParams.delete("task_id");
  if (runJobId) url.searchParams.set("job_id", runJobId);
  else url.searchParams.delete("job_id");
  if (url.href !== window.location.href) history.replaceState(history.state, "", url);
}

function clearRunsFetchTimer() {
  if (runQueryTimer) {
    clearTimeout(runQueryTimer);
    runQueryTimer = null;
  }
}

function showRunsLoading() {
  if (hasCtx("markRunsLoading")) _runsCtx.markRunsLoading();
  renderRuns(currentRuns());
}

function setRunFilter(value) {
  runFilter = RUN_FILTERS.has(value) ? value : DEFAULT_RUN_FILTER;
  persistRunFilters();
  clearRunsFetchTimer();
  showRunsLoading();
  doFetchAndRenderRuns().catch((error) => console.error(error));
}

function setRunWindow(value) {
  if (!DASHBOARD_WINDOWS.includes(value) || value === getWindow()) return;
  setWindow(value);
  persistScopeToUrl();
  clearRunsFetchTimer();
  showRunsLoading();
  // The scope listener refreshes every open panel, including this list.
  notifyScopeChange();
}

function applyRunQuery(raw) {
  const value = String(raw || "").trim();
  if (!value) {
    runTaskId = "";
    runJobId = "";
  } else if (isTaskId(value)) {
    runTaskId = value;
    runJobId = "";
  } else {
    runTaskId = "";
    runJobId = value;
  }
  persistRunFilters();
  showRunsLoading();
  clearRunsFetchTimer();
  runQueryTimer = setTimeout(() => {
    runQueryTimer = null;
    doFetchAndRenderRuns().catch((error) => console.error(error));
  }, 250);
  if (runQueryTimer && typeof runQueryTimer.unref === "function") runQueryTimer.unref();
}

// The Running header: tasks with work in flight and the runs behind them.
// With a truncated result, only the run total is global; omit the page-local
// task count so the header doesn't imply it covers every in-flight run.
function formatInFlightCount(runs, meta) {
  const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
  if (!runs.length) return "nothing in flight";
  if (meta && meta.truncated) {
    return Number.isFinite(meta.total)
      ? `${plural(meta.total, "run")} in flight`
      : "in-flight runs truncated";
  }
  const tasks = new Set(runs.flatMap(runTaskIds)).size;
  return `${plural(tasks, "task")}, ${plural(runs.length, "run")} in flight`;
}

function formatRunCount(shown, fetched, meta) {
  const capped = hasCtx("getRunsLimitCapped") && _runsCtx.getRunsLimitCapped();
  const limit = `${capped ? "server limit" : "limit"} ${meta?.limit || fetched}`;
  if (meta && Number.isFinite(meta.total)) {
    const base = shown === fetched
      ? `${shown} shown`
      : `${shown} shown (of ${fetched} fetched)`;
    return meta.truncated
      ? `${base} · ${meta.total} total · ${limit}`
      : `${base} · ${meta.total} total`;
  }
  if (meta && meta.truncated) {
    return `${shown} shown · ${limit} · older matching runs not loaded`;
  }
  return shown === fetched
    ? `${shown} shown`
    : `${shown} shown of ${fetched} fetched`;
}

function runsAreLoading(runs, meta) {
  if (!(hasCtx("getRunsLoading") && _runsCtx.getRunsLoading())) return false;
  if (!runs || runs.length === 0) return true;
  if (meta && meta.runsQuery && meta.runsQuery !== runsQueryKey()) return true;
  const loadedState = meta && meta.state;
  return Boolean(loadedState && loadedState !== runStateParam());
}

function windowPhrase() {
  const selected = getWindow();
  if (!selected || selected === "all") return "with no time window";
  return `in the ${selected} window`;
}

function runsEmptyText() {
  const qualifiers = [];
  if (runTaskId) qualifiers.push(`task ${runTaskId}`);
  if (runJobId) qualifiers.push(`job ${runJobId}`);
  const extra = qualifiers.length ? ` for ${qualifiers.join(", ")}` : "";
  if (runFilter === "failed") {
    return `No failed, timed-out, or interrupted job runs${extra} (${windowPhrase()}).`;
  }
  if (runFilter === "running") return `Nothing in flight${extra} in this workspace.`;
  return `No job runs${extra} in this workspace (${windowPhrase()}).`;
}

const RUN_SORT_LABELS = { state: "State", job: "Job", task: "Task", run_id: "Run ID", when: "When", duration: "Duration" };

// The order the table is in now, so the scope line follows a column sort.
function runSortPhrase() {
  const { key, dir } = runSort;
  if (key === "when") return dir === "asc" ? "oldest first" : "newest first";
  return `sorted by ${RUN_SORT_LABELS[key] || key} ${dir === "asc" ? "ascending" : "descending"}`;
}

function runsScopeText() {
  let lead = "Every job run";
  if (runFilter === "failed") lead = "Failed, timed-out, and interrupted job runs";
  const qualifiers = [runSortPhrase(), windowPhrase()];
  if (runTaskId) qualifiers.push(`task ${runTaskId}`);
  if (runJobId) qualifiers.push(`job ${runJobId}`);
  return `${lead}, ${qualifiers.join(", ")}.`;
}

function runsScopeNote() {
  // The Running filter needs no scope line: the filter itself, the header's
  // in-flight total and the sort arrow already state the scope, so a
  // second line would restate the same fact above the table (STD-07). The
  // limit line below stays the single count line for that filter.
  if (runFilter === "running") return null;
  const note = el("div", {
    class: "runs-scope-note",
    text: runsScopeText(),
    title: "Failed includes failed, timed-out and interrupted job runs in the selected window. Health › Incidents › Errors lists step and event failures in that window.",
  });
  note.dataset.key = "runs-scope-note";
  note.dataset.hash = `scope-${runFilter}-${getWindow()}-${runTaskId}-${runJobId}-${runSort.key}-${runSort.dir}`;
  return note;
}

function runsLimitNote(meta) {
  if (!meta || !meta.truncated) return null;
  // The Running header already states the in-flight total, so its limit line
  // states only what is shown: each count appears once (STD-07). Other
  // filters keep the total here because their headers count shown rows.
  const inFlight = runFilter === "running";
  const noun = inFlight ? "runs in flight" : "matching runs";
  const total = !inFlight && Number.isFinite(meta.total) ? ` of ${meta.total}` : "";
  const container = el("div", {
    class: "runs-limit-note",
  });
  container.dataset.key = "runs-limit-note";
  const capped = hasCtx("getRunsLimitCapped") && _runsCtx.getRunsLimitCapped();
  const isLoading = hasCtx("getRunsLoading") && _runsCtx.getRunsLoading();
  container.dataset.hash = `limit-note-${meta.limit}-${meta.total || ""}-${capped ? "capped" : ""}-${isLoading ? "loading" : ""}`;

  const textSpan = el("span", {
    class: "runs-limit-text",
    text: `Showing newest ${meta.limit} ${noun}${total}.`,
  });
  container.appendChild(textSpan);

  // The server caps one request; past that cap Load more would return the same rows.
  if (capped) {
    textSpan.textContent = `Showing newest ${meta.limit} ${noun}${total}, the most one request returns.`;
    return container;
  }

  const button = el("button", {
    class: "action runs-load-more",
    text: isLoading ? "Loading…" : "Load more",
    "aria-description": "Load more runs",
  });
  button.type = "button";
  button.disabled = Boolean(isLoading);
  button.addEventListener("click", (e) => {
    e.stopPropagation();
    if (hasCtx("loadMoreRuns")) {
      button.disabled = true;
      button.textContent = "Loading…";
      _runsCtx.loadMoreRuns().catch((error) => console.error("Failed to load more runs", error));
    }
  });
  container.appendChild(button);
  return container;
}

function runsLoadingSkeleton() {
  return el("div", { class: "skeleton-state" }, [
    el("div", { class: "skeleton skeleton-row" }),
    el("div", { class: "skeleton skeleton-row", style: { width: "80%" } }),
    el("div", { class: "skeleton skeleton-row", style: { width: "90%" } }),
  ]);
}

function runFilterControls() {
  // The group's name is its aria-label, not a title: a container title would
  // show as every button's native tooltip (STD-07 §R41).
  const controls = el("div", { class: "runs-filter" });
  controls.setAttribute("role", "group");
  controls.setAttribute("aria-label", "Filter runs by state");
  for (const [value, label] of RUN_FILTER_LABELS) {
    const button = el("button", {
      class: `runs-filter-button${runFilter === value ? " active" : ""}`,
      text: label,
    });
    button.type = "button";
    button.setAttribute("aria-pressed", runFilter === value ? "true" : "false");
    button.addEventListener("click", () => setRunFilter(value));
    controls.appendChild(button);
  }
  return controls;
}

function runsQueryInput() {
  const input = el("input", { class: "runs-query" });
  input.type = "search";
  input.placeholder = "Task or job id";
  input.setAttribute("aria-label", "Filter runs by task or job id");
  input.title = "A task id filters by task. Any other id filters by job. The address can set both.";
  input.autocomplete = "off";
  input.spellcheck = false;
  input.tabIndex = 0;
  input.value = runTaskId || runJobId;
  input.addEventListener("input", () => applyRunQuery(input.value));
  return input;
}

function runsWindowControls() {
  const controls = el("div", { class: "runs-window" });
  controls.setAttribute("role", "group");
  controls.setAttribute("aria-label", "Time window");
  const selected = getWindow();
  for (const value of DASHBOARD_WINDOWS) {
    const button = el("button", {
      class: `runs-filter-button${selected === value ? " active" : ""}`,
      text: value,
    });
    button.type = "button";
    button.dataset.window = value;
    button.setAttribute("aria-pressed", selected === value ? "true" : "false");
    button.addEventListener("click", () => setRunWindow(value));
    controls.appendChild(button);
  }
  return controls;
}

function setPhoneRunSort(value) {
  const [key, dir] = String(value || "").split(":");
  if (!key || !(key in RUN_SORT_DEFAULT_DIR)) return;
  runSort = { key, dir: dir === "asc" || dir === "desc" ? dir : RUN_SORT_DEFAULT_DIR[key] };
  renderRuns(currentRuns());
}

function runsSortSelect() {
  const select = el("select", { class: "runs-sort-select", "aria-label": "Sort runs" });
  const current = `${runSort.key}:${runSort.dir}`;
  const options = PHONE_SORT_OPTIONS.slice();
  if (!options.some((opt) => opt.value === current)) {
    const label = RUN_SORT_LABELS[runSort.key] || runSort.key;
    options.push({ value: current, label: `${label} (${runSort.dir === "asc" ? "A–Z" : "Z–A"})` });
  }
  for (const opt of options) {
    const option = el("option", { text: opt.label });
    option.value = opt.value;
    if (opt.value === current) option.selected = true;
    select.appendChild(option);
  }
  select.addEventListener("change", () => setPhoneRunSort(select.value));
  return select;
}

function runsToolbar(phone = false) {
  // The search field's node stays while the state and window segments are
  // rebuilt: its identity is the toolbar, and this hash ignores the typed
  // query so a keystroke does not replace the focused input.
  const toolbar = el("div", { class: "runs-toolbar" });
  toolbar.dataset.key = "runs-toolbar";
  toolbar.dataset.hash = `runs-toolbar-${runFilter}-${getWindow()}${phone ? `-phone-${runSort.key}-${runSort.dir}` : ""}`;
  toolbar.appendChild(runFilterControls());
  if (phone) toolbar.appendChild(runsSortSelect());
  toolbar.appendChild(runsQueryInput());
  // Running ignores the window, so its control is withdrawn rather than left inert.
  if (runFilter !== "running") toolbar.appendChild(runsWindowControls());
  return toolbar;
}

function unavailableSourcesNode(unavailable) {
  if (!Array.isArray(unavailable) || unavailable.length === 0) return null;
  const names = unavailable.map((source) => source.workspace_name || source.workspace_id || "unknown");
  const node = el("div", {
    class: "runs-source-warning",
    text: `Unavailable workspace${names.length === 1 ? "" : "s"}: ${names.join(", ")}`,
    title: unavailable.map((source) => `${source.workspace_name || source.workspace_id}: ${source.error || "unavailable"}`).join("\n"),
  });
  node.dataset.key = "runs-source-warning";
  node.dataset.hash = `${names.join("|")}-${unavailable.map((source) => source.error || "").join("|")}`;
  return node;
}

function frictionUnavailableNode() {
  const node = el("div", {
    class: "runs-source-warning runs-friction-warning",
    role: "status",
    "aria-live": "polite",
    text: "Long-run flags are unavailable: diagnostics friction could not be loaded. Runs are shown without them.",
  });
  node.dataset.key = "runs-friction-warning";
  node.dataset.hash = "runs-friction-warning";
  return node;
}

function setRunSort(key) {
  if (runSort.key === key) {
    runSort = { key, dir: runSort.dir === "asc" ? "desc" : "asc" };
  } else {
    runSort = { key, dir: RUN_SORT_DEFAULT_DIR[key] || "asc" };
  }
  const data = hasCtx("getLastRuns") ? _runsCtx.getLastRuns() : [];
  renderRuns(data);
}

function runHeaderCell(label, key, opts = {}) {
  const cell = el("span", { class: opts.class || "", style: opts.style });
  const button = el("button", {
    class: `runs-sort${runSort.key === key ? " active" : ""}`,
    text: label,
    "aria-description": `Sort Recent Runs by ${label}`,
  });
  button.type = "button";
  if (runSort.key === key) {
    button.appendChild(el("span", {
      class: "sort-arrow",
      text: runSort.dir === "asc" ? " ▲" : " ▼",
    }));
  }
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    setRunSort(key);
  });
  cell.appendChild(button);
  return cell;
}

function runDurationCell(run) {
  return durationCell(runDurationInfo(run));
}

// A duration figure with its live marker and long-run flag; `title` is optional.
function durationCell({ durationMs, isLive, longRun }, title) {
  const formatted = fmtDuration(durationMs);
  const text = (isLive && formatted !== "-") ? `${formatted} ↻` : formatted;
  return el("span", { class: "duration", title }, [
    text,
    longRun
      ? el("span", { class: "long-run-flag", text: "!", title: "Long run" })
      : null,
  ]);
}

// Keep workspace scope in the URL, including when an aggregate row opens a task.
export function runTaskLinks(run, { omit = "" } = {}) {
  const tasks = (Array.isArray(run.tasks) ? run.tasks : (run.task_ids || []).map(id => ({ id }))).filter((task) => task.id !== omit);
  const cell = el("span", { class: "run-tasks" });
  if (tasks.length === 0) cell.textContent = "—";
  for (const task of tasks) {
    const linkAttrs = task.title ? { class: "run-task-link", title: task.title } : { class: "run-task-link" };
    const link = el("a", linkAttrs, [
      el("span", { class: "run-task-id", text: task.id }),
      task.title ? el("span", { class: "run-task-title", text: task.title, title: task.title }) : null,
    ]);
    bindTaskLink(link, task.id, { workspace: run.workspace_id || getWorkspace() });
    cell.appendChild(link);
  }
  return cell;
}

// The step whose error explains a failed run: the newest step that ran and
// recorded an error, else the newest step that ran. Mirrors the server's
// `run_error_step`, which the list payload does not name.
function runErrorStep(run) {
  const steps = Array.isArray(run && run.steps) ? run.steps.filter(Boolean) : [];
  const ran = steps.filter((step) => step.state !== "skipped");
  return ran.slice().reverse().find((step) => step.error_code || step.error_message)
    || ran[ran.length - 1]
    || steps[steps.length - 1]
    || null;
}

// Why a failed, timed-out or interrupted run ended; null for any other state.
function runFailure(run) {
  if (!runIsResumable(run)) return null;
  const step = runErrorStep(run);
  const stepId = step && step.target_id ? String(step.target_id) : "";
  const code = (step && step.error_code) || run.error_code || "";
  const message = (step && step.error_message) || run.error_message || "";
  const sentence = (step && step.error_sentence) || run.error_sentence || "";
  const detail = String(sentence || message || code).replace(/\s+/g, " ").trim();
  return {
    stepId,
    excerpt: detail,
    signature: JSON.stringify([run.workspace_id || getWorkspace() || "", run.job_id, run.state, code, message]),
    title: [stepId && `Step: ${stepId}`, code && `Code: ${code}`, message && `Message: ${message}`]
      .filter(Boolean).join("\n"),
  };
}

// The pipeline name without its shared affixes: "gate" for task_gate_pipeline.
function pipelineShortName(jobId) {
  return String(jobId || "").replace(/^task_/, "").replace(/_pipeline$/, "");
}

function runFailedAtCell(run, { withJob = false } = {}) {
  const cell = el("span", { class: "run-failed-at" });
  const failure = runFailure(run);
  if (!failure) return cell;
  if (!failure.stepId && !failure.excerpt) {
    cell.classList.add("empty");
    cell.textContent = "no error recorded";
    return cell;
  }
  const where = [withJob ? pipelineShortName(run.job_id) : "", failure.stepId].filter(Boolean).join(" › ");
  if (where) cell.appendChild(el("span", { class: "run-failed-step", text: where }));
  if (failure.excerpt) cell.appendChild(el("span", { class: "run-failed-excerpt", text: failure.excerpt }));
  cell.title = failure.title;
  return cell;
}

function runFailureHash(run) {
  const failure = runFailure(run);
  return failure ? `${failure.stepId}|${failure.signature}` : "";
}

// Runs of one task's pipelines share a group per attempt; an attempt with a
// single such run in the list stays a plain row. Groups sit where their first
// run sorts. Only the loaded page is grouped: a triplet split across Load more
// pages folds once its other runs arrive.
function groupRunsForDisplay(sorted) {
  if (runFilter === "running") return groupInFlightRunsByTask(sorted);
  const entries = [];
  const groups = new Map();
  // Form repeats in time order before applying the operator's sort. A
  // different state or complete error of that job breaks the sequence; excerpts
  // and volatile diagnostic ids never decide whether two errors match.
  const repeats = new Map();
  const previousByJob = new Map();
  for (const run of sorted.slice().sort((a, b) => runTimestampValue(b) - runTimestampValue(a))) {
    const job = JSON.stringify([run.workspace_id || getWorkspace() || "", run.job_id]);
    let previous = previousByJob.get(job);
    const failure = runFailure(run);
    if (failure && failure.excerpt && previous && previous.signature === failure.signature) {
      previous.runs.push(run);
    } else {
      previous = failure && failure.excerpt ? { signature: failure.signature, runs: [run], repeatedFailure: true } : null;
    }
    previousByJob.set(job, previous);
    if (previous) repeats.set(runIdentity(run), previous);
  }
  const seenRepeats = new Set();
  for (const run of sorted) {
    const repeat = repeats.get(runIdentity(run));
    if (repeat && repeat.runs.length > 1) {
      if (!seenRepeats.has(repeat)) {
        repeat.key = `failure:${runIdentity(repeat.runs[repeat.runs.length - 1])}`;
        entries.push(repeat);
        seenRepeats.add(repeat);
      }
      continue;
    }
    const taskIds = PIPELINE_GROUP_JOBS.has(run.job_id) ? runTaskIds(run) : [];
    if (taskIds.length !== 1) {
      entries.push({ run });
      continue;
    }
    const key = `${run.workspace_id || getWorkspace() || ""}:${taskIds[0]}`;
    let group = groups.get(key);
    if (!group) {
      group = { key, runs: [] };
      groups.set(key, group);
      entries.push(group);
    }
    group.runs.push(run);
  }
  return entries
    .flatMap((entry) => (entry.runs && !entry.repeatedFailure ? splitAttempts(entry) : [entry]))
    .map((entry) => (entry.runs && entry.runs.length === 1 ? { run: entry.runs[0] } : entry));
}

// The Running filter groups every in-flight run under each task it names, so
// a task's pipeline and custom jobs sit together and a run shared by several
// tasks appears under each. A task with a single run, and a run with no task,
// stay plain rows; a run is listed flat once, and never beside a group that
// already holds it.
function groupInFlightRunsByTask(sorted) {
  const entries = [];
  const groups = new Map();
  for (const run of sorted) {
    const taskIds = runTaskIds(run);
    if (!taskIds.length) {
      entries.push({ run });
      continue;
    }
    for (const taskId of taskIds) {
      const key = `running:${run.workspace_id || getWorkspace() || ""}:${taskId}`;
      let group = groups.get(key);
      if (!group) {
        group = { key, taskId, inFlight: true, runs: [] };
        groups.set(key, group);
        entries.push(group);
      }
      group.runs.push(run);
    }
  }
  const grouped = new Set();
  for (const group of groups.values()) if (group.runs.length > 1) group.runs.forEach((run) => grouped.add(run));
  const flat = new Set();
  return entries.filter((entry) => {
    if (!entry.inFlight || entry.runs.length > 1) return true;
    const [run] = entry.runs;
    if (grouped.has(run) || flat.has(run)) return false;
    flat.add(run);
    return true;
  }).map((entry) => (entry.inFlight && entry.runs.length === 1 ? { run: entry.runs[0] } : entry));
}

// The listed run that dispatched this one, or "" when none of `byId` did.
function listedParentId(run, byId) {
  const parent = run.parent_run_id;
  return parent && byId.has(parent) ? parent : "";
}

// One task's runs, split per attempt: the run that started it (the one no
// listed run dispatched) and every listed run it dispatched below it. A
// payload without dispatch lineage (an older host) keeps one task group.
function splitAttempts(group) {
  if (!group.runs.some((run) => run && "parent_run_id" in run)) return [group];
  const byId = new Map(group.runs.map((run) => [run.run_id, run]));
  const rootOf = (run) => {
    const seen = new Set();
    let current = run;
    while (listedParentId(current, byId) && !seen.has(current.run_id)) {
      seen.add(current.run_id);
      current = byId.get(current.parent_run_id);
    }
    return current.run_id;
  };
  const attempts = new Map();
  for (const run of group.runs) {
    const root = rootOf(run);
    if (!attempts.has(root)) attempts.set(root, { key: `${group.key}:${root}`, runs: [], lineage: true });
    attempts.get(root).runs.push(run);
  }
  return [...attempts.values()];
}

function runGroupState(runs) {
  const states = new Set(runs.map((run) => run.state));
  return GROUP_STATE_PRIORITY.find((state) => states.has(state)) || runs[0].state;
}

// The failure a group's Failed at names. With dispatch lineage that is the
// run that failed on its own (no recorded root cause), not a parent whose
// success guard echoed it; a leaf outside the group is looked up in the
// listed runs, else named from the recorded root cause alone. Without
// lineage it is the first failed run.
function groupFailure(group, failed, listed) {
  if (!failed.length) return null;
  if (!group.lineage) return { run: failed[0] };
  const own = failed.find((run) => !run.root_cause);
  if (own) return { run: own };
  const cause = failed[0].root_cause;
  const workspace = failed[0].workspace_id || "";
  const leaf = listed.find((run) => run.run_id === cause.leaf_run_id && (run.workspace_id || "") === workspace && runIsResumable(run));
  return leaf ? { run: leaf } : { cause };
}

function rootCauseFailedAtCell(cause) {
  const cell = el("span", { class: "run-failed-at" });
  if (cause.step) cell.appendChild(el("span", { class: "run-failed-step", text: cause.step }));
  if (cause.code) cell.appendChild(el("span", { class: "run-failed-excerpt", text: cause.code }));
  if (!cause.step && !cause.code) {
    cell.classList.add("empty");
    cell.textContent = "no error recorded";
  }
  cell.title = [`Leaf run: ${cause.leaf_run_id}`, cause.step && `Step: ${cause.step}`, cause.code && `Code: ${cause.code}`]
    .filter(Boolean).join("\n");
  return cell;
}

// The one task an in-flight group stands for, shaped as a run for runTaskLinks.
function groupTaskRun(group) {
  const first = group.runs[0];
  const ref = group.runs.flatMap((run) => (Array.isArray(run.tasks) ? run.tasks : []))
    .find((task) => task && task.id === group.taskId && task.title) || { id: group.taskId };
  return { tasks: [ref], workspace_id: first.workspace_id };
}

// An in-flight group's elapsed time is its longest run's, the figure that run's
// own row shows, so the header and the rows beneath it agree.
function groupDurationInfo(runs) {
  const infos = runs.map(runDurationInfo);
  const durations = infos.map((info) => info.durationMs).filter((ms) => Number.isFinite(ms));
  return {
    durationMs: durations.length ? Math.max(...durations) : null,
    isLive: infos.some((info) => info.isLive),
    longRun: infos.some((info) => info.longRun),
  };
}

function runGroupRow(group, attributed, foldedRuns, failure, failed) {
  const { runs, key } = group;
  const expanded = foldedRuns.length > 0 && expandedRunGroups.has(key);
  const first = runs[0];
  const latest = runs.reduce((a, b) => (runTimestampValue(b) > runTimestampValue(a) ? b : a));
  const ts = latest.finished_at || latest.started_at || latest.scheduled_at || latest.created_at;
  const jobNames = foldedRuns.map((run) => run.job_id).join(", ");
  const elapsed = group.inFlight ? groupDurationInfo(runs) : null;
  const label = group.repeatedFailure ? first.job_id : `${runs.length} ${group.inFlight ? "runs" : "pipeline runs"}`;
  const toggle = foldedRuns.length
    ? el("button", {
      class: "id run-group-toggle",
      type: "button",
      text: `${expanded ? "▾" : "▸"} ${label}`,
      "aria-description": group.repeatedFailure
        ? `${expanded ? "Hide" : "Show"} ${foldedRuns.length} older failed runs of ${first.job_id}`
        : `${expanded ? "Hide" : "Show"} ${jobNames}`,
    })
    : el("span", { class: "id", text: label });
  let failedAt = el("span", { class: "run-failed-at" });
  if (failure && failure.run) failedAt = runFailedAtCell(failure.run, { withJob: !group.repeatedFailure });
  else if (failure) failedAt = rootCauseFailedAtCell(failure.cause);
  if (group.repeatedFailure) {
    const oldest = runs[runs.length - 1];
    const firstAt = oldest.finished_at || oldest.started_at || oldest.scheduled_at || oldest.created_at;
    failedAt.appendChild(el("span", {
      class: "run-failure-range",
      text: `${formatDateTime(firstAt)} – ${formatDateTime(ts)}`,
    }));
  }
  const explained = failure && failure.run ? [failure.run, ...failed.filter((run) => run !== failure.run)] : failed;
  if (!group.repeatedFailure && explained.length > 1) failedAt.title = explained.map((run) => `${run.job_id}\n${runFailure(run).title}`).join("\n\n");
  const failureHash = failure ? (failure.run ? `${runIdentity(failure.run)}:${runFailureHash(failure.run)}` : JSON.stringify(failure.cause)) : "";
  // No row title: it would leak onto the toggle and links inside the row
  // (STD-07 §R41). The toggle's description names the group's runs.
  const row = el("div", {
    class: `runs-row runs-group${attributed ? " workspace-attributed" : ""}`,
  }, [
    el("span", { class: "state" }, [stateCell(runGroupState(runs))]),
    attributed ? el("span", { class: "run-workspace", text: first.workspace_name || first.workspace_id, title: first.workspace_id }) : null,
    group.repeatedFailure ? el("span", { class: "run-repeat-job" }, [toggle,
      el("span", { class: "run-group-count", text: `${runs.length} identical failures` }),
    ]) : toggle,
    group.repeatedFailure ? el("span", { class: "run-tasks", text: "—" }) : runTaskLinks(group.inFlight ? groupTaskRun(group) : first),
    failedAt,
    // Group rows have no single run id; keep the track occupied and blank.
    el("span", { class: "run-id-cell", "aria-hidden": "true" }),
    el("span", { class: "when", text: formatAge(ts), title: ts ? formatDateTime(ts) : "" }),
    elapsed
      ? durationCell(elapsed, "Elapsed time of the group's longest run")
      : el("span", { class: "duration", text: "—" }),
    el("span", { class: "run-actions" }),
  ]);
  row.dataset.key = `group-${key}`;
  row.dataset.hash = `group-${key}-${expanded}-${foldedRuns.length}-${ts}-${formatAge(ts)}-${JSON.stringify(group.inFlight ? groupTaskRun(group).tasks : first.tasks)}-${runs.map((run) => `${runIdentity(run)}:${run.state}:${runFailureHash(run)}`).join("|")}-${failureHash}${elapsed ? `-${fmtDuration(elapsed.durationMs)}-${elapsed.isLive}-${elapsed.longRun}` : ""}`;
  if (foldedRuns.length) {
    row.style.cursor = "pointer";
    makeRowDisclosure(row, toggle, {
      expanded,
      onToggle: () => {
        if (expandedRunGroups.has(key)) expandedRunGroups.delete(key);
        else expandedRunGroups.add(key);
        renderRuns(currentRuns());
      },
    });
  }
  return row;
}

// Child rows omit the state pill; a child whose state differs from its group's
// shows that state as plain text in its state's colour.
function runChildStateCell(state, groupState) {
  if (!state || state === groupState) return el("span", { class: "state", "aria-hidden": "true" });
  const label = el("span", { class: "run-child-state", text: state });
  label.dataset.state = state;
  return el("span", { class: "state" }, [label]);
}

// A child of an in-flight task group leaves out that group's task and keeps
// links to the run's other tasks, so a shared run still names every task.
function runRowTaskCell(r, { child, sharedTaskInHeader, groupTaskId }) {
  if (child && groupTaskId) {
    return runTaskIds(r).some((id) => id !== groupTaskId)
      ? runTaskLinks(r, { omit: groupTaskId })
      : el("span", { class: "run-tasks", "aria-hidden": "true" });
  }
  return child && sharedTaskInHeader ? el("span", { class: "run-tasks", "aria-hidden": "true" }) : runTaskLinks(r);
}

// A task group's header carries the one task all its children share, so those
// children leave the Task cell empty. A repeated-failure header spans tasks, so
// its children keep their own links.
function runRow(r, attributed, body, { child = false, groupState = "", sharedTaskInHeader = false, failureInHeader = false, groupTaskId = "", groupKey = "" } = {}) {
  const ts = r.finished_at || r.started_at || r.scheduled_at || r.created_at;
  const friction = runFriction(r);
  const { durationMs, isLive } = runDurationInfo(r);
  const formattedDuration = fmtDuration(durationMs);
  const runIdSpan = makeCopyButton(r.run_id, { class: "run-id", description: "Copy run ID" });
  const runIdCell = el("span", { class: "run-id-cell" }, [runIdSpan]);
  if (r.retry_source_run_id) {
    const sourceId = r.retry_source_run_id;
    const lineage = el("a", {
      class: "run-lineage",
      text: `from ${sourceId}`,
      title: `Open source run ${sourceId}`,
    });
    bindRunLink(lineage, sourceId, { workspace: r.workspace_id || getWorkspace() });
    runIdCell.appendChild(lineage);
  }
  const resumedAsId = resumedRunIdsBySource.get(runIdentity(r));
  if (resumedAsId) {
    const lineage = el("a", {
      class: "run-lineage resumed-as",
      text: `resumed as ${resumedAsId}`,
      title: `Open resumed run ${resumedAsId}`,
    });
    bindRunLink(lineage, resumedAsId, { workspace: r.workspace_id || getWorkspace() });
    runIdCell.appendChild(lineage);
  }
  // The job cell is the row's button: the row also holds the copy-id,
  // lineage and run actions, so it cannot be a button itself. Its text is
  // clipped in a narrow column, so its tooltip is the full job name.
  const openButton = bindRunLink(el("a", { class: "id", text: r.job_id, title: r.job_id }), r.run_id, { workspace: r.workspace_id || getWorkspace() });
  const rowCells = [
    child ? runChildStateCell(r.state, groupState) : el("span", { class: "state" }, [stateCell(r.state)]),
    attributed ? el("span", { class: "run-workspace", text: r.workspace_name || r.workspace_id, title: r.workspace_id }) : null,
    openButton,
    runRowTaskCell(r, { child, sharedTaskInHeader, groupTaskId }),
    failureInHeader ? el("span", { class: "run-failed-at" }) : runFailedAtCell(r),
    runIdCell,
    el("span", { class: "when", text: formatAge(ts), title: ts ? formatDateTime(ts) : "" }),
    runDurationCell(r),
    el("span", { class: "run-actions" }, [
      runIsCancellable(r) ? buildCancelRunButton(r, body) : null,
      runIsResumable(r) ? buildResumeRunButton(r, body) : null,
    ]),
  ];
  // No row title: it would show on the Cancel, Resume and Copy buttons inside
  // the row (STD-07 §R41). The job link names the run it opens.
  const row = el("div", { class: `runs-row${attributed ? " workspace-attributed" : ""}${child ? " runs-group-child" : ""}` }, rowCells);
  // A run shared by several tasks is listed under each, so its key names the group.
  row.dataset.key = `run-${runIdentity(r)}${groupKey ? `@${groupKey}` : ""}`;
  row.dataset.hash = `${runIdentity(r)}-${ts}-${formatAge(ts)}-${r.duration_ms}-${r.state}-${r.retry_source_run_id || ""}-${resumedAsId || ""}-${resumeRequestsInFlight.has(runIdentity(r)) ? "resuming" : ""}-${cancelRequestsInFlight.has(runIdentity(r))}-${replayRequestsInFlight.has(runIdentity(r))}-${durationMs}-${formattedDuration}-${isLive ? "live" : ""}-${friction.longRun}-${child ? `child:${groupState}` : ""}-${runFailureHash(r)}`;
  row.style.cursor = "pointer";
  row.dataset.hash += `-${JSON.stringify(r.tasks)}-${JSON.stringify(r.task_ids)}-${child && sharedTaskInHeader ? "header-task" : ""}-${groupTaskId}-${failureInHeader}`;
  // A run row opens the run detail view rather than disclosing inline, so its
  // button has no expansion state.
  makeRowDisclosure(row, openButton, { onToggle: (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    openButton.click();
  } });
  return row;
}

function runStartedTimestamp(run) {
  const ts = run.started_at || run.scheduled_at || run.created_at || run.finished_at;
  const time = ts ? new Date(ts).getTime() : 0;
  return Number.isFinite(time) ? time : 0;
}

function latestStartedRun(runs) {
  return runs.reduce((best, run) => (runStartedTimestamp(run) > runStartedTimestamp(best) ? run : best));
}

function phoneEntryTask(entry) {
  if (entry.repeatedFailure) return null;
  if (entry.inFlight) return groupTaskRun(entry).tasks[0] || { id: entry.taskId };
  const runs = entry.runs || [entry.run];
  const first = runs[0];
  const firstId = runTaskIds(first)[0];
  if (!firstId) return null;
  const titled = runs.flatMap((run) => (Array.isArray(run.tasks) ? run.tasks : []))
    .find((task) => task && task.id === firstId && task.title);
  return titled || { id: firstId };
}

function phoneEntryKey(entry) {
  if (entry.runs) return entry.key;
  const run = entry.run;
  const ids = runTaskIds(run);
  // Share the in-flight task key when a task currently has one run, so opening
  // it survives a second pipeline run spawning on the next refresh.
  if (runFilter === "running" && ids.length === 1) {
    return `running:${run.workspace_id || getWorkspace() || ""}:${ids[0]}`;
  }
  return `run:${runIdentity(run)}`;
}

// The names an entry's open state is stored under. Under Running a task keeps
// one name as its runs come and go. Elsewhere a plain row becomes a group, and
// back, as runs join or leave, and the entry's key changes with it, so the
// state follows the runs themselves.
function phoneOpenKeys(entry) {
  if (runFilter === "running") return [phoneEntryKey(entry)];
  return (entry.runs || [entry.run]).map((run) => `run:${runIdentity(run)}`);
}

function phoneSafeId(key) {
  return `run-phone-detail-${encodeURIComponent(key).replace(/%/g, "_")}`;
}

function phoneEntryTime(runs, state) {
  const latest = runs.reduce((a, b) => (runTimestampValue(b) > runTimestampValue(a) ? b : a));
  const ts = latest.finished_at || latest.started_at || latest.scheduled_at || latest.created_at;
  if (state === "running") {
    const elapsed = runs.length > 1 ? groupDurationInfo(runs) : runDurationInfo(runs[0]);
    const formatted = fmtDuration(elapsed.durationMs);
    if (formatted !== "-") {
      const starts = runs
        .filter((run) => run.state === "running" && run.started_at)
        .map((run) => run.started_at)
        .sort((a, b) => new Date(a).getTime() - new Date(b).getTime());
      const startAt = starts[0] || ts;
      return {
        text: formatted,
        title: startAt ? `Started ${formatDateTime(startAt)}` : "",
        longRun: Boolean(elapsed.longRun),
      };
    }
  }
  return {
    text: formatAge(ts),
    title: ts ? formatDateTime(ts) : "",
    longRun: false,
  };
}

function phoneRunDetailItem(r, body, { omitTaskId = "", showResume = true, failureInHeader = false } = {}) {
  const ts = r.finished_at || r.started_at || r.scheduled_at || r.created_at;
  const workspace = r.workspace_id || getWorkspace();
  const jobLink = bindRunLink(
    el("a", { class: "run-phone-run-job", text: r.job_id }),
    r.run_id,
    { workspace },
  );
  const runIdBtn = makeCopyButton(r.run_id, { class: "run-id", description: "Copy run ID" });
  const lineageNodes = [];
  if (r.retry_source_run_id) {
    const sourceId = r.retry_source_run_id;
    const link = el("a", { class: "run-lineage", text: `from ${sourceId}`, title: `Open source run ${sourceId}` });
    bindRunLink(link, sourceId, { workspace });
    lineageNodes.push(link);
  }
  const resumedAsId = resumedRunIdsBySource.get(runIdentity(r));
  if (resumedAsId) {
    const link = el("a", { class: "run-lineage resumed-as", text: `resumed as ${resumedAsId}`, title: `Open resumed run ${resumedAsId}` });
    bindRunLink(link, resumedAsId, { workspace });
    lineageNodes.push(link);
  }
  const extraTasks = omitTaskId
    ? runTaskIds(r).some((id) => id !== omitTaskId) ? runTaskLinks(r, { omit: omitTaskId }) : null
    : (runTaskIds(r).length > 0 ? runTaskLinks(r) : null);
  const actions = [];
  if (runIsCancellable(r)) actions.push(buildCancelRunButton(r, body));
  if (showResume && runIsResumable(r)) actions.push(buildResumeRunButton(r, body));
  const failedAt = failureInHeader ? null : (runIsResumable(r) ? runFailedAtCell(r) : null);

  return el("div", { class: "run-phone-run" }, [
    el("div", { class: "run-phone-run-top" }, [
      jobLink,
      stateCell(r.state),
    ]),
    el("div", { class: "run-phone-run-id-row" }, [
      runIdBtn,
      ...lineageNodes,
    ]),
    el("div", { class: "run-phone-run-meta" }, [
      el("span", { class: "run-phone-run-times" }, [
        el("span", { class: "when", text: formatAge(ts), title: ts ? formatDateTime(ts) : "" }),
        el("span", { class: "run-phone-sep", text: "·", "aria-hidden": "true" }),
        runDurationCell(r),
      ]),
      actions.length ? el("span", { class: "run-actions" }, actions) : null,
    ]),
    extraTasks ? el("div", { class: "run-phone-run-tasks" }, [extraTasks]) : null,
    failedAt,
  ]);
}

function phoneEntryRow(entry, attributed, body, top) {
  const runs = entry.runs || [entry.run];
  const first = runs[0];
  const key = phoneEntryKey(entry);
  const openKeys = phoneOpenKeys(entry);
  const expanded = openKeys.some((name) => expandedPhoneEntries.has(name));
  // Runs that joined an open entry hold it open once the earlier ones leave.
  if (expanded) openKeys.forEach((name) => expandedPhoneEntries.add(name));
  const state = entry.runs ? runGroupState(runs) : first.state;
  const failed = runs.filter(runIsResumable);
  const failure = entry.runs
    ? (entry.repeatedFailure ? { run: runs[0] } : groupFailure(entry, failed, top))
    : (runIsResumable(first) ? { run: first } : null);
  const task = phoneEntryTask(entry);
  const leadRun = entry.runs
    ? ((failure && failure.run && !entry.inFlight) ? failure.run : latestStartedRun(runs))
    : first;
  const titleText = task && task.title
    ? task.title
    : (task && task.id ? task.id : (leadRun.job_id || first.run_id));
  const timeInfo = phoneEntryTime(runs, state);
  const quickResumeRun = failure && failure.run && runIsResumable(failure.run)
    ? failure.run
    : (failed[0] || null);

  const metaParts = [];
  const pushMeta = (node) => {
    if (!node) return;
    if (metaParts.length > 0) metaParts.push(el("span", { class: "run-phone-sep", text: "·", "aria-hidden": "true" }));
    metaParts.push(node);
  };
  if (task && task.id && task.title) {
    pushMeta(el("span", { class: "run-phone-task-id", text: task.id }));
  }
  if (task) {
    const shortStep = pipelineShortName(leadRun.job_id) || leadRun.job_id;
    const stepLabel = runs.length > 1 ? `${shortStep} +${runs.length - 1}` : shortStep;
    pushMeta(el("span", { class: "run-phone-step", text: stepLabel }));
  } else if (runs.length > 1) {
    pushMeta(el("span", { class: "run-phone-step", text: `+${runs.length - 1}` }));
  }
  const failedStepId = runFilter === "failed" && failure
    ? (failure.run ? (runFailure(failure.run)?.stepId || "") : (failure.cause?.step || ""))
    : "";
  // Under Failed, omit the redundant "failed" word when the failing step is
  // shown (keeping timeout/interrupted visible so operators see why it stopped).
  const showStateWord = state !== "running" && !(runFilter === "failed" && state === "failed" && failedStepId);
  if (showStateWord) {
    const stateNode = el("span", { class: "run-phone-state-word", text: state });
    stateNode.dataset.state = state;
    pushMeta(stateNode);
  }
  if (failedStepId) {
    pushMeta(el("span", { class: "run-phone-failed-step", text: failedStepId }));
  }
  if (attributed) {
    const wsName = first.workspace_name || first.workspace_id;
    if (wsName) pushMeta(el("span", { class: "run-phone-workspace", text: wsName }));
  }

  const detailId = phoneSafeId(key);
  const metaId = `${detailId}-meta`;
  const dot = el("span", { class: "run-phone-dot" },
    !showStateWord ? [el("span", { class: "visually-hidden", text: `${state} ` })] : []);
  dot.dataset.state = state;
  if (showStateWord) dot.setAttribute("aria-hidden", "true");

  const toggle = el("button", { class: "run-phone-toggle" }, [
    dot,
    el("span", { class: "run-phone-title", text: titleText }),
  ]);
  const describedBy = [];
  const timeNode = el("span", { class: "run-phone-time", text: timeInfo.text, title: timeInfo.title }, [
    timeInfo.longRun ? el("span", { class: "long-run-flag", text: "!", title: "Long run" }) : null,
  ]);
  timeNode.id = `${detailId}-time`;
  describedBy.push(timeNode.id);

  let metaNode = null;
  if (metaParts.length > 0) {
    metaNode = el("span", { class: "run-phone-meta" }, metaParts);
    metaNode.id = metaId;
    describedBy.push(metaId);
  }
  if (describedBy.length > 0) toggle.setAttribute("aria-describedby", describedBy.join(" "));

  const headChildren = [toggle, timeNode, metaNode];
  if (quickResumeRun) {
    headChildren.push(el("span", { class: "run-phone-quick-action" }, [buildResumeRunButton(quickResumeRun, body)]));
  }
  const head = el("div", {
    class: `run-phone-head${quickResumeRun ? " has-action" : ""}${metaNode ? "" : " no-meta"}`,
  }, headChildren);

  const detail = el("div", { class: "run-phone-detail", id: detailId });
  detail.hidden = !expanded;
  if (expanded) {
    if (task && task.id) {
      const taskLink = el("a", { class: "run-phone-task-link" }, [
        el("span", { class: "run-task-id", text: task.id }),
        task.title ? el("span", { class: "run-phone-task-full-title", text: task.title }) : null,
      ]);
      bindTaskLink(taskLink, task.id, { workspace: first.workspace_id || getWorkspace() });
      detail.appendChild(el("div", { class: "run-phone-detail-task" }, [taskLink]));
    }
    if (entry.repeatedFailure && runs.length > 1) {
      const oldest = runs[runs.length - 1];
      const latest = runs[0];
      const firstAt = oldest.finished_at || oldest.started_at || oldest.scheduled_at || oldest.created_at;
      const lastAt = latest.finished_at || latest.started_at || latest.scheduled_at || latest.created_at;
      detail.appendChild(el("div", {
        class: "run-failure-range",
        text: `${runs.length} identical failures · ${formatDateTime(firstAt)} – ${formatDateTime(lastAt)}`,
      }));
    }
    if (failure && failure.cause && !failure.run) {
      detail.appendChild(rootCauseFailedAtCell(failure.cause));
    }
    const omitTaskId = task && task.id ? task.id : "";
    for (const r of runs) {
      // A single failed run keeps Resume on its header; multi-run groups show
      // each run's own Resume button inside so every run is actionable.
      const showResume = runs.length > 1 || r !== quickResumeRun;
      detail.appendChild(phoneRunDetailItem(r, body, { omitTaskId, showResume }));
    }
  }

  const wrapper = el("div", {
    class: `run-phone-entry${expanded ? " is-open" : ""}`,
  }, [head, detail]);
  wrapper.dataset.key = `phone-entry-${key}`;
  wrapper.dataset.rovingRow = "";
  toggle.dataset.rowFocus = "";
  makeDisclosure(head, toggle, {
    expanded,
    controls: detailId,
    onToggle: () => {
      openKeys.forEach((name) => {
        if (expanded) expandedPhoneEntries.delete(name);
        else expandedPhoneEntries.add(name);
      });
      renderRuns(currentRuns());
    },
  });

  const runSigs = runs.map((r) => {
    const id = runIdentity(r);
    const { durationMs, isLive } = runDurationInfo(r);
    const friction = runFriction(r);
    const ts = r.finished_at || r.started_at || r.scheduled_at || r.created_at;
    return [
      id, ts, formatAge(ts), r.state, fmtDuration(durationMs), isLive ? "1" : "0",
      friction.longRun ? "1" : "0", r.retry_source_run_id || "",
      resumedRunIdsBySource.get(id) || "",
      cancelRequestsInFlight.has(id) ? "1" : "0",
      resumeRequestsInFlight.has(id) ? "1" : "0",
      replayRequestsInFlight.has(id) ? "1" : "0",
      runFailureHash(r), JSON.stringify(r.tasks), JSON.stringify(r.task_ids),
    ].join(":");
  }).join("|");
  wrapper.dataset.hash = `phone-${key}-${expanded}-${attributed}-${runFilter}-${timeInfo.text}-${timeInfo.longRun}-${runSigs}`;
  return wrapper;
}

export function renderRuns(runs) {
  if (!panelCanRender("runs-body")) return;
  bindPhoneRunsMedia();
  const body = $("runs-body");
  enableRovingRows(body);
  const phone = isPhoneRunsLayout();
  const frag = document.createDocumentFragment();
  const unavailable = hasCtx("getRunSourcesUnavailable") ? _runsCtx.getRunSourcesUnavailable() : [];
  const meta = hasCtx("getRunsMeta") ? _runsCtx.getRunsMeta() : null;
  const attributed = !(hasCtx("getHistoryWorkspace") && _runsCtx.getHistoryWorkspace())
    && (runs || []).some((run) => !!run.workspace_id);
  const loading = runsAreLoading(runs, meta);
  const filtered = (runs || []).filter(runMatchesFilter);
  const sorted = sortedRunsForDisplay(filtered);
  const top = sorted;
  if ($("runs-count")) {
    $("runs-count").textContent = loading ? "…"
      : runFilter === "running" ? formatInFlightCount(top, meta)
        : formatRunCount(top.length, (runs || []).length, meta);
  }
  frag.appendChild(runsToolbar(phone));
  const replica = hasCtx("getHistoryWorkspace") ? _runsCtx.getHistoryWorkspace() : "";
  if (replica) frag.appendChild(el("div", { class: "runs-scope-note", text: `Replica workspace: ${replica}` }));
  const scopeNote = runsScopeNote();
  if (scopeNote) frag.appendChild(scopeNote);
  if (cancelNotice) {
    frag.appendChild(buildCancelNotice(cancelNotice, () => {
      cancelNotice = null;
      renderRuns(hasCtx("getLastRuns") ? _runsCtx.getLastRuns() : runs);
    }));
  }
  if (runActionError) {
    const errorNode = runActionErrorNode(runActionError.build, () => {
      runActionError = null;
      renderRuns(currentRuns());
    });
    errorNode.dataset.hash = runActionError.hash;
    frag.appendChild(errorNode);
  }
  const unavailableNode = unavailableSourcesNode(unavailable);
  if (unavailableNode) frag.appendChild(unavailableNode);
  const limitNote = loading ? null : runsLimitNote(meta);
  if (limitNote && !phone) frag.appendChild(limitNote);
  if (loading) {
    frag.appendChild(runsLoadingSkeleton());
    syncNodes(body, Array.from(frag.children));
    return;
  }
  if (top.length === 0) {
    frag.appendChild(el("div", { class: "empty-state" }, [
      el("div", { class: "icon", text: "✧" }),
      el("div", { class: "text", text: runsEmptyText() }),
    ]));
    syncNodes(body, Array.from(frag.children));
    return;
  }
  if (phone) {
    for (const entry of groupRunsForDisplay(top)) {
      frag.appendChild(phoneEntryRow(entry, attributed, body, top));
    }
    if (limitNote) frag.appendChild(limitNote);
    if (top.some((run) => runFriction(run).unavailable)) frag.appendChild(frictionUnavailableNode());
    syncNodes(body, Array.from(frag.children));
    return;
  }
  const headerCells = [
    runHeaderCell("State", "state"),
    attributed ? el("span", { class: "runs-workspace-header", text: "Workspace" }) : null,
    runHeaderCell("Job", "job"),
    runHeaderCell("Task", "task"),
    runHeaderCell("Run ID", "run_id"),
    runHeaderCell("When", "when"),
    runHeaderCell("Duration", "duration", { class: "duration", style: { textAlign: "right" } }),
    el("span", { class: "run-actions-header", text: "Actions", style: { textAlign: "right" } }),
  ];
  const header = el("div", { class: `runs-row runs-header col-head${attributed ? " workspace-attributed" : ""}` }, headerCells);
  header.dataset.key = "runs-header";
  header.dataset.hash = `header-${runSort.key}-${runSort.dir}-${attributed ? "workspace" : "scoped"}`;
  frag.appendChild(header);
  for (const entry of groupRunsForDisplay(top)) {
    if (!entry.runs) {
      frag.appendChild(runRow(entry.run, attributed, body));
      continue;
    }
    const groupState = runGroupState(entry.runs);
    // Current actions stay on their own run rows. A repeated failure group
    // is chronological, so only its newest failure stands above its history.
    const foldedRuns = entry.repeatedFailure
      ? entry.runs.slice(1)
      : entry.runs.filter((run) => !runIsCancellable(run) && !runIsResumable(run));
    const failed = entry.runs.filter(runIsResumable);
    const failure = entry.repeatedFailure ? { run: entry.runs[0] } : groupFailure(entry, failed, top);
    frag.appendChild(runGroupRow(entry, attributed, foldedRuns, failure, failed));
    for (const r of entry.runs) {
      if (expandedRunGroups.has(entry.key) || !foldedRuns.includes(r)) frag.appendChild(runRow(r, attributed, body, {
        child: true,
        groupState,
        sharedTaskInHeader: !entry.repeatedFailure && !entry.inFlight,
        failureInHeader: r === failure?.run,
        groupTaskId: entry.inFlight ? entry.taskId : "",
        groupKey: entry.inFlight ? entry.key : "",
      }));
    }
  }
  if (top.some((run) => runFriction(run).unavailable)) frag.appendChild(frictionUnavailableNode());
  syncNodes(body, Array.from(frag.children));
}

export {
  runIsCancellable,
  runIsResumable,
  buildCancelRunButton,
  buildReplayRunButton,
  buildResumeRunButton,
};
