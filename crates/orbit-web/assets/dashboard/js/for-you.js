// Orbit dashboard Work › For you: what waits for the operator, as steps.
// Pure vanilla JS, split into ES modules with no build step.
//
// Lists the items whose `awaits` is `operator`, from every workspace the host
// serves, whichever one is selected. The page asks for those alone, so no list
// of other entries pushes one out, and gets the others as a count. The selected
// workspace is read first, the rest by a second read after it: one read of
// everything can run out of time on a busy workspace and lose it whole.
//
// The list is worked through from the top. What stops other work comes first,
// then the rest, the longest wait first. One entry is open, the first until the
// operator opens another; entries that ask the same are one step. "Nothing
// needs you" is said only over a complete read.

import {
  bindRunLink,
  el,
  captureWorkspaceVisit,
  formatClock,
  formatDateTime,
  getHostRevision,
  getWorkspace,
  hostLabel,
  isAggregateView,
  isHttpUrl,
  isMultiWorkspace,
  onClockZoneChange,
  readFailureCause,
  refusalText,
  relativeTime,
  setBadgeDescription,
  setRailCountText,
  syncNodes,
  workspaceDisplayName,
} from './common.js';
import {
  acknowledgedOf,
  attentionActionHooks,
  degradedEntries,
  degradedMessageText,
  hostsOf,
  onAttentionAct,
  onAttentionRead,
  openAttention,
  refreshAttention,
  requestAttention,
  unansweredHosts,
} from './attention.js';
import {
  bindItemNavLink,
  clearDecisionCardCache,
  isDismissedClosedItem,
  isNextPressActive,
  isWriteNext,
  linkHostFor,
} from './attention-actions.js';
import {
  attentionAsksChoice,
  attentionCause,
  attentionCauseSentence,
  attentionSubject,
  attentionSubjectKey,
  listed,
} from './attention-words.js';
import { answering, cardBody, forgetCards } from './for-you-cards.js';
import { bodyCoversIncidents, restNode } from './for-you-closing.js';
import { forgetGroup, groupBody, startingGroup, startsInAList, startStepSentence } from './for-you-group.js';
import { forYouSentence, forYouStepSentence, plural, spanText, stopsWork, waitedSeconds } from './for-you-words.js';

const $ = (id) => document.getElementById(id);

// A phone lies on a table with this page open. A read this old is made again
// on the next dashboard tick, never in the middle of an answer.
const REREAD_AFTER_MS = 5 * 60_000;
// The read of every workspace is the dearer one, so it is made less often, as
// is Attention's read behind its count in the rail.
const REREAD_ELSEWHERE_AFTER_MS = 15 * 60_000;

// The step and the entry that are open, by key. Once painted they stay open over
// later reads, whatever sorts above them.
let openStepKey = null;
let openEntryKey = null;
// Where the open step stood, so that the one after it opens when it is gone.
let openStepAt = 0;
// Items answered here, by id and state, until a read no longer carries them.
const settled = new Set();
// Raised when a press, an answer or a read of a card changes what it shows.
let redraws = 0;
// What became of the last answer: one line, until the next answer or until the
// page is left.
let told = null;

const settledKey = (item) => `${item.id}:${item.fingerprint || ""}`;

/// `head` says what happened, `text` what follows. `action` leads on from the
/// answer: a `label` with a `hash` or a `run`.
function tell({ head = "", text = "", tone = "", action = null }) {
  told = { head, text, tone, action };
  redraws += 1;
}

/// One line about the page or the last answer: `head` says what happened.
function lineNode(key, { head = "", text = "", tone = "", role = "status" }, action = null) {
  const node = el("div", { class: `for-you-told${tone ? ` ${tone}` : ""}`, role }, [
    el("p", {}, [head ? el("b", { text: head }) : null, head && text ? " " : null, text || null].filter(Boolean)),
    action,
  ].filter(Boolean));
  node.dataset.key = key;
  node.dataset.hash = JSON.stringify([head, text, tone]);
  return node;
}

function linkButton(label, onPress) {
  const node = el("button", { class: "for-you-link", type: "button", text: label });
  node.addEventListener("click", onPress);
  return node;
}

function toldNode() {
  const { action } = told;
  let lead = null;
  if (action?.hash) {
    if (linkHostFor(action.item) !== undefined) {
      lead = bindItemNavLink(el("a", { class: "for-you-link", text: action.label }), action.hash, action.item);
    }
  } else if (action) {
    lead = linkButton(action.label, () => { void takeBack(told); });
    lead.disabled = Boolean(told.busy);
  }
  const node = lineNode("for-you-told", told, lead);
  node.dataset.hash = JSON.stringify([told.head, told.text, told.tone, told.busy]);
  return node;
}

/// After an answer the focus goes to the entry that is open now, or to the line
/// about the answer when none is left.
function focusNext() {
  const body = $("for-you-body");
  const next = body.querySelector(".for-you-card") || body.querySelector(".for-you-told");
  if (!next) return;
  next.tabIndex = -1;
  next.focus({ preventScroll: true });
}

/// Undo the last answer, and say in its place what became of that.
async function takeBack(last) {
  if (last.busy) return;
  last.busy = true;
  redraws += 1;
  renderForYou();
  try {
    await last.action.run();
    if (told === last) tell({ head: last.action.done });
  } catch (error) {
    if (told === last) tell({ head: "Nothing changed.", text: refusalText(error), tone: "bad" });
  }
  renderForYou();
  focusNext();
  void readSlot("near");
  void readSlot("far");
}

// The page's two reads: `near` of the selected workspace, or of all in the
// aggregate view, and `far` of all while one workspace is selected. `far`
// outlives a workspace switch, as its answer does not depend on the selection.
const reads = { near: null, far: null };

/// Whether the selected workspace leaves others of this host out of sight.
function hasElsewhere() {
  return isMultiWorkspace() && Boolean(getWorkspace());
}

/// What a read covers now, or null when the page has no use for it.
function scopeOf(slot) {
  if (slot === "far") return hasElsewhere() ? "all" : null;
  return isAggregateView() ? "all" : getWorkspace() || "all";
}

function readKey(slot) {
  const scope = scopeOf(slot);
  return scope === null ? null : `${getHostRevision()}:${scope}`;
}

/// The read kept for `slot`, when it is of the current host and scope.
function heldRead(slot) {
  const entry = reads[slot];
  return entry && entry.key === readKey(slot) ? entry : null;
}

/// Makes one read of `slot`, one at a time. A call that finds one running asks
/// for another after it, as what the running one read may already be old.
function readSlot(slot) {
  const key = readKey(slot);
  if (key === null) return Promise.resolve();
  const kept = heldRead(slot);
  if (kept?.busy) {
    kept.again = true;
    return kept.promise;
  }
  const entry = { key, busy: true, again: false, expired: false, settledAt: 0, body: kept?.body || null, receivedAt: kept?.receivedAt || 0, failure: kept?.failure || null };
  reads[slot] = entry;
  const query = `?workspace=${encodeURIComponent(scopeOf(slot))}&awaits=operator`;
  entry.promise = (async () => {
    try {
      const { body, unavailable } = await requestAttention(captureWorkspaceVisit(), query);
      if (unavailable) Object.assign(entry, { body: null, failure: { unavailable: true } });
      else if (Array.isArray(body?.items)) Object.assign(entry, { body, receivedAt: Date.now(), failure: null });
      else entry.failure = { message: "the server returned no attention envelope" };
    } catch (error) {
      // `fetch` rejects with a TypeError when no answer came at all.
      entry.failure = { message: error.message || String(error), unanswered: error instanceof TypeError };
    }
    Object.assign(entry, { busy: false, settledAt: Date.now() });
    if (heldRead(slot) !== entry) return;
    renderForYou();
    if (entry.again) void readSlot(slot);
  })();
  renderForYou();
  return entry.promise;
}

/// A press made elsewhere leaves both reads old.
function expireReads() {
  for (const entry of Object.values(reads)) {
    if (!entry) continue;
    entry.expired = true;
    entry.settledAt = 0;
    if (entry.busy) entry.again = true;
  }
}

const SEVERITY_ORDER = ["critical", "high", "medium", "low"];

/// The server's order over two reads: most severe first, then the longest
/// waiting, so an old item rises and never sinks.
function compareItems(left, right) {
  const rank = (item) => SEVERITY_ORDER.indexOf(item.severity) + 1 || SEVERITY_ORDER.length + 1;
  const since = (item) => (item.since ? Date.parse(item.since) : Infinity);
  if (rank(left) !== rank(right)) return rank(left) - rank(right);
  return since(left) === since(right) ? 0 : since(left) - since(right);
}

function addLabel(labels, value) {
  if (typeof value === "string" && value) labels.add(value.toLowerCase());
}

function hasLabel(labels, value) {
  return typeof value === "string" && value.length > 0 && labels.has(value.toLowerCase());
}

/// Whether a `counts.cut_places` label from the all-workspace read is proven to
/// belong only to `selected` and is already covered by `nearBody`.
function isSelectedCutCovered(place, selected, nearBody, body) {
  const nearCovered = Boolean(nearBody?.others)
    && !nearBody.counts?.truncated
    && !acknowledgedOf(nearBody).length
    && !unansweredHosts(nearBody).length
    && !degradedEntries(nearBody).some((entry) => waitsForOperator(entry)
      && (!entry.scope || entry.scope === `workspace:${selected}` || entry.scope.startsWith("host:")));
  if (!nearCovered || typeof place !== "string" || !place) return false;
  if (!Array.isArray(body.filters?.workspace)) return false;
  const selectedPlaces = new Set([selected, workspaceDisplayName(selected)].filter(Boolean));
  const otherPlaces = new Set();
  let sawSelected = false;
  for (const workspace of body.filters.workspace) {
    if (!workspace || typeof workspace !== "object" || typeof workspace.id !== "string" || !workspace.id) {
      return false;
    }
    if (workspace.id === selected) {
      sawSelected = true;
      if (workspace.name) selectedPlaces.add(workspace.name);
    } else {
      addLabel(otherPlaces, workspace.id);
      addLabel(otherPlaces, workspace.name);
    }
  }
  if (!sawSelected || !selectedPlaces.has(place)) return false;
  const hostLabels = new Set();
  const recordHost = (host) => {
    addLabel(hostLabels, host?.name);
    addLabel(hostLabels, host?.machine_id);
  };
  const recordBody = (source) => {
    if (!source) return;
    for (const host of [...hostsOf(source), ...acknowledgedOf(source)]) recordHost(host);
    for (const entry of degradedEntries(source)) {
      if (entry.scope.startsWith("host:")) addLabel(hostLabels, entry.scope.slice("host:".length));
      else if (entry.scope.startsWith("workspace:") && entry.scope !== `workspace:${selected}`) {
        addLabel(otherPlaces, entry.scope.slice("workspace:".length));
        addLabel(otherPlaces, scopeName(entry.scope));
      }
    }
    const items = [
      ...(Array.isArray(source.items) ? source.items : []),
      ...(Array.isArray(source.others?.incidents) ? source.others.incidents : []),
    ];
    for (const item of items) {
      recordHost(item?.host);
      if (item?.workspace?.id && item.workspace.id !== selected) {
        addLabel(otherPlaces, item.workspace.id);
        addLabel(otherPlaces, item.workspace.name);
      }
    }
  };
  recordBody(body);
  recordBody(nearBody);
  if (!hostsOf(body).length && !hostsOf(nearBody).length) addLabel(hostLabels, hostLabel());
  return !hasLabel(hostLabels, place) && !hasLabel(otherPlaces, place);
}

/// Both reads as one: `items` of every workspace, the `bodies` they came in, the
/// `others` they left to other parties, when the older half arrived, and whether
/// the other half is `pending` or `lost`.
function forYouRead() {
  const near = heldRead("near");
  const far = heldRead("far");
  const selected = getWorkspace();
  const nearIds = new Set((near?.body?.items || []).map((item) => item?.id).filter(Boolean));
  const nearNoticesCovered = bodyCoversIncidents(near?.body);
  const nearIncidentKeys = new Set(
    (near?.body ? othersOf(near.body).incidents : []).map((item) => item?.refs?.notice_id || item?.id).filter(Boolean),
  );
  const keepOutside = (item) => item.workspace?.id !== selected && !nearIds.has(item?.id);
  const keepIncident = (item) => {
    const id = item?.id;
    const noticeKey = item?.refs?.notice_id || id;
    if ((id && nearIds.has(id)) || (noticeKey && nearIncidentKeys.has(noticeKey))) return false;
    return !nearNoticesCovered || item.workspace?.id !== selected;
  };
  const outside = (body) => {
    if (!near?.body) return body;
    const counts = Array.isArray(body.counts?.cut_places)
      ? { ...body.counts, cut_places: body.counts.cut_places.filter((place) => !isSelectedCutCovered(place, selected, near.body, body)) }
      : body.counts;
    const others = body.others && Array.isArray(body.others.incidents)
      ? { ...body.others, incidents: body.others.incidents.filter(keepIncident) }
      : body.others;
    return {
      ...body,
      items: body.items.filter((item) => (isIncident(item) ? keepIncident(item) : keepOutside(item))),
      others,
      counts,
      degraded: (Array.isArray(body.degraded) ? body.degraded : []).filter((entry) => entry?.scope !== `workspace:${selected}`),
    };
  };
  const bodies = [near?.body, far?.body ? outside(far.body) : null].filter(Boolean);
  const times = [near?.body ? near.receivedAt : null, far?.body ? far.receivedAt : null].filter(Boolean);
  // The read of all counts every workspace; `near` stands in until it lands.
  const widest = far?.body || near?.body;
  return {
    known: bodies.length > 0,
    bodies,
    pending: hasElsewhere() && !far?.body && !far?.failure,
    lost: Boolean(far?.failure),
    items: bodies.flatMap((body) => body.items).sort(compareItems),
    others: {
      count: widest ? othersOf(widest).count : 0,
      body: widest || null,
      incidents: bodies.flatMap((body) => othersOf(body).incidents),
    },
    receivedAt: times.length ? Math.min(...times) : null,
    failedAt: near?.settledAt || null,
    failure: near?.failure || null,
    busy: Boolean(near?.busy || far?.busy),
  };
}

function isIncident(item) {
  return item.kind === "notice_open" && item.detail?.notice_kind === "incident";
}

/// What a read left to other parties: how many open items, and the incidents
/// among all. An older host ignores `awaits` and sends everything, so its items
/// say it. Host warnings are Health's and incidents have their own line.
function othersOf(body) {
  const listedIncidents = body.items.filter(isIncident);
  if (body.others) {
    const incidents = Array.isArray(body.others.incidents) ? body.others.incidents : [];
    const count = Object.entries(body.others.by_kind || {})
      .reduce((sum, [kind, n]) => (kind === "host_unhealthy" ? sum : sum + n), 0);
    return { count: count - incidents.length, incidents: [...listedIncidents, ...incidents] };
  }
  // compat-until: 2027-01-27 (aede06a0e469)
  const count = body.items.filter((item) => !waitsForOperator(item) && item.kind !== "host_unhealthy" && !isIncident(item)).length;
  return { count, incidents: listedIncidents };
}

/// Whether an item, or what a gap of the read may have missed, waits for the
/// operator. Without `awaits` (an older Orbit) or with a value the page does not
/// know it does: one too many is seen, one too few is missed.
function waitsForOperator(entry) {
  return entry?.awaits !== "agent" && entry?.awaits !== "held";
}

/// How much an item's action settles from here: an answer or an approval, any
/// other press, a step behind the item, a way to somewhere else.
function actionWeight(item) {
  const action = itemAction(item);
  if (action.primary) return 4;
  if (action.press) return 3;
  if (action.open) return 2;
  return isWriteNext(item.next) ? 1 : 0;
}

function since(items) {
  return Math.min(...items.map((item) => Date.parse(item.since || "")).filter(Number.isFinite), Infinity);
}

/// The items as entries, one per subject. `lead` is the item with the most
/// useful action and heads the entry; the `others` stand behind it, as they may
/// hold something else to settle.
function entriesOf(items) {
  const bySubject = new Map();
  for (const item of items) {
    const key = attentionSubjectKey(item);
    if (!bySubject.has(key)) bySubject.set(key, []);
    bySubject.get(key).push(item);
  }
  return [...bySubject].map(([key, group]) => {
    const lead = group.reduce((best, item) => (actionWeight(item) > actionWeight(best) ? item : best));
    const hosts = [...new Set(group.map((item) => item.host?.name || "A host"))].sort();
    return { key, lead, hosts, items: group, others: group.filter((item) => item !== lead), since: since(group) };
  });
}

/// The entries as steps: those that ask the same are one, and so are those that
/// wait for one same task. Work that stands still comes first, then the longest
/// wait; what one press answers for several comes last.
function stepsOf(entries) {
  const startable = entries.filter((entry) => entry.items.length === 1 && startsInAList(entry.lead));
  const byAsk = new Map();
  for (const entry of entries) {
    const alone = entry.items.length === 1;
    const cause = alone && actionWeight(entry.lead) < 3 ? attentionCause(entry.lead) : null;
    const ask = alone && startable.length > 1 && startsInAList(entry.lead) ? START_STEP : cause ? `cause:${cause.key}` : forYouSentence(entry.lead, entry.hosts);
    if (!byAsk.has(ask)) byAsk.set(ask, { key: ask, cause, entries: [] });
    byAsk.get(ask).entries.push(entry);
  }
  const order = (left, right) => (left.since === right.since ? 0 : left.since - right.since);
  const steps = [...byAsk.values()].map((step) => ({
    ...step,
    entries: step.entries.sort(order),
    since: Math.min(...step.entries.map((entry) => entry.since)),
    stops: step.entries.some((entry) => entry.items.some(stopsWork)),
  }));
  const last = (step) => Number(step.key === START_STEP);
  return steps.sort((left, right) => Number(right.stops) - Number(left.stops) || last(left) - last(right) || order(left, right));
}

/// The step whose entries one press answers.
const START_STEP = "start";

/// Settles which step and entry are open: the operator's choice while it is
/// there, else what now stands in its place.
function placeOpen(steps) {
  if (!steps.length) {
    openStepKey = openEntryKey = null;
    openStepAt = 0;
    return;
  }
  // An entry alone in its step may be joined by others that ask the same.
  let at = steps.findIndex((step) => step.key === openStepKey);
  if (at < 0) at = Math.min(openStepAt, steps.length - 1);
  const step = steps[at];
  if (!step.entries.some((entry) => entry.key === openEntryKey)) openEntryKey = step.entries[0].key;
  openStepKey = step.key;
  openStepAt = at;
}

function openStep(step, entry = step.entries[0]) {
  openStepKey = step.key;
  openEntryKey = entry.key;
  forgetCards();
  forgetGroup();
  redraws += 1;
  renderForYou();
  const card = $("for-you-body").querySelector(".for-you-card");
  if (!card) return;
  card.focus({ preventScroll: true });
  // An entry opened low on the screen would unfold out of sight.
  const { top } = card.getBoundingClientRect();
  if (top < 0 || top > window.innerHeight / 2) card.scrollIntoView({ block: "start" });
}

/// What a press or an answer of `item` calls back. Only the read that holds the
/// item is made again.
function itemHooksFor(item) {
  const refresh = () => {
    clearDecisionCardCache();
    const near = !hasElsewhere() || Boolean(heldRead("near")?.body?.items.some((held) => held.id === item.id));
    void readSlot(near ? "near" : "far");
    // An item of no workspace is in both reads.
    if (near && !item.workspace?.id) void readSlot("far");
    void refreshAttention();
  };
  const leave = (outcome) => {
    settled.add(settledKey(item));
    tell(outcome);
    renderForYou();
    focusNext();
  };
  return {
    ...attentionActionHooks,
    keepSelected: () => {},
    redrawDetail: ({ focus } = {}) => {
      redraws += 1;
      renderForYou();
      if (focus) $("for-you-body").querySelector(focus)?.focus();
    },
    pressTitle,
    answered: (_item, text, undo) => {
      const run = undo && (() => undo.run().then(() => settled.delete(settledKey(item))));
      leave({ head: text, action: undo && { ...undo, run } });
      refresh();
    },
    onStaleDecision: (stale, line, request) => {
      const task = stale.refs?.task_id;
      const given = request?.resolution;
      const label = given && request.answers?.find((one) => String(one.id) === String(given.answer_id))?.label;
      const at = given?.answered_at ? ` at ${clockTime(given.answered_at)}` : "";
      leave({
        head: label ? "Somebody was faster." : "",
        text: label
          ? `“${label}” was answered${task ? ` for ${task}` : ""}${at}. Your answer changed nothing.`
          : `${task ? `${task}: ` : ""}${line}`,
        tone: "warn",
        action: task ? { label: "Open the task", hash: `#tasks/${encodeURIComponent(task)}`, item: stale } : null,
      });
    },
    onDismissItem: () => {
      redraws += 1;
      renderForYou();
      refresh();
    },
    refresh,
    reread: () => refreshForYou(),
  };
}

/// The question the card of a press asks: the row's own action by its label,
/// any other step by what Orbit says it does.
function pressTitle(item, alsoIndex) {
  const action = itemAction(item);
  if (alsoIndex == null && action.press) return `${`${action.label} ${item.refs?.task_id || ""}`.trim()}?`;
  return (alsoIndex == null ? item.next : item.next?.also?.[alsoIndex])?.summary || "";
}

/// The one action of an item: `press` makes its next step, `open` unfolds the
/// item, `hash`, `run` and `href` lead to where it is settled.
function itemAction(item) {
  const refs = item.refs || {};
  const detail = item.detail || {};
  const press = isWriteNext(item.next);
  const task = refs.task_id ? { label: "Open task", hash: `#tasks/${encodeURIComponent(refs.task_id)}` } : null;
  if (item.kind === "act_failed") return { label: "See what ran", open: true };
  if (attentionAsksChoice(item)) return { label: "Answer", open: true, primary: true };
  // A request that leaves nothing to choose is a stopped task.
  if (refs.decision_id) return { label: "See why", open: true };
  switch (item.kind) {
    case "blocked":
    case "claim_stale":
      return { label: "See why", open: true };
    case "delivery_stale_base":
      return { label: "See how", open: true };
    case "review_waiting":
      if (detail.waiting_on === "approval" && press && item.next.input?.status === "done") {
        return { label: "Approve", press: true, primary: true };
      }
      break;
    case "review_delivery_stalled":
      if (press) return { label: "Try again", press: true };
      break;
    case "resident_stalled":
      if (detail.cycle_routine_disabled && press) return { label: "Turn on", press: true };
      return { label: "Open residents", hash: "#tasks/residents" };
    case "ci_red":
      if (!task && isHttpUrl(detail.url)) return { label: "Open checks", href: detail.url };
      break;
    case "friction_untriaged":
      if (refs.friction_id) return { label: "Open report", hash: `#knowledge/frictions/${encodeURIComponent(refs.friction_id)}` };
      break;
    case "host_unhealthy":
      // Only a doctor check has a workspace to diagnose. A remote host that
      // could not be read or is skewed has none: unfold it, and never switch
      // the host selector to it (`subjectLinks` applies the same guard).
      if (detail.cause === "doctor" && item.workspace?.id) return { label: "Open Doctor", hash: "#diagnostics/doctor" };
      return { label: "See why", open: true };
    case "notice_open":
      return { label: "Open notices", hash: "#tasks?dock=notices" };
    case "routine_tripped":
      return { label: "Open routines", hash: "#operations/routines" };
    case "drain_paused":
    case "drain_breaker_open":
      return { label: "Open drain", hash: "#tasks?dock=drain" };
    case "run_failed":
    case "run_stuck":
      if (refs.run_id) return { label: "Open run", run: refs.run_id };
      break;
    default:
      break;
  }
  return task || { label: "See more", open: true };
}

/// The action of an item as its link, where it leads elsewhere.
function withLink(item, action = itemAction(item)) {
  if (action.press || action.open) return action;
  const link = el("a", { class: "delivery-button", text: action.label });
  if (action.href) {
    link.href = action.href;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
  } else if (action.run) {
    const host = linkHostFor(item);
    if (host !== undefined) bindRunLink(link, action.run, { host, workspace: item.workspace?.id || null });
  } else {
    bindItemNavLink(link, action.hash, item);
  }
  return link.hasAttribute("href") ? { ...action, node: link } : { label: "See more", open: true };
}

function dotted(parts) {
  return parts.filter(Boolean).flatMap((part, index) => (index ? [" · ", part] : [part]));
}

/// The muted line of an entry: its task, its place and how long it waits.
/// An old read says how long it had waited `asOf` then.
function metaNode({ lead }, asOf = null) {
  const task = lead.refs?.task_id ? el("span", { class: "mono", text: lead.refs.task_id }) : null;
  const host = lead.kind === "host_unhealthy";
  const place = host ? lead.host?.name : lead.workspace?.name || lead.workspace?.id;
  const waited = waitedSeconds(lead, asOf ?? Date.now());
  const started = lead.since ? `since ${formatClock(new Date(lead.since), { seconds: false, zone: false })}` : "";
  const time = host ? started : waited === null ? "" : `${asOf === null ? "waits" : "waited"} ${spanText(waited)}`;
  const idle = host && lead.detail?.sign_in_needed === true && !stopsWork(lead) ? "nothing waits for it yet" : "";
  // A deadline is said once it is near.
  const left = lead.expires_at ? Date.parse(lead.expires_at) - Date.now() : Infinity;
  const closes = left < 86_400_000 ? `closes ${relativeTime(lead.expires_at)}` : "";
  return el("span", { class: "for-you-meta", title: lead.since ? `Since ${formatDateTime(lead.since)}` : null }, dotted([task, place, time, idle, closes]));
}

function stepMeta(step) {
  const places = [...new Set(step.entries.map(({ lead }) => lead.workspace?.name || lead.host?.name).filter(Boolean))];
  const waits = Number.isFinite(step.since) ? `the longest waits ${spanText((Date.now() - step.since) / 1000)}` : "";
  return el("span", { class: "for-you-meta" }, dotted([places.join(", "), waits]));
}

/// Inside a step of several the step says what they all ask, so an entry is
/// headed by what it is about.
function headNodes(entry, { inside = false, asOf = null } = {}) {
  const { title } = attentionSubject(entry.lead);
  const sentence = forYouSentence(entry.lead, entry.hosts);
  return [
    el("span", { class: "for-you-sentence", text: inside && title ? title : sentence }),
    title && !inside ? el("span", { class: "for-you-subject", text: title }) : null,
    metaNode(entry, asOf),
  ].filter(Boolean);
}

/// A closed entry or step: a few words that open it.
function rowNode(key, children, expanded, onOpen) {
  const toggle = el("button", { class: "for-you-row", type: "button", "aria-expanded": String(expanded) }, [
    el("span", {}, children),
    el("span", { class: `for-you-chevron${expanded ? " down" : ""}`, "aria-hidden": "true" }),
  ]);
  toggle.addEventListener("click", onOpen);
  const node = el("div", { class: "for-you-item" }, [toggle]);
  node.dataset.key = key;
  return node;
}

function closedNode(entry, step) {
  const node = rowNode(`entry:${entry.key}`, headNodes(entry, { inside: step.entries.length > 1 }), false, () => openStep(step, entry));
  node.dataset.hash = JSON.stringify(["closed", entry.items]);
  return node;
}

function cardNode(entry, step) {
  const { lead, others } = entry;
  const nodes = [
    el("div", { class: "for-you-head" }, headNodes(entry, { inside: step.entries.length > 1 })),
    ...cardBody(lead, withLink(lead), itemHooksFor(lead)),
    ...others.map((item) => el("section", { class: "for-you-also" }, [
      el("h3", { class: "for-you-sentence", text: forYouSentence(item) }),
      ...cardBody(item, withLink(item), itemHooksFor(item)),
    ])),
  ];
  const node = el("section", { class: `for-you-card${step.stops ? " stops" : ""}`, tabindex: "-1", "aria-label": forYouSentence(lead, entry.hosts) }, nodes);
  node.dataset.key = `entry:${entry.key}`;
  node.dataset.hash = JSON.stringify(["open", entry.items, redraws, entry.items.some(isNextPressActive)]);
  return node;
}

/// The entries one press can answer: closed a row, open one card for them all.
function groupNodes(step, open) {
  const sentence = startStepSentence(step.entries.length);
  const head = [el("span", { class: "for-you-sentence", text: sentence }), stepMeta(step)];
  const items = step.entries.map((entry) => entry.lead);
  let node;
  if (open) {
    node = el("section", { class: "for-you-card", tabindex: "-1", "aria-label": sentence }, [
      el("div", { class: "for-you-head" }, head),
      ...groupBody(items, groupHooks),
    ]);
    node.dataset.key = `step:${step.key}`;
  } else node = rowNode(`step:${step.key}`, head, false, () => openStep(step));
  node.dataset.hash = JSON.stringify([open, items, open && redraws]);
  return [node];
}

const groupHooks = {
  redraw() {
    redraws += 1;
    renderForYou();
  },
  answered(started, refused) {
    for (const item of started) settled.add(settledKey(item));
    tell({
      head: started.length ? `${plural(started.length, "task")} ${started.length === 1 ? "is" : "are"} in the queue.` : "Nothing started.",
      text: refused.map(({ item, reason }) => `${item.refs.task_id} did not start: ${reason}`).join(" "),
      tone: refused.length ? "warn" : "",
    });
    redraws += 1;
    renderForYou();
    focusNext();
    clearDecisionCardCache();
    void readSlot("near");
    void readSlot("far");
    void refreshAttention();
  },
};

/// A step of several entries: its head, and once open its entries below it.
function stepNodes(step) {
  const open = step.key === openStepKey;
  if (step.key === START_STEP) return groupNodes(step, open);
  if (step.entries.length === 1) return [open ? cardNode(step.entries[0], step) : closedNode(step.entries[0], step)];
  const sentence = step.cause
    ? attentionCauseSentence(step.cause, step.entries.length)
    : forYouStepSentence(step.entries[0].lead, step.entries.length);
  const head = rowNode(`step:${step.key}`, [el("span", { class: "for-you-sentence", text: sentence }), stepMeta(step)], open, () => openStep(step));
  head.dataset.hash = JSON.stringify([sentence, step.entries.map((entry) => entry.items), open]);
  if (!open) return [head];
  const inside = step.entries.map((entry) => (entry.key === openEntryKey ? cardNode(entry, step) : closedNode(entry, step)));
  for (const node of inside) node.classList.add("inside");
  return [head, ...inside];
}

function scopeName(scope) {
  const at = scope.indexOf(":");
  const type = at > 0 ? scope.slice(0, at) : "";
  const name = at > 0 ? scope.slice(at + 1) : scope;
  return type === "workspace" ? workspaceDisplayName(name) || name : name;
}

const NAMES_SHOWN = 2;

/// The gaps of a read that may hide something from the operator. The server says
/// so with each: a failed run it could not see is an agent's either way.
function missedEntries(read) {
  return read.bodies.flatMap(degradedEntries).filter(waitsForOperator);
}

/// The places a read's limit left items of the operator unread. A host that
/// ignores `awaits` cut a mixed list, so any of them may be among the rest.
function cutPlaces(body) {
  if (!body.counts?.truncated) return [];
  if (!body.others) return [hostLabel()];
  return (body.counts.cut_places || []).map((place) => workspaceDisplayName(place) || place);
}

/// What the read does not cover, one line per part: silent hosts, and places
/// read in part or not at all. Empty when it covers all that may wait for the
/// operator.
function gapsOf(read) {
  const silent = new Set(read.bodies.flatMap((body) => [...unansweredHosts(body), ...acknowledgedOf(body)])
    .map((host) => host.name || host.machine_id));
  const partly = new Set([
    ...missedEntries(read).map((entry) => scopeName(entry.scope || "a source")),
    ...read.bodies.flatMap(cutPlaces),
  ].filter((name) => ![...silent].some((host) => host && host.toLowerCase() === name.toLowerCase())));
  const parts = [];
  if (read.pending) parts.push("Other workspaces are still being read");
  if (read.lost) parts.push("Other workspaces could not be read");
  if (silent.size) parts.push(`${listed([...silent])} did not answer`);
  if (partly.size > NAMES_SHOWN) parts.push(`${partly.size} workspaces were read only in part`);
  else if (partly.size) parts.push(`${listed([...partly])} ${partly.size === 1 ? "was" : "were"} read only in part`);
  return parts;
}

/// Whether all that is missing is one host that did not answer.
function silentOnly(read, gaps) {
  const silent = new Set(read.bodies.flatMap((body) => [...unansweredHosts(body), ...acknowledgedOf(body)])
    .map((host) => host.name || host.machine_id));
  return gaps.length === 1 && silent.size === 1 && !read.pending && !read.lost;
}

/// Why, by place: each distinct cause once, however many kinds it cost.
function gapCauses(read) {
  const causes = new Map();
  for (const entry of missedEntries(read)) {
    const name = scopeName(entry.scope || "a source");
    if (!causes.has(name)) causes.set(name, new Set());
    causes.get(name).add(degradedMessageText(entry.message));
  }
  return [...causes].map(([name, messages]) => [name, [...messages].join(" ")]);
}

/// What was not read, and that it may hold something for the operator. Its
/// causes unfold behind it.
function gapsNode(read, gaps, previous) {
  const causes = silentOnly(read, gaps) ? [] : gapCauses(read);
  const key = "for-you-gaps";
  if (read.pending && gaps.length === 1) return lineNode(key, { text: `${gaps[0]}…` });
  const again = linkButton("Read it again", () => { void refreshForYou(); });
  const node = lineNode(key, { head: `${gaps.join(". ")}.`, text: silentOnly(read, gaps) ? "It may hold something for you." : "Something for you may be missing.", tone: "warn" }, again);
  if (causes.length) {
    const details = el("details", { class: "for-you-causes" }, [
      el("summary", { text: "Why" }),
      el("ul", {}, causes.map(([name, text]) => el("li", { text: `${name}: ${text}` }))),
    ]);
    details.open = Boolean(previous?.querySelector("details")?.open);
    node.appendChild(details);
  }
  node.dataset.hash = JSON.stringify([gaps, causes]);
  return node;
}

function messageNode(key, lines) {
  const node = el("div", { class: "for-you-state" }, lines.map(([lineClass, text]) => el("p", { class: lineClass, text })));
  node.dataset.key = key;
  node.dataset.hash = JSON.stringify(lines);
  return node;
}

/// The last read failed. What the page showed before stays below it, as text.
function failureNode(read) {
  const cause = readFailureCause({ message: read.failure.message, networkFailure: read.failure.unanswered });
  const old = read.known ? ` Below is what it showed at ${clockTime(read.receivedAt)}; you cannot answer until it is read again.` : "";
  return lineNode("for-you-failure", {
    head: `This page could not be read at ${clockTime(read.failedAt)}.`, text: `${cause}${old}`, tone: "bad", role: "alert",
  }, linkButton("Read it again", () => { void refreshForYou(); }));
}

function clockTime(value) {
  return formatClock(new Date(value), { seconds: false, zone: false });
}

function emptyNode(read, gaps) {
  if (gaps.length) {
    return messageNode("for-you-empty", [
      ["for-you-message", "Nothing for you in what was read"],
      ["for-you-note", read.pending ? "The other workspaces follow." : `Read at ${clockTime(read.receivedAt)}.`],
    ]);
  }
  const hosts = new Set(read.bodies.flatMap(hostsOf).map((host) => host.machine_id || host.name)).size;
  const where = hosts > 1 ? `, on ${hosts === 2 ? "both" : `all ${hosts}`} hosts` : "";
  return messageNode("for-you-empty", [
    ["for-you-message", "Nothing needs you"],
    ["for-you-note", `Everything was read at ${clockTime(read.receivedAt)}${where}.`],
  ]);
}

/// An entry of a read that is old: its words, with nothing to press.
function oldNode(entry, asOf) {
  const node = el("div", { class: "for-you-item for-you-old" }, headNodes(entry, { asOf }));
  node.dataset.key = `old:${entry.key}`;
  node.dataset.hash = JSON.stringify(entry.items);
  return node;
}

function renderForYouCount(entries, steps = 0, { partly = false, old = false } = {}) {
  const n = entries ? entries.length : 0;
  const count = $("for-you-count");
  if (count) {
    const things = `${plural(n, "thing")} ${n === 1 ? "needs" : "need"} you`;
    count.textContent = n && !old ? `${things}${steps < n ? `, in ${plural(steps, "step")}` : ""}${partly ? ", maybe more" : ""}` : "";
  }
  const rail = $("rail-count-for-you");
  if (!rail) return;
  if (n) setRailCountText(rail, String(n), String(n));
  else rail.textContent = "";
  rail.classList.toggle("alert", n > 0);
  setBadgeDescription(rail, n ? `${plural(n, "item")} ${n === 1 ? "waits" : "wait"} for you` : "");
}

function renderForYouMeta(read) {
  const meta = $("for-you-meta");
  if (!meta) return;
  meta.textContent = read.known && !read.failure ? `as of ${formatClock(new Date(read.receivedAt), { seconds: false, zone: false })}` : "";
  meta.title = read.known ? `Read at ${formatDateTime(new Date(read.receivedAt), { seconds: true })}` : "";
}

export function renderForYou() {
  const body = $("for-you-body");
  if (!body) return;
  const read = forYouRead();
  renderForYouMeta(read);
  body.setAttribute("aria-busy", String(read.busy));
  if (read.failure?.unavailable && !read.known) {
    renderForYouCount(null);
    syncNodes(body, [messageNode("for-you-unavailable", [
      ["for-you-message", "This host cannot say what waits for you."],
      ["for-you-note", "Its Orbit is older than this page. Upgrade Orbit there."],
    ])]);
    return;
  }
  const nodes = [];
  if (read.failure) nodes.push(failureNode(read));
  if (!read.known) {
    renderForYouCount(null);
    if (!read.failure) {
      nodes.push(messageNode("for-you-loading", [
        ["for-you-message for-you-pending", "Reading what waits for you…"],
        ["for-you-note", "This can take a few seconds."],
      ]));
    }
    syncNodes(body, nodes);
    return;
  }
  const entries = entriesOf(read.items.filter((item) => waitsForOperator(item) && !isDismissedClosedItem(item) && !settled.has(settledKey(item))));
  const steps = stepsOf(entries);
  if (read.failure) {
    nodes.push(...steps.flatMap((step) => step.entries).map((entry) => oldNode(entry, read.receivedAt)), restNode(read));
    renderForYouCount(entries, steps.length, { old: true });
    syncNodes(body, nodes);
    return;
  }
  placeOpen(steps);
  const gaps = gapsOf(read);
  if (told) nodes.push(toldNode());
  if (gaps.length) nodes.push(gapsNode(read, gaps, body.querySelector(':scope > [data-key="for-you-gaps"]')));
  if (steps.length) nodes.push(...steps.flatMap(stepNodes));
  else nodes.push(emptyNode(read, gaps));
  nodes.push(restNode(read));
  renderForYouCount(entries, steps.length, { partly: gaps.length > 0 && !read.pending });
  const onCard = Boolean(document.activeElement?.matches?.("#for-you-body .for-you-card"));
  syncNodes(body, nodes);
  // A card drawn again keeps the focus that a new one took on opening.
  if (onCard) body.querySelector(".for-you-card")?.focus({ preventScroll: true });
}

/// Called when the view opens and on each dashboard tick while it is open: the
/// selected workspace first, then the others, never both at once.
export async function openForYou() {
  renderForYou();
  const due = (entry, after) => !entry || (!entry.busy && (entry.expired || (!answering() && !startingGroup() && Date.now() - entry.settledAt >= after)));
  const onScreen = () => Boolean($("for-you-body")?.offsetParent);
  const near = heldRead("near");
  if (due(near, REREAD_AFTER_MS)) await readSlot("near");
  else await near.promise;
  // The page may have been left while the first read ran.
  if (!onScreen()) return;
  if (hasElsewhere() && due(heldRead("far"), REREAD_ELSEWHERE_AFTER_MS)) await readSlot("far");
  if (onScreen()) void openAttention({ rereadAfterMs: REREAD_ELSEWHERE_AFTER_MS });
}

export async function refreshForYou() {
  clearDecisionCardCache();
  forgetCards();
  forgetGroup();
  await readSlot("near");
  await readSlot("far");
}

export function wireForYouPanel() {
  onAttentionRead(({ redraw }) => {
    if (redraw) redraws += 1;
    renderForYou();
  });
  onAttentionAct(expireReads);
  // Once the page is left, the next visit starts at the top with nothing said.
  window.addEventListener("hashchange", () => {
    setTimeout(() => {
      if ($("for-you-body")?.offsetParent) return;
      told = openStepKey = openEntryKey = null;
      openStepAt = 0;
      forgetCards();
      forgetGroup();
    });
  });
  onClockZoneChange(renderForYou);
}
