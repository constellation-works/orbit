// What a task's delivery is doing, read from its claims: the one state the
// Delivery section opens with, the progress strip under it, and which owner
// actions apply. No DOM here; delivery-section.js draws what this decides.
//
// Three rules shape every sentence.
//
//  1. Unknown stays unknown. Missing provenance is "not recorded", never a guess.
//  2. A diagnostic is not a verdict. An elapsed hold or an absent run does not
//     prove that the attempt died.
//  3. Say what happened. Submitted work waits for approval to land, which is
//     not a review verdict; merged is not deployed.

// Stands for the delivered thing (its pull request, else its version) in a
// headline, so the view can link it.
export const SUBJECT = Symbol("delivery subject");

/// Landing evidence is an opaque string: an `owner_landing_refusal` JSON
/// diagnostic, a JSON string, or older plain text. Read it defensively for the
/// parts an operator acts on and keep the raw text for the disclosure.
export function readLandingEvidence(evidence) {
  if (evidence == null || evidence === "") return null;
  const raw = typeof evidence === "string" ? evidence : JSON.stringify(evidence);
  let parsed = evidence;
  if (typeof evidence === "string") {
    try {
      parsed = JSON.parse(evidence);
    } catch (_) {
      parsed = evidence;
    }
  }
  const structured = parsed !== null && typeof parsed === "object";
  const refusal = structured && !Array.isArray(parsed) ? parsed : {};
  const value = structured ? refusal.reason?.value ?? refusal.reason : parsed;
  const reason = typeof value === "string" && value.trim() ? value.trim() : null;
  return {
    raw,
    structured,
    pretty: structured ? JSON.stringify(parsed, null, 2) : String(parsed),
    reason,
    check: (/status check '([^'\n]+)' failed/.exec(reason || "") || [])[1] || null,
    test: (/failed with signature `([^`\n]+)`/.exec(reason || "") || [])[1] || null,
    waitingGate: refusal.repairable || refusal.requeue === true ? null : refusal.waiting_gate || null,
  };
}

/// The claim the section describes: the newest live one (unsettled or handed
/// off), else the newest of any.
export function currentClaim(claims) {
  const list = Array.isArray(claims) ? claims.filter(Boolean) : [];
  const newest = (rows) => rows.reduce((best, row) =>
    (!best || String(row.created_at || "") > String(best.created_at || "") ? row : best), null);
  return newest(list.filter((claim) => claim.unsettled === true || claim.phase === "handed_off")) || newest(list);
}

const authorityState = (claim) => claim.handoff?.authority?.state || null;
const landingState = (claim) => claim.handoff?.landing?.state || null;

// The task can still hold a new landing after a later attempt stopped for a
// different reason. An unresolved send can be retried to find its outcome.
function standingHoldBlocksRetry(claim, hold) {
  return Boolean(!claim.hold_approved && (claim.held_pull_request || claim.remaining_hold || hold?.rule) && claim.handoff?.authority?.operator_approved !== true &&
    !claim.unresolved_merge_intent);
}

/// Whether this claim's stopped (or uncertain) landing may be retried.
export function landingRetryOffered(claim, hold) {
  return Boolean(claim.handoff && claim.phase === "handed_off" && authorityState(claim) === "authorized" &&
    !claim.landing_invalidated && !standingHoldBlocksRetry(claim, hold) &&
    (landingState(claim) === "stopped" || claim.unresolved_merge_intent));
}

/// The statuses the owner says this claim's task may be moved to. An owner that
/// predates the list offered blocked and backlog, so those stay the fallback;
/// an empty list means none is valid.
export function recoverTargets(claim) {
  if (Array.isArray(claim.recover_targets)) return claim.recover_targets.filter((value) => typeof value === "string");
  return ["blocked", "backlog"];
}

/// The owner actions that apply to a claim now. While a merge is unconfirmed
/// the owner refuses to withdraw or to end, so neither applies.
export function claimActions(claim, hold) {
  if (claim.owner) return { approve: !!claim.held_pull_request, withdraw: !!claim.hold_approved, end: !!claim.held_pull_request };
  const uncertain = Boolean(claim.unresolved_merge_intent);
  return {
    approve: Boolean(claim.handoff && claim.phase === "handed_off" && !claim.landing_invalidated &&
      (authorityState(claim) === "not_authorized" || claim.held_pull_request)),
    retry: landingRetryOffered(claim, hold),
    withdraw: !claim.held_pull_request && authorityState(claim) === "authorized" && !uncertain,
    // Only the owner can prove currency: a failed claim can survive a later
    // attempt, and its creation time does not make it the current one.
    end: claim.current === true && (claim.unsettled === true || claim.phase === "failed") && !uncertain,
  };
}

/// Whether this claim can be ended or its task moved: the action applies, and
/// there is a status to move the task to.
export function canEnd(claim) {
  return claimActions(claim).end && recoverTargets(claim).length > 0;
}

/// Server text as a sentence: a capital first letter and a stop.
export function sentence(text) {
  const value = text ? String(text).trim() : "";
  if (!value) return null;
  const capital = value.charAt(0).toUpperCase() + value.slice(1);
  return /[.!?…]$/.test(capital) ? capital : `${capital}.`;
}

// The first line of a long reason, bounded: the full text is in the section's
// full stop message.
function firstLine(text) {
  const value = text ? String(text).split("\n")[0].trim() : "";
  return sentence(value.length > 240 ? `${value.slice(0, 239)}…` : value);
}

/// Whether a completion rule holds this stopped landing for a person: the only
/// place that decides it. `hold` is the task's record. It can be about an
/// earlier try, so it counts only for the run that stopped. An absent
/// `awaiting_approval` does not prove that a matching hold ended (approval
/// evidence may be missing, unreadable, stale, or not yet green); only an
/// explicit `way === "review"` observation clears it.
export function heldForPerson(claim, hold) {
  const run = claim.handoff.landing.job_run_id;
  return Boolean(hold?.rule && run && hold.run_id === run &&
    claim.awaiting_approval?.way !== "review");
}

export const REVIEW_AND_MERGE = "Review it, then merge it on GitHub.";

/// Why a completion rule held the landing, in parts the view can set: strings,
/// and `{ mono }` for the names.
function holdReason(hold) {
  const rule = ["Rule ", { mono: hold.rule }];
  const subject = hold.matched_task_id ? ["Task ", { mono: hold.matched_task_id }] : ["This one"];
  if (hold.field === "paths") {
    const unread = /^changed files unreadable/.test(hold.matched);
    return [...rule, " holds changes to ", { mono: hold.pattern }, ". ",
      ...(unread ? [sentence(hold.matched)] : ["This one changes ", { mono: hold.matched }, "."])];
  }
  if (hold.field === "complexity_at_least") {
    return [...rule, ` holds tasks of complexity ${hold.pattern} or above. `, ...subject, ` is ${hold.matched}.`];
  }
  if (hold.field === "types") return [...rule, ` holds tasks of type ${hold.pattern}. `, ...subject, " has that type."];
  return [...rule, " holds tasks tagged ", { mono: hold.pattern }, ". ", ...subject, " has that tag."];
}

// What Orbit waits for before it lands the same version by itself.
const WAITS = {
  required_checks_pending: { title: ["Waiting for checks on ", SUBJECT], next: "Orbit lands it when they pass." },
  base_checks_pending: { title: ["Waiting for checks on the base of ", SUBJECT], next: "Orbit lands it when they pass." },
  job_logs_unavailable: { title: ["Waiting to read the checks on ", SUBJECT], next: "Orbit looks again by itself." },
  forge_observation_unavailable: { title: ["Waiting for GitHub to answer about ", SUBJECT], next: "Orbit looks again by itself." },
};

export function heldVersion(claim) {
  if (claim.owner) return `${claim.owner.version.head.slice(0, 8)} → ${claim.owner.version.base_branch}`;
  const candidate = claim.handoff.candidate;
  return `${candidate.candidate.commit.slice(0, 8)} → ${candidate.landing_branch}`;
}

function stoppedLanding(claim, evidence, hold) {
  const landing = claim.handoff?.landing;
  if (claim.phase === "repair_pending") {
    return { kind: "repairing", tone: "active", title: ["Landing of ", SUBJECT, " stopped"], next: "Orbit is repairing it.", landing: "failed" };
  }
  if (claim.held_pull_request) {
    return {
      kind: "held", tone: "warn", needs: "approve", title: [SUBJECT, " needs approval"],
      why: holdReason(claim.held_pull_request.hold),
    };
  }
  if (claim.remaining_hold) {
    return { kind: "held", tone: "warn", needs: "person", title: ["Landing of ", SUBJECT, " stopped"],
      why: holdReason(claim.remaining_hold), landing: "held" };
  }
  if (!claim.hold_approved && heldForPerson(claim, hold)) {
    return {
      kind: "held", tone: "warn", needs: "person", title: [SUBJECT, " is held for a person"],
      next: claim.handoff.candidate?.delivery?.kind === "pull_request"
        ? REVIEW_AND_MERGE : "Review it, then land the candidate yourself.",
      why: holdReason(hold), landing: "held",
    };
  }
  const retryHeld = standingHoldBlocksRetry(claim, hold);
  const stopped = { kind: "stopped", tone: "danger", needs: retryHeld ? "person" : "retry", title: ["Landing of ", SUBJECT, " stopped"], landing: "failed" };
  const why = (...parts) => {
    const reason = parts.filter(Boolean);
    if (!retryHeld) return reason;
    return [...reason, ...(reason.length ? [" "] : []), "Rule ", { mono: hold.rule }, " still holds this delivery."];
  };
  if (evidence?.waitingGate) {
    if (evidence.waitingGate === "task_held") {
      const guidance = "Restore task access or ask the operator to release the hold when due.";
      if (!landingRetryOffered(claim, hold)) {
        return { ...stopped, next: guidance, why: why(firstLine(evidence.reason)) };
      }
      return {
        kind: "waiting", tone: "warn", title: [SUBJECT, " waits on a task hold"],
        next: guidance,
        why: ["Once the task is readable and clear, the next owner sweep can retry without delay, even after ordinary retries run out. A base update reservation can still block it."],
        landing: "active",
      };
    }
    const wait = WAITS[evidence.waitingGate];
    // Only the owner can promise another try; an older one does not say.
    if (landing.automatic_retries_spent === false && landingRetryOffered(claim, hold)) {
      return { kind: "waiting", tone: "active", title: ["Landing of ", SUBJECT, " waits"], next: "Orbit looks again by itself.", ...wait, landing: "active" };
    }
    return { ...stopped, next: landing.automatic_retries_spent ? "Orbit has stopped trying by itself." : null, why: why(firstLine(evidence.reason) || wait?.title?.[0]?.trim() || "The required checks have not cleared.") };
  }
  if (evidence?.check) {
    const failure = evidence.test
      ? [{ mono: evidence.check }, " fails on ", { mono: evidence.test }, "."]
      : [{ mono: evidence.check }, " failed."];
    return { ...stopped, next: "A required check failed.", failedCheck: true,
      why: why(...failure, retryHeld ? null : " Try again if the check was at fault; otherwise the work needs a fix.") };
  }
  return { ...stopped, why: why(firstLine(evidence?.reason) || (retryHeld ? null : "Try the same version again, or submit a fix.")) };
}

/// The state of one claim. `kind` names it, `tone` colours it, `title` and
/// `why` are parts (text, SUBJECT, `{ mono }`), `needs` is what a person must do
/// (`approve`, `retry`, `end`, or `person` for work outside Orbit), and
/// `landing` is how the strip's landing step reads. `completion` is the owner's
/// `distributed_completion` setting and `hold` the task's completion hold.
export function deliveryState(claim, { completion = null, hold = null } = {}) {
  if (claim.owner?.uncertain) {
    return {
      kind: "uncertain", tone: "danger", needs: "person",
      title: ["Merge of ", SUBJECT, " not confirmed"],
      why: [claim.owner.reason], landing: "active",
    };
  }
  if (claim.owner?.refused) {
    return {
      kind: "stopped", tone: "danger", needs: "person",
      title: ["GitHub refused to merge ", SUBJECT],
      why: [claim.owner.reason], landing: "failed",
    };
  }
  if (claim.owner?.withdrawn) {
    return {
      kind: "withdrawn", tone: "warn", needs: "person",
      title: ["Approval of ", SUBJECT, " withdrawn"], next: "Orbit will not land it.",
      why: [claim.owner.reason], landing: "held",
    };
  }
  if (claim.owner?.reason) {
    return { kind: "held", tone: "warn", title: ["Landing paused"], why: [claim.owner.reason], landing: "held" };
  }
  if (claim.owner) return claim.hold_approved
    ? { kind: "landing", tone: "active", title: ["Orbit is merging ", SUBJECT], landing: "active" }
    : stoppedLanding(claim, null, hold);
  const { phase, handoff } = claim;
  const evidence = readLandingEvidence(handoff?.landing?.evidence);
  const authority = authorityState(claim);
  const landing = landingState(claim);
  if (claim.unresolved_merge_intent) {
    return {
      kind: "uncertain", tone: "danger", needs: "person", title: ["Merge of ", SUBJECT, " not confirmed"], next: "Check it before you act.",
      why: ["Orbit sent the merge and lost the reply. Until the result is known, approval cannot be withdrawn and the attempt cannot be ended. Merge record ",
        { mono: claim.unresolved_merge_intent }, "."],
      landing: "active",
    };
  }
  if (phase === "landed" || landing === "merged" || landing === "completed" || authority === "completed") {
    const branch = handoff?.candidate?.landing_branch;
    return {
      kind: "landed", tone: "ok", title: ["Landed ", SUBJECT],
      ...(handoff?.landing?.merged
        ? { next: branch ? `Merged into ${branch}.` : "Merged.", nextHint: "Merged is not deployed." }
        : {}),
      landing: "done",
    };
  }
  if (phase === "failed") return { kind: "failed", tone: "danger", needs: "end", title: ["The attempt failed"], next: canEnd(claim) ? "Choose where the task goes." : null };
  if (phase === "revoked") return { kind: "ended", tone: "muted", title: ["The attempt was ended"] };
  if (!handoff) return { kind: "running", tone: "active", title: [phase === "claimed" ? "Starting" : "Running"] };
  if (claim.landing_invalidated || authority === "revoked") {
    const settle = handoff.authority?.settle_command;
    return {
      kind: "withdrawn", tone: "warn", needs: "end", title: ["Approval of ", SUBJECT, " withdrawn"], next: "Orbit will not land it.",
      why: [
        ...(settle ? ["If it was merged outside Orbit, run ", { mono: settle }, "."] : []),
        canEnd(claim) ? (settle ? " Otherwise end this attempt." : "End this attempt to move the task.") : null,
      ].filter(Boolean),
    };
  }
  if (landing === "stopped") return stoppedLanding(claim, evidence, hold);
  if (authority === "not_authorized") {
    return {
      kind: "approval", tone: "warn", needs: "approve", title: ["Approval needed for ", SUBJECT],
      why: [completion === "review" ? "This workspace asks a person to approve every landing." : "This work was submitted without an approval to land it."],
    };
  }
  if (claim.hold_approved) return { kind: "landing", tone: "active", title: ["Orbit is merging ", SUBJECT], landing: "active" };
  return { kind: "landing", tone: "active", title: ["Landing ", SUBJECT], landing: "active" };
}

/// Whether the Delivery section shows `hold` as the current attempt's state.
export function deliveryShowsHold(claims, hold, { completion = null } = {}) {
  const claim = currentClaim(claims);
  return Boolean(claim && deliveryState(claim, { completion, hold }).kind === "held");
}

/// The five delivery stages of a claim, in the shared progress strip's states.
export function deliverySteps(claim, state) {
  const authority = authorityState(claim);
  const landed = state.landing === "done";
  const submitted = Boolean(claim.handoff || claim.owner?.version) || landed;
  const step = (label, stage, extra = {}) => ({ label, state: stage, ...extra });
  let built = step("Building", "active");
  if (submitted) built = step("Built", "done");
  else if (state.kind === "failed") built = step("Failed", "failed");
  else if (state.kind === "ended") built = step("Ended", "cancelled");
  let approved = step("Approved", "pending");
  if (state.kind === "withdrawn" || authority === "revoked") approved = step("Withdrawn", "failed");
  else if (claim.held_pull_request || state.kind === "approval") approved = step("Approval", "awaiting");
  else if (claim.hold_approved || claim.owner?.refused || authority === "authorized" || landed) approved = step("Approved", "done");
  const landing = {
    done: step("Landing", "done"),
    active: step("Landing", "active"),
    failed: step("Stopped", "failed"),
    held: step("Held", "awaiting", { stateText: "waiting for a person" }),
  }[state.landing] || step("Landing", "pending");
  return [built, step("Submitted", submitted ? "done" : "pending"), approved, landing, step("Done", landed ? "done" : "pending")];
}
