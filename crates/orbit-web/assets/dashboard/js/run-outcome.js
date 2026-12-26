// The run page's answer: what became of the run, the step it stopped at or is
// at now, and the text it recorded. `run-detail.js` places this card above the
// steps. The folds that shorten the page's long texts and lists live here too.

import { bindRunLink, bindTaskLink, el, elapsedDurationInfo, fmtDuration, getWorkspace } from './common.js';
import { runTaskLinks } from './runs.js';

// Folds the reader opened. The page rebuilds while a run is live, so an open
// fold is remembered until another run or workspace is shown.
const openFolds = new Set();

export function forgetRunFolds() { openFolds.clear(); }

export function buildRunFold(key, summary, content, className = "") {
  const fold = el("details", { class: `run-fold ${className}`.trim() }, [el("summary", {}, summary), ...content]);
  fold.open = openFolds.has(key);
  fold.addEventListener("toggle", () => {
    if (fold.open) openFolds.add(key);
    else openFolds.delete(key);
  });
  return fold;
}

const LIST_ROWS_SHOWN = 10;

// The first rows of a long list; one control opens the rest.
export function foldRunRows(key, rows) {
  if (rows.length <= LIST_ROWS_SHOWN + 1) return rows;
  const rest = rows.slice(LIST_ROWS_SHOWN);
  return [...rows.slice(0, LIST_ROWS_SHOWN), buildRunFold(key, [`${rest.length} more`], rest)];
}

const FAILED_STEP_STATES = new Set(["error", "failed", "timeout", "interrupted"]);
const LIVE_STEP_STATES = new Set(["pending", "running", "retrying"]);

// Each state's first words, the tone of its card, and the steps that can say
// where it stands. A step inside another comes after it, so the last one wins.
const OUTCOMES = {
  success: { words: "Succeeded" },
  failed: { words: "Failed", tone: "failed", steps: FAILED_STEP_STATES },
  timeout: { words: "Timed out", tone: "failed", steps: FAILED_STEP_STATES },
  interrupted: { words: "Interrupted", tone: "failed", steps: FAILED_STEP_STATES },
  held: { words: "Delivery held", tone: "held", steps: new Set(["held", ...FAILED_STEP_STATES]) },
  cancelled: { words: "Cancelled", tone: "cancelled", steps: new Set(["cancelled", ...LIVE_STEP_STATES]) },
  skipped: { words: "Skipped" },
  running: { words: "Running", steps: LIVE_STEP_STATES },
  retrying: { words: "Retrying", steps: LIVE_STEP_STATES },
  pending: { words: "Waiting to start" },
};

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

export function appendLinkified(parent, text, workspaceId) {
  for (const node of linkifyFailureText(text, workspaceId)) parent.append(node);
}

function wholeRunMessage(text, workspaceId) {
  const whole = el("div", { class: "run-message" });
  appendLinkified(whole, text, workspaceId);
  return whole;
}

const EXCERPT_LENGTH = 180;

// A recorded text can run to a page. A long one shows its beginning, and the
// whole of it opens in its place. `label` folds a text of any length away.
function buildRunMessage(key, text, workspaceId, label = "") {
  const whole = wholeRunMessage(text, workspaceId);
  if (!label && text.length <= EXCERPT_LENGTH * 1.4 && text.split("\n").length <= 4) return whole;
  if (label) return buildRunFold(key, [label], [whole]);
  const cut = text.replace(/\s+/g, " ").slice(0, EXCERPT_LENGTH);
  const excerpt = `${cut.slice(0, Math.max(cut.lastIndexOf(" "), EXCERPT_LENGTH / 2)).replace(/[\s,;:(]+$/, "")}…`;
  return buildRunFold(key, [
    el("span", { class: "run-message-excerpt", text: `${excerpt} ` }),
    el("span", { class: "run-message-more", text: "Full message" }),
    el("span", { class: "run-message-less", text: "Show less" }),
  ], [whole], "run-message-fold");
}

// The server's sentence for a failure it knows by its code. The text and the
// code the run recorded are one tap behind it; without a sentence they show,
// unless `echo` says that the message repeats another run's.
function buildFailureWords(key, { sentence, message, code }, workspaceId, label, echo = false) {
  const codeLine = code ? el("p", { class: "run-outcome-code mono", text: code }) : null;
  if (!sentence) {
    return [message ? buildRunMessage(key, message, workspaceId, echo ? label : "") : null, codeLine].filter(Boolean);
  }
  const recorded = [message ? wholeRunMessage(message, workspaceId) : null, codeLine].filter(Boolean);
  return [
    el("p", { class: "run-outcome-words", text: sentence }),
    recorded.length ? buildRunFold(`${key}-recorded`, [label], recorded) : null,
  ].filter(Boolean);
}

function buildFailureRoot(root, workspaceId) {
  if (!root || typeof root.run_id !== "string" || root.run_id === "") return [];
  const line = el("p", { class: "run-outcome-root" });
  line.append(el("strong", { text: "Root cause: " }));
  line.append(failureRunLink(root.run_id, workspaceId));
  if (root.state) line.append(` ${root.state}`);
  if (root.step) line.append(` at ${root.step}`);
  return [line, ...buildFailureWords("root-message", root, workspaceId, "What that run recorded")];
}

function outcomeDuration(run) {
  const { durationMs } = elapsedDurationInfo(run);
  const text = fmtDuration(durationMs);
  // The sentence wraps on a phone, but not inside "57m 11s".
  return text === "-" ? "" : text.replaceAll(" ", "\u00a0");
}

function buildOutcomeSentence(run, step, openStep) {
  const { words } = OUTCOMES[run.state] || { words: run.state || "State unknown" };
  const live = run.state === "running" || run.state === "retrying";
  const duration = outcomeDuration(run);
  const sentence = el("p", { class: "run-outcome-sentence" }, [el("strong", { text: words })]);
  const actor = run.state === "cancelled" && typeof run.cancellation?.actor === "string" ? run.cancellation.actor.trim() : "";
  if (actor) sentence.append(` by ${actor}`);
  if (live && duration) sentence.append(` for ${duration}`);
  if (step) {
    const link = el("button", {
      class: "failure-id-link",
      type: "button",
      text: `step ${Number(step.step_index) + 1}, ${step.target_id || step.target_type || "step"}`,
    });
    link.addEventListener("click", () => openStep(step));
    sentence.append(live ? `${duration ? "," : ""} now at ` : " at ", link);
  }
  if (!live && duration) {
    // A lost worker's run ends when somebody notices, not when it stopped.
    const after = run.state === "success" ? "in" : run.state === "interrupted" ? "after at most" : "after";
    sentence.append(`${step ? "," : ""} ${after} ${duration}`);
  }
  return sentence;
}

function holdGuidance(cause) {
  if (cause === "forge_unavailable") return "The scheduler retries the push with the reviewed candidate. If the retry window expires, resume the held run when the forge is available.";
  if (cause === "review_awaiting_evidence") return "Record the required external evidence for this task. Its receipt queues a fresh review.";
  return "";
}

// Every state gets this card. The run's own message wins; the message of the
// step it stopped at stands in when the run carries none. When another run is
// the cause, that run comes first and this run's echo of it is folded away.
export function buildRunOutcome(run, steps, { openStep }) {
  const { tone = "", steps: where = null } = OUTCOMES[run.state] || {};
  const step = where ? steps.findLast((candidate) => where.has(candidate.state)) || null : null;
  const workspaceId = run.workspace_id || getWorkspace();
  const card = el("section", { class: "run-outcome", "aria-label": "Outcome" });
  if (tone) card.dataset.tone = tone;
  card.appendChild(buildOutcomeSentence(run, step, openStep));
  const hasTasks = Boolean(run.tasks?.length || run.task_ids?.length);
  card.appendChild(hasTasks ? runTaskLinks(run) : el("p", { class: "run-outcome-job mono", text: run.job_id || "" }));
  if (!tone) return card;

  if (tone === "cancelled") {
    const reason = typeof run.cancellation?.reason === "string" && run.cancellation.reason.trim()
      ? run.cancellation.reason : "no reason recorded";
    card.appendChild(buildRunMessage("cancel-reason", reason, workspaceId));
    card.append(...buildFailureRoot(run.failure_root, workspaceId));
    return card;
  }

  const pass = run.drain_last_pass || {};
  const held = tone === "held";
  const heldStep = held ? steps.findLast((candidate) => candidate.state === "held" && candidate.error_code) : null;
  const code = heldStep?.error_code || run.error_code || (held ? null : step?.error_code || pass.last_pass_error_code);
  const guidance = held ? holdGuidance(code) : "";
  const message = held
    ? heldStep?.error_message || run.error_message || (guidance ? "" : "No hold reason was recorded.")
    : run.error_message || step?.error_message || pass.last_pass_error || "";
  const root = held ? [] : buildFailureRoot(run.failure_root, workspaceId);
  const sentence = heldStep?.error_sentence || run.error_sentence || (held ? "" : step?.error_sentence);
  const label = root.length ? "What this run recorded" : "What the run recorded";
  const words = buildFailureWords("message", { sentence, message, code }, workspaceId, label, root.length > 0);
  card.append(...root, ...(sentence ? words.splice(0, 1) : []));
  if (guidance) card.appendChild(el("p", { text: guidance }));
  card.append(...words);
  const diagnostic = held ? null : run.error_diagnostic || step?.error_diagnostic;
  if (diagnostic) {
    card.appendChild(buildRunFold("diagnostic", ["Diagnostic"], [
      el("pre", { class: "mono", text: JSON.stringify(diagnostic, null, 2) }),
    ], "run-outcome-diagnostic"));
  }
  if (!held && code === "protocol_skew") card.appendChild(el("p", { text: "Deploy matching Orbit builds on the owner and follower, restart their long-lived processes, then start a new pull drain." }));
  return card;
}
