// Job catalogue operations [ORB-10875, ORB-10876].

import { captureWorkspaceVisit, copyText, el, fetchJson, formatDayHeading, hostWriteRefusal, isAggregateView, pinnedInfoHint, postJson, requestPanel, relativeTime, setBadgeDescription, setRailCountText, submissionNoticeLines } from './common.js';

import {
  $,
  controlReason,
  cronText,
  routineScheduleText,
  durationText,
  explainUnavailable,
  feedback,
  noteCronZone,
  operationCell,
  operationColumns,
  operationDetails,
  operationGroup,
  operationsState,
  outcomeDot,
  pendingOperations,
  registerOperationsReset,
  runLink,
  runOperation,
  selectedWorkspace,
  selectionSnapshot,
  time,
  withInactivePlugins,
  workspaceSelectionReason
} from './operations-shared.js';
import { holdRowFocus, listPair, listRow, phoneRows } from './list-row.js';
import { jobIdFromTarget, scopedRoutines, updateRoutineFailureBadge } from './operations-routines.js';

// ---------------------------------------------------------------------------
// Jobs. The catalogue is projected from routine targets and recent runs,
// filtered to the jobs the server reports as manual-runnable
// (`manual_runnable` from /api/jobs, backed by
// supports_no_input_submission). Delivery and other child-only or
// task-input jobs never appear there; their runs stay in History.

const JOB_RUN_LIMIT = 100;
const JOBS_CATALOGUE_HINT = `Catalogue projected from routine targets and the last ${JOB_RUN_LIMIT} runs.`;

function ensureJobsCatalogueHint() {
  const title = document.querySelector("#jobs-panel > header > span:first-child");
  if (!title || document.getElementById("jobs-catalogue-hint")) return;
  const hint = pinnedInfoHint(JOBS_CATALOGUE_HINT, { id: "jobs-catalogue-hint-text", label: "About jobs catalogue" });
  hint.id = "jobs-catalogue-hint";
  title.appendChild(hint);
}
export let lastJobs = null;
registerOperationsReset(() => { lastJobs = null; updateJobFailureBadges([]); });

// Monotonic request counter for /api/jobs/failure-streaks; stale or failed
// reads leave the catalogue and rail pills as they were.
let jobFailureRequest = 0;

function failureStreakText(streak) {
  const count = `${streak.truncated ? "at least " : ""}${streak.count}`;
  return `Failing: ${count} in a row since ${formatDayHeading(streak.since).replace(/^\w+, /, "")}${streak.truncated ? " or earlier" : ""}`;
}

// Agreement is claimed only for what was read: `same` covers every run,
// `partial` only the newest `errors_inspected`; `different` and `unknown`
// claim none.
function failureAgreementText(streak) {
  if (streak.error_agreement === "same") return `same error ×${streak.count}`;
  if (streak.error_agreement === "partial") return `same error in latest ${streak.errors_inspected}`;
  return null;
}

function failureStreakSummary(streak) {
  const agreement = failureAgreementText(streak);
  return `${streak.job_id}: ${failureStreakText(streak)}${agreement ? ` (${agreement})` : ""}`;
}

// The Jobs rail pill counts the failing jobs. It sits beside the pending/running
// volume count and is display only, visible from every tab.
export function updateJobFailureBadges(failing) {
  jobFailureRequest += 1;
  const jobs = failing || [];
  const node = $("rail-count-jobs-failing");
  if (!node) return;
  node.hidden = jobs.length === 0;
  if (jobs.length) setRailCountText(node, `${jobs.length} failing`, String(jobs.length));
  else node.textContent = "";
  setBadgeDescription(node, jobs.length ? `${jobs.map(failureStreakSummary).join("; ")}. See Jobs › Catalogue.` : "");
}

// Keep the rail pill true from every tab, including before Jobs is opened.
// The dashboard chooses when to call this; Analytics › Metrics reuses the
// last scoped count between arrivals. A reply from an earlier host or
// workspace visit must not restore a stale count. Returns false only when
// this visit's read failed, so the caller can retry it.
export async function peekJobFailures(read = null) {
  if (isAggregateView() || !selectedWorkspace()) {
    updateJobFailureBadges([]);
    return true;
  }
  const visit = captureWorkspaceVisit();
  const request = ++jobFailureRequest;
  try {
    const payload = await (read || fetchJson("/api/jobs/failure-streaks"));
    if (visit.isCurrent() && request === jobFailureRequest) updateJobFailureBadges(payload?.failing);
    return true;
  } catch (_) {
    // Failed read: leave rail pills as they were (unknown, not zero).
    return false;
  }
}

// The warning on a catalogue row: how long it has failed, whether it is one
// error or several, the latest error and a link to the newest failed run.
function jobFailureBadge(streak, workspaceId) {
  const badge = el("div", { class: "job-failure-notice", role: "status" }, [
    el("strong", { class: "job-failure-title", text: failureStreakText(streak), title: time(streak.since) }),
    el("span", { class: "job-failure-kind", text: failureAgreementText(streak) || (streak.error_agreement === "unknown" ? "error unknown" : "errors vary") }),
    streak.latest_error ? el("span", { class: "job-failure-error mono", text: streak.latest_error, title: streak.latest_error }) : null,
    runLink(streak.latest_run_id, workspaceId, "Latest failed run"),
  ].filter(Boolean));
  badge.dataset.failureCount = String(streak.count);
  return badge;
}

function jobFamily(jobId) {
  if (/sweep|gc|pilot|triage|scheduler/.test(jobId)) return "sweep";
  return "other";
}

// Server-reported runnability: /api/jobs entries carry `manual_runnable`
// (alias `supports_no_input_submission`). Unknown jobs are not runnable.
function manualRunnableIds(catalogJobs) {
  const ids = new Set();
  for (const job of Array.isArray(catalogJobs) ? catalogJobs : []) {
    const runnable = job?.manual_runnable ?? job?.supports_no_input_submission ?? job?.run_available;
    if (runnable === true) ids.add(job.job_id || job.name);
  }
  return ids;
}

function jobCatalog(routinesPayload, runs, workspaceName, catalogJobs) {
  const runnable = manualRunnableIds(catalogJobs);
  const catalog = new Map();
  const entry = (jobId) => {
    if (!runnable.has(jobId)) return null;
    if (!catalog.has(jobId)) catalog.set(jobId, { id: jobId, routines: [], runs: [], running: 0, lastRun: null });
    return catalog.get(jobId);
  };
  for (const routine of routinesPayload?.routines || []) {
    if (routine.source !== workspaceName) continue;
    const jobId = jobIdFromTarget(routine.target);
    if (jobId) entry(jobId)?.routines.push(routine);
  }
  const sorted = [...runs].sort((a, b) => new Date(b.created_at || 0) - new Date(a.created_at || 0));
  for (const run of sorted) {
    if (!run.job_id) continue;
    const job = entry(run.job_id);
    if (!job) continue;
    job.runs.push(run);
    if (run.state === "running" || run.state === "pending") job.running += 1;
    if (!job.lastRun) job.lastRun = run;
  }
  return catalog;
}

function shellQuoteJob(text) {
  return `'${text.replace(/'/g, "'\\''")}'`;
}
function shellWordJob(text) {
  return /^[A-Za-z0-9_.\/:@%+=,-]+$/.test(text) ? text : shellQuoteJob(text);
}
function jobCommand(jobId, workspace) {
  const target = workspace?.name || workspace?.id || '<workspace>';
  const targetWord = target === '<workspace>' ? target : shellWordJob(String(target));
  return `orbit run job ${shellWordJob(String(jobId))} --workspace ${targetWord}`;
}

function jobRow(job, workspace, streak) {
  const detailsKey = `job:${job.id}`;
  const last = job.lastRun;
  const command = jobCommand(job.id, workspace);
  const key = `job:run:${workspace.id}:${job.id}`;
  const runReason = controlReason(operationsState.lastOperations, "job_run");
  const pending = pendingOperations.has(key);
  const run = el("button", { class: "operation-button primary job-run", text: pending ? "Submitting…" : "Run ▸", "aria-description": runReason || `Run ${job.id} in ${workspace.name}` });
  run.type = "button";
  run.disabled = Boolean(runReason) || pending;
  run.addEventListener("click", () => {
    if (runReason) return;
    const selection = selectionSnapshot();
    runOperation({
      selection, key, feedbackId: "job-operation-feedback",
      pending: `Submitting ${job.id}…`,
      failure: `Could not run ${job.id}`,
      render: () => { if (lastJobs) renderJobs(lastJobs); },
      request: () => postJson(`/api/jobs/${encodeURIComponent(job.id)}/run`, {}),
      refresh: fetchAndRenderJobs,
      success: (result) => [`Run ${result.run_id} ${result.state} for ${result.job_id}.`, ...submissionNoticeLines(result)].join("\n"),
    });
  });
  const scheduledBy = job.routines.length
    ? job.routines.map((routine) => {
      const cadence = routine.trigger?.deliveries_landed ? "on delivery"
        : routine.trigger?.state ? "on task change"
        : routine.trigger?.condition ? routineScheduleText(routine)
        : cronText(routine.cron, routine.next_evaluation?.at || routine.next_due);
      const chip = el("a", { class: "badge", "data-tone": routine.enabled ? null : "unknown", text: `${routine.name} · ${cadence}${routine.enabled ? "" : " · paused"}` });
      chip.href = "#operations/routines";
      return chip;
    })
    : [el("span", { class: "operation-cell-main muted", text: "manual only" })];
  const lastCell = last
    ? [
      el("span", { class: "operation-cell-main operation-outcome" }, [
        outcomeDot(last.state),
        el("span", { text: `${last.state} ${relativeTime(last.finished_at || last.started_at || last.created_at) || ""}`.trim(), title: time(last.finished_at || last.started_at || last.created_at) }),
      ]),
      el("span", { class: "operation-cell-sub" }, [
        durationText(last.duration_ms) ? el("span", { class: "mono", text: durationText(last.duration_ms) }) : null,
        runLink(last.run_id, workspace?.id),
      ].filter(Boolean)),
    ]
    : [el("span", { class: "operation-cell-main muted", text: "no recent run" })];
  const copy = el("button", { class: "operation-button secondary", text: "Copy command", "aria-description": "Copy the CLI command" });
  copy.type = "button";
  copy.addEventListener("click", async () => {
    copy.textContent = (await copyText(command)) ? "Copied" : "Copy failed";
    setTimeout(() => { copy.textContent = "Copy command"; }, 1500);
  });
  const recent = job.runs.slice(0, 5);
  const commandRow = el("div", { class: "operation-command" }, [el("code", { class: "mono", text: command }), copy]);
  const recentList = recent.length
    ? el("ul", { class: "operation-recent-runs" }, recent.map((run) => el("li", {}, [
      outcomeDot(run.state),
      runLink(run.run_id, workspace?.id),
      el("span", { class: "muted", text: `${run.state} · ${relativeTime(run.finished_at || run.started_at || run.created_at) || ""}${durationText(run.duration_ms) ? ` · ${durationText(run.duration_ms)}` : ""}`, title: time(run.finished_at || run.started_at || run.created_at) }),
    ])))
    : null;
  const note = el("p", { class: "operation-control-note", text: "Run submits without extra input." });
  // The phone form: job and last run, then what schedules it and what runs now.
  if (phoneRows.matches) {
    const age = last ? relativeTime(last.finished_at || last.started_at || last.created_at) : null;
    const row = listRow({
      key: `job:${workspace.id}:${job.id}`,
      title: job.id,
      mono: true,
      figure: last ? [outcomeDot(last.state), el("span", { text: `${last.state} ${age || ""}`.trim() })] : el("span", { class: "muted", text: "no recent run" }),
      facts: [job.running ? `${job.running} running` : "idle", scheduledBy.map((node) => node.textContent).join(", ")],
      alert: streak ? jobFailureBadge(streak, workspace?.id) : null,
      body: [
        el("div", { class: "list-row-actions" }, [explainUnavailable(run, runReason)]),
        note,
        job.routines.length ? listPair("Scheduled by", scheduledBy) : null,
        commandRow,
        recentList,
      ],
    });
    row.classList.add("job-card", jobFamily(job.id));
    row.dataset.job = job.id;
    return row;
  }
  const card = el("article", { class: `operation-row job-card ${jobFamily(job.id)}` });
  card.dataset.job = job.id;
  card.append(...[
    el("div", { class: "operation-row-head" }, [
      operationCell("Job", [
        el("div", { class: "operation-identity" }, [el("strong", { class: "mono", text: job.id })]),
      ], "operation-cell-identity"),
      operationCell("Scheduled by", [el("span", { class: "operation-chips" }, scheduledBy)]),
      operationCell("Last run", lastCell),
      operationCell("Active", [el("span", { class: `operation-cell-main mono${job.running ? " live" : " muted"}`, text: job.running ? `${job.running} running` : "idle" })]),
      operationCell("", [explainUnavailable(run, runReason)], "operation-cell-action"),
    ]),
    streak ? jobFailureBadge(streak, workspace?.id) : null,
    operationDetails(detailsKey, [commandRow, note, recentList]),
  ].filter(Boolean));
  return card;
}

export function renderJobs(payload) {
  ensureJobsCatalogueHint();
  // A workspace change clears the cache mid-flight; a repaint then has
  // nothing to draw and must not dereference the cleared payload.
  if (!payload) return;
  lastJobs = payload;
  const body = $("jobs-body");
  const count = $("jobs-count");
  if (!body) return;
  const restoreRowFocus = holdRowFocus(body);
  body.textContent = "";
  const workspace = selectedWorkspace();
  const selectionReason = workspaceSelectionReason();
  if (selectionReason || !workspace) {
    body.appendChild(el("div", { class: "operations-readonly-note", text: selectionReason || "Select a workspace to list its jobs." }));
    body.appendChild(el("div", { class: "empty-state", text: "Select a workspace to list its jobs." }));
    count.textContent = "read-only";
    return;
  }
  // A host that refuses writes still lists its jobs; Run says why it is off.
  const hostRefusal = hostWriteRefusal();
  if (hostRefusal) body.appendChild(el("div", { class: "operations-readonly-note", text: hostRefusal }));
  const runs = Array.isArray(payload.runs?.items) ? payload.runs.items : Array.isArray(payload.runs) ? payload.runs : [];
  const catalog = jobCatalog(operationsState.lastOperations, runs, workspace.name, payload.catalogJobs);
  const failing = new Map((payload.failures?.failing || []).map((streak) => [streak.job_id, streak]));
  if (catalog.size === 0) {
    body.appendChild(el("div", { class: "empty-state", text: "No manually runnable job has been referenced by a routine or run in this workspace recently." }));
  } else {
    const jobs = [...catalog.values()].sort((a, b) => a.id.localeCompare(b.id));
    const groups = [
      ["accent", "Sweeps", "housekeeping and intake · safe to run by hand", jobs.filter((job) => jobFamily(job.id) === "sweep")],
      ["", "Other", "", jobs.filter((job) => jobFamily(job.id) === "other")],
    ];
    const columns = ["Job", "Scheduled by", "Last run", "Active", ""];
    for (const [tone, title, hint, members] of groups) {
      if (!members.length) continue;
      const group = operationGroup(tone, title, members.length, hint);
      if (!phoneRows.matches) group.appendChild(operationColumns(columns));
      for (const job of members) group.appendChild(jobRow(job, workspace, failing.get(job.id)));
      body.appendChild(group);
    }
  }
  restoreRowFocus();
  // The running figure describes the listed jobs, matching their Active column.
  // Delivery and other non-runnable runs in flight are counted in Jobs › History › Running.
  const listedRunning = [...catalog.values()].reduce((sum, job) => sum + job.running, 0);
  $("jobs-count").textContent = `${catalog.size} job${catalog.size === 1 ? "" : "s"} · ${listedRunning} running · ${workspace.name}`;
}

phoneRows.addEventListener("change", () => {
  if (lastJobs) renderJobs(lastJobs);
});

export function fetchAndRenderJobs({ routinesRead = null } = {}) {
  if (!selectedWorkspace()) {
    return requestPanel("jobs-body", "unselected", () => Promise.resolve({ runs: [] }), renderJobs, "jobs-count");
  }
  return requestPanel("jobs-body", "jobs",
    () => Promise.all([
      // The chrome peek and catalogue use the same payload unless this view
      // explicitly requests the wider plugin-off inventory.
      routinesRead && withInactivePlugins("/api/routines") === "/api/routines"
        ? routinesRead : fetchJson(withInactivePlugins("/api/routines")),
      fetchJson(`/api/job-runs?limit=${JOB_RUN_LIMIT}`),
      // The streak read must not take the catalogue down with it.
      fetchJson("/api/jobs/failure-streaks").catch(() => null),
      // Server-reported runnability decides which jobs the catalogue shows.
      fetchJson("/api/jobs"),
    ]).then(([routines, runs, failures, catalogJobs]) => ({ routines, runs, failures, catalogJobs })),
    (payload) => {
      // Only a fresh catalogue read adopts its routines snapshot. A repaint
      // from cached jobs must retain a newer Routines readback.
      operationsState.lastOperations = payload.routines;
      noteCronZone(operationsState.lastOperations);
      updateRoutineFailureBadge(scopedRoutines(operationsState.lastOperations));
      if (payload.failures) updateJobFailureBadges(payload.failures.failing);
      renderJobs(payload);
    }, "jobs-count");
}
