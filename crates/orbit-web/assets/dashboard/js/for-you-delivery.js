// Orbit dashboard Work › For you: a finished change that waits for a person.
// Pure vanilla JS, split into ES modules with no build step.
//
// Orbit merges a change that was handed over to it once a person approves; that
// approval, and taking it back, are the task's own Delivery actions. Every
// other change is merged on its own page. What a card says was checked comes
// from the record of the hand-over, or for a change merged by hand from one
// read of GitHub, made when the card opens.

import { captureWorkspaceVisit, el, fetchJson, formatClock, isHttpUrl, patchJson, postJson } from './common.js';
import { itemEndpoint } from './attention-actions.js';
import { approveHandoff, newRequestId, taskConsole } from './distributed.js';
import { againstClosing, asSentence } from './for-you-words.js';
import { REVIEW_AND_MERGE, claimActions, currentClaim, deliveryState, heldVersion, recoverTargets } from './delivery-state.js';

// What an open card has read, by item.
const deliveries = new Map();

export function forgetDeliveries() {
  deliveries.clear();
}

/// The answer of `at` for an open card, read once: `value` once it is there.
function readOnce(item, at, redraw, keep = (body) => body) {
  const key = JSON.stringify([item.id, at.url]);
  const kept = deliveries.get(key);
  if (kept) return kept;
  const entry = { busy: Boolean(at.url), failure: at.url ? "" : at.refusal, value: null };
  deliveries.set(key, entry);
  if (!at.url) return entry;
  const visit = captureWorkspaceVisit();
  fetchJson(at.url)
    .then((body) => { entry.value = keep(body); })
    .catch((error) => { entry.failure = error?.message || String(error); })
    .then(() => {
      entry.busy = false;
      if (visit.isCurrent() && deliveries.get(key) === entry) redraw();
    });
  return entry;
}

function readDelivery(item, redraw) {
  const taskId = item.refs.task_id;
  const at = itemEndpoint(item, "/api/distributed/claims", { task: taskId, state: "all", detail: "true" });
  return readOnce(item, at, redraw, (body) => taskConsole(body, taskId));
}

const PASSED = new Set(["accept", "accept_with_fixes"]);

/// What the record of the hand-over says was checked, or "".
function checkedText(handoff) {
  if (!handoff) return "";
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

/// The pull request's page, where the record holds a web address.
function pullRequestPage(item) {
  return isHttpUrl(item.refs?.pr_url) ? item.refs.pr_url : "";
}

function pullRequestLink(item, number = item.refs?.pr_number) {
  if (!number) return "the change";
  const text = `#${number}`;
  const page = pullRequestPage(item);
  if (!page || String(item.refs.pr_number) !== String(number)) return text;
  return el("a", { href: page, target: "_blank", rel: "noopener noreferrer", text });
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

/// The answer that gives up what a stopped task has made and begins it anew.
export function startOverChoice(item) {
  const { pr_number: number, task_id: taskId } = item.refs;
  const change = () => ["pull request ", pullRequestLink(item)];
  return {
    id: "start-over",
    label: "Start over",
    does: ["A new run begins from nothing.", ...(number ? [" Its ", ...change(), " is closed."] : [])],
    undo: { state: "no", sentence: "This cannot be undone." },
    loses: ["You lose the work saved so far", ...(number ? [" and ", ...change()] : []), "."],
    keep: "Keep the work",
    done: (result) => `${taskId} starts over.${result?.discard_closure === "incomplete" ? " Its pull request could not be closed." : ""}`,
    run: () => send(itemEndpoint(item, `/api/tasks/${encodeURIComponent(taskId)}/requeue`), (url) => postJson(url, {
      reason: "Started over from the For you page", discard_candidate: true,
    })),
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

/// What Orbit finds now for a change a rule holds: whether only a person keeps
/// its present version from landing.
function awaitedText(read) {
  if (read.busy) return "Reading the review and the checks…";
  if (read.failure) return asSentence(`The review and the checks could not be read: ${read.failure}`);
  const at = formatClock(new Date(read.value.checked_at), { seconds: false, zone: false });
  return read.value.awaited
    ? `Checked at ${at}: the review passed, every required check is green, and the reviewed version is unchanged.`
    : `Checked at ${at}: Orbit cannot confirm that the review and every required check passed for the present version.`;
}

/// A change a rule leaves to the operator, who merges it on its own page.
export function mergeCard(item, redraw) {
  const { pr_number: number } = item.refs;
  const url = pullRequestPage(item);
  let ownerNote = "";
  if (item.refs.task_id) {
    const read = readDelivery(item, redraw);
    if (read.busy) return { pending: "Reading the held version…", choices: [] };
    const owner = read.value?.owner;
    if (owner?.has_card && (owner.owner.refused || owner.owner.withdrawn || owner.owner.uncertain || owner.owner.reason || owner.hold_approved)) {
      const openUrl = url || (isHttpUrl(owner.owner.version?.url) ? owner.owner.version.url : "");
      const prNum = number || owner.owner.version?.number;
      const open = prNum && openUrl && (owner.owner.refused || owner.owner.withdrawn || owner.owner.uncertain || owner.owner.reason)
        ? [{
          id: "open",
          label: `Open #${prNum}`,
          href: openUrl,
          does: owner.owner.refused || owner.owner.withdrawn ? REVIEW_AND_MERGE : "Review this version.",
        }]
        : [];
      return { why: [[owner.owner.reason || "Orbit is merging this version."]], choices: open };
    }
    if (owner && !owner.has_card) {
      ownerNote = owner.owner.reason || "";
    } else {
      const claim = owner || currentClaim(read.value?.claims);
      const matched = owner ? !item.refs.claim_id && (!url || owner.owner.version?.url === url) : claim?.claim_id === item.refs.claim_id;
      if (claim && matched && number && String(claim.held_pull_request?.number) === String(number) &&
          claim.held_pull_request.hold.run_id === item.refs.run_id) {
        const card = approvalCard(item, redraw, claim);
        const checked = checkedText(claim.handoff);
        card.why = [ruleParts({ detail: claim.held_pull_request.hold }), [heldVersion(claim)], ...(checked ? [[checked]] : [])];
        if (url) card.choices.splice(1, 0, { id: "open", label: `Open #${number}`, href: url, does: "Review this version." });
        return card;
      }
      if (claim?.claim_id === item.refs.claim_id && claim.remaining_hold) {
        return { why: [ruleParts({ detail: claim.remaining_hold })], choices: [] };
      }
      if (claim?.claim_id === item.refs.claim_id && claim.hold_approved) {
        const status = deliveryState(claim);
        const reason = status.kind === "landing" ? "Orbit is merging this version." : status.next || "Check the landing in Delivery.";
        const detail = status.why?.map((part) => part?.mono || part).join("");
        return { why: [[detail || reason]], choices: [] };
      }
      if (item.refs.claim_id || owner || read.failure) return { why: [[read.failure || "Check the current landing in Delivery."]], choices: [] };
    }
  }
  const checked = number
    ? awaitedText(readOnce(item, itemEndpoint(item, `/api/tasks/${encodeURIComponent(item.refs.task_id)}/awaited-approval`), redraw))
    : "";
  const open = number && url
    ? {
      id: "open",
      label: `Open #${number}`,
      href: url,
      does: REVIEW_AND_MERGE,
      undo: { state: "no", sentence: "A merge cannot be undone." },
    }
    : null;
  return {
    why: [[...ruleParts(item), checked && ` ${checked}`].filter(Boolean), ...(ownerNote ? [[ownerNote]] : [])],
    choices: [open, sendBackChoice(item)].filter(Boolean),
  };
}

/// A merged change whose task is still open: what stands against closing it, and
/// the close, which can be taken back from the line that reports it.
export function mergedCard(item) {
  const { pr_number: number, task_id: taskId } = item.refs;
  const url = pullRequestPage(item);
  const task = (step) => itemEndpoint(item, `/api/tasks/${encodeURIComponent(taskId)}/${step}`);
  return {
    why: [[`It is merged, and Orbit did not close it by itself. ${againstClosing(item)}`]],
    choices: [
      {
        id: "close",
        label: "Close it as it is",
        does: "Marks the task as done. What is open stays in its record.",
        undo: { state: "yes", sentence: "You can reopen it." },
        done: `${taskId} is closed.`,
        takeBack: { label: "Reopen it", done: `${taskId} is open again. Only you can close it now.`, run: () => send(task("reopen"), (path) => postJson(path, {})) },
        run: () => send(task("close"), (path) => postJson(path, {
          expected_status: "review", status: "done", review_approval: true, confirmed_runs: [],
        })),
      },
      number && url ? { id: "open", label: `Open #${number}`, href: url, does: "Leads to the merged change." } : null,
      sendBackChoice(item),
    ].filter(Boolean),
  };
}

/// A change Orbit merges as soon as the operator approves it.
export function approvalCard(item, redraw, matched = null) {
  const read = readDelivery(item, redraw);
  if (read.busy) return { pending: "Reading what was handed over…", choices: [] };
  const claim = matched || (read.value && currentClaim(read.value.claims));
  if (!claim) {
    return {
      why: [[read.failure ? `What was handed over could not be read: ${read.failure}` : "Nothing is handed over for this task any more."]],
      reread: () => { forgetDeliveries(); redraw(); },
      choices: [],
    };
  }
  const state = deliveryState(claim, { completion: read.value.completion });
  const delivered = claim.owner?.version || claim.handoff?.candidate?.delivery || {};
  if (!claimActions(claim).approve) {
    return { why: [[state.kind === "landing" ? "It is approved, and Orbit is landing it." : "It no longer waits for an approval."]], choices: [] };
  }
  const may = read.value.capabilities.handoff_approve;
  const checked = checkedText(claim.handoff);
  const approve = {
    id: "approve",
    label: claim.held_pull_request ? "Approve and merge" : "Approve for landing",
    does: may?.authorized === true ? ["Orbit merges ", pullRequestLink(item, delivered.number), " and closes the task."] : "An operator must approve this version.",
    undo: may?.authorized === true ? { state: "yes", sentence: "You can withdraw it in Delivery until Orbit sends the merge." } : null,
    refusal: may?.authorized === true ? "" : may?.reason || "Approving requires the operator session.",
    done: claim.held_pull_request ? "Orbit is merging this version." : `${item.refs.task_id} is approved. Orbit lands it.`,
    run: () => approveHandoff(claim, null, (path, body) =>
      send(itemEndpoint(item, path), (url) => postJson(url, body)), item.workspace?.id || ""),
  };
  return {
    why: claim.held_pull_request ? [] : [[[...(state.why || []), checked].filter(Boolean).join(" ")]],
    choices: claim.held_pull_request && (read.value.capabilities.claim_recover?.authorized !== true ||
      !claimActions(claim).end || !recoverTargets(claim).includes("backlog"))
      ? [approve] : [approve, sendBackChoice(item)],
  };
}
