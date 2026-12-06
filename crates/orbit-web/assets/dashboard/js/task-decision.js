// Orbit dashboard decision cards: the open human decision request on a task as
// a summary, one button per option beside its consequence, and a note field.

import { captureWorkspaceVisit, el, fetchJson, formatDateTime, onWorkspaceChange, postJson } from './common.js';
import * as taskShared from './task-shared.js';
import { forgetTaskDetailLoad } from './task-data.js';

// Long enough to read the recovery the refusal names, then gone on its own.
// Quick-action errors use the same window. Dismiss clears it sooner.
const DECISION_ANSWER_REFUSAL_MS = 180_000;

function openDecisions(task) {
  return Array.isArray(task.open_decisions) ? task.open_decisions : [];
}

// Board rows and the task panel carry decision summaries: `options_state:
// "deferred"` says the answers are not on the row. They come from the
// request's own read when the operator opens the card, so a board read never
// waits on candidate, review or forge evidence. A summary without the marker
// comes from an older server and carries its options inline.
function optionsDeferred(request) {
  return request?.options_state === "deferred";
}

// One explicit answer read per mounted request: `loading`, `loaded` (the
// request as the owner reads it now) or `error`. Keyed by workspace, task and
// request, so another host's or workspace's card never shows these answers.
// A load another load replaced, a workspace switch or a closed request
// retires its entry, and a response for a retired entry is dropped.
const decisionDetailLoads = new Map();
onWorkspaceChange(() => decisionDetailLoads.clear());

function decisionDetailKey(task, requestId) {
  return `${taskShared.taskDispatchIdentity(task)}:${requestId}`;
}

function forgetDecisionDetail(task, requestId) {
  decisionDetailLoads.delete(decisionDetailKey(task, requestId));
}

// Opening the card is the trigger. A second open while one read is in flight
// joins it; Retry and a refreshed answer start a new read.
function loadDecisionDetail(task, requestId, context) {
  const key = decisionDetailKey(task, requestId);
  if (decisionDetailLoads.get(key)?.state === "loading") return;
  const visit = captureWorkspaceVisit();
  const entry = { state: "loading" };
  decisionDetailLoads.set(key, entry);
  taskShared.rerender(context);
  const path = visit.path(taskShared.taskWorkspacePath(
    task,
    `/api/decisions/${encodeURIComponent(requestId)}?task_id=${encodeURIComponent(task.id)}`,
  ));
  fetchJson(path).then((request) => {
    if (!visit.isCurrent() || decisionDetailLoads.get(key) !== entry) return;
    if (!request || request.id !== requestId || request.task_id !== task.id) {
      throw new Error("The decision read answered for another request.");
    }
    decisionDetailLoads.set(key, { state: "loaded", request });
  }).catch((error) => {
    if (!visit.isCurrent() || decisionDetailLoads.get(key) !== entry) return;
    decisionDetailLoads.set(key, { state: "error", message: error?.message || String(error) });
  }).finally(() => {
    if (visit.isCurrent()) taskShared.rerender(context);
  });
}

// The card's options from the full request read: each answer's id, label,
// consequence and risk tier, the recommended one marked.
function detailOptions(request) {
  const answers = Array.isArray(request.answers) ? request.answers : [];
  return answers.map((answer) => ({
    id: answer.id,
    label: answer.label,
    consequence: answer.consequence,
    risk_tier: answer.risk_tier,
    recommended: request.recommended === answer.id,
  }));
}

// What a deferred card shows below its prompt before options are listed: the
// open control, a read in flight, a failure with Retry, or the request's
// current state when it closed since the board read it. Null once loaded and open.
function deferredOptionsState(task, request, context) {
  const load = decisionDetailLoads.get(decisionDetailKey(task, request.id));
  if (load?.state === "loaded") {
    const unverified = load.request.derived_answers?.state === "unavailable";
    if (load.request.state === "open" && !unverified) return { options: detailOptions(load.request) };
    if (load.request.state === "open") {
      // The owner could not read the evidence some answers depend on: the
      // stored answers stay answerable, the rest wait for Retry.
      const retry = el("button", { class: "action decision-open", type: "button", text: "Retry" });
      retry.addEventListener("click", (event) => {
        event.stopPropagation();
        loadDecisionDetail(task, request.id, context);
      });
      return {
        options: detailOptions(load.request),
        notice: el("div", { class: "decision-pending" }, [
          el("p", { class: "action-error", role: "alert", text: `Some answers could not be checked: ${load.request.derived_answers.reason || "evidence unavailable"}` }),
          retry,
        ]),
      };
    }
    return { node: el("div", { class: "decision-pending", role: "status", text: `This decision is ${load.request.state}.` }) };
  }
  if (load?.state === "loading") {
    return { node: el("div", { class: "decision-pending", role: "status", text: "Loading answers…" }) };
  }
  const open = el("button", {
    class: "action decision-open",
    type: "button",
    text: load?.state === "error" ? "Retry" : "Show answers",
    "aria-description": `Load the answers for ${request.id}`,
  });
  open.addEventListener("click", (event) => {
    event.stopPropagation();
    loadDecisionDetail(task, request.id, context);
  });
  if (load?.state !== "error") return { node: open };
  return {
    node: el("div", { class: "decision-pending" }, [
      el("p", { class: "action-error", role: "alert", text: `Answers unavailable: ${load.message}` }),
      open,
    ]),
  };
}

// The answer-read state of a task's cards, for the detail hash: a finished or
// failed read repaints the card.
function decisionDetailSignature(task) {
  const prefix = `${taskShared.taskDispatchIdentity(task)}:`;
  const parts = [];
  for (const [key, load] of decisionDetailLoads) {
    if (!key.startsWith(prefix)) continue;
    parts.push(`${key.slice(prefix.length)}=${load.state}:${load.request ? JSON.stringify(load.request) : load.message || ""}`);
  }
  parts.sort();
  return parts.join("\n");
}

// Open revision-bound requests already reflect supersession on the server.
export function approvalDecision(task) {
  if (task.status !== "proposed" && task.status !== "review") return null;
  return openDecisions(task).find(request => request.binding?.kind === "task_revision") || null;
}

// The open block decision on a blocked task: final recovery's decision card,
// shown by the block callout.
export function blockDecision(task) {
  if (task.status !== "blocked") return null;
  return openDecisions(task).find((request) => request.gate === "block_triage") || null;
}

// The open decision card on a proposed task a pilot warning holds: the pilot
// warning triage's summary and options, shown by the pilot-hold callout.
export function pilotHoldDecision(task) {
  if (task.status !== "proposed" || approvalDecision(task)) return null;
  return openDecisions(task).find((request) => request.gate === "proposed_approval" && request.summary) || null;
}

// The open requests no callout card shows: they list under "Decision needed".
export function disclosedDecisions(task) {
  const card = [blockDecision(task), pilotHoldDecision(task), approvalDecision(task)];
  return openDecisions(task).filter((request) => !card.includes(request));
}

// One decision as a card: the short summary, the exact human action when only
// a person outside Orbit can resolve it, a note field, and one button per
// option beside its consequence, the recommended option marked. A deferred
// summary lists its options only once the operator opens them (Show answers). Answering
// posts to the decisions API, which applies the option in core as the human
// writer — the same apply step as `orbit decision answer` — and the detail
// then re-reads the task, whose request now reads answered and drops out of
// `open_decisions`. A refusal stays on this card, including after the detail
// is rebuilt, until it is dismissed or it expires. The option id stays the
// submitted key.
export function buildDecisionCard(task, request, detail, context) {
  const card = el("div", { class: "decision-fields" });
  card.dataset.key = `decision-${task.id}-${request.id}`;
  card.dataset.requestId = request.id;
  if (request.summary) card.appendChild(el("p", { class: "decision-summary", text: request.summary }));
  if (request.human_action) {
    card.appendChild(el("p", { class: "decision-human-action" }, [
      el("strong", { text: "Do this: " }),
      el("span", { text: request.human_action }),
    ]));
  }
  const refusalKey = decisionRefusalKey(task, request.id);
  let listed = request.options;
  if (optionsDeferred(request)) {
    const deferred = deferredOptionsState(task, request, context);
    if (deferred.node) {
      card.dataset.decisionRefusalHost = request.id;
      const refusal = taskShared.taskState.decisionAnswerRefusals.get(refusalKey);
      if (refusal) card.appendChild(decisionRefusalNode(refusalKey, refusal, context));
      card.appendChild(deferred.node);
      return card;
    }
    listed = deferred.options;
    if (deferred.notice) card.appendChild(deferred.notice);
  }
  // Recommended first, stable for the rest (server order otherwise).
  const options = (Array.isArray(listed) ? [...listed] : [])
    .sort((a, b) => Number(Boolean(b.recommended)) - Number(Boolean(a.recommended)));
  if (!options.length) {
    if (!request.human_action) {
      card.appendChild(el("div", { class: "decision-pending", role: "status", text: "Answer options are unavailable for this request." }));
    }
    return card;
  }
  const mutable = taskShared.canMutateTask(task);
  const note = el("input", {
    class: "decision-note",
    type: "text",
    "aria-label": "Note recorded with the answer",
  });
  note.placeholder = "note / evidence (optional)";
  card.appendChild(note);
  card.dataset.decisionRefusalHost = request.id;
  const refusal = taskShared.taskState.decisionAnswerRefusals.get(refusalKey);
  if (refusal) card.appendChild(decisionRefusalNode(refusalKey, refusal, context));
  const list = el("div", { class: "decision-answers" });
  for (const answer of options) {
    const answerId = String(answer.id);
    const option = el("div", { class: answer.recommended ? "decision-option recommended" : "decision-option" });
    const btn = el("button", {
      class: answer.recommended ? "action decision-answer primary" : "action decision-answer",
      type: "button",
      text: answer.label,
      "aria-description": `Answer ${request.id} with option ${answerId}`,
    });
    btn.disabled = !mutable;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const label = answer.label || answerId;
      if (typeof window.confirm === "function"
        && !window.confirm(`Answer this decision with “${label}”?${answer.consequence ? `\n\n${answer.consequence}` : ""}`)) return;
      answerDecision(task, detail, request.id, answerId, note.value.trim(), btn, context);
    });
    option.appendChild(btn);
    if (answer.recommended) option.appendChild(el("span", { class: "decision-recommended", text: "Recommended" }));
    option.appendChild(el("span", { class: "decision-consequence", text: answer.consequence }));
    list.appendChild(option);
  }
  card.appendChild(list);
  return card;
}

// Notes belong to the mounted request, so a refresh may rebuild its card
// without losing evidence or freezing its task data. A removed/answered card
// or a navigation away has no counterpart and naturally retires the draft.
export function retainDecisionNotes(container) {
  const drafts = new Map(Array.from(container.querySelectorAll(".decision-fields"))
    .map(card => {
      const note = card.querySelector(".decision-note");
      return [card.dataset.key, note ? { value: note.value, selection: document.activeElement === note ? [note.selectionStart, note.selectionEnd] : null } : null];
    }));
  return () => {
    for (const card of container.querySelectorAll(".decision-fields")) {
      const note = card.querySelector(".decision-note");
      const draft = drafts.get(card.dataset.key);
      if (note && draft) {
        note.value = draft.value;
        if (document.activeElement === note && draft.selection) note.setSelectionRange(...draft.selection);
      }
    }
  };
}

// Another editor can retain the whole detail node; closed requests must still
// retire their answer controls and notes inside that retained node.
export function retireClosedDecisionCards(container, task) {
  const open = new Set(openDecisions(task).map(request => request.id));
  const prefix = `${taskShared.taskDispatchIdentity(task)}:`;
  for (const key of [...decisionDetailLoads.keys()]) {
    if (key.startsWith(prefix) && !open.has(key.slice(prefix.length))) decisionDetailLoads.delete(key);
  }
  for (const card of container.querySelectorAll(".decision-fields")) {
    if (!open.has(card.dataset.requestId)) card.remove();
  }
}

// A plugin request's apply outcome beside its answer: the derived state,
// the plugin's own code and its one-line summary; null for other gates.
function applyLine(request) {
  const apply = request.resolution?.apply;
  const state = request.apply_state || apply?.state;
  if (!state) return null;
  const code = request.apply_code || apply?.code;
  const summary = request.apply_summary || apply?.summary;
  const text = `Apply: ${state}${code ? ` (${code})` : ""}${summary ? ` · ${summary}` : ""}`;
  return el("span", { class: `decision-answered-apply decision-apply-${state}`, text });
}

// Answered decisions for a task, read in bounded pages:
// the picked option label, who answered and when. Only a successful empty
// read removes the enclosing block; failures keep an unavailable note and
// Retry. Works in the federated view via taskWorkspacePath.
export function buildAnsweredDecisions(task) {
  const wrap = el("div", { class: "decision-answered-list" });
  const visit = captureWorkspaceVisit();
  const path = taskShared.taskWorkspacePath(task, `/api/decisions?task_id=${encodeURIComponent(task.id)}&state=answered`);
  let offset = 0;
  let hasAnswers = false;
  const shown = new Set();
  const load = () => {
    const pendingBlock = wrap.closest(".field-block"); if (pendingBlock && !hasAnswers) pendingBlock.hidden = true;
    wrap.querySelector(".decision-history-control")?.remove();
    const status = el("p", { class: "field-empty decision-history-control", text: "Loading decision history…", role: "status" });
    wrap.appendChild(status);
    return fetchJson(`${path}&offset=${offset}`).then((payload) => {
      if (!visit.isCurrent()) return;
      status.remove();
      const items = Array.isArray(payload?.items) ? payload.items : [];
      const answered = items.filter((r) => r && r.resolution && (r.state === "answered" || r.resolution.answer_id));
      if (payload.truncated && !items.length) throw new Error("The decision history page did not advance.");
      offset += items.length;
      hasAnswers ||= answered.length > 0;
      if (!hasAnswers && !payload.truncated) { const block = wrap.closest(".field-block"); const container = block?.parentElement; if (block) block.remove(); if (container && !container.children.length) container.remove(); return; }
      const shownBlock = wrap.closest(".field-block"); if (shownBlock) shownBlock.hidden = false;
      for (const request of answered) {
        // New answers can shift an already-read row into this offset page.
        // Advance by the raw page length above, but render each request once.
        if (shown.has(request.id)) continue;
        shown.add(request.id);
        const res = request.resolution;
        const picked = (Array.isArray(request.answers) ? request.answers : []).find((a) => String(a.id) === String(res.answer_id));
        const label = picked ? picked.label : res.answer_id;
        const when = res.answered_at ? formatDateTime(res.answered_at) : "";
        wrap.appendChild(el("div", { class: "decision-answered" }, [
          el("span", { class: "decision-answered-option", text: `Answered: ${label}` }),
          el("span", { class: "decision-answered-meta", text: `by ${res.answered_by || "unknown"}${when ? ` · ${when}` : ""}` }),
          res.note ? el("span", { class: "decision-answered-note", text: res.note }) : null,
          applyLine(request),
        ]));
      }
      if (payload.truncated) {
        const more = el("button", { class: "action decision-history-control", type: "button", text: "Load older decisions" });
        more.addEventListener("click", (event) => { event.stopPropagation(); load(); });
        wrap.appendChild(more);
      }
    }).catch((error) => {
      if (!visit.isCurrent()) return;
      status.remove();
      const errorBlock = wrap.closest(".field-block"); if (errorBlock) errorBlock.hidden = false;
      const retry = el("button", { class: "action", type: "button", text: "Retry" });
      retry.addEventListener("click", (event) => { event.stopPropagation(); load(); });
      wrap.appendChild(el("div", { class: "decision-history-control" }, [
        el("p", { class: "action-error", role: "alert", text: `Decision history unavailable: ${error.message || String(error)}` }),
        retry,
      ]));
    });
  };
  load();
  return wrap;
}

// Open human decision requests no callout shows, one row per request.
export function buildOpenDecisions(task, detail, context) {
  const wrap = el("div", { class: "decision-requests" });
  for (const request of disclosedDecisions(task)) {
    const row = el("div", { class: "card card-dense decision-request" });
    row.appendChild(el("div", {
      text: `${request.gate} decision needed (${request.id}), expires ${request.expires_at}`,
    }));
    row.appendChild(buildDecisionCard(task, request, detail, context));
    wrap.appendChild(row);
  }
  return wrap;
}

// One answer per request may be in flight: a second, contradictory POST
// would race the first and let arrival order pick the recorded answer.
const decisionAnswersInFlight = new Set();
const decisionRefusalTimers = new Map();

function decisionRefusalKey(task, requestId) {
  return `${taskShared.taskDispatchIdentity(task)}:${requestId}`;
}

// Refusals recorded for this task. The detail hash includes this, so a
// refresh rebuilds the card with the message instead of keeping a detail
// that never received it. A successful answer deletes its entry first.
export function decisionAnswerSignature(task) {
  const prefix = `${taskShared.taskDispatchIdentity(task)}:`;
  const parts = [];
  for (const [key, message] of taskShared.taskState.decisionAnswerRefusals) {
    if (!key.startsWith(prefix)) continue;
    parts.push(`${key.slice(prefix.length)}=${message}`);
  }
  parts.sort();
  return `${parts.join("\n")}\n${decisionDetailSignature(task)}`;
}

function dismissDecisionRefusal(key, context) {
  if (!taskShared.taskState.decisionAnswerRefusals.has(key)) return;
  cancelDecisionRefusalExpiry(key);
  taskShared.taskState.decisionAnswerRefusals.delete(key);
  if (taskShared.taskState.decisionAnswerFocus === key) taskShared.taskState.decisionAnswerFocus = null;
  taskShared.rerender(context);
}

function cancelDecisionRefusalExpiry(key) {
  clearTimeout(decisionRefusalTimers.get(key));
  decisionRefusalTimers.delete(key);
}

function scheduleDecisionAnswerRefusalExpiry(key, message, context) {
  cancelDecisionRefusalExpiry(key);
  const timer = setTimeout(() => {
    if (decisionRefusalTimers.get(key) !== timer) return;
    decisionRefusalTimers.delete(key);
    if (taskShared.taskState.decisionAnswerRefusals.get(key) !== message) return;
    taskShared.taskState.decisionAnswerRefusals.delete(key);
    if (taskShared.taskState.decisionAnswerFocus === key) taskShared.taskState.decisionAnswerFocus = null;
    taskShared.rerender(context);
  }, DECISION_ANSWER_REFUSAL_MS);
  decisionRefusalTimers.set(key, timer);
}

// The full refusal, on the card the operator just used. It is not truncated:
// the message is the recovery path. Dismiss hides it before it expires.
function decisionRefusalNode(key, message, context) {
  const node = el("div", { class: "action-error decision-answer-refusal", role: "alert" });
  node.dataset.message = message;
  node.dataset.decisionRefusal = key.slice(key.lastIndexOf(":") + 1);
  node.appendChild(el("p", { class: "decision-answer-refusal-text", text: message }));
  const dismiss = el("button", {
    class: "action",
    type: "button",
    text: "Dismiss",
    "aria-description": "Hide this refusal",
  });
  dismiss.addEventListener("click", (event) => {
    event.stopPropagation();
    dismissDecisionRefusal(key, context);
  });
  node.appendChild(dismiss);
  if (taskShared.taskState.decisionAnswerFocus === key) {
    taskShared.taskState.decisionAnswerFocus = null;
    requestAnimationFrame(() => node.scrollIntoView?.({ block: "nearest" }));
  }
  return node;
}

// A detail kept for an open draft is not rebuilt, so the card paints the
// refusal here. The same message stays put; a cleared one goes.
export function refreshDecisionAnswerFeedback(wrap, task, context) {
  if (!wrap.querySelectorAll) return;
  const identity = taskShared.taskDispatchIdentity(task);
  for (const host of wrap.querySelectorAll("[data-decision-refusal-host]")) {
    const requestId = host.dataset.decisionRefusalHost;
    const key = `${identity}:${requestId}`;
    const message = taskShared.taskState.decisionAnswerRefusals.get(key) || "";
    const shown = host.querySelector(":scope > .decision-answer-refusal");
    if ((shown ? shown.dataset.message : "") === message) continue;
    if (shown) shown.remove();
    if (!message) continue;
    const node = decisionRefusalNode(key, message, context);
    const list = host.querySelector(":scope > .decision-answers");
    if (list) host.insertBefore(node, list);
    else host.appendChild(node);
  }
}

async function answerDecision(task, detail, requestId, answer, note, btnNode, context) {
  const visit = captureWorkspaceVisit();
  if (!taskShared.canMutateTask(task)) return;
  const flightKey = decisionRefusalKey(task, requestId);
  if (decisionAnswersInFlight.has(flightKey)) return;
  decisionAnswersInFlight.add(flightKey);
  const requestPath = visit.path(
    taskShared.taskWorkspacePath(task, `/api/decisions/${encodeURIComponent(requestId)}/answer`),
  );
  cancelDecisionRefusalExpiry(flightKey);
  taskShared.taskState.decisionAnswerRefusals.delete(flightKey);
  // Disable every option on this card (and its note), not just the clicked
  // one, for the whole flight — the pattern the detail's other actions use.
  const card = btnNode.closest(".decision-fields");
  const prior = card ? card.querySelector(".decision-answer-refusal") : detail.querySelector(".decision-answer-refusal");
  if (prior) prior.remove();
  const controls = card
    ? [...card.querySelectorAll(".decision-answer, .decision-note")]
    : [btnNode];
  for (const control of controls) control.disabled = true;
  try {
    await postJson(requestPath, note ? { answer, note } : { answer });
  } catch (error) {
    decisionAnswersInFlight.delete(flightKey);
    if (!visit.isCurrent()) return;
    for (const control of controls) control.disabled = false;
    const refusalDetail = error && error.body && typeof error.body.detail === "string"
      ? error.body.detail.trim()
      : "";
    const code = error && error.code ? error.code : "decision_answer_refused";
    const baseMessage = `[${code}] ${error.message || String(error)}`;
    const message = refusalDetail && refusalDetail !== baseMessage
      ? `${baseMessage}\n\n${refusalDetail}`
      : baseMessage;
    taskShared.taskState.decisionAnswerRefusals.set(flightKey, message);
    taskShared.taskState.decisionAnswerFocus = flightKey;
    // The owner judged the answer on fresh evidence; the answers this card
    // listed may no longer hold, so the next open reads them again.
    forgetDecisionDetail(task, requestId);
    taskShared.rerender(context);
    scheduleDecisionAnswerRefusalExpiry(flightKey, message, context);
    return;
  }
  decisionAnswersInFlight.delete(flightKey);
  if (!visit.isCurrent()) return;
  taskShared.taskState.decisionAnswerRefusals.delete(flightKey);
  forgetDecisionDetail(task, requestId);
  taskShared.taskState.taskActionNotice = `${task.id}: decision ${requestId} answered (${answer})`;
  forgetTaskDetailLoad(task);
  taskShared.notifyDecisionAnswered();
  await taskShared.refreshTasks(context);
}
