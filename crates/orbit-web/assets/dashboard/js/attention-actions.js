// Orbit dashboard Work › Attention — item detail, direct operator presses,
// live decision and act cards, and cross-host endpoint routing.
// Pure vanilla JS, split into ES modules with no build step.

import {
  bindRunLink,
  captureWorkspaceVisit,
  copyWithFeedback,
  el,
  fetchJson,
  findRegisteredHost,
  findRegisteredHostByMachineId,
  formatAge,
  formatDateTime,
  getHost,
  getRegisteredHosts,
  hostWriteRefusal,
  postJson,
  pushScopedHash,
  registeredHostToken,
  statusPill,
  refusalText,
} from './common.js';
import { attentionSentence } from './attention-words.js';
import { confirmActPress } from './act-press.js';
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
  effectiveRecommended,
  isStaleDecisionRefusal,
  recommendationMark,
  requestHasActs,
  staleDecisionLine,
} from './decision-act.js';

export const SEVERITY_TONE = {
  critical: "danger",
  high: "danger",
  medium: "warning",
  low: "muted",
};

// Active next-step presses keyed by `<item.id>:<also ?? "primary">`.
const activePresses = new Set();
// Last press outcome per key: `{ state: "applied" | "refused", text }`.
const pressOutcomes = new Map();
// Live decision card loads keyed by `<item.id>:<decision_id>`.
const decisionLoads = new Map();
// In-flight decision answer presses keyed by `<item.id>:<decision_id>`.
const decisionAnswering = new Set();
// Last decision answer outcome or refusal keyed by `<item.id>:<decision_id>`.
const decisionOutcomes = new Map();
// Typed notes, so a redrawn card still holds one until its answer is accepted.
const decisionNotes = new Map();

// Dismissed cards whose decision request is no longer open (or absent),
// persisted so a dismissed closed card does not come back on the next refresh
// while a new episode or new open request still appears.
const DISMISSED_CLOSED_STORAGE_KEY = "orbit.dashboard.dismissedClosedCards.v1";
const dismissedClosedItems = loadDismissedClosedItems();

function loadDismissedClosedItems() {
  const map = new Map();
  try {
    const raw = window.localStorage?.getItem(DISMISSED_CLOSED_STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : null;
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      for (const [key, value] of Object.entries(parsed)) {
        if (value && typeof value === "object") map.set(key, value);
      }
    }
  } catch (_) {
    // Private browsing or unavailable storage falls back to in-memory map.
  }
  return map;
}

function saveDismissedClosedItems() {
  try {
    const entries = [...dismissedClosedItems.entries()].slice(-200);
    window.localStorage?.setItem(
      DISMISSED_CLOSED_STORAGE_KEY,
      JSON.stringify(Object.fromEntries(entries)),
    );
  } catch (_) {
    // Ignore storage quota or privacy-mode errors.
  }
}

function dismissedItemKey(item) {
  const host = item?.host?.machine_id || item?.host?.name || "local";
  return `${host}:${item?.id || ""}`;
}

/// Whether `item` was dismissed after its request closed (or without an open
/// request) and no newer episode or new open request has replaced it.
export function isDismissedClosedItem(item) {
  if (!item?.id) return false;
  const key = dismissedItemKey(item);
  const entry = dismissedClosedItems.get(key);
  if (!entry) return false;
  const since = item.since || null;
  const decisionId = item.refs?.decision_id || null;
  const sameEpisode = since === entry.since;
  const noNewerOpenRequest = !decisionId || decisionId === entry.decisionId;
  if (sameEpisode && noNewerOpenRequest) return true;
  dismissedClosedItems.delete(key);
  saveDismissedClosedItems();
  return false;
}

/// Dismiss a card whose request is no longer open (or absent) so it leaves the
/// view immediately and does not come back on the next refresh.
export function dismissClosedItem(item, hooks) {
  if (!item?.id) return;
  const key = dismissedItemKey(item);
  dismissedClosedItems.set(key, {
    since: item.since || null,
    decisionId: item.refs?.decision_id || null,
    fingerprint: item.fingerprint || null,
  });
  saveDismissedClosedItems();
  if (item.refs?.decision_id) {
    const decKey = decisionKey(item, item.refs.decision_id);
    decisionLoads.delete(decKey);
    decisionOutcomes.delete(decKey);
    decisionNotes.delete(decKey);
  }
  hooks.onDismissItem?.(item);
}

/// Whether `item` is a decision/blocked card with no open decision request, so
/// it can always be dismissed even without a decision card section.
export function canDismissCardWithoutOpenRequest(item) {
  return Boolean(
    item?.id
      && !item.refs?.decision_id
      && (item.kind === "blocked" || item.kind === "decision_open" || item.kind === "act_open"),
  );
}

export function resetAttentionActionState() {
  activePresses.clear();
  pressOutcomes.clear();
  decisionLoads.clear();
  decisionAnswering.clear();
  decisionOutcomes.clear();
  decisionNotes.clear();
}

/// Whether a press of the item's next step is under way.
export function isNextPressActive(item) {
  return activePresses.has(pressKey(item, null));
}

export function clearDecisionCardCache() {
  decisionLoads.clear();
}

export function formatAgeSeconds(seconds) {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return "";
  if (seconds < 60) return "<1m";
  const mins = Math.floor(seconds / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 48) return `${hours}h`;
  return `${Math.floor(hours / 24)}d`;
}

export function itemAgeText(item) {
  if (typeof item.age_seconds === "number" && Number.isFinite(item.age_seconds)) {
    return formatAgeSeconds(item.age_seconds);
  }
  if (item.since) return formatAge(item.since);
  return "";
}

// An act request (`act_open`, or `act_failed` once its pre-approved line failed)
// names its request first: the holder task is Orbit's auto-filed container, not work.
export function isActItem(item) {
  return item?.kind === "act_open" || item?.kind === "act_failed";
}

export function primaryRef(item) {
  const refs = item?.refs && typeof item.refs === "object" ? item.refs : {};
  const keys = isActItem(item)
    ? ["decision_id", "task_id", "notice_id", "friction_id", "run_id", "claim_id", "routine", "seat"]
    : ["task_id", "decision_id", "notice_id", "friction_id", "run_id", "claim_id", "routine", "seat"];
  for (const key of keys) {
    const val = refs[key];
    if (typeof val === "string" && val.trim()) return { key, value: val.trim() };
  }
  return null;
}

export function isWriteNext(next) {
  return Boolean(next && next.writes === true && typeof next.tool === "string" && next.tool.trim());
}

export function severityPill(severity) {
  const tone = SEVERITY_TONE[severity] || "muted";
  const pill = el("span", { class: "pill attention-severity", text: severity || "unknown" });
  pill.setAttribute("data-tone", tone);
  return pill;
}

/// Resolve the API base path for an action on `item`, targeting the host that
/// owns the item without ever chaining two `/api/on/` hops.
function resolveItemTarget(item) {
  const hostId = item?.host?.machine_id || "";
  const hostName = item?.host?.name || "";
  const wsId = item?.workspace?.id || "";
  const selectedHost = getHost();
  const registered = hostId ? findRegisteredHostByMachineId(hostId) : findRegisteredHost(hostName);
  if (registered) {
    if (registered.local) return { prefix: "", wsId, refusal: "" };
    return {
      prefix: `/api/on-id/${encodeURIComponent(registered.machine_id)}`,
      wsId,
      refusal: registered === findRegisteredHost(selectedHost) ? hostWriteRefusal() : "",
    };
  }
  if (!selectedHost && (!hostId || !getRegisteredHosts().length)) {
    return { prefix: "", wsId, refusal: "" };
  }
  return {
    prefix: null,
    wsId,
    refusal: `Host ${hostName || hostId} is not registered on the serving host`,
  };
}

/// Where a call about `item` goes: its own host and workspace, or a refusal.
export function itemEndpoint(item, route, extraParams = {}) {
  const target = resolveItemTarget(item);
  if (target.prefix === null) return { url: null, refusal: target.refusal };
  const params = new URLSearchParams();
  if (target.wsId) params.set("workspace", target.wsId);
  for (const [k, v] of Object.entries(extraParams)) {
    if (v != null && v !== "") params.set(k, String(v));
  }
  const qs = params.toString();
  const path = `${target.prefix}${target.prefix ? route.replace(/^\/api/, "") : route}`;
  return { url: qs ? `${path}?${qs}` : path, refusal: target.refusal };
}

/// The host selector for a link. Null selects the serving host; undefined
/// means the item's machine ID is absent from the loaded registry.
export function linkHostFor(item) {
  const hostId = item?.host?.machine_id || "";
  const hostName = item?.host?.name || "";
  const registered = hostId ? findRegisteredHostByMachineId(hostId) : findRegisteredHost(hostName);
  if (registered) return registeredHostToken(registered);
  if (!hostId) return getHost();
  return !getHost() && !getRegisteredHosts().length ? null : undefined;
}

/// Point `link` at `hash` in the item's own host and workspace.
export function bindItemNavLink(link, hash, item) {
  const host = linkHostFor(item);
  if (host === undefined) return link;
  const workspace = item?.workspace?.id || null;
  const params = new URLSearchParams();
  params.set("host", host || "");
  if (workspace) params.set("workspace", workspace);
  link.href = `?${params}${hash}`;
  link.addEventListener("click", (event) => {
    event.stopPropagation();
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    pushScopedHash(hash, { host, workspace });
  });
  return link;
}

function pressKey(item, alsoIndex) {
  return `${item.id}:${alsoIndex == null ? "primary" : alsoIndex}`;
}

function decisionKey(item, decisionId) {
  return `${item.id}:${decisionId}`;
}

/// Read the §3.1 card for `item`'s next step (or `also` alternative), open the
/// shared confirmation dialog (`confirmActPress`), and on Run make the call
/// once as the operator.
async function pressNext(item, alsoIndex, hooks) {
  const key = pressKey(item, alsoIndex);
  if (activePresses.has(key)) return;
  const cardEndpoint = itemEndpoint(
    item,
    `/api/attention/items/${encodeURIComponent(item.id)}/next`,
    { kind: item.kind, also: alsoIndex },
  );
  if (!cardEndpoint.url || cardEndpoint.refusal) return;
  const runEndpoint = itemEndpoint(
    item,
    `/api/attention/items/${encodeURIComponent(item.id)}/next/run`,
  );
  const visit = captureWorkspaceVisit();
  activePresses.add(key);
  pressOutcomes.delete(key);
  hooks.redrawDetail();
  const settle = (outcome) => {
    activePresses.delete(key);
    if (outcome) pressOutcomes.set(key, outcome);
    hooks.keepSelected(item.id, Boolean(outcome));
    hooks.redrawDetail();
  };
  let shown;
  try {
    shown = await fetchJson(cardEndpoint.url);
  } catch (error) {
    if (visit.isCurrent()) settle({
      state: "refused", text: refusalText(error), status: hooks.closedStatus?.(error),
    });
    return;
  }
  if (!visit.isCurrent()) return;
  const ref = primaryRef(item);
  const title = hooks.pressTitle?.(item, alsoIndex)
    || (ref ? `Run ${item.kind} action for ${ref.value}?` : `Run ${item.kind} action?`);
  const confirmed = await confirmActPress({ title, shown });
  if (!visit.isCurrent()) return;
  if (!confirmed) {
    settle(null);
    return;
  }
  let result;
  try {
    result = await postJson(runEndpoint.url, {
      kind: item.kind,
      also: alsoIndex,
      tool: shown.tool,
      input: shown.input,
      values: confirmed.values,
    });
  } catch (error) {
    if (visit.isCurrent()) settle({
      state: "refused", text: refusalText(error), status: hooks.closedStatus?.(error),
    });
    return;
  }
  if (!visit.isCurrent()) return;
  const tool = (result && result.tool) || shown.tool;
  settle({ state: "applied", text: `Applied: ${shown.command || tool}` });
  hooks.refresh();
}

/// Load a live decision or act request card for an item carrying `refs.decision_id`.
function ensureDecisionLoad(item, decisionId, hooks) {
  const key = decisionKey(item, decisionId);
  const outcome = decisionOutcomes.get(key);
  // The answer response is authoritative even while an older attention list
  // still carries the item during refresh.
  if (outcome?.state === "applied") {
    return outcome.request ? { state: "loaded", request: outcome.request } : { state: "answered" };
  }
  const existing = decisionLoads.get(key);
  if (existing) return existing;
  const endpoint = itemEndpoint(
    item,
    `/api/decisions/${encodeURIComponent(decisionId)}`,
    { task_id: item.refs?.task_id || "" },
  );
  if (!endpoint.url) {
    const failed = { state: "error", message: endpoint.refusal || "Host unreachable" };
    decisionLoads.set(key, failed);
    return failed;
  }
  const visit = captureWorkspaceVisit();
  const entry = { state: "loading" };
  decisionLoads.set(key, entry);
  fetchJson(endpoint.url)
    .then((request) => {
      if (!request || request.id !== decisionId) {
        throw new Error("The decision read answered for another request.");
      }
      return { state: "loaded", request };
    })
    .catch((error) => ({
      state: "error",
      message: error?.message || String(error),
      code: error?.code || "",
      status: error?.status || 0,
    }))
    .then((result) => {
      if (!visit.isCurrent() || decisionLoads.get(key) !== entry) return;
      decisionLoads.set(key, result);
      // A refusal kept while the answer's confirmation read failed is stale
      // once a later read finds the request closed or gone.
      const closed = result.state === "loaded"
        ? result.request.state !== "open"
        : result.code === "request_not_found" || result.status === 404;
      if (closed && decisionOutcomes.get(key)?.unconfirmed) decisionOutcomes.delete(key);
      hooks.redrawDetail();
    });
  return entry;
}

/// The open request of `item`, for a view that draws it itself: how its read
/// stands (`load`), what the last answer came to (`outcome`), whether an answer
/// is under way, and why this page may not answer, if it may not.
export function readDecision(item, hooks) {
  const key = decisionKey(item, item.refs.decision_id);
  const load = ensureDecisionLoad(item, item.refs.decision_id, hooks);
  return {
    load,
    outcome: decisionOutcomes.get(key) || null,
    answering: decisionAnswering.has(key),
    refusal: resolveItemTarget(item).refusal || (load.request ? answerRefusal(load.request) : "") || "",
  };
}

/// Read a request again whose last read failed.
export function rereadDecision(item, hooks) {
  decisionLoads.delete(decisionKey(item, item.refs.decision_id));
  ensureDecisionLoad(item, item.refs.decision_id, hooks);
  hooks.redrawDetail();
}

/// Send one answer to a request, with the note recorded beside it.
/// The caller refreshes after an applied answer.
export async function submitDecisionAnswer(item, request, answerId, noteText, hooks) {
  const key = decisionKey(item, request.id);
  if (decisionAnswering.has(key)) return { applied: false };
  const endpoint = itemEndpoint(
    item,
    `/api/decisions/${encodeURIComponent(request.id)}/answer`,
  );
  if (!endpoint.url || endpoint.refusal) return { applied: false };
  const visit = captureWorkspaceVisit();
  decisionAnswering.add(key);
  decisionOutcomes.delete(key);
  hooks.redrawDetail();
  try {
    const body = { answer: answerId };
    if (noteText) body.note = noteText;
    const response = await postJson(endpoint.url, body);
    if (!visit.isCurrent()) return { applied: false };
    const answered = response?.request || null;
    decisionAnswering.delete(key);
    decisionNotes.delete(key);
    decisionLoads.delete(key);
    const label = (request.answers || []).find((option) => option.id === answerId)?.label;
    decisionOutcomes.set(key, {
      state: "applied",
      request: answered,
      text: (answered && actOutcomeNotice(answered)) || `Answered ${request.id} with ${label ? `“${label}”` : `option ${answerId}`}`,
    });
    return { applied: true, request: answered };
  } catch (error) {
    if (!visit.isCurrent()) return { applied: false };
    decisionAnswering.delete(key);
    if (isStaleDecisionRefusal(error)) {
      // Reload the request to confirm whether it closed (`superseded`,
      // `expired`, `answered`, or gone) vs an open act whose bindings moved.
      const showEndpoint = itemEndpoint(
        item,
        `/api/decisions/${encodeURIComponent(request.id)}`,
        { task_id: item.refs?.task_id || "" },
      );
      let reloaded = null;
      let notFound = error.code === "request_not_found";
      let readFailure = showEndpoint.refusal || "Decision read unavailable";
      if (showEndpoint.url) {
        try {
          const fresh = await fetchJson(showEndpoint.url);
          if (fresh && fresh.id === request.id) reloaded = fresh;
        } catch (readError) {
          readFailure = readError?.message || String(readError);
          if (readError?.code === "request_not_found" || readError?.status === 404) {
            notFound = true;
          }
        }
      }
      if (!visit.isCurrent()) return { applied: false };
      if (reloaded && reloaded.state === "open") {
        // Still open (for example, an act request whose bindings moved).
        decisionLoads.set(key, { state: "loaded", request: reloaded });
        decisionOutcomes.set(key, { state: "refused", answer: answerId, text: refusalText(error), lost: error?.unconfirmed === true });
        hooks.redrawDetail();
        return { applied: false, refused: true };
      }
      if (!reloaded && !notFound) {
        decisionLoads.set(key, { state: "error", message: readFailure });
        decisionOutcomes.set(key, { state: "refused", text: refusalText(error), unconfirmed: true });
        hooks.redrawDetail();
        return { applied: false, refused: true };
      }
      const line = (reloaded?.state === "superseded" && reloaded?.superseded_reason)
        ? staleDecisionLine(error, reloaded.state, reloaded.superseded_reason)
        : hooks.closedStatus?.(error) || staleDecisionLine(error, reloaded?.state || "closed", reloaded?.superseded_reason);
      decisionLoads.set(
        key,
        reloaded ? { state: "loaded", request: reloaded } : { state: "closed", message: line },
      );
      decisionOutcomes.delete(key);
      hooks.onStaleDecision?.(item, line, reloaded);
      hooks.redrawDetail();
      hooks.refresh();
      return { applied: false };
    }
    decisionLoads.delete(key);
    const status = hooks.closedStatus?.(error);
    decisionOutcomes.set(key, {
      state: "refused", answer: answerId, text: status || refusalText(error),
      lost: error?.unconfirmed === true, neutral: Boolean(status),
    });
    hooks.redrawDetail();
    return { applied: false, refused: true };
  }
}

function decisionOutcomeNode(key, outcome, hooks) {
  const dismiss = el("button", { class: "doctor-copy", type: "button", text: "dismiss", "aria-description": "Hide this outcome" });
  dismiss.addEventListener("click", () => {
    decisionOutcomes.delete(key);
    hooks.redrawDetail();
  });
  const children = [
    el("div", { class: `doctor-outcome ${outcome.state}` }, [
      el("span", { class: "doctor-outcome-text", text: outcome.text }),
      dismiss,
    ]),
  ];
  const rows = outcome.request ? buildActRows(outcome.request) : null;
  if (rows) children.push(rows);
  const wrap = el("div", { class: "attention-decision-outcome" }, children);
  wrap.setAttribute("role", outcome.state === "refused" ? "alert" : "status");
  return wrap;
}

/// Whether the only answer of a request over a stopped task changes nothing: it
/// carries neither an option nor a call, which Orbit applies as "keep it stopped".
function keepsTaskStopped(request) {
  const answers = Array.isArray(request.answers) ? request.answers : [];
  return request.gate === "block_triage" && answers.length === 1 && !answers[0].option && !answers[0].acts?.length;
}

function closedDecisionNode(item, text, hooks) {
  const dismiss = el("button", {
    class: "action",
    type: "button",
    text: "Dismiss",
    "aria-description": "Remove this card from the list",
  });
  dismiss.addEventListener("click", (event) => {
    event.stopPropagation();
    dismissClosedItem(item, hooks);
  });
  return el("div", { class: "decision-pending decision-closed-row", role: "status" }, [
    el("span", { class: "decision-closed-text", text }),
    dismiss,
  ]);
}

function decisionCardSection(item, decisionId, hooks) {
  const key = decisionKey(item, decisionId);
  const loadState = ensureDecisionLoad(item, decisionId, hooks);
  const outcome = decisionOutcomes.get(key);
  const section = el("section", { class: "attention-decision", "aria-label": isActItem(item) ? "Act request" : "Decision request" });

  if (outcome) {
    section.appendChild(decisionOutcomeNode(key, outcome, hooks));
  }

  if (loadState.state === "loading") {
    section.appendChild(el("div", { class: "decision-pending", role: "status", text: "Loading decision card…" }));
    return section;
  }
  if (loadState.state === "closed") {
    section.appendChild(closedDecisionNode(item, loadState.message || "This decision is no longer open.", hooks));
    return section;
  }
  if (loadState.state === "error") {
    if (loadState.code === "request_not_found" || loadState.status === 404) {
      section.appendChild(closedDecisionNode(item, "This decision is no longer open.", hooks));
      return section;
    }
    const retry = el("button", { class: "action", type: "button", text: "Retry" });
    retry.addEventListener("click", () => {
      decisionLoads.delete(key);
      ensureDecisionLoad(item, decisionId, hooks);
      hooks.redrawDetail();
    });
    section.appendChild(el("div", { class: "decision-pending" }, [
      el("p", { class: "action-error", role: "alert", text: `Decision card unavailable: ${loadState.message}` }),
      retry,
    ]));
    return section;
  }

  const request = loadState.request;
  if (!request) return section;

  if (request.state !== "open") {
    section.appendChild(closedDecisionNode(item, closedDecisionLine(request.state, request.superseded_reason), hooks));
    const rows = buildActRows(request);
    if (rows && !outcome?.request) section.appendChild(rows);
    return section;
  }

  const card = el("div", { class: "decision-fields" });
  const details = buildDecisionDetails(request);
  const finish = () => {
    if (details) card.appendChild(details);
    section.appendChild(card);
    return section;
  };
  const hasActs = requestHasActs(request);
  if (!hasActs && request.summary) {
    card.appendChild(el("p", { class: "decision-summary", text: request.summary }));
  }
  if (request.human_action) {
    card.appendChild(el("p", { class: "decision-human-action" }, [
      el("strong", { text: "Do this: " }),
      el("span", { text: request.human_action }),
    ]));
  }
  const resumeHint = buildDecisionResumeHint(request);
  if (resumeHint) card.appendChild(resumeHint);
  if (request.derived_answers?.state === "unavailable") {
    card.appendChild(el("p", {
      class: "action-error",
      role: "alert",
      text: `Some answers could not be checked: ${request.derived_answers.reason || "evidence unavailable"}`,
    }));
  }
  if (hasActs) {
    card.appendChild(buildActAccount(request, {
      linkTask: (link, id) => bindItemNavLink(link, `#tasks?open=${encodeURIComponent(id)}`, item),
    }));
  }

  const rawAnswers = Array.isArray(request.answers) ? request.answers : [];
  const recommendedId = effectiveRecommended(request);
  const options = rawAnswers.map((answer) => {
    const mark = recommendationMark(request, answer);
    return {
      id: answer.id,
      label: answer.label,
      consequence: answer.consequence,
      recommended: recommendedId === String(answer.id),
      recommendationNote: mark && !mark.checked ? mark.label : "",
    };
  });
  if (!hasActs) {
    options.sort((a, b) => Number(Boolean(b.recommended)) - Number(Boolean(a.recommended)));
  }

  if (!options.length) {
    if (!request.human_action) {
      card.appendChild(el("div", { class: "decision-pending", role: "status", text: "Answer options are unavailable for this request." }));
    }
    return finish();
  }

  if (hooks.omitEmptyChoice && keepsTaskStopped(request)) return finish();

  const target = resolveItemTarget(item);
  const readOnly = answerRefusal(request);
  const refusal = target.refusal || readOnly;
  const disabled = Boolean(refusal) || target.prefix === null || decisionAnswering.has(key);
  const note = el("input", {
    class: "decision-note",
    type: "text",
    "aria-label": "Note recorded with the answer",
  });
  note.placeholder = "note / evidence (optional)";
  note.value = decisionNotes.get(key) || "";
  note.addEventListener("input", () => decisionNotes.set(key, note.value));
  card.appendChild(readOnly ? answerReadOnlyNote(readOnly) : note);

  const submit = async (answerId) => {
    const { applied } = await submitDecisionAnswer(item, request, answerId, note.value.trim(), hooks);
    if (applied) {
      hooks.redrawDetail();
      hooks.refresh();
    }
  };
  const list = el("div", { class: hasActs ? "decision-answers decision-act-answers" : "decision-answers" });
  if (hasActs) {
    for (const answer of options) {
      const btn = el("button", {
        class: actAnswerEffect(request, answer)
          ? "action decision-answer act-approval" : "action decision-answer",
        type: "button",
        text: decisionAnswering.has(key) ? "Applying…" : actAnswerLabel(request, answer),
        "aria-description": refusal
          ? `Disabled — ${refusal}`
          : `Answer ${request.id} with option ${answer.id}; Orbit makes the option's calls at once`,
      });
      btn.disabled = disabled;
      btn.addEventListener("click", () => {
        if (!confirmActAnswer(request, answer)) return;
        void submit(String(answer.id));
      });
      list.appendChild(btn);
    }
  } else {
    for (const answer of options) {
      const answerId = String(answer.id);
      const option = el("div", { class: answer.recommended ? "decision-option recommended" : "decision-option" });
      const btn = el("button", {
        class: answer.recommended ? "action decision-answer primary" : "action decision-answer",
        type: "button",
        text: answer.label || answerId,
        "aria-description": refusal
          ? `Disabled — ${refusal}`
          : `Answer ${request.id} with option ${answerId}`,
      });
      btn.disabled = disabled;
      btn.addEventListener("click", () => {
        const label = answer.label || answerId;
        if (typeof window.confirm === "function"
          && !window.confirm(`Answer this decision with “${label}”?${answer.consequence ? `\n\n${answer.consequence}` : ""}`)) {
          return;
        }
        void submit(answerId);
      });
      option.appendChild(btn);
      if (answer.recommended) {
        option.appendChild(el("span", { class: "decision-recommended", text: "Recommended" }));
      } else if (answer.recommendationNote) {
        option.appendChild(el("span", { class: "decision-recommended unchecked", text: answer.recommendationNote }));
      }
      if (answer.consequence) option.appendChild(el("span", { class: "decision-consequence", text: answer.consequence }));
      list.appendChild(option);
    }
  }
  card.appendChild(list);
  return finish();
}

function outcomeNode(key, outcome, hooks) {
  const dismiss = el("button", { class: "doctor-copy", type: "button", text: "dismiss", "aria-description": "Hide this outcome" });
  dismiss.addEventListener("click", () => {
    pressOutcomes.delete(key);
    hooks.redrawDetail();
  });
  const node = el("div", { class: `doctor-outcome ${outcome.status ? "neutral" : outcome.state}` }, [
    el("span", { class: "doctor-outcome-text", text: outcome.status || outcome.text }),
    dismiss,
  ]);
  node.setAttribute("role", outcome.state === "refused" && !outcome.status ? "alert" : "status");
  return node;
}

/// The latest outcome of a next-step press, if one has settled.
export function buildNextPressOutcome(item, alsoIndex, hooks) {
  const key = pressKey(item, alsoIndex);
  const outcome = pressOutcomes.get(key);
  return outcome ? outcomeNode(key, outcome, hooks) : null;
}

/// The button that makes the item's next step (or its `also` alternative):
/// reads the card, asks, and on Run makes the call once as the operator.
export function buildNextPressButton(item, next, alsoIndex, hooks, { label = "Run", className = "" } = {}) {
  const target = resolveItemTarget(item);
  const busy = activePresses.has(pressKey(item, alsoIndex));
  const run = el("button", {
    class: className || (alsoIndex == null ? "action ship attention-run" : "doctor-run"),
    type: "button",
    text: busy ? "Running…" : label,
    "aria-description": target.refusal
      ? `Run — ${target.refusal}`
      : `Show the ${next.tool} call this step makes, then make it as the operator`,
  });
  run.disabled = busy || Boolean(target.refusal) || target.prefix === null;
  run.addEventListener("click", () => { void pressNext(item, alsoIndex, hooks); });
  return run;
}

function nextActionBlock(item, next, alsoIndex, hooks) {
  const controls = [];

  if (next.command) {
    controls.push(el("code", { text: next.command }));
  }
  if (isWriteNext(next)) {
    controls.push(buildNextPressButton(item, next, alsoIndex, hooks, { label: hooks.pressLabel?.(next) }));
  } else if (next.command) {
    const copy = el("button", {
      class: "doctor-copy",
      type: "button",
      text: "copy",
      "aria-label": `Copy command ${next.command}`,
      "aria-description": `Copy: ${next.command}`,
    });
    copy.setAttribute("aria-live", "polite");
    copy.addEventListener("click", () => copyWithFeedback(copy, next.command));
    controls.push(copy);
  }

  const children = [];
  if (next.summary) {
    children.push(el("div", { class: "attention-next-summary", text: next.summary }));
  }
  if (controls.length) {
    children.push(el("div", { class: "attention-command-row" }, controls));
  }
  const outcome = buildNextPressOutcome(item, alsoIndex, hooks);
  if (outcome) children.push(outcome);
  return el("div", { class: alsoIndex == null ? "attention-next-primary" : "attention-next-also-item" }, children);
}

function subjectLinks(item, omitKeys = null) {
  const refs = item?.refs && typeof item.refs === "object" ? item.refs : {};
  const links = [];
  const host = linkHostFor(item);
  if (host === undefined) return links;
  const workspace = item?.workspace?.id || null;
  const skip = (key, id) => omitKeys && omitKeys.has(`${key}:${id}`);

  if (typeof refs.task_id === "string" && refs.task_id.trim()) {
    const id = refs.task_id.trim();
    if (!skip("task_id", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindItemNavLink(a, `#tasks/${encodeURIComponent(id)}`, item);
      links.push(a);
    }
  }
  if (typeof refs.run_id === "string" && refs.run_id.trim()) {
    const id = refs.run_id.trim();
    if (!skip("run_id", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindRunLink(a, id, { host, workspace });
      links.push(a);
    }
  }
  if (typeof refs.decision_id === "string" && refs.decision_id.trim()) {
    const id = refs.decision_id.trim();
    if (!skip("decision_id", id)) {
      if (typeof refs.task_id === "string" && refs.task_id.trim()) {
        const a = el("a", { class: "attention-link mono", text: id });
        bindItemNavLink(a, `#tasks/${encodeURIComponent(refs.task_id.trim())}`, item);
        links.push(a);
      } else {
        links.push(el("span", { class: "mono attention-ref-plain", text: id }));
      }
    }
  }
  if (typeof refs.notice_id === "string" && refs.notice_id.trim()) {
    const id = refs.notice_id.trim();
    if (!skip("notice_id", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindItemNavLink(a, "#tasks?dock=notices", item);
      links.push(a);
    }
  }
  if (typeof refs.friction_id === "string" && refs.friction_id.trim()) {
    const id = refs.friction_id.trim();
    if (!skip("friction_id", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindItemNavLink(a, `#knowledge/frictions/${encodeURIComponent(id)}`, item);
      links.push(a);
    }
  }
  if (typeof refs.routine === "string" && refs.routine.trim()) {
    const id = refs.routine.trim();
    if (!skip("routine", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindItemNavLink(a, "#operations/routines", item);
      links.push(a);
    }
  }
  if (typeof refs.seat === "string" && refs.seat.trim()) {
    const id = refs.seat.trim();
    if (!skip("seat", id)) {
      const a = el("a", { class: "attention-link mono", text: id });
      bindItemNavLink(a, "#tasks/residents", item);
      links.push(a);
    }
  }
  if (item.kind === "host_unhealthy" && item.detail?.cause === "doctor" && workspace) {
    const a = el("a", { class: "attention-link", text: "Open Doctor" });
    bindItemNavLink(a, "#diagnostics/doctor", item);
    links.push(a);
  }
  return links;
}

function sharedRefKeys(item) {
  const refs = item?.refs && typeof item.refs === "object" ? item.refs : {};
  const keys = new Set();
  for (const key of ["task_id", "run_id", "decision_id", "notice_id", "friction_id", "routine", "seat"]) {
    const val = refs[key];
    if (typeof val === "string" && val.trim()) keys.add(`${key}:${val.trim()}`);
  }
  return keys;
}

function factRow(label, value, { mono = false } = {}) {
  const dd = el("dd", { class: mono ? "attention-fact-value mono" : "attention-fact-value" });
  if (value instanceof Node) dd.appendChild(value);
  else dd.textContent = value;
  return el("div", { class: "attention-fact" }, [
    el("dt", { class: "attention-fact-label", text: label }),
    dd,
  ]);
}

function nextBlock(item, hasDecision, hooks) {
  if (!item.next) return null;
  const also = Array.isArray(item.next.also) ? item.next.also : [];
  // When the live decision/act card is already shown above, keep the CLI
  // command quiet and omit redundant `decision answer` CLI duplicates.
  const visibleAlso = hasDecision
    ? also
      .map((entry, index) => ({ entry, index }))
      .filter(({ entry }) => !String(entry?.command || "").includes(" decision answer "))
    : also.map((entry, index) => ({ entry, index }));
  return el("div", { class: "attention-next" }, [
    el("span", { class: "attention-next-label", text: "Next step" }),
    el("div", { class: "attention-next-body" }, [
      nextActionBlock(item, item.next, null, hooks),
      ...visibleAlso.map(({ entry, index }) => nextActionBlock(item, entry, index, hooks)),
    ]),
  ]);
}

/// The parts of an item's detail, for a view to place: `head` (severity, kind,
/// age), `facts`, `reason` (null when the card holds it), `decision` (the live
/// card, or null) and `next`.
function attentionReasonText(item, hasDecision) {
  if (isActItem(item)) {
    if (hasDecision) return "";
    return String(item.detail?.question || "").trim() || attentionSentence(item);
  }
  const raw = String((typeof item.reason_full === "string" && item.reason_full) || item.reason || "").trim();
  if (!raw) return "";
  if (item.kind === "decision_open" && item.detail?.gate === "agent_request") {
    return `The agent writes: “${raw}”`;
  }
  if (item.kind === "decision_open" && item.detail?.gate === "plugin_request") {
    const plugin = item.detail?.plugin;
    return `${plugin ? `The ${plugin} plugin` : "The plugin"} writes: “${raw}”`;
  }
  return raw;
}

export function buildAttentionDetailParts(item, hooks) {
  const age = itemAgeText(item);
  const wsLabel = item.workspace?.name && item.workspace?.id && item.workspace.name !== item.workspace.id
    ? `${item.workspace.name} (${item.workspace.id})`
    : item.workspace?.name || item.workspace?.id || "Host-level";
  const hostLabel = item.host?.name || item.host?.machine_id || "-";
  const links = subjectLinks(item);
  const hasDecision = Boolean(item.refs?.decision_id && typeof item.refs.decision_id === "string");

  const head = el("div", { class: "attention-detail-head" }, [
    severityPill(item.severity),
    el("h3", { class: "attention-detail-kind mono", text: item.kind || "-" }),
    age
      ? el("span", {
        class: "attention-detail-age mono",
        text: `age ${age}`,
        title: item.since ? `Since ${formatDateTime(item.since, { seconds: true })}` : "",
      })
      : null,
  ]);

  const facts = [
    factRow("Host", hostLabel, { mono: true }),
    factRow("Workspace", wsLabel),
  ];
  if (item.task && !isActItem(item)) {
    const taskNode = el("span", { class: "attention-task-summary" }, [
      statusPill(item.task.status),
      el("span", { text: item.task.title || "" }),
    ]);
    facts.push(factRow("Task", taskNode));
  }
  if (links.length) {
    const linkList = el("span", { class: "attention-links" });
    links.forEach((node, index) => {
      if (index > 0) linkList.append(document.createTextNode(", "));
      linkList.append(node);
    });
    facts.push(factRow("Open", linkList));
  }
  if (item.expires_at) {
    facts.push(factRow("Expires", formatDateTime(item.expires_at), { mono: true }));
  }

  const decision = hasDecision ? decisionCardSection(item, item.refs.decision_id, hooks) : null;
  const reasonText = attentionReasonText(item, hasDecision);
  return {
    head,
    facts: el("dl", { class: "attention-facts" }, facts),
    // A card that says the exact finding under its Details needs no copy above it.
    reason: !reasonText || decision?.querySelector(".decision-details")
      ? null
      : el("p", { class: "attention-reason", text: reasonText }),
    decision,
    next: nextBlock(item, hasDecision, hooks),
  };
}

/// Detail block for a secondary condition grouped under a task's lead row,
/// omitting host, workspace, task and link facts already shown on `primary`.
export function buildSecondaryAttentionDetail(item, primary, headline, hooks) {
  const age = itemAgeText(item);
  const head = el("div", { class: "attention-other-head" }, [
    severityPill(item.severity),
    el("h4", { class: "attention-other-kind mono", text: item.kind || "-" }),
    age
      ? el("span", {
        class: "attention-detail-age mono",
        text: `age ${age}`,
        title: item.since ? `Since ${formatDateTime(item.since, { seconds: true })}` : "",
      })
      : null,
  ]);

  const facts = [];
  const hostId = item.host?.machine_id || item.host?.name || "";
  const primaryHostId = primary?.host?.machine_id || primary?.host?.name || "";
  if (hostId && hostId !== primaryHostId) {
    facts.push(factRow("Host", item.host?.name || item.host?.machine_id || "-", { mono: true }));
  }
  const wsId = item.workspace?.id || item.workspace?.name || "";
  const primaryWsId = primary?.workspace?.id || primary?.workspace?.name || "";
  if (wsId && wsId !== primaryWsId) {
    const wsLabel = item.workspace?.name && item.workspace?.id && item.workspace.name !== item.workspace.id
      ? `${item.workspace.name} (${item.workspace.id})`
      : item.workspace?.name || item.workspace?.id || "Host-level";
    facts.push(factRow("Workspace", wsLabel));
  }
  const links = subjectLinks(item, primary ? sharedRefKeys(primary) : null);
  if (links.length) {
    const linkList = el("span", { class: "attention-links" });
    links.forEach((node, index) => {
      if (index > 0) linkList.append(document.createTextNode(", "));
      linkList.append(node);
    });
    facts.push(factRow("Open", linkList));
  }
  if (item.expires_at) {
    facts.push(factRow("Expires", formatDateTime(item.expires_at), { mono: true }));
  }

  const hasDecision = Boolean(item.refs?.decision_id && typeof item.refs.decision_id === "string");
  const decision = hasDecision ? decisionCardSection(item, item.refs.decision_id, hooks) : null;
  const reasonText = attentionReasonText(item, hasDecision);
  const showReason = !decision?.querySelector(".decision-details")
    && Boolean(reasonText)
    && reasonText !== String(headline || "").trim();

  return el("div", { class: "attention-other" }, [
    head,
    headline ? el("p", { class: "attention-other-sentence", text: headline }) : null,
    facts.length ? el("dl", { class: "attention-facts" }, facts) : null,
    showReason ? el("p", { class: "attention-reason", text: reasonText }) : null,
    decision,
    nextBlock(item, hasDecision, hooks),
  ].filter(Boolean));
}

export function buildAttentionDetail(item, hooks) {
  const { head, facts, reason, decision, next } = buildAttentionDetailParts(item, hooks);
  const dismiss = canDismissCardWithoutOpenRequest(item)
    ? el("div", { class: "attention-dismiss-row" }, [
      (() => {
        const btn = el("button", {
          class: "action",
          type: "button",
          text: "Dismiss",
          "aria-description": "Remove this card from the list",
        });
        btn.addEventListener("click", (event) => {
          event.stopPropagation();
          dismissClosedItem(item, hooks);
        });
        return btn;
      })(),
    ])
    : null;
  return [head, facts, reason, decision, next, dismiss].filter(Boolean);
}
