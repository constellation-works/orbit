// Mounts the Delivery section into a task's detail: reads the owner's claims,
// carries out the operator's decision and reports its outcome in one line
// above the state.

import { captureWorkspaceVisit, el, patchJson } from './common.js';
import { approveHandoff, consoleGeneration, invalidateDistributedConsole, lastKnownConsole, loadDistributedConsole, newRequestId, peekDistributedConsole, recoverClaim, retryHandoff, revokeHandoff, taskConsole } from './distributed.js';
import { buildDeliverySection, buildDeliveryWarning, inPlaceOf } from './delivery-section.js';
import { sentence } from './delivery-state.js';

const FEEDBACK_TTL_MS = 20000;

// The outcome of the operator's last action on each task. It outlives the
// section that reported it: the detail is rebuilt once the action changes the
// task, and a line written only to the old section would be lost with it.
const outcomes = new Map();
// The section on screen. A dialog can outlive the section that opened it, so an
// outcome goes to the one that shows the task now, and a replaced section no
// longer writes anything.
let latest = null;

const REQUESTS = {
  approve: (claim, _args, requestId) => approveHandoff(claim, requestId),
  retry: (claim, { reason }, requestId) => retryHandoff(claim, reason, requestId),
  withdraw: (claim, { reason }, requestId) => revokeHandoff(claim, reason, requestId),
  end: (claim, { reason, status }, requestId) => claim.owner
    ? patchJson(`/api/tasks/${encodeURIComponent(claim.task_id)}`, { status, comment: reason })
    : recoverClaim(claim, reason, status, requestId),
};

function outcomeText(key, claim, body) {
  const result = body?.result || {};
  if (key === "approve") return claim.held_pull_request ? "Approved. Orbit is merging this version." : "Approved.";
  if (key === "withdraw") return "Approval withdrawn.";
  if (key === "retry") {
    return result.attempt ? `Landing try ${result.attempt} started${result.run_id ? `, run ${result.run_id}` : ""}.` : "Landing started again.";
  }
  const status = result.task_status ? String(result.task_status).replace(/_/g, " ") : null;
  const done = claim.phase === "failed" ? "Task moved." : "Attempt ended.";
  return status ? `${done} ${claim.task_id} is now in ${status}.` : done;
}

function feedbackNode({ text, kind, remedy }) {
  const role = kind === "error" ? "alert" : "status";
  return el("div", { class: `delivery-feedback ${kind}`, role }, [text, remedy ? el("p", { text: remedy }) : null]);
}

/// The Delivery tab's content for `taskId`. It stays hidden while this workspace
/// holds no claim for the task, which is the normal case; a replica checkout
/// keeps it hidden too, since the owner machine holds claim state. `onContent`
/// says whether there is anything to show, `onConsole` hands on every read that
/// lands, `onConsoleError` reports a failed read, `onConsoleRetry` reports that
/// a failed read is being tried again, and `hold` and `pullRequest` come from
/// the task's record.
export function buildDeliveryPanel(taskId, { onTaskChanged, onContent, onConsole, onConsoleError, onConsoleRetry, hold, pullRequest } = {}) {
  const container = el("div", { class: "delivery-panel" });
  const visit = captureWorkspaceVisit();
  let lastConsole = lastKnownConsole(taskId);
  const announce = (shown) => {
    container.hidden = !shown;
    onContent?.(shown);
  };

  const isShown = () => latest === own && visit.isCurrent();

  const remember = (text, kind, remedy = null) => {
    if (visit.isCurrent()) outcomes.set(taskId, { text, kind, remedy, at: Date.now(), generation: consoleGeneration() });
  };

  // The last outcome, while it is recent and about the read now on screen.
  const recentOutcome = () => {
    const outcome = outcomes.get(taskId);
    return outcome?.generation === consoleGeneration() && Date.now() - outcome.at < FEEDBACK_TTL_MS ? outcome : null;
  };

  const showOutcome = () => {
    const outcome = recentOutcome();
    if (!isShown() || !outcome) return;
    container.querySelector(".delivery-feedback")?.remove();
    const note = feedbackNode(outcome);
    container.prepend(note);
    carryFocus(note);
  };

  // The pressed control is gone once the section repaints, and focus falls to
  // the page. Put it on the outcome, or else on what the section now shows, so
  // a keyboard or screen-reader user lands where the result is.
  const focusOutcome = () => {
    if (!isShown()) return;
    const target = [".delivery-feedback", "button.delivery-button", ".delivery-button", ".delivery-now"]
      .map((selector) => container.querySelector(selector)).find(Boolean);
    if (target && !target.matches("a, button")) target.tabIndex = -1;
    target?.focus();
    const outcome = recentOutcome();
    // Without a target the section is still reading: the outcome takes focus
    // once it shows.
    if (outcome) outcome.focused = target || document.body;
  };

  // Take focus for the rebuilt copy of an outcome, only while focus is still on
  // the old line or has fallen to the page.
  const carryFocus = (note) => {
    const outcome = recentOutcome();
    if (!outcome?.focused) return;
    // A render from the cached read runs before the caller has placed the
    // rebuilt section on the page, where it could not take focus yet.
    setTimeout(() => {
      // A section replaced in the meantime leaves the focus to its successor.
      if (!isShown() || !note.isConnected) return;
      const active = document.activeElement;
      const free = !active || active === document.body || active === outcome.focused;
      outcome.focused = free ? note : null;
      if (!free) return;
      note.tabIndex = -1;
      note.focus();
    }, 0);
  };

  const render = (payload) => {
    if (!isShown()) return;
    const console = taskConsole(payload, taskId);
    lastConsole = console;
    container.replaceChildren();
    onConsole?.(console);
    if (!console.claims.length && !console.owner?.has_card) {
      announce(false);
      return;
    }
    // One replay identity per rendered section and decision: a retry of the
    // same choice replays the stored outcome, a different choice is a new one.
    const requestIds = new Map();
    const run = (key, claim, args, onAnswer, button) => {
      const identity = JSON.stringify([key, claim.claim_id, args.status || "", args.reason || ""]);
      if (!requestIds.has(identity)) requestIds.set(identity, newRequestId());
      return act(key, claim, () => REQUESTS[key](claim, args, requestIds.get(identity)), onAnswer, button);
    };
    container.append(buildDeliverySection(console.claims, { ...console, hold, pullRequest, run }));
    showOutcome();
    announce(true);
  };

  // A failed read is one line with a way to try again. After an action it also
  // carries the outcome, so an error never hides that the action went through.
  // When the last read left a warning, keep those facts visible and offer read
  // recovery instead of unavailable claim actions. While the retry is in
  // flight (`reading`), the same lines say so in place of the error.
  const paintUnread = (error, outcome, reading) => {
    const readError = error || "unknown error";
    const retryRead = () => {
      paintUnread(error, outcome, true);
      onConsoleRetry?.(error);
      refresh(outcome).then(focusOutcome);
    };
    const warning = lastConsole?.claims?.length
      ? buildDeliveryWarning(lastConsole.claims, {
        ...lastConsole, hold, pullRequest, readError, reading, onAction: retryRead, idPrefix: "delivery-state",
      })
      : null;
    if (warning) {
      const outcomeNote = outcome ? feedbackNode(outcome) : null;
      container.replaceChildren(...(outcomeNote ? [outcomeNote] : []), warning);
      if (outcomeNote) carryFocus(outcomeNote);
    } else {
      const told = (line) => [outcome?.text, line].filter(Boolean).join(" ");
      const failure = told(sentence(`Delivery state could not be read: ${readError?.message || readError}`));
      const retry = el("button", { class: "delivery-button", type: "button", text: reading ? "Reading…" : "Retry" });
      retry.dataset.action = "read-retry";
      retry.addEventListener("click", retryRead);
      if (reading) {
        retry.disabled = true;
        retry.setAttribute("aria-busy", "true");
      }
      const note = reading
        ? feedbackNode({ text: inPlaceOf(failure, told("Reading delivery state…")), kind: "reading" })
        : feedbackNode({ text: failure, kind: "error" });
      container.replaceChildren(note, retry);
      if (outcome) carryFocus(note);
    }
  };

  const failed = (error) => {
    if (!isShown()) return;
    paintUnread(error, recentOutcome(), false);
    onConsoleError?.(error);
    announce(true);
  };

  // A read that began before an action can answer after the one that followed
  // it, so only the newest read may paint. Resolves to whether it did, with
  // the owner's answer.
  let reads = 0;
  const read = (options) => {
    const ticket = ++reads;
    const settle = (paint, answered) => (value) => {
      const newest = ticket === reads && isShown();
      if (newest) paint(value);
      return newest && answered;
    };
    return loadDistributedConsole({ taskId, ...options }).then(settle(render, true), settle(failed, false));
  };

  // Read again. `outcome` is what the reader still has to be told; it stays
  // current for this read, which drops every older one.
  const refresh = (outcome = recentOutcome()) => {
    if (!isShown()) return Promise.resolve(false);
    const reading = read({ force: true });
    if (outcome) outcomes.set(taskId, Object.assign(outcome, { at: Date.now(), generation: consoleGeneration() }));
    return reading;
  };

  const lock = (button) => {
    const buttons = [...container.querySelectorAll("button.delivery-button")];
    const text = button.textContent;
    for (const node of buttons) node.disabled = true;
    if (button.dataset.action === "approve") button.textContent = "Working…";
    return () => {
      for (const node of buttons) node.disabled = false;
      button.textContent = text;
    };
  };

  const act = async (key, claim, request, onAnswer, button) => {
    if (!visit.isCurrent()) {
      onAnswer();
      return;
    }
    const unlock = lock(button);
    // The section that shows this task now, or none after a switch to another.
    // The outcome is kept either way, for when the task is opened again.
    const shown = () => (latest?.taskId === taskId ? latest : null);
    try {
      let body;
      try {
        body = await request();
      } finally {
        unlock();
        onAnswer();
        // No section reads again now, so the next one must not paint the state
        // from before the action.
        if (!shown()) invalidateDistributedConsole();
      }
      // Re-read before the task list is told to refresh: the operator sees the
      // decision together with the state it produced.
      remember(outcomeText(key, claim, body), "ok");
      await shown()?.refresh();
      if (visit.isCurrent()) onTaskChanged?.();
    } catch (error) {
      // A refused action is the point of the owner's check, not a fault in it.
      // Stale state is read again before the operator decides again.
      const text = sentence(error?.message || String(error));
      const stale = error?.code === "stale_claim" || error?.code === "handoff_not_current";
      remember(text, stale ? "stale" : "error", error?.remedy);
      // A re-read that fails tells the refusal with its own error.
      if (stale && !await shown()?.refresh()) return;
      if (stale) remember(`${text} The state is refreshed.`, "stale", error?.remedy);
      shown()?.showOutcome();
    } finally {
      shown()?.focusOutcome();
    }
  };

  const own = { taskId, refresh, showOutcome, focusOutcome };
  latest = own;
  container.hidden = true;
  const cached = peekDistributedConsole(taskId);
  if (cached) {
    render(cached);
  } else {
    container.append(el("p", { class: "delivery-dim", text: "Reading delivery state…" }));
    read();
  }
  return container;
}
