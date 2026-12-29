// Orbit dashboard Work › For you: a finished change that waits for a person.
// Pure vanilla JS, split into ES modules with no build step.
//
// Orbit merges a change that was handed over to it once a person approves; that
// approval, and taking it back, are the task's own Delivery actions. Every
// other change is merged on its own page. What the card says was checked comes
// from the record of the hand-over: nothing here asks GitHub again.

import { captureWorkspaceVisit, el, fetchJson, formatClock, patchJson, postJson } from './common.js';
import { itemEndpoint } from './attention-actions.js';
import { handoffApprovalRequest, newRequestId, taskConsole } from './distributed.js';
import { claimActions, currentClaim, deliveryState } from './delivery-state.js';

// The delivery read of an open card, by item.
const deliveries = new Map();

export function forgetDeliveries() {
  deliveries.clear();
}

function readDelivery(item, redraw) {
  const kept = deliveries.get(item.id);
  if (kept) return kept;
  const taskId = item.refs.task_id;
  const at = itemEndpoint(item, "/api/distributed/claims", { task: taskId, state: "all", detail: "true" });
  const entry = { busy: Boolean(at.url), failure: at.url ? "" : at.refusal, console: null };
  deliveries.set(item.id, entry);
  if (!at.url) return entry;
  const visit = captureWorkspaceVisit();
  fetchJson(at.url)
    .then((body) => { entry.console = taskConsole(body, taskId); })
    .catch((error) => { entry.failure = error?.message || String(error); })
    .then(() => {
      entry.busy = false;
      if (visit.isCurrent() && deliveries.get(item.id) === entry) redraw();
    });
  return entry;
}

const PASSED = new Set(["accept", "accept_with_fixes"]);

/// What the record of the hand-over says was checked, or "".
function checkedText(handoff) {
  const disposition = handoff.review?.disposition;
  const evidence = disposition && typeof disposition === "object" ? Object.values(disposition)[0] : null;
  const candidate = handoff.candidate?.candidate?.commit;
  const facts = [];
  if (PASSED.has(evidence?.verdict) && (!evidence.reviewed_head_sha || evidence.reviewed_head_sha === candidate)) {
    facts.push("the review passed");
  }
  if (handoff.required_commands?.length && handoff.validation?.length) facts.push("the required checks were accepted");
  if (!facts.length) return "";
  const at = handoff.accepted_at ? ` at ${formatClock(new Date(handoff.accepted_at), { seconds: false, zone: false })}` : "";
  return `Checked when it was handed over${at}: ${facts.join(", and ")}.`;
}

function pullRequestLink(item, number = item.refs?.pr_number) {
  if (!number) return "the change";
  const text = `#${number}`;
  if (!item.refs.pr_url || String(item.refs.pr_number) !== String(number)) return text;
  return el("a", { href: item.refs.pr_url, target: "_blank", rel: "noopener noreferrer", text });
}

async function send(at, call) {
  if (!at.url || at.refusal) throw new Error(at.refusal || "This host cannot be reached from here.");
  return call(at.url);
}

/// The answer that gives a finished change back to an agent, with the
/// operator's words. A change Orbit holds ends its hand-over that way.
function sendBackChoice(item) {
  const { claim_id: claimId, task_id: taskId } = item.refs;
  return {
    id: "send-back",
    label: "Send it back…",
    does: "Asks for your words, then a new run works on the task again.",
    undo: { state: "yes", sentence: "You decide again on the new version." },
    ask: { words: "What should change?", confirm: "Send it back" },
    done: `${taskId} was sent back.`,
    run: (words) => (claimId
      ? send(itemEndpoint(item, `/api/distributed/claims/${encodeURIComponent(claimId)}/recover`), (url) => postJson(url, {
        expected_phase: "handed_off", status: "backlog", reason: words, request_id: newRequestId(),
      }))
      : send(itemEndpoint(item, `/api/tasks/${encodeURIComponent(taskId)}`), (url) => patchJson(url, { status: "backlog", comment: words }))),
  };
}

/// Why a completion rule leaves this change to a person.
function ruleParts(item) {
  const { rule, field, pattern, matched } = item.detail;
  const mono = (text) => el("span", { class: "mono", text });
  const named = rule ? ["The rule ", mono(rule)] : ["A rule of this workspace"];
  if (field === "paths" && pattern) {
    return [...named, " leaves changes to ", mono(pattern), " to a person.", ...(matched ? [" This one changes ", mono(matched), "."] : [])];
  }
  if (field === "complexity_at_least" && pattern) return [...named, ` leaves tasks of complexity ${pattern} or above to a person.`];
  if (field === "types" && pattern) return [...named, ` leaves tasks of type ${pattern} to a person.`];
  if (field === "tags" && pattern) return [...named, " leaves tasks tagged ", mono(pattern), " to a person."];
  return [...named, " leaves this change to a person."];
}

/// A change a rule leaves to the operator, who merges it on its own page.
export function mergeCard(item) {
  const { pr_number: number, pr_url: url } = item.refs;
  const open = number && url
    ? {
      id: "open",
      label: `Open #${number}`,
      href: url,
      does: "Review it, then merge it yourself. The task then waits here to be closed.",
      undo: { state: "no", sentence: "A merge cannot be undone." },
    }
    : null;
  return { why: [ruleParts(item)], choices: [open, sendBackChoice(item)].filter(Boolean) };
}

/// A change Orbit merges as soon as the operator approves it.
export function approvalCard(item, redraw) {
  const read = readDelivery(item, redraw);
  if (read.busy) return { pending: "Reading what was handed over…", choices: [] };
  const claim = read.console && currentClaim(read.console.claims);
  if (!claim) {
    return {
      why: [[read.failure ? `What was handed over could not be read: ${read.failure}` : "Nothing is handed over for this task any more."]],
      reread: () => { deliveries.delete(item.id); redraw(); },
      choices: [],
    };
  }
  const state = deliveryState(claim, { completion: read.console.completion });
  const delivered = claim.handoff?.candidate?.delivery || {};
  if (!claimActions(claim).approve) {
    return { why: [[state.kind === "landing" ? "It is approved, and Orbit is landing it." : "It no longer waits for an approval."]], choices: [] };
  }
  const may = read.console.capabilities.handoff_approve;
  const checked = checkedText(claim.handoff);
  const approve = {
    id: "approve",
    label: "Approve for landing",
    does: ["Orbit merges ", pullRequestLink(item, delivered.number), " and closes the task."],
    undo: { state: "yes", sentence: "You can withdraw the approval until it is merged." },
    refusal: may?.authorized === true ? "" : may?.reason || "Approving requires the operator session.",
    done: `${item.refs.task_id} is approved. Orbit lands it.`,
    run: () => {
      const request = handoffApprovalRequest(claim, newRequestId());
      return send(itemEndpoint(item, request.path), (url) => postJson(url, request.body));
    },
  };
  return {
    why: [[[...(state.why || []), checked].filter(Boolean).join(" ")]],
    choices: [approve, sendBackChoice(item)],
  };
}
