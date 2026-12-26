// How the drain is, on a phone: one sentence with the state and since when, then
// the runs in flight. The Drain card leads with these at 760px and below and
// keeps its controls under them; wider screens do not draw this section.
//
// The state comes from the readiness answer the card already holds. Since when,
// and what is in flight, come from two run reads that follow the page's own
// refresh. A time that is not known is left out, and a read that does not answer
// never reads as idle.

import { captureWorkspaceVisit, el, fetchJson, formatAge, formatDateTime, infoHint, isAggregateView } from './common.js';
import { phoneRows } from './list-row.js';
import { REFRESH_INTERVAL_MS } from './polling.js';
import { drainCheckout } from './drain-start.js';
import { autoDrainBlocked, autoDrainCounts, autoDrainPhase, autoDrainPlural, autoDrainWhy } from './operations-drain-capacity.js';
import { registerOperationsReset, runLink, selectedWorkspace } from './operations-shared.js';

const DRAIN_JOBS = new Set(["workspace_auto_pipeline", "workspace_pull_pipeline"]);
const IN_FLIGHT = new Set(["running", "retrying"]);

const emptyFacts = key => ({ key, readAt: 0, active: null, activeFailed: false, last: undefined });
let facts = emptyFacts("");
let flight = null;
// What the sentence last said, for when the next readiness read does not answer.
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
function when(value) {
  const text = formatDateTime(value);
  const today = formatDateTime(new Date().toISOString());
  return text.slice(0, 10) === today.slice(0, 10) ? text.slice(11) : text;
}

const since = value => value ? ` since ${when(value)}` : "";

// Facts belong to one card in one state: a drain that starts, stops or ends
// takes the times read before it with it.
function readScope(payload, scope) {
  const visit = captureWorkspaceVisit();
  const workspaceId = scope?.workspace?.id || selectedWorkspace()?.id || "";
  const { phase, live } = autoDrainPhase(payload);
  return {
    key: [scope?.hostName || "", workspaceId, visit.revision, phase, live.runId, live.pullRunId].join("|"),
    isCurrent: () => scope ? scope.isCurrent() : visit.isCurrent(),
    // A scoped card's path already carries its workspace.
    path: (route, query = "") => {
      if (scope) return `${scope.path(route)}${query ? `&${query}` : ""}`;
      return visit.path(`${route}${query ? `?${query}` : ""}`);
    },
  };
}

// The task runs in flight, deepest first: a wrapper whose child is also listed
// is the same work said twice.
function runsInFlight() {
  if (!facts.active) return null;
  const rows = facts.active.filter(run => IN_FLIGHT.has(run.state) && run.task_ids?.length && !DRAIN_JOBS.has(run.job_id));
  const parents = new Set(rows.map(run => run.parent_run_id).filter(Boolean));
  return rows.filter(run => !parents.has(run.run_id));
}

// A hold's words, as a sentence of their own.
const said = text => text ? ` ${text[0].toUpperCase()}${text.slice(1)}` : "";

// What the recorded pause says beyond who and when. The card's own intent note
// is left out on a phone, so the sentence's hint carries it.
function pauseDetail(intent) {
  if (intent?.intent !== "paused") return "";
  return [
    `Paused from ${intent.source || "an unknown surface"}.`,
    intent.reason ? `Reason: ${intent.reason}` : "",
    "Starting a drain by hand lifts the pause.",
  ].filter(Boolean).join("\n");
}

// The sentence: what state, since when, and why it is not running as wished.
function sentence(payload) {
  const { capacity, phase, live, pulling } = autoDrainPhase(payload);
  if (phase === "unreachable") {
    return { state: "unknown", text: `No answer from ${payload.host_name || "the host"}, so its drain state is not known.` };
  }
  const started = id => facts.active?.find(run => run.run_id === id)?.started_at;
  const counts = autoDrainCounts(payload);
  const why = autoDrainWhy(capacity, counts, autoDrainBlocked(payload).length, { pull: pulling });
  if (pulling || (phase === "idle" && live.pullRunId)) {
    return { state: "running", text: `Pulling${since(started(live.pullRunId))}.${said(why.summary)}`, detail: why.detail };
  }
  const breaker = payload.drain_keeper?.breaker;
  if (phase === "draining") {
    const from = started(capacity.drain_status_run_id || live.runId);
    const until = capacity.ends_at ? `, until ${when(capacity.ends_at)}` : "";
    // Nothing starts and nothing runs: the page says so and why, without
    // judging it a fault.
    const nothing = why.held && Number(capacity.running_admitted_workers) === 0 ? ", but nothing can start" : "";
    return { state: "running", text: `Running${since(from)}${until}${nothing}.${said(why.summary)}`, detail: why.detail };
  }
  if (phase === "winding_down") {
    const still = `${autoDrainPlural(Number(capacity.running_admitted_workers) || 0, "run")} still finishing`;
    const stop = capacity.admissions_stop;
    if (stop) {
      const detail = [stop.reason, pauseDetail(payload.drain_intent)].filter(Boolean).join("\n");
      return { state: "stopped", text: `Stopped${since(stop.stopped_at)} by ${stop.actor || "unknown"}: ${still}.`, detail };
    }
    return { state: "stopped", text: `Stopped${since(capacity.ends_at)}, when the window closed: ${still}.` };
  }
  const stalled = (capacity.queued_drains || []).find(drain => drain?.wait_reason === "stalled_launcher");
  if (stalled) return { state: "stuck", text: "Stuck: the next window's launcher stopped before starting it." };
  if (breaker?.open) {
    const failed = autoDrainPlural(breaker.failed_in_last_hour, "drain");
    return { state: "stuck", text: `Stuck${since(payload.drain_keeper.last_decision?.at)}: the standing drain stopped retrying after ${failed} failed within an hour.` };
  }
  let text = facts.last === null ? "Idle. No window has run here." : `Idle${since(facts.last)}.`;
  const intent = payload.drain_intent;
  let detail = "";
  if (intent?.intent === "paused") {
    text += ` Paused by ${intent.by || "unknown"}${since(intent.at)}.`;
    detail = pauseDetail(intent);
  } else if (intent?.intent === "on") {
    text += " Set to stay on, but no window is open.";
  } else if (intent?.intent === "unknown") {
    text += " Whether it should be on did not answer.";
    detail = intent.error || "";
  }
  if (capacity.host_shutdown || capacity.resource_throttle) {
    text += said(why.summary);
    detail = [detail, why.detail].filter(Boolean).join("\n");
  }
  return { state: "idle", text, detail };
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
  );
  return link;
}

/// The section at the top of the card.
export function drainPhoneNow(payload, scope) {
  const { state, text, detail } = sentence(payload);
  lastSaid = { state, at: new Date().toISOString() };
  const line = el("p", { class: "drain-sentence", text });
  line.dataset.state = state;
  const section = el("div", { class: "drain-now" }, [
    detail ? el("div", { class: "drain-sentence-row" }, [line, infoHint(detail)]) : line,
  ]);
  const runs = runsInFlight();
  if (runs?.length) {
    const workspaceId = scope?.workspace?.id || selectedWorkspace()?.id;
    const list = el("div", { class: "drain-flights" }, runs.map(run => flightRow(run, workspaceId)));
    list.setAttribute("role", "group");
    list.setAttribute("aria-label", "Runs in flight");
    section.append(list);
  } else if (facts.activeFailed) {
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
  const page = await fetchJson(read.path("/api/job-runs", `job_id=${job}&limit=5`));
  if (!Array.isArray(page?.items)) throw new Error("no run list");
  if (!page.items.length) return null;
  if (page.items.some(run => !run.finished_at)) return undefined;
  return page.items.map(run => run.finished_at).sort((a, b) => Date.parse(a) - Date.parse(b)).pop();
}

/// Reads the runs in flight, and when idle the last drain's end, then calls
/// `repaint`. Only for the Drain page on screen, and no more often than the
/// page refreshes.
export function refreshDrainPhoneFacts(payload, scope, repaint) {
  if (!drainOnPhone() || !drainPageShown() || payload?.host_unreachable || (!scope && isAggregateView())) return;
  const read = readScope(payload, scope);
  if (facts.key !== read.key) facts = emptyFacts(read.key);
  if (flight === read.key || Date.now() - facts.readAt < REFRESH_INTERVAL_MS) return;
  flight = read.key;
  facts.readAt = Date.now();
  const active = fetchJson(read.path("/api/job-runs", "state=active&limit=200")).then(page => {
    if (!Array.isArray(page?.items)) throw new Error("no run list");
    facts.active = page.items;
    facts.activeFailed = false;
  }).catch(error => {
    facts.active = null;
    facts.activeFailed = true;
    console.error(error);
  });
  const job = payload.replica === true || drainCheckout(payload).replica ? "workspace_pull_pipeline" : "workspace_auto_pipeline";
  const last = autoDrainPhase(payload).phase !== "idle" ? Promise.resolve() : readLastEnd(read, job).then(end => {
    facts.last = end;
  }).catch(error => {
    facts.last = undefined;
    console.error(error);
  });
  void Promise.all([active, last]).then(() => {
    if (facts.key === read.key && read.isCurrent()) repaint();
  }).finally(() => {
    if (flight === read.key) flight = null;
  });
}

/// The readiness read did not answer: the sentence says so, and what it last
/// knew, in place of a state that may have changed.
export function drainPhoneUnanswered(body) {
  if (!drainOnPhone() || !body) return;
  const known = lastSaid && lastSaid.state !== "unknown"
    ? ` At ${when(lastSaid.at)} it was ${lastSaid.state === "idle" ? "idle" : lastSaid.state}.`
    : " Whether it is draining is not known.";
  const line = el("p", { class: "drain-sentence", text: `No answer from Orbit.${known}` });
  line.dataset.state = "unknown";
  const section = el("div", { class: "drain-now" }, [line]);
  const old = body.querySelector(":scope > .drain-now");
  if (old) old.replaceWith(section);
  else body.prepend(section);
}
