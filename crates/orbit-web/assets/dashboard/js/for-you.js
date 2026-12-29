// Orbit dashboard Work › For you: what waits for the operator, in words.
// Pure vanilla JS, split into ES modules with no build step.
//
// Lists the items whose `awaits` is `operator`, from every workspace the host
// serves, whichever one is selected. The page asks for those alone, so no list
// of other entries pushes one out, and gets the others as a count. The selected
// workspace is read first, the rest by a second read after it: one read of
// everything can run out of time on a busy workspace and lose it whole. An item
// is a sentence, a muted line and one action; its kind, host and run are behind
// it. Presses, answers and links are Attention's own. "Nothing waits" is said
// only over a complete read.

import {
  bindRunLink,
  captureWorkspaceVisit,
  el,
  formatAge,
  formatClock,
  formatDateTime,
  getHostRevision,
  getWorkspace,
  hostLabel,
  isAggregateView,
  isHttpUrl,
  isMultiWorkspace,
  onClockZoneChange,
  relativeTime,
  setBadgeDescription,
  setRailCountText,
  syncNodes,
  workspaceDisplayName, readFailureCause, readTime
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
  buildAttentionDetailParts,
  buildNextPressButton,
  canDismissCardWithoutOpenRequest,
  clearDecisionCardCache,
  dismissClosedItem,
  isDismissedClosedItem,
  isNextPressActive,
  isWriteNext,
  itemAgeText,
  linkHostFor,
} from './attention-actions.js';
import {
  attentionAsksChoice,
  attentionCause,
  attentionCauseSentence,
  attentionSentence,
  attentionSubject,
  attentionSubjectKey,
  listed,
} from './attention-words.js';
import { bodyCoversIncidents, closingNode } from './for-you-closing.js';
import { onDrainRead } from './operations-drain.js';
import { onBannerPaint } from './notices.js';
import { PHONE_SHEET_QUERY } from './task-shared.js';

const $ = (id) => document.getElementById(id);

// A phone lies on a table with this page open. A read this old is made again
// on the next dashboard tick, never while an item is open.
const REREAD_AFTER_MS = 5 * 60_000;
// The read of every workspace is the dearer one, so it is made less often, as
// is Attention's read behind its count in the rail.
const REREAD_ELSEWHERE_AFTER_MS = 15 * 60_000;

// A group of more than GROUP_MAX lines shows the first GROUP_SHOWN of them.
const GROUP_MAX = 6;
const GROUP_SHOWN = 5;

// The item whose detail is open, or null.
let openItemId = null;
// Sentences of the groups shown whole.
const wholeGroups = new Set();
// Raised when a press or a decision load changes what an item shows.
let redraws = 0;
// One-line transient status shown when a stale decision card closes or goes away.
let staleNotice = null;
let staleNoticeTimer = null;
const STALE_NOTICE_MS = 15_000;

function clearForYouNotice() {
  clearTimeout(staleNoticeTimer);
  staleNoticeTimer = null;
  if (staleNotice !== null) {
    staleNotice = null;
    renderForYou();
  }
}

function showForYouNotice(item, line) {
  const prefix = item?.refs?.task_id ? `${item.refs.task_id}: ` : "";
  staleNotice = `${prefix}${line}`;
  clearTimeout(staleNoticeTimer);
  staleNoticeTimer = setTimeout(() => {
    staleNoticeTimer = null;
    staleNotice = null;
    renderForYou();
  }, STALE_NOTICE_MS);
  renderForYou();
}

function staleNoticeNode(text) {
  const dismiss = el("button", {
    class: "doctor-copy",
    type: "button",
    text: "dismiss",
    "aria-description": "Hide this notice",
  });
  dismiss.addEventListener("click", clearForYouNotice);
  const node = el("div", { class: "for-you-notice", role: "status" }, [
    el("span", { class: "for-you-notice-text", text }),
    dismiss,
  ]);
  node.dataset.key = "for-you-notice";
  node.dataset.hash = text;
  return node;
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

/// The items as lines, one per subject, in the order of each subject's first
/// item. `lead` is the item with the most useful action and speaks for the line;
/// the `others` stand behind it, as they may hold something else to settle.
function linesOf(items) {
  const bySubject = new Map();
  for (const item of items) {
    const key = attentionSubjectKey(item);
    if (!bySubject.has(key)) bySubject.set(key, []);
    bySubject.get(key).push(item);
  }
  return [...bySubject.values()].map((group) => {
    const lead = group.reduce((best, item) => (actionWeight(item) > actionWeight(best) ? item : best));
    const hosts = [...new Set(group.map((item) => item.host?.name || "A host"))].sort();
    return {
      lead,
      others: group.filter((item) => item !== lead),
      items: group,
      severity: group[0].severity,
      sentence: attentionSentence(lead, hosts),
    };
  });
}

/// The cause a line may share with others: the line holds one item, and nothing
/// to answer or press here.
function sharedCause(line) {
  return line.items.length === 1 && actionWeight(line.lead) < 3 ? attentionCause(line.lead) : null;
}

/// Lines whose tasks wait for one same task become one line that opens it, where
/// the first of them stood.
function byCause(lines) {
  const members = new Map();
  for (const line of lines) {
    const cause = sharedCause(line);
    if (!cause) continue;
    if (!members.has(cause.key)) members.set(cause.key, []);
    members.get(cause.key).push(line);
  }
  return lines.flatMap((line) => {
    const cause = sharedCause(line);
    const waiting = cause ? members.get(cause.key) : [];
    if (waiting.length < 2) return [line];
    if (waiting[0] !== line) return [];
    return [{
      ...line,
      cause,
      waiting,
      items: waiting.flatMap((member) => member.items),
      sentence: attentionCauseSentence(cause, waiting.length),
    }];
  });
}

// Kinds about a host, a notice or a resident. They stand below what is about
// work, unless they are critical.
const BESIDE_WORK = new Set(["host_unhealthy", "notice_open", "resident_stalled"]);

/// A failing check of the doctor stops no work, however severe it calls itself,
/// unless it asks for a sign-in or says that work stands still.
function stopsNoWork(item) {
  return item.kind === "host_unhealthy" && item.detail?.cause === "doctor"
    && item.detail.sign_in_needed !== true && item.detail.work_stopped !== true;
}

function groupRank(lines) {
  if (lines.every((line) => line.items.every(stopsNoWork))) return 3;
  if (lines[0].severity === "critical") return 0;
  if (lines.some((line) => itemAction(line.lead).primary)) return 1;
  return BESIDE_WORK.has(lines[0].lead.kind) ? 3 : 2;
}

/// The lines by their sentence, so that it is said once. A group with something
/// critical comes first, then what is settled right here, then the rest of the
/// work, then what is beside it; each by its most severe and then its longest
/// waiting line, so age still lifts one.
function groupsOf(lines) {
  const bySentence = new Map();
  for (const line of lines) {
    if (!bySentence.has(line.sentence)) bySentence.set(line.sentence, []);
    bySentence.get(line.sentence).push(line);
  }
  const groups = [...bySentence].map(([sentence, members]) => {
    const since = members.flatMap((line) => line.items).map((item) => item.since).filter(Boolean).sort((a, b) => Date.parse(a) - Date.parse(b))[0];
    return { sentence, lines: members, severity: members[0].severity, since, rank: groupRank(members) };
  });
  return groups.sort((left, right) => left.rank - right.rank || compareItems(left, right));
}

function isOpenLine(line) {
  return line.items.some((item) => item.id === openItemId);
}

/// What a press or an answer of `item` calls back. Only the read that holds the
/// item is made again.
function itemHooksFor(item) {
  const refreshItem = () => {
    clearDecisionCardCache();
    const near = !hasElsewhere() || Boolean(heldRead("near")?.body?.items.some((held) => held.id === item.id));
    void readSlot(near ? "near" : "far");
    // An item of no workspace is in both reads.
    if (near && !item.workspace?.id) void readSlot("far");
    void refreshAttention();
  };
  return {
    ...attentionActionHooks,
    keepSelected: (id, settled) => { if (settled) openItemId = id; },
    pressTitle,
    pressLabel,
    omitEmptyChoice: true,
    onStaleDecision: (staleItem, line) => showForYouNotice(staleItem, line),
    onDismissItem: (dismissed) => {
      if (openItemId === dismissed.id) openItemId = null;
      redraws += 1;
      renderForYou();
      refreshItem();
    },
    refresh: refreshItem,
  };
}

/// A step's button says what it does where Orbit's one word would not.
function pressLabel(next) {
  return next.tool === "orbit.task.recover" && next.input?.action === "requeue" ? "Start again" : undefined;
}

/// The question the card of a press asks: the row's own action by its label,
/// any other step by what Orbit says it does.
function pressTitle(item, alsoIndex) {
  const action = itemAction(item);
  if (alsoIndex == null && action.press) return `${`${action.label} ${item.refs?.task_id || ""}`.trim()}?`;
  return (alsoIndex == null ? item.next : item.next?.also?.[alsoIndex])?.summary || "";
}

function plural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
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

function actionNode(item, action = itemAction(item)) {
  const className = action.primary ? "action ship for-you-action" : "action for-you-action";
  if (action.press) {
    return buildNextPressButton(item, item.next, null, itemHooksFor(item), { label: action.label, className });
  }
  if (action.open) {
    const button = el("button", { class: className, type: "button", text: action.label });
    button.addEventListener("click", () => toggleItem(item.id));
    return button;
  }
  const link = el("a", { class: className, text: action.label });
  if (action.href) {
    link.href = action.href;
    link.target = "_blank";
    link.rel = "noopener noreferrer";
  } else if (action.run) {
    bindRunLink(link, action.run, { host: linkHostFor(item), workspace: item.workspace?.id || null });
  } else {
    bindItemNavLink(link, action.hash, item);
  }
  return link;
}

/// The muted facts of an item. A host belongs to no workspace: the one its
/// check was read through is named only behind the line. `more` is how many
/// other items a folded line stands for.
function factNodes(item, prefix, more) {
  const facts = [];
  if (item.refs?.task_id) facts.push(el("span", { class: "mono", text: item.refs.task_id }));
  const workspace = item.kind === "host_unhealthy" ? "" : item.workspace?.name || item.workspace?.id;
  if (workspace) facts.push(el("span", { class: "for-you-name", text: workspace }));
  const age = itemAgeText(item);
  if (age) facts.push(el("span", { class: "mono", text: age, title: item.since ? `Since ${formatDateTime(item.since)}` : "" }));
  const closes = item.expires_at && (!item.refs?.decision_id || attentionAsksChoice(item));
  if (closes) {
    facts.push(el("span", { text: `closes ${relativeTime(item.expires_at)}`, title: formatDateTime(item.expires_at) }));
  }
  if (more) facts.push(el("span", { class: "for-you-others", text: `+${more} more` }));
  if (prefix && !closes) facts.push(el("span", { class: "for-you-name for-you-prefix", text: prefix }));
  return facts;
}

function detailNode(item) {
  const hooks = itemHooksFor(item);
  const { head, facts, reason, decision, next } = buildAttentionDetailParts(item, hooks);
  // The card of an open request asks the question itself, so the item's copy of
  // it stands only until the card is read. Its buttons are the next step; where
  // it has none to offer, the task's own controls are what is left.
  const asked = decision?.querySelector(".decision-fields") && (item.kind === "decision_open" || item.kind === "act_open" || !attentionAsksChoice(item));
  const detailActions = [];
  if (decision && !attentionAsksChoice(item) && item.refs?.task_id) {
    detailActions.push(actionNode(item, { label: "Open task", hash: `#tasks/${encodeURIComponent(item.refs.task_id)}` }));
  }
  if (canDismissCardWithoutOpenRequest(item)) {
    const dismiss = el("button", {
      class: "action for-you-action",
      type: "button",
      text: "Dismiss",
      "aria-description": "Remove this card from the list",
    });
    dismiss.addEventListener("click", (event) => {
      event.stopPropagation();
      dismissClosedItem(item, hooks);
    });
    detailActions.push(dismiss);
  }
  return el("div", { class: "for-you-detail" }, [
    asked ? null : reason,
    decision,
    decision ? null : next,
    detailActions.length ? el("div", { class: "for-you-detail-actions" }, detailActions) : null,
    facts,
    head,
  ].filter(Boolean));
}

/// Another item of the same line: its sentence, and what it asks or offers.
/// A line that names none of its tasks heads each with `heading` and `notes`,
/// and sets `offerTask` so an unfolded item still links to its own task.
function otherNode(item, heading = attentionSentence(item), notes = [], offerTask = false) {
  const action = itemAction(item);
  const parts = action.open ? buildAttentionDetailParts(item, itemHooksFor(item)) : null;
  const openTask = parts && offerTask && item.refs?.task_id
    ? actionNode(item, { label: "Open task", hash: `#tasks/${encodeURIComponent(item.refs.task_id)}` })
    : null;
  return el("section", { class: "for-you-other" }, [
    el("h3", { class: "for-you-sentence", text: heading }),
    ...notes,
    item.kind === "host_unhealthy" && item.workspace?.name
      ? el("span", { class: "for-you-subject", text: item.workspace.name })
      : null,
    ...(parts ? [parts.reason, parts.decision || parts.next, openTask] : [actionNode(item, action)]),
  ].filter(Boolean));
}

/// The tasks behind a line for a shared cause, each by its title and facts.
/// What all of them say is said once, above them.
function waitingNodes(waiting) {
  const sentences = waiting.map((member) => attentionSentence(member.lead));
  const shared = sentences.every((sentence) => sentence === sentences[0]);
  const note = (text) => el("span", { class: "for-you-subject", text });
  return [
    shared ? el("p", { class: "for-you-subject", text: sentences[0] }) : null,
    ...waiting.map(({ lead }, index) => otherNode(lead, attentionSubject(lead).title || lead.refs?.task_id, [
      el("span", { class: "for-you-facts" }, factNodes(lead, "", 0)),
      shared ? null : note(sentences[index]),
    ].filter(Boolean), true)),
  ].filter(Boolean);
}

/// The workspace all the tasks behind a line wait in, or none where they differ.
function sharedWorkspace(waiting) {
  const [first, ...rest] = waiting.map((member) => member.lead.workspace);
  return rest.every((workspace) => workspace?.id === first?.id) ? first : null;
}

/// `item` as a link to the task it waits for binds it: in that task's workspace,
/// which the cause names where it is not the item's own.
function awaitedIn(item, task) {
  return task.workspace_id ? { ...item, workspace: { id: task.workspace_id } } : item;
}

/// One line. On its own it says its sentence; in a group its head has said it,
/// and the line is a row that starts with what it is about. A line without a
/// title keeps its action beside the sentence.
function lineNode(line, grouped = false) {
  const { lead, others, sentence, cause } = line;
  const open = isOpenLine(line);
  // A line for a shared cause is about the task waited for, not the first waiting.
  const { title, prefix } = attentionSubject(cause ? { task: cause.task } : lead);
  // Its sentence names that task, so the facts name none.
  const about = cause ? { ...lead, refs: {}, expires_at: null, workspace: sharedWorkspace(line.waiting) } : lead;
  const place = lead.workspace?.name || lead.host?.name || lead.id;
  const facts = factNodes(about, prefix, open ? 0 : others.length);
  const factsNode = facts.length ? el("span", { class: "for-you-facts" }, facts) : null;
  const compact = !grouped && !title;
  const toggle = el("button", { class: "for-you-open", type: "button", "aria-expanded": String(open) }, [
    grouped ? null : el("span", { class: "for-you-sentence", text: sentence }),
    title || grouped ? el("span", { class: "for-you-subject", text: title || place }) : null,
    compact ? factsNode : null,
  ].filter(Boolean));
  toggle.addEventListener("click", () => toggleItem(open ? openItemId : lead.id));
  let detail = null;
  if (open && cause) {
    detail = el("div", { class: "for-you-detail" }, waitingNodes(line.waiting));
  } else if (open) {
    detail = detailNode(lead);
    detail.append(...others.map((item) => otherNode(item)));
  }
  let action = open ? null : actionNode(lead);
  if (cause) {
    action = actionNode(awaitedIn(lead, cause.task), { label: "Open task", hash: `#tasks/${encodeURIComponent(cause.task.task_id)}` });
  }
  const node = el(grouped ? "li" : "article", { class: `for-you-item severity-${line.severity || "low"}${compact ? " compact" : ""}` }, [
    grouped ? toggle : el("h2", { class: "for-you-head" }, [toggle]),
    compact ? action : el("div", { class: "for-you-foot" }, [factsNode, action].filter(Boolean)),
    detail,
  ].filter(Boolean));
  node.dataset.key = lead.id;
  node.dataset.hash = JSON.stringify([line.items, open, open || line.items.some(isNextPressActive) ? redraws : 0]);
  return node;
}

/// The frame of a group: its head, its list and the control for the rest. It
/// stays in place over redraws; `fillGroup` puts in what changes.
function groupNode(group) {
  const more = el("button", { class: "for-you-more", type: "button", "aria-expanded": "false" });
  more.addEventListener("click", () => {
    const list = more.previousElementSibling;
    const shown = list.children.length;
    wholeGroups.add(group.sentence);
    renderForYou();
    list.children[shown]?.querySelector(".for-you-open")?.focus();
  });
  const node = el("div", { class: "for-you-group" }, [
    el("h2", { class: "for-you-head" }, [
      el("span", { class: "for-you-sentence", text: group.sentence }),
      " ",
      el("span", { class: "for-you-group-count" }),
    ]),
    el("ul", { class: "for-you-rows", role: "list", "aria-label": group.sentence }),
    more,
  ]);
  node.dataset.key = `group:${group.sentence}`;
  node.dataset.hash = "";
  return node;
}

function fillGroup(node, group) {
  const [head, list, more] = node.children;
  const whole = wholeGroups.has(group.sentence) || group.lines.length <= GROUP_MAX || group.lines.slice(GROUP_SHOWN).some(isOpenLine);
  const shown = whole ? group.lines : group.lines.slice(0, GROUP_SHOWN);
  node.className = `for-you-group severity-${group.severity || "low"}`;
  head.lastElementChild.textContent = String(group.lines.length);
  syncNodes(list, shown.map((line) => lineNode(line, true)));
  more.hidden = whole;
  more.textContent = `${group.lines.length - shown.length} more`;
}

/// Places `nodes` and fills the frames of `groups` among them.
function syncForYou(body, nodes, groups) {
  syncNodes(body, nodes);
  const frames = new Map([...body.children].map((node) => [node.dataset.key, node]));
  for (const group of groups) if (group.lines.length > 1) fillGroup(frames.get(`group:${group.sentence}`), group);
}

function toggleItem(id) {
  openItemId = openItemId === id ? null : id;
  renderForYou();
  const node = openItemId && [...$("for-you-body").querySelectorAll(".for-you-item")].find((child) => child.dataset.key === id);
  // An item opened low on the screen would unfold out of sight.
  if (node && node.getBoundingClientRect().top > window.innerHeight / 2) node.scrollIntoView({ block: "start" });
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

function gapsNode(read, gaps, previous) {
  const causes = gapCauses(read);
  const line = el("span", { text: gaps.join(" · ") });
  const node = causes.length
    ? el("details", { class: "attention-degraded for-you-gaps" }, [
      el("summary", { class: "attention-degraded-title" }, [line]),
      el("ul", { class: "attention-degraded-list" }, causes.map(([name, text]) => el("li", { class: "attention-degraded-row" }, [
        el("span", { class: "attention-degraded-scope", text: name }),
        el("span", { class: "attention-degraded-message", text }),
      ]))),
    ])
    : el("div", { class: "attention-degraded for-you-gaps" }, [el("div", { class: "for-you-gaps-line" }, [line])]);
  if (causes.length) node.open = Boolean(previous?.open);
  node.dataset.key = "for-you-gaps";
  node.dataset.hash = JSON.stringify([gaps, causes]);
  return node;
}

function messageNode(key, className, lines, action = null) {
  const node = el("div", { class: className }, [
    ...lines.map(([lineClass, text]) => el("p", { class: lineClass, text })),
    action,
  ].filter(Boolean));
  node.dataset.key = key;
  node.dataset.hash = JSON.stringify(lines);
  return node;
}

function failureNode(read) {
  const cause = readFailureCause({ message: read.failure.message, networkFailure: read.failure.unanswered });
  const retry = el("button", { class: "action for-you-action", type: "button", text: "Try again" });
  retry.addEventListener("click", () => { void refreshForYou(); });
  // The page does not promise a retry: with an item open it reads again only
  // when asked, and **Try again** stands under these words.
  const lines = [["for-you-message", cause]];
  if (read.known) lines.push(["for-you-note", `Showing what was read at ${readTime(read.receivedAt)}.`]);
  const node = messageNode("for-you-failure", "for-you-state for-you-failure", lines, retry);
  node.setAttribute("role", "alert");
  return node;
}

function emptyNode(read, gaps) {
  const at = formatClock(new Date(read.receivedAt), { seconds: false });
  if (gaps.length || read.failure) {
    return messageNode("for-you-empty", "for-you-state", [
      ["for-you-message", "Nothing for you in what was read."],
      ["for-you-note", read.pending ? "The other workspaces follow." : `Read at ${at}. The rest is not known.`],
    ]);
  }
  const hosts = new Set(read.bodies.flatMap(hostsOf).map((host) => host.machine_id || host.name)).size;
  return messageNode("for-you-empty", "for-you-state", [
    ["for-you-message", "Nothing waits for you."],
    ["for-you-note", hosts > 1 ? `Read at ${at}. ${hosts === 2 ? "Both" : `All ${hosts}`} hosts answered.` : `Read at ${at}.`],
  ]);
}

function renderForYouCount(lines) {
  const count = $("for-you-count");
  if (count) count.textContent = lines?.length ? String(lines.length) : "";
  const rail = $("rail-count-for-you");
  if (!rail) return;
  const n = lines ? lines.length : 0;
  if (n) setRailCountText(rail, String(n), String(n));
  else rail.textContent = "";
  rail.classList.toggle("alert", n > 0);
  setBadgeDescription(rail, n ? `${plural(n, "item")} ${n === 1 ? "waits" : "wait"} for you` : "");
}

function renderForYouMeta(read) {
  const meta = $("for-you-meta");
  if (meta) {
    meta.textContent = read.busy ? "Reading…" : read.known ? `Read ${formatAge(new Date(read.receivedAt))} ago` : "";
    meta.title = read.known ? `Read at ${formatDateTime(new Date(read.receivedAt), { seconds: true })}` : "";
  }
  const refresh = $("for-you-refresh");
  if (refresh) refresh.disabled = read.busy;
}

export function renderForYou() {
  const body = $("for-you-body");
  if (!body) return;
  const read = forYouRead();
  renderForYouMeta(read);
  body.setAttribute("aria-busy", String(read.busy));
  if (read.failure?.unavailable && !read.known) {
    renderForYouCount(null);
    syncNodes(body, [messageNode("for-you-unavailable", "for-you-state", [
      ["for-you-message", "This host cannot say what waits for you."],
      ["for-you-note", "Its Orbit is older than this page. Upgrade Orbit there."],
    ])]);
    return;
  }
  const nodes = [];
  // The drain's facts and its readiness land after the page does.
  const closing = () => closingNode(read, renderForYou);
  if (read.failure) nodes.push(failureNode(read));
  if (!read.known) {
    renderForYouCount(null);
    if (!read.failure) {
      nodes.push(messageNode("for-you-loading", "for-you-state", [
        ["for-you-message for-you-pending", "Reading what waits for you…"],
        ["for-you-note", "This can take a few seconds."],
      ]));
    }
    nodes.push(closing());
    syncNodes(body, nodes);
    return;
  }
  const mine = byCause(linesOf(read.items.filter((item) => waitsForOperator(item) && !isDismissedClosedItem(item))));
  const groups = groupsOf(mine);
  if (!mine.some(isOpenLine)) openItemId = null;
  const gaps = gapsOf(read);
  if (staleNotice) nodes.push(staleNoticeNode(staleNotice));
  if (gaps.length) nodes.push(gapsNode(read, gaps, body.querySelector(":scope > .for-you-gaps")));
  if (mine.length) nodes.push(...groups.map((group) => (group.lines.length > 1 ? groupNode(group) : lineNode(group.lines[0]))));
  else nodes.push(emptyNode(read, gaps));
  nodes.push(closing());
  renderForYouCount(mine);
  syncForYou(body, nodes, groups);
}

/// Called when the view opens and on each dashboard tick while it is open: the
/// selected workspace first, then the others, never both at once.
export async function openForYou() {
  renderForYou();
  const due = (entry, after) => !entry || (!entry.busy && (entry.expired || (!openItemId && Date.now() - entry.settledAt >= after)));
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
  await readSlot("near");
  await readSlot("far");
}

export function wireForYouPanel() {
  const repaintOnScreen = () => {
    if ($("for-you-body")?.offsetParent) renderForYou();
  };
  onDrainRead(repaintOnScreen);
  onBannerPaint(repaintOnScreen);
  if (typeof window.matchMedia === "function") {
    window.matchMedia(PHONE_SHEET_QUERY).addEventListener("change", repaintOnScreen);
  }
  $("for-you-refresh")?.addEventListener("click", () => { void refreshForYou(); });
  onAttentionRead(({ redraw }) => {
    if (redraw) redraws += 1;
    renderForYou();
  });
  onAttentionAct(expireReads);
  onClockZoneChange(renderForYou);
}
