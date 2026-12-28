// Orbit dashboard task actions row: Ship, the comment and reject forms, Approve and the shared action runner.

import { captureWorkspaceVisit, el, postJson, hostWriteRefusal, isAggregateView, submissionNoticeLines, openModalDialog, writeFailureText } from './common.js';
import { renderMarkdown } from './markdown.js';
import { claimedReviewApproval, handoffApprovalRequest, invalidateDistributedConsole } from './distributed.js';
import { $, taskState, rerender, refreshTasks, canMutateTask, aggregateRefusalTitle, taskWorkspacePath, taskMutationPath, actionErrorNode } from './task-shared.js';
import * as taskShared from './task-shared.js';
import { approvalDecision, decisionsByUrgency, showFirstDecision } from './task-decision.js';
import { humanCrewFor } from './task-crew.js';
import { collapseTask } from './task-nav.js';
import { appendFixPrControls, appendPilotControls, appendRecoveryControls, appendTriageControls, escalationTriage, refreshFixPrControls, taskPullRequestNumber } from './task-agent-actions.js';

const reviewApprovalsInFlight = new Set();

export const APPROVE_STATUSES = new Set(["proposed", "review"]);
const REJECT_STATUSES = new Set(["proposed", "review", "backlog", "in-progress"]);
// Ship dispatches a task through the pipeline, which admits it out of backlog —
// so backlog is the only status where the control means anything.
export const SHIP_STATUSES = new Set(["backlog"]);
// Run pilot assesses a proposed or backlog task; the server's explicit pilot
// accepts both (`pilot_assessable_status`).
const PILOT_STATUSES = new Set(["proposed", "backlog"]);
// Rows whose quick-action cell links the delivery pull request, when the task
// has one and the cell holds nothing else.
export const PULL_REQUEST_LINK_STATUSES = new Set(["review", "in-progress"]);

export function buildActionsRow(task, detail, context, { includeLifecycle = true, includeComment = true } = {}) {
  const kind = includeComment ? "comment-actions" : "lifecycle-actions";
  const actions = el("div", { class: `actions task-action-row ${kind}` });
  const mutable = canMutateTask(task);
  // A human crew's task is operator work no drain admits, so it has no Ship.
  if (includeLifecycle && SHIP_STATUSES.has(task.status) && !humanCrewFor(task)) {
    const shipped = taskState.shipInFlightTaskIds.has(taskShared.taskDispatchIdentity(task));
    const btn = el("button", {
      class: "action ship",
      text: shipped ? "shipping" : "ship",
      "aria-description": shipped
        ? "A ship run is already in flight for this task"
        : "Dispatch this task through the pipeline with its own crew",
    });
    btn.disabled = shipped || !mutable;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      shipTask(task, detail, btn, context);
    });
    actions.appendChild(btn);
  }
  if (includeComment) {
    const btn = el("button", { class: "action comment", text: "comment" });
    btn.disabled = !mutable;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      showCommentForm(task, detail, actions, context);
    });
    actions.appendChild(btn);
  }
  const decision = approvalDecision(task);
  if (includeLifecycle && decision) {
    actions.appendChild(el("span", { class: "muted answer-first-note", text: `Answer decision ${decision.id} above before approving.` }));
  }
  if (includeLifecycle && APPROVE_STATUSES.has(task.status) && !decision) {
    const reviewNeedsWorkspace = task.status === "review" && isAggregateView();
    const btn = el("button", { class: "action approve", text: "approve",
      ...(reviewNeedsWorkspace ? { "aria-description": aggregateRefusalTitle("Approve", "approve") } : {}),
    });
    btn.disabled = !mutable || reviewNeedsWorkspace;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      if (task.status === "review") approveReviewTask(task, detail, btn, context);
      else runAction(task, "approve", detail, null, btn, context);
    });
    actions.appendChild(btn);
  }
  if (includeLifecycle && REJECT_STATUSES.has(task.status)) {
    const btn = el("button", { class: "action reject", text: "reject" });
    btn.disabled = !mutable;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      showRejectForm(task, detail, actions, context);
    });
    actions.appendChild(btn);
  }
  if (includeLifecycle && task.status === "review" && taskPullRequestNumber(task)) appendFixPrControls(actions, task, detail, context, mutable);
  if (includeLifecycle && PILOT_STATUSES.has(task.status)) appendPilotControls(actions, task, detail, context, mutable);
  if (includeLifecycle && escalationTriage(task)) appendTriageControls(actions, task, detail, context, mutable);
  if (includeLifecycle && (task.status === "blocked" || task.why_stuck || task.published_candidate)) appendRecoveryControls(actions, task, detail, context, mutable);
  if (includeLifecycle && task.status !== "archived") {
    const btn = el("button", { class: "action archive", text: "archive" });
    btn.disabled = !mutable;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      runAction(task, "archive", detail, null, btn, context, {
        close: { status: "archived", force: task.status === "done" || task.status === "rejected" },
        confirmEvenWithoutRuns: true,
      });
    });
    actions.appendChild(btn);
  }
  if (includeLifecycle && decisionsByUrgency(task).length) prependAnswer(actions, task, detail, mutable);
  if (includeLifecycle || includeComment) {
    const refusal = hostWriteRefusal();
    if (refusal) actions.appendChild(el("span", { class: "host-read-only-note", text: refusal }));
  }
  return actions.children.length ? actions : null;
}

// Tasks whose phone bar shows the actions behind More.
const unfoldedActions = new Set();

// On a phone the bar of a task with an open decision is Answer, with the
// task's other actions behind More. Wider bars hide both controls and show
// every action.
function prependAnswer(actions, task, detail, mutable) {
  const answer = el("button", {
    class: "action answer-first",
    type: "button",
    text: mutable ? "Answer" : "Decision",
    "aria-description": "Go to the open decision and its choices",
  });
  answer.addEventListener("click", (e) => {
    e.stopPropagation();
    showFirstDecision(detail);
  });
  const lead = [answer];
  if (actions.children.length) {
    const key = taskShared.taskDispatchIdentity(task);
    const more = el("button", { class: "action answer-more", type: "button", text: "More", "aria-description": "Show the task's other actions" });
    const show = (open) => {
      actions.classList.toggle("answer-folded", !open);
      more.setAttribute("aria-expanded", String(open));
    };
    more.addEventListener("click", (e) => {
      e.stopPropagation();
      if (!unfoldedActions.delete(key)) unfoldedActions.add(key);
      show(unfoldedActions.has(key));
    });
    show(unfoldedActions.has(key));
    lead.push(more);
  }
  actions.prepend(...lead);
}

// Closing a form swaps the actions row back in, which drops focus to the page.
// Put it back on the control that opened the form.
function restoreActionFocus(actions, selector) {
  const opener = actions.querySelector?.(selector);
  if (opener && typeof opener.focus === "function") opener.focus();
}

// A refresh that fails after the server accepted the action must stay
// visible. The action collapsed the detail before refreshing, so the node it
// started from may be detached or hidden: report on the live detail when one
// is on the page, and otherwise through the task list's action notice.
function liveTaskDetail(task) {
  const detail = $("detail-" + task.id);
  const identity = taskShared.taskDispatchIdentity(task);
  const key = detail?.dataset.key || detail?.closest("[data-key]")?.dataset.key;
  return detail?.isConnected && (key === `detail-${identity}` || key === `pinned-${identity}`) ? detail : null;
}

function reportRefreshFailure(task, context, text) {
  // Render first so the page matches the collapsed state the action set.
  rerender(context);
  const live = liveTaskDetail(task);
  if (live && live.isConnected) {
    live.prepend(actionErrorNode(text));
    return;
  }
  taskState.taskActionNotice = text;
  rerender(context);
}

function refreshFailureText(action, error) {
  return `${action} was accepted, but the view could not refresh: ${error.message || String(error)}. Reload the page to update it.`;
}

function disableActionControls(detail) {
  const controls = [...detail.querySelectorAll(".action")].map(node => ({ node, disabled: node.disabled }));
  for (const { node } of controls) node.disabled = true;
  return () => {
    for (const { node, disabled } of controls) node.disabled = disabled;
  };
}

// Submit a ship run for the task and return its notice text. The caller holds
// the task's ship in-flight guard; it is released once the server answers or
// refuses, so a failed submit leaves the task shippable.
export async function postShip(task, visit) {
  const requestPath = visit.path(taskWorkspacePath(task, "/api/workflows/ship"));
  const dispatchKey = taskShared.taskDispatchIdentity(task);
  try {
    const result = await postJson(requestPath, { task_ids: [task.id] });
    const runId = result && result.run_id ? result.run_id : "(no run id)";
    const state = result && result.state ? result.state : "submitted";
    return [`${task.id}: ship run ${runId} ${state}`, ...submissionNoticeLines(result)].join("\n");
  } finally {
    if (visit.isCurrent()) taskState.shipInFlightTaskIds.delete(dispatchKey);
  }
}

async function requireTaskRefresh(context) {
  if (await refreshTasks(context, { reportFailure: false }) === false) throw new Error("dashboard refresh failed");
}

async function shipTask(task, detail, btnNode, context) {
  const visit = captureWorkspaceVisit();
  const dispatchKey = taskShared.taskDispatchIdentity(task);
  if (!canMutateTask(task)) return;
  if (taskState.shipInFlightTaskIds.has(dispatchKey)) return;
  taskState.shipInFlightTaskIds.add(dispatchKey);
  const prior = detail.querySelector(".action-error");
  if (prior) prior.remove();
  const restoreControls = disableActionControls(detail);
  const oldText = btnNode.textContent;
  btnNode.innerHTML = `<span class="spinner"></span>wait`;
  let dispatched = false;
  try {
    const notice = await postShip(task, visit);
    dispatched = true;
    if (!visit.isCurrent()) return;
    taskState.taskActionNotice = notice;
    collapseTask(task.id, task.workspace_id);
    await requireTaskRefresh(context);
    if (visit.isCurrent()) { restoreControls(); btnNode.textContent = oldText; }
  } catch (error) {
    if (!visit.isCurrent()) return;
    if (dispatched) {
      restoreControls();
      btnNode.textContent = oldText;
      reportRefreshFailure(task, context, refreshFailureText("Ship", error));
      return;
    }
    restoreControls();
    // A refresh may have replaced the detail while this request was pending.
    rerender(context);
    detail = liveTaskDetail(task);
    if (detail) {
      btnNode = detail.querySelector(".action.ship") || btnNode;
      btnNode.textContent = oldText;
      detail.prepend(actionErrorNode(writeFailureText(error, `ship failed: ${error.message || String(error)}`)));
    } else {
      taskState.taskActionNotice = writeFailureText(error, `ship failed: ${error.message || String(error)}`);
      rerender(context);
    }
  }
}

function setDetailDraft(detail, kind, open) {
  const drafts = new Set((detail.dataset.draft || "").split(",").filter(Boolean));
  if (open) drafts.add(kind);
  else drafts.delete(kind);
  if (drafts.size) detail.dataset.draft = [...drafts].join(",");
  else delete detail.dataset.draft;
}

function showCommentForm(task, detail, actions, context) {
  const form = el("div", { class: "comment-form" });
  form.addEventListener("click", (e) => e.stopPropagation());
  setDetailDraft(detail, "comment", true);
  const ta = el("textarea");
  ta.id = `comment-draft-${task.id}`;
  ta.placeholder = "Markdown is rendered — ## heading, - list, `code`, **bold**";
  const label = el("label", { class: "comment-form-label", text: "Add a comment" });
  label.htmlFor = ta.id;
  const hint = el("div", {
    class: "comment-form-hint",
    text: "Markdown is rendered: **bold** _italic_ `code` ## heading - list",
  });
  const preview = el("div", { class: "comment-preview markdown-body" });
  preview.style.display = "none";
  const buttons = el("div", { class: "actions" });
  const previewToggle = el("button", { class: "action preview", text: "preview" });
  const submit = el("button", { class: "action comment", text: "post" });
  const cancel = el("button", { class: "action cancel", text: "cancel" });
  previewToggle.addEventListener("click", (e) => {
    e.stopPropagation();
    if (preview.style.display !== "none") {
      preview.style.display = "none";
      previewToggle.textContent = "preview";
      return;
    }
    const draft = ta.value.trim();
    const rendered = draft ? renderMarkdown(draft) : null;
    if (rendered !== null) preview.innerHTML = rendered;
    else preview.textContent = draft || "Nothing to preview yet.";
    preview.style.display = "";
    previewToggle.textContent = "hide preview";
  });
  submit.addEventListener("click", async (e) => {
    e.stopPropagation();
    if (!canMutateTask(task)) return;
    const message = ta.value.trim();
    if (!message) {
      ta.focus();
      return;
    }
    const prior = detail.querySelector(".action-error");
    if (prior) prior.remove();
    submit.disabled = true;
    cancel.disabled = true;
    const visit = captureWorkspaceVisit();
    const requestPath = visit.path(taskMutationPath(task, "/comments"));
    let posted = false;
    try {
      await postJson(requestPath, { message });
      posted = true;
      if (!visit.isCurrent()) return;
      // The draft is spent: let the next render rebuild the detail so the
      // posted comment appears.
      setDetailDraft(detail, "comment", false);
      form.replaceWith(actions);
      await requireTaskRefresh(context);
    } catch (error) {
      if (!visit.isCurrent()) return;
      submit.disabled = posted;
      cancel.disabled = false;
      const text = posted
        ? `Comment was posted, but the view could not refresh: ${error.message || String(error)}. Reload the page to update it.`
        : writeFailureText(error, `comment failed: ${error.message || String(error)}`);
      const live = liveTaskDetail(task);
      if (live) live.prepend(actionErrorNode(text));
      else { taskState.taskActionNotice = text; rerender(context); }
    }
  });
  cancel.addEventListener("click", (e) => {
    e.stopPropagation();
    setDetailDraft(detail, "comment", false);
    form.replaceWith(actions);
    restoreActionFocus(actions, ".action.comment");
  });
  buttons.appendChild(previewToggle);
  buttons.appendChild(submit);
  buttons.appendChild(cancel);
  form.appendChild(label);
  form.appendChild(ta);
  form.appendChild(hint);
  form.appendChild(preview);
  form.appendChild(buttons);
  actions.replaceWith(form);
  ta.focus();
}

function showRejectForm(task, detail, actions, context) {
  const form = el("div", { class: "reject-form" });
  form.addEventListener("click", (e) => e.stopPropagation());
  setDetailDraft(detail, "reject", true);
  const ta = el("textarea");
  ta.placeholder = "reason for rejection";
  const buttons = el("div", { class: "actions" });
  const submit = el("button", { class: "action reject", text: "submit" });
  const cancel = el("button", { class: "action cancel", text: "cancel" });
  submit.addEventListener("click", (e) => {
    e.stopPropagation();
    const note = ta.value.trim();
    if (!note) {
      ta.focus();
      return;
    }
    runAction(task, "reject", detail, { note }, submit, context, {
      close: { status: "rejected" },
      onAccepted: () => form.replaceWith(actions),
    });
  });
  cancel.addEventListener("click", (e) => {
    e.stopPropagation();
    setDetailDraft(detail, "reject", false);
    form.replaceWith(actions);
    refreshFixPrControls(detail, task, context);
    restoreActionFocus(actions, ".action.reject");
  });
  buttons.appendChild(submit);
  buttons.appendChild(cancel);
  form.appendChild(ta);
  form.appendChild(buttons);
  actions.replaceWith(form);
  ta.focus();
}

const CLOSE_LABELS = {
  archived: "Archive",
  rejected: "Reject",
  done: "Mark done",
};

export function closesTask(status) {
  return Object.hasOwn(CLOSE_LABELS, status);
}

// The first request only inspects the owner's current state. The second
// carries the run IDs covered by the confirmation, including an empty list, and
// the landing status the operator confirmed when no landing is known.
export async function postTaskClose(task, payload, visit, { confirmEvenWithoutRuns = false, collectNote = false } = {}) {
  const path = visit.path(taskMutationPath(task, "/close"));
  const body = { ...payload, expected_status: task.status };
  const { active_runs: runs, landing } = await postJson(path, body);
  if (!visit.isCurrent()) return null;
  // The owner sends a landing detail only when it has a question to ask.
  const unlanded = landing?.detail ? landing : null;
  if (runs.length || confirmEvenWithoutRuns || unlanded) {
    const confirmed = await confirmTaskClose(task, payload, runs.length, collectNote, unlanded?.detail);
    if (!confirmed || !visit.isCurrent()) return null;
    if (confirmed.note) body.note = confirmed.note;
    if (unlanded) body.confirmed_landing = unlanded.status;
  }
  return postJson(path, { ...body, confirmed_runs: runs });
}

function confirmTaskClose(task, { status, force }, count, collectNote, landingQuestion) {
  const action = CLOSE_LABELS[status];
  const runCount = `${count} active run${count === 1 ? "" : "s"}`;
  const target = status === "done" ? `Mark ${task.id} done` : `${action} ${task.id}`;
  const title = `${target}?`;
  const button = count ? `${action} and cancel ${count === 1 ? "run" : "runs"}` : action;
  const override = "This overrides the task’s normal status transitions and is recorded in its history.";
  const consequence = count ? `This will cancel ${runCount}.` : "";
  const fallback = () => {
    const prompt = [title, landingQuestion, consequence, force ? override : ""].filter(Boolean).join("\n\n");
    return typeof window.confirm === "function" && window.confirm(prompt) ? {} : null;
  };
  return openModalDialog({
    title,
    className: "force-override-dialog status-hold-dialog",
    fallback,
    build: settle => {
      const body = el("div", { class: "dialog-body" });
      if (landingQuestion) body.append(el("p", { text: landingQuestion }));
      if (consequence) body.append(el("p", { text: consequence }));
      if (force) body.append(el("p", { text: override }));
      const input = collectNote ? el("input", { class: "status-hold-note-input", type: "text", maxlength: "500" }) : null;
      if (input) body.append(el("label", { class: "status-hold-note-field" }, [
        el("span", { class: "status-hold-note-label", text: "Note (optional)" }), input,
      ]));
      const keep = el("button", { class: "action cancel", text: "Keep working", type: "button" });
      const confirm = el("button", { class: `action ${status === "done" ? "save" : status === "archived" ? "archive" : "reject"}`, text: button, type: "button" });
      keep.addEventListener("click", () => settle(null));
      confirm.addEventListener("click", () => settle({ note: input?.value.trim() }));
      return {
        body: body.childElementCount ? body : null,
        actions: el("div", { class: "force-override-actions dialog-actions" }, [confirm, keep]),
        initialFocus: keep,
      };
    },
  });
}

async function runAction(task, kind, detail, body, btnNode, context, opts = {}) {
  const visit = opts.visit || captureWorkspaceVisit();
  if (!visit.isCurrent()) return;
  const requestPath = visit.path(opts.path ? taskWorkspacePath(task, opts.path) : taskMutationPath(task, `/${kind}`));
  if (!canMutateTask(task)) return;
  // Disable action controls while in flight to prevent double-clicks.
  const restoreControls = disableActionControls(detail);
  let oldText = "";
  if (btnNode && btnNode.tagName === "BUTTON") {
    oldText = btnNode.textContent;
    btnNode.innerHTML = `<span class="spinner"></span>wait`;
  }
  // Clear any prior error
  const prior = detail.querySelector(".action-error");
  if (prior) prior.remove();
  let accepted = false;
  try {
    try {
      if (opts.close) {
        const result = await postTaskClose(task, { ...opts.close, ...body }, visit, opts);
        if (!result) {
          restoreControls();
          if (btnNode) btnNode.textContent = oldText;
          return;
        }
      } else {
        await postJson(requestPath, body || {}, { ignoreSuccessBody: true });
      }
    } catch (error) {
      // A typed refusal (the handoff approval's stale or uncertain-merge
      // conflicts) names what to do next; keep its remedy with the message.
      throw Object.assign(new Error(writeFailureText(error, `${kind} failed: ${error.message || String(error)}`)), error && error.remedy ? { remedy: error.remedy } : {});
    }
    accepted = true;
    if (!visit.isCurrent()) return;
    // The submitted draft (the reject form) is spent: let the next render
    // rebuild the detail, including a full-page task that does not collapse.
    setDetailDraft(detail, "reject", false);
    if (opts.onAccepted) opts.onAccepted();
    collapseTask(task.id, task.workspace_id);
    if (opts.successNotice) taskState.taskActionNotice = opts.successNotice;
    await requireTaskRefresh(context);
    if (visit.isCurrent()) {
      restoreControls();
      if (btnNode && btnNode.tagName === "BUTTON") btnNode.textContent = oldText;
    }
  } catch (err) {
    if (!visit.isCurrent()) return;
    if (accepted) {
      restoreControls();
      if (btnNode && btnNode.tagName === "BUTTON") btnNode.textContent = oldText;
      reportRefreshFailure(task, context, refreshFailureText(kind, err));
      return;
    }
    restoreControls();
    if (btnNode && btnNode.tagName === "BUTTON") btnNode.textContent = oldText;
    const live = liveTaskDetail(task);
    if (live) live.prepend(actionErrorNode(String(err.message || err), err && err.remedy));
    else { taskState.taskActionNotice = String(err.message || err); rerender(context); }
  }
}

const reviewApprovalKey = (task, visit) => `${visit.revision}:${task.id}`;

/// Take the shared approval guard for this review task and visit. Returns the
/// release function, or null when an approval already holds it. The holder
/// releases it once its approval settles, so the other control stays refused
/// for the whole claim read, POST and refresh.
export function holdReviewApproval(task, visit) {
  const key = reviewApprovalKey(task, visit);
  if (reviewApprovalsInFlight.has(key)) return null;
  reviewApprovalsInFlight.add(key);
  return () => { reviewApprovalsInFlight.delete(key); };
}

/// Read the claim state that decides how a review task is approved. Resolves
/// null when no claim is readable: the ordinary path then reports the owner's
/// answer. The caller holds the approval guard (`holdReviewApproval`).
export async function readReviewClaim(task) {
  try {
    return await claimedReviewApproval(task.id);
  } catch (_) {
    return null;
  }
}

/// The handoff approval request for a claimed review task, or null when the
/// ordinary approval applies. Building it invalidates the distributed console.
export function handoffApproval(task, claimed) {
  if (!claimed || !claimed.claim) return null;
  const request = handoffApprovalRequest(claimed.claim);
  invalidateDistributedConsole();
  return { path: request.path, body: request.body, notice: `${task.id}: handoff approved; the owner landing job completes it` };
}

/// Approve a review task. A task delivered by a distributed claim is approved
/// through its handoff, which records completion authority for the exact
/// candidate and starts the owner's landing job; a plain status write would
/// be refused while the claim protects the task.
async function approveReviewTask(task, detail, btnNode, context) {
  if (isAggregateView() || !canMutateTask(task)) return;
  const visit = captureWorkspaceVisit();
  const release = holdReviewApproval(task, visit);
  if (!release) return;
  try {
    if (btnNode) btnNode.disabled = true;
    let claimed;
    try {
      claimed = await readReviewClaim(task);
    } finally {
      if (btnNode) btnNode.disabled = false;
    }
    // Admission is asynchronous; a task detail from an earlier workspace visit
    // must not approve a same-named task through the new ambient workspace.
    if (!visit.isCurrent()) return;
    if (!claimed) return await runAction(task, "approve", detail, null, btnNode, context, {
      visit,
      close: { status: "done", review_approval: true },
    });
    if (claimed.refusal) {
      const prior = detail.querySelector(".action-error");
      if (prior) prior.remove();
      detail.prepend(actionErrorNode(`approve: ${claimed.refusal}`));
      return undefined;
    }
    const handoff = handoffApproval(task, claimed);
    return await runAction(task, "approve", detail, handoff.body, btnNode, context, {
      visit,
      path: handoff.path,
      successNotice: handoff.notice,
    });
  } finally {
    release();
  }
}
