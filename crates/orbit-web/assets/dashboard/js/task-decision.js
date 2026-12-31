// Orbit dashboard decision cards: the open human decision request on a task as
// a summary, one button per option beside its consequence, and a note field.

import { captureWorkspaceVisit, el, fetchJson, formatDateTime, onWorkspaceChange, postJson, writeFailureText } from './common.js';
import * as taskShared from './task-shared.js';
import { forgetTaskDetailLoad } from './task-data.js';
import {
  actAnswerEffect,
  actAnswerLabel,
  actOutcomeNotice,
  answerReadOnlyNote,
  answerRefusal,
  buildActAccount,
  buildActRows,
  buildDecisionDetails,
  buildDecisionResumeHint,
  confirmActAnswer,
  closedDecisionLine,
  decisionDetailText,
  isStaleDecisionRefusal,
  recommendationMark,
  requestHasActs,
} from './decision-act.js';

// Long enough to read the recovery the refusal names, then gone on its own.
// Quick-action errors use the same window. Dismiss clears it sooner.
const DECISION_ANSWER_REFUSAL_MS = 180_000;

function openDecisions(task) {
  return Array.isArray(task.open_decisions) ? task.open_decisions : [];
}

// `open_decisions_error` marks a task whose unreadable pilot evidence prevented
// determining whether a pending pilot-admission decision is open.
export function openDecisionsUnavailable(task) {
  const error = task?.open_decisions_error;
  if (typeof error !== "string") return null;
  return error.trim() || "no reason reported";
}

export function buildOpenDecisionsUnavailableBadge(task) {
  const reason = openDecisionsUnavailable(task);
  if (reason === null) return [];
  const title = `Open decisions unavailable: ${reason}`;
  return [el("span", {
    class: "pill open-decisions-unavailable",
    "data-tone": "unknown",
    role: "img",
    "aria-label": title,
    title,
    text: "decisions unavailable",
  })];
}

export function buildOpenDecisionsUnavailableBanner(task) {
  const reason = openDecisionsUnavailable(task);
  if (reason === null) return null;
  const partial = openDecisions(task).length > 0;
  return el("section", {
    class: "task-attention warning open-decisions-unavailable",
    "aria-label": "Open decisions unavailable",
  }, [
    el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
    el("div", { class: "task-attention-content" }, [
      el("h3", {
        class: "task-attention-title",
        text: partial ? "Some open decisions unavailable" : "Open decisions unavailable",
      }),
      el("p", {
        class: "task-attention-body",
        text: partial
          ? `Pilot-backed decisions could not be determined because pilot evidence is unreadable: ${reason}`
          : `Open decisions could not be determined because pilot evidence is unreadable: ${reason}`,
      }),
    ]),
  ]);
}

// Board rows and the task panel carry decision summaries: `options_state:
// "deferred"` says the answers are not on the row. They come from the
// request's own read when the card renders, so a board read never
// waits on candidate, review or forge evidence. A summary without the marker
// comes from an older server and carries its options inline.
function optionsDeferred(request) {
  return request?.options_state === "deferred";
}

// An act request's card is Orbit's account of each call, which only the
// request's own read carries, so it always reads the request.
function isActRequest(request) {
  return request?.gate === "act_request";
}

function readsDetail(request) {
  return optionsDeferred(request) || isActRequest(request);
}

// One answer read at a time per request: `loading`, `loaded` (the
// request as the owner reads it now) or `error`. Keyed by workspace, task and
// request, so another host's or workspace's card never shows these answers.
// A load another load replaced, a workspace switch or a closed request
// retires its entry, and a response for a retired entry is dropped.
const decisionDetailLoads = new Map();
const dismissedClosedDecisions = new Set();
onWorkspaceChange(() => {
  decisionDetailLoads.clear();
  dismissedClosedDecisions.clear();
});

function decisionDetailKey(task, requestId) {
  return `${taskShared.taskDispatchIdentity(task)}:${requestId}`;
}

/// Read every card's answers again, after a write that may have changed them.
export function forgetDecisionDetails() {
  decisionDetailLoads.clear();
}

function forgetDecisionDetail(task, requestId) {
  decisionDetailLoads.delete(decisionDetailKey(task, requestId));
}

// Return the loading entry so a card built during a render can show it
// without re-entering the task renderer. Repaints share an in-flight read.
function loadDecisionDetail(task, requestId, context) {
  const key = decisionDetailKey(task, requestId);
  const current = decisionDetailLoads.get(key);
  if (current?.state === "loading") return current;
  const visit = captureWorkspaceVisit();
  const entry = { state: "loading" };
  decisionDetailLoads.set(key, entry);
  const path = visit.path(taskShared.taskWorkspacePath(
    task,
    `/api/decisions/${encodeURIComponent(requestId)}?task_id=${encodeURIComponent(task.id)}`,
  ));
  fetchJson(path).then((request) => {
    if (!request || request.id !== requestId || request.task_id !== task.id) {
      throw new Error("The decision read answered for another request.");
    }
    return { state: "loaded", request };
  }).catch((error) => ({
    state: "error",
    message: error?.message || String(error),
    code: error?.code || "",
    status: error?.status || 0,
  })).then((result) => {
    if (!visit.isCurrent() || decisionDetailLoads.get(key) !== entry) return;
    decisionDetailLoads.set(key, result);
    if ((result.state === "loaded" && result.request.state !== "open")
        || result.code === "request_not_found" || result.status === 404) {
      taskShared.taskState.decisionAnswerRefusals.delete(key);
    }
    taskShared.rerender(context);
  });
  return entry;
}

// The card's options from the full request read: each answer's id, label,
// consequence and risk tier, the checked recommendation marked and any
// unchecked selection attributed.
function detailOptions(request, answers = request.answers) {
  if (!Array.isArray(answers)) return [];
  return answers.map((answer) => {
    const mark = recommendationMark(request, answer);
    return {
      id: answer.id,
      label: answer.label,
      consequence: answer.consequence,
      risk_tier: answer.risk_tier,
      recommended: mark?.checked === true,
      recommendationNote: mark && !mark.checked ? mark.label : "",
    };
  });
}

function retryDecisionDetail(task, requestId, context) {
  const retry = el("button", { class: "action", type: "button", text: "Retry" });
  retry.addEventListener("click", (event) => {
    event.stopPropagation();
    loadDecisionDetail(task, requestId, context);
    taskShared.rerender(context);
  });
  return retry;
}

function dismissClosedDecisionCard(task, requestId, context) {
  const key = decisionDetailKey(task, requestId);
  dismissedClosedDecisions.add(key);
  forgetDecisionDetail(task, requestId);
  taskShared.taskState.decisionAnswerRefusals.delete(key);
  forgetTaskDetailLoad(task);
  taskShared.rerender(context);
  void taskShared.refreshTasks(context);
}

function closedDecisionNode(task, requestId, text, context) {
  const dismiss = el("button", {
    class: "action",
    type: "button",
    text: "Dismiss",
    "aria-description": "Remove this closed decision card",
  });
  dismiss.addEventListener("click", (event) => {
    event.stopPropagation();
    dismissClosedDecisionCard(task, requestId, context);
  });
  return el("div", { class: "decision-pending decision-closed-row", role: "status" }, [
    el("span", { class: "decision-closed-text", text }),
    dismiss,
  ]);
}

function deferredOptionsState(task, request, load, context) {
  if (load.state === "loaded") {
    const unverified = load.request.derived_answers?.state === "unavailable";
    if (load.request.state === "open" && !unverified) return { options: detailOptions(load.request) };
    if (load.request.state === "open") {
      // The owner could not read the evidence some answers depend on: the
      // stored answers stay answerable, the rest wait for Retry.
      return {
        options: detailOptions(load.request),
        notice: el("div", { class: "decision-pending" }, [
          el("p", { class: "action-error", role: "alert", text: `Some answers could not be checked: ${load.request.derived_answers.reason || "evidence unavailable"}` }),
          retryDecisionDetail(task, request.id, context),
        ]),
      };
    }
    return { node: closedDecisionNode(task, request.id, closedDecisionLine(load.request.state, load.request.superseded_reason), context) };
  }
  if (load.state === "loading") {
    return { node: el("div", { class: "decision-pending", role: "status", text: "Loading answers…" }) };
  }
  if (load.code === "request_not_found" || load.status === 404) {
    return { node: closedDecisionNode(task, request.id, "This decision is no longer open.", context) };
  }
  return {
    node: el("div", { class: "decision-pending" }, [
      el("p", { class: "action-error", role: "alert", text: `Answers unavailable: ${load.message}` }),
      retryDecisionDetail(task, request.id, context),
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

// What a request without a summary of its own asks, by gate.
const GATE_QUESTION = {
  block_triage: "What should happen to this blocked task?",
  pilot_admission: "Should this task run although its pilot holds it?",
  proposed_approval: "Approve this proposed task?",
  review_approval: "Approve this reviewed work?",
};

function decisionQuestion(task, request) {
  if (request.summary) return request.summary;
  if (request === blockDecision(task) && task.block?.reason) return task.block.reason;
  return GATE_QUESTION[request.gate] || "Which option should Orbit apply?";
}

// The task's open requests, the one that expires first leading.
export function decisionsByUrgency(task) {
  const expiry = (request) => Date.parse(request.expires_at) || Infinity;
  return openDecisions(task)
    .filter((request) => !dismissedClosedDecisions.has(decisionDetailKey(task, request.id)))
    .sort((a, b) => expiry(a) - expiry(b) || 0);
}

// Open revision-bound requests already reflect supersession on the server.
export function approvalDecision(task) {
  if (task.status !== "proposed" && task.status !== "review") return null;
  return openDecisions(task).find(request => request.binding?.kind === "task_revision") || null;
}

// The open block decision on a blocked task: final recovery's decision card.
export function blockDecision(task) {
  if (task.status !== "blocked") return null;
  return openDecisions(task).find((request) => request.gate === "block_triage") || null;
}

// The open decision card on a proposed task a pilot warning holds: the pilot
// warning triage's summary and options.
export function pilotHoldDecision(task) {
  if (task.status !== "proposed" || approvalDecision(task)) return null;
  return openDecisions(task).find((request) => request.gate === "proposed_approval" && request.summary) || null;
}

// The person or part of Orbit that raised the request, from its full read.
function decisionAsker(request) {
  const asker = request?.raised_by || request?.filer || request?.actor?.label;
  return asker ? String(asker).replaceAll("_", " ") : "";
}

// Who asks and until when, under everything the answer needs. An act card
// already names its raiser beside the raiser's words.
function decisionFacts(request, load) {
  const read = load?.state === "loaded" ? load.request : request;
  const asker = isActRequest(request) ? "" : decisionAsker(read);
  return el("p", { class: "decision-facts" }, [
    asker ? el("span", { text: `Asked by ${asker}` }) : null,
    request.expires_at ? el("span", { text: `Expires ${formatDateTime(request.expires_at)}` }) : null,
    el("span", { class: "mono", text: request.id }),
  ]);
}

// Bring a task's first decision into view with its first choice, for the
// action bar's Answer. An act request opens on Orbit's account of its call,
// never on the control that makes it.
export function showFirstDecision(detail) {
  const section = detail.querySelector(".task-decision");
  if (!section) return;
  // The section leads the detail, so its top is the pane's own top: that keeps
  // it clear of the sticky head, whatever height the title gives it.
  const pane = section.closest(".task-detail-body");
  if (pane) pane.scrollTop = 0;
  section.querySelector(".decision-option")?.scrollIntoView({ block: "nearest" });
  section.focus({ preventScroll: true });
}

// One decision as a card: the question, one button per option beside its
// consequence with the recommended option first and marked, then the exact
// human action when only a person outside Orbit can resolve it, a note field,
// and who asks. An act card keeps its own order (`decision-act.js`): Orbit's
// account of each call, the raiser's words, then the press. A deferred
// summary loads its options when the card renders. Answering
// posts to the decisions API, which applies the option in core as the human
// writer — the same apply step as `orbit decision answer` — and the detail
// then re-reads the task, whose request now reads answered and drops out of
// `open_decisions`. A refusal stays on this card, including after the detail
// is rebuilt, until it is dismissed or it expires. The option id stays the
// submitted key.
export function buildDecisionCard(task, request, detail, context) {
  const card = el("div", { class: "decision-fields" });
  // Keyed by workspace as well as task, so a retained note never restores into
  // the same task ID and request in another workspace.
  card.dataset.key = `decision-${taskShared.taskDispatchIdentity(task)}-${request.id}`;
  card.dataset.requestId = request.id;
  // An act request's question is the raiser's: it shows with the raiser's
  // words, below Orbit's account of the calls.
  const act = isActRequest(request);
  if (!act) card.appendChild(el("p", { class: "decision-summary", text: decisionQuestion(task, request) }));
  const humanAction = request.human_action ? el("p", { class: "decision-human-action" }, [
    el("strong", { text: "Do this: " }),
    el("span", { text: request.human_action }),
  ]) : null;
  // An act's press runs its calls at once, so what to do first stays above it.
  if (act && humanAction) card.appendChild(humanAction);
  const finish = (...controls) => {
    const read = card.decisionDetailLoad?.request || request;
    card.decisionDetailText = decisionDetailText(read);
    // The section closes with the block's own Details, which hold this text too.
    const details = request === blockDecision(task) ? null : buildDecisionDetails(read);
    card.append(...[...controls, act ? null : humanAction, details, decisionFacts(request, card.decisionDetailLoad)].filter(Boolean));
    return card;
  };
  const refusalKey = decisionRefusalKey(task, request.id);
  // Created before the answer read, so a card still loading or failed for an
  // open request has the field a retained note restores into.
  const note = el("input", {
    class: "decision-note",
    type: "text",
    "aria-label": "Note recorded with the answer",
  });
  note.placeholder = "note / evidence (optional)";
  let listed;
  let actRequest = null;
  let readOnly = "";
  if (readsDetail(request)) {
    const load = decisionDetailLoads.get(decisionDetailKey(task, request.id))
      || loadDecisionDetail(task, request.id, context);
    card.decisionDetailLoad = load;
    const deferred = deferredOptionsState(task, request, load, context);
    if (deferred.node) {
      card.dataset.decisionRefusalHost = request.id;
      const refusal = taskShared.taskState.decisionAnswerRefusals.get(refusalKey);
      if (refusal) card.appendChild(decisionRefusalNode(refusalKey, refusal, context));
      // A closed request has no answer left to give, so its card keeps no note.
      return finish(deferred.node, load.state === "loaded" ? null : note);
    }
    listed = deferred.options;
    readOnly = answerRefusal(load.request);
    if (deferred.notice) card.appendChild(deferred.notice);
    const resumeHint = buildDecisionResumeHint(load.request);
    if (resumeHint) card.appendChild(resumeHint);
    if (requestHasActs(load.request)) {
      actRequest = load.request;
      card.appendChild(buildActAccount(actRequest));
    }
  } else {
    listed = detailOptions(request, request.options);
  }
  // Recommended first, stable for the rest (server order otherwise). An act
  // card keeps the raiser's order: the recommendation is the raiser's claim.
  const options = (Array.isArray(listed) ? [...listed] : [])
    .sort((a, b) => actRequest ? 0 : Number(Boolean(b.recommended)) - Number(Boolean(a.recommended)));
  if (!options.length) {
    return finish(humanAction ? null : el("div", { class: "decision-pending", role: "status", text: "Answer options are unavailable for this request." }));
  }
  const mutable = taskShared.canMutateTask(task) && !readOnly;
  card.appendChild(readOnly ? answerReadOnlyNote(readOnly) : note);
  card.dataset.decisionRefusalHost = request.id;
  const refusal = taskShared.taskState.decisionAnswerRefusals.get(refusalKey);
  if (refusal) card.appendChild(decisionRefusalNode(refusalKey, refusal, context));
  const list = el("div", { class: "decision-answers" });
  if (actRequest) {
    // One press answers: the card above is what the operator approves, and
    // the raiser's label and consequence are already shown as theirs.
    list.classList.add("decision-act-answers");
    for (const answer of options) {
      const btn = el("button", {
        class: actAnswerEffect(actRequest, answer)
          ? "action decision-answer act-approval" : "action decision-answer",
        type: "button",
        text: actAnswerLabel(actRequest, answer),
        "aria-description": readOnly || `Answer ${request.id} with option ${answer.id}; Orbit makes the option's calls at once`,
      });
      btn.disabled = !mutable;
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        if (!confirmActAnswer(actRequest, answer)) return;
        answerDecision(task, detail, request.id, String(answer.id), note.value.trim(), btn, context);
      });
      list.appendChild(btn);
    }
    card.appendChild(list);
    return finish();
  }
  for (const answer of options) {
    const answerId = String(answer.id);
    const option = el("div", { class: answer.recommended ? "decision-option recommended" : "decision-option" });
    const btn = el("button", {
      class: answer.recommended ? "action decision-answer primary" : "action decision-answer",
      type: "button",
      text: answer.label,
      "aria-description": readOnly || `Answer ${request.id} with option ${answerId}`,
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
    if (answer.recommended) {
      option.appendChild(el("span", { class: "decision-recommended", text: "Recommended" }));
    } else if (answer.recommendationNote) {
      option.appendChild(el("span", { class: "decision-recommended unchecked", text: answer.recommendationNote }));
    }
    option.appendChild(el("span", { class: "decision-consequence", text: answer.consequence }));
    list.appendChild(option);
  }
  // The choices come before the note that goes with them.
  card.append(list, ...card.querySelectorAll(":scope > .decision-note"));
  return finish();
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
    if (!open.has(card.dataset.requestId)) (card.closest(".task-decision") || card).remove();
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
          buildActRows(request),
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

// The act rows a press answered with, per task and request, shown on the
// task until they expire or are dismissed; the decision history keeps them.
const actOutcomes = new Map();
const actOutcomeTimers = new Map();
onWorkspaceChange(() => {
  for (const timer of actOutcomeTimers.values()) clearTimeout(timer);
  actOutcomeTimers.clear();
  actOutcomes.clear();
});

function showActOutcome(key, request, context) {
  clearTimeout(actOutcomeTimers.get(key));
  actOutcomes.set(key, request);
  actOutcomeTimers.set(key, setTimeout(() => {
    actOutcomeTimers.delete(key);
    if (actOutcomes.delete(key)) taskShared.rerender(context);
  }, DECISION_ANSWER_REFUSAL_MS));
}

function dismissActOutcome(key, context) {
  clearTimeout(actOutcomeTimers.get(key));
  actOutcomeTimers.delete(key);
  if (actOutcomes.delete(key)) taskShared.rerender(context);
}

function taskActOutcomes(task) {
  const prefix = `${taskShared.taskDispatchIdentity(task)}:`;
  return [...actOutcomes].filter(([key]) => key.startsWith(prefix));
}

// The rows of this task's latest presses: one block per request, each call
// and how it ended. Null when there is none to show.
export function buildActOutcomes(task, context) {
  const shown = taskActOutcomes(task);
  if (!shown.length) return null;
  return el("div", { class: "act-outcomes" }, shown.map(([key, request]) => {
    const dismiss = el("button", { class: "action", type: "button", text: "Dismiss", "aria-description": "Hide these results; the decision history keeps them" });
    dismiss.addEventListener("click", (event) => {
      event.stopPropagation();
      dismissActOutcome(key, context);
    });
    return el("div", { class: "act-outcome" }, [
      el("div", { class: "act-outcome-head" }, [
        el("span", { class: "act-outcome-title", text: `${request.id} · ${actOutcomeNotice(request)}` }),
        dismiss,
      ]),
      buildActRows(request),
    ]);
  }));
}

// One answer per request may be in flight: a second, contradictory POST
// would race the first and let arrival order pick the recorded answer.
const decisionAnswersInFlight = new Set();
const decisionRefusalTimers = new Map();
onWorkspaceChange(() => {
  for (const timer of decisionRefusalTimers.values()) clearTimeout(timer);
  decisionRefusalTimers.clear();
  decisionAnswersInFlight.clear();
});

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
  for (const [key, request] of taskActOutcomes(task)) parts.push(`${key}#acts=${JSON.stringify(request.resolution?.act_apply || null)}`);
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
  const visit = captureWorkspaceVisit();
  const timer = setTimeout(() => {
    if (!visit.isCurrent()) return;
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
    // Centred: at the nearest edge the pane's sticky head would cover it.
    requestAnimationFrame(() => node.scrollIntoView?.({ block: "center" }));
  }
  return node;
}

// Whether a card was built before its request's answer read last changed: a
// read that finished, failed or was retried since then makes the card stale.
export function decisionCardStale(task, request, card) {
  return card.decisionDetailLoad !== decisionDetailLoads.get(decisionDetailKey(task, request.id));
}

// A retained detail keeps its editors. Update each decision's refusal without
// replacing its controls; a stale card is rebuilt by refreshDecisionSections.
export function refreshDecisionAnswerFeedback(wrap, task, context) {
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
  let answered = null;
  try {
    answered = (await postJson(requestPath, note ? { answer, note } : { answer }))?.request || null;
  } catch (error) {
    if (!visit.isCurrent()) return;
    decisionAnswersInFlight.delete(flightKey);
    for (const control of controls) control.disabled = false;
    const refusalDetail = error && error.body && typeof error.body.detail === "string"
      ? error.body.detail.trim()
      : "";
    const code = error && error.code ? error.code : "decision_answer_refused";
    const baseMessage = writeFailureText(error, `[${code}] ${error.message || String(error)}`);
    const message = refusalDetail && refusalDetail !== baseMessage
      ? `${baseMessage}\n\n${refusalDetail}`
      : baseMessage;
    taskShared.taskState.decisionAnswerRefusals.set(flightKey, message);
    taskShared.taskState.decisionAnswerFocus = flightKey;
    // The owner judged the answer on fresh evidence; the answers this card
    // listed may no longer hold, so the rebuilt card reads them again. A lost
    // connection reads them when it returns.
    if (!error.unconfirmed) forgetDecisionDetail(task, requestId);
    taskShared.rerender(context);
    if (!isStaleDecisionRefusal(error)) scheduleDecisionAnswerRefusalExpiry(flightKey, message, context);
    return;
  }
  if (!visit.isCurrent()) return;
  decisionAnswersInFlight.delete(flightKey);
  taskShared.taskState.decisionAnswerRefusals.delete(flightKey);
  forgetDecisionDetail(task, requestId);
  const actOutcome = actOutcomeNotice(answered);
  if (actOutcome) showActOutcome(flightKey, answered, context);
  taskShared.taskState.taskActionNotice = actOutcome
    ? `${task.id}: decision ${requestId} approved; ${actOutcome}`
    : `${task.id}: decision ${requestId} answered with “${btnNode.textContent}”`;
  forgetTaskDetailLoad(task);
  taskShared.notifyDecisionAnswered();
  await taskShared.refreshTasks(context);
}
