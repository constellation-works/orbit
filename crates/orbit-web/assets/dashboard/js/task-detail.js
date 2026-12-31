// Orbit dashboard task detail: the detail body, its tabs and the runs tab.

import { captureWorkspaceVisit, el, elapsedDurationInfo, fetchJson, fmtDuration, isAggregateView, makeDisclosure, makeToggleRow, stateCell } from './common.js';
import { absTimeNode, canMutateTask, isSmallViewport, pullRequestLink, refreshTasks, rerender, bindTaskRunLink, taskState, taskWorkspacePath, GITHUB_PR_REF_SYSTEM, taskDispatchIdentity } from './task-shared.js';
import { lastKnownConsole } from './distributed.js';
import { buildDeliveryPanel } from './delivery-panel.js';
import { buildDeliveryWarning } from './delivery-section.js';
import { canEnd, currentClaim, deliveryShowsHold, deliveryState } from './delivery-state.js';
import { buildTaskMeta, buildStageStrip } from './task-lifecycle.js';
import { buildActionsRow } from './task-actions.js';
import { forgetTaskDetailLoad, taskDetailState } from './task-data.js';
import { crewOptionsSignature, feedbackSignature, isOpenTask } from './task-crew.js';
import { buildExternalRefs } from './task-relations.js';
import * as taskHistory from './task-history.js';
import * as taskReadiness from './task-readiness.js';
import * as taskEvidence from './task-evidence.js';
import * as taskDecision from './task-decision.js';
import { buildDecisionSections } from './task-decision-section.js';
import * as taskFields from './task-fields.js';
import * as taskComments from './task-comments.js';
import * as taskWhyStuck from './task-why-stuck.js';

// Only an explicit choice carries over to another task.
let rememberedDetailTab = "overview";
// The Runs tab's read per task (`GET /api/job-runs?task_id=`), kept so a
// rebuilt detail repaints the last answer while a fresh read is in flight.
export let taskRunLoads = new Map();
const TASK_RUNS_LIMIT = 20;
const TASK_RUNS_FRESH_MS = 15000;

export function taskRunsTabActive(task = { id: taskState.selectedTaskId }) {
  const mounted = document.querySelector("#task-detail-body .task-detail");
  const selected = mounted?.taskIdentity === taskDispatchIdentity(task) && mounted.tabChoice;
  return (selected || rememberedDetailTab) === "runs";
}

function needsDelivery(task, console) {
  if (!isOpenTask(task)) return false;
  if (console.owner?.has_card) return true;
  const claim = currentClaim(console.claims);
  if (!claim) return false;
  const { needs, kind } = deliveryState(claim, {
    completion: console.completion, hold: task.completion_hold,
  });
  if (needs !== "end") return Boolean(needs);
  return canEnd(claim) || (kind === "withdrawn" && Boolean(claim.handoff?.authority?.settle_command));
}

function hasEditor(detail) {
  return detail.dataset.draft || detail.dataset.editing || detail.querySelector("[data-draft], [data-editing]") ||
    (detail.contains(document.activeElement) && document.activeElement.matches("input, textarea, select, [contenteditable]"));
}

export function primeTaskRuns(task, payload) {
  if (!task?.id || !payload || typeof payload !== "object") return;
  const previous = taskRunLoads.get(taskDispatchIdentity(task));
  const items = Array.isArray(payload.items) ? payload.items : [];
  const failed = typeof payload.error === "string";
  taskRunLoads.set(taskDispatchIdentity(task), {
    pending: false,
    error: failed ? payload.error : null,
    // A failed first read knows nothing about the run history: keep `items`
    // null (as the direct-read path does) so the tab shows the error alone —
    // never "No runs recorded" or a zero count — and keep the entry stale so
    // opening the tab refetches instead of standing on the failure for the
    // freshness window.
    items: failed ? (previous?.items ?? null) : items,
    total: failed ? (previous?.total ?? null) : (Number.isFinite(payload.total) ? payload.total : items.length),
    at: failed ? (previous?.at ?? 0) : Date.now(),
  });
  if (task && taskRunsTabActive(task)) {
    const node = document.getElementById(`detail-${task.id}-runs`);
    if (node?.dataset.taskIdentity === taskDispatchIdentity(task)) renderTaskRuns(node, task, taskState.paneContext);
  }
}
// The detail's own controls — status, complexity, crew and each field editor —
// keep their feedback outside the task object, so the detail's diff hash has to
// see it the way the row's hash sees the status/crew entries. Without this a
// saved or failed note would never paint.
export function detailFeedbackSignature(task) {
  const taskId = taskDispatchIdentity(task);
  const parts = [feedbackSignature(taskState.statusFeedback, taskId), feedbackSignature(taskState.complexityFeedback, taskId), feedbackSignature(taskState.crewFeedback, taskId)];
  for (const field of Object.keys(taskFields.TASK_FIELD_EDITORS)) {
    parts.push(feedbackSignature(taskState.fieldFeedback, taskFields.fieldFeedbackKey(task, field)));
  }
  return parts.join("|");
}

// `<workspace>:<task id>` of holds the operator expanded; a repaint keeps them open.
const expandedHolds = new Set();
let holdTextSerial = 0;

function holdHeading() {
  return el("h4", { class: "section-title" }, [el("span", { class: "field-title", text: "Hold" })]);
}

// Reason and release condition are plain text, each on one clamped line (STD-07
// R14). "Show full hold" appears only while a line is wider than the space it
// has, measured after layout and again whenever that width changes; it reveals
// both lines. The setter stays visible.
function holdRecordBody(task, hold) {
  const reason = String(hold.reason || "");
  const release = `Release when: ${hold.until || ""}`;
  holdTextSerial += 1;
  const textId = `task-hold-text-${holdTextSerial}`;
  const key = taskDispatchIdentity(task);
  const lines = el("div", { class: "task-hold-text", id: textId }, [
    el("p", { class: "task-hold-line", text: reason }),
    el("p", { class: "task-hold-line", text: release }),
  ]);
  const body = el("div", { class: "task-hold-body" }, [lines]);
  const open = expandedHolds.has(key);
  lines.classList.toggle("clamped", !open);
  const toggle = el("button", {
    class: "task-hold-toggle",
    type: "button",
    text: open ? "Show less" : "Show full hold",
    "aria-expanded": String(open),
    "aria-controls": textId,
  });
  toggle.hidden = true;
  toggle.addEventListener("click", (event) => {
    event.stopPropagation();
    const nowOpen = lines.classList.contains("clamped");
    lines.classList.toggle("clamped", !nowOpen);
    if (nowOpen) expandedHolds.add(key);
    else expandedHolds.delete(key);
    toggle.setAttribute("aria-expanded", String(nowOpen));
    toggle.textContent = nowOpen ? "Show less" : "Show full hold";
  });
  body.appendChild(toggle);
  // A line overflows when, clamped to one line, its content is wider than its
  // box. An expanded hold is measured clamped for an instant: no paint between.
  const syncToggle = () => {
    if (!lines.isConnected || !lines.clientWidth) return;
    const wasClamped = lines.classList.contains("clamped");
    lines.classList.add("clamped");
    const overflows = Array.from(lines.children).some((line) => line.scrollWidth > line.clientWidth + 1);
    if (!wasClamped) lines.classList.remove("clamped");
    toggle.hidden = !overflows;
  };
  // The readout is built off-document, so measuring waits for the observer's
  // first report once it is attached. A late web font changes a line's width
  // but not its box, so the font load measures again.
  if (typeof document !== "undefined" && document.fonts?.ready) document.fonts.ready.then(syncToggle);
  if (typeof ResizeObserver !== "undefined") new ResizeObserver(syncToggle).observe(lines);
  else if (typeof requestAnimationFrame === "function") requestAnimationFrame(syncToggle);
  // A list row carries the reason and the condition alone.
  if (hold.set_by) body.appendChild(el("p", { class: "muted", text: `Set by ${hold.set_by} · ${hold.set_at}` }));
  return body;
}

// What the readout renders: the hold record and the task whose toggle state it
// keys. A refresh with the same signature keeps the rendered nodes as they are.
function holdReadoutSignature(task) {
  const hold = task.hold && typeof task.hold === "object" ? task.hold : null;
  return JSON.stringify([taskDispatchIdentity(task), hold]);
}

// A phone says a hold directly under the status steps, above the tabs; a wider
// pane keeps it under the description. A task off the lifecycle has no steps:
// there the hold stands under the chips.
export function placeTaskHold(wrap) {
  const slot = wrap.querySelector(".task-hold");
  const meta = wrap.querySelector(".task-meta-block");
  const home = wrap.querySelector(".detail-main");
  if (!slot || !meta || !home) return;
  if (isSmallViewport()) {
    (meta.querySelector(".task-lifecycle") || meta.querySelector(".task-levers")).after(slot);
  } else if (slot.parentElement !== home) {
    home.insertBefore(slot, home.querySelector(":scope > .detail-disclosures"));
  }
}

// Repaint only the hold readout so open field editors retain their drafts. An
// unchanged readout is left alone, because rebuilding it drops a text selection.
export function refreshTaskHold(wrap, task) {
  const slot = wrap.querySelector(".task-hold");
  if (!slot || !Array.isArray(task.tags)) return;
  const tagged = task.tags.includes("no-drain");
  slot.hidden = !tagged;
  if (!tagged) {
    slot.replaceChildren();
    delete slot.dataset.holdSignature;
    return;
  }
  const signature = holdReadoutSignature(task);
  if (slot.dataset.holdSignature === signature) return;
  const hold = task.hold;
  const content = hold && typeof hold === "object"
    ? holdRecordBody(task, hold)
    : el("p", { class: "task-hold-missing", text: "No reason recorded." });
  slot.replaceChildren(holdHeading(), content);
  slot.dataset.holdSignature = signature;
}

export function buildTaskDetail(task, context, drain = null) {
  const detail = el("div", { class: "row-detail task-detail" });
  detail.addEventListener("click", (e) => e.stopPropagation());
  detail.teardown = () => taskComments.disconnectCommentCards(detail);

  const leftCol = el("div", { class: "detail-main" });
  const rightCol = el("div", { class: "detail-side" });

  // The h4 carries the title in its own span so a header can also hold an
  // action (the field's edit button) without the two reading as one label.
  const addField = (parent, title, child, collapsible = false, collapsed = false, header = {}) => {
    let classes = "field-block";
    if (collapsible) classes += " collapsible";
    if (collapsed) classes += " collapsed";
    if (header.class) classes += ` ${header.class}`;
    const block = el("div", { class: classes });
    const heading = [el("span", { class: "field-title", text: title })];
    if (header.count != null) heading.push(el("span", { class: "field-count", text: String(header.count) }));
    // A collapsible header that also holds actions keeps its title and count
    // in one disclosure button, as the comments thread does, so its actions
    // stay controls of their own rather than parts of a toggle.
    const toggle = collapsible && header.actions ? el("button", { class: "field-toggle" }, heading) : null;
    const h4 = toggle
      ? el("h4", { class: "section-title" }, [toggle, header.actions])
      : el("h4", { class: "section-title" }, header.actions ? [...heading, header.actions] : heading);
    if (collapsible) {
      const setOpen = (open) => {
        block.classList.toggle("collapsed", !open);
        (toggle || h4).setAttribute("aria-expanded", String(open));
        if (header.onToggle) header.onToggle(open);
      };
      const onToggle = (e) => {
        e.stopPropagation();
        if (toggle && header.actions.contains(e.target)) return;
        setOpen(block.classList.contains("collapsed"));
      };
      if (toggle) {
        makeDisclosure(h4, toggle, { expanded: !collapsed, onToggle });
        // Acting on the section (its Edit) opens it, so the editor is never
        // hidden behind a collapsed header.
        header.actions.addEventListener("click", () => {
          if (block.classList.contains("collapsed")) setOpen(true);
        }, true);
      } else {
        makeToggleRow(h4, { expanded: !collapsed, onToggle });
      }
    }
    block.appendChild(h4);
    block.appendChild(child);
    if (parent) parent.appendChild(block);
    return block;
  };
  const actionSlot = () => el("span", { class: "field-actions" });

  // An editable field is shown even when it is empty — adding a missing
  // description is exactly the edit an operator comes here for — but only where
  // editing is actually allowed, so the read-only aggregate view stays as terse
  // as it was.
  const editor = (field, editSlot = null) => taskFields.buildTaskFieldEditor(task, field, detail, context, editSlot);
  const showsEditor = (field) =>
    canMutateTask(task) || taskFields.taskFieldHasValue(task, taskFields.TASK_FIELD_EDITORS[field]);

  // What the delivery needs from the operator sits above the tabs, except on
  // Delivery, whose section says it. It comes from the claim read that section
  // makes, which lands after the detail is built; until then the last read for
  // this task (if any) paints it, so a rebuilt detail neither flashes nor
  // shifts. It repaints only when the read changes.
  const pullRequest = pullRequestLink(task);
  const attentionSlot = el("div", { class: "task-attention-slot" });
  const holdRow = { node: null, note: null };
  let deliverySignature = null;
  const known = lastKnownConsole(task.id);
  let lastConsole = known;
  let claimReadState = known ? "ready" : "pending";
  const paintHoldRow = (console, state = claimReadState) => {
    if (!holdRow.node) return;
    const runId = task.completion_hold?.run_id || "?";
    if (state === "pending") {
      holdRow.node.hidden = false;
      holdRow.note.textContent = `Hold recorded on run ${runId}. Reading delivery state…`;
      return;
    }
    if (state === "failed") {
      holdRow.node.hidden = false;
      holdRow.note.textContent = `Hold recorded on run ${runId}. Delivery state could not be read; see Delivery to retry.`;
      return;
    }
    if (!console?.ownerRead) {
      holdRow.node.hidden = false;
      holdRow.note.textContent = `Hold recorded on run ${runId}. Check delivery state in the owner workspace.`;
      return;
    }
    const claims = console?.claims || [];
    holdRow.node.hidden = Boolean(console?.owner?.has_card) || deliveryShowsHold(claims, task.completion_hold, { completion: console?.completion ?? null });
    const claim = currentClaim(claims);
    const openClaim = Boolean(claim && (claim.unsettled === true || (claim.phase === "handed_off" && claim.unsettled !== false)));
    holdRow.note.textContent = openClaim
      ? `Hold recorded on run ${runId}. See Delivery for the current attempt.`
      : `Run ${runId} was authorized to complete this task; approve it to finish.`;
  };
  const paintDelivery = (console) => {
    claimReadState = "ready";
    lastConsole = console;
    // Hide the Overview hold row only when Delivery shows this same hold, and
    // point to Delivery instead of ordinary approval while a claim is open.
    paintHoldRow(console, "ready");
    // The age grows with every read and is shown nowhere.
    const signature = JSON.stringify(console, (key, value) => (key === "age_seconds" ? undefined : value));
    if (signature === deliverySignature) return;
    deliverySignature = signature;
    const warning = buildDeliveryWarning(console.claims, {
      ...console, pullRequest, hold: task.completion_hold,
      onAction: (action) => taskWhyStuck.pressDeliveryAction(detail, action),
    });
    attentionSlot.replaceChildren(...(warning ? [warning] : []));
  };
  // A read that failed, or with `reading` the retry of it that is in flight.
  const paintDeliveryUnread = (error, reading = false) => {
    claimReadState = reading ? "pending" : "failed";
    paintHoldRow(null, claimReadState);
    if (!lastConsole) return;
    // Clear so a subsequent successful reread repaints even with the same payload.
    deliverySignature = null;
    const warning = buildDeliveryWarning(lastConsole.claims, {
      ...lastConsole, pullRequest, hold: task.completion_hold, readError: error || "unknown error", reading,
      onAction: (action) => taskWhyStuck.pressDeliveryAction(detail, action),
    });
    attentionSlot.replaceChildren(...(warning ? [warning] : []));
  };
  if (known) paintDelivery(known);

  if (showsEditor("acceptance_criteria")) {
    const count = Array.isArray(task.acceptance_criteria) ? task.acceptance_criteria.length : 0;
    const actions = actionSlot();
    const block = addField(leftCol, "Acceptance criteria", editor("acceptance_criteria", actions), false, false, {
      actions,
      class: "criteria-block",
      ...(count ? { count } : {}),
    });
    if (taskWhyStuck.isLongCriteria(task.acceptance_criteria)) {
      const open = taskState.expandedCriteria.has(taskDispatchIdentity(task));
      if (!open) block.classList.add("clamped");
      const toggle = el("button", {
        class: "ac-toggle",
        type: "button",
        text: open ? "Show less" : "Show full AC",
        "aria-expanded": String(open),
      });
      toggle.addEventListener("click", (event) => {
        event.stopPropagation();
        const nowOpen = block.classList.contains("clamped");
        block.classList.toggle("clamped", !nowOpen);
        if (nowOpen) taskState.expandedCriteria.add(taskDispatchIdentity(task));
        else taskState.expandedCriteria.delete(taskDispatchIdentity(task));
        toggle.setAttribute("aria-expanded", String(nowOpen));
        toggle.textContent = nowOpen ? "Show less" : "Show full AC";
      });
      block.appendChild(toggle);
    }
  }

  if (showsEditor("description")) {
    const actions = actionSlot();
    const block = addField(leftCol, "Description", taskFields.taskMarkdownPanel(editor("description", actions)), false, false, { actions, class: "description-block" });
    if (taskWhyStuck.isLongDescription(task.description)) {
      const open = taskState.expandedDescriptions.has(taskDispatchIdentity(task));
      if (!open) block.classList.add("clamped");
      const toggle = el("button", {
        class: "description-toggle",
        type: "button",
        text: open ? "Show less" : "Show full description",
        "aria-expanded": String(open),
      });
      toggle.addEventListener("click", (event) => {
        event.stopPropagation();
        const nowOpen = block.classList.contains("clamped");
        block.classList.toggle("clamped", !nowOpen);
        if (nowOpen) taskState.expandedDescriptions.add(taskDispatchIdentity(task));
        else taskState.expandedDescriptions.delete(taskDispatchIdentity(task));
        toggle.setAttribute("aria-expanded", String(nowOpen));
        toggle.textContent = nowOpen ? "Show less" : "Show full description";
      });
      block.appendChild(toggle);
    }
  }

  const holdSlot = el("div", { class: "field-block task-hold" });
  leftCol.appendChild(holdSlot);
  refreshTaskHold(leftCol, task);

  // Criteria the delivery owes until the deployed build is measured; an
  // operator records each with a `post-deploy: met|failed <N>` comment.
  // The folded sections read as one group of disclosure rows.
  const disclosures = el("div", { class: "card card-raised card-flush detail-disclosures" });
  // ORB-23322: the `completion.hold` rule that kept a `--complete` run's task
  // in review, with what it matched and the run it held.
  if (task.completion_hold && typeof task.completion_hold === "object") {
    const hold = task.completion_hold;
    holdRow.note = el("p", { class: "muted" });
    holdRow.node = addField(disclosures, "Held for review", el("div", { class: "completion-hold" }, [
      el("p", { text: taskHistory.completionHoldSummary(hold) }),
      holdRow.note,
    ]), true, false);
    paintHoldRow(known);
  }
  if (Array.isArray(task.owed_criteria) && task.owed_criteria.length) {
    const hasOutstandingCriteria = task.owed_criteria.some((entry) => entry.state !== "met");
    addField(disclosures, "Owed after deploy", taskEvidence.buildOwedCriteria(task.owed_criteria, task, detail, context), !hasOutstandingCriteria, !hasOutstandingCriteria, {
      count: task.owed_criteria.length,
    });
  }

  // The rows an act request's press answered with, until they expire.
  const actOutcomes = taskDecision.buildActOutcomes(task, context);
  if (actOutcomes) addField(disclosures, "Act results", actOutcomes);
  // Answered state (picked option, by whom, when) for any task.
  const decisionHistoryBlock = addField(disclosures, "Decision history", taskDecision.buildAnsweredDecisions(task), true, true);
  decisionHistoryBlock.hidden = true;

  // The rendered Markdown is the disclosure's whole body, so it sits in the
  // disclosure card with no card of its own (the description keeps its card).
  if (task.plan && task.plan.trim()) {
    addField(disclosures, "Plan", taskFields.markdownView(task.plan), true, true, { class: "task-markdown-disclosure" });
  }

  if (task.execution_summary && task.execution_summary.trim()) {
    addField(disclosures, "Execution summary", taskFields.markdownView(task.execution_summary), true, true, { class: "task-markdown-disclosure" });
  }

  if (task.review && typeof task.review === "object") {
    addField(disclosures, "Review gate", taskEvidence.buildReviewGate(task.review), true, true);
  }
  if (disclosures.children.length) leftCol.appendChild(disclosures);

  // The task's state, readiness, delivery and relations sit together above
  // the tabs; the side column holds the graph around it.
  const metaBlock = buildTaskMeta(task, context, { editor, showsEditor, drain });

  // The delivery card already links the pull request; the rest stay here.
  const otherRefs = (Array.isArray(task.external_refs) ? task.external_refs : []).filter((ref) =>
    !(pullRequest && ref && ref.system === GITHUB_PR_REF_SYSTEM && ref.url === pullRequest.url));
  if (otherRefs.length > 0) {
    addField(rightCol, "External refs", buildExternalRefs(otherRefs));
  }

  // The overview leads; context, history, runs, artifacts and the thread each
  // have a tab of their own, so the pane shows one subject at a time.
  const history = taskHistory.buildTaskHistory(task);
  const artifacts = Array.isArray(task.artifacts) ? task.artifacts.length : 0;
  const comments = Array.isArray(task.comments) ? task.comments.length : 0;
  const runs = el("div", { class: "task-runs", id: `detail-${task.id}-runs` });
  const lifecycleActions = buildActionsRow(task, detail, context, { includeComment: false });
  const commentActions = buildActionsRow(task, detail, context, { includeLifecycle: false });
  const overview = el("div", { class: "task-overview-content" }, [
    el("div", { class: "split-layout detail-overview" }, [leftCol, rightCol.children.length ? rightCol : null]),
  ]);
  // Each tab's actions stick to the bottom of the detail scroll viewport,
  // outside the tab panels; only the active tab's footer shows. Keep the
  // wrapper when Reject or Comment replaces the action row with its form.
  const actionFooter = (tab, label, row) => {
    const footer = el("div", { class: "task-action-footer", role: "region", "aria-label": label }, [row]);
    footer.dataset.footerTab = tab;
    return footer;
  };
  const contextFilesEditSlot = actionSlot();
  const actionFooters = [
    lifecycleActions ? actionFooter("overview", "Task actions", lifecycleActions) : null,
    commentActions ? actionFooter("comments", "Comment actions", commentActions) : null,
    showsEditor("context_files") ? actionFooter("context_files", "Context files actions", contextFilesEditSlot) : null,
  ].filter(Boolean);
  const commentsContent = el("div", { class: "comments-tab-content" }, [
    comments > 0 ? taskComments.buildCommentsPanel(task) : el("p", { class: "field-empty", text: "No comments yet." }),
  ]);
  // ORB-12516: distributed claim provenance and the owner's handoff actions.
  // The tab appears only once a read finds a claim this workspace holds for
  // the task. The last read decides whether it shows before the panel's own read.
  const delivery = el("div", { class: "delivery-tab" });
  const sections = buildDetailTabs(task, detail, [
    { name: "overview", label: "Overview", content: overview },
    {
      name: "context_files",
      label: "Context files",
      count: Array.isArray(task.context_files) ? task.context_files.length : 0,
      showZeroCount: true,
      available: showsEditor("context_files"),
      content: showsEditor("context_files") ? el("div", { class: "field-block context-files-block" }, [editor("context_files", contextFilesEditSlot)]) : null,
    },
    { name: "delivery", label: "Delivery", content: delivery, available: Boolean(known?.owner?.has_card || known?.claims.length) },
    { name: "history", label: "History", count: history.count, content: history.node },
    { name: "runs", label: "Runs", count: taskRunCount(task), content: runs },
    {
      name: "artifacts",
      label: "Artifacts",
      count: artifacts,
      content: artifacts > 0 ? taskEvidence.buildArtifacts(task) : el("p", { class: "field-empty", text: "No artifacts attached." }),
    },
    {
      name: "comments",
      label: "Comments",
      count: comments,
      content: commentsContent,
    },
  ], context);
  // Everything above the tab content shares one band. The task's stage strip
  // closes it after the metadata and callouts, just above the tab strip.
  const [tabStrip, ...tabPanels] = sections;
  const band = el("div", { class: "detail-band" });
  // What the operator is asked leads; the task it is about follows.
  band.append(...buildDecisionSections(task, detail, context));
  band.appendChild(metaBlock);
  const triageBadges = taskReadiness.buildActiveTriageBadges(task);
  if (triageBadges.length) band.appendChild(el("div", { class: "task-active-triage" }, triageBadges));
  const blockCallout = taskWhyStuck.buildTaskBlockCallout(task, detail);
  if (blockCallout) band.appendChild(blockCallout);
  const whyStuck = taskWhyStuck.buildWhyStuckCard(task, context);
  if (whyStuck) band.appendChild(whyStuck);
  const pilotCallout = taskReadiness.buildPilotWarnings(task);
  if (pilotCallout) band.appendChild(pilotCallout);
  const admissionCallout = taskReadiness.buildPilotAdmissionHold(task, detail, context);
  if (admissionCallout) band.appendChild(admissionCallout);
  const deliveryAttentionBanner = taskReadiness.buildDeliveryAttentionBanner(task);
  if (deliveryAttentionBanner) band.appendChild(deliveryAttentionBanner);
  band.appendChild(attentionSlot);
  const stageStrip = buildStageStrip(task);
  if (stageStrip) band.appendChild(stageStrip);
  band.appendChild(tabStrip);
  detail.appendChild(band);
  for (const panel of tabPanels) detail.appendChild(panel);
  for (const footer of actionFooters) detail.appendChild(footer);
  placeTaskHold(detail);
  delivery.appendChild(buildDeliveryPanel(task.id, {
    onTaskChanged: () => refreshTasks(context),
    onConsole: (console) => {
      paintDelivery(console);
      detail.openDefaultTab(console);
    },
    onConsoleError: (error) => paintDeliveryUnread(error),
    onConsoleRetry: (error) => paintDeliveryUnread(error, true),
    onContent: (rendered) => detail.setTabAvailable("delivery", rendered),
    hold: task.completion_hold,
    pullRequest,
  }));
  renderTaskRuns(runs, task, context);
  // Activated once the panels exist: the Runs tab reads its runs then.
  detail.openDefaultTab();

  return detail;
}
const DETAIL_TAB_NAMES = ["overview", "context_files", "delivery", "history", "runs", "artifacts", "comments"];
const DETAIL_TAB_OVERFLOW_ORDER = ["runs", "delivery", "artifacts", "history", "context_files", "comments", "overview"];

// The detail's tab strip and its panels. Every panel is built with the detail
// and switching only toggles which one shows, so a draft in one tab survives
// a visit to another. Arrow keys move between tabs (automatic activation).
// A tab marked `available: false` (such as Delivery without a claim) is left out of
// the strip until `detail.setTabAvailable` adds it.
function buildDetailTabs(task, detail, tabs, context) {
  const base = `detail-${task.id}`;
  // A refresh builds the replacement before removing the mounted detail.
  // Closing the pane or changing task or workspace starts a new choice.
  const mounted = document.getElementById(base);
  detail.taskIdentity = taskDispatchIdentity(task);
  const previous = mounted?.taskIdentity === detail.taskIdentity ? mounted : null;
  detail.tabChoice = previous?.tabChoice || (previous && hasEditor(previous) ? previous.currentTab : null);
  const strip = el("div", { class: "detail-tabs" });
  const list = el("div", { class: "detail-tablist", role: "tablist", "aria-label": "Task detail sections" });
  const buttons = new Map();
  const menuItems = new Map();
  const tabEntries = new Map();
  const panels = new Map();
  const available = new Set(tabs.filter((tab) => tab.available !== false).map((tab) => tab.name));
  const runsNode = tabs.find((tab) => tab.name === "runs")?.content || null;
  let current = null;
  const overflowController = createDetailTabsOverflow({
    base,
    strip,
    list,
    available,
    buttons,
    menuItems,
    getCurrent: () => current,
  });
  const { overflow, menu, syncTabLayout, queueTabLayout, closeMenu, clearPointerInside } = overflowController;
  strip.append(list, overflow);
  const countController = createTabCountObserver({
    tabEntries,
    onLayoutChange: syncTabLayout,
  });
  const originalTeardown = detail.teardown;
  detail.teardown = () => {
    overflowController.teardown();
    countController.disconnect();
    originalTeardown?.();
  };
  // A remembered tab that is not in the strip yet (Delivery before its read
  // lands) shows Overview and opens once it appears, unless the operator
  // picks a tab first.
  let waiting = null;
  const activate = (name, { focus = false } = {}) => {
    const next = panels.has(name) && available.has(name) ? name : "overview";
    waiting = next === name ? null : name;
    current = next;
    detail.currentTab = next;
    for (const [key, button] of buttons) {
      const on = key === next;
      button.setAttribute("aria-selected", String(on));
      button.tabIndex = on ? 0 : -1;
      button.classList.toggle("active", on);
      panels.get(key).hidden = !on;
    }
    for (const footer of detail.querySelectorAll(".task-action-footer")) footer.hidden = footer.dataset.footerTab !== next;
    for (const slot of detail.querySelectorAll(".task-attention-slot")) slot.hidden = next === "delivery";
    syncTabLayout();
    if (focus) buttons.get(next).focus();
    if (next === "runs") loadTaskRuns(task, context, runsNode);
  };
  const choose = (name, opts) => {
    detail.tabChoice = name;
    if (available.has(name)) rememberedDetailTab = name;
    activate(name, opts);
  };
  detail.openDefaultTab = (console) => {
    // Wait for the panel's first successful read, not the stale warning.
    // A late read must neither hide an editor nor undo a deliberate choice.
    if (console && !detail.tabChoice) {
      const preferred = needsDelivery(task, console) ? "delivery" : rememberedDetailTab;
      detail.tabChoice = hasEditor(detail) ? current || rememberedDetailTab : preferred;
    }
    const name = detail.tabChoice || rememberedDetailTab;
    if (name !== (waiting || current)) activate(name);
  };
  for (const tab of tabs) {
    const countText = formatTabCountText(tab.count, tab.showZeroCount);
    const accessibleLabel = formatTabAccessibleLabel(tab.label, countText);
    const countEl = el("span", { class: "band-tab-count detail-tab-count", text: countText });
    const button = el("button", {
      class: "band-tab detail-tab",
      type: "button",
      role: "tab",
      id: `${base}-tab-${tab.name}`,
      "aria-controls": `${base}-panel-${tab.name}`,
      "aria-label": accessibleLabel,
    }, [
      el("span", { class: "detail-tab-label-full", text: tab.label }),
      countEl,
    ]);
    button.dataset.tab = tab.name;
    button.addEventListener("click", (event) => {
      event.stopPropagation();
      choose(tab.name);
    });
    buttons.set(tab.name, button);
    if (available.has(tab.name)) list.appendChild(button);
    const item = el("button", {
      class: "detail-tabs-menu-item",
      type: "button",
      role: "menuitem",
      text: accessibleLabel,
      "aria-label": accessibleLabel,
    });
    item.hidden = true;
    item.addEventListener("click", (event) => {
      event.stopPropagation();
      clearPointerInside();
      closeMenu();
      choose(tab.name, { focus: true });
    });
    menuItems.set(tab.name, item);
    menu.appendChild(item);
    tabEntries.set(tab.name, { tab, button, countEl, item });
    countController.observeCount(countEl);
    const panel = el("div", {
      class: "detail-tabpanel",
      role: "tabpanel",
      id: `${base}-panel-${tab.name}`,
      "aria-labelledby": button.id,
    }, [tab.content]);
    panel.dataset.tabPanel = tab.name;
    panels.set(tab.name, panel);
  }
  list.addEventListener("keydown", (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const names = tabs.map((tab) => tab.name).filter((name) => available.has(name));
    const at = Math.max(0, names.indexOf(current));
    let next = null;
    if (event.key === "ArrowRight") next = names[(at + 1) % names.length];
    else if (event.key === "ArrowLeft") next = names[(at - 1 + names.length) % names.length];
    else if (event.key === "Home") next = names[0];
    else if (event.key === "End") next = names[names.length - 1];
    if (!next) return;
    event.preventDefault();
    choose(next, { focus: true });
  });
  detail.activateTab = (name, opts) => {
    detail.tabChoice = DETAIL_TAB_NAMES.includes(name) ? name : "overview";
    activate(detail.tabChoice, opts);
  };
  detail.setTabCount = countController.setTabCount;
  detail.setTabAvailable = (name, on) => {
    const button = buttons.get(name);
    if (!button || available.has(name) === Boolean(on)) return;
    if (on) {
      available.add(name);
      const after = tabs.slice(tabs.findIndex((tab) => tab.name === name) + 1).find((tab) => available.has(tab.name));
      list.insertBefore(button, after ? buttons.get(after.name) : null);
      if (waiting === name) activate(name);
      else syncTabLayout();
    } else {
      available.delete(name);
      if (button.parentNode) button.parentNode.removeChild(button);
      if (current === name) activate(name);
      else syncTabLayout();
    }
  };
  queueTabLayout();
  return [strip, ...panels.values()];
}

function createDetailTabsOverflow({ base, strip, list, available, buttons, menuItems, getCurrent }) {
  const overflow = el("div", { class: "detail-tabs-overflow" });
  const more = el("button", {
    class: "detail-tabs-more",
    type: "button",
    text: "More",
    "aria-label": "More task sections",
    "aria-controls": `${base}-overflow-menu`,
    "aria-haspopup": "menu",
    "aria-expanded": "false",
  });
  more.hidden = true;
  const menu = el("div", {
    class: "detail-tabs-menu",
    id: `${base}-overflow-menu`,
    role: "menu",
    "aria-label": "More task sections",
  });
  menu.hidden = true;
  overflow.append(more, menu);
  let tornDown = false;
  const closeMenu = () => {
    menu.hidden = true;
    more.setAttribute("aria-expanded", "false");
  };
  const syncTabLayout = () => {
    if (tornDown || !strip.isConnected || !list.clientWidth) return;
    for (const [name, button] of buttons) button.hidden = !available.has(name);
    strip.removeAttribute("data-tight");
    strip.removeAttribute("data-condensed");
    more.hidden = true;
    closeMenu();
    const fits = () => list.scrollWidth <= list.clientWidth + 1;
    if (!fits()) strip.setAttribute("data-tight", "");
    if (!fits()) strip.setAttribute("data-condensed", "");
    if (!fits()) {
      more.hidden = false;
      const current = getCurrent();
      for (const name of DETAIL_TAB_OVERFLOW_ORDER) {
        const button = buttons.get(name);
        if (!button || !available.has(name) || name === current) continue;
        button.hidden = true;
        if (fits()) break;
      }
    }
    let hiddenCount = 0;
    for (const [name, item] of menuItems) {
      const hidden = available.has(name) && buttons.get(name)?.hidden;
      item.hidden = !hidden;
      if (hidden) hiddenCount += 1;
    }
    more.hidden = hiddenCount === 0;
    if (more.hidden) closeMenu();
  };
  const queueTabLayout = () => {
    if (strip.isConnected) syncTabLayout();
    else if (typeof requestAnimationFrame === "function") requestAnimationFrame(syncTabLayout);
  };
  let pointerInsideOverflow = false;
  let pointerResetTimer = null;
  const clearPointerInside = () => {
    clearTimeout(pointerResetTimer);
    pointerResetTimer = null;
    pointerInsideOverflow = false;
  };
  const schedulePointerReset = () => {
    clearTimeout(pointerResetTimer);
    pointerResetTimer = setTimeout(() => {
      pointerResetTimer = null;
      pointerInsideOverflow = false;
      if (!menu.hidden && typeof document !== "undefined" && !overflow.contains(document.activeElement)) {
        closeMenu();
      }
    }, 0);
  };
  overflow.addEventListener("pointerdown", () => {
    clearTimeout(pointerResetTimer);
    pointerInsideOverflow = true;
  });
  overflow.addEventListener("mousedown", (event) => {
    clearTimeout(pointerResetTimer);
    pointerInsideOverflow = true;
    // Keep focus from dropping to null on non-mouse-focusable <button> elements
    // (WebKit/macOS Firefox) or menu padding before click runs.
    if (event.button === 0) event.preventDefault();
  });
  more.addEventListener("click", (event) => {
    event.stopPropagation();
    clearPointerInside();
    if (menu.hidden) {
      menu.hidden = false;
      more.setAttribute("aria-expanded", "true");
      menu.querySelector(".detail-tabs-menu-item:not([hidden])")?.focus();
    } else {
      closeMenu();
      more.focus();
    }
  });
  overflow.addEventListener("focusout", (event) => {
    if (pointerInsideOverflow && !event.relatedTarget) return;
    if (!overflow.contains(event.relatedTarget)) closeMenu();
  });
  overflow.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || menu.hidden || event.altKey || event.ctrlKey || event.metaKey) return;
    event.preventDefault();
    event.stopPropagation();
    closeMenu();
    more.focus();
  });
  menu.addEventListener("keydown", (event) => {
    const items = [...menu.querySelectorAll(".detail-tabs-menu-item:not([hidden])")];
    if (!items.length) return;
    const at = items.indexOf(document.activeElement);
    let next = null;
    if (event.key === "ArrowDown") next = items[(at + 1 + items.length) % items.length];
    else if (event.key === "ArrowUp") next = items[(at - 1 + items.length) % items.length];
    else if (event.key === "Home") next = items[0];
    else if (event.key === "End") next = items[items.length - 1];
    if (!next) return;
    event.preventDefault();
    next.focus();
  });
  const onDocumentPointerDown = (event) => {
    if (!overflow.contains(event.target)) closeMenu();
  };
  if (typeof document !== "undefined") {
    document.addEventListener("pointerdown", onDocumentPointerDown);
    document.addEventListener("pointerup", schedulePointerReset);
    document.addEventListener("pointercancel", schedulePointerReset);
    document.addEventListener("mouseup", schedulePointerReset);
  }
  let layoutObserver = null;
  if (typeof ResizeObserver !== "undefined") {
    layoutObserver = new ResizeObserver(syncTabLayout);
    layoutObserver.observe(strip);
  } else if (typeof window !== "undefined") {
    window.addEventListener("resize", syncTabLayout);
  }
  if (typeof document !== "undefined" && document.fonts?.ready && typeof document.fonts.ready.then === "function") {
    document.fonts.ready.then(() => {
      if (!tornDown) syncTabLayout();
    });
  }
  const teardown = () => {
    tornDown = true;
    clearPointerInside();
    layoutObserver?.disconnect();
    if (typeof window !== "undefined") window.removeEventListener("resize", syncTabLayout);
    if (typeof document !== "undefined") {
      document.removeEventListener("pointerdown", onDocumentPointerDown);
      document.removeEventListener("pointerup", schedulePointerReset);
      document.removeEventListener("pointercancel", schedulePointerReset);
      document.removeEventListener("mouseup", schedulePointerReset);
    }
  };
  return { overflow, menu, syncTabLayout, queueTabLayout, closeMenu, clearPointerInside, teardown };
}

function createTabCountObserver({ tabEntries, onLayoutChange }) {
  const syncTabLabel = (name) => {
    const entry = tabEntries.get(name);
    if (!entry) return false;
    const countText = entry.countEl.textContent || "";
    const accessibleLabel = formatTabAccessibleLabel(entry.tab.label, countText);
    let changed = false;
    if (entry.button.getAttribute("aria-label") !== accessibleLabel) {
      entry.button.setAttribute("aria-label", accessibleLabel);
      changed = true;
    }
    if (entry.item.textContent !== accessibleLabel) {
      entry.item.textContent = accessibleLabel;
      changed = true;
    }
    if (entry.item.getAttribute("aria-label") !== accessibleLabel) {
      entry.item.setAttribute("aria-label", accessibleLabel);
      changed = true;
    }
    return changed;
  };
  let countObserver = null;
  if (typeof MutationObserver !== "undefined") {
    countObserver = new MutationObserver((records) => {
      let changed = false;
      const seen = new Set();
      for (const record of records) {
        const target = record.target?.nodeType === 1 ? record.target : record.target?.parentElement;
        const name = target?.closest?.(".detail-tab")?.dataset?.tab;
        if (!name || seen.has(name)) continue;
        seen.add(name);
        if (syncTabLabel(name)) changed = true;
      }
      if (changed) onLayoutChange();
    });
  }
  const observeCount = (countEl) => {
    countObserver?.observe(countEl, { childList: true, characterData: true, subtree: true });
  };
  const setTabCount = (name, count) => {
    const entry = tabEntries.get(name);
    if (!entry) return;
    const countText = formatTabCountText(count, entry.tab.showZeroCount);
    const textChanged = entry.countEl.textContent !== countText;
    if (textChanged) entry.countEl.textContent = countText;
    const labelChanged = syncTabLabel(name);
    if (textChanged || labelChanged) onLayoutChange();
  };
  const disconnect = () => {
    countObserver?.disconnect();
  };
  return { observeCount, syncTabLabel, setTabCount, disconnect };
}

function formatTabCountText(count, showZeroCount) {
  if (count == null || count === "") return "";
  if (typeof count === "string") return count;
  return count > 0 || showZeroCount ? String(count) : "";
}

function formatTabAccessibleLabel(label, countText) {
  return countText ? `${label} ${countText}` : label;
}
// The Runs tab: the runs that carried this task, newest first, from the job
// store's task filter. Read when the tab shows, at most once per freshness
// window, and painted in place so a read never rebuilds the detail.
function taskRunCount(task) {
  const load = taskRunLoads.get(taskDispatchIdentity(task));
  return load && load.items ? load.total : null;
}

function loadTaskRuns(task, context, fallback = null) {
  const previous = taskRunLoads.get(taskDispatchIdentity(task));
  const target = () => {
    const node = document.getElementById(`detail-${task.id}-runs`);
    return node?.dataset.taskIdentity === taskDispatchIdentity(task) ? node : fallback;
  };
  if (previous && (previous.pending || Date.now() - previous.at < TASK_RUNS_FRESH_MS)) return;
  if (isAggregateView() && !task.workspace_id) {
    taskRunLoads.set(taskDispatchIdentity(task), { pending: false, error: "Task workspace is unknown", items: null, total: null, at: Date.now() });
    renderTaskRuns(target(), task, context);
    return;
  }
  const visit = captureWorkspaceVisit();
  const load = { pending: true, error: null, items: previous ? previous.items : null, total: previous ? previous.total : null, at: Date.now() };
  taskRunLoads.set(taskDispatchIdentity(task), load);
  renderTaskRuns(target(), task, context);
  fetchJson(taskWorkspacePath(task, `/api/job-runs?task_id=${encodeURIComponent(task.id)}&limit=${TASK_RUNS_LIMIT}`)).then(
    (payload) => {
      load.items = Array.isArray(payload && payload.items) ? payload.items : [];
      load.total = Number.isFinite(payload && payload.total) ? payload.total : load.items.length;
      load.error = null;
    },
    (error) => {
      load.error = (error && error.message) || String(error);
    },
  ).finally(() => {
    load.pending = false;
    load.at = Date.now();
    if (!visit.isCurrent() || taskRunLoads.get(taskDispatchIdentity(task)) !== load) return;
    renderTaskRuns(target(), task, context);
  });
}

function renderTaskRuns(node, task, context) {
  if (!node) return;
  node.dataset.taskIdentity = taskDispatchIdentity(task);
  const load = taskRunLoads.get(taskDispatchIdentity(task));
  const children = [];
  if (!load || (load.pending && !load.items && !load.error)) {
    const note = el("p", { class: "panel-placeholder", text: "Loading runs…", role: "status", "aria-live": "polite" });
    children.push(note);
  } else {
    if (load.error) {
      const retry = el("button", { class: "action", type: "button", text: "Retry" });
      retry.addEventListener("click", (event) => {
        event.stopPropagation();
        taskRunLoads.delete(taskDispatchIdentity(task));
        loadTaskRuns(task, context, node);
      });
      children.push(el("div", { class: "action-error", text: `Could not load runs: ${load.error}`, role: "alert" }), retry);
    }
    if (load.items && load.items.length === 0) {
      children.push(el("p", { class: "field-empty", text: "No runs recorded for this task." }));
    } else if (load.items) {
      const list = el("ul", { class: "card card-raised card-flush task-run-list" });
      for (const run of load.items) list.appendChild(buildTaskRun(run, task));
      children.push(list);
      if (load.total > load.items.length) {
        children.push(el("p", { class: "task-runs-more", text: `Latest ${load.items.length} of ${load.total} runs.` }));
      }
    }
  }
  node.replaceChildren(...children);
  const tabButton = document.getElementById(`detail-${task.id}-tab-runs`);
  if (tabButton && document.getElementById(`detail-${task.id}-runs`) === node) {
    const nextCount = load && load.items ? load.total : "";
    const detail = tabButton.closest?.(".task-detail");
    if (detail && typeof detail.setTabCount === "function") {
      detail.setTabCount("runs", nextCount);
    } else {
      const count = tabButton.querySelector?.(".detail-tab-count");
      if (count) count.textContent = nextCount;
    }
  }
}

function buildTaskRun(run, task) {
  const runId = String(run.run_id || "");
  const link = el("a", { class: "mono task-run-id", text: runId });
  bindTaskRunLink(link, task, runId);
  const when = run.started_at || run.scheduled_at || run.finished_at;
  const { durationMs } = elapsedDurationInfo(run);
  return el("li", { class: "task-run" }, [
    el("div", { class: "task-run-head" }, [link, stateCell(run.state || "unknown")]),
    el("div", { class: "task-run-meta" }, [
      run.job_id ? el("span", { class: "task-run-job", text: run.job_id }) : null,
      when ? absTimeNode(when) : null,
      durationMs != null ? el("span", { text: fmtDuration(durationMs) }) : null,
    ]),
    run.error_message ? el("div", { class: "task-run-error", text: run.error_sentence || run.error_message }) : null,
  ]);
}
// The expanded row while its first detail read is pending or has failed. A
// failed read offers a retry in place; the row's own toggle is the other one.
export function buildTaskDetailPlaceholder(task, state, context) {
  const detail = el("div", { class: "row-detail" });
  detail.addEventListener("click", (e) => e.stopPropagation());
  const note = el("div", {
    class: state.error ? "panel-placeholder action-error" : "panel-placeholder",
    text: state.error
      ? `Unable to load ${task.id}: ${state.error}`
      : `Loading ${task.id}…`,
  });
  note.setAttribute("role", "status");
  note.setAttribute("aria-live", "polite");
  detail.appendChild(note);
  if (state.error) {
    const retry = el("button", { class: "action", text: "Retry" });
    retry.type = "button";
    retry.addEventListener("click", (e) => {
      e.stopPropagation();
      forgetTaskDetailLoad(task);
      rerender(context);
    });
    detail.appendChild(el("div", { class: "actions" }, [retry]));
  }
  return detail;
}
