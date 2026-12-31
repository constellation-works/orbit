// Orbit dashboard task pane: the pane render, its head, the resizer and the
// keyboard navigation around it.

import { el, escCloseButton, getWorkspace, hostWriteRefusal, makeCopyButton, onPanelStatus, onWorkspaceChange, panelFailure, readFailureNote, readFailureWords, syncNodes } from './common.js';
import { $, isSmallViewport, isTaskPaneCovered, PHONE_SHEET_QUERY, syncTaskPaneCovered, taskPaneFloors, tasksContentWidth, taskState } from './task-shared.js';
import * as taskShared from './task-shared.js';
import { closeTaskPane, filterTasks, focusTaskRow, openTaskPage, revealTaskRow, selectTask, stopRowInteraction } from './task-nav.js';
import { hasTaskDetail, taskDetailState, taskDrainSignature, taskDrainState, taskReadFailure } from './task-data.js';
import { buildTaskDetail, buildTaskDetailPlaceholder, detailFeedbackSignature, placeTaskHold, refreshTaskHold } from './task-detail.js';
import { buildHostPill, buildWorkspaceRow, refreshDeliverySummary, sizeCrewSelect, workspaceRowShown } from './task-lifecycle.js';
import { buildRiskChip, riskinessSignature } from './task-riskiness.js';
import { buildCrewUpdateControl, buildStatusUpdateControl } from './task-status-controls.js';
import { fixPrSignature, fixPrState, pilotSignature, recoverySignature, refreshAgentRefusals, refreshFixPrControls, taskPullRequestNumber, triageSignature } from './task-agent-actions.js';
import { crewOptionsSignature, feedbackSignature } from './task-crew.js';
import { buildRelationRow, drainDependencyIds, FINISHED_DEPENDENCY_KEY, FINISHED_DEPENDENCY_LABEL, partitionBlockedByTargets, relationTargets } from './task-relations.js';
import * as taskReadiness from './task-readiness.js';
import * as taskComments from './task-comments.js';
import * as taskFields from './task-fields.js';
import { whyStuckSignature } from './task-why-stuck.js';
import { decisionAnswerSignature, refreshDecisionAnswerFeedback, retainDecisionNotes, retireClosedDecisionCards } from './task-decision.js';
import { refreshDecisionSections } from './task-decision-section.js';

// A detail kept for an open draft can refresh its read-only readiness and
// selector displays without touching the editor holding that draft.
function refreshDraftDetails(wrap, task, context, readinessTask = task) {
  retireClosedDecisionCards(wrap, readinessTask);
  refreshDraftHostPill(wrap, task);
  refreshDraftRiskPill(wrap, task);
  refreshDraftWorkspaceRow(wrap, readinessTask);
  refreshDraftCrewControl(wrap, task, context);
  const status = wrap.querySelector(".task-levers-controls .status-cell");
  if (status) {
    const next = buildStatusUpdateControl(readinessTask, context);
    if (!status.isEqualNode(next)) status.replaceWith(next);
  }
  refreshDraftComplexityControl(wrap, readinessTask, context);
  refreshFixPrControls(wrap, task, context);
  refreshAgentRefusals(wrap, task);
  taskFields.refreshFieldCells(wrap, readinessTask);
  refreshTaskHold(wrap, readinessTask);
  taskReadiness.refreshOperatorRecordFeedback(wrap, task);
  refreshDecisionSections(wrap, readinessTask, context);
  refreshDecisionAnswerFeedback(wrap, readinessTask, context);
  if (Array.isArray(readinessTask.context_files)) {
    const tabButton = wrap.querySelector(`#${CSS.escape(`detail-${task.id}-tab-context_files`)}`);
    const countText = String(readinessTask.context_files.length);
    const detail = tabButton?.closest?.(".task-detail");
    if (detail && typeof detail.setTabCount === "function") {
      detail.setTabCount("context_files", countText);
    } else {
      const count = tabButton?.querySelector?.(".detail-tab-count");
      if (count) count.textContent = countText;
    }
    for (const ul of wrap.querySelectorAll(".file-list")) {
      if (!ul.contentionTask) continue;
      ul.contentionTask = readinessTask;
      taskFields.refreshFileList(ul);
    }
  }
  const current = wrap.querySelector(".readiness-list");
  const drain = taskDrainState(task, context);
  // A Readiness row kept without a drain read keeps the summary's words too.
  if (drain || !current) refreshDeliverySummary(wrap, readinessTask, drain);
  if (!current) return;
  if (!drain) return;
  const signature = taskDrainSignature(drain);
  if (current.dataset.drainSignature !== signature) {
    const replacement = taskReadiness.buildReadinessBlock(taskReadiness.readinessOf(readinessTask), drain, readinessTask.workspace_id, readinessTask, context);
    replacement.dataset.drainSignature = signature;
    const parent = current.parentNode;
    if (!parent) return;
    parent.insertBefore(replacement, current);
    parent.removeChild(current);
  }
  refreshBlockedByRow(wrap, readinessTask, drain, context);
}

// Retained details preserve their editor nodes while the task projection is
// refreshed. Reconcile the adjacent host chip in place, creating it when a
// requirement appears and removing it when the requirement returns to Any.
function refreshDraftHostPill(wrap, task) {
  const controls = wrap.querySelector(".task-meta-block .task-levers-controls");
  if (!controls) return;
  const current = controls.querySelector(".task-chip-host");
  const updated = buildHostPill(task);
  if (current && updated) {
    controls.replaceChild(updated, current);
  } else if (current) {
    current.remove();
  } else if (updated) {
    const risk = controls.querySelector(":scope > .task-risk-hint");
    controls.insertBefore(updated, risk || controls.querySelector(".task-levers-help"));
  }
}

// Refresh the estimate without replacing a retained description editor.
function refreshDraftRiskPill(wrap, task) {
  if (task.riskiness === undefined) return;
  const controls = wrap.querySelector(".task-meta-block .task-levers-controls");
  if (!controls) return;
  const current = controls.querySelector(":scope > .task-risk-hint");
  if (current && current.dataset.riskiness === riskinessSignature(task)) return;
  const updated = buildRiskChip(task);
  if (current && updated) controls.replaceChild(updated, current);
  else if (current) current.remove();
  else if (updated) controls.insertBefore(updated, controls.querySelector(".task-levers-help"));
}

// A retained draft keeps its delivery card, so the Workspace row follows the
// page state in place: it leads the card on the full page and leaves the pane.
function refreshDraftWorkspaceRow(wrap, task) {
  const card = wrap.querySelector ? wrap.querySelector(".task-delivery-card") : null;
  if (!card) return;
  const current = card.querySelector(":scope > .task-delivery-row.workspace");
  if (!workspaceRowShown(task)) {
    if (current) current.remove();
  } else if (!current) {
    card.insertBefore(buildWorkspaceRow(task), card.querySelector(":scope > .task-delivery-row"));
  }
}

// The drain read lands after the detail is shown, so the dependency rows are
// derived from that same entry. An id Readiness displays stays off both rows.
// A done target moves to Finished; an unfinished one keeps Blocked by, and
// each row returns when the entry stops covering it.
function refreshBlockedByRow(wrap, task, drain, context) {
  const card = wrap.querySelector ? wrap.querySelector(".task-delivery-card") : null;
  if (!card) return;
  const relations = relationTargets(Array.isArray(task.relations) ? task.relations : []);
  const blocked = relations.find(({ key }) => key === "blocked_by");
  // Only ids the rendered Readiness block actually displays are covered; a
  // retained detail without one keeps every unfinished Blocked by link.
  const displayed = new Set(Array.from(wrap.querySelectorAll(".readiness-list .readiness-dependency a"))
    .map((link) => link.textContent));
  const covered = new Set([...drainDependencyIds(drain)].filter((id) => displayed.has(id)));
  const { blocking, finished } = partitionBlockedByTargets(
    blocked ? blocked.targets : [],
    task.resolved_dependencies,
    covered,
  );
  syncDeliveryRelationRow(card, "blocked_by", blocked ? blocked.label : "blocked by", blocking, context);
  syncDeliveryRelationRow(card, FINISHED_DEPENDENCY_KEY, FINISHED_DEPENDENCY_LABEL, finished, context);
}

function relationButtonIds(row) {
  return Array.from(row.querySelectorAll(".task-delivery-relation")).map((button) => button.textContent);
}

// Replace one relation row when its ids change. Blocked by leads the relation
// rows. Finished follows it, still ahead of every other relation, Readiness
// and Location.
function syncDeliveryRelationRow(card, key, label, ids, context) {
  const existing = Array.from(card.children).filter((child) =>
    child.classList && child.classList.contains("relation") && child.dataset.relation === key);
  const shown = existing.flatMap(relationButtonIds);
  if (existing.length === 1 && shown.length === ids.length && shown.every((target, index) => target === ids[index])) return;
  for (const child of existing) child.remove();
  if (!ids.length) return;
  const row = buildRelationRow(key, label, ids, context);
  const anchor = deliveryRelationAnchor(card, key);
  if (anchor) card.insertBefore(row, anchor);
  else card.appendChild(row);
}

function deliveryRelationAnchor(card, key) {
  const children = Array.from(card.children);
  const rests = (child) => child.classList && (
    child.classList.contains("relation") ||
    child.classList.contains("readiness") ||
    child.classList.contains("location"));
  if (key === "blocked_by") return children.find(rests) || null;
  const blocked = children.find((child) => child.dataset && child.dataset.relation === "blocked_by");
  if (blocked) return blocked.nextElementSibling;
  return children.find(rests) || null;
}

function refreshDraftCrewControl(wrap, task, context) {
  const control = wrap.querySelector(".task-meta-block .crew-cell.task-chip-crew");
  const select = control && control.querySelector("select");
  if (!select) return;

  const refreshed = buildCrewUpdateControl(task, context, { withChip: false });
  const refreshedSelect = refreshed.querySelector("select");
  if (!refreshedSelect) return;

  const value = refreshedSelect.value;
  select.replaceChildren(...refreshedSelect.children);
  select.value = value;
  select.disabled = refreshedSelect.disabled;
  select.title = refreshedSelect.title;
  select.dataset.currentValue = refreshedSelect.dataset.currentValue;
  select.dataset.staleCurrentValue = refreshedSelect.dataset.staleCurrentValue;
  sizeCrewSelect(select);

  const oldFeedback = control.querySelector(":scope > .mutation-feedback");
  if (oldFeedback) oldFeedback.remove();
  const newFeedback = refreshed.querySelector(":scope > .mutation-feedback");
  if (newFeedback) control.appendChild(newFeedback);
}
function refreshDraftComplexityControl(wrap, task, context) {
  // A summary record can omit complexity; only a full record may repaint it.
  if (!task || task.complexity === undefined) return;
  const control = wrap.querySelector(".complexity-cell");
  const select = control && control.querySelector("select");
  if (!select) return;
  const refreshed = taskFields.buildComplexityUpdateControl(task, context);
  const refreshedSelect = refreshed.querySelector("select");
  if (!refreshedSelect) return;
  const value = refreshedSelect.value;
  select.replaceChildren(...refreshedSelect.children);
  select.value = value;
  select.disabled = refreshedSelect.disabled;
  select.title = refreshedSelect.title;
  const oldFeedback = control.querySelector(":scope > .mutation-feedback");
  if (oldFeedback) oldFeedback.remove();
  const newFeedback = refreshed.querySelector(":scope > .mutation-feedback");
  if (newFeedback) control.appendChild(newFeedback);
}
function taskActionSignature(task) {
  return [pilotSignature(task), triageSignature(task), recoverySignature(task), whyStuckSignature(task)].join("|");
}

// The pinned resolver result shares the normal detail's crew control. Only
// the dock needs the outside-the-list note; full-page CSS hides that box. A
// task the filter matches is only further down its section than the rows
// loaded, so it carries no note [ORB-24677].
function buildPinnedTask(ptask, context) {
  const outside = filterTasks([ptask], context).length === 0;
  const row = el("div", { class: "pinned-external" }, [
    outside ? el("span", { class: "pinned-note", text: `Not in the current list · ${ptask.status}` }) : null,
  ]);
  row.hidden = !outside;
  stopRowInteraction(row);
  // Read the pinned task's Fix PR readiness like a list detail does, so its
  // pending flag and answer reach the hash below.
  if (ptask.status === "review" && taskPullRequestNumber(ptask)) fixPrState(ptask, context);
  row.dataset.hash = `${outside}-${workspaceRowShown(ptask)}-${ptask.id}-${ptask.title}-${ptask.status}-${ptask.crew || ""}-${ptask.resolved_crew || ""}-${crewOptionsSignature()}-${feedbackSignature(taskState.crewFeedback, taskShared.taskDispatchIdentity(ptask))}`;

  const drain = taskDrainState(ptask, context);
  const detail = buildTaskDetail(ptask, context, drain);
  // The action handlers find the live detail by this id to place a refresh or
  // ship failure on it, as they do for a list task's detail.
  detail.id = `detail-${ptask.id}`;
  const readiness = detail.querySelector(".readiness-list");
  if (readiness) readiness.dataset.drainSignature = taskDrainSignature(drain);

  const wrap = el("div", { class: "pinned-task-wrap" }, [row, detail]);
  wrap.teardown = () => taskComments.disconnectCommentCards(wrap);
  wrap.dataset.key = `pinned-${taskShared.taskDispatchIdentity(ptask)}`;
  wrap.dataset.hash = `${row.dataset.hash}-${JSON.stringify(ptask)}-${taskDrainSignature(drain)}-${detailFeedbackSignature(ptask)}-${taskActionSignature(ptask)}-${fixPrSignature(ptask)}-${taskReadiness.operatorRecordSignature(ptask)}-${decisionAnswerSignature(ptask)}-${taskState.shipInFlightTaskIds.has(taskShared.taskDispatchIdentity(ptask))}-${hostWriteRefusal()}`;
  return wrap;
}
/* ORB-11655: a comment or reject form, or an open field editor (ORB-12235),
   holds text the operator is still typing, so the 30 s refresh must not rebuild
   the node that contains it — not even when the task itself changed. Collect the
   live top-level nodes holding one, keyed the way syncNodes keys them, and reuse
   them verbatim. The detail resumes tracking task data as soon as it closes.
   The nested lookups are for the pinned-task wrapper, whose draft marker sits on
   the detail inside it rather than on the keyed node itself. */
function openDraftNodes(body) {
  const drafts = new Map();
  for (const node of Array.from(body.children)) {
    if (!node.dataset.key) continue;
    const holdsDraft =
      node.dataset.draft ||
      node.dataset.editing ||
      node.querySelector?.("[data-draft]") ||
      node.querySelector?.("[data-editing]");
    if (holdsDraft) drafts.set(node.dataset.key, node);
  }
  return drafts;
}
// The task the pane shows, for a failed read that arrives between renders.
let openTask = null;
let openTaskPinned = false;

// Keep the phone failed-read notice clear of any visible footer and reserve
// matching end-of-tab clearance, without shifting the footer or visible lines.
let taskReadResizeObserver = null;
let taskReadObserved = [];

function syncTaskReadObservers(...nodes) {
  if (typeof ResizeObserver !== "function") return;
  const next = nodes.filter(Boolean);
  if (next.length === taskReadObserved.length && next.every((node, i) => node === taskReadObserved[i])) return;
  if (!taskReadResizeObserver) {
    taskReadResizeObserver = new ResizeObserver(() => positionTaskReadNote());
  }
  taskReadResizeObserver.disconnect();
  for (const node of next) taskReadResizeObserver.observe(node);
  taskReadObserved = next;
}

// A short Comments thread leaves its footer resting above the foot of the
// scroll view. Returns how far above, as laid out without the notice's room and
// independent of the scroll position: 0 once the footer sticks to the foot.
function taskReadFooterSlack(body, panel, footer) {
  const room = parseFloat(window.getComputedStyle(panel).paddingBottom) || 0;
  const contentEnd = panel.getBoundingClientRect().bottom - room + footer.getBoundingClientRect().height
    - body.getBoundingClientRect().top - body.clientTop + body.scrollTop;
  return Math.max(0, body.clientHeight - contentEnd);
}

function positionTaskReadNote() {
  const pane = $("task-detail-pane");
  if (!pane) return;
  const note = pane.querySelector?.(":scope > .task-read-note");
  // Back to the notice's place at the foot of the pane, to measure it there.
  pane.style.removeProperty("--task-read-bottom");
  if (!note) {
    pane.style.removeProperty("--task-read-room");
    pane.style.removeProperty("--task-read-footer-bottom");
    syncTaskReadObservers();
    return;
  }
  const body = $("task-detail-body");
  const footer = Array.from(pane.querySelectorAll(".task-action-footer"))
    .find((node) => !node.hidden && node.getClientRects().length > 0) || null;
  const panel = footer?.parentElement?.querySelector(":scope > .detail-tabpanel:not([hidden])") || null;
  const band = footer?.parentElement?.querySelector(":scope > .detail-band") || null;
  syncTaskReadObservers(note, footer, panel, band, body);
  const noteRect = note.getBoundingClientRect();
  const noteHeight = Math.ceil(noteRect.height || note.offsetHeight || 0);
  let room = noteHeight > 0 ? noteHeight + 16 : 0;
  let slack = 0;
  const footerRect = footer?.getBoundingClientRect();
  if (footerRect && footerRect.height > 0) {
    let footerTop = footerRect.top;
    let footerAboveNote = false;
    // Only the Comments footer follows its content; the others already sit at
    // the foot of the view.
    if (footer.dataset.footerTab === "comments" && body && panel) {
      slack = taskReadFooterSlack(body, panel, footer);
      const footerBottom = body.getBoundingClientRect().top + body.clientTop + body.clientHeight - slack;
      footerTop = footerBottom - footerRect.height;
      footerAboveNote = slack > 0 && footerBottom + 8 <= noteRect.top;
    }
    if (footerAboveNote) {
      // The notice fits under the footer: nothing needs to move or clear it.
      room = 0;
      slack = 0;
    } else {
      const aboveFooter = pane.getBoundingClientRect().bottom - footerTop;
      if (aboveFooter > 0) pane.style.setProperty("--task-read-bottom", `${Math.ceil(aboveFooter) + 8}px`);
      // The room lengthens the tab above the footer; holding the footer where
      // it rests lets the thread scroll clear without carrying it down.
      if (room > 0) room += Math.ceil(slack);
    }
  }
  if (room > 0) pane.style.setProperty("--task-read-room", `${room}px`);
  else pane.style.removeProperty("--task-read-room");
  if (slack > 0) pane.style.setProperty("--task-read-footer-bottom", `${slack}px`);
  else pane.style.removeProperty("--task-read-footer-bottom");
}

// On a phone the open task covers the Tasks page's message, so it floats a
// failed-read notice over the foot of the pane (clear of any visible action
// footer) without shifting the task content or taking focus or drafts.
function syncTaskReadNote() {
  const pane = $("task-detail-pane");
  if (!pane) return;
  const body = $("task-detail-body");
  const head = body?.querySelector?.(":scope > .task-pane-head");
  let note = pane.querySelector(":scope > .task-read-note");
  let failure = null;
  if (head && openTask && isSmallViewport() && hasTaskDetail(openTask)) {
    const list = panelFailure("tasks-body");
    const own = taskReadFailure(openTask);
    // Use the task's own read time when recorded; only a board-supplied task
    // with no separate detail read falls back to the list's read time.
    if (list) failure = { error: list.error, readAt: own.readAt || (!openTaskPinned ? list.readAt : 0) };
    else if (own.error) failure = own;
  }
  if (!failure && !note) return;
  if (!failure) {
    note.remove();
  } else if (!note) {
    note = readFailureNote(failure.error, { readAt: failure.readAt });
    // Its own sentence here: not one of the page's notes that are said once.
    delete note.dataset.panelStatus;
    note.classList.add("task-read-note");
    pane.appendChild(note);
  } else {
    const words = readFailureWords(failure.error, { readAt: failure.readAt });
    if (note.textContent !== words) note.firstElementChild.textContent = words;
  }
  positionTaskReadNote();
}

// The pane beside the list: a head naming the task with its close and
// full-page controls, then the task's detail. A pinned resolver result shows
// here too, marked as outside the list.
export function renderTaskPane(filtered, context) {
  const pane = $("task-detail-pane");
  const paneBody = $("task-detail-body");
  if (!pane || !paneBody) return;
  const restoreDecisionNotes = retainDecisionNotes(paneBody);
  const ptask = taskState.pinnedExternalTask && taskState.pinnedExternalTask.task ? taskState.pinnedExternalTask.task : null;
  const listTask = !ptask && taskState.selectedTaskId ? filtered.find(taskShared.isSelectedTask) || null : null;
  const shown = ptask || listTask;
  const existing = new Map();
  for (const node of paneBody.children) {
    if (node.dataset.key) existing.set(node.dataset.key, node);
  }
  const drafts = openDraftNodes(paneBody);
  const nodes = [];
  if (shown) {
    nodes.push(buildPaneHead(shown, Boolean(ptask), context));
    if (ptask) {
      const draft = drafts.get(`pinned-${taskShared.taskDispatchIdentity(ptask)}`);
      if (draft) refreshDraftDetails(draft, ptask, context);
      nodes.push(draft || buildPinnedTask(ptask, context));
    } else {
      nodes.push(buildListTaskDetail(listTask, drafts, existing, context));
    }
  } else if (taskState.taskPageId) {
    nodes.push(buildTaskPagePlaceholder(context));
  }
  openTask = shown;
  openTaskPinned = Boolean(ptask);
  syncNodes(paneBody, nodes);
  restoreDecisionNotes();
  // STD-07 R43: a task opened beside the list at a wider width hides when the
  // window narrows to one column, leaving the list with its row marked; a task
  // opened while the list was covered (or as a full page) stays shown.
  const covered = isTaskPaneCovered();
  const open = nodes.length > 0 && (!covered || Boolean(taskState.taskPageId) || taskState.paneOpenedCovered);
  pane.hidden = !open;
  const main = $("tasks-main");
  if (main) {
    main.classList.toggle("task-pane-open", open);
    main.classList.toggle("task-page-mode", open && Boolean(taskState.taskPageId));
  }
  syncPaneChrome(open);
  syncResizerAria();
  syncTaskReadNote();
  if (taskState.focusPaneTitle && open) {
    taskState.focusPaneTitle = false;
    focusPaneHeading();
  }
}
function focusPaneHeading() {
  const title = $("task-detail-body")?.querySelector?.(".task-pane-title");
  if (title && typeof title.focus === "function") title.focus({ preventScroll: true });
}
// A list task's detail node, kept across renders while its payload and
// feedback are unchanged and kept verbatim while it holds a draft.
function buildListTaskDetail(t, drafts, existing, context) {
  const key = `detail-${taskShared.taskDispatchIdentity(t)}`;
  const state = taskDetailState(t, context);
  const draft = drafts.get(key);
  if (draft) {
    refreshDraftDetails(draft, t, context, state.task || t);
    return draft;
  }
  const drain = taskDrainState(t, context);
  // Refresh expired Fix PR readiness before the reuse decision: a pull
  // request's checks and mergeability change on GitHub without any task
  // field changing, so an unchanged detail would otherwise keep a stale
  // button forever. fixPrState starts at most one read and only when the
  // cached entry is missing, stale or for another pull request; its pending
  // flag then changes fixPrSignature below and the detail rebuilds.
  const shownTask = state.task;
  if (shownTask && shownTask.status === "review" && taskPullRequestNumber(shownTask)) fixPrState(shownTask, context);
  // Diff by full task object stringified, plus the feedback the detail's own
  // controls render (the row hash only covers the crew). A placeholder diffs on
  // its read state instead; a detail rendered from the cached projection must
  // not be rebuilt just because a refresh has a read in flight.
  const readState = state.task ? "" : `${state.pending}-${state.error || ""}`;
  const baseHash = `${JSON.stringify(state.task || t)}-${workspaceRowShown(state.task || t)}-${readState}-${crewOptionsSignature()}-${detailFeedbackSignature(t)}-${taskState.shipInFlightTaskIds.has(taskShared.taskDispatchIdentity(t))}-${taskActionSignature(t)}-${taskReadiness.operatorRecordSignature(t)}-${decisionAnswerSignature(state.task || t)}-${fixPrSignature(t)}-${hostWriteRefusal()}`;
  const detailHash = `${baseHash}-${taskDrainSignature(drain)}`;
  const existingDetail = existing.get(key);
  if (existingDetail && existingDetail.dataset.hash === detailHash) return existingDetail;
  // Only the drain readiness changed (its read landed after the detail was
  // shown): repaint that card in place, so the detail — and whatever control
  // in it has focus — is not rebuilt under the operator.
  if (state.task && existingDetail && existingDetail.dataset.baseHash === baseHash && existingDetail.querySelector(".readiness-list")) {
    refreshDraftDetails(existingDetail, t, context, state.task);
    existingDetail.dataset.hash = detailHash;
    return existingDetail;
  }
  const detail = state.task
    ? buildTaskDetail(state.task, context, drain)
    : buildTaskDetailPlaceholder(t, state, context);
  const readiness = detail.querySelector(".readiness-list");
  if (readiness) readiness.dataset.drainSignature = taskDrainSignature(drain);
  detail.dataset.key = key;
  // The row's disclosure and the tabs point here, so the detail needs a real id.
  detail.id = `detail-${t.id}`;
  detail.dataset.hash = detailHash;
  detail.dataset.baseHash = baseHash;
  return detail;
}
function buildPaneHead(task, pinned, context) {
  const page = taskState.taskPageId === task.id;
  // Previous and next step through the list while it is covered (small or
  // medium one-column) and are not rendered while the list is visible beside the pane.
  const showNav = !page && !pinned && isTaskPaneCovered();
  const { rows, index } = showNav ? listTaskPosition(task) : { rows: [], index: -1 };
  const hasPrev = showNav && index > 0;
  const hasNext = showNav && index >= 0 && index < rows.length - 1;
  const prev = showNav ? el("button", {
    class: "task-pane-icon task-pane-prev",
    type: "button",
    "aria-label": "Previous task",
    "aria-description": "Previous task in list (K)",
  }) : null;
  if (prev) {
    prev.disabled = !hasPrev;
    prev.addEventListener("click", (event) =>
      moveTaskSelection(-1, { focusButton: event.detail === 0 ? ".task-pane-prev" : null }));
  }
  const next = showNav ? el("button", {
    class: "task-pane-icon task-pane-next",
    type: "button",
    "aria-label": "Next task",
    "aria-description": "Next task in list (J)",
  }) : null;
  if (next) {
    next.disabled = !hasNext;
    next.addEventListener("click", (event) =>
      moveTaskSelection(1, { focusButton: event.detail === 0 ? ".task-pane-next" : null }));
  }
  const back = page ? escCloseButton("Close task page (Esc)", {
    description: "Back to the task list at this task",
    onClick: () => closeTaskPane(context, { forget: true }),
  }) : null;
  // Open full page stays an icon. Close is the shared "esc" control (R44).
  const full = page ? null : el("button", {
    class: "task-pane-icon task-pane-full",
    type: "button",
    "aria-description": "Open full page (Enter on its row)",
    "aria-label": "Open full page",
  });
  if (full) full.addEventListener("click", () => openTaskPage(task.id, context));
  const close = page ? null : escCloseButton("Close task details (Esc)", {
    onClick: () => closeTaskPane(context, { forget: true }),
  });
  // Keyed by dispatch identity: in the aggregate view two workspaces can
  // hold the same task id.
  const key = `pane-head-${taskShared.taskDispatchIdentity(task)}`;
  // The head carries only the id and title; status, crew, run and dates live in
  // the detail's Details section, which edits them.
  const baseHash = `${taskShared.taskDispatchIdentity(task)}-${task.title}-${pinned}-${page}-${showNav}-${hasPrev}-${hasNext}-${JSON.stringify(task.awaiting_approval || null)}`;
  const title = el("h2", { class: "task-pane-title", id: "task-pane-title", text: task.title || task.id });
  title.tabIndex = -1;
  const waiting = taskReadiness.buildWaitingForYouHead(task);
  const id = makeCopyButton(task.id, { class: "id mono", description: "Copy task ID" });
  const spacer = el("span", { class: "task-pane-spacer" });
  const head = el("div", { class: "task-pane-head" }, [
    el("div", { class: "task-pane-bar" }, page
      ? [id, spacer, back]
      : [id, spacer, prev, next, full, close]),
    title,
    waiting,
  ].filter(Boolean));
  head.dataset.key = key;
  head.dataset.hash = baseHash;
  head.dataset.baseHash = baseHash;
  return head;
}
// A full page whose task is still being read, or could not be.
function buildTaskPagePlaceholder(context) {
  const back = escCloseButton("Close task page (Esc)", {
    description: "Back to the task list at this task",
    onClick: () => closeTaskPane(context),
  });
  const id = makeCopyButton(taskState.taskPageId, { class: "id mono", description: "Copy task ID" });
  const note = el("p", {
    class: taskState.taskPageError ? "panel-placeholder action-error" : "panel-placeholder",
    text: taskState.taskPageError || `Loading ${taskState.taskPageId}…`,
    role: "status",
    "aria-live": "polite",
  });
  const title = el("h2", { class: "task-pane-title", id: "task-pane-title", text: taskState.taskPageId });
  title.tabIndex = -1;
  const bar = el("div", { class: "task-pane-bar" }, [id, el("span", { class: "task-pane-spacer" }), back]);
  const node = el("div", { class: "task-pane-head" }, [bar, title, note]);
  node.dataset.key = `pane-page-${taskState.taskPageId}`;
  node.dataset.hash = taskState.taskPageError || "loading";
  return node;
}
// ---------------------------------------------------------------------------
// The pane's chrome: keyboard, the phone sheet, and the resizable width.

const PANE_WIDTH_KEY = "orbit.dashboard.taskPaneWidth";
const PANE_WIDTH_DEFAULT = 42;
const PANE_WIDTH_MIN = 25;
const PANE_WIDTH_MAX = 70;
let paneWidth = PANE_WIDTH_DEFAULT;
let chromeMode = "none";
let sheetInert = [];

function isEditableTarget(target) {
  return Boolean(target && (target.isContentEditable || (target.closest && target.closest("input, textarea, select"))));
}

function taskIdOfRow(row) {
  return row?.dataset.taskId || null;
}

function visibleListRows() {
  const body = $("tasks-body");
  if (!body) return [];
  return Array.from(body.querySelectorAll("[data-row-focus]"))
    .filter((button) => typeof button.getClientRects !== "function" || button.getClientRects().length > 0)
    .map((button) => button.closest(".row"))
    .filter(Boolean);
}

function listTaskPosition(task) {
  const rows = visibleListRows();
  const workspace = task.workspace_id || taskState.selectedTaskWorkspace || getWorkspace() || "";
  const index = rows.findIndex((row) =>
    taskIdOfRow(row) === task.id && (row.dataset.workspace || "") === workspace);
  return { rows, index };
}

// Roving focus moved to another row: while the pane shows a list task, it
// follows. A pinned result or a full page is not a list selection.
export function followRovingSelection(button) {
  if (!taskState.selectedTaskId || taskState.pinnedExternalTask || taskState.taskPageId || !taskState.paneContext) return;
  const taskId = taskIdOfRow(button.closest ? button.closest(".row") : null);
  const workspace = button.closest(".row")?.dataset.workspace;
  if (taskId && (taskId !== taskState.selectedTaskId || workspace !== taskState.selectedTaskWorkspace)) {
    selectTask(taskId, taskState.paneContext, { workspace });
  }
}

// j/k (and the previous/next head buttons while the list is covered): select
// the next or previous row in the list's current order and keep focus inside
// the pane.
function moveTaskSelection(step, { focusButton = null } = {}) {
  const body = $("tasks-body");
  if (!body || !taskState.paneContext) return false;
  const rows = visibleListRows();
  const workspace = taskState.selectedTaskWorkspace || getWorkspace() || "";
  const at = rows.findIndex((row) =>
    taskIdOfRow(row) === taskState.selectedTaskId && (row.dataset.workspace || "") === workspace);
  const next = at < 0 ? rows[0] : rows[at + step];
  const taskId = next ? taskIdOfRow(next) : null;
  if (!taskId) return false;
  selectTask(taskId, taskState.paneContext, { workspace: next.dataset.workspace, replaceHistory: true });
  if (!isTaskPaneCovered()) revealTaskRow(taskId);
  if (focusButton) {
    const button = $("task-detail-body")?.querySelector?.(focusButton);
    if (button && !button.disabled) button.focus({ preventScroll: true });
    else focusPaneHeading();
  } else {
    focusPaneHeading();
  }
  return true;
}

// While the task covers the list:
// - At small (<=760px), the task covers the entire viewport (header, list and
//   bottom bar), so every sibling up to document.body becomes inert.
// - At medium one-column (>760px and content below list+gap+pane minimum), the
//   task covers the list inside the header and icon rail, so only the list and
//   controls inside #tasks-main become inert while header and rail stay active.
function syncPaneChrome(open) {
  const pane = $("task-detail-pane");
  if (!pane) return;
  const activeTab = !pane.closest?.(".tab-pane:not(.active)");
  const nextMode = !open || !activeTab ? "none"
    : isSmallViewport() ? "small-sheet"
    : isTaskPaneCovered() && !taskState.taskPageId ? "medium-covered"
    : "none";
  if (nextMode === chromeMode) return;
  const prevMode = chromeMode;
  chromeMode = nextMode;
  if (nextMode === "small-sheet") {
    pane.setAttribute("role", "dialog");
    pane.setAttribute("aria-modal", "true");
    pane.setAttribute("aria-labelledby", "task-pane-title");
    setSheetInert(pane, document.body);
  } else {
    if (typeof pane.removeAttribute === "function") {
      pane.removeAttribute("role");
      pane.removeAttribute("aria-modal");
      pane.removeAttribute("aria-labelledby");
    }
    if (nextMode === "medium-covered") {
      setSheetInert(pane, $("tasks-main"));
    } else {
      setSheetInert(null, null);
    }
  }
  if (nextMode !== "none" && prevMode === "none") focusPaneHeading();
}

function setSheetInert(pane, stopAt) {
  for (const node of sheetInert) node.inert = false;
  sheetInert = [];
  if (!pane || !stopAt) return;
  for (let node = pane; node && node.parentElement; node = node.parentElement) {
    for (const sibling of node.parentElement.children) {
      if (sibling === node || sibling.inert || sibling.tagName === "SCRIPT" || sibling.tagName === "DIALOG") continue;
      sibling.inert = true;
      sheetInert.push(sibling);
    }
    if (node.parentElement === stopAt || node.parentElement === document.body) break;
  }
}

function paneWidthBounds() {
  const width = tasksContentWidth();
  if (!(width > 0)) return { min: PANE_WIDTH_MIN, max: PANE_WIDTH_MAX };
  const { listMin, paneMin, gap } = taskPaneFloors();
  const min = Math.max(PANE_WIDTH_MIN, (paneMin / width) * 100);
  const max = Math.min(PANE_WIDTH_MAX, ((width - listMin - gap) / width) * 100);
  return max < min ? { min, max: min } : { min, max };
}

function clampPaneWidth(value, { live = false } = {}) {
  const bounds = live ? paneWidthBounds() : { min: PANE_WIDTH_MIN, max: PANE_WIDTH_MAX };
  return Math.min(bounds.max, Math.max(bounds.min, value));
}

function syncResizerAria() {
  const resizer = $("task-pane-resizer");
  if (!resizer) return;
  const { min, max } = paneWidthBounds();
  const effective = Math.round(Math.min(max, Math.max(min, paneWidth)));
  resizer.setAttribute("aria-valuemin", String(Math.round(min)));
  resizer.setAttribute("aria-valuemax", String(Math.round(max)));
  resizer.setAttribute("aria-valuenow", String(effective));
  resizer.setAttribute("aria-valuetext", `Detail pane ${effective}% of the width`);
}

// The width is a per-viewer presentation preference: storage that is missing
// or refuses (private mode, quota) costs only the remembered width.
function loadPaneWidth() {
  try {
    const raw = window.localStorage.getItem(PANE_WIDTH_KEY);
    const value = raw == null ? NaN : Number(raw);
    return Number.isFinite(value) ? clampPaneWidth(value) : PANE_WIDTH_DEFAULT;
  } catch (_) {
    return PANE_WIDTH_DEFAULT;
  }
}

function savePaneWidth() {
  try {
    window.localStorage.setItem(PANE_WIDTH_KEY, String(paneWidth));
  } catch (_) {
    /* the width still applies for this page */
  }
}

function applyPaneWidth(value, { live = false } = {}) {
  paneWidth = Math.round(clampPaneWidth(value, { live }) * 10) / 10;
  const main = $("tasks-main");
  if (main) main.style.setProperty("--task-pane-width", `${paneWidth}%`);
  syncResizerAria();
}

// The separator between the list and the pane: drag it, or focus it and use
// the arrow keys (Shift for larger steps), Home and End. A double click
// restores the default width.
function wirePaneResizer() {
  const resizer = $("task-pane-resizer");
  const main = $("tasks-main");
  if (!resizer || !main || resizer.dataset.wired === "true") return;
  resizer.dataset.wired = "true";
  let dragging = null;
  const widthAt = (clientX) => {
    const rect = main.getBoundingClientRect();
    const style = window.getComputedStyle(main);
    const left = rect.left + (parseFloat(style.paddingLeft) || 0);
    const right = rect.right - (parseFloat(style.paddingRight) || 0);
    return right > left ? ((right - clientX) / (right - left)) * 100 : paneWidth;
  };
  resizer.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    dragging = event.pointerId;
    if (typeof resizer.setPointerCapture === "function") resizer.setPointerCapture(event.pointerId);
    main.classList.add("task-pane-resizing");
  });
  resizer.addEventListener("pointermove", (event) => {
    if (dragging === event.pointerId) applyPaneWidth(widthAt(event.clientX), { live: true });
  });
  const finish = (event) => {
    if (dragging !== event.pointerId) return;
    dragging = null;
    main.classList.remove("task-pane-resizing");
    savePaneWidth();
  };
  resizer.addEventListener("pointerup", finish);
  resizer.addEventListener("pointercancel", finish);
  resizer.addEventListener("dblclick", () => {
    applyPaneWidth(PANE_WIDTH_DEFAULT);
    savePaneWidth();
  });
  resizer.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const { min, max } = paneWidthBounds();
    const current = Math.min(max, Math.max(min, paneWidth));
    const step = event.shiftKey ? 10 : 2;
    let next = null;
    if (event.key === "ArrowLeft") next = current + step;
    else if (event.key === "ArrowRight") next = current - step;
    else if (event.key === "Home") next = min;
    else if (event.key === "End") next = max;
    if (next == null) return;
    event.preventDefault();
    applyPaneWidth(next, { live: true });
    savePaneWidth();
  });
}

// Wired once at startup. Enter on the selected row opens its full page, Esc
// closes the pane (or leaves the full page), and j/k inside the pane move the
// selection. Keys typed into a field stay with the field.
export function wireTaskPane(context) {
  taskState.paneContext = taskState.paneContext || context;
  applyPaneWidth(loadPaneWidth());
  wirePaneResizer();
  onPanelStatus((bodyId) => {
    if (bodyId === "tasks-body") syncTaskReadNote();
  });
  onWorkspaceChange(() => {
    openTask = null;
    openTaskPinned = false;
    syncTaskReadNote();
  });
  const body = $("tasks-body");
  const pane = $("task-detail-pane");
  if (!body || !pane) return;
  body.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const target = event.target;
    if (!target || !target.matches || !target.matches("[data-row-focus]")) return;
    const taskId = taskIdOfRow(target.closest(".row"));
    const workspace = target.closest(".row").dataset.workspace;
    if (!taskId || !taskShared.isSelectedTask({ id: taskId, workspace_id: workspace }) || taskState.pinnedExternalTask) return;
    event.preventDefault();
    openTaskPage(taskId, taskState.paneContext || context);
  });
  pane.addEventListener("keydown", (event) => {
    if ((event.key !== "j" && event.key !== "k") || event.altKey || event.ctrlKey || event.metaKey) return;
    if (taskState.taskPageId || taskState.pinnedExternalTask || isEditableTarget(event.target)) return;
    if (moveTaskSelection(event.key === "j" ? 1 : -1)) event.preventDefault();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
    if (pane.hidden || pane.getClientRects().length === 0 || isEditableTarget(event.target)) return;
    // The composer and other dialogs of the page keep their own Esc.
    if (event.target && event.target.closest && event.target.closest("[role=dialog]:not(#task-detail-pane), #task-create-panel")) return;
    event.preventDefault();
    closeTaskPane(taskState.paneContext || context, { forget: true });
  });
  // Crossing either the container-width one-column threshold or 760px updates
  // two-line rows, prev/next buttons, R43 pane visibility, inert scope and
  // resizer bounds in one pass.
  let lastCovered = syncTaskPaneCovered();
  const handleLayoutChange = () => {
    const covered = syncTaskPaneCovered();
    syncResizerAria();
    if (covered !== lastCovered) {
      lastCovered = covered;
      if (taskState.paneContext) taskShared.rerender(taskState.paneContext);
      else syncPaneChrome(!pane.hidden);
    }
  };
  if (typeof ResizeObserver === "function") {
    const resize = new ResizeObserver(handleLayoutChange);
    const main = $("tasks-main");
    if (main) resize.observe(main);
    const col = main?.closest?.(".main-col");
    if (col) resize.observe(col);
  }
  try {
    window.matchMedia(PHONE_SHEET_QUERY).addEventListener("change", () => {
      lastCovered = syncTaskPaneCovered();
      syncResizerAria();
      document.querySelectorAll(".task-detail").forEach(placeTaskHold);
      if (taskState.paneContext) taskShared.rerender(taskState.paneContext);
      else syncPaneChrome(!pane.hidden);
    });
  } catch (_) {
    /* no media queries: the pane stays a side pane */
  }
  if (typeof MutationObserver === "function") {
    new MutationObserver(() => {
      if (pane.querySelector(":scope > .task-read-note")) positionTaskReadNote();
    }).observe(pane, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden"] });
  }
  window.addEventListener("resize", () => {
    if (pane.querySelector(":scope > .task-read-note")) positionTaskReadNote();
  });
  // After the router has switched destinations for the same navigation.
  const syncChromeAfterNav = () => setTimeout(() => {
    syncTaskPaneCovered();
    syncPaneChrome(!pane.hidden);
  }, 0);
  window.addEventListener("hashchange", syncChromeAfterNav);
  window.addEventListener("popstate", syncChromeAfterNav);
}
