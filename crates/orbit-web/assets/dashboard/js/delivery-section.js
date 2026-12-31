// The Delivery section of a task's detail: the state of the current attempt,
// its facts, the owner actions that apply, and the earlier attempts, one line
// each. delivery-state.js decides what is said; this module only draws it.
//
// The buttons are a convenience, never the boundary: every action carries the
// exact version the operator was shown, and the owner decides authority,
// currentness and merge certainty again before it changes anything.

import { clockStamp, el, formatDateTime, getWorkspace, hostScope, hostWriteRefusal, isHttpUrl, openModalDialog, pinnedInfoHint, runHref } from './common.js';
import { registeredMachineHost } from './distributed.js';
import { SUBJECT, canEnd, claimActions, currentClaim, deliveryState, deliverySteps, heldVersion, readLandingEvidence, recoverTargets, sentence } from './delivery-state.js';
import { buildProgressStrip } from './progress-strip.js';

// --- words ------------------------------------------------------------------

function humanize(value) {
  return String(value).replace(/_/g, " ");
}

function countOf(count, noun) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

function shortCommit(value) {
  return typeof value === "string" && value.length > 12 ? value.slice(0, 12) : value || "not recorded";
}

// `[label, tone, explanation]`. A value missing from a map stays legible and
// neutral, so an unknown state is never dressed as good or bad.
const PHASES = {
  claimed: ["starting", "active", "Its run has not started yet. A missing run does not prove that the attempt died."],
  running: ["running", "active", "Executing on its run."],
  handed_off: ["work submitted", "active", "Submitted work waits for approval to land. This is not a review verdict."],
  repair_pending: ["repair pending", "warn", "Orbit makes one automatic repair after a landing that stopped on its base."],
  failed: ["failed", "danger", "Settled as failed. The task was blocked with its evidence."],
  revoked: ["ended", "muted", "Ended by a person, or settled from a pull request merged outside Orbit."],
  landed: ["landed", "ok", "Merged and completed against verified evidence."],
};
const EVENTS = {
  claim_bound: "run started",
  claim_evidence: "evidence recorded",
  claim_failed: "attempt failed",
  claim_friction: "friction reported",
  claim_handed_off: "work submitted",
  claim_merge_intent: "merge sent",
  claim_revoked: "attempt ended",
  claim_updated: "attempt updated",
  handoff_accepted: "work accepted",
  handoff_approved: "approved",
  handoff_revoked: "approval withdrawn",
  landing_completed: "landing completed",
  landing_dispatched: "landing started",
  landing_stopped: "landing stopped",
  repair_admitted: "repair started",
};
const APPROVALS = {
  not_authorized: ["waiting for approval", "warn", "Approving does not merge by itself. It lets Orbit land this exact version."],
  held: ["waiting", "warn", "An operator must approve this version."],
  authorized: ["approved", "ok", "Recorded. Orbit lands this exact version under it."],
  revoked: ["withdrawn", "danger", "Final for this version. The task stays in review."],
  completed: ["used by the landing", "ok"],
};
const LANDINGS = {
  none: ["not started", "muted", "No landing try has been reserved."],
  dispatched: ["in progress", "active", "A landing run is carrying this version."],
  merged: ["merged", "ok", "Merged against verified evidence."],
  completed: ["completed", "ok", "Verified without a merge."],
  stopped: ["stopped", "danger", "The same version can be tried again. A fix needs a new submission."],
};
const VERDICTS = {
  accept: ["accepted", "ok"],
  accept_with_fixes: ["accepted with fixes", "ok"],
  reject: ["rejected", "danger"],
  incomplete: ["incomplete", "warn"],
};

function wordsFor(map, value) {
  if (value == null || value === "") return ["not recorded", "muted"];
  return Object.prototype.hasOwnProperty.call(map, value) ? map[value] : [humanize(value), "neutral"];
}

// --- small parts ------------------------------------------------------------

const mono = (text) => el("span", { class: "mono", text });
const hint = (text) => pinnedInfoHint(text, { label: "More about this" });

function status([text, tone, note], detail = null) {
  return [
    el("span", { class: `delivery-status tone-${tone}`, text }),
    detail ? el("span", { class: "delivery-dim", text: ` · ${detail}` }) : null,
    note ? hint(note) : null,
  ];
}

function line(label, ...children) {
  return el("div", { class: "delivery-line" }, [
    el("span", { class: "delivery-label", text: label }),
    el("span", { class: "delivery-value" }, children.flat()),
  ]);
}

function externalLink(text, href, className = "") {
  const anchor = el("a", { class: className, text, target: "_blank", rel: "noopener noreferrer" });
  anchor.href = href;
  return anchor;
}

// The section stays on screen across refreshes, so its times are stamped for a
// UTC/Local switch to repaint in place.
/// Text that stays on one row, such as an ID with a hyphen in it.
function unbroken(text) {
  return el("span", { class: "delivery-unbroken", text });
}

function whenNode(value) {
  return value ? clockStamp(el("span", { text: formatDateTime(value) }), value) : null;
}

function deliveryOf(claim) {
  if (claim.owner?.version) return { kind: "pull_request", number: claim.owner.version.number };
  return claim.handoff?.candidate?.delivery || {};
}

/// The pull request's page, when the task records it and the numbers agree.
function pullRequestUrl(claim, pullRequest) {
  if (claim.owner) return isHttpUrl(claim.owner.version?.url) ? claim.owner.version.url : null;
  const { kind, number } = deliveryOf(claim);
  if (kind !== "pull_request" || number == null || !pullRequest?.url) return null;
  return String(pullRequest.number || "") === String(number) ? pullRequest.url.replace(/\/+$/, "") : null;
}

/// What an attempt delivered, in a word: its pull request, else its version.
function subjectText(claim) {
  const { kind, number } = deliveryOf(claim);
  if (kind === "pull_request") return number == null ? "the pull request" : `#${number}`;
  if (kind === "no_diff") return "a result without changes";
  return `version ${shortCommit(claim.handoff?.candidate?.candidate?.commit)}`;
}

function partsNodes(parts, claim, pullRequest) {
  return (parts || []).filter(Boolean).map((part) => {
    if (part === SUBJECT) {
      const url = pullRequestUrl(claim, pullRequest);
      return url ? externalLink(subjectText(claim), url) : subjectText(claim);
    }
    return part.mono != null ? mono(part.mono) : part;
  });
}

function partsText(parts, claim) {
  return parts.map((part) => (part === SUBJECT ? subjectText(claim) : part.mono ?? part)).join("");
}

/// The run and the machine it ran on. A run is linked where it can be opened:
/// on this host, or on a registered host that this dashboard can show.
function runNodes(claim) {
  const run = claim.bound_run?.run_id || null;
  const place = claim.executed_on || {};
  const machine = place.known === true && place.machine_id ? place.machine_name || `${String(place.machine_id).slice(0, 7)}…` : null;
  const host = run ? registeredMachineHost(place) : null;
  const nodes = [];
  if (run) {
    const href = claim.bound_run_navigable ? runHref(run) : host ? runHref(run, { host: hostScope(host), workspace: getWorkspace() }) : null;
    const node = el(href ? "a" : "span", { class: "mono", text: run });
    if (href) node.href = href;
    nodes.push(node, machine ? ` on ${machine}` : " · machine not recorded");
    if (!href) nodes.push(hint(machine ? `This run is stored on ${machine}. Open it there.` : "Where this run is stored was not recorded."));
  } else {
    nodes.push(machine ? `on ${machine}` : "machine not recorded");
  }
  return nodes;
}

// --- owner actions ----------------------------------------------------------

const CAPABILITIES = { approve: "handoff_approve", retry: "handoff_retry", withdraw: "handoff_revoke", end: "claim_recover" };
const ACTION_WORDS = { approve: "approve", retry: "try the landing again", withdraw: "withdraw approval", end: "end this attempt" };

/// Each owner action that applies to this claim, as `{ allowed, reason }`.
function offersFor(claim, hold, capabilities) {
  const refusal = hostWriteRefusal();
  const offers = {};
  for (const [key, applies] of Object.entries(claimActions(claim, hold))) {
    if (!applies) continue;
    const entry = capabilities?.[CAPABILITIES[key]];
    if (refusal || !entry?.authorized) {
      offers[key] = { allowed: false, reason: refusal || entry?.reason || "the owner did not say that it is allowed" };
    } else if (key === "end" && !canEnd(claim)) {
      const text = claim.phase === "failed"
        ? "The task cannot be moved: no status is valid for it from here."
        : "This attempt cannot be ended: no status is valid for the task from here.";
      offers[key] = { allowed: false, reason: text, text };
    } else {
      offers[key] = { allowed: true };
    }
  }
  return offers;
}

/// One sentence per reason for the actions the operator may not take here.
function refusalTexts(offers, keys, told = new Set()) {
  const byReason = new Map();
  const texts = [];
  for (const key of keys) {
    const offer = offers[key];
    if (!offer || offer.allowed || told.has(offer.reason)) continue;
    if (offer.text) {
      told.add(offer.reason);
      texts.push(offer.text);
      continue;
    }
    byReason.set(offer.reason, [...(byReason.get(offer.reason) || []), ACTION_WORDS[key]]);
  }
  return [...texts, ...[...byReason].map(([reason, actions]) => {
    told.add(reason);
    return sentence(`You cannot ${actions.join(" or ")} here: ${reason}`);
  })];
}

function actionButton(key, text, onPress, className = "") {
  const button = el("button", { class: `delivery-button ${className}`.trim(), type: "button", text });
  button.dataset.action = key;
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    if (!button.disabled) onPress(button);
  });
  return button;
}

/// The dialog behind an action that needs a reason. `submit(reason, status)`
/// resolves when the request has an answer; the outcome shows in the section.
function openActionDialog({ title, body, confirm, problem, targets = null, tone = "go", submit }) {
  return openModalDialog({
    title,
    className: "delivery-dialog",
    build: (settle) => {
      const field = (label, control) => el("label", { class: "delivery-field" }, [el("span", { text: label }), control]);
      let picker = null;
      if (targets) {
        picker = el("select");
        for (const target of targets) {
          const text = humanize(target);
          const option = el("option", { text: text.charAt(0).toUpperCase() + text.slice(1) });
          option.value = target;
          picker.appendChild(option);
        }
      }
      const reason = el("input", { type: "text", placeholder: "Recorded in the task history", "aria-describedby": "delivery-reason-problem" });
      const note = el("div", { class: "delivery-problem", id: "delivery-reason-problem", role: "alert" });
      reason.addEventListener("input", () => {
        note.textContent = "";
        reason.removeAttribute("aria-invalid");
      });
      const go = el("button", { class: `delivery-button ${tone}`, type: "submit", text: confirm });
      const cancel = el("button", { class: "delivery-button", type: "button", text: "Cancel" });
      cancel.addEventListener("click", () => settle(null));
      const form = el("form", { class: "delivery-dialog-form" }, [
        el("div", { class: "dialog-body" }, [...body, picker ? field("Move the task to", picker) : null, field("Reason", reason), note]),
        el("div", { class: "dialog-actions" }, [go, cancel]),
      ]);
      form.addEventListener("submit", (event) => {
        event.preventDefault();
        if (go.disabled) return;
        // The owner refuses a decision without a reason, so ask here first.
        if (!reason.value.trim()) {
          note.textContent = problem;
          reason.setAttribute("aria-invalid", "true");
          reason.focus();
          return;
        }
        for (const control of [go, reason, picker]) if (control) control.disabled = true;
        go.textContent = "Working…";
        submit(reason.value, picker ? picker.value : null, () => settle(true));
      });
      return { body: form, initialFocus: picker || reason };
    },
  });
}

/// The dialogs, each naming what the action does and what is lost.
/// `run(key, args, onAnswer)` sends the decision.
function dialogFor(key, claim, run) {
  const version = shortCommit(claim.owner?.version?.head || claim.handoff?.candidate?.candidate?.commit);
  const subject = claim.handoff || claim.owner ? subjectText(claim) : null;
  const submit = (reason, status, onAnswer) => run(key, { reason, status }, onAnswer);
  if (key === "retry") {
    return openActionDialog({
      title: `Try landing ${subject} again?`,
      body: [el("p", {}, ["Orbit runs the landing once more for the same version, ", mono(version), "."])],
      confirm: "Try again", problem: "Try again needs a reason.", submit,
    });
  }
  if (key === "withdraw") {
    return openActionDialog({
      title: `Withdraw approval for ${subject}?`,
      body: [el("p", {}, ["Orbit will not land version ", mono(version), ", and this version cannot be approved again. The task stays in review."])],
      confirm: "Withdraw approval", problem: "Withdraw approval needs a reason.", tone: "revoke", submit,
    });
  }
  if (claim.held_pull_request && recoverTargets(claim).includes("backlog")) {
    return openActionDialog({
      title: `Send ${subject} back?`, body: [el("p", { text: "This ends the attempt and returns the task to the backlog." })],
      confirm: "Send back", problem: "Describe what should change.",
      submit: (reason, _status, onAnswer) => submit(reason, "backlog", onAnswer),
    });
  }
  const targets = recoverTargets(claim);
  if (claim.phase === "failed") {
    return openActionDialog({
      title: ["Move ", unbroken(`${claim.task_id}?`)], body: [], confirm: "Move task", problem: "Moving the task needs a reason.", targets, submit,
    });
  }
  const runId = claim.bound_run?.run_id;
  const work = runId ? ["the work of ", mono(runId)] : ["the attempt, before its run started"];
  const lost = [[...work, claim.handoff ? `, submitted as ${subject}. Orbit will not land it;` : runId ? ". The run may go on, but Orbit refuses what it submits;" : ";"]];
  if (claimActions(claim).withdraw) lost.push([`the approval for ${subject};`]);
  const held = claim.footprint_protected && Array.isArray(claim.footprint) ? claim.footprint.length : 0;
  if (held) lost.push([`the hold on ${countOf(held, "file")}. Other tasks can take ${held === 1 ? "it" : "them"}.`]);
  return openActionDialog({
    title: ["End this attempt and move ", unbroken(`${claim.task_id}?`)],
    body: [el("p", { text: "This cannot be undone. You lose:" }), el("ul", {}, lost.map((item) => el("li", {}, item)))],
    confirm: "End attempt", problem: "End attempt needs a reason.", targets, tone: "recover", submit,
  });
}

// --- the state --------------------------------------------------------------

/// `shown` laid over a hidden copy of `replaced`, so a line that changes while a
/// read is in flight keeps its height and nothing below it moves.
export function inPlaceOf(replaced, shown) {
  return el("span", { class: "delivery-in-place" }, [
    el("span", { class: "delivery-replaced", text: replaced }),
    el("span", { text: shown }),
  ]);
}

/// The state block: a dot and a line, or a box when a person must act. With
/// `warning` it is the short form above the other tabs.
function buildStateBlock(claim, state, offers, { pullRequest, press, told = new Set(), warning = false, idPrefix = "delivery-state", readError = null, reading = false }) {
  const { needs } = state;
  const readFailed = Boolean(readError);
  const asks = readFailed || needs === "person" || offers[needs]?.allowed === true;
  const url = pullRequestUrl(claim, pullRequest);
  const buttons = [];
  if (state.failedCheck && url) buttons.push(externalLink("View failing checks", `${url}/checks`, "delivery-button link"));
  if (needs === "person" && url) buttons.push(externalLink(`Open ${subjectText(claim)}`, url, "delivery-button link"));
  const offered = (key, text, className) => {
    if (offers[key]?.allowed) buttons.push(actionButton(key, text, (button) => press(key, button), className));
  };
  if (readFailed) {
    const retry = actionButton("read-retry", reading ? "Reading…" : "Retry read", (button) => press("read-retry", button));
    if (reading) {
      retry.disabled = true;
      retry.setAttribute("aria-busy", "true");
    }
    buttons.push(retry);
  } else {
    if (claim.held_pull_request) {
      offered("approve", "Approve and merge", "go");
      if (url) buttons.push(externalLink(`Open ${subjectText(claim)}`, url, "delivery-button link"));
      if (recoverTargets(claim).includes("backlog")) offered("end", "Send back…");
    } else if (needs === "approve") offered("approve", "Approve for landing", "go");
    if (state.kind === "stopped" || state.kind === "uncertain") offered("retry", "Try landing again…");
    if (state.kind === "withdrawn") offered("end", "End this attempt…", "recover");
    if (state.kind === "failed") offered("end", "Move the task…");
  }
  const boxed = state.kind === "uncertain" ? ["retry"] : [needs];
  const refusals = readFailed ? [] : refusalTexts(offers, boxed, told);
  let readErrorLine = null;
  if (readFailed) {
    const failure = `Last-known state. ${sentence(`Delivery state could not be read: ${readError?.message || readError}`)} Retry the read to confirm actions.`;
    readErrorLine = el("p", { class: "delivery-why delivery-read-error", role: reading ? "status" : "alert" }, [
      reading ? inPlaceOf(failure, "Last-known state. Reading delivery state…") : failure,
    ]);
  }
  const id = `${idPrefix}-${claim.claim_id || "claim"}`;
  const started = whenNode(claim.created_at);
  const block = el("section", {
    class: `delivery-now tone-${state.tone}${asks ? " asks" : ""}`,
    "aria-labelledby": id,
  }, [
    el("span", { class: asks ? "delivery-mark" : "delivery-dot", "aria-hidden": "true" }),
    el("div", { class: "delivery-head" }, [
      el("h3", { id }, partsNodes(state.title, claim, pullRequest)),
      claim.held_pull_request && !readFailed && offers.approve?.allowed
        ? el("span", { text: "Orbit merges this version, then closes the task." }) : null,
      state.next ? el("span", {}, [state.next, state.nextHint ? hint(state.nextHint) : null]) : null,
    ]),
    el("div", { class: "delivery-rest" }, [
      warning ? null : el("p", { class: "delivery-meta" }, [el("span", {}, [
        el("span", {}, runNodes(claim)),
        started ? el("span", { class: "delivery-started" }, ["started ", started]) : null,
      ])]),
      claim.held_pull_request ? el("p", { class: "delivery-meta", text: heldVersion(claim) }) : null,
      state.why?.some(Boolean) && (claim.held_pull_request || !(refusals.length && needs === "approve"))
        ? el("p", { class: "delivery-why" }, partsNodes(state.why, claim, pullRequest)) : null,
      claim.held_pull_request && !readFailed && offers.approve?.allowed
        ? el("p", { class: "delivery-why", text: "You can withdraw it in Delivery until Orbit sends the merge." }) : null,
      readErrorLine,
      ...refusals.map((text) => el("p", { class: "delivery-why", text })),
      buttons.length ? el("div", { class: "delivery-buttons" }, buttons) : null,
    ]),
  ]);
  block.dataset.state = state.kind;
  if (readFailed) block.dataset.readError = "true";
  return block;
}

// --- the facts --------------------------------------------------------------

function fold(className, summary, children, open = false) {
  const details = el("details", { class: `delivery-fold ${className}` }, [el("summary", {}, summary), ...children]);
  details.open = open;
  return details;
}

function filesLine(claim) {
  const files = Array.isArray(claim.footprint) ? claim.footprint : [];
  if (!files.length) return line("Files", "none recorded");
  const text = claim.footprint_protected ? `${files.length} held for this task` : `${files.length}, no longer held`;
  return line("Files", fold("delivery-files", text, [el("ul", {}, files.map((file) => el("li", { class: "mono", text: file })))]));
}

/// The review disposition is `"not_required"` or one variant key holding the
/// review's evidence. An unknown shape names its variant.
function reviewLine(review = {}) {
  const { disposition, policy } = review;
  const policyText = `Policy: ${policy ? humanize(policy) : "not recorded"}.`;
  if (!disposition || typeof disposition !== "object") {
    const words = disposition === "not_required" ? "not required" : humanize(disposition || "not recorded");
    return line("Review", status([words, "muted", `${sentence(review.summary) || "No reviewer ran and there is no verdict."} ${policyText}`]));
  }
  const [variant] = Object.keys(disposition);
  const evidence = disposition[variant] || {};
  const [word, tone] = evidence.verdict ? wordsFor(VERDICTS, evidence.verdict) : [humanize(variant || "recorded"), "neutral"];
  const timing = { before_landing: "before landing", before_pr: "before the pull request" }[variant] || humanize(variant || "");
  const parts = [`Reviewed ${timing}`.trim()];
  if (evidence.reviewer_crew) parts.push(`by crew ${evidence.reviewer_crew}`);
  const attempt = evidence.attempt_id ? `, attempt ${evidence.attempt_id}` : "";
  const head = evidence.reviewed_head_sha ? `, on ${shortCommit(evidence.reviewed_head_sha)}` : "";
  const note = evidence.verdict
    ? `${parts.join(" ")}${attempt}${head}. The owner checked the certificate. ${policyText}`
    : `${sentence(review.summary) || ""} ${policyText}`.trim();
  return line("Review", status([word, tone, note], evidence.reviewer_crew ? `crew ${evidence.reviewer_crew}` : null));
}

function validationLine(handoff) {
  const logs = Array.isArray(handoff.validation) ? handoff.validation : [];
  const commands = Array.isArray(handoff.required_commands) ? handoff.required_commands : [];
  if (!logs.length && !commands.length) return line("Validation", "no commands required");
  const note = [`${countOf(logs.length, "log")} for ${countOf(commands.length, "required command")}.`,
    ...logs.map((entry) => `${entry.path} · ${shortCommit(entry.sha256)}`)].join("\n");
  return line("Validation", commands.join(", ") || "no commands required", hint(note));
}

function deliveredAs(claim) {
  const { kind, number, covering_commit: covering } = deliveryOf(claim);
  switch (kind) {
    case "pull_request": return number == null ? "pull request" : `pull request #${number}`;
    case "local_candidate": return "local commit, merged by the owner";
    case "already_landed": return `already landed in ${shortCommit(covering)}`;
    case "no_diff": return "a result without changes";
    default: return kind ? humanize(kind) : "not recorded";
  }
}

const HOLD_NOTES = {
  current: "The hold is current. If the time passes, the files stay protected and the attempt is still alive.",
  expired: "The time has passed. The files stay protected and the attempt is still alive: this is not proof that it died.",
};

function technicalDetail(claim, state) {
  const { handoff } = claim;
  const heading = (text) => el("h4", { text });
  const rows = [];
  if (handoff) {
    const candidate = handoff.candidate || {};
    const landingBranch = candidate.landing_branch || candidate.base_branch || "?";
    const base = candidate.base_branch && candidate.base_branch !== landingBranch ? ` (from base ${candidate.base_branch})` : "";
    const landing = handoff.landing || {};
    let words = wordsFor(LANDINGS, landing.state);
    if (state.kind === "waiting") words = ["waiting", "active", "Orbit looks again by itself and lands the same version once it can."];
    if (state.kind === "held") words = ["held by a rule", "warn", "Stopped before merging."];
    const note = [words[2], landing.job_run_id ? `Landing run ${landing.job_run_id}.` : null].filter(Boolean).join(" ");
    rows.push(
      heading("Submitted work"),
      line("Repository", candidate.repository || "not recorded"),
      line("Branch", mono(`${candidate.source_branch || "?"} → ${landingBranch}${base}`)),
      line("Version", mono(`${shortCommit(candidate.candidate?.commit)} on base ${shortCommit(candidate.base?.commit)}`)),
      line("Delivered as", deliveredAs(claim)),
      heading("Approval and landing"),
      line("Approval", status(wordsFor(APPROVALS, claim.held_pull_request ? "held" : handoff.authority?.state))),
      line("Landing", status([words[0], words[1], note], landing.attempt ? `try ${landing.attempt}` : null)),
    );
  }
  const hold = claim.reservation || {};
  const until = whenNode(hold.expires_at);
  let held = ["released"];
  if (claim.unsettled === true) {
    const text = !until ? ["no end recorded"] : [hold.expired ? "time passed at " : "until ", until];
    held = [...text, hint(hold.expired ? HOLD_NOTES.expired : HOLD_NOTES.current)];
  }
  rows.push(
    heading("Attempt"),
    line("ID", mono(claim.claim_id || "not recorded")),
    line("State", status(wordsFor(PHASES, claim.phase))),
    line("Last event", EVENTS[claim.last_event] || humanize(claim.last_event || "not recorded")),
    line("Files held", held),
  );
  const evidence = readLandingEvidence(handoff?.landing?.evidence);
  if (evidence) {
    const size = evidence.raw.length < 1000 ? `${evidence.raw.length}` : `${(evidence.raw.length / 1000).toFixed(1)}k`;
    rows.push(fold("delivery-raw", [
      state.kind === "landed" ? "Full landing message" : "Full stop message",
      el("span", { class: "delivery-size", text: `${evidence.structured ? "JSON" : "text"} · ${size} chars` }),
    ], [el("pre", { class: "mono", text: evidence.pretty })]));
  }
  return fold("delivery-technical", "Technical detail", rows);
}

function factLines(claim) {
  return el("div", { class: "delivery-facts" }, [
    claim.handoff ? reviewLine(claim.handoff.review) : null,
    claim.handoff ? validationLine(claim.handoff) : null,
    filesLine(claim),
  ]);
}

/// The actions under the facts: another landing try while Orbit waits, and at
/// the end, apart, the ones that cannot be undone.
function buildFoot(claim, state, offers, press, told) {
  const inBox = new Set(["withdrawn", "failed"].includes(state.kind) ? ["end"] : []);
  if (claim.held_pull_request && recoverTargets(claim).includes("backlog")) inBox.add("end");
  if (["stopped", "uncertain"].includes(state.kind)) inBox.add("retry");
  // The current attempt's approval is always in its box.
  if (state.kind !== "earlier") inBox.add("approve");
  const keys = ["approve", "retry", "withdraw", "end"].filter((key) => offers[key] && !inBox.has(key));
  const button = (key, text, className) =>
    (keys.includes(key) && offers[key].allowed ? actionButton(key, text, (node) => press(key, node), className) : null);
  const next = [button("approve", "Approve for landing", "go"), button("retry", "Try landing now…")].filter(Boolean);
  const final = [button("withdraw", "Withdraw approval…", "revoke"), button("end", "End this attempt…", "recover")].filter(Boolean);
  const texts = refusalTexts(offers, keys, told);
  if (!next.length && !final.length && !texts.length) return null;
  return el("div", { class: "delivery-foot" }, [
    ...next,
    ...texts.map((text) => el("p", { class: "delivery-refusal", text })),
    final.length ? el("div", { class: "delivery-final" }, final) : null,
  ]);
}

// --- the section ------------------------------------------------------------

/// How an earlier attempt ended, in one line.
function earlierText(claim, state) {
  const subject = claim.handoff ? subjectText(claim) : null;
  if (state.kind === "landed") return `Landed ${subject || "its work"}`;
  if (claim.handoff?.authority?.state === "revoked") return `Approval withdrawn, ${subject} not landed`;
  if (claim.phase === "failed") return subject ? `Failed after submitting ${subject}` : "Failed before submitting work";
  if (claim.phase === "revoked") return subject ? `Ended, ${subject} not landed by Orbit` : "Ended before submitting work";
  return partsText(state.title, claim);
}

/// The section for a task's claims. `run(key, claim, args, onAnswer, button)`
/// sends an owner decision; approval goes at once, the rest through a dialog.
export function buildDeliverySection(claims, { capabilities, completion, hold, pullRequest, run, owner }) {
  const activeOwner = owner?.has_card ? owner : null;
  const current = activeOwner || currentClaim(claims);
  const settings = { completion, hold };
  const pressFor = (claim) => (key, button) => (key === "approve"
    ? run(key, claim, {}, () => {}, button)
    : dialogFor(key, claim, (action, args, onAnswer) => run(action, claim, args, onAnswer, button)));

  const state = deliveryState(current, settings);
  const offers = offersFor(current, hold, capabilities);
  const told = new Set();
  const attempt = el("div", { class: "delivery-attempt" }, [
    buildStateBlock(current, state, offers, { pullRequest, press: pressFor(current), told }),
    buildProgressStrip(deliverySteps(current, state), { className: "delivery-progress", label: "Delivery progress" }),
    activeOwner ? null : factLines(current),
    activeOwner ? null : technicalDetail(current, state),
    buildFoot(current, state, offers, pressFor(current), told),
  ]);
  attempt.dataset.claimId = current.claim_id || "";

  const earlier = claims.filter((claim) => claim !== current)
    .sort((a, b) => String(b.created_at || "").localeCompare(String(a.created_at || "")));
  if (!earlier.length) return attempt;
  return el("div", {}, [attempt, el("section", { class: "delivery-earlier", "aria-label": "Earlier attempts" }, [
    el("h3", { text: `Earlier attempts · ${earlier.length}` }),
    ...earlier.map((claim) => {
      const past = deliveryState(claim, settings);
      const pastOffers = offersFor(claim, hold, capabilities);
      return fold("delivery-old", [
        el("span", { class: `delivery-status tone-${claim.handoff?.authority?.state === "revoked" ? "danger" : past.tone}`, text: earlierText(claim, past) }),
        el("span", { class: "delivery-when" }, [whenNode(claim.created_at)]),
      ], [el("div", { class: "delivery-old-body" }, [
        line("Run", runNodes(claim)),
        factLines(claim),
        technicalDetail(claim, past),
        buildFoot(claim, { kind: "earlier" }, pastOffers, pressFor(claim), new Set()),
      ])]);
    }),
  ])]);
}

// The states told above the other tabs. A needed approval and a failed attempt
// already have their own place there: the task's actions and its block callout.
const WARNINGS = new Set(["uncertain", "stopped", "held", "withdrawn"]);

/// The warning above the other tabs, or `null` when nothing needs a person.
/// Its buttons go to the section, which has the one place that sends a request.
/// When `readError` is set, last-known warning facts remain visible and claim
/// actions are replaced with read recovery. `idPrefix` scopes the heading's
/// `id`: the warning above the tabs keeps `delivery-warning`, and a warning
/// inside the Delivery panel passes `delivery-state`, so both mounted copies
/// never share an `id`.
export function buildDeliveryWarning(claims, { capabilities, completion, hold, pullRequest, readError = null, reading = false, onAction, idPrefix = "delivery-warning" }) {
  const claim = currentClaim(claims);
  const state = claim ? deliveryState(claim, { completion, hold }) : null;
  if (!state || !WARNINGS.has(state.kind)) return null;
  return buildStateBlock(claim, state, offersFor(claim, hold, capabilities), { pullRequest, press: onAction, warning: true, idPrefix, readError, reading });
}
