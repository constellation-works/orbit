// How the drain is, on a phone: one sentence with the state and since when, then
// the runs in flight. The Drain card leads with these at 760px and below and
// keeps its controls under them; wider screens do not draw this section.
//
// The state comes from the readiness answer the card already holds. Since when,
// and what is in flight, come from two run reads that follow the page's own
// refresh. A time that is not known is left out, and a read that does not answer
// never reads as idle.

import { captureWorkspaceVisit, el, fetchJson, formatAge, isAggregateView, pinnedInfoHint, readFailureCause, readTime, READ_RETRIES } from './common.js';
import { phoneRows } from './list-row.js';
import { REFRESH_INTERVAL_MS } from './polling.js';
import { drainCheckout } from './drain-start.js';
import { autoDrainAdmissionHold, autoDrainBlocked, autoDrainCounts, autoDrainIntentWords, autoDrainPhase, autoDrainPlural, autoDrainThrottleWords, autoDrainWhy } from './operations-drain-capacity.js';
import { autoDrainNumber, registerOperationsReset, runLink, selectedWorkspace } from './operations-shared.js';

const DRAIN_JOBS = new Set(["workspace_auto_pipeline", "workspace_pull_pipeline"]);
const IN_FLIGHT = new Set(["running", "retrying"]);

const emptyFacts = key => ({ key, readAt: 0, active: null, activeFailed: false, last: undefined });
let facts = emptyFacts("");
let flight = null;
// What the sentence last said, and of which card, for when that card's next
// readiness read does not answer.
let lastSaid = null;

registerOperationsReset(() => {
  facts = emptyFacts("");
  flight = null;
  lastSaid = null;
});

export function drainOnPhone() {
  return phoneRows.matches;
}

// "12:03 UTC" for a time today, else the date with it.
const since = value => value ? ` since ${readTime(value)}` : "";

// A card is one host's drain of one workspace; the board's own host is "".
const cardOf = (hostName, workspaceId) => `${hostName || ""}|${workspaceId || ""}`;

// Facts are used only for the card and the state they were read for: another
// target's runs never show, and a drain that starts, stops or ends takes the
// times read before it with it.
function readScope(payload, scope) {
  const visit = captureWorkspaceVisit();
  const workspaceId = scope?.workspace?.id || selectedWorkspace()?.id || "";
  const { phase, live } = autoDrainPhase(payload);
  const card = cardOf(scope?.hostName, workspaceId);
  const isCurrent = () => scope ? scope.isCurrent() : visit.isCurrent();
  // The address already names the target's host and workspace, so it is asked
  // as it stands: fetchJson must not put the header's host in front of it.
  const asAddressed = { isCurrent, path: address => address };
  return {
    card,
    key: [card, visit.revision, phase, live.runId, live.pullRunId].join("|"),
    isCurrent,
    get: (route, query) => {
      // A scoped card's path already carries its workspace.
      const address = scope ? `${scope.path(route)}&${query}` : visit.path(`${route}?${query}`);
      return fetchJson(address, { visit: asAddressed });
    },
  };
}

// The task runs in flight, deepest first: a wrapper whose child is also listed
// is the same work said twice.
function runsInFlight(known) {
  if (!known.active) return null;
  const rows = known.active.filter(run => IN_FLIGHT.has(run.state) && run.task_ids?.length && !DRAIN_JOBS.has(run.job_id));
  const parents = new Set(rows.map(run => run.parent_run_id).filter(Boolean));
  return rows.filter(run => !parents.has(run.run_id));
}

// A hold's words, as a sentence of their own.
const said = text => text ? ` ${text[0].toUpperCase()}${text.slice(1)}` : "";

// What holds the next task back while a window or a pull drain is open.
// `stop` is that a cause outside the tasks lets nothing start at all.
function holdWords(payload, inFlight) {
  const { capacity, pulling } = autoDrainPhase(payload);
  const counts = autoDrainCounts(payload);
  const blocked = autoDrainBlocked(payload).length;
  const why = autoDrainWhy(capacity, counts, blocked, { pull: pulling });
  const hold = autoDrainAdmissionHold(capacity, { pull: pulling });
  const total = counts.eligible + counts.waiting;
  const more = total
    ? `${autoDrainPlural(total, "more task")} ${total === 1 ? "waits" : "wait"}.`
    : "";
  if (hold) {
    // A CPU-light budget still admits, and a shutdown still ahead holds nothing.
    const later = capacity.host_shutdown && capacity.host_shutdown_holding === false && !capacity.resource_throttle;
    return { stop: !inFlight && !later && !hold.summary.includes("may start"), text: hold.summary, detail: hold.detail };
  }
  const free = autoDrainNumber(capacity.free_slots);
  if (Number.isFinite(free) && free <= 0) {
    return inFlight ? { text: more, detail: why.detail } : { stop: true, text: why.summary, detail: why.detail };
  }
  if (counts.eligible > 0) return { text: "" };
  if (!counts.waiting) return { text: "Backlog is empty." };
  const detail = [blocked ? why.summary : "", why.detail].filter(Boolean).join("\n");
  if (inFlight) return { text: more, detail };
  const unready = counts.waiting === 1 ? "waits and is not ready" : "wait and are not ready";
  return { text: `Nothing to start: ${autoDrainPlural(counts.waiting, "task")} ${unready}.`, detail };
}

// The sentence: what state, since when, and why it is not running as wished.
function stateWords(payload, known) {
  const { capacity, phase, live, pulling } = autoDrainPhase(payload);
  if (phase === "unreachable") {
    return { state: "unknown", text: `No answer from ${payload.host_name || "the host"}, so its drain state is not known.` };
  }
  const started = id => known.active?.find(run => run.run_id === id)?.started_at;
  const inFlight = Boolean(runsInFlight(known)?.length) || Number(capacity.running_admitted_workers) > 0;
  const open = (from, until) => {
    const hold = holdWords(payload, inFlight);
    const nothing = hold.stop ? ", but nothing can start" : "";
    return { state: "running", text: `${from}${until}${nothing}.${said(hold.text)}`, detail: hold.detail };
  };
  if (pulling || (phase === "idle" && live.pullRunId)) {
    return open(`Pulling${since(started(live.pullRunId))}`, "");
  }
  const breaker = payload.drain_keeper?.breaker;
  if (phase === "draining") {
    const from = started(capacity.drain_status_run_id || live.runId);
    return open(`Running${since(from)}`, capacity.ends_at ? `, until ${readTime(capacity.ends_at)}` : "");
  }
  if (phase === "winding_down") {
    const still = `${autoDrainPlural(Number(capacity.running_admitted_workers) || 0, "run")} still finishing`;
    const stop = capacity.admissions_stop;
    if (stop) {
      return { state: "stopped", text: `Stopped${since(stop.stopped_at)} by ${stop.actor || "unknown"}: ${still}.`, detail: stop.reason };
    }
    return { state: "stopped", text: `Stopped${since(capacity.ends_at)}, when the window closed: ${still}.` };
  }
  const stalled = (capacity.queued_drains || []).find(drain => drain?.wait_reason === "stalled_launcher");
  if (stalled) return { state: "stuck", text: "Stuck: the next window's launcher stopped before starting it." };
  if (breaker?.open) {
    const failed = autoDrainPlural(breaker.failed_in_last_hour, "drain");
    return { state: "stuck", text: `Stuck${since(payload.drain_keeper.last_decision?.at)}: the standing drain stopped retrying after ${failed} failed within an hour.` };
  }
  let text = known.last === null ? "Idle. No window has run here." : `Idle${since(known.last)}.`;
  const intent = payload.drain_intent;
  if (intent?.intent === "paused") text += ` Paused by ${intent.by || "unknown"}${since(intent.at)}.`;
  else if (intent?.intent === "on") text += " Set to stay on, but no window is open.";
  else if (intent?.intent === "unknown") text += " Whether it should be on did not answer.";
  let detail = "";
  if (capacity.host_shutdown || capacity.resource_throttle) {
    const why = autoDrainWhy(capacity, autoDrainCounts(payload), autoDrainBlocked(payload).length);
    text += said(why.summary);
    detail = why.detail;
  }
  return { state: "idle", text, detail };
}

// A phone draws no intent line and no throttle box: their words are in the
// sentence's hint.
function sentence(payload, known) {
  const words = stateWords(payload, known);
  if (words.state === "unknown") return words;
  const more = [words.detail, autoDrainIntentWords(payload)?.detail, autoDrainThrottleWords(payload.capacity)];
  return { ...words, detail: more.filter(Boolean).join("\n") };
}

function flightRow(run, workspaceId) {
  const [task] = run.tasks || [];
  const id = task?.id || run.task_ids[0];
  const more = run.task_ids.length > 1 ? ` +${run.task_ids.length - 1}` : "";
  const link = runLink(run.run_id, workspaceId, "");
  link.className = "drain-flight";
  link.dataset.drainFocus = `flight:${run.run_id}`;
  const started = run.started_at || run.created_at;
  link.append(
    el("span", { class: "drain-flight-title", text: task?.title || id }),
    el("span", {
      class: "drain-flight-facts",
      text: [`${id}${more}`, started ? formatAge(started) : ""].filter(Boolean).join(" · "),
    }),
    el("span", { class: "drain-flight-go", text: "›", "aria-hidden": "true" }),
  );
  return link;
}

// When each readiness answer arrived: what it says was last known then, however
// often and however late it is drawn.
const arrivedAt = new WeakMap();

// What is held for the card and state a read is for: the runs only when they are its own.
const knownFor = read => facts.key === read.key ? facts : emptyFacts(read.key);

/// Note that `payload` has just arrived for `scope`'s card. What it says is the
/// last known for that card, for a later read that does not answer. The desktop
/// never draws the sentence, so this is where that is kept. A redraw keeps the
/// arrival it had.
export function noteDrainAnswer(payload, scope) {
  if (!payload || arrivedAt.has(payload)) return;
  const at = new Date().toISOString();
  arrivedAt.set(payload, at);
  const read = readScope(payload, scope);
  lastSaid = { card: read.card, state: stateWords(payload, knownFor(read)).state, at };
}

// The sentence from what is held for this card and state.
function say(payload, scope) {
  const known = knownFor(readScope(payload, scope));
  return { words: sentence(payload, known), known };
}

/// The words the card leads with, for a view that says how the drain is.
export function drainSentence(payload, scope) {
  return say(payload, scope).words;
}

/// The section at the top of the card.
export function drainPhoneNow(payload, scope) {
  const { words: { state, text, detail }, known } = say(payload, scope);
  const line = el("p", { class: "drain-sentence", text });
  line.dataset.state = state;
  const section = el("div", { class: "drain-now" }, [
    detail ? el("div", { class: "drain-sentence-row" }, [line, pinnedInfoHint(detail)]) : line,
  ]);
  const runs = runsInFlight(known);
  if (runs?.length) {
    const workspaceId = scope?.workspace?.id || selectedWorkspace()?.id;
    const list = el("div", { class: "drain-flights" }, runs.map(run => flightRow(run, workspaceId)));
    list.setAttribute("role", "group");
    list.setAttribute("aria-label", "Runs in flight");
    section.append(list);
  } else if (known.activeFailed) {
    section.append(el("p", { class: "drain-flight-unread", text: "The runs in flight did not answer." }));
  }
  return section;
}

// The Drain page is what is on screen, not only painted: every page reads
// readiness for the chrome, and those reads add nothing here.
function drainPageShown() {
  return !document.hidden && Boolean(document.getElementById("dock-pane-drain")?.getClientRects().length);
}

// When the last drain here ended. A host that pulls runs another job than an
// owner. Null when none has run; no time while one of them has not finished.
async function readLastEnd(read, job) {
  const page = await read.get("/api/job-runs", `job_id=${job}&limit=5`);
  if (!Array.isArray(page?.items)) throw new Error("no run list");
  if (!page.items.length) return null;
  if (page.items.some(run => !run.finished_at)) return undefined;
  return page.items.map(run => run.finished_at).sort((a, b) => Date.parse(a) - Date.parse(b)).pop();
}

/// Reads the runs in flight, and when idle the last drain's end, then calls
/// `repaint`. Only for the Drain page on screen, and no more often than the
/// page refreshes.
export function refreshDrainPhoneFacts(payload, scope, repaint) {
  if (drainOnPhone() && drainPageShown()) refreshDrainSentenceFacts(payload, scope, repaint);
}

/// The same reads for a view that shows the sentence outside the card.
export function refreshDrainSentenceFacts(payload, scope, repaint) {
  if (document.hidden || payload?.host_unreachable || (!scope && isAggregateView())) return;
  const read = readScope(payload, scope);
  if (facts.key !== read.key) facts = emptyFacts(read.key);
  // A second view of the same card waits for the read already under way.
  if (flight?.key === read.key) {
    void flight.done.then(() => {
      if (read.isCurrent()) repaint();
    });
    return;
  }
  if (Date.now() - facts.readAt < REFRESH_INTERVAL_MS) return;
  const mine = facts;
  mine.readAt = Date.now();
  const active = read.get("/api/job-runs", "state=active&limit=200").then(page => {
    if (!Array.isArray(page?.items)) throw new Error("no run list");
    mine.active = page.items;
    mine.activeFailed = false;
  }).catch(error => {
    mine.active = null;
    mine.activeFailed = true;
    console.error(error);
  });
  const job = payload.replica === true || drainCheckout(payload).replica ? "workspace_pull_pipeline" : "workspace_auto_pipeline";
  const last = autoDrainPhase(payload).phase !== "idle" ? Promise.resolve() : readLastEnd(read, job).then(end => {
    mine.last = end;
  }).catch(error => {
    mine.last = undefined;
    console.error(error);
  });
  const done = Promise.all([active, last]).finally(() => {
    if (flight?.done === done) flight = null;
  });
  flight = { key: read.key, done };
  void done.then(() => {
    if (facts === mine && read.isCurrent()) repaint();
  });
}

/// What is said of a card whose readiness read did not answer.
/// With `saidAbove`, the page has already said why: only the drain's part stays.
export function drainUnansweredWords(error, hostName, workspaceId, { saidAbove = false } = {}) {
  const last = lastSaid && lastSaid.card === cardOf(hostName, workspaceId) && lastSaid.state !== "unknown" ? lastSaid : null;
  // Said alone, the sentence has no cause before it to give "it" a subject.
  if (saidAbove) return last ? `At ${readTime(last.at)} the drain was ${last.state}.` : "Whether a drain is running is not known.";
  const known = last ? ` At ${readTime(last.at)} it was ${last.state}.` : " Whether it is draining is not known.";
  return `${readFailureCause(error)}${known} ${error?.remedy || READ_RETRIES}`;
}

/// The readiness read did not answer: the sentence says so, and what it last
/// knew, in place of a state that may have changed.
export function drainPhoneUnanswered(body, error, hostName, workspaceId) {
  if (!drainOnPhone() || !body) return;
  const line = el("p", { class: "drain-sentence", text: drainUnansweredWords(error, hostName, workspaceId) });
  line.dataset.state = "unknown";
  const section = el("div", { class: "drain-now" }, [line]);
  // The sentence leads, above the panel's own note of the failed refresh.
  body.querySelector(":scope > .drain-now")?.remove();
  body.prepend(section);
}
