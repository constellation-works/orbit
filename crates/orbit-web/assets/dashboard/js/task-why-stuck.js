// Orbit dashboard task description and criteria toggles, why-stuck and the block callout.

import { captureWorkspaceVisit, el, fetchJson, onWorkspaceChange, postJson, refusalText } from './common.js';
import { taskState, absTimeNode, taskRunHref, aggregateRefusalTitle, canMutateTask, refreshTasks, rerender, taskDispatchIdentity, taskMutationPath } from './task-shared.js';
import { confirmActPress } from './act-press.js';
import * as taskComments from './task-comments.js';
import * as taskFields from './task-fields.js';
import * as taskDecision from './task-decision.js';

// Descriptions longer than this open clamped behind "Show full description".
// Estimated from the source, like a long comment, because the detail is built
// off-document and cannot be measured before it paints.
const LONG_DESCRIPTION_CHARS = 700;
const LONG_DESCRIPTION_LINES = 12;

export function isLongDescription(text) {
  const value = String(text || "");
  return value.length > LONG_DESCRIPTION_CHARS || value.split("\n").length > LONG_DESCRIPTION_LINES;
}

export function isLongCriteria(criteria) {
  return isLongDescription(taskFields.linesToText(criteria));
}

// The warning above the tabs sends nothing itself: its button opens the
// Delivery tab and presses the section's own (a reason dialog for claim actions,
// or read recovery after a failed read).
export function pressDeliveryAction(detail, action) {
  detail.activateTab("delivery");
  const selector = action === "read-retry"
    ? `.delivery-panel .delivery-button[data-action="${action}"]`
    : `.delivery-attempt .delivery-button[data-action="${action}"]`;
  const button = detail.querySelector(selector);
  if (button) {
    button.scrollIntoView({ block: "center" });
    button.click();
    return;
  }
  const fallback = detail.querySelector(".delivery-panel button.delivery-button, .delivery-panel .delivery-feedback, .delivery-panel .delivery-dim");
  if (fallback) {
    if (!fallback.matches("a, button")) fallback.tabIndex = -1;
    fallback.scrollIntoView({ block: "center" });
    fallback.focus();
  }
}

// The five facts an operator needs before deciding what to do with a blocked
// task or a held delivery, then the task's next steps. A step that is an
// Orbit write has a Run button: a press shows the call's act card and Run
// makes the call at once as the operator. A read, or a step with no call,
// stays text. The block callout keeps the other actions.
export function buildWhyStuckCard(task, context) {
  const stuck = task.why_stuck;
  if (!stuck || typeof stuck !== "object") return buildWhyStuckUnavailable(task);
  const headingId = `why-stuck-${task.id}`;
  const rows = [
    whyStuckRow("Escalation", whyStuckEscalationValue(task, stuck.escalation_note)),
    whyStuckRow("Landing review", whyStuckLanding(stuck.landing_review)),
    whyStuckRow("Root cause", whyStuckLongNote(task, "root cause", whyStuckNote(stuck.root_cause))),
    whyStuckRow("Mergeable", whyStuckMergeable(stuck.pull_request)),
    whyStuckRow("Required checks", whyStuckChecks(stuck.pull_request)),
  ];
  const steps = whyStuckSteps(stuck);
  if (steps.length) rows.push(whyStuckRow("Next steps", whyStuckStepList(task, steps, context)));
  return el("section", { class: "card why-stuck", "aria-labelledby": headingId }, [
    el("h3", { class: "why-stuck-title", id: headingId, text: "Why stuck" }),
    el("dl", { class: "why-stuck-rows" }, rows),
  ]);
}

// A blocked task whose delivery history could not be read has no facts to
// show, but the card must not vanish: say the run evidence is unavailable and
// why. Other tasks keep no card, since without the history nothing says they
// are held.
function buildWhyStuckUnavailable(task) {
  const failure = task.why_stuck_error;
  if (task.status !== "blocked" || !failure || typeof failure !== "object") return null;
  const reason = typeof failure.error === "string" ? failure.error.trim() : "";
  const headingId = `why-stuck-${task.id}`;
  const text = reason ? `unavailable — ${reason}` : "unavailable";
  return el("section", { class: "card why-stuck", "aria-labelledby": headingId }, [
    el("h3", { class: "why-stuck-title", id: headingId, text: "Why stuck" }),
    el("dl", { class: "why-stuck-rows" }, [
      whyStuckRow("Run evidence", whyStuckLongNote(task, "run evidence", text)),
    ]),
  ]);
}

// How long a step's outcome stays on the panel before it expires; Dismiss
// clears it sooner.
const STEP_OUTCOME_MS = 20000;
// `<task identity>:<step>` → { state: "applied" | "refused", text }: the last
// press's outcome, kept across the rebuilds a refresh makes.
const stepOutcomes = new Map();
const stepOutcomeTimers = new Map();
// Presses in flight, keyed like the outcomes: one press per step at a time.
const stepPresses = new Set();
onWorkspaceChange(() => {
  for (const timer of stepOutcomeTimers.values()) clearTimeout(timer);
  stepOutcomeTimers.clear();
  stepOutcomes.clear();
  stepPresses.clear();
});

const STEP_LABELS = { resume: "Resume", requeue: "Requeue" };

function whyStuckSteps(stuck) {
  return (Array.isArray(stuck.next_steps) ? stuck.next_steps : [])
    .filter((step) => step && typeof step.step === "string" && typeof step.command === "string");
}

function stepKey(task, step) {
  return `${taskDispatchIdentity(task)}:${step.step}`;
}

// What this panel's step state adds to the task's render signature.
export function whyStuckSignature(task) {
  const prefix = `${taskDispatchIdentity(task)}:`;
  const parts = [];
  for (const [key, outcome] of stepOutcomes) if (key.startsWith(prefix)) parts.push(`${key}=${outcome.state}:${outcome.text}`);
  for (const key of stepPresses) if (key.startsWith(prefix)) parts.push(`${key}#pressing`);
  return parts.sort().join("\n");
}

function whyStuckStepList(task, steps, context) {
  return el("ul", { class: "why-stuck-steps" }, steps.map((step) => whyStuckStep(task, step, context)));
}

function whyStuckStep(task, step, context) {
  const label = STEP_LABELS[step.step] || step.step;
  const item = el("li", { class: "why-stuck-step" }, [
    el("span", { class: "why-stuck-step-name", text: label }),
    el("span", { class: "why-stuck-step-command mono", text: step.command }),
  ]);
  const key = stepKey(task, step);
  if (step.writes === true && typeof step.tool === "string" && step.tool) {
    const mutable = canMutateTask(task);
    const run = el("button", {
      class: "action why-stuck-step-run",
      type: "button",
      text: "Run",
      "aria-description": mutable
        ? `Show the ${step.tool} call this step makes, then make it as the operator`
        : aggregateRefusalTitle("Run", "run a next step"),
    });
    run.disabled = !mutable || stepPresses.has(key);
    run.addEventListener("click", (event) => {
      event.stopPropagation();
      pressStep(task, step, label, context);
    });
    item.appendChild(run);
  }
  const outcome = stepOutcomes.get(key);
  if (outcome) item.appendChild(stepOutcomeNode(key, outcome, context));
  return item;
}

function stepOutcomeNode(key, outcome, context) {
  const dismiss = el("button", {
    class: "why-stuck-toggle",
    type: "button",
    text: "Dismiss",
    "aria-description": "Hide this outcome",
  });
  dismiss.addEventListener("click", (event) => {
    event.stopPropagation();
    forgetStepOutcome(key, context);
  });
  const node = el("div", { class: `why-stuck-step-outcome ${outcome.state}` }, [
    el("span", { class: "why-stuck-step-outcome-text", text: outcome.text }),
    dismiss,
  ]);
  node.setAttribute("role", outcome.state === "refused" ? "alert" : "status");
  return node;
}

function rememberStepOutcome(key, outcome, visit, context) {
  clearTimeout(stepOutcomeTimers.get(key));
  stepOutcomes.set(key, outcome);
  stepOutcomeTimers.set(key, setTimeout(() => {
    stepOutcomeTimers.delete(key);
    if (!visit.isCurrent() || stepOutcomes.get(key) !== outcome) return;
    stepOutcomes.delete(key);
    rerender(context);
  }, STEP_OUTCOME_MS));
}

function forgetStepOutcome(key, context) {
  clearTimeout(stepOutcomeTimers.get(key));
  stepOutcomeTimers.delete(key);
  if (stepOutcomes.delete(key)) rerender(context);
}

// Read the step's card as it is now, show it, and on Run make the call the
// card showed. The server derives the step again and refuses a call that
// moved, so a stale card runs nothing; the tool's own refusal comes back as
// its message and shows on the step unchanged.
async function pressStep(task, step, label, context) {
  if (!canMutateTask(task)) return;
  const key = stepKey(task, step);
  if (stepPresses.has(key)) return;
  const visit = captureWorkspaceVisit();
  const path = `/next-steps/${encodeURIComponent(step.step)}`;
  stepPresses.add(key);
  forgetStepOutcome(key, context);
  rerender(context);
  const settle = (outcome) => {
    stepPresses.delete(key);
    if (outcome) rememberStepOutcome(key, outcome, visit, context);
    rerender(context);
  };
  let shown;
  try {
    shown = await fetchJson(visit.path(taskMutationPath(task, path)));
  } catch (error) {
    if (visit.isCurrent()) settle({ state: "refused", text: refusalText(error) });
    return;
  }
  if (!visit.isCurrent()) return;
  const confirmed = await confirmActPress({ title: `${label} ${task.id}?`, shown });
  if (!visit.isCurrent()) return;
  if (!confirmed) {
    settle(null);
    return;
  }
  let result;
  try {
    result = await postJson(visit.path(taskMutationPath(task, `${path}/run`)), {
      tool: shown.tool,
      input: shown.input,
      values: confirmed.values,
    });
  } catch (error) {
    if (visit.isCurrent()) settle({ state: "refused", text: refusalText(error) });
    return;
  }
  if (!visit.isCurrent()) return;
  const tool = (result && result.tool) || shown.tool;
  settle({ state: "applied", text: `Applied: ${tool}` });
  taskState.taskActionNotice = `${task.id}: ${label.toLowerCase()} applied (${tool})`;
  await refreshTasks(context);
}

function whyStuckEscalationValue(task, fact) {
  const note = whyStuckNote(fact);
  const block = task.block || {};
  const readableNote = fact && fact.availability === "read" && typeof fact.text === "string" && fact.text.trim();
  if (task.status === "blocked" && !taskDecision.blockDecision(task) && block.cause === "escalation" && readableNote &&
      typeof block.reason === "string" && block.reason.trim() === fact.text.trim()) {
    const reference = el("a", { text: "See blocked note above" });
    const headingId = `block-heading-${task.id}`;
    reference.href = `#${headingId}`;
    reference.addEventListener("click", (event) => {
      event.preventDefault();
      document.getElementById(headingId)?.scrollIntoView?.({ block: "center" });
    });
    return reference;
  }
  return whyStuckLongNote(task, "escalation", note);
}

function whyStuckRow(label, value) {
  const body = typeof value === "string"
    ? el("dd", { class: "why-stuck-value", text: value })
    : value;
  if (body && body.classList && !body.classList.contains("why-stuck-value") && body.tagName !== "UL") {
    body.classList.add("why-stuck-value");
  }
  return el("div", { class: "why-stuck-row" }, [
    el("dt", { class: "why-stuck-label", text: label }),
    body,
  ]);
}

// Escalation notes and root causes can carry whole CI log excerpts; past this
// they open clamped behind "Show full …", like a long description.
const LONG_WHY_STUCK_CHARS = 280;
const LONG_WHY_STUCK_LINES = 5;
// `<task id>:<row>` of the notes the operator expanded; a rebuild keeps them open.
const expandedWhyStuck = new Set();

function whyStuckLongNote(task, name, text) {
  if (text.length <= LONG_WHY_STUCK_CHARS && text.split("\n").length <= LONG_WHY_STUCK_LINES) return text;
  const key = `${task.id}:${name}`;
  const open = expandedWhyStuck.has(key);
  const value = el("dd", { class: open ? "why-stuck-value" : "why-stuck-value clamped" }, [
    el("div", { class: "why-stuck-text", text }),
  ]);
  const closedLabel = `Show full ${name}`;
  const toggle = el("button", {
    class: "why-stuck-toggle",
    type: "button",
    text: open ? "Show less" : closedLabel,
    "aria-expanded": String(open),
  });
  toggle.addEventListener("click", (event) => {
    event.stopPropagation();
    const nowOpen = value.classList.contains("clamped");
    value.classList.toggle("clamped", !nowOpen);
    if (nowOpen) expandedWhyStuck.add(key);
    else expandedWhyStuck.delete(key);
    toggle.setAttribute("aria-expanded", String(nowOpen));
    toggle.textContent = nowOpen ? "Show less" : closedLabel;
  });
  value.appendChild(toggle);
  return value;
}

function whyStuckNote(fact) {
  if (!fact || typeof fact !== "object") return "unavailable";
  if (fact.availability === "none") return "none";
  if (fact.availability === "read" && typeof fact.text === "string" && fact.text.trim()) return fact.text;
  return "unavailable";
}

function whyStuckLanding(fact) {
  if (!fact || fact.availability !== "read" || typeof fact.verdict !== "string" || !fact.verdict.trim()) {
    return "unavailable";
  }
  return `${fact.verdict} · ${whyStuckFindings(fact.finding_count)}`;
}

function whyStuckFindings(count) {
  if (typeof count !== "number" || !Number.isFinite(count)) return "findings unavailable";
  const n = Math.trunc(count);
  return n === 1 ? "1 finding" : `${n} findings`;
}

function whyStuckMergeable(pull) {
  if (pull && pull.availability === "read" && (pull.mergeable === "mergeable" || pull.mergeable === "conflicting")) {
    return pull.mergeable;
  }
  const detail = pull && typeof pull.detail === "string" ? pull.detail.trim() : "";
  return detail ? `unavailable — ${detail}` : "unavailable";
}

function whyStuckChecks(pull) {
  if (!pull || pull.availability !== "read" || !Array.isArray(pull.checks)) {
    return el("dd", { class: "why-stuck-value", text: "unavailable" });
  }
  const checks = pull.checks.filter((check) => check && typeof check.name === "string" && check.name.trim());
  if (!checks.length) return el("dd", { class: "why-stuck-value", text: "none" });
  return el("ul", { class: "why-stuck-checks" }, checks.map((check) => {
    const state = check.state === "failed" || check.state === "passed" || check.state === "pending"
      ? check.state
      : "pending";
    const item = el("li", { class: "why-stuck-check" }, [
      el("span", { class: "why-stuck-check-name", text: check.name }),
      el("span", { class: "why-stuck-state", text: state }),
    ]);
    item.setAttribute("data-state", state);
    return item;
  }));
}

// Core selects the latest block or escalation and supplies readable evidence.
// Render it as text: diagnoses and operator actions are untrusted task content.
// The blocked task's attention card when no decision asks about the block: the
// reason and the exact human action, then the links to the escalation and the
// run. Only the block time sits under a collapsed "Details". With an open block
// decision, the decision section shows `buildBlockEvidence` instead.
export function buildTaskBlockCallout(task, detail) {
  if (task.status !== "blocked" || taskDecision.blockDecision(task)) return null;
  const block = task.block || {};
  const headingId = `block-heading-${task.id}`;
  const reason = block.reason || "No block reason was recorded.";
  const content = el("div", { class: "task-attention-content" }, [
    el("h3", { class: "task-attention-title", id: headingId, text: "Blocked · needs your attention" }),
  ]);
  content.appendChild(el("p", { class: "task-attention-body task-block-reason", text: reason }));
  const next = block.next_action || (task.next_step && task.next_step.resume_command
    ? "Review the failed run, resolve the cause, then resume the run or move this task back to backlog."
    : "Review the task and its evidence, resolve the cause, then move this task back to backlog when it is ready to retry.");
  content.appendChild(el("p", { class: "decision-human-action task-block-next" }, [
    el("strong", { text: "Do this: " }),
    el("span", { text: next }),
  ]));
  content.append(buildBlockActions(task, block, detail), buildBlockDetails(task, block, reason));
  return el("section", { class: "task-attention warning task-block-callout", "aria-labelledby": headingId }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }), content,
  ]);
}

// The block behind a decision: its escalation and run, then the raw diagnosis
// when the question does not already say it, and the block time. `exact` is the
// finding and route the request recorded, which say the diagnosis in full.
export function buildBlockEvidence(task, decision, detail, exact = "") {
  const block = task.block || {};
  const summary = decision.summary || block.reason;
  return [buildBlockActions(task, block, detail), buildBlockDetails(task, block, summary, exact)];
}

// The full diagnosis the block's final-recovery escalation stored on its typed
// history decision; `block.reason` says it in one line. Empty on older records.
function escalationDiagnosis(task, block) {
  const history = Array.isArray(task.history) ? task.history : [];
  for (let index = history.length - 1; index >= 0; index -= 1) {
    const decision = history[index] && history[index].decision;
    if (decision && decision.kind === "final_recovery" && decision.run_id === block.run_id &&
        decision.outcome && decision.outcome.kind === "escalated") {
      return (decision.outcome.escalation && decision.outcome.escalation.diagnosis) || "";
    }
  }
  return "";
}

function buildBlockDetails(task, block, summary, exact = "") {
  const details = el("details", { class: "task-block-details" }, [
    el("summary", { text: "Details" }),
  ]);
  const raw = exact || escalationDiagnosis(task, block) || block.reason || "";
  if (raw && raw !== summary) {
    details.appendChild(el("p", { class: "task-block-diagnosis", text: raw }));
  }
  const time = el("p", { class: "task-block-time" });
  if (block.at) {
    time.append("Blocked at ", absTimeNode(block.at));
  } else {
    time.textContent = "Block time not recorded.";
  }
  details.appendChild(time);
  return details;
}

function buildBlockActions(task, block, detail) {
  const actions = el("div", { class: "task-attention-actions" });
  if (Number.isInteger(block.comment_index) && Array.isArray(task.comments) && task.comments[block.comment_index]) {
    const read = el("button", { class: "attention-action", type: "button", text: "Read escalation" });
    read.addEventListener("click", () => {
      detail.activateTab("comments");
      const id = taskComments.commentAnchorId(task.id, block.comment_index);
      taskState.expandedComments.add(taskComments.commentKey(task, block.comment_index));
      const panel = detail.querySelector(".comments-panel");
      if (panel) taskComments.renderCommentsPanel(panel, task);
      taskComments.scrollToComment(`#${id}`);
    });
    actions.appendChild(read);
  }
  if (block.run_id) {
    const run = el("a", { class: "attention-action", text: "View run" });
    run.href = taskRunHref(task, block.run_id);
    actions.appendChild(run);
  }
  if (!actions.children.length) {
    const history = el("button", { class: "attention-action", type: "button", text: "View history" });
    history.addEventListener("click", () => detail.activateTab("history"));
    actions.appendChild(history);
  }
  return actions;
}
