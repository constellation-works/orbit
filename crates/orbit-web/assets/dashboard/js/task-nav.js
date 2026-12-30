// Orbit dashboard task list navigation: row selection, the task page, pins, the hash, filters.

import { ALL_WORKSPACES_TOKEN, captureWorkspaceVisit, getSelectedWorkspaces, getWorkspace, isWorkspaceListReady, onBeforeScopeRestore, onWorkspaceChange, onWorkspaceNamesChange, panelCanRender, persistScopeToUrl, rememberWorkspace, setSelectedWorkspaces, setWorkspace, el, fetchJson, isAggregateView, copyText, workspaceCatalogEntries, workspaceColor, workspaceDisplayName } from './common.js';
import { $, GROUP_ORDER, PHONE_SHEET_QUERY, taskState, onDecisionAnswered, rerender, taskList, activeStatusSet, setActiveStatuses, statusOrder, refreshTasks, defaultActiveStatuses, tasksMeta, aggregateRefusalTitle, taskDetailPath, taskDispatchIdentity, isSelectedTask, isSmallViewport, isTaskPaneCovered, isTaskPaneVisible, STATUS_LABELS } from './task-shared.js';
import { applyUpdatedTask, forgetTaskDetailLoad, mergeTaskRecord, noteTaskRead, taskDetailSnapshot } from './task-data.js';
import * as taskReadiness from './task-readiness.js';
import { humanCrewFor, isOpenTask, isMyWorkTask, loadAggregateCrews, myWorkCrewNames } from './task-crew.js';
import { recordRoutedHref } from './router.js';
import { quickFilterActive, quickFilterMatches } from './task-quick-filter.js';

// Advances whenever `taskState.openTaskId` changes, so a pin read for a task
// the hash no longer names is dropped.
let openTaskGeneration = 0;
let returningFromPage = false;

export function stopRowInteraction(node) {
  for (const eventName of ["pointerdown", "mousedown", "click", "keydown"]) {
    node.addEventListener(eventName, (event) => event.stopPropagation());
  }
}

// The "not ready" chip narrows the loaded page to proposed and backlog tasks
// with a blocking readiness gap. Readiness is derived per task rather than
// stored, so it filters here instead of in the server's page query.
let notReadyOnly = false;
let pilotWarningsOnly = false;
export function taskPilotWarningsFilter() { return pilotWarningsOnly; }
// "My work" keeps tasks assigned to the viewer's human crew (every human crew
// when the server could not tell whose browser this is): operator work no
// drain picks up. The chip shows only when the workspace has a human crew.
let myWorkOnly = false;
// "Waiting on you": open human-crew tasks plus tasks with open decisions.
let waitingOnly = false;
// "Waiting for you": tasks whose pull request needs only the operator's yes.
let waitingForYouOnly = false;
let waitingDecisionTaskIds = null;
let waitingFetchAt = 0;
let waitingFetchPending = false;
// Advances whenever the cached ids stop being trustworthy (a workspace switch or
// an answered decision), so a read that began before it is dropped and redone.
let waitingGeneration = 0;
// Whether a filter only the browser applies (Not ready, My work, Waiting on
// you, Waiting for you) narrows the loaded rows. The server's section totals do not count it.
export function browserTaskFilterActive() { return notReadyOnly || myWorkOnly || waitingOnly || waitingForYouOnly; }
export function taskWaitsOnYou(t) {
  if (!isOpenTask(t)) return false;
  if (Array.isArray(t.open_decisions) && t.open_decisions.length) return true;
  if (waitingDecisionTaskIds && waitingDecisionTaskIds.has(t.id)) return true;
  return Boolean(humanCrewFor(t));
}
function waitingCountFromTasks(context) {
  return taskList(context).filter(taskWaitsOnYou).length;
}
// Derived from the live task list on every paint, never cached at fetch time: a
// count stored when /api/decisions answered went stale for the 15 s throttle
// whenever the task list changed after it (a human-crew task arriving in a
// later poll read as 0). Open decisions for tasks outside the loaded list still
// count, by id. A cached id for a task the list shows counts only while that task
// is open, so a failed read that keeps the ids cannot count a settled task.
function waitingCountNow(context) {
  if (isAggregateView() || !waitingDecisionTaskIds) return waitingCountFromTasks(context);
  const tasks = taskList(context);
  const listed = new Map(tasks.map((t) => [t.id, t]));
  const ids = new Set(tasks.filter(taskWaitsOnYou).map((t) => t.id));
  for (const id of waitingDecisionTaskIds) {
    const live = listed.get(id);
    if (!live || isOpenTask(live)) ids.add(id);
  }
  return ids.size;
}
// The cache holds the ids of the workspace and moment it was read; forget it so
// the next chip refresh reads /api/decisions again.
function invalidateWaitingDecisions() {
  waitingGeneration += 1;
  waitingFetchAt = 0;
}
function resetWaitingDecisions() {
  invalidateWaitingDecisions();
  waitingDecisionTaskIds = null;
}
onWorkspaceChange(resetWaitingDecisions);
onDecisionAnswered(invalidateWaitingDecisions);
function sameIds(a, b) {
  return Boolean(a) && Boolean(b) && a.size === b.size && [...a].every((id) => b.has(id));
}
// The open decisions as board summaries: read from local records, so the
// chip never waits on candidate or forge evidence. A server that predates the
// board projection refuses it (400); that host answers the full listing.
let waitingBoardProjection = true;
async function fetchWaitingDecisions(visit) {
  if (waitingBoardProjection) {
    try {
      return await fetchJson(visit.path("/api/decisions?projection=board"));
    } catch (error) {
      if (error?.status !== 400) throw error;
      waitingBoardProjection = false;
    }
  }
  return fetchJson(visit.path("/api/decisions"));
}
onWorkspaceChange(() => { waitingBoardProjection = true; });
// Throttled: callers on every chip refresh may call it freely.
async function refreshWaitingCount(context) {
  if (!isWorkspaceListReady() || (!getWorkspace() && !isAggregateView())) return;
  if (waitingFetchPending || Date.now() - waitingFetchAt < 15000) return;
  // Federated/aggregate: loaded tasks already carry open_decisions and crew,
  // so count locally — a workspace-spanning /api/decisions read has no scope.
  if (isAggregateView()) { waitingDecisionTaskIds = null; waitingFetchAt = Date.now(); renderChips(context); return; }
  waitingFetchPending = true;
  const generation = waitingGeneration;
  let redo = false;
  let changed = false;
  try {
    const visit = captureWorkspaceVisit();
    const payload = await fetchWaitingDecisions(visit);
    if (!visit.isCurrent() || generation !== waitingGeneration) { redo = true; return; }
    const items = Array.isArray(payload?.items) ? payload.items : [];
    const ids = new Set(items.map((r) => r && r.task_id).filter(Boolean));
    changed = !sameIds(ids, waitingDecisionTaskIds);
    waitingDecisionTaskIds = ids;
    waitingFetchAt = Date.now();
  } catch {
    if (generation !== waitingGeneration) redo = true;
    else waitingFetchAt = Date.now();
  } finally {
    waitingFetchPending = false;
    // Rows filtered by the old ids repaint; otherwise only the chip changes.
    if (changed && waitingOnly) rerender(context); else renderChips(context);
    if (redo) refreshWaitingCount(context);
  }
}

// `quick: false` leaves out the Shift-Shift quick filter, for the rows it narrows.
export function filterTasks(tasks, context, { quick = true } = {}) {
  const activeStatuses = activeStatusSet(context);
  const quickNarrows = quick && quickFilterActive();
  return tasks.filter((t) => {
    if (!activeStatuses.has(t.status)) return false;
    if (notReadyOnly && !taskReadiness.isNotReady(t)) return false;
    if (pilotWarningsOnly && !taskReadiness.pilotWarnings(t).length) return false;
    if (myWorkOnly && !isMyWorkTask(t)) return false;
    if (waitingOnly && !taskWaitsOnYou(t)) return false;
    if (waitingForYouOnly && !taskReadiness.isWaitingForYou(t)) return false;
    if (quickNarrows && !quickFilterMatches(t)) return false;
    return true;
  });
}

export async function copyTaskIdWithNotice(taskId, context) {
  const copied = await copyText(taskId);
  taskState.taskActionNotice = `${taskId} is not in the filtered task list; ${copied ? "copied ID" : "could not copy the ID"}`;
  rerender(context);
}

function findTaskRow(taskId) {
  return Array.from(document.querySelectorAll("#tasks-body .row"))
    .find((row) => row.dataset.taskId === taskId &&
      (!taskState.selectedTaskWorkspace || row.dataset.workspace === taskState.selectedTaskWorkspace)) || null;
}

export function openVisibleTask(taskId, context, { workspace = shownTaskWorkspace() } = {}) {
  // A full page has no list beside it: the link opens that task's own page,
  // whatever the list's filter hides.
  if (taskState.taskPageId) {
    if (taskState.taskPageId !== taskId || workspace !== shownTaskWorkspace()) openLinkedTaskPage(taskId, context, workspace);
    return;
  }
  // A relation names a task in the shown task's own workspace: in the
  // aggregate view another workspace can list the same id.
  const visible = filterTasks(taskList(context), context)
    .find((task) => task.id === taskId && (!workspace || !task.workspace_id || task.workspace_id === workspace));
  if (!visible) {
    copyTaskIdWithNotice(taskId, context);
    return;
  }
  selectTask(taskId, context, { workspace: visible.workspace_id || workspace });
  revealTaskRow(taskId);
}

// The workspace of the task the pane shows, when one is known.
function shownTaskWorkspace() {
  return taskState.pinnedExternalTask?.task?.workspace_id || taskState.selectedTaskWorkspace || null;
}

// Bring a row into view without moving a list that already shows it: a
// deep link centres its row, a selection only scrolls as far as it must.
export function revealTaskRow(taskId, block = "nearest") {
  requestAnimationFrame(() => {
    const row = findTaskRow(taskId);
    if (!row) return;
    row.scrollIntoView({ behavior: "smooth", block });
    row.classList.add("data-changed");
    setTimeout(() => row.classList.remove("data-changed"), 1200);
  });
}

// Select a list row: the pane moves to it. Beside the list the clicked row
// stays where the pointer left it; while the list is covered (760px and below)
// opening a task adds a history entry so Back closes it at its prior scroll.
export function selectTask(taskId, context, { anchor = null, workspace = null, replaceHistory = false } = {}) {
  const body = $("tasks-body");
  const top = anchor && typeof anchor.getBoundingClientRect === "function" ? anchor.getBoundingClientRect().top : null;
  const covered = isTaskPaneCovered();
  const wasVisible = isTaskPaneVisible();
  const push = covered && !wasVisible && !replaceHistory;
  if (push) {
    taskState.sheetReturn = { id: taskId, scrollTop: body ? body.scrollTop : 0 };
  }
  taskState.paneOpenedCovered = covered;
  taskState.pinnedExternalTask = null;
  taskState.selectedTaskId = taskId;
  const owner = taskList(context).find(task => task.id === taskId && (!workspace || task.workspace_id === workspace));
  taskState.selectedTaskWorkspace = workspace || owner?.workspace_id || getWorkspace() || null;
  setOpenTask(taskId, { push });
  rerender(context);
  if (!covered) keepRowInPlace(taskId, top);
}

function keepRowInPlace(taskId, top) {
  const body = $("tasks-body");
  const row = top == null ? null : findTaskRow(taskId);
  if (!body || !row) return;
  const delta = row.getBoundingClientRect().top - top;
  if (Math.abs(delta) >= 1) body.scrollTop += delta;
}

// Close the pane. Focus returns to the row that opened it when it was in the
// pane (or nowhere), so the keyboard resumes where the operator left the list.
export function closeTaskPane(context, { forget = false } = {}) {
  if (taskState.taskPageId) {
    leaveTaskPage(context);
    return;
  }
  const taskId = shownTaskId();
  if (!taskId) return;
  const owner = taskState.pinnedExternalTask?.task || taskList(context).find(isSelectedTask);
  const pane = $("task-detail-pane");
  const active = document.activeElement;
  const focusWasInPane = !active || active === document.body || Boolean(pane && pane.contains && pane.contains(active));
  const row = findTaskRow(taskId);
  const top = !isTaskPaneCovered() && row && typeof row.getBoundingClientRect === "function" ? row.getBoundingClientRect().top : null;
  const popSheetHistory = Boolean(window.history.state?.orbitTaskSheet) && typeof window.history?.back === "function";
  const savedScroll = taskState.sheetReturn?.scrollTop ?? null;
  taskState.paneOpenedCovered = false;
  taskState.sheetReturn = null;
  if (taskState.pinnedExternalTask && taskState.pinnedExternalTask.id === taskId) taskState.pinnedExternalTask = null;
  if (taskState.selectedTaskId === taskId) taskState.selectedTaskId = null;
  // Reopening re-reads the detail, which is also the retry for a read that
  // failed.
  if (forget) forgetTaskDetailLoad(owner || { id: taskId, workspace_id: taskState.selectedTaskWorkspace });
  if (popSheetHistory) {
    openTaskGeneration += 1;
    taskState.openTaskId = null;
    if (taskState.commentTarget && taskState.commentTarget.taskId === taskId) taskState.commentTarget = null;
    if (savedScroll != null) taskState.listRestore = { id: taskId, scrollTop: savedScroll };
    rerender(context);
    if (focusWasInPane) focusTaskRow(taskId);
    window.history.back();
    return;
  }
  if (taskState.openTaskId === taskId) setOpenTask(null, { clearSheetState: true });
  if (savedScroll != null) taskState.listRestore = { id: taskId, scrollTop: savedScroll };
  rerender(context);
  keepRowInPlace(taskId, top);
  if (focusWasInPane) focusTaskRow(taskId);
}

export function focusTaskRow(taskId) {
  const button = findTaskRow(taskId)?.querySelector?.("[data-row-focus]");
  if (button && typeof button.focus === "function") button.focus({ preventScroll: true });
}

// The task the pane holds right now: the pinned resolver result, else the
// selected row.
function shownTaskId() {
  return (taskState.pinnedExternalTask && taskState.pinnedExternalTask.id) || taskState.selectedTaskId || null;
}

// Enter the full-page view of a task. The list behind it keeps its state; the
// scroll is remembered because a hidden list loses it.
export function openTaskPage(taskId, context) {
  const body = $("tasks-body");
  taskState.taskPageReturn = { id: taskId, scrollTop: body ? body.scrollTop : 0 };
  taskState.taskPageId = taskId;
  taskState.taskPageError = null;
  taskState.focusPaneTitle = true;
  if (taskState.openTaskId !== taskId) setOpenTask(taskId);
  rerender(context);
  window.location.hash = taskPageHash(taskId);
}

// Follow a link from one full page to another task's page. The route changes
// with the state, so the address, reload and Back name the task on screen; Back
// returns to the page left, and the page has no list entry behind it.
function openLinkedTaskPage(taskId, context, workspace) {
  taskState.taskPageReturn = null;
  taskState.taskPageId = taskId;
  taskState.taskPageError = null;
  taskState.taskActionNotice = null;
  taskState.focusPaneTitle = true;
  taskState.selectedTaskId = null;
  taskState.selectedTaskWorkspace = workspace || null;
  taskState.pinnedExternalTask = null;
  taskState.pendingOpenTaskId = taskId;
  setOpenTask(taskId);
  const hash = taskPageHash(taskId);
  if (window.location.hash === hash) rerender(context);
  else window.location.hash = hash;
}

// Leave the page state; the next render restores the list where it was.
function exitTaskPageState() {
  if (!taskState.taskPageId) return;
  const back = taskState.taskPageReturn && taskState.taskPageReturn.id === taskState.taskPageId ? taskState.taskPageReturn : null;
  taskState.listRestore = { id: taskState.taskPageId, scrollTop: back ? back.scrollTop : null };
  taskState.taskPageId = null;
  taskState.taskPageReturn = null;
  taskState.taskPageError = null;
}

// Back to the list at the same selection. A page entered from the list goes
// back through history, so the browser's own Back agrees with this control; a
// page reached by a link has no list entry behind it and opens one.
function leaveTaskPage(context) {
  const taskId = taskState.taskPageId;
  if (!taskId) return;
  const fromList = Boolean(taskState.taskPageReturn && taskState.taskPageReturn.id === taskId);
  const failed = Boolean(taskState.taskPageError);
  exitTaskPageState();
  if (failed) setOpenTask(null);
  if (!fromList && isTaskPaneCovered()) taskState.paneOpenedCovered = false;
  if (!taskState.pinnedExternalTask && filterTasks(taskList(context), context).some((task) => task.id === taskId)) {
    taskState.selectedTaskId = taskId;
  }
  returningFromPage = true;
  rerender(context);
  if (fromList && typeof window.history?.back === "function") window.history.back();
  else window.location.hash = buildTasksHash(context);
}

// Task ids in a hash are untrusted input: keep only id-shaped values.
function parseOpenTaskId(value) {
  const id = (value || "").trim();
  return /^[\w.-]{1,64}$/.test(id) ? id : null;
}

// Mirror the open task into the `#tasks` hash. Beside the list the entry is
// replaced so toggling a row never adds a Back step; while the list is covered
// (`push: true`), a new entry is pushed so browser Back closes the task and
// returns to the list.
function writeOpenTaskToUrl(taskId, { push = false, clearSheetState = false } = {}) {
  const hash = window.location.hash || "";
  const split = hash.indexOf("?");
  const route = split < 0 ? hash : hash.slice(0, split);
  if (route !== "#tasks" && route !== "") return;
  if (push && typeof window.history?.pushState !== "function") return;
  if (!push && typeof window.history?.replaceState !== "function") return;
  const params = new URLSearchParams(split < 0 ? "" : hash.slice(split + 1));
  const prevState = window.history.state && typeof window.history.state === "object" ? window.history.state : {};
  // If a task was selected beside the list before narrowing (R43), the current
  // entry still carries `open=`. Strip it from the base entry before pushing
  // the covered sheet so Back always lands on the list with a distinct URL.
  if (push && params.has("open") && typeof window.history?.replaceState === "function") {
    const baseParams = new URLSearchParams(params);
    baseParams.delete("open");
    baseParams.delete("comment");
    const baseQuery = baseParams.toString();
    const baseHash = baseQuery ? `#tasks?${baseQuery}` : "#tasks";
    window.history.replaceState({ ...prevState, orbitTaskSheet: false }, "", baseHash);
  }
  if (taskId) params.set("open", taskId);
  else params.delete("open");
  const target = taskState.commentTarget;
  if (target && target.taskId === taskId) params.set("comment", String(target.number));
  else params.delete("comment");
  const query = params.toString();
  const next = query ? `#tasks?${query}` : "#tasks";
  if (push) {
    const sheetBase = stripFilterMenuState(prevState) || {};
    window.history.pushState({ ...sheetBase, orbitTaskSheet: true }, "", next);
    recordRoutedHref();
  } else if (next !== hash || (clearSheetState && prevState.orbitTaskSheet)) {
    const nextState = clearSheetState ? { ...prevState, orbitTaskSheet: false } : prevState;
    window.history.replaceState(nextState, "", next);
    recordRoutedHref();
  }
}

export function setOpenTask(taskId, options = {}) {
  openTaskGeneration += 1;
  taskState.openTaskId = taskId;
  // A comment link names one task's thread; another task drops it.
  if (taskState.commentTarget && taskState.commentTarget.taskId !== taskId) taskState.commentTarget = null;
  writeOpenTaskToUrl(taskId, options);
}

// Every path that closes a task detail goes through here so the URL stops
// naming a task the page no longer shows. A full-page task stays: the page is
// that task, and its actions repaint it in place.
export function collapseTask(taskId, workspace = null) {
  if (taskState.taskPageId === taskId) return;
  // A same-id task selected in another workspace (aggregate view) stays open.
  if (workspace && taskState.selectedTaskWorkspace && taskState.selectedTaskWorkspace !== workspace) return;
  taskState.paneOpenedCovered = false;
  taskState.sheetReturn = null;
  if (taskState.selectedTaskId === taskId) taskState.selectedTaskId = null;
  if (taskState.openTaskId === taskId) setOpenTask(null, { clearSheetState: true });
}

// Show the task a hash names, once the list that may contain it has rendered.
// A task the filter or page hides is fetched and pinned instead, so following
// a link never rewrites the saved status filters.
export function resolvePendingOpenTask(tasks, context) {
  const filtered = filterTasks(tasks, context);
  // The page's route keeps owning its task after a status edit or a refreshed
  // list drops its row. Promote its last full record to the existing pinned
  // path, which also re-reads filtered-out tasks on subsequent refreshes.
  const taskId = taskState.pendingOpenTaskId || (taskState.taskPageId && taskState.selectedTaskId === taskState.taskPageId &&
    !filtered.some(isSelectedTask) ? taskState.taskPageId : null);
  if (!taskId) return;
  taskState.pendingOpenTaskId = null;
  const workspace = taskState.taskPageId === taskId || taskState.selectedTaskId === taskId ? taskState.selectedTaskWorkspace : null;
  const listed = filtered.find(task => task.id === taskId && (!workspace || taskDispatchIdentity(task) === `${workspace}:${taskId}`));
  if (listed) {
    // A route replay for the row already selected leaves the list where it
    // is, and coming back from the full page restores the list's own scroll.
    const settled = taskState.selectedTaskId === taskId || (taskState.listRestore && taskState.listRestore.id === taskId);
    taskState.selectedTaskId = taskId;
    taskState.selectedTaskWorkspace = listed.workspace_id || getWorkspace() || null;
    taskState.pinnedExternalTask = null;
    if (!settled) revealTaskRow(taskId, "center");
  } else if (!(taskState.pinnedExternalTask && taskState.pinnedExternalTask.id === taskId)) {
    const cached = taskState.taskPageId === taskId ? taskDetailSnapshot({ id: taskId, workspace_id: taskState.selectedTaskWorkspace }) : null;
    // Retire the list selection once it becomes a pin, including while its
    // first read is pending or failed; ordinary renders must not retry it.
    if (taskState.taskPageId === taskId) taskState.selectedTaskId = null;
    if (cached) taskState.pinnedExternalTask = { task: cached, id: taskId };
    else pinOpenTask(taskId, context, tasks);
  }
}

async function pinOpenTask(taskId, context, tasks = []) {
  const visit = captureWorkspaceVisit();
  const generation = openTaskGeneration;
  const superseded = () => !visit.isCurrent() || taskState.openTaskId !== taskId || generation !== openTaskGeneration;
  try {
    // Scope the read to the owner the list already names. With no owner known
    // the aggregate view asks the server to find it from the id: an unscoped
    // read would fall back to the default workspace and can pin a different
    // task (or a false not-found) for this id, and a task the loaded list does
    // not hold (done, archived, another page) has no listed owner at all.
    const workspace = taskState.taskPageId === taskId ? taskState.selectedTaskWorkspace : null;
    const owner = (Array.isArray(tasks) ? tasks : []).find(task => task && task.id === taskId && (!workspace || task.workspace_id === workspace));
    const ownerWorkspaceId = workspace || owner?.workspace_id;
    const catalogOwner = isAggregateView() && !owner && ownerWorkspaceId
      ? workspaceCatalogEntries().find((entry) => entry && entry.id === ownerWorkspaceId)
      : null;
    const ownerMeta = owner || (catalogOwner
      ? { workspace_id: catalogOwner.id, workspace_name: catalogOwner.name, workspace_root: catalogOwner.root }
      : null);
    const ownerTask = mergeTaskRecord(ownerMeta, { id: taskId, workspace_id: ownerWorkspaceId });
    const readScope = !ownerTask.workspace_id && isAggregateView() ? { id: taskId, workspace_id: ALL_WORKSPACES_TOKEN } : ownerTask;
    const task = await fetchJson(taskDetailPath(readScope));
    if (superseded()) return;
    if (!task || task.id !== taskId) throw new Error(`${taskId} not found`);
    if (ownerTask.workspace_id && task.workspace_id && task.workspace_id !== ownerTask.workspace_id) throw new Error(`${taskId} not found`);
    const pinnedTask = mergeTaskRecord(ownerTask, task);
    taskState.pinnedExternalTask = { task: pinnedTask, id: taskId };
    noteTaskRead(pinnedTask);
    if (isAggregateView()) await loadAggregateCrews([pinnedTask]);
  } catch (error) {
    if (superseded()) return;
    taskState.taskActionNotice = error && error.status === 404
      ? `${taskId} not found`
      : `Could not open ${taskId}: ${(error && error.message) || error}`;
    // A full page has no list on screen to carry the notice.
    if (taskState.taskPageId === taskId) taskState.taskPageError = taskState.taskActionNotice;
  }
  rerender(context);
}

let pinnedRefreshInFlight = null;

// Re-read a pinned task from its owner on a list refresh or change notice.
// The pinned object is the only copy of a filtered-out task, so without this
// it stays at whatever the first open fetched. Drafts are preserved by the
// pane's draft retention; this only replaces the cached record, guarded by
// the workspace visit and the open-task generation like the first read, and
// by the starting record so a completed save wins over an older response.
export function refreshPinnedTask(context) {
  const pinned = taskState.pinnedExternalTask;
  if (!pinned || !pinned.task) return Promise.resolve();
  const taskId = pinned.id || pinned.task.id;
  if (!taskId) return Promise.resolve();
  if (pinnedRefreshInFlight && pinnedRefreshInFlight.id === taskId) return pinnedRefreshInFlight.promise;
  const visit = captureWorkspaceVisit();
  const generation = openTaskGeneration;
  const previous = pinned.task;
  const superseded = () => !visit.isCurrent() || taskState.openTaskId !== taskId || generation !== openTaskGeneration
    || !taskState.pinnedExternalTask || taskState.pinnedExternalTask.id !== taskId;
  const promise = (async () => {
    try {
      const task = await fetchJson(taskDetailPath(previous));
      if (superseded()) return;
      // Check only before applying the response: our own update also replaces
      // the pinned record, but must still reach the repaint below.
      if (taskState.pinnedExternalTask.task !== previous) return;
      if (!task || task.id !== taskId) return;
      const merged = mergeTaskRecord(previous, task);
      noteTaskRead(merged);
      taskState.pinnedExternalTask = { task: merged, id: taskId };
      applyUpdatedTask(merged, context);
      if (isAggregateView()) await loadAggregateCrews([merged]);
    } catch (error) {
      // Keep the cached copy on a failed refresh; the next refresh retries.
      if (!superseded()) noteTaskRead(previous, error);
    } finally {
      if (pinnedRefreshInFlight && pinnedRefreshInFlight.promise === promise) pinnedRefreshInFlight = null;
    }
    if (!superseded()) rerender(context);
  })();
  pinnedRefreshInFlight = { id: taskId, promise };
  return promise;
}

// Per-status counts for the chips: each section's total under the server-side
// filter, loaded or not. A status that is off was never read.
function statusCounts(context) {
  if (!panelCanRender("tasks-body")) return null;
  const sections = tasksMeta(context)?.sections;
  if (!sections) return null;
  const counts = new Map();
  for (const [status, section] of sections) counts.set(status, section.total);
  return counts;
}

// Repaints the chips and keeps the "Waiting on you" decision ids fresh.
export function refreshChips(context) {
  renderChips(context);
  if ($("task-filter")) refreshWaitingCount(context);
}

function renderChips(context) {
  const container = $("task-filter");
  if (!container) return;
  const activeStatuses = activeStatusSet(context);
  const allOn = activeStatuses.size === statusOrder(context).length;
  const counts = statusCounts(context);
  const myWorkCount = taskList(context).filter(isMyWorkTask).length;
  const waitingForYouCount = taskList(context).filter(taskReadiness.isWaitingForYou).length;
  for (const chip of container.querySelectorAll(".chip[data-status], .chip[data-role]")) {
    // Not pills: each of these is painted by its own renderer (the phone
    // trigger by renderPhoneTaskFilter), so the pill state never reaches it.
    if (chip.dataset.role === "workspaces" || chip.classList.contains("task-filter-trigger")) continue;
    const status = chip.dataset.status;
    const isAll = chip.dataset.role === "all";
    const on = chip.dataset.role === "not-ready"
      ? notReadyOnly
      : chip.dataset.role === "pilot-warnings" ? pilotWarningsOnly
      : chip.dataset.role === "waiting" ? waitingOnly
      : chip.dataset.role === "waiting-for-you" ? waitingForYouOnly
      : chip.dataset.role === "my-work" ? myWorkOnly
      : isAll ? allOn : activeStatuses.has(status);
    chip.classList.toggle("active", on);
    if (chip.dataset.role === "my-work") chip.hidden = myWorkCrewNames().length === 0 && !myWorkOnly && myWorkCount === 0;
    // ORB-10874: chip state must not rely on the active/inactive color
    // difference alone — aria-pressed exposes it to assistive tech too.
    chip.setAttribute("aria-pressed", on ? "true" : "false");
    const count = chip.querySelector(".chip-count");
    if (!count) continue;
    if (chip.dataset.role === "waiting") {
      // Updated even while its chip is hidden, unlike a status count that clears while its chip is off.
      count.textContent = String(waitingCountNow(context));
    } else if (chip.dataset.role === "waiting-for-you") {
      count.textContent = String(waitingForYouCount);
    } else if (chip.dataset.role === "my-work") {
      count.textContent = String(myWorkCount);
    } else {
      count.textContent = status && on && counts ? String(counts.get(status) || 0) : "";
      const label = chip.querySelector(".chip-label").textContent;
      chip.setAttribute("aria-label", count.textContent ? `${label}, ${count.textContent}` : label);
    }
  }
  renderPhoneTaskFilter(context, { activeStatuses, allOn, counts, myWorkCount, waitingForYouCount });
  paintWorkspaceFilter();
}

// The status filters are represented in the tasks
// hash (`#tasks?status=a,b`), mirroring the audit tab's buildAuditHash/
// applyAuditHashQuery pair, so a reload or the browser's back/forward button
// restores the same filtered view instead of resetting to the default.
export function buildTasksHash(context) {
  // The full-page view is its own route; the list filter waits behind it.
  if (taskState.taskPageId) return taskPageHash(taskState.taskPageId);
  return buildTasksListHash(context);
}

// `#tasks/<id>`, keeping the comment a link named while it is that task's.
function taskPageHash(taskId) {
  const target = taskState.commentTarget;
  const comment = target && target.taskId === taskId ? `?comment=${target.number}` : "";
  return `#tasks/${encodeURIComponent(taskId)}${comment}`;
}

// The list filter as query parameters; the open task is added by
// buildTasksListHash.
function filterParams(context) {
  const sp = new URLSearchParams();
  const order = statusOrder(context);
  const activeStatuses = activeStatusSet(context);
  const selected = order.filter((s) => activeStatuses.has(s));
  if (selected.length === order.length) {
    // An explicit all-status selection must not collapse to the omitted
    // status query, which means the default set and excludes someday.
    sp.set("status", "all");
  } else {
    sp.set("status", selected.length > 0 ? selected.join(",") : "none");
  }
  if (notReadyOnly) sp.set("ready", "not");
  if (pilotWarningsOnly) sp.set("pilot", "warnings");
  if (myWorkOnly) sp.set("crew", "mine");
  if (waitingOnly) sp.set("waiting", "you");
  if (waitingForYouOnly) sp.set("approval", "waiting");
  return sp;
}

function buildTasksListHash(context) {
  const sp = filterParams(context);
  if (taskState.openTaskId) sp.set("open", taskState.openTaskId);
  const target = taskState.commentTarget;
  if (target && target.taskId === taskState.openTaskId) sp.set("comment", String(target.number));
  const qs = sp.toString();
  return qs ? `#tasks?${qs}` : "#tasks";
}

// The list filter alone, which the rail's Tasks item reopens. An open task or
// a page is not carried over: a hash naming one takes the in-place rewrite,
// which skips the refresh, so the page layout would stay on screen.
export function buildTasksFilterHash(context) {
  const qs = filterParams(context).toString();
  return qs ? `#tasks?${qs}` : "#tasks";
}

function sameFilterParams(query, context) {
  const expected = filterParams(context);
  const statusParam = query.get("status");
  if (statusParam == null) {
    const defaults = defaultActiveStatuses(context);
    const active = activeStatusSet(context);
    if (active.size !== defaults.length || !defaults.every((status) => active.has(status))) return false;
  } else if (statusParam !== expected.get("status")) {
    return false;
  }
  for (const key of ["ready", "pilot", "crew", "waiting", "approval"]) {
    if ((query.get(key) || "") !== (expected.get(key) || "")) return false;
  }
  return true;
}

// `page` is the `#tasks/<id>` route segment: that task's full-page view. It
// names only the task, so the list filter behind it is left as it was.
export function applyTasksHashQuery(query, context, page = null) {
  const pageId = parseOpenTaskId(page);
  // A router replay of the route we just wrote is still the same lookup.
  // Retire it only when navigation actually changes the represented state.
  const current = buildTasksHash(context);
  const previousOpen = taskState.openTaskId;
  const wasOpen = Boolean(previousOpen || taskState.selectedTaskId || taskState.pinnedExternalTask);
  const open = pageId || parseOpenTaskId(query.get("open"));
  const commentNumber = open && /^[1-9]\d{0,5}$/.test(query.get("comment") || "") ? Number(query.get("comment")) : null;
  const replay = pageId
    ? current === `#tasks/${encodeURIComponent(pageId)}${commentNumber ? `?comment=${commentNumber}` : ""}`
    : query.toString() === (current.split("?")[1] || "");
  const filterUnchanged = !pageId && sameFilterParams(query, context);
  if (taskState.openTaskId !== open) {
    taskState.selectedTaskWorkspace = null;
    if (taskState.selectedTaskId && taskState.selectedTaskId !== open) taskState.selectedTaskId = null;
    taskState.pinnedExternalTask = null;
    taskState.taskActionNotice = null;
  }
  openTaskGeneration += 1;
  taskState.openTaskId = open;
  taskState.pendingOpenTaskId = open;
  taskState.commentTarget = commentNumber ? { taskId: open, number: commentNumber } : null;
  if (pageId) {
    if (taskState.taskPageId !== pageId) taskState.taskPageError = null;
    taskState.taskPageId = pageId;
    return;
  }
  // Back from the full page (this pane's control or the browser's) returns to
  // the list as it was: the same filter, page and scroll.
  const fromPage = Boolean(taskState.taskPageId) || returningFromPage;
  returningFromPage = false;
  exitTaskPageState();
  if (!open) {
    const savedScroll = taskState.sheetReturn ? taskState.sheetReturn.scrollTop : null;
    taskState.paneOpenedCovered = false;
    taskState.sheetReturn = null;
    if (wasOpen && !fromPage) {
      taskState.listRestore = { id: previousOpen, scrollTop: savedScroll };
    }
  } else if (isTaskPaneCovered()) {
    if (!taskState.paneOpenedCovered) {
      const body = $("tasks-body");
      taskState.sheetReturn = { id: open, scrollTop: body ? body.scrollTop : 0 };
    }
    taskState.paneOpenedCovered = true;
  }
  if (fromPage && query.toString() === (buildTasksListHash(context).split("?")[1] || "")) return;
  // Back or Forward between the list and a covered task sheet changes only
  // `open=`: repaint immediately without resetting pagination or scroll.
  if (!fromPage && filterUnchanged && ((wasOpen && !open) || (!wasOpen && open))) {
    rerender(context);
    return;
  }
  // A link that only names a task (`#tasks?open=ID`) opens it under whatever
  // filter the operator already has; reading it as "no filter" would reset
  // the chips to their defaults.
  if (open && !["status", "ready", "pilot", "crew", "waiting", "approval"].some((key) => query.has(key))) return;
  // A replay names the list already shown. Back fires popstate and then
  // hashchange for the address the router just normalized; the second must
  // not send the list to its first page and top.
  if (!replay && !filterUnchanged && context && typeof context.resetTaskPagination === "function") {
    context.resetTaskPagination();
  }
  const order = statusOrder(context);
  const statusParam = query.get("status");
  if (statusParam == null) {
    setActiveStatuses(context, new Set(defaultActiveStatuses(context)));
  } else if (statusParam === "none") {
    setActiveStatuses(context, new Set());
  } else if (statusParam === "all") {
    setActiveStatuses(context, new Set(order));
  } else {
    const wanted = new Set(statusParam.split(",").map((s) => s.trim()).filter(Boolean));
    setActiveStatuses(context, new Set(order.filter((s) => wanted.has(s))));
  }
  notReadyOnly = query.get("ready") === "not";
  pilotWarningsOnly = query.get("pilot") === "warnings";
  myWorkOnly = query.get("crew") === "mine";
  waitingOnly = query.get("waiting") === "you";
  waitingForYouOnly = query.get("approval") === "waiting";
}

// Re-sync chip states after the hash changed them, including Back/Forward.
export function syncTaskControls(context) {
  refreshChips(context);
}

// An empty hash is the default Tasks board, as on a bare dashboard load.
// Explicit Tasks entries include the list and a full page.
function onTasksEntry() {
  const hash = window.location.hash || "";
  return hash === "" || /^#tasks([/?]|$)/.test(hash);
}

// A filter change rewrites the current Tasks entry rather than pushing one, so
// only a destination adds a Back step (`history.length` is unchanged). Without
// a hashchange, the state the router would derive from the new address is
// applied here, and the router's last-routed address moves with it so a later
// navigation to that address is not skipped (ORB-19783).
function navigateTasksHash(context) {
  if (context && typeof context.resetTaskPagination === "function") {
    context.resetTaskPagination();
  }
  const hash = buildTasksHash(context);
  if (window.location.hash === hash) {
    refreshChips(context);
    refreshTasks(context).catch((error) => console.error("Failed to reset task pages", error));
    return;
  }
  if (!onTasksEntry()) {
    window.location.hash = hash;
    return;
  }
  window.history.replaceState(window.history.state, "", hash);
  recordRoutedHref();
  applyTasksHashQuery(new URLSearchParams(hash.split("?")[1] || ""), context, taskState.taskPageId);
  refreshChips(context);
  refreshTasks(context).catch((error) => console.error("Failed to reset task pages", error));
}

export function buildChips(context) {
  const container = $("task-filter");
  container.innerHTML = "";
  const chip = (text, attrs, quiet, title) => {
    const node = el("button", { class: `chip${quiet ? " chip-quiet" : ""}`, type: "button", "aria-description": title }, [
      el("span", { class: "chip-label", text }),
      ...((attrs.status || attrs.role === "waiting" || attrs.role === "waiting-for-you" || attrs.role === "my-work") ? [el("span", { class: "chip-count" })] : []),
    ]);
    Object.assign(node.dataset, attrs);
    return node;
  };
  // The open statuses lead as chips with a dot and a count; My work, Waiting
  // on you, the closed statuses, All and Not ready wait behind More, a
  // disclosure. A quiet chip that is on stays in view while More is closed, so
  // the filter the list obeys is always on screen.
  const defaults = new Set(defaultActiveStatuses(context));
  const primary = el("div", { class: "task-filter-primary" });
  const secondary = el("div", { class: "chip-group chip-group-quiet", id: "task-filter-more" });
  for (const status of statusOrder(context)) {
    const node = chip(STATUS_LABELS[status] || status, { status }, !defaults.has(status));
    node.addEventListener("click", () => {
      const activeStatuses = activeStatusSet(context);
      if (activeStatuses.has(status)) {
        activeStatuses.delete(status);
      } else {
        activeStatuses.add(status);
      }
      navigateTasksHash(context);
    });
    (defaults.has(status) ? primary : secondary).appendChild(node);
  }
  const myWork = chip("My work", { role: "my-work" }, true, "Open tasks assigned to your human crew: operator work no drain or task pilot picks up");
  myWork.classList.add("my-work-filter");
  myWork.addEventListener("click", () => {
    myWorkOnly = !myWorkOnly;
    navigateTasksHash(context);
  });
  const waiting = chip("Waiting on you", { role: "waiting" }, true, "Open human-crew tasks and tasks with an open decision");
  waiting.classList.add("waiting-filter");
  waiting.addEventListener("click", () => { waitingOnly = !waitingOnly; navigateTasksHash(context); });
  const waitingForYou = chip("Waiting for you", { role: "waiting-for-you" }, true, "Tasks whose pull request needs only your approval or merge");
  waitingForYou.classList.add("waiting-for-you-filter");
  waitingForYou.addEventListener("click", () => { waitingForYouOnly = !waitingForYouOnly; navigateTasksHash(context); });
  secondary.prepend(waitingForYou);
  secondary.prepend(waiting);
  secondary.prepend(myWork);
  const allChip = chip("All", { role: "all" }, true);
  allChip.addEventListener("click", () => {
    setActiveStatuses(context, new Set(statusOrder(context)));
    navigateTasksHash(context);
  });
  const notReady = chip("Not ready", { role: "not-ready" }, true, "Only proposed and backlog tasks with a gap that blocks automation");
  notReady.classList.add("readiness-filter");
  notReady.addEventListener("click", () => {
    notReadyOnly = !notReadyOnly;
    navigateTasksHash(context);
  });
  const pilotFilter = chip("Pilot warnings", { role: "pilot-warnings" }, true, "Proposed tasks held by their latest pilot findings");
  pilotFilter.addEventListener("click", () => {
    pilotWarningsOnly = !pilotWarningsOnly;
    navigateTasksHash(context);
  });
  secondary.append(allChip, notReady, pilotFilter);
  const more = el("button", {
    class: "chip chip-quiet",
    type: "button",
    "aria-controls": "task-filter-more",
    "aria-expanded": "false",
    "aria-description": "My work, Waiting on you, Waiting for you, closed statuses, All, Not ready and Pilot warnings",
  }, [el("span", { text: "More" })]);
  more.addEventListener("click", () => {
    const open = more.getAttribute("aria-expanded") !== "true";
    more.setAttribute("aria-expanded", String(open));
    secondary.classList.toggle("open", open);
  });
  primary.append(more);
  const phoneFilter = buildPhoneTaskFilter(context);
  const workspaceFilter = buildWorkspaceFilter(context);
  container.append(primary, phoneFilter, workspaceFilter, secondary);
  wirePhoneFilterResize();
  refreshChips(context);
}

// Shared listbox popover behaviour for the Tasks filter menu (phone) and the
// All workspaces filter menu. Placement stays inside the viewport and clears
// the phone bottom bar; Escape, outside taps, Tab out and navigation close it.
let activeFilterMenu = null;
const filterMenuSession = `${Date.now()}:${Math.random()}`;
let filterMenuHistoryToken = 0;
let pendingMenuBack = null;
let filterMenuGlobalWired = false;

function nextFilterMenuToken() {
  filterMenuHistoryToken += 1;
  return `${filterMenuSession}:${filterMenuHistoryToken}`;
}

function existingFilterMenuToken(state) {
  if (!state || typeof state !== "object") return null;
  const token = state.orbitTaskFilterMenu;
  if (typeof token === "string" && token.length > 0) return token;
  if (typeof token === "number" && token > 0) return token;
  return null;
}

function stripFilterMenuState(state) {
  if (!state || typeof state !== "object") return state ?? null;
  const { orbitTaskFilterMenu: _menu, orbitTaskFilterOrigin: _origin, ...rest } = state;
  return Object.keys(rest).length ? rest : null;
}

function placeFilterMenu(anchor, list) {
  list.hidden = false;
  list.style.maxHeight = "";
  const small = isSmallViewport();
  const gutter = small ? 8 : 12;
  const bottomBar = small ? (document.querySelector(".phone-nav")?.getBoundingClientRect().height || 56) : 0;
  const maxWidth = Math.max(160, window.innerWidth - gutter * 2);
  list.style.maxWidth = `${maxWidth}px`;
  const rect = anchor.getBoundingClientRect();
  const naturalHeight = list.scrollHeight;
  const spaceBelow = Math.max(0, window.innerHeight - bottomBar - (rect.bottom + 4) - gutter);
  const spaceAbove = Math.max(0, rect.top - 4 - gutter);
  const below = naturalHeight <= spaceBelow || spaceBelow >= spaceAbove;
  const availHeight = Math.max(120, Math.floor(below ? spaceBelow : spaceAbove));
  list.style.maxHeight = `${availHeight}px`;
  const height = Math.min(naturalHeight, availHeight);
  const width = Math.min(list.offsetWidth || rect.width, maxWidth);
  const left = Math.max(gutter, Math.min(rect.left, window.innerWidth - width - gutter));
  const top = below
    ? Math.round(rect.bottom + 4)
    : Math.max(gutter, Math.round(rect.top - height - 4));
  list.style.left = `${Math.round(left)}px`;
  list.style.top = `${top}px`;
}

function visibleMenuOptions(list) {
  return [...list.querySelectorAll('[role="option"]')].filter((node) => !node.hidden);
}

function wireFilterMenuGlobalListeners() {
  if (filterMenuGlobalWired) return;
  filterMenuGlobalWired = true;
  document.addEventListener("pointerdown", (event) => {
    if (!activeFilterMenu) return;
    if (!activeFilterMenu.wrap.contains(event.target)) {
      activeFilterMenu.close({ deferHistoryBack: true });
    }
  });
  document.addEventListener("keydown", (event) => {
    if (!activeFilterMenu) return;
    if (event.key !== "Escape" || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
    event.preventDefault();
    event.stopPropagation();
    activeFilterMenu.close({ restoreFocus: true });
  }, true);
  window.addEventListener("resize", () => {
    if (activeFilterMenu) activeFilterMenu.reposition();
  });
  // Run before common.js's restoreScopeFromUrl on popstate: reusing a
  // leftover menu entry after a workspace, host or window switch leaves the
  // old scope on the origin entry underneath, so closing the menu must
  // rewrite the origin entry's URL before scope restoration reads it.
  onBeforeScopeRestore(() => {
    if (activeFilterMenu?.handlePopstate()) return;
    if (pendingMenuBack) {
      const state = window.history.state && typeof window.history.state === "object" ? window.history.state : null;
      const matchesPending = state?.orbitTaskFilterOrigin === pendingMenuBack.token
        || state?.orbitTaskFilterMenu === pendingMenuBack.token;
      if (!matchesPending) {
        // Another navigation landed while the menu's async history.back() was
        // still in flight; remember it so the pending back restores the Tasks
        // filter on the origin entry and returns to that destination.
        pendingMenuBack.navigatedHref = window.location.href;
        return;
      }
      const pending = pendingMenuBack;
      pendingMenuBack = null;
      clearTimeout(pending.timer);
      if (typeof window.history?.replaceState === "function") {
        // Keep orbitTaskFilterOrigin on the origin entry so pressing Forward
        // back onto the leftover menu entry and reopening still pairs with it.
        window.history.replaceState(window.history.state, "", pending.restoreHref);
        recordRoutedHref();
      }
      if (pending.reopen) {
        pending.reopen();
      } else if (pending.navigatedHref && pending.navigatedHref !== window.location.href) {
        const dest = new URL(pending.navigatedHref, window.location.href);
        if (dest.origin === window.location.origin && dest.pathname === window.location.pathname && dest.search === window.location.search) {
          window.location.hash = dest.hash;
        } else if (typeof window.history?.pushState === "function") {
          window.history.pushState(null, "", dest.href);
          window.dispatchEvent(new HashChangeEvent("hashchange"));
        }
      }
      return;
    }
    if (activeFilterMenu) activeFilterMenu.close({ fromNavigation: true });
  });
  window.addEventListener("hashchange", () => {
    if (activeFilterMenu && !activeFilterMenu.isOwnHashChange()) {
      activeFilterMenu.close({ fromNavigation: true });
    }
  });
}

function wireFilterMenu({ wrap, button, list, closeOnBack = false, useBackdrop = false, focusTarget = null }) {
  wireFilterMenuGlobalListeners();
  let backdrop = null;
  if (useBackdrop) {
    backdrop = el("div", { class: "filter-menu-backdrop", "aria-hidden": "true" });
    backdrop.hidden = true;
    wrap.insertBefore(backdrop, list);
  }
  let historyPushed = false;
  let menuToken = null;
  let lastMenuHref = null;

  const hideDom = () => {
    list.hidden = true;
    if (backdrop) backdrop.hidden = true;
    button.setAttribute("aria-expanded", "false");
    if (activeFilterMenu === controller) activeFilterMenu = null;
  };

  const pushMenuHistory = () => {
    if (!closeOnBack || typeof window.history?.pushState !== "function") return;
    const existingToken = existingFilterMenuToken(window.history.state);
    if (existingToken) {
      // Standing on a leftover menu entry (after reloading with the menu open
      // or closing by browser Back then pressing Forward): reuse it so closing
      // pops directly back to the original origin entry instead of adding a
      // second Tasks Back step.
      lastMenuHref = window.location.href;
      menuToken = existingToken;
      historyPushed = true;
      return;
    }
    const token = nextFilterMenuToken();
    const baseState = stripFilterMenuState(window.history.state);
    const originState = baseState ? { ...baseState, orbitTaskFilterOrigin: token } : { orbitTaskFilterOrigin: token };
    const menuState = baseState ? { ...baseState, orbitTaskFilterMenu: token } : { orbitTaskFilterMenu: token };
    lastMenuHref = window.location.href;
    if (typeof window.history?.replaceState === "function") {
      window.history.replaceState(originState, "", window.location.href);
    }
    window.history.pushState(menuState, "", window.location.href);
    menuToken = token;
    historyPushed = true;
  };

  const controller = {
    wrap,
    useBackdrop,
    isOpen: () => !list.hidden,
    reposition: () => {
      if (!list.hidden) placeFilterMenu(button, list);
    },
    recordHref: () => {
      if (historyPushed) lastMenuHref = window.location.href;
      else if (pendingMenuBack?.reopen) pendingMenuBack.restoreHref = window.location.href;
    },
    isOwnHashChange: () => Boolean(historyPushed && lastMenuHref === window.location.href),
    open: () => {
      if (!list.hidden) return;
      if (activeFilterMenu && activeFilterMenu !== controller) activeFilterMenu.close();
      if (backdrop) backdrop.hidden = false;
      placeFilterMenu(button, list);
      button.setAttribute("aria-expanded", "true");
      activeFilterMenu = controller;
      if (closeOnBack && typeof window.history?.pushState === "function") {
        if (pendingMenuBack) {
          pendingMenuBack.reopen = () => {
            if (activeFilterMenu === controller && !list.hidden && !historyPushed) {
              pushMenuHistory();
            }
          };
        } else {
          pushMenuHistory();
        }
      }
      const target = (focusTarget && focusTarget()) || list.querySelector('[role="option"][aria-selected="true"]:not([hidden])') || visibleMenuOptions(list)[0];
      if (target) target.focus({ preventScroll: true });
    },
    close: ({ restoreFocus = false, fromNavigation = false, deferHistoryBack = false } = {}) => {
      if (list.hidden) return;
      const token = menuToken;
      const shouldPop = historyPushed && !fromNavigation && Boolean(token) && typeof window.history?.back === "function";
      const keepHref = shouldPop ? window.location.href : null;
      historyPushed = false;
      menuToken = null;
      lastMenuHref = null;
      if (pendingMenuBack?.reopen && activeFilterMenu === controller) {
        pendingMenuBack.reopen = null;
      }
      hideDom();
      if (restoreFocus && button.isConnected && button.getClientRects().length) button.focus();
      if (!shouldPop) {
        if (token && window.history.state?.orbitTaskFilterMenu === token && typeof window.history?.replaceState === "function") {
          window.history.replaceState(stripFilterMenuState(window.history.state), "", window.location.href);
        }
        return;
      }
      const popNow = () => {
        if (window.history.state?.orbitTaskFilterMenu !== token) return;
        const timer = setTimeout(() => {
          if (pendingMenuBack?.token === token) pendingMenuBack = null;
        }, 500);
        pendingMenuBack = { token, restoreHref: keepHref, navigatedHref: null, reopen: null, timer };
        window.history.back();
      };
      if (deferHistoryBack) {
        queueMicrotask(popNow);
      } else {
        popNow();
      }
    },
    handlePopstate: () => {
      if (list.hidden || !historyPushed) return false;
      const state = window.history.state && typeof window.history.state === "object" ? window.history.state : null;
      if (!menuToken || state?.orbitTaskFilterOrigin !== menuToken) return false;
      const keepHref = lastMenuHref;
      historyPushed = false;
      menuToken = null;
      lastMenuHref = null;
      hideDom();
      if (button.isConnected && button.getClientRects().length) button.focus();
      if (typeof window.history?.replaceState === "function") {
        // Keep orbitTaskFilterOrigin on the origin entry so Forward -> reopen
        // still pairs with this origin entry.
        window.history.replaceState(window.history.state, "", keepHref || window.location.href);
        recordRoutedHref();
      }
      return true;
    },
  };

  if (backdrop) {
    // Swallow pointerdown and click so tapping outside a phone menu dismisses
    // the menu without activating a task row or action underneath.
    backdrop.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      event.stopPropagation();
    });
    backdrop.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      controller.close();
    });
  }

  button.addEventListener("click", () => {
    if (list.hidden) controller.open();
    else controller.close();
  });
  button.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (list.hidden) controller.open();
    }
  });
  list.addEventListener("keydown", (event) => {
    const option = event.target?.closest?.('[role="option"]');
    if (!option || !list.contains(option)) return;
    const options = visibleMenuOptions(list);
    if (!options.length) return;
    let index = options.indexOf(option);
    if (event.key === " " || event.key === "Enter") {
      event.preventDefault();
      option.click();
    } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      index = event.key === "Home" ? 0
        : event.key === "End" ? options.length - 1
        : (index + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length;
      options[index].focus();
    } else if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      controller.close({ restoreFocus: true });
    }
  });
  wrap.addEventListener("focusout", (event) => {
    if (!event.relatedTarget || wrap.contains(event.relatedTarget)) return;
    controller.close({ deferHistoryBack: true });
  });
  return controller;
}

// Phone (<=760px) single-button Tasks filter dropdown. Above 760px CSS hides
// this wrapper and shows the primary status pills and More unchanged.
let phoneTaskFilterMenu = null;
let phoneFilterResizeWired = false;

function phoneStatusOrder(context) {
  const order = statusOrder(context);
  return GROUP_ORDER.filter((status) => order.includes(status))
    .concat(order.filter((status) => !GROUP_ORDER.includes(status)));
}

function buildPhoneFilterOption({ label, attrs = {}, status = null, withCount = false, onSelect }) {
  const checkbox = el("input", { type: "checkbox", "aria-hidden": "true" });
  checkbox.tabIndex = -1;
  const children = [checkbox];
  if (status) {
    children.push(el("span", { class: "task-filter-dot", "aria-hidden": "true" }));
  }
  children.push(el("span", { class: "task-filter-option-label", text: label }));
  if (withCount) children.push(el("span", { class: "chip-count" }));
  const option = el("div", {
    role: "option",
    "aria-selected": "false",
  }, children);
  Object.assign(option.dataset, attrs);
  option.tabIndex = -1;
  // Activate on click (not pointerdown) so touch scrolling inside a tall menu
  // never toggles the row the finger started on.
  option.addEventListener("click", () => {
    onSelect();
    if (option.isConnected && !option.hidden) option.focus({ preventScroll: true });
  });
  return option;
}

function buildPhoneTaskFilter(context) {
  const wrap = el("div", { class: "task-filter-dropdown" });
  const button = el("button", {
    id: "task-filter-trigger",
    class: "chip task-filter-trigger",
    type: "button",
    "aria-haspopup": "listbox",
    "aria-expanded": "false",
    "aria-controls": "task-filter-options",
    "aria-label": "Filter tasks: Open",
  }, [
    el("span", { class: "chip-label", text: "Open" }),
    el("span", { class: "chip-count" }),
  ]);
  const list = el("div", {
    id: "task-filter-options",
    class: "workspace-options task-filter-options",
    role: "listbox",
    "aria-multiselectable": "true",
    "aria-label": "Task filters",
  });
  list.hidden = true;

  const statusGroup = el("div", { role: "group", "aria-label": "Statuses", class: "task-filter-menu-group" });
  for (const status of phoneStatusOrder(context)) {
    statusGroup.append(buildPhoneFilterOption({
      label: STATUS_LABELS[status] || status,
      attrs: { status },
      status,
      withCount: true,
      onSelect: () => {
        const activeStatuses = activeStatusSet(context);
        if (activeStatuses.has(status)) activeStatuses.delete(status);
        else activeStatuses.add(status);
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }));
  }

  const presetGroup = el("div", { role: "group", "aria-label": "Status presets", class: "task-filter-menu-group" });
  presetGroup.append(
    buildPhoneFilterOption({
      label: "All",
      attrs: { role: "all" },
      onSelect: () => {
        setActiveStatuses(context, new Set(statusOrder(context)));
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
    buildPhoneFilterOption({
      label: "Open",
      attrs: { role: "open" },
      onSelect: () => {
        setActiveStatuses(context, new Set(defaultActiveStatuses(context)));
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
  );

  const extraGroup = el("div", { role: "group", "aria-label": "Extra filters", class: "task-filter-menu-group" });
  extraGroup.append(
    buildPhoneFilterOption({
      label: "My work",
      attrs: { role: "my-work" },
      withCount: true,
      onSelect: () => {
        myWorkOnly = !myWorkOnly;
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
    buildPhoneFilterOption({
      label: "Waiting on you",
      attrs: { role: "waiting" },
      withCount: true,
      onSelect: () => {
        waitingOnly = !waitingOnly;
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
    buildPhoneFilterOption({
      label: "Waiting for you",
      attrs: { role: "waiting-for-you" },
      withCount: true,
      onSelect: () => {
        waitingForYouOnly = !waitingForYouOnly;
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
    buildPhoneFilterOption({
      label: "Not ready",
      attrs: { role: "not-ready" },
      onSelect: () => {
        notReadyOnly = !notReadyOnly;
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
    buildPhoneFilterOption({
      label: "Pilot warnings",
      attrs: { role: "pilot-warnings" },
      onSelect: () => {
        pilotWarningsOnly = !pilotWarningsOnly;
        navigateTasksHash(context);
        phoneTaskFilterMenu?.recordHref();
      },
    }),
  );

  list.append(statusGroup, presetGroup, extraGroup);
  wrap.append(button, list);
  phoneTaskFilterMenu = wireFilterMenu({
    wrap,
    button,
    list,
    closeOnBack: true,
    useBackdrop: true,
  });
  return wrap;
}

function renderPhoneTaskFilter(context, { activeStatuses, allOn, counts, myWorkCount, waitingForYouCount }) {
  const button = $("task-filter-trigger");
  const list = $("task-filter-options");
  if (!button || !list) return;

  const order = phoneStatusOrder(context);
  const defaults = defaultActiveStatuses(context);
  const selected = order.filter((status) => activeStatuses.has(status));
  const isDefaultStatuses = activeStatuses.size === defaults.length
    && defaults.every((status) => activeStatuses.has(status));

  const extras = [];
  if (myWorkOnly) extras.push("My work");
  if (waitingOnly) extras.push("Waiting on you");
  if (waitingForYouOnly) extras.push("Waiting for you");
  if (notReadyOnly) extras.push("Not ready");
  if (pilotWarningsOnly) extras.push("Pilot warnings");

  let baseLabel = "";
  let countText = "";
  let singleStatus = null;
  let ariaStatusDesc = "";
  if (isDefaultStatuses) {
    baseLabel = "Open";
    ariaStatusDesc = "Open";
    if (extras.length === 0 && counts) {
      const total = defaults.reduce((sum, status) => sum + (counts.get(status) || 0), 0);
      countText = String(total);
    }
  } else if (selected.length === 1) {
    singleStatus = selected[0];
    baseLabel = STATUS_LABELS[singleStatus] || singleStatus;
    ariaStatusDesc = baseLabel;
    if (extras.length === 0 && counts && counts.has(singleStatus)) {
      countText = String(counts.get(singleStatus));
    }
  } else {
    baseLabel = `${selected.length} statuses`;
    ariaStatusDesc = selected.length === 0
      ? "0 statuses"
      : `${selected.length} statuses (${selected.map((s) => STATUS_LABELS[s] || s).join(", ")})`;
  }

  let visibleLabel = baseLabel;
  if (extras.length === 1) visibleLabel = `${baseLabel} · ${extras[0]}`;
  else if (extras.length > 1) visibleLabel = `${baseLabel} +${extras.length}`;

  if (singleStatus) button.dataset.status = singleStatus;
  else delete button.dataset.status;

  const nonDefault = !isDefaultStatuses || extras.length > 0;
  button.classList.toggle("active", nonDefault);

  const labelNode = button.querySelector(".chip-label");
  const countNode = button.querySelector(".chip-count");
  if (labelNode) labelNode.textContent = visibleLabel;
  if (countNode) countNode.textContent = countText;

  const ariaParts = [ariaStatusDesc];
  if (countText) ariaParts.push(countText);
  if (extras.length > 0) ariaParts.push(...extras);
  button.setAttribute("aria-label", `Filter tasks: ${ariaParts.join(", ")}`);

  for (const option of list.querySelectorAll('[role="option"]')) {
    const status = option.dataset.status;
    const role = option.dataset.role;
    const on = status ? activeStatuses.has(status)
      : role === "all" ? allOn
      : role === "open" ? isDefaultStatuses
      : role === "my-work" ? myWorkOnly
      : role === "waiting" ? waitingOnly
      : role === "waiting-for-you" ? waitingForYouOnly
      : role === "not-ready" ? notReadyOnly
      : role === "pilot-warnings" ? pilotWarningsOnly
      : false;
    option.setAttribute("aria-selected", String(on));
    const input = option.querySelector("input");
    if (input) input.checked = on;
    if (role === "my-work") {
      option.hidden = myWorkCrewNames().length === 0 && !myWorkOnly && myWorkCount === 0;
    }
    const optCount = option.querySelector(".chip-count");
    if (!optCount) continue;
    if (role === "waiting") {
      optCount.textContent = String(waitingCountNow(context));
    } else if (role === "waiting-for-you") {
      optCount.textContent = String(waitingForYouCount);
    } else if (role === "my-work") {
      optCount.textContent = String(myWorkCount);
    } else if (status) {
      optCount.textContent = on && counts && counts.has(status) ? String(counts.get(status)) : "";
    }
  }
}

function fitPhoneFilterRow() {
  const container = $("task-filter");
  const wsWrap = container?.querySelector(".workspace-filter");
  const wsButton = wsWrap?.querySelector("[data-role='workspaces']");
  const wsLabel = wsButton?.querySelector(".chip-label");
  if (!container || !wsWrap || !wsButton || !wsLabel) return;
  const fullLabel = wsButton.dataset.fullLabel || "Workspaces";
  const shortLabel = wsButton.dataset.shortLabel || "All ws";
  wsLabel.textContent = fullLabel;
  delete wsButton.dataset.shortened;
  wsButton.removeAttribute("title");
  if (!isSmallViewport() || wsWrap.hidden) return;
  const filterButton = $("task-filter-trigger");
  const filterLabel = filterButton?.querySelector(".chip-label");
  const containerW = container.clientWidth;
  if (!containerW || !filterButton) return;
  const overflows = container.scrollWidth > containerW + 0.5
    || Boolean(filterLabel && filterLabel.scrollWidth > filterLabel.clientWidth + 0.5)
    || wsLabel.scrollWidth > wsLabel.clientWidth + 0.5;
  if (overflows) {
    wsLabel.textContent = shortLabel;
    wsButton.dataset.shortened = "true";
    wsButton.title = fullLabel;
  }
}

function wirePhoneFilterResize() {
  if (phoneFilterResizeWired) return;
  phoneFilterResizeWired = true;
  const onLayout = () => {
    if (!isSmallViewport() && phoneTaskFilterMenu?.isOpen()) {
      phoneTaskFilterMenu.close();
    }
    fitPhoneFilterRow();
  };
  window.addEventListener("resize", onLayout);
  try {
    window.matchMedia(PHONE_SHEET_QUERY).addEventListener("change", onLayout);
  } catch (_) {
    /* no media queries */
  }
  document.fonts?.ready.then(() => fitPhoneFilterRow());
}

// All workspaces narrows from here, immediately after More (and beside the
// phone filter button at 760px and below). A single board hides it. An empty
// filter checks every active workspace and omits `workspaces=`; two or more
// narrow the list; one remaining opens that board.
let workspaceFilterContext = null;
let workspaceFilterOptionsKey = "";
let workspaceFilterMenu = null;

function activeWorkspaceEntries() {
  return workspaceCatalogEntries().filter((workspace) => workspace && workspace.status === "active" && workspace.id);
}

function filterCoversActive(ids, activeIds) {
  if (!ids.length || ids.length < activeIds.length) return false;
  const have = new Set(ids);
  return activeIds.every((id) => have.has(id));
}

function closeTaskWorkspaceFilter() {
  workspaceFilterMenu?.close();
}

function syncTaskWorkspaceOptions(list, entries) {
  const key = entries.map((workspace) => `${workspace.id}\t${workspace.status}\t${workspace.name || ""}`).join("\n");
  if (key === workspaceFilterOptionsKey && list.childElementCount === entries.length) return;
  workspaceFilterOptionsKey = key;
  list.replaceChildren();
  for (const workspace of entries) {
    const available = workspace.status === "active";
    const checkbox = el("input", { type: "checkbox", "aria-hidden": "true" });
    checkbox.tabIndex = -1;
    const option = el("div", {
      role: "option",
      "aria-selected": "false",
      "aria-disabled": String(!available),
    }, [checkbox, `${workspace.name || workspace.id}${available ? "" : " (unavailable)"}`]);
    option.dataset.wsColor = String(workspaceColor(workspace.id));
    option.dataset.workspace = workspace.id;
    option.tabIndex = -1;
    option.addEventListener("click", () => {
      if (!available) return;
      const switched = applyTaskWorkspaceFilter(workspace.id);
      if (!switched && option.isConnected) option.focus({ preventScroll: true });
    });
    list.append(option);
  }
}

function applyTaskWorkspaceFilter(id) {
  const activeIds = activeWorkspaceEntries().map((workspace) => workspace.id);
  const current = isAggregateView() ? getSelectedWorkspaces() : [];
  const base = !current.length || filterCoversActive(current, activeIds) ? activeIds : current;
  const next = base.includes(id) ? base.filter((item) => item !== id) : [...base, id];
  const kept = [...new Set(next)].filter((item) => activeIds.includes(item)).sort();
  if (kept.length <= 1) {
    const only = kept[0];
    if (!only) return false;
    setSelectedWorkspaces([]);
    setWorkspace(only);
    rememberWorkspace();
    persistScopeToUrl();
    closeTaskWorkspaceFilter();
    document.getElementById("workspace-select")?.focus();
    refreshTasks(workspaceFilterContext);
    return true;
  }
  if (kept.length === activeIds.length) setSelectedWorkspaces([]);
  else setSelectedWorkspaces(kept);
  rememberWorkspace();
  persistScopeToUrl();
  paintWorkspaceFilter();
  refreshTasks(workspaceFilterContext);
  return false;
}

function paintWorkspaceFilter() {
  const wrap = document.querySelector("#task-filter .workspace-filter");
  const button = wrap?.querySelector("[data-role='workspaces']");
  const list = $("task-workspace-options");
  if (!wrap || !button || !list) return;
  const entries = workspaceCatalogEntries();
  syncTaskWorkspaceOptions(list, entries);
  const activeIds = entries.filter((workspace) => workspace.status === "active" && workspace.id).map((workspace) => workspace.id);
  const show = isAggregateView() && activeIds.length > 1;
  if (!show) {
    wrap.hidden = true;
    closeTaskWorkspaceFilter();
    return;
  }
  wrap.hidden = false;
  const selected = getSelectedWorkspaces();
  const narrowing = selected.length > 0 && !filterCoversActive(selected, activeIds);
  const checked = new Set(narrowing ? selected : activeIds);
  const fullLabel = narrowing ? `${selected.length} workspace${selected.length === 1 ? "" : "s"}` : "Workspaces";
  const shortLabel = narrowing ? `${selected.length} ws` : "All ws";
  button.dataset.fullLabel = fullLabel;
  button.dataset.shortLabel = shortLabel;
  const label = button.querySelector(".chip-label");
  if (label) label.textContent = fullLabel;
  button.classList.toggle("active", narrowing);
  button.setAttribute("aria-label", narrowing ? `Filter by workspace: ${fullLabel}` : "Filter by workspace: All workspaces");
  button.setAttribute("aria-description", narrowing ? selected.map((workspaceId) => workspaceDisplayName(workspaceId)).join(", ") : "All workspaces");
  for (const option of list.children) {
    const on = checked.has(option.dataset.workspace);
    option.setAttribute("aria-selected", String(on));
    const input = option.querySelector("input");
    if (input) input.checked = on;
  }
  fitPhoneFilterRow();
}

function buildWorkspaceFilter(context) {
  workspaceFilterContext = context;
  const wrap = el("div", { class: "workspace-filter" });
  wrap.hidden = true;
  const button = el("button", {
    class: "chip",
    type: "button",
    "aria-haspopup": "listbox",
    "aria-expanded": "false",
    "aria-controls": "task-workspace-options",
    "aria-label": "Filter by workspace: All workspaces",
    "aria-description": "All workspaces",
  }, [el("span", { class: "chip-label", text: "Workspaces" })]);
  button.dataset.role = "workspaces";
  const list = el("div", {
    id: "task-workspace-options",
    class: "workspace-options",
    role: "listbox",
    "aria-multiselectable": "true",
    "aria-label": "Workspaces",
  });
  list.hidden = true;
  wrap.append(button, list);
  workspaceFilterMenu = wireFilterMenu({ wrap, button, list });
  return wrap;
}

onWorkspaceChange(() => {
  phoneTaskFilterMenu?.close({ fromNavigation: true });
  paintWorkspaceFilter();
});
onWorkspaceNamesChange(() => paintWorkspaceFilter());

// ORB-10874: a compact, always-visible restatement of the filters currently
// narrowing the list — the chips already encode this, but not in a
// form a screen reader announces or a glance confirms without reading each
// control. Rendered next to the count so "why am I seeing this many" is
// answered in the same place as "how many is this".
export function renderFilterSummary(context) {
  const node = $("task-filter-summary");
  if (!node) return;
  const order = statusOrder(context);
  const activeStatuses = activeStatusSet(context);
  const parts = [];
  if (activeStatuses.size === 0) {
    parts.push("status: none selected");
  } else if (activeStatuses.size < order.length) {
    parts.push(`status: ${order.filter((s) => activeStatuses.has(s)).join(", ")}`);
  }
  if (notReadyOnly) parts.push("not ready");
  if (pilotWarningsOnly) parts.push("pilot warnings");
  if (myWorkOnly) parts.push(`my work (${myWorkCrewNames().join(", ") || "human crews"})`);
  if (waitingOnly) parts.push("waiting on you");
  if (waitingForYouOnly) parts.push("waiting for you");
  if (isAggregateView()) {
    const workspaceIds = getSelectedWorkspaces();
    const activeIds = activeWorkspaceEntries().map((workspace) => workspace.id);
    if (workspaceIds.length && !filterCoversActive(workspaceIds, activeIds)) {
      parts.push(`workspaces: ${workspaceIds.map((id) => workspaceDisplayName(id)).join(", ")}`);
    }
  }
  node.textContent = parts.length > 0 ? `Filtering by ${parts.join(" · ")}` : "Showing all statuses";
}
