// Orbit dashboard Work › Attention (operator acts §9, stage 6).
// Pure vanilla JS, split into ES modules with no build step.
//
// Renders `GET /api/attention`: the same items, kinds, severities, reasons and
// order that `orbit attention` returns for the selected host and workspace
// scope, including other registered hosts. Adds no rules of its own. A row says
// what happened in the words of For you; the item's reason is in its detail.
//
// The attention read can take ~25 s against a 20 s federated budget, so this
// page never polls on a short timer: it reads once on open for the current
// visit and on explicit Refresh, keeping the last good list visible while a
// refresh runs and showing how old it is. Unreachable, slow or degraded hosts
// are shown explicitly with their reason, and "Nothing needs attention" appears
// only when every host answered cleanly.

import {
  captureWorkspaceVisit,
  el,
  formatAge,
  formatDateTime,
  getWorkspace,
  isAggregateView,
  onWorkspaceChange,
  pinnedInfoHint,
  setBadgeDescription,
  setRailCountText,
  syncNodes, readFailureWords,
  workspaceDisplayName,
} from './common.js';
import {
  buildAttentionDetail,
  buildSecondaryAttentionDetail,
  clearDecisionCardCache,
  isActItem,
  isDismissedClosedItem,
  isWriteNext,
  itemAgeText,
  primaryRef,
  resetAttentionActionState,
  severityPill,
} from './attention-actions.js';
import {
  attentionHeldAlsoText,
  attentionPreventsStart,
  attentionRowText,
} from './attention-words.js';
import { phoneRows } from './list-row.js';

const $ = (id) => document.getElementById(id);

// Leave room for a 25 s owner read, the 20 s federated budget, and a first-hop
// SSH forward (bounded at 60 s server-side).
const ATTENTION_TIMEOUT_MS = 75_000;

// Matches the `.attention-triage` breakpoint in health.css.
const NARROW_LAYOUT = window.matchMedia("(max-width: 900px)");

const PANEL_HINT = "Lists the exact items `orbit attention` returns for this scope, including registered hosts, grouping multiple conditions for the same task into one entry. Reads on open and on Refresh, never on a short timer. Write actions open the call card and run once as the operator.";

const SEVERITY_ORDER = ["critical", "high", "medium", "low"];

// The last good envelope for the current host/workspace visit.
let current = null;
// The last read failure for the current visit (kept beside `current` if a
// refresh fails after an earlier good read).
let failure = null;
// In-flight read for the current visit.
let running = null;
// When the last read of the current visit ended, well or not.
let settledAt = 0;
// Monotonic sequence number for out-of-order response fencing.
let issued = 0;
// Currently selected group key, or null for default (first row on desktop,
// none on narrow screens).
let selectedKey = null;
// Grouped rows by group key for the current response.
let groupsByKey = new Map();
// Maps any condition item id to its owning group key.
let groupKeyByItemId = new Map();
// One-line transient status when a stale decision card closes or goes away.
let staleNotice = null;
let staleNoticeTimer = null;
const STALE_NOTICE_MS = 15_000;

function clearAttentionNotice() {
  clearTimeout(staleNoticeTimer);
  staleNoticeTimer = null;
  if (staleNotice !== null) {
    staleNotice = null;
    renderBody();
  }
}

function showAttentionNotice(item, line) {
  const prefix = item?.refs?.task_id ? `${item.refs.task_id}: ` : "";
  staleNotice = `${prefix}${line}`;
  clearTimeout(staleNoticeTimer);
  staleNoticeTimer = setTimeout(() => {
    staleNoticeTimer = null;
    staleNotice = null;
    renderBody();
  }, STALE_NOTICE_MS);
  renderBody();
}

function attentionNoticeNode(text) {
  const dismiss = el("button", {
    class: "doctor-copy",
    type: "button",
    text: "dismiss",
    "aria-description": "Hide this notice",
  });
  dismiss.addEventListener("click", clearAttentionNotice);
  const node = el("div", { class: "for-you-notice", role: "status" }, [
    el("span", { class: "for-you-notice-text", text }),
    dismiss,
  ]);
  node.dataset.key = "attention-notice";
  node.dataset.hash = text;
  return node;
}

// Views that show the same read (For you) repaint with this page.
const readListeners = new Set();

/// Run `listener` after each repaint of the shared attention read. `redraw` is
/// true when a press, an answer or a decision load changed an item's detail.
export function onAttentionRead(listener) {
  readListeners.add(listener);
}

function tellReadListeners({ redraw = false } = {}) {
  for (const listener of readListeners) listener({ redraw });
}

/// The shared read for the current visit: the last good envelope (or null),
/// when it arrived, the last failure (or null), and whether a read runs.
export function attentionRead() {
  const good = visitIsCurrent(current) ? current : null;
  return {
    body: good ? good.body : null,
    receivedAt: good ? good.receivedAt : null,
    failure: failure && failure.visit.isCurrent() ? failure : null,
    busy: Boolean(running && running.visit.isCurrent()),
  };
}

onWorkspaceChange(() => {
  current = null;
  failure = null;
  running = null;
  selectedKey = null;
  groupsByKey = new Map();
  groupKeyByItemId = new Map();
  clearTimeout(staleNoticeTimer);
  staleNoticeTimer = null;
  staleNotice = null;
  resetAttentionActionState();
  setAttentionRailCount(null);
  tellReadListeners();
});

function visitIsCurrent(entry) {
  return Boolean(entry && entry.visit.isCurrent());
}

function attentionScopeQuery() {
  if (isAggregateView()) return "?workspace=all";
  const ws = getWorkspace();
  return ws ? `?workspace=${encodeURIComponent(ws)}` : "?workspace=all";
}

/// One attention read: `{ body }`, or `{ unavailable: true }` on a host
/// without the route. Rejects with the server's message.
export async function requestAttention(visit, query = attentionScopeQuery()) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), ATTENTION_TIMEOUT_MS);
  try {
    const res = await fetch(visit.path(`/api/attention${query}`), {
      headers: { accept: "application/json" },
      signal: controller.signal,
    });
    const text = await res.text();
    let body = null;
    try {
      body = text ? JSON.parse(text) : null;
    } catch (_) {
      body = null;
    }
    if (res.ok) return { body };
    const message = body && typeof body.error === "string" ? body.error.trim() : "";
    if (res.status === 404 && !message) return { unavailable: true };
    const error = new Error(message || `/api/attention: HTTP ${res.status}`);
    error.status = res.status;
    if (body && typeof body.code === "string") error.code = body.code;
    throw error;
  } catch (error) {
    if (controller.signal.aborted) {
      throw new Error(`attention did not answer within ${ATTENTION_TIMEOUT_MS / 1000} seconds`);
    }
    throw error;
  } finally {
    clearTimeout(timeout);
  }
}

function supersedes(seq, mode, shown) {
  if (seq > shown.after) return true;
  return mode === "refresh" && (shown.mode !== "refresh" || seq > shown.seq);
}

function adopt(visit, seq, mode, body) {
  current = { visit, body, seq, mode, after: issued, receivedAt: Date.now() };
}

async function load(mode) {
  const visit = captureWorkspaceVisit();
  if (running && running.visit.isCurrent() && (mode !== "refresh" || running.mode === "refresh")) {
    return running.promise;
  }
  const entry = { visit, mode };
  const seq = ++issued;
  const settles = () => visit.isCurrent() && (!visitIsCurrent(current) || supersedes(seq, mode, current));
  entry.promise = (async () => {
    try {
      const result = await requestAttention(visit);
      if (!settles()) return;
      if (result.unavailable) {
        current = null;
        failure = { visit, unavailable: true };
      } else if (result.body && Array.isArray(result.body.items)) {
        if (mode === "refresh") clearDecisionCardCache();
        adopt(visit, seq, mode, result.body);
        failure = null;
      } else {
        failure = { visit, message: "the server returned no attention envelope" };
      }
    } catch (error) {
      if (!settles()) return;
      // `fetch` rejects with a TypeError when no answer came at all.
      failure = { visit, message: error.message || String(error), unanswered: error instanceof TypeError };
    } finally {
      if (visit.isCurrent()) settledAt = Date.now();
      if (running === entry) running = null;
      if (visit.isCurrent()) renderAttention();
    }
  })();
  running = entry;
  renderAttention();
  return entry.promise;
}

/// Called when the Attention view opens or on a dashboard tick while it is
/// open: reads once for this visit, and on subsequent ticks only repaints the
/// age of the last good read so a 25 s attention read is never polled. A view
/// people leave open can pass `rereadAfterMs` to read again once that old.
export function openAttention({ rereadAfterMs = Infinity } = {}) {
  const settled = visitIsCurrent(current) || (failure && failure.visit.isCurrent());
  if (settled && Date.now() - settledAt < rereadAfterMs) {
    renderMeta();
    return Promise.resolve();
  }
  return load("open");
}

/// Explicit Refresh button (and post-action refresh). Keeps the last good list
/// visible while the refresh runs.
export function refreshAttention() {
  return load("refresh");
}

function plural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

export function hostsOf(body) {
  return Array.isArray(body?.hosts) ? body.hosts : [];
}

export function acknowledgedOf(body) {
  return Array.isArray(body?.acknowledged) ? body.acknowledged : [];
}

export function unansweredHosts(body) {
  return hostsOf(body).filter((host) => host && host.reachability !== "reachable");
}

/// Every degraded host or source reported by the read, combining `degraded[]`
/// with any non-reachable entry in `hosts[]` that lacks its own degraded row.
export function degradedEntries(body) {
  const raw = Array.isArray(body?.degraded) ? body.degraded : [];
  const entries = raw.map((entry) => ({
    scope: String(entry?.scope || ""),
    kind: String(entry?.kind || ""),
    code: String(entry?.code || "degraded"),
    message: String(entry?.message || "Source could not be read"),
    subject: entry?.subject ? String(entry.subject) : "",
    awaits: entry?.awaits,
  }));
  for (const host of unansweredHosts(body)) {
    const scopeName = `host:${host.name || host.machine_id}`;
    const alreadyListed = entries.some((entry) =>
      entry.scope === scopeName
      || entry.scope === `host:${host.machine_id}`
      || (host.name && entry.scope.toLowerCase() === `host:${host.name.toLowerCase()}`),
    );
    if (!alreadyListed) {
      entries.push({
        scope: scopeName,
        kind: "host_unhealthy",
        code: String(host.reachability || "unreachable"),
        message: `Host ${host.name || host.machine_id} did not answer (${host.reachability || "unreachable"})`,
        subject: "",
      });
    }
  }
  return entries;
}

function allHostsAnswered(body) {
  return degradedEntries(body).length === 0
    && unansweredHosts(body).length === 0
    && acknowledgedOf(body).length === 0;
}

function severityRank(item) {
  const index = SEVERITY_ORDER.indexOf(item?.severity);
  return index === -1 ? SEVERITY_ORDER.length : index;
}

/// Group items that refer to the same task into one list entry headed by the
/// most severe condition (preserving server order on ties). The one exception:
/// when the group holds `held_ready` and a condition that prevents the task from
/// starting (`attentionPreventsStart`), every such condition sorts ahead of the
/// rest, so a medium `pilot_hold` can head a high `held_ready`. Within each of
/// those two categories, severity and then server order decide. The API still
/// returns one item per condition; this order is view only. Act requests stay
/// separate because their task ref is an auto-filed container, and host health
/// items stay separate per host.
function attentionGroupKey(item) {
  const taskId = typeof item?.refs?.task_id === "string" ? item.refs.task_id.trim() : "";
  if (taskId && !isActItem(item)) return `task:${item.workspace?.id || ""}:${taskId}`;
  return `item:${item.id}`;
}

function groupAttentionItems(items) {
  const groups = new Map();
  items.forEach((item, index) => {
    const key = attentionGroupKey(item);
    let group = groups.get(key);
    if (!group) {
      group = { key, members: [] };
      groups.set(key, group);
    }
    group.members.push({ item, index });
  });
  const entries = [];
  for (const group of groups.values()) {
    const heldReadyWithStartPreventer = group.members.some(({ item }) => item.kind === "held_ready")
      && group.members.some(({ item }) => attentionPreventsStart(item));
    group.members.sort((a, b) => {
      if (heldReadyWithStartPreventer) {
        const aPreventsStart = attentionPreventsStart(a.item);
        const bPreventsStart = attentionPreventsStart(b.item);
        if (aPreventsStart !== bPreventsStart) return aPreventsStart ? -1 : 1;
      }
      return severityRank(a.item) - severityRank(b.item) || a.index - b.index;
    });
    const [lead, ...others] = group.members;
    entries.push({
      key: group.key,
      lead: lead.item,
      leadIndex: lead.index,
      leadRank: severityRank(lead.item),
      others: others.map((member) => member.item),
      items: group.members.map((member) => member.item),
    });
  }
  entries.sort((a, b) => a.leadRank - b.leadRank || a.leadIndex - b.leadIndex);
  return entries;
}

function conditionSummary(items, rowCount, counts) {
  const truncated = Boolean(counts?.truncated);
  if (truncated && Number.isFinite(counts?.matching)) {
    return `${items.length} of ${counts.matching} conditions`;
  }
  if (truncated) return `${plural(items.length, "condition")} (not all loaded)`;
  if (items.length > rowCount) return plural(items.length, "condition");
  return "";
}

function setAttentionRailCount(body) {
  const node = $("rail-count-attention");
  if (!node) return;
  if (!body || !Array.isArray(body.items)) {
    node.textContent = "";
    node.classList.remove("alert");
    setBadgeDescription(node, "");
    return;
  }
  const items = body.items.filter((item) => !isDismissedClosedItem(item));
  const rows = groupAttentionItems(items);
  const degraded = degradedEntries(body);
  if (rows.length === 0 && degraded.length === 0) {
    node.textContent = "";
    node.classList.remove("alert");
    setBadgeDescription(node, "");
    return;
  }
  const urgent = items.some((item) => item.severity === "critical" || item.severity === "high") || degraded.length > 0;
  const label = rows.length > 0 ? String(rows.length) : "!";
  setRailCountText(node, degraded.length > 0 && rows.length === 0 ? "degraded" : String(rows.length), label);
  node.classList.toggle("alert", urgent);
  const parts = [];
  if (rows.length) parts.push(plural(rows.length, "attention item"));
  const conditions = conditionSummary(items, rows.length, body.counts);
  if (conditions) parts.push(conditions);
  if (degraded.length) parts.push(plural(degraded.length, "degraded source"));
  setBadgeDescription(node, parts.join(" · "));
}

function renderMeta() {
  const meta = $("attention-meta");
  const countNode = $("attention-count");
  const button = $("attention-refresh");
  const busy = Boolean(running && running.visit.isCurrent());
  if (button) {
    button.disabled = busy;
    button.textContent = busy ? "Refreshing…" : "Refresh";
  }
  if (!meta || !countNode) return;
  if (!visitIsCurrent(current)) {
    const unavailable = failure && failure.unavailable && failure.visit.isCurrent();
    meta.textContent = busy
      ? "Reading attention…"
      : unavailable
        ? "Not available on this host"
        : "Not read yet";
    meta.title = "";
    countNode.textContent = "-";
    countNode.title = "";
    return;
  }
  const body = current.body;
  const items = (Array.isArray(body.items) ? body.items : []).filter((item) => !isDismissedClosedItem(item));
  const rows = groupAttentionItems(items);
  const conditions = conditionSummary(items, rows.length, body.counts);
  const readAt = new Date(current.receivedAt);
  const age = formatAge(readAt);
  const hosts = hostsOf(body);
  const degraded = degradedEntries(body);
  const metaParts = [`Read ${age} ago`];
  if (hosts.length > 0) {
    const answered = hosts.length - unansweredHosts(body).length;
    metaParts.push(`${answered} of ${plural(hosts.length, "host")} answered`);
  }
  if (conditions) metaParts.push(conditions);
  if (degraded.length > 0) metaParts.push(`${degraded.length} degraded`);
  if (busy) metaParts.push("refreshing…");
  meta.textContent = metaParts.join(" · ");
  meta.title = `Read at ${formatDateTime(readAt, { seconds: true })}`;

  const countParts = [plural(rows.length, "item")];
  if (degraded.length > 0) countParts.push(`${degraded.length} degraded`);
  countNode.textContent = countParts.join(" · ");
  countNode.title = conditions ? `${conditions} across ${plural(rows.length, "item")}` : "";
}

function triageNode() {
  const body = $("attention-body");
  return body ? body.querySelector(":scope > .attention-triage") : null;
}

function redrawDetail() {
  const triage = triageNode();
  const detail = triage && triage.querySelector(".attention-detail");
  if (detail) {
    detail.dataset.shown = "";
    applySelection(triage);
  }
  tellReadListeners({ redraw: true });
}

// Views with a read of their own that a press on this page leaves old.
const actListeners = new Set();

/// Run `listener` after a press or an answer changed what there is to read.
export function onAttentionAct(listener) {
  actListeners.add(listener);
}

/// What a press or an answer calls back. A load one view started may end while
/// another shows, so a redraw reaches every view of the read.
export const attentionActionHooks = {
  redrawDetail,
  keepSelected: (id) => { selectedKey = groupKeyByItemId.get(id) || id; },
  onStaleDecision: (item, line) => showAttentionNotice(item, line),
  onDismissItem: (item) => {
    if (selectedKey && groupKeyByItemId.get(item.id) === selectedKey) selectedKey = null;
    renderAttention();
    void load("refresh");
  },
  refresh: () => {
    for (const listener of actListeners) listener();
    void load("refresh");
  },
};

function actionCue(item) {
  if (isActItem(item)) return "Act";
  if (item.refs?.decision_id) return "Decision";
  if (isWriteNext(item.next) || (Array.isArray(item.next?.also) && item.next.also.some(isWriteNext))) return "Run";
  return "";
}

function queueRowNode(entry) {
  const item = entry.lead;
  const extraCount = entry.others.length;
  const ref = primaryRef(item);
  const age = itemAgeText(item);
  const wsName = item.workspace?.name || item.workspace?.id || "";
  const hostName = item.host?.name || item.host?.machine_id || "";
  const scopeLabel = [wsName, hostName].filter(Boolean).join(" · ");
  const cue = actionCue(item) || entry.others.map(actionCue).find(Boolean) || "";
  const ageNode = age ? el("span", { class: "attention-age mono", text: age }) : null;
  if (ageNode && item.since) ageNode.title = formatDateTime(item.since, { seconds: true });
  // A phone's row names a task only; other ids are on the opened item.
  const refNode = ref && (!phoneRows.matches || ref.key === "task_id") ? el("span", { class: "attention-ref mono", text: ref.value }) : null;
  const scopeNode = scopeLabel ? el("span", { class: "attention-scope", text: scopeLabel }) : null;
  const moreNode = extraCount > 0
    ? el("span", {
      class: "attention-more-count",
      text: phoneRows.matches ? `+${extraCount} more` : `+${plural(extraCount, "condition")}`,
    })
    : null;
  const cueNode = cue ? el("span", { class: "attention-cue", text: cue }) : null;
  const text = attentionRowText(item);
  // The detail opens with the reason, so a row that says the same shows it once
  // when open. Up to 760px the row keeps it, unclamped and in full, and the
  // detail drops its copy; from 761px to 900px the row hides it; wider, the
  // detail is a pane beside the list and both stay.
  const isReason = text === String(item.reason || "").trim();
  const words = el("span", {
    class: isReason ? "attention-preview is-reason" : "attention-preview",
    text: (isReason && phoneRows.matches && item.reason_full) || text,
  });

  // A phone's row starts with what happened; the kind and the task's title are
  // on the opened item.
  const parts = phoneRows.matches
    ? [
      el("span", { class: "attention-row-lead" }, [words, ageNode]),
      el("span", { class: "attention-row-meta" }, [severityPill(item.severity), refNode, scopeNode, moreNode, cueNode]),
    ]
    : [
      el("span", { class: "attention-row-head" }, [
        severityPill(item.severity),
        el("span", { class: "attention-kind mono", text: item.kind || "-" }),
        refNode,
        ageNode,
      ]),
      words,
      el("span", { class: "attention-row-meta" }, [
        scopeNode,
        item.task?.title ? el("span", { class: "attention-task-title", text: item.task.title }) : null,
        moreNode,
        cueNode,
      ]),
    ];

  const button = el("button", { class: `attention-row severity-${item.severity || "low"}`, type: "button" }, parts);
  button.dataset.item = item.id;
  button.dataset.group = entry.key;
  button.setAttribute("aria-controls", "attention-detail");
  button.addEventListener("click", (event) => selectItem(entry.key, event.detail === 0));
  return button;
}

function buildGroupDetail(entry) {
  const nodes = buildAttentionDetail(entry.lead, attentionActionHooks);
  if (!entry.others.length) return nodes;
  const blockedFromStart = entry.items.some(attentionPreventsStart);
  const label = entry.others.length === 1 ? "Other condition" : "Other conditions";
  const section = el("section", { class: "attention-others", "aria-label": label }, [
    el("h3", { class: "attention-others-label", text: label }),
    ...entry.others.map((other) => {
      const headline = other.kind === "held_ready" && blockedFromStart
        ? attentionHeldAlsoText(other)
        : attentionRowText(other);
      return buildSecondaryAttentionDetail(other, entry.lead, headline, attentionActionHooks);
    }),
  ]);
  return [...nodes, section];
}

function applySelection(triage = triageNode()) {
  if (!triage) return;
  const detail = triage.querySelector(".attention-detail");
  const rows = [...triage.querySelectorAll(".attention-row")];
  let chosen = rows.find((row) => row.dataset.group === selectedKey);
  if (!chosen) {
    selectedKey = null;
    chosen = NARROW_LAYOUT.matches ? undefined : rows[0];
  }
  for (const row of rows) row.setAttribute("aria-expanded", String(row === chosen));
  const pane = Boolean(chosen) && !NARROW_LAYOUT.matches;
  triage.classList.toggle("has-detail", pane);
  detail.hidden = !chosen;
  detail.tabIndex = pane ? 0 : -1;
  if (!chosen) {
    detail.dataset.shown = "";
    detail.replaceChildren();
    if (detail.parentNode !== triage) triage.append(detail);
    return;
  }
  if (detail.dataset.shown !== chosen.dataset.group) {
    detail.dataset.shown = chosen.dataset.group;
    const entry = groupsByKey.get(chosen.dataset.group);
    detail.replaceChildren(...(entry ? buildGroupDetail(entry) : []));
    detail.scrollTop = 0;
  }
  if (pane) {
    if (detail.parentNode !== triage) triage.append(detail);
  } else if (chosen.nextElementSibling !== detail) {
    chosen.after(detail);
  }
}

function selectItem(key, fromKeyboard) {
  const triage = triageNode();
  if (!triage) return;
  const open = triage.querySelector('.attention-row[aria-expanded="true"]');
  selectedKey = NARROW_LAYOUT.matches && open && open.dataset.group === key ? null : key;
  applySelection();
  if (fromKeyboard && !NARROW_LAYOUT.matches) triage.querySelector(".attention-detail").focus();
}

// Plain-language labels for the machine codes and kinds a degraded entry
// carries. An unlisted code falls back to its snake_case words.
const DEGRADED_CODE_LABELS = {
  source_unavailable: "Could not be read",
  capability: "Not permitted for this session",
  response_truncated: "Answer was cut short",
  unreachable: "Host unreachable",
  degraded: "Degraded",
};
const DEGRADED_KIND_LABELS = {
  host_unhealthy: "Host health",
  review_delivery_stalled: "Stalled review",
  run_failed: "Failed run",
  claim_stale: "Stale claim",
  delivery_stale_base: "Delivery on an old base",
  ci_red: "Failing CI",
};
const TASK_ID_PATTERN = /^[A-Z][A-Z0-9]*-\d+$/;

function humanizeToken(token) {
  const words = String(token || "").replace(/_/g, " ").trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : "";
}

function degradedScopeLabel(scope) {
  const text = scope || "source";
  const at = text.indexOf(":");
  if (at <= 0) return humanizeToken(text);
  const type = text.slice(0, at);
  const name = type === "workspace" ? workspaceDisplayName(text.slice(at + 1)) : text.slice(at + 1);
  return name ? `${humanizeToken(type)} ${name}` : humanizeToken(type);
}

// One readable sentence: no backticks, collapsed whitespace, closing stop.
// A message the source itself cut off keeps its ellipsis rather than a
// fabricated ending.
export function degradedMessageText(message) {
  const text = String(message || "").replace(/`/g, "").replace(/\s+/g, " ").trim();
  if (!text) return "This source could not be read.";
  const sentence = text.charAt(0).toUpperCase() + text.slice(1);
  return /[.!?…]$/.test(sentence) ? sentence : `${sentence}.`;
}

// Kinds whose `subject` names a task. Every other subject is a branch, a
// workflow or another ref that may have the same syntax as a task ID, and
// message text never establishes a task identity.
const TASK_SUBJECT_KINDS = new Set(["run_failed", "claim_stale", "review_delivery_stalled"]);

function degradedTaskId(entry) {
  return TASK_SUBJECT_KINDS.has(entry.kind) && TASK_ID_PATTERN.test(entry.subject) ? entry.subject : "";
}

// One workspace's or host's reads that failed with the same code and wording are
// one row, and rows that say the same of the same set of reads are one again,
// so a sentence is said once without claiming a read failed where it did not.
// Entries about a task list it as affected; any other subject stays part of the
// key, so each distinct diagnostic remains its own row.
function groupDegraded(entries) {
  const byScope = new Map();
  for (const entry of entries) {
    const message = degradedMessageText(entry.message);
    const taskId = degradedTaskId(entry);
    const said = [entry.code, message, taskId ? "" : entry.subject];
    const key = JSON.stringify([entry.scope, ...said]);
    let group = byScope.get(key);
    if (!group) {
      group = { entry, message, said, scopes: new Set([entry.scope]), tasks: new Set(), kinds: new Set() };
      byScope.set(key, group);
    }
    if (entry.kind && entry.kind !== "host_unhealthy") group.kinds.add(DEGRADED_KIND_LABELS[entry.kind] || humanizeToken(entry.kind));
    if (taskId) group.tasks.add(taskId);
  }
  const groups = new Map();
  for (const group of byScope.values()) {
    const key = JSON.stringify([...group.said, [...group.kinds].sort()]);
    const held = groups.get(key);
    if (!held) {
      groups.set(key, group);
      continue;
    }
    for (const scope of group.scopes) held.scopes.add(scope);
    for (const task of group.tasks) held.tasks.add(task);
  }
  return [...groups.values()];
}

// "Workspaces a, b" for several of one type; each type once.
function degradedScopesLabel(scopes) {
  const byType = new Map();
  for (const label of [...scopes].map(degradedScopeLabel)) {
    const [type, ...name] = label.split(" ");
    if (!byType.has(type)) byType.set(type, []);
    if (name.length) byType.get(type).push(name.join(" "));
  }
  return [...byType].map(([type, names]) => (names.length ? `${type}${names.length > 1 ? "s" : ""} ${names.join(", ")}` : type)).join(", ");
}

function degradedGroupNode(group) {
  const { entry, message } = group;
  const badge = el("span", { class: "badge", text: DEGRADED_CODE_LABELS[entry.code] || humanizeToken(entry.code) });
  badge.setAttribute("data-tone", "warning");
  return el("li", { class: "attention-degraded-row" }, [
    el("span", { class: "attention-degraded-head" }, [
      el("span", { class: "attention-degraded-scope", text: degradedScopesLabel(group.scopes) }),
      badge,
      group.kinds.size
        ? el("span", { class: "attention-degraded-kind", text: [...group.kinds].join(", ") })
        : null,
    ]),
    el("span", { class: "attention-degraded-message", text: message }),
    group.tasks.size > 0
      ? el("span", { class: "attention-degraded-tasks" }, [
        el("span", { text: group.tasks.size > 1 ? `Affects ${group.tasks.size} tasks:` : "Affects task:" }),
        ...[...group.tasks].map((id) => el("span", { class: "attention-degraded-task mono", text: id })),
      ])
      : null,
  ]);
}

// Collapsed behind a one-line summary while actionable items follow it, so
// the queue stays on the first screen; open when it is all there is to read.
// Until the operator toggles it the default follows the queue on every
// refresh; once toggled (`touched`), their choice holds for the visit.
function degradedSectionNode(entries, expanded, touched, revision) {
  const groups = groupDegraded(entries);
  const summary = el("summary", { class: "attention-degraded-title" }, [
    el("span", { text: "Degraded coverage" }),
    el("span", {
      class: "attention-degraded-count",
      text: plural(entries.length, "source"),
    }),
  ]);
  // A click also covers Enter and Space on the summary; programmatic `open`
  // changes do not fire it.
  summary.addEventListener("click", () => { section.dataset.touched = "1"; });
  const section = el("details", { class: "attention-degraded", "aria-label": "Degraded hosts and sources" }, [
    summary,
    el("ul", { class: "attention-degraded-list" }, groups.map(degradedGroupNode)),
  ]);
  section.open = expanded;
  if (touched) section.dataset.touched = "1";
  section.dataset.key = "attention-degraded";
  section.dataset.visit = String(revision);
  section.dataset.hash = JSON.stringify([revision, entries, groups.map((group) => degradedScopesLabel(group.scopes)), touched ? "touched" : expanded]);
  return section;
}

function acknowledgedSectionNode(acknowledged) {
  const text = acknowledged
    .map((host) => `${host.name || host.machine_id} (offline: ${host.offline?.reason || host.reason || "acknowledged"})`)
    .join(" · ");
  const node = el("div", { class: "attention-acknowledged", role: "status" }, [
    el("span", { class: "attention-acknowledged-label", text: "Acknowledged offline" }),
    el("span", { text }),
  ]);
  node.dataset.key = "attention-acknowledged";
  node.dataset.hash = text;
  return node;
}

function stateNode(key, text, className = "empty-state") {
  const node = el("div", { class: className }, [el("div", { class: "text", text })]);
  node.dataset.key = key;
  node.dataset.hash = text;
  return node;
}

function renderBody() {
  const body = $("attention-body");
  if (!body) return;
  body.setAttribute("aria-busy", running && running.visit.isCurrent() ? "true" : "false");

  if (failure && failure.visit.isCurrent() && failure.unavailable) {
    syncNodes(body, [stateNode(
      "attention-unavailable",
      "Attention is not available on this host: its Orbit dashboard predates the Attention page. Run orbit attention on the host, or upgrade Orbit there.",
    )]);
    return;
  }

  const nodes = [];
  if (failure && failure.visit.isCurrent()) {
    // This page is not read again by itself, so the way out is Refresh.
    const words = readFailureWords({ message: failure.message, networkFailure: failure.unanswered }, {
      readAt: visitIsCurrent(current) ? current.receivedAt : 0,
      next: "Use Refresh to try again.",
    });
    nodes.push(stateNode("attention-error", words, "panel-placeholder action-error"));
  }

  if (!visitIsCurrent(current)) {
    if (!nodes.length) {
      nodes.push(stateNode(
        "attention-loading",
        running ? "Reading orbit attention across registered hosts…" : "Not read yet.",
        "panel-placeholder",
      ));
    }
    syncNodes(body, nodes);
    return;
  }

  const envelope = current.body;
  const items = (Array.isArray(envelope.items) ? envelope.items : []).filter((item) => !isDismissedClosedItem(item));
  const degraded = degradedEntries(envelope);
  const acknowledged = acknowledgedOf(envelope);

  if (staleNotice) {
    nodes.push(attentionNoticeNode(staleNotice));
  }

  if (degraded.length > 0) {
    const previous = body.querySelector(":scope > .attention-degraded");
    const sameVisit = previous && previous.dataset.visit === String(current.visit.revision);
    const touched = Boolean(sameVisit && previous.dataset.touched === "1");
    nodes.push(degradedSectionNode(degraded, touched ? previous.open : items.length === 0, touched, current.visit.revision));
  }
  if (acknowledged.length > 0) {
    nodes.push(acknowledgedSectionNode(acknowledged));
  }

  if (items.length === 0) {
    if (allHostsAnswered(envelope)) {
      nodes.push(stateNode(
        "attention-empty-clean",
        envelope.message || "Nothing needs attention.",
      ));
    } else if (degraded.length > 0 || unansweredHosts(envelope).length > 0) {
      nodes.push(stateNode(
        "attention-empty-degraded",
        envelope.message || "No items returned, but coverage is incomplete — one or more hosts or sources did not answer.",
        "panel-placeholder attention-incomplete-empty",
      ));
    } else {
      nodes.push(stateNode(
        "attention-empty-acknowledged",
        `No items from answering hosts; ${plural(acknowledged.length, "host")} acknowledged offline.`,
      ));
    }
    syncNodes(body, nodes);
    return;
  }

  const rows = groupAttentionItems(items);
  groupsByKey = new Map(rows.map((entry) => [entry.key, entry]));
  groupKeyByItemId = new Map();
  for (const entry of rows) {
    for (const item of entry.items) groupKeyByItemId.set(item.id, entry.key);
  }
  const queue = el("div", { class: "attention-queue" }, rows.map(queueRowNode));
  const detail = el("aside", { class: "attention-detail", id: "attention-detail", "aria-label": "Selected attention item" });
  detail.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    const triage = triageNode();
    const open = triage && triage.querySelector('.attention-row[aria-expanded="true"]');
    if (open) open.focus();
  });
  const triage = el("div", { class: "attention-triage" }, [queue, detail]);
  triage.dataset.key = "attention-triage";
  triage.dataset.hash = JSON.stringify([phoneRows.matches, items]);
  nodes.push(triage);

  applySelection(triage);
  syncNodes(body, nodes);
  applySelection();
}

export function renderAttention() {
  renderMeta();
  renderBody();
  setAttentionRailCount(visitIsCurrent(current) ? current.body : null);
  tellReadListeners();
}

export function wireAttentionPanel() {
  const button = $("attention-refresh");
  if (button) button.addEventListener("click", () => { void refreshAttention(); });
  const meta = $("attention-meta");
  if (meta) meta.after(pinnedInfoHint(PANEL_HINT));
  NARROW_LAYOUT.addEventListener("change", () => applySelection());
  phoneRows.addEventListener("change", () => renderAttention());
}
