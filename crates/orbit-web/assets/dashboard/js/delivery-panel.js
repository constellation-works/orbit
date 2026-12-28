// Mounts the Delivery section into a task's detail: reads the owner's claims,
// carries out the operator's decision and reports its outcome in one line
// above the state.

import { captureWorkspaceVisit, el } from './common.js';
import { approveHandoff, consoleGeneration, loadDistributedConsole, newRequestId, peekDistributedConsole, recoverClaim, retryHandoff, revokeHandoff, taskConsole } from './distributed.js';
import { buildDeliverySection } from './delivery-section.js';
import { sentence } from './delivery-state.js';

const FEEDBACK_TTL_MS = 20000;

// The outcome of the operator's last action. It outlives the section that
// reported it: the detail is rebuilt once the action changes the task, and a
// line written only to the old section would be lost with it.
let lastFeedback = null;
// The section on screen. A dialog can outlive the section that opened it, so an
// outcome goes to the one that shows the task now.
let latest = null;

const REQUESTS = {
  approve: (claim, _args, requestId) => approveHandoff(claim, requestId),
  retry: (claim, { reason }, requestId) => retryHandoff(claim, reason, requestId),
  withdraw: (claim, { reason }, requestId) => revokeHandoff(claim, reason, requestId),
  end: (claim, { reason, status }, requestId) => recoverClaim(claim, reason, status, requestId),
};

function outcomeText(key, claim, body) {
  const result = body?.result || {};
  if (key === "approve") return "Approved.";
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
/// lands, and `hold` and `pullRequest` come from the task's record.
export function buildDeliveryPanel(taskId, { onTaskChanged, onContent, onConsole, hold, pullRequest } = {}) {
  const container = el("div", { class: "delivery-panel" });
  const visit = captureWorkspaceVisit();
  const announce = (shown) => {
    container.hidden = !shown;
    onContent?.(shown);
    return shown;
  };

  const showFeedback = () => {
    container.querySelector(".delivery-feedback")?.remove();
    const note = feedbackNode(lastFeedback);
    container.prepend(note);
    return note;
  };

  const remember = (text, kind, remedy = null) => {
    lastFeedback = { taskId, text, kind, remedy, at: Date.now(), generation: consoleGeneration() };
  };

  const feedback = (text, kind, remedy) => {
    if (!visit.isCurrent()) return;
    remember(text, kind, remedy);
    showFeedback();
  };

  // The last outcome, while it is recent and about the read now on screen.
  const recentFeedback = () => (lastFeedback?.taskId === taskId && lastFeedback.generation === consoleGeneration()
    && Date.now() - lastFeedback.at < FEEDBACK_TTL_MS ? lastFeedback : null);

  // The pressed control is gone once the section repaints, and focus falls to
  // the page. Put it on the outcome, so a keyboard or screen-reader user lands
  // where the result is.
  const focusOutcome = () => {
    const target = container.querySelector(".delivery-feedback") || container.querySelector(".delivery-button");
    if (!target || !visit.isCurrent()) return;
    if (target.tagName === "DIV") target.tabIndex = -1;
    target.focus();
    if (lastFeedback?.taskId === taskId) lastFeedback.focused = target;
  };

  // Take focus for the rebuilt copy of an outcome, only while focus is still on
  // the old line or has fallen to the page. A section already replaced by
  // another leaves it to that one.
  const carryFocus = (note) => {
    const previous = lastFeedback.focused;
    if (!previous || latest !== own) return;
    lastFeedback.focused = null;
    // A render from the cached read runs before the caller has placed the
    // rebuilt section on the page, where it could not take focus yet.
    setTimeout(() => {
      const active = document.activeElement;
      if (!visit.isCurrent() || (active && active !== document.body && active !== previous)) return;
      note.tabIndex = -1;
      note.focus();
      if (lastFeedback) lastFeedback.focused = note;
    }, 0);
  };

  const render = (payload) => {
    if (!visit.isCurrent()) return false;
    const console = taskConsole(payload, taskId);
    container.replaceChildren();
    onConsole?.(console);
    if (!console.claims.length) return announce(false);
    // One replay identity per rendered section and decision: a retry of the
    // same choice replays the stored outcome, a different choice is a new one.
    const requestIds = new Map();
    const run = (key, claim, args, onAnswer, button) => {
      const identity = JSON.stringify([key, claim.claim_id, args.status || "", args.reason || ""]);
      if (!requestIds.has(identity)) requestIds.set(identity, newRequestId());
      return act(key, claim, () => REQUESTS[key](claim, args, requestIds.get(identity)), onAnswer, button);
    };
    container.append(buildDeliverySection(console.claims, { ...console, hold, pullRequest, run }));
    if (recentFeedback()) carryFocus(showFeedback());
    return announce(true);
  };

  // A failed read is one line with a way to try again. After an action it also
  // carries the outcome, so an error never hides that the action went through.
  const failed = (error, recorded) => {
    if (!visit.isCurrent()) return false;
    const outcome = recorded || recentFeedback()?.text;
    const detail = sentence(`Delivery state could not be read: ${error?.message || error}`);
    const retry = el("button", { class: "delivery-button", type: "button", text: "Retry" });
    retry.addEventListener("click", () => {
      retry.disabled = true;
      refresh(outcome).then(focusOutcome);
    });
    const note = feedbackNode({ text: [outcome, detail].filter(Boolean).join(" "), kind: "error" });
    container.replaceChildren(note, retry);
    if (recentFeedback()) carryFocus(note);
    return announce(true);
  };

  // A read that began before an action can answer after the one that followed
  // it, so only the newest read may paint.
  let reads = 0;
  const read = (options, recorded) => {
    const ticket = ++reads;
    return loadDistributedConsole({ taskId, ...options }).then(
      (payload) => {
        if (ticket === reads) render(payload);
        return true;
      },
      (error) => {
        if (ticket === reads) failed(error, recorded);
        return false;
      },
    );
  };

  const refresh = (recorded) => (visit.isCurrent() ? read({ force: true }, recorded) : Promise.resolve(false));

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
    const shown = () => (latest?.taskId === taskId ? latest : own);
    try {
      let body;
      try {
        body = await request();
      } finally {
        unlock();
        onAnswer();
      }
      // Re-read before reporting, and before the task list is told to refresh:
      // the operator sees the decision together with the state it produced.
      const text = outcomeText(key, claim, body);
      if (await shown().refresh(text)) shown().feedback(text, "ok");
      else remember(text, "ok");
      if (visit.isCurrent()) onTaskChanged?.();
    } catch (error) {
      // A refused action is the point of the owner's check, not a fault in it.
      // Stale state is read again before the operator decides again.
      const text = sentence(error?.message || String(error));
      const stale = error?.code === "stale_claim" || error?.code === "handoff_not_current";
      if (!stale) shown().feedback(text, "error", error?.remedy);
      else if (await shown().refresh(text)) shown().feedback(`${text} The state is refreshed.`, "stale", error?.remedy);
    } finally {
      shown().focusOutcome();
    }
  };

  const own = { taskId, refresh, feedback, focusOutcome };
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
