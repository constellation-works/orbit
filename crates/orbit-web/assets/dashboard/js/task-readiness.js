// Orbit dashboard task readiness, pilot warnings and operator records.

import { captureWorkspaceVisit, el, fetchJson, patchJson, postJson, runHref, bindTaskLink, writeFailureText } from './common.js';
import { drainReason, drainReadinessEntry, drainReadinessFor, drainReadinessView, replaceDrainReadinessEntry } from './drain-waits.js';
import { applyUpdatedTask, currentTaskRecord, forgetTaskDetailLoad } from './task-data.js';
import * as taskShared from './task-shared.js';
import * as taskDecision from './task-decision.js';

const OPERATOR_RECORD_REFUSAL_MS = 20000;

// A current host-operational hold is not released by `no-pilot`. Admission
// checks it before the general skip and strips the tag from the hold's
// fingerprint, so Skip pilot is not offered for it.
const HOST_OPERATIONAL_REASON = "host_operational_handoff";

function scheduleOperatorRecordRefusalExpiry(key, message, context) {
  const visit = captureWorkspaceVisit();
  setTimeout(() => {
    if (!visit.isCurrent()) return;
    if (taskShared.taskState.operatorRecordRefusals.get(key) !== message) return;
    taskShared.taskState.operatorRecordRefusals.delete(key);
    taskShared.rerender(context);
  }, OPERATOR_RECORD_REFUSAL_MS);
}

export function readinessOf(task) {
  const readiness = task && task.readiness;
  return readiness && typeof readiness === "object" ? readiness : null;
}

// Blocking gaps first. The sort is stable, so server order holds within a severity.
function readinessGaps(readiness) {
  const gaps = Array.isArray(readiness.gaps) ? readiness.gaps.filter((gap) => gap && gap.code) : [];
  return gaps.sort((a, b) => Number(b.severity === "blocking") - Number(a.severity === "blocking"));
}

export function isNotReady(task) {
  const readiness = readinessOf(task);
  return Boolean(readiness) && readiness.ready === false;
}

export function readinessSignature(task) {
  const readiness = readinessOf(task);
  if (!readiness) return "";
  const gaps = readinessGaps(readiness).map((gap) => `${gap.code}/${gap.severity}${gap.waived ? "/waived" : ""}`).join(",");
  return `${readiness.ready}:${readiness.preparing ? "p" : ""}:${gaps}`;
}

// The row chip, in the os-badge slot: `preparing` while a pilot run holds the
// task, amber when a gap blocks automation, muted when every gap is advisory,
// and nothing for a task that lacks nothing. The tooltip lists each gap.
export function buildReadinessBadge(task) {
  const readiness = readinessOf(task);
  if (!readiness) return [];
  if (readiness.preparing) {
    return [el("span", {
      class: "badge", "data-tone": "unknown",
      text: "preparing",
      title: "A task-pilot run is preparing this task; its readiness settles when the run does",
    })];
  }
  const gaps = readinessGaps(readiness);
  if (gaps.length === 0) return [];
  const blocking = readiness.ready === false;
  return [el("span", {
    class: "badge", "data-tone": blocking ? "warning" : "muted",
    text: `${blocking ? "not ready" : "advisory"} · ${gaps.length}`,
    title: gaps.map((gap) => `${gap.severity}: ${gap.message}`).join("\n"),
  })];
}

// Core supplies only the findings that hold promotion; clients do not
// reinterpret pilot assessments or read the drain's latest-pass snapshot.
export function pilotWarnings(task) {
  return Array.isArray(task.pilot_warnings) ? task.pilot_warnings : [];
}

export function buildPilotWarningBadge(task) {
  const count = pilotWarnings(task).length;
  return count ? [el("span", {
    class: "badge", "data-tone": "warning",
    role: "img",
    "aria-label": `Pilot warnings: ${count} holding findings`,
    title: `Pilot warnings: ${count} holding findings`,
  }, [el("span", { text: "⚠", "aria-hidden": "true" }), ` pilot warnings · ${count}`])] : [];
}

// The server binds these runs to the task; ordinary delivery runs do not
// imply triage. Keep the workspace on links from an aggregate owner view.
export function buildActiveTriageBadges(task) {
  return (Array.isArray(task.active_triage) ? task.active_triage : []).map((triage) => {
    const title = triage.crew ? `Triaging with ${triage.crew}` : "Triaging · crew assignment pending";
    const link = el("a", {
      class: "pill triage-run-link", "data-state": "running",
      text: "triaging",
      title,
      "aria-label": `${title}; view run`,
    });
    link.href = taskShared.taskRunHref(task, triage.run_id);
    link.addEventListener("click", (event) => event.stopPropagation());
    link.addEventListener("keydown", (event) => event.stopPropagation());
    return link;
  });
}

function deliveryAttentionLabel(attention) {
  if (!attention) return null;
  const kind = attention.stalled_kind || attention.blocker;
  if (kind === "failed_checks") return "CI failed";
  if (kind === "conflict") return "conflict";
  if (kind === "landing_stopped") return "delivery stuck";
  if (kind === "delivery_cancelled") return attention.run_state === "interrupted" ? "delivery interrupted" : "delivery cancelled";
  if (attention.blocker) return String(attention.blocker).replaceAll("_", " ");
  if (attention.run_state) return "run failed";
  return "delivery stuck";
}

function deliveryAttentionTitle(task, attention) {
  const parts = [];
  if (attention.failed_step_id) parts.push(`failed step ${attention.failed_step_id}`);
  if (attention.blocker) parts.push(`blocker ${attention.blocker}`);
  if (attention.head_sha) parts.push(`head ${attention.head_sha}`);
  if (attention.attempt != null && attention.budget != null) parts.push(`auto-fix attempt ${attention.attempt} of ${attention.budget}`);
  if (attention.run_state) parts.push(`delivery run ${attention.run_state}`);
  if (attention.repairing) parts.push("a live run is repairing the pull request");
  if (attention.as_of) parts.push(`as of ${attention.as_of}`);
  // A live repair still names the blocker it is repairing.
  const label = deliveryAttentionLabel(attention);
  const state = attention.repairing ? `repairing ${label}` : label;
  return parts.length ? `${task.status} · ${state}: ${parts.join(", ")}` : `${task.status} · ${state}`;
}

// `delivery_attention_error` marks a task whose stored delivery history could
// not be read. That is unknown, not healthy, so the row and the detail name the
// reason. Null when the API reports no such error.
function deliveryAttentionUnavailable(task) {
  const error = task.delivery_attention_error;
  if (!error || typeof error !== "object") return null;
  return String(error.error || "").trim() || "no reason reported";
}

function buildDeliveryAttentionUnavailableBadge(task, reason) {
  const title = `Delivery attention unavailable: ${reason}`;
  return [el("span", {
    class: "pill delivery-attention-unavailable",
    "data-tone": "unknown",
    role: "img",
    "aria-label": title,
    title,
    text: `${task.status} · attention unavailable`,
  })];
}

// A live run repairing the pull request reads `repairing` with its auto-fix
// attempt where the blocker was; the tooltip and aria-label still name the blocker.
export function buildDeliveryAttentionBadge(task) {
  const attention = task.delivery_attention;
  if (!attention) {
    const reason = deliveryAttentionUnavailable(task);
    return reason === null ? [] : buildDeliveryAttentionUnavailableBadge(task, reason);
  }
  const repairing = Boolean(attention.repairing);
  const attempt = attention.attempt != null && attention.budget != null ? ` ${attention.attempt}/${attention.budget}` : "";
  const text = repairing ? `${task.status} · repairing${attempt}` : `${task.status} · ${deliveryAttentionLabel(attention)}`;
  return [el("span", {
    class: "pill",
    "data-state": repairing ? "running" : null,
    "data-live": repairing ? "" : null,
    "data-tone": repairing ? null : "warning",
    role: "img",
    "aria-label": deliveryAttentionTitle(task, attention),
    title: deliveryAttentionTitle(task, attention),
    text,
  })];
}

// The server's shared awaiting-approval state for this task, or null.
export function awaitingApprovalOf(task) {
  const awaiting = task && task.awaiting_approval;
  return awaiting && typeof awaiting === "object" && awaiting.pull_request != null ? awaiting : null;
}

export function isWaitingForYou(task) {
  return Boolean(awaitingApprovalOf(task));
}

// The "Waiting for you" pill for a task whose pull request needs only the
// operator's yes, reading the server's shared state with no rules of its own.
// Both ways (completion hold and workspace review) use the exact same words.
export function buildWaitingForYouBadge(task) {
  const awaiting = awaitingApprovalOf(task);
  if (!awaiting) return [];
  const pr = awaiting.pull_request ? `PR #${awaiting.pull_request}` : "Pull request";
  const title = awaiting.way === "hold"
    ? `${pr} is reviewed with green checks; merge it on GitHub`
    : `${pr} is reviewed with green checks; approve it to land`;
  return [el("span", {
    class: "pill waiting-for-you",
    "data-tone": "warning",
    title,
    text: "Waiting for you",
  })];
}

// The task head's "Waiting for you" pill and a second line saying where the
// operator gives their yes.
export function buildWaitingForYouHead(task) {
  const awaiting = awaitingApprovalOf(task);
  if (!awaiting) return null;
  const pullRequest = taskShared.pullRequestLink(task);
  const prLabel = awaiting.pull_request ? `#${awaiting.pull_request}` : "the pull request";
  const where = el("span", { class: "task-pane-waiting-where" });
  if (awaiting.way === "hold") {
    if (pullRequest && (!awaiting.pull_request || String(pullRequest.number || "") === String(awaiting.pull_request))) {
      const link = el("a", { text: prLabel, target: "_blank", rel: "noopener noreferrer" });
      link.href = pullRequest.url;
      where.append("Merge ", link, " on GitHub");
    } else {
      where.append(`Merge ${prLabel} on GitHub`);
    }
  } else {
    where.append("Approve below to land");
  }
  return el("div", { class: "task-pane-waiting" }, [
    ...buildWaitingForYouBadge(task),
    where,
  ]);
}

function buildDeliveryAttentionUnavailableBanner(reason) {
  return el("section", { class: "task-attention warning delivery-attention delivery-attention-unavailable", "aria-label": "Delivery attention unavailable" }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
    el("div", { class: "task-attention-content" }, [
      el("h3", { class: "task-attention-title", text: "Delivery attention unavailable" }),
      el("p", { class: "task-attention-body", text: `Stored delivery history could not be read: ${reason}` }),
    ]),
  ]);
}

export function buildDeliveryAttentionBanner(task) {
  const attention = task.delivery_attention;
  if (!attention) {
    const reason = deliveryAttentionUnavailable(task);
    return reason === null ? null : buildDeliveryAttentionUnavailableBanner(reason);
  }
  const lines = [];
  if (attention.failed_step_id) lines.push(`Failed step: ${attention.failed_step_id}`);
  if (attention.blocker) lines.push(`Blocker: ${attention.blocker}`);
  if (attention.head_sha) lines.push(`Observed head: ${attention.head_sha}`);
  if (attention.attempt != null && attention.budget != null) lines.push(`Auto-fix attempt ${attention.attempt} of ${attention.budget}`);
  if (attention.run_state) lines.push(`Delivery run: ${attention.run_state}`);
  lines.push(attention.repairing ? "A live run is watching or repairing the pull request." : "No live run is repairing the pull request.");
  if (attention.as_of) lines.push(`As of ${attention.as_of}`);
  const actions = el("div", { class: "task-attention-actions" });
  if (attention.run_id) {
    if (task.job_run_navigable !== false) {
      const run = el("a", { class: "attention-action", text: "View run" });
      run.href = taskShared.taskRunHref(task, attention.run_id);
      run.addEventListener("click", (event) => event.stopPropagation());
      actions.appendChild(run);
    } else {
      actions.appendChild(el("span", { class: "attention-action", text: `Run ${attention.run_id}` }));
    }
  }
  const pullRequest = taskShared.pullRequestLink(task);
  if (pullRequest) {
    const pr = el("a", { class: "attention-action", text: pullRequest.number ? `PR #${pullRequest.number}` : "Pull request" });
    pr.href = pullRequest.url;
    pr.rel = "noopener noreferrer";
    pr.target = "_blank";
    pr.addEventListener("click", (event) => event.stopPropagation());
    actions.appendChild(pr);
  } else if (attention.pr_number) {
    actions.appendChild(el("span", { class: "attention-action", text: `PR #${attention.pr_number}` }));
  }
  const state = attention.repairing ? "Delivery repairing" : "Delivery needs attention";
  return el("section", { class: "task-attention warning delivery-attention", "aria-label": state }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
    el("div", { class: "task-attention-content" }, [
      el("h3", { class: "task-attention-title", text: `${state} · ${deliveryAttentionLabel(attention)}` }),
      ...lines.map((line) => el("p", { class: "task-attention-body", text: line })),
      actions.children.length ? actions : null,
    ]),
  ]);
}

// The pilot's findings on a proposed task as a list, or null without any.
export function buildPilotFindings(task) {
  const findings = pilotWarnings(task);
  if (!findings.length) return null;
  const labels = {
    utility_warnings: "Utility", surface_warnings: "Surface",
    validation_tool_warnings: "Validation tool", blocked_by: "Prerequisite",
    adr_conflicts: "Conflict",
  };
  return el("ul", { class: "pilot-warning-findings" }, findings.map(finding => el("li", {}, [
    el("strong", { text: `${labels[finding.kind] || String(finding.kind).replaceAll("_", " ")}: ` }),
    el("span", { text: finding.text }),
  ])));
}

// The pilot-hold callout on a proposed task: the findings and the plain hold
// explanation. When the pilot warning triage opened a decision, the decision
// section shows the findings instead.
export function buildPilotWarnings(task) {
  const list = buildPilotFindings(task);
  if (!list || taskDecision.pilotHoldDecision(task)) return null;
  const content = el("div", { class: "task-attention-content" }, [
    el("h3", { class: "task-attention-title", text: "Pilot warnings" }),
    el("p", {
      class: "task-attention-body",
      text: "The drain holds this task while these warnings remain. An unenforced prerequisite warning clears automatically when its named task finishes or a dependency edge enforces it. If warnings remain, editing its description, acceptance criteria or context files re-pilots it automatically; a comment does not. An operator can also re-pilot it explicitly.",
    }),
    list,
  ]);
  return el("section", { class: "task-attention warning pilot-warnings", "aria-label": "Pilot warnings" }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
    content,
  ]);
}

// Admission holds apply beyond proposed promotion warnings. When the decision
// channel carries this hold, its existing answer controls are the action set.
export function buildPilotAdmissionHold(task, detail, context) {
  if (!task.resolvable_pilot_admission_hold) return null;
  if ((task.open_decisions || []).some(request => request.gate === "pilot_admission")) return null;
  // The Readiness card owns this remedy once the snapshot names it. Skip
  // pilot cannot release a current host-operational hold, so a second
  // Clear/Approve callout would only repeat the card.
  const snapshot = drainReadinessEntry(task);
  if (snapshot && drainReason(snapshot) === HOST_OPERATIONAL_REASON) return null;
  const content = el("div", { class: "task-attention-content" }, [
    el("h3", { class: "task-attention-title", text: "Pilot admission hold" }),
  ]);
  content.appendChild(el("p", {
    class: "task-attention-body operator-record-note",
    text: "Clear hold records that the held requirement is satisfied; Approve anyway records a deliberate override. Each records your evidence with the decision and releases the hold exactly as the same written record from the command line does.",
  }));
  const actions = el("div", { class: "task-attention-actions operator-record-actions" });
  const mutable = taskShared.canMutateTask(task);
  const disabledDescription = mutable ? "" : taskShared.aggregateRefusalTitle("Operator record", "record an operator decision");
  const clear = el("button", {
    class: "attention-action primary pilot-admission-clear",
    type: "button",
    text: "Clear hold",
    "aria-description": disabledDescription || "Record that the held requirement is satisfied, with your evidence; this clears the pilot admission hold",
  });
  clear.disabled = !mutable;
  clear.addEventListener("click", (e) => { e.stopPropagation(); runOperatorRecord(task, detail, clear, context, { kind: "pilot", verdict: "clear" }); });
  actions.appendChild(clear);
  const approve = el("button", {
    class: "attention-action pilot-admission-approve-anyway",
    type: "button",
    text: "Approve anyway",
    "aria-description": disabledDescription || "Record a deliberate override of the pilot admission hold, with your reason; the task is admitted despite the finding",
  });
  approve.disabled = !mutable;
  approve.addEventListener("click", (e) => { e.stopPropagation(); runOperatorRecord(task, detail, approve, context, { kind: "pilot", verdict: "approve-anyway" }); });
  actions.appendChild(approve);
  content.appendChild(actions);
  content.dataset.operatorRecord = "true";
  content.dataset.operatorRecordFeedback = "true";
  const refusal = operatorRecordRefusalNode(task);
  if (refusal) content.appendChild(refusal);
  return el("section", { class: "task-attention warning pilot-admission-hold", "aria-label": "Pilot admission hold" }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
    content,
  ]);
}

export function operatorRecordSignature(task) {
  return taskShared.taskState.operatorRecordRefusals.get(taskShared.taskDispatchIdentity(task)) || "";
}

// The typed refusal of this task's last operator record, or null.
export function operatorRecordRefusalNode(task) {
  const refusal = operatorRecordSignature(task);
  if (!refusal) return null;
  const node = taskShared.actionErrorNode(refusal);
  node.classList.add("operator-record-refusal");
  return node;
}

// A detail kept for another open draft is not rebuilt, so each operator-record
// host (the pilot hold and the owed-criteria list) repaints its refusal here:
// the note a refused record leaves appears, and a cleared one goes.
export function refreshOperatorRecordFeedback(wrap, task) {
  const refusal = operatorRecordSignature(task);
  for (const host of wrap.querySelectorAll("[data-operator-record-feedback]")) {
    const shown = host.querySelector(":scope > .operator-record-refusal");
    if ((shown ? shown.textContent : "") === refusal) continue;
    if (shown) shown.remove();
    const node = operatorRecordRefusalNode(task);
    if (node) host.appendChild(node);
  }
}

// One-click operator records: pilot-admission decisions and post-deploy
// measurements. Each explains what the record does in a confirmation, asks
// for the required evidence, then posts through the typed operator route,
// which writes the same record the command line writes. A refusal shows its
// typed code and message inline and changes nothing.
export async function runOperatorRecord(task, detail, btnNode, context, request) {
  const visit = captureWorkspaceVisit();
  const key = taskShared.taskDispatchIdentity(task);
  if (btnNode.disabled || !taskShared.canMutateTask(task)) return;
  const recordHost = btnNode.closest("[data-operator-record]");
  let suffix;
  let body;
  let successText;
  if (request.kind === "pilot") {
    const approveAnyway = request.verdict === "approve-anyway";
    const explain = approveAnyway
      ? `Approve anyway for ${task.id}? This records a deliberate override of the pilot admission hold with your reason, and the task is admitted despite the finding.`
      : `Clear hold for ${task.id}? This records that the held requirement is satisfied, with your evidence, and clears the pilot admission hold.`;
    if (typeof window.confirm !== "function" || !window.confirm(explain)) return;
    if (typeof window.prompt !== "function") return;
    const evidence = window.prompt(
      approveAnyway
        ? `Reason for approving ${task.id} anyway (recorded with the decision):`
        : `Evidence that the hold on ${task.id} is satisfied (recorded with the decision):`,
      "",
    );
    if (evidence === null) return;
    if (!evidence.trim()) {
      const message = "[pilot_admission_evidence_required] pilot admission needs evidence; it is recorded with the decision";
      taskShared.taskState.operatorRecordRefusals.set(key, message);
      taskShared.rerender(context);
      scheduleOperatorRecordRefusalExpiry(key, message, context);
      return;
    }
    suffix = "/pilot-admission";
    body = { verdict: request.verdict, evidence: evidence.trim() };
    successText = approveAnyway ? `${task.id}: pilot admission hold approved anyway` : `${task.id}: pilot admission hold cleared`;
  } else {
    const criterion = request.criterion;
    if (typeof window.confirm !== "function" || !window.confirm(
      `Mark criterion ${criterion} met for ${task.id}? This records that the deployed build met criterion ${criterion}, with your measurement evidence, and settles that owed criterion.`,
    )) return;
    if (typeof window.prompt !== "function") return;
    const evidence = window.prompt(`Measurement evidence for criterion ${criterion} on ${task.id} (recorded with the result):`, "");
    if (evidence === null) return;
    if (!evidence.trim()) {
      const message = "[post_deploy_evidence_required] post-deploy record needs evidence; it is recorded with the measurement";
      taskShared.taskState.operatorRecordRefusals.set(key, message);
      taskShared.rerender(context);
      scheduleOperatorRecordRefusalExpiry(key, message, context);
      return;
    }
    suffix = "/post-deploy";
    body = { criterion, evidence: evidence.trim() };
    successText = `${task.id}: criterion ${criterion} recorded met`;
  }
  const requestPath = visit.path(taskShared.taskMutationPath(task, suffix));
  taskShared.taskState.operatorRecordRefusals.delete(key);
  // The controls this request holds, and only those: a retained detail keeps
  // them after the request settles, so each is given back, never one a draft or
  // another request already had disabled.
  const held = Array.from(detail.querySelectorAll(".action, .attention-action")).filter((b) => !b.disabled);
  for (const b of held) b.disabled = true;
  try {
    await postJson(requestPath, body);
  } catch (error) {
    for (const b of held) b.disabled = false;
    if (!visit.isCurrent()) return;
    const code = error && error.code ? error.code : "operator_record_refused";
    const message = writeFailureText(error, `[${code}] ${error.message || String(error)}`);
    taskShared.taskState.operatorRecordRefusals.set(key, message);
    taskShared.rerender(context);
    scheduleOperatorRecordRefusalExpiry(key, message, context);
    return;
  }
  // A retained detail keeps only the settled record's controls disabled:
  // one criterion row, or both alternatives for the same pilot decision.
  // Release before refreshing so a failed read cannot strand unrelated actions.
  for (const b of held) if (!recordHost || b.closest("[data-operator-record]") !== recordHost) b.disabled = false;
  if (!visit.isCurrent()) return;
  taskShared.taskState.taskActionNotice = successText;
  taskShared.notifyDecisionAnswered();
  await taskShared.refreshTasks(context);
}

// The readiness dot beside a backlog task's ID: the pool colour, its words as
// the dot's label and the full wait in the tooltip. A row the snapshot does
// not mention keeps a hidden dot and says nothing.
function buildReadinessDot(task) {
  const readiness = drainReadinessFor(task);
  if (!readiness) return el("span", { class: "ready-dot none", "aria-hidden": "true" });
  const dot = el("span", { class: "ready-dot", role: "img", "aria-label": readiness.label, title: readiness.title });
  dot.dataset.pool = readiness.pool;
  return dot;
}

// A backlog row's second line after its ID: the readiness dot and why the
// task is or is not starting, in the drain snapshot's own words. The dot's
// label already says it to assistive technology, so the visible words are
// hidden from it rather than read twice.
export function buildRowReason(task) {
  const dot = buildReadinessDot(task);
  const readiness = drainReadinessFor(task);
  if (!readiness) return el("span", { class: "row-reason none" }, [dot]);
  const words = readiness.badge ? readiness.badge.text : readiness.label;
  const text = `${words.charAt(0).toUpperCase()}${words.slice(1)}`.replace(/\bmacos\b/g, "macOS");
  return el("span", { class: "row-reason" }, [
    dot,
    el("span", { class: "row-reason-text", text, title: readiness.title, "aria-hidden": "true" }),
  ]);
}

// A task id in the Readiness card: a link to that task in the same workspace,
// which opens it even when the Tasks filter hides it.
function readinessTaskLink(taskId, workspace) {
  const link = el("a", { class: "relation-target mono", text: taskId, title: `Open ${taskId}` });
  return bindTaskLink(link, taskId, workspace ? { workspace } : {});
}

// Drain reasons a task's pilot assessment holds it for, which an operator's
// `no-pilot` skip lifts. A current host-operational hold is not in this set:
// the tag does not release it. An unverified review finding is a review
// gate, not an assessment, so it is not one either.
const PILOT_HOLD_REASONS = new Set([
  "pilot_assessment_stale",
  "pilot_duplicate",
  "pilot_already_landed",
  "pilot_footprint_unresolved",
  "operator_validation_handoff",
  "native_os_required",
]);
const NO_PILOT_TAG = "no-pilot";

function taskTags(task) {
  return Array.isArray(task && task.tags) ? task.tags : [];
}

// Whether the drain holds `task` on its pilot state, so skipping the pilot
// would change its admission.
export function pilotHeld(task, entry) {
  return Boolean(task && entry) && task.status === "backlog"
    && PILOT_HOLD_REASONS.has(drainReason(entry)) && !taskTags(task).includes(NO_PILOT_TAG);
}

// The Readiness card's "Skip pilot" control for a pilot-held task: one click
// adds `no-pilot` through the ordinary guarded task update, which records the
// operator and the requirements it dispatches without assessment. The card
// then re-reads the task's readiness so it names whatever still holds it.
function buildSkipPilot(task, context) {
  const label = "Dispatch without a new pilot assessment";
  const mutable = taskShared.canMutateTask(task);
  const button = el("button", {
    type: "button",
    class: "attention-action skip-pilot",
    text: "Skip pilot",
    "aria-description": mutable
      ? `${label}: adds the no-pilot tag, recorded in history with your name. Remove the tag to restore the pilot gate.`
      : taskShared.aggregateRefusalTitle(label, "skip the pilot"),
  });
  button.disabled = !mutable;
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    runSkipPilot(task, button, context);
  });
  const wrap = el("div", { class: "readiness-skip-pilot" }, [
    button,
    el("span", { class: "readiness-fix", text: label }),
  ]);
  // A kept draft repaints this refusal in place, as the pilot hold's does.
  wrap.dataset.operatorRecordFeedback = "true";
  const refusal = operatorRecordRefusalNode(task);
  if (refusal) wrap.appendChild(refusal);
  return wrap;
}

// The Readiness card's remedy for a host-operational hold. `no-pilot` does
// not release it, so the card offers the operator decision the server accepts
// and a jump to the acceptance-criteria editor. It never says dispatch proceeds.
function buildHostOperationalRemedy(task, context) {
  const mutable = taskShared.canMutateTask(task);
  const resolvable = Boolean(task && task.resolvable_pilot_admission_hold);
  const disabledDescription = mutable ? "" : taskShared.aggregateRefusalTitle("Resolve hold", "record an operator decision");
  const wrap = el("div", { class: "readiness-host-operational" }, [
    el("p", {
      class: "readiness-fix",
      text: "Skip pilot does not release this hold. Adding no-pilot leaves the task held, so dispatch does not proceed. Re-scope the acceptance criteria, or record an operator decision.",
    }),
  ]);
  const actions = el("div", { class: "readiness-host-operational-actions" });
  if (resolvable) {
    const clear = el("button", {
      class: "attention-action primary pilot-admission-clear",
      type: "button",
      text: "Clear hold",
      "aria-description": disabledDescription || "Record that the held requirement is satisfied, with your evidence; this clears the pilot admission hold",
    });
    clear.disabled = !mutable;
    clear.addEventListener("click", (event) => {
      event.stopPropagation();
      runOperatorRecord(task, clear.closest(".task-detail") || wrap, clear, context, { kind: "pilot", verdict: "clear" });
    });
    actions.appendChild(clear);
    const approve = el("button", {
      class: "attention-action pilot-admission-approve-anyway",
      type: "button",
      text: "Approve anyway",
      "aria-description": disabledDescription || "Record a deliberate override of the pilot admission hold, with your reason; the task is admitted despite the finding",
    });
    approve.disabled = !mutable;
    approve.addEventListener("click", (event) => {
      event.stopPropagation();
      runOperatorRecord(task, approve.closest(".task-detail") || wrap, approve, context, { kind: "pilot", verdict: "approve-anyway" });
    });
    actions.appendChild(approve);
  } else {
    actions.appendChild(el("span", {
      class: "readiness-fix",
      text: "Operator decision controls are unavailable for this hold.",
    }));
  }
  const rescope = el("button", {
    class: "attention-action rescope-criteria",
    type: "button",
    text: "Re-scope criteria",
    "aria-description": mutable
      ? "Edit the acceptance criteria so this hold no longer matches the work"
      : taskShared.aggregateRefusalTitle("Re-scope criteria", "edit the acceptance criteria"),
  });
  rescope.disabled = !mutable;
  rescope.addEventListener("click", (event) => {
    event.stopPropagation();
    openAcceptanceCriteriaEditor(rescope);
  });
  actions.appendChild(rescope);
  wrap.appendChild(actions);
  wrap.dataset.operatorRecord = "true";
  wrap.dataset.operatorRecordFeedback = "true";
  const refusal = operatorRecordRefusalNode(task);
  if (refusal) wrap.appendChild(refusal);
  return wrap;
}

// Opens the acceptance-criteria editor already on the detail. The overview
// panel exists while another tab is showing, and a clamped list hides the
// edit control until its own toggle opens it.
function openAcceptanceCriteriaEditor(button) {
  const detail = button.closest(".task-detail");
  if (!detail) return;
  if (typeof detail.activateTab === "function") detail.activateTab("overview");
  const block = detail.querySelector(".criteria-block");
  if (!block) return;
  if (block.classList.contains("clamped")) block.querySelector(".ac-toggle")?.click();
  const openInput = block.querySelector(".field-editor-input");
  if (openInput) {
    openInput.focus();
    openInput.scrollIntoView({ block: "nearest" });
    return;
  }
  const edit = block.querySelector(".field-edit");
  if (!edit || edit.disabled) return;
  edit.click();
  const input = block.querySelector(".field-editor-input");
  if (!input) return;
  input.focus();
  input.scrollIntoView({ block: "nearest" });
}

async function runSkipPilot(task, button, context) {
  await runTagWrite(task, button, context, {
    tag: NO_PILOT_TAG,
    add: true,
    confirm: `Skip the pilot for ${task.id}? It is dispatched without a new pilot assessment: this adds the no-pilot tag and records the skip in its history with your name. Remove the tag to restore the pilot gate.`,
    refusalCode: "skip_pilot_refused",
    notice: () => {
      const current = drainReadinessEntry(task);
      const stillHeld = current && drainReason(current) === HOST_OPERATIONAL_REASON;
      return stillHeld
        ? `${task.id}: pilot skipped. The host-operational hold remains, so dispatch does not proceed.`
        : `${task.id}: pilot skipped; dispatch proceeds without a new assessment`;
    },
  });
}

// One operator tag write from the Readiness card (Skip pilot, waive or
// restore readiness): confirm, add or remove `tag` through the ordinary
// guarded task update, which records the operator in history, then re-read
// the task's drain readiness so the card names whatever still holds it.
async function runTagWrite(task, button, context, request) {
  const visit = captureWorkspaceVisit();
  const key = taskShared.taskDispatchIdentity(task);
  if (button.disabled || !taskShared.canMutateTask(task)) return;
  if (typeof window.confirm !== "function" || !window.confirm(request.confirm)) return;
  taskShared.taskState.operatorRecordRefusals.delete(key);
  button.disabled = true;
  let updated;
  try {
    // The PATCH replaces the tag list wholesale, so build it from the
    // current record — not the render-time closure — or tags added (or
    // removed) since the detail was built are silently reverted.
    const current = currentTaskRecord(task, context) || task;
    const tags = taskTags(current);
    const next = request.add
      ? (tags.includes(request.tag) ? tags : [...tags, request.tag])
      : tags.filter((tag) => tag !== request.tag);
    updated = await patchJson(visit.path(taskShared.taskMutationPath(current)), { tags: next });
  } catch (error) {
    button.disabled = false;
    if (!visit.isCurrent()) return;
    const code = error && error.code ? error.code : request.refusalCode;
    const message = writeFailureText(error, `[${code}] ${error.message || String(error)}`);
    taskShared.taskState.operatorRecordRefusals.set(key, message);
    taskShared.rerender(context);
    scheduleOperatorRecordRefusalExpiry(key, message, context);
    return;
  }
  if (!visit.isCurrent()) return;
  applyUpdatedTask(updated, context, task);
  forgetTaskDetailLoad(task);
  try {
    const payload = await fetchJson(taskShared.taskWorkspacePath(task, `/api/workflows/auto/readiness?task=${encodeURIComponent(task.id)}`));
    const entry = Array.isArray(payload?.tasks) ? payload.tasks.find((item) => item?.task_id === task.id) : null;
    if (entry && visit.isCurrent()) replaceDrainReadinessEntry(entry, task);
  } catch (error) {
    console.error(error);
  }
  if (!visit.isCurrent()) return;
  taskShared.taskState.taskActionNotice = request.notice();
  await taskShared.refreshTasks(context);
}

// [ORB-25084] The operator's readiness waiver: the `readiness-waived` tag
// waives a backlog task's readiness gaps (the server lists them as
// `readiness.waivable`), so the drain admits it like ready work. Host,
// browser-kit and human-crew waits are not readiness gaps and stay.
const READINESS_WAIVED_TAG = "readiness-waived";
const NO_DIFF_EXPECTED_TAG = "no-diff-expected";
const WAIVE_EFFECT = "the drain admits it like ready work and may run it beside other work, though it holds no file lock";
const WAIVE_EFFECT_PROTECTED = "the complexity gate is waived while ordinary file conflicts remain protected";

function taskDeclaresNoFootprint(task) {
  if (!task) return true;
  const tags = taskTags(task);
  if (tags.includes(NO_DIFF_EXPECTED_TAG)) return false;
  const files = Array.isArray(task.context_files) ? task.context_files : [];
  return files.length === 0;
}

function hasAbsentFootprint(task, readiness) {
  const gaps = readinessGaps(readiness);
  if (gaps.some((gap) => gap.code === "missing_context_files")) return true;
  return taskDeclaresNoFootprint(task);
}

function waivableGaps(readiness) {
  return Array.isArray(readiness && readiness.waivable) ? readiness.waivable.filter(Boolean) : [];
}

// The Readiness card's waiver row on a backlog task: "Waive readiness" while
// a gap can be waived, or who waived it and "Remove waiver" once the tag is
// on. Nothing for any other task.
function buildReadinessWaiver(task, readiness, context) {
  if (!task || task.status !== "backlog") return null;
  const waived = taskTags(task).includes(READINESS_WAIVED_TAG);
  const codes = waivableGaps(readiness);
  if (!waived && codes.length === 0) return null;
  const mutable = taskShared.canMutateTask(task);
  const absent = hasAbsentFootprint(task, readiness);
  const effect = absent ? WAIVE_EFFECT : WAIVE_EFFECT_PROTECTED;
  const wrap = el("div", { class: "readiness-waiver" });
  if (waived) {
    const history = Array.isArray(task.history) ? task.history : [];
    const record = [...history].reverse().find((item) => item && item.event === "readiness_waived");
    const by = record && record.by ? ` by ${record.by}` : "";
    wrap.appendChild(el("span", {
      class: "readiness-fix",
      text: `Readiness waived${by}: ${effect}.`,
    }));
    const remove = el("button", {
      type: "button",
      class: "attention-action readiness-waiver-remove",
      text: "Remove waiver",
      "aria-description": mutable
        ? "Remove the readiness-waived tag, recorded in history with your name; the drain holds the task on its readiness gaps again"
        : taskShared.aggregateRefusalTitle("Remove waiver", "restore the readiness gates"),
    });
    remove.disabled = !mutable;
    remove.addEventListener("click", (event) => {
      event.stopPropagation();
      runTagWrite(task, remove, context, {
        tag: READINESS_WAIVED_TAG,
        add: false,
        confirm: `Remove the readiness waiver on ${task.id}? Its readiness gaps hold it from the drain again; the removal is recorded in its history with your name.`,
        refusalCode: "readiness_waiver_refused",
        notice: () => `${task.id}: readiness waiver removed; its readiness gaps apply again`,
      });
    });
    wrap.appendChild(remove);
  } else {
    const names = codes.map((code) => String(code).replaceAll("_", " ")).join(", ");
    const waive = el("button", {
      type: "button",
      class: "attention-action readiness-waive",
      text: "Waive readiness",
      "aria-description": mutable
        ? `Waive ${names}: adds the readiness-waived tag, recorded in history with your name; ${effect}. Host, browser-kit and human-crew waits still apply.`
        : taskShared.aggregateRefusalTitle("Waive readiness", "waive readiness gaps"),
    });
    waive.disabled = !mutable;
    const confirmEffect = absent
      ? "The drain then admits it like ready work and may run it beside other work, though it holds no file lock"
      : "The complexity gate is waived while ordinary file conflicts remain protected";
    waive.addEventListener("click", (event) => {
      event.stopPropagation();
      runTagWrite(task, waive, context, {
        tag: READINESS_WAIVED_TAG,
        add: true,
        confirm: `Waive the readiness gaps of ${task.id} (${names})? ${confirmEffect}. This adds the readiness-waived tag and records the waiver in its history with your name. Remove the waiver to restore the gates.`,
        refusalCode: "readiness_waiver_refused",
        notice: () => `${task.id}: readiness waived; the drain admits it like ready work`,
      });
    });
    wrap.appendChild(waive);
    wrap.appendChild(el("span", { class: "readiness-fix", text: `Waive ${names} so any drain can take it` }));
  }
  // A kept draft repaints this refusal in place, as Skip pilot's does.
  wrap.dataset.operatorRecordFeedback = "true";
  const refusal = operatorRecordRefusalNode(task);
  if (refusal) wrap.appendChild(refusal);
  return wrap;
}

// `no_drain_exclusion` appends this sentence after the hold parenthetical.
// The CLI readiness string stays that full detail; the task detail's Hold
// field already shows the reason, release condition or missing-record state.
const NO_DRAIN_ADMISSION =
  "no automatic drain or follower admits it; run it explicitly with `orbit run ship <id>`, claim it interactively, or remove the tag to make it eligible again";

// Drop the repeated hold clause when this detail already shows the Hold field.
// Any other readiness line, including a detail that does not match the
// exclusion sentence, is left unchanged.
function readinessMessageForDetail(task, text) {
  const tagged = task && Array.isArray(task.tags) && task.tags.includes("no-drain");
  const prefix = "tagged `no-drain` (";
  const marker = `): ${NO_DRAIN_ADMISSION}`;
  if (!tagged || !text.startsWith(prefix)) return text;
  const end = text.lastIndexOf(marker);
  if (end < prefix.length || end + marker.length !== text.length) return text;
  return `tagged \`no-drain\`: ${NO_DRAIN_ADMISSION}`;
}

// The Readiness card leads with the pool, then links every reported blocker.
// Without an entry it says whether a read is pending, failed or found nothing,
// and never claims a pool.
function buildDrainReadiness(drain, workspace, task, context) {
  const entry = drain && drain.entry;
  if (!entry) {
    const text = drain && drain.pending
      ? "Checking whether the drain can take this task…"
      : `Drain readiness unknown${drain && drain.error ? `: ${drain.error}` : ""}.`;
    return el("div", { class: "readiness-drain readiness-note", text });
  }
  const view = drainReadinessView(entry);
  const badge = view.badge;
  const dot = el("span", { class: "ready-dot", "aria-hidden": "true" });
  dot.dataset.pool = view.pool;
  const head = el("div", { class: "readiness-drain-head" }, [
    dot,
    el("strong", { text: view.poolLabel }),
    ...(badge && view.pool !== "locks" ? [el("span", { class: "readiness-drain-reason", text: `· ${badge.text}` })] : []),
  ]);
  const wrap = el("div", { class: "readiness-drain" }, [head]);
  wrap.dataset.pool = view.pool;
  const line = (label, children) => el("div", { class: "readiness-drain-line" }, [
    el("span", { class: "label", text: label }),
    el("span", { class: "readiness-drain-value" }, children),
  ]);
  if (entry.latest_delivery_hold_error) {
    wrap.appendChild(el("div", { class: "readiness-message", text: `Latest delivery hold unavailable: ${entry.latest_delivery_hold_error.error}` }));
  }
  const hold = entry.latest_delivery_hold;
  if (hold && typeof hold === "object") {
    const run = el("a", { class: "mono", text: hold.run_id || "held run" });
    run.href = runHref(hold.run_id, workspace ? { workspace } : {});
    wrap.appendChild(el("div", { class: "readiness-message" }, ["Held: ", run, ` · ${hold.code || "held"}`]));
    for (const text of [hold.message, hold.next].filter(Boolean)) {
      wrap.appendChild(el("div", { class: "readiness-message", text }));
    }
  }
  if (!badge) {
    wrap.appendChild(el("div", { class: "readiness-fix", text: view.title }));
    return wrap;
  }
  if (badge.holders.length) {
    wrap.appendChild(line("Held by", badge.holders.map(id => readinessTaskLink(id, workspace))));
  } else if (view.pool === "locks" && !badge.runIds.length) {
    wrap.appendChild(line("Held by", [el("span", { text: "Lock holder unavailable" })]));
  }
  if (badge.runIds.length) {
    wrap.appendChild(line("Live run", badge.runIds.map(runId => {
      const run = el("a", { class: "mono", text: runId });
      run.href = runHref(runId, workspace ? { workspace } : {});
      return run;
    })));
  }
  if (badge.dependencies.length > 0) {
    wrap.appendChild(line("Depends on", badge.dependencies.map(({ taskId, status }) =>
      el("span", { class: "readiness-dependency" }, [
        readinessTaskLink(taskId, workspace),
        status ? el("span", { class: "readiness-fix", text: status }) : null,
      ]))));
  }
  for (const selector of badge.selectors) {
    wrap.appendChild(line("Overlap", [el("span", { class: "mono", text: `${selector.requested}${selector.held ? ` overlaps ${selector.held}` : ""}` })]));
  }
  for (const text of badge.detail.split("\n").filter(Boolean)) {
    wrap.appendChild(el("div", { class: "readiness-message", text: readinessMessageForDetail(task, text) }));
  }
  if (drainReason(entry) === HOST_OPERATIONAL_REASON) wrap.appendChild(buildHostOperationalRemedy(task, context));
  else if (pilotHeld(task, entry)) wrap.appendChild(buildSkipPilot(task, context));
  return wrap;
}

// A task an operator dispatched without a new assessment says so, and how to
// restore the gate; the drain line above names whatever still holds it. A
// host-operational hold the tag did not release must not read as if dispatch
// is going ahead.
function buildPilotSkipped(task, entry) {
  if (!task || !taskTags(task).includes(NO_PILOT_TAG)) return null;
  const history = Array.isArray(task.history) ? task.history : [];
  const skip = [...history].reverse().find((item) => item && item.event === "pilot_skipped");
  if (!skip) return null;
  const snapshot = drainReadinessEntry(task);
  const hostOperational = [entry, snapshot].some((item) => item && drainReason(item) === HOST_OPERATIONAL_REASON);
  const text = hostOperational
    ? `Pilot skipped by ${skip.by}. The host-operational hold remains, so dispatch does not proceed. Re-scope the acceptance criteria or record an operator decision.`
    : `Pilot skipped by ${skip.by}: dispatch proceeds without a new assessment. Remove the no-pilot tag to restore the pilot gate.`;
  return el("div", { class: "readiness-note readiness-pilot-skipped", text });
}

const count = (number, noun, plural = `${noun}s`) => `${number} ${number === 1 ? noun : plural}`;

// Why a waiting entry waits, short enough for the closed metadata card.
function shortWait(badge) {
  if (badge.dependencies.length) return count(badge.dependencies.length, "dependency", "dependencies");
  if (badge.holders.length === 1) return `held by ${badge.holders[0]}`;
  if (badge.holders.length) return count(badge.holders.length, "lock holder");
  if (badge.reason === "unmet_dependency") return "dependencies";
  return badge.text.replace(/^waits on /, "");
}

// The Readiness card in one line: the state in words, the reason in short and
// the dot's pool. Null when the card has no Readiness row. A task awaiting
// approval says so in its status already, so its gaps are the reason instead.
export function readinessSummary(readiness, drain) {
  if (!readiness && !drain) return null;
  if (readiness && readiness.preparing) return { pool: "other", words: ["Preparing"] };
  const gaps = readiness ? readinessGaps(readiness).length : 0;
  const gapWords = gaps ? [count(gaps, "gap")] : [];
  const blocked = Boolean(readiness) && readiness.ready === false;
  const entry = drain && drain.entry;
  if (!entry) {
    if (gaps) return { pool: blocked ? "locks" : "other", words: [blocked ? "Not ready" : "Advisory", ...gapWords] };
    // Only a drain read can say the task is eligible; with none the state is unknown.
    return { pool: "other", words: [drain && drain.pending ? "Checking readiness…" : "Readiness unknown"] };
  }
  const view = drainReadinessView(entry);
  if (!view.badge) return { pool: view.pool, words: [view.poolLabel, ...gapWords] };
  if (gaps && view.badge.reason === "not_backlog") {
    return { pool: view.pool, words: [blocked ? "Not ready" : "Waiting", ...gapWords] };
  }
  // A scheduled wait is told by the time the card shows beside these words.
  const cause = view.badge.reason === "scheduled" ? [] : [shortWait(view.badge)];
  return { pool: view.pool, words: ["Waiting", ...cause, ...gapWords] };
}

// The detail's Readiness card: why the drain is or is not taking the task,
// then each preparation gap with its severity and its fix. "Ready" is claimed
// only for a task the drain reports eligible with nothing missing.
export function buildReadinessBlock(readiness, drain, workspace, task = null, context = null) {
  const wrap = el("div", { class: "value readiness-list" });
  if (drain) wrap.appendChild(buildDrainReadiness(drain, workspace, task, context));
  const skipped = buildPilotSkipped(task, drain && drain.entry);
  if (skipped) wrap.appendChild(skipped);
  if (!readiness) return wrap;
  if (readiness.preparing) {
    wrap.appendChild(el("div", {
      class: "readiness-note",
      text: "A task-pilot run is preparing this task; these gaps settle when it finishes.",
    }));
  }
  const gaps = readinessGaps(readiness);
  const waiver = buildReadinessWaiver(task, readiness, context);
  if (gaps.length === 0) {
    const eligible = drain && drain.entry && drain.entry.eligible === true;
    // The phone form leaves out a note that only says nothing is wrong.
    wrap.appendChild(el("div", {
      class: eligible ? "readiness-note" : "readiness-note readiness-no-gaps",
      text: eligible ? "Ready: nothing is missing." : "No preparation gaps.",
    }));
    if (waiver) wrap.appendChild(waiver);
    return wrap;
  }
  wrap.appendChild(el("span", { class: "readiness-gap-count", text: `${gaps.length} ${gaps.length === 1 ? "gap" : "gaps"}` }));
  for (const gap of gaps) {
    // The pilot being off waives the gap for the whole workspace, so nothing
    // is left to waive on the task and no Waive readiness button follows.
    const severity = gap.waived === true
      ? (gap.waived_by === "pilot_off" ? "task pilot off" : "waived")
      : gap.severity === "blocking" ? "blocking" : "advisory";
    // The severity badge opens the message inline, so the message and Fix lines
    // run across the full width of the value column.
    wrap.appendChild(el("div", { class: "readiness-gap" }, [
      el("div", { class: "readiness-message" }, [
        el("span", { class: "badge", "data-tone": severity === "blocking" ? "warning" : "muted", text: severity }),
        gap.message || gap.code,
      ]),
      ...(gap.fix ? [el("div", { class: "readiness-fix", text: `Fix: ${gap.fix}` })] : []),
    ]));
  }
  if (waiver) wrap.appendChild(waiver);
  return wrap;
}
