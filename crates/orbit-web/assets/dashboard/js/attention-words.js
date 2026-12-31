// Orbit dashboard: what an attention item says to a person.
// Pure vanilla JS, split into ES modules with no build step.
//
// One sentence per kind, written from the item's kind and typed detail only,
// except `delivery_hold`, whose backend `reason` is already a plain-words
// sentence from `refusal_sentence`. Other `reason` values are prose for a log:
// they are never parsed or quoted in a sentence, and neither are commands or
// the names of checks.

function counted(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

export function listed(names) {
  return names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
}

const DECISION_SENTENCES = {
  block_triage: "Stopped. Choose how it goes on",
  pilot_admission: "Choose whether this task may start",
  proposed_approval: "Needs your answer before it can start",
  review_approval: "Needs your answer before it can finish",
  agent_request: "An agent has a question for you",
  resident_authority: "A resident asks for more authority",
  script_grant: "A script needs your consent to run",
};

/// Whether an open request leaves the operator something to choose. Orbit files
/// one over a stopped task even when no answer would change anything, to keep it
/// stopped. An older Orbit does not say what an answer changes: the page then
/// counts the answers, each a step without a tool.
export function attentionAsksChoice(item) {
  if (!item?.refs?.decision_id) return false;
  if (Array.isArray(item.answers) && item.answers.length) return item.answers.some((answer) => answer?.changes !== false);
  if (item.kind !== "blocked" && item.detail?.gate !== "block_triage") return true;
  const steps = [item.next, ...(Array.isArray(item.next?.also) ? item.next.also : [])];
  return steps.filter((step) => step && !step.tool).length > 1;
}

function decisionSentence(item, detail) {
  if (detail.gate === "block_triage" && !attentionAsksChoice(item)) return BLOCKED_SENTENCES.escalated;
  if (detail.gate === "plugin_request") {
    return detail.plugin ? `The ${detail.plugin} plugin asks you to decide` : "A plugin asks you to decide";
  }
  return DECISION_SENTENCES[detail.gate] || "A question waits for your answer";
}

const PILOT_HOLD_SENTENCES = {
  stable_tier_breaking: "A breaking change. It needs your sign-off",
  operator_validation: "Needs a check that only you can run",
  host_operational: "Needs your hands on a host",
  native_os: "Needs an operating system it cannot get here",
  pilot_duplicate: "Looks like a copy of another task",
  pilot_already_landed: "Looks done already",
  pilot_assessment_stale: "Must be checked again before it can start",
  pilot_footprint_unresolved: "Does not say yet which files it changes",
};

const BLOCKED_SENTENCES = {
  external_prerequisite: "Stopped. It needs something only you can give",
  escalated: "Stopped, and Orbit could not repair it",
  undecided: "Stopped. It will not start again by itself",
};

const COMPLETION_HOLD_SENTENCES = {
  paths: "Finished. It changes files that need your approval",
  types: "Finished. This type of task needs your approval",
  tags: "Finished. Its tag asks for your approval",
  complexity_at_least: "Finished. A task this complex needs your approval",
};

function reviewSentence(item, detail) {
  switch (detail.waiting_on) {
    case "approval":
      return "The review passed. It needs your approval";
    case "completion_hold":
      return COMPLETION_HOLD_SENTENCES[detail.field] || "Finished. It needs your approval";
    case "review_budget":
      return "The review used up its time and did not pass";
    case "unmet_criteria_held": {
      const open = Array.isArray(detail.criteria) ? detail.criteria.length : 0;
      if (!open) return "Finished, but not every criterion is met";
      return `Finished, but ${counted(open, "criterion").replace("criterions", "criteria")} ${open === 1 ? "is" : "are"} not fully met`;
    }
    case "delivery_hold":
      return String(item?.reason || "").trim() || "Its pull request could not be delivered";
    default:
      return "";
  }
}

/// The one task a stopped item waits for, where its record names exactly one:
/// the task it duplicates, or its only unfinished dependency. A blocker's kind is
/// no shared cause, as two blockers of one kind need not be the same thing.
/// A task id is one task on a whole host, whichever workspaces wait for it.
export function attentionCause(item) {
  if (item.kind !== "blocked" && item.kind !== "pilot_hold") return null;
  const duplicate = item.cause?.duplicate_of;
  const dependencies = item.cause?.dependencies;
  const task = duplicate || (dependencies?.length === 1 ? dependencies[0] : null);
  if (!task?.task_id) return null;
  const relation = duplicate ? "duplicate" : "dependency";
  return { key: `${relation}:${item.host?.machine_id || ""}:${task.task_id}`, relation, task };
}

/// What `count` tasks with one cause say in one line.
export function attentionCauseSentence(cause, count) {
  return cause.relation === "duplicate"
    ? `${count} tasks look like copies of ${cause.task.task_id}`
    : `${count} tasks wait for ${cause.task.task_id}`;
}

const STALLED_DELIVERY_SENTENCES = {
  landing_stopped: "Its pull request was not merged",
  conflict: "Its pull request conflicts with newer work",
  failed_checks: "Its pull request fails a check",
  delivery_cancelled: "Its delivery was cancelled before review finished",
};

const SETTLEMENT_SENTENCES = {
  unmet_criteria_held: "Merged, but not every criterion is met",
  unverified_merged_head: "Merged, but Orbit did not check what was merged",
};

const RUN_FAILED_SENTENCES = {
  timeout: "A run took too long and was ended",
  interrupted: "A run was interrupted",
};

const RUN_STUCK_SENTENCES = {
  dead_owner: "A run lost the process that drives it",
  wall_clock_bound: "A run goes on for longer than it should",
  memory_pressure: "A run stands still for want of memory",
};

const NOTICE_SENTENCES = {
  warn: "A warning is posted",
  incident: "An incident is open",
  maintenance: "Maintenance is announced",
  info: "A notice is posted",
};

function failingChecks(detail) {
  return (Array.isArray(detail?.checks) ? detail.checks : []).filter((check) => check?.status === "error");
}

function signInChecks(detail) {
  return Array.isArray(detail?.sign_in_checks)
    ? detail.sign_in_checks.filter((name) => typeof name === "string" && name)
    : [];
}

function workStoppingInfo(detail, excludeSignIn = false) {
  const checks = Array.isArray(detail?.checks) ? detail.checks : [];
  const signIns = new Set(signInChecks(detail));
  const isSignIn = (name) => (signIns.size
    ? signIns.has(name)
    : name === "github-auth" || String(name || "").startsWith("provider-auth:"));
  const names = [...new Set(detail.work_stopping_checks
    .filter((name) => typeof name === "string" && name && (!excludeSignIn || !isSignIn(name))))].sort();
  const statusByName = new Map(checks.filter((check) => check?.check).map((check) => [check.check, check.status]));
  const allErrors = names.length > 0 && names.every((name) => statusByName.get(name) === "error");
  return { names, allErrors };
}

/// Counts blocking health checks for a doctor `host_unhealthy` item, using
/// `detail.work_stopping_checks` when present (so work-stopping warnings such
/// as `pull-protocol` and `pull-settlements` count) and falling back to
/// `status === "error"` checks for legacy hosts without that field.
export function blockingHealthChecks(detail, { excludeSignIn = false } = {}) {
  if (Array.isArray(detail?.work_stopping_checks)) {
    const { names, allErrors } = workStoppingInfo(detail, excludeSignIn);
    return { count: names.length, allErrors };
  }
  const signIns = new Set(signInChecks(detail));
  const isSignIn = (name) => (signIns.size
    ? signIns.has(name)
    : name === "github-auth" || String(name || "").startsWith("provider-auth:"));
  const failing = failingChecks(detail)
    .filter((check) => !excludeSignIn || !isSignIn(check.check));
  return { count: failing.length, allErrors: failing.length > 0 };
}

export function blockingHealthClause(blocking, many) {
  return blocking.allErrors
    ? `${many ? "fail" : "fails"} ${counted(blocking.count, "health check")}`
    : `${many ? "have" : "has"} ${counted(blocking.count, "blocking health check")}`;
}

function healthSentence(_item, detail, hosts) {
  const many = hosts.length > 1;
  if (detail.cause === "version_skew") return `${listed(hosts)} ${many ? "run" : "runs"} another version of Orbit`;
  if (detail.cause && detail.cause !== "doctor") return `${listed(hosts)} could not be read`;
  if (detail.sign_in_needed === true) {
    const otherBlocking = blockingHealthChecks(detail, { excludeSignIn: true });
    if (otherBlocking.count) {
      return `${listed(hosts)} ${blockingHealthClause(otherBlocking, many)} and ${many ? "need" : "needs"} a sign-in`;
    }
    return `${listed(hosts)} ${many ? "need" : "needs"} a sign-in`;
  }
  const blocking = blockingHealthChecks(detail);
  if (blocking.count) return `${listed(hosts)} ${blockingHealthClause(blocking, many)}`;
  const warnings = Array.isArray(detail.checks) ? detail.checks.length : 0;
  return warnings ? `${listed(hosts)} ${many ? "have" : "has"} ${counted(warnings, "health warning")}` : "";
}

/// What an item is about, as a key. Items with the same key are one line: those
/// that name the same task, and the same blocking checks of a host, on however
/// many hosts and through whichever workspaces they were read. Doctor items
/// needing a sign-in stay separate from those that do not, and doctor items that
/// do not need a sign-in stay separate when only one of them needs credential
/// configuration, because their lines differ by that clause.
export function attentionSubjectKey(item) {
  const workspace = item.workspace?.id || "";
  if (item.refs?.task_id) return `task:${workspace}:${item.refs.task_id}`;
  if (item.kind === "host_unhealthy") {
    const doctor = !item.detail?.cause || item.detail.cause === "doctor";
    const signIn = doctor && item.detail?.sign_in_needed === true;
    const credentialConfig = doctor && !signIn && item.detail?.credential_config_needed === true;
    const credentialSuffix = credentialConfig ? ":credential-config" : "";
    if (doctor && Array.isArray(item.detail?.work_stopping_checks)) {
      const checks = Array.isArray(item.detail.checks) ? item.detail.checks : [];
      const blocking = workStoppingInfo(item.detail);
      if (blocking.names.length) {
        return `health:${signIn}:${blocking.allErrors ? "true" : "blocking"}:${blocking.names.join(",")}${credentialSuffix}`;
      }
      if (checks.length) {
        return `health:${signIn}:false:${checks.map((check) => check?.check).sort().join(",")}${credentialSuffix}`;
      }
      if (signIn) return "health:true";
      return `item:${item.id}`;
    }
    const failing = failingChecks(item.detail);
    const checks = failing.length ? failing : Array.isArray(item.detail?.checks) ? item.detail.checks : [];
    if (checks.length) {
      return `health:${signIn}:${failing.length > 0}:${checks.map((check) => check?.check).sort().join(",")}${credentialSuffix}`;
    }
    if (signIn) return "health:true";
  }
  return `item:${item.id}`;
}

const KIND_SENTENCES = {
  decision_open: decisionSentence,
  act_open: (_item, detail) => (detail.act_count > 0
    ? `An agent asks to do ${counted(detail.act_count, "thing")} in your name`
    : "An agent asks to act in your name"),
  act_failed: (_item, detail) => (detail.state === "unknown"
    ? "Something you allowed ended without a result"
    : "Something you allowed failed"),
  blocked: (item, detail) => (attentionAsksChoice(item)
    ? DECISION_SENTENCES.block_triage
    : BLOCKED_SENTENCES[detail.basis] || "Stopped"),
  pilot_hold: (item, detail) => (item.refs?.decision_id
    ? DECISION_SENTENCES.pilot_admission
    : PILOT_HOLD_SENTENCES[detail.hold] || "Held before it starts"),
  pilot_warning: (_item, detail) => {
    const found = Array.isArray(detail.findings) ? detail.findings.length : 0;
    return found
      ? `The check before the start found ${counted(found, "problem")}`
      : "The check before the start found a problem";
  },
  review_waiting: reviewSentence,
  review_delivery_stalled: (_item, detail) => STALLED_DELIVERY_SENTENCES[detail.blocker] || "Its pull request stands still",
  merge_settlement_refused: (_item, detail) => SETTLEMENT_SENTENCES[detail.code] || "Merged, but the task could not be closed",
  run_failed: (_item, detail) => detail.error_sentence || RUN_FAILED_SENTENCES[detail.state] || "A run failed",
  run_stuck: (_item, detail) => RUN_STUCK_SENTENCES[detail.cause] || "A run is stuck",
  claim_stale: (_item, detail) => (detail.run_alive
    ? "A run holds this task past its time and still works"
    : "A run may have left this task held"),
  ci_red: (_item, detail) => `Checks fail on ${detail.branch || "the main line"}`,
  friction_untriaged: () => "A reported problem is not sorted yet",
  host_unhealthy: healthSentence,
  notice_open: (_item, detail) => NOTICE_SENTENCES[detail.notice_kind] || NOTICE_SENTENCES.info,
  resident_stalled: (_item, detail) => {
    if (detail.kind === "seat_unfilled") return "No agent could take a resident seat";
    return detail.cycle_routine_disabled ? "Residents are off: the routine that wakes them is disabled" : "A resident went quiet";
  },
  routine_tripped: (item) => (item.refs?.routine
    ? `The routine ${item.refs.routine} kept failing and is stopped`
    : "A routine kept failing and is stopped"),
  drain_paused: () => "The drain is paused, and work waits for it",
  drain_breaker_open: (_item, detail) => (detail.failed_in_last_hour > 0
    ? `The drain failed ${counted(detail.failed_in_last_hour, "time")} in an hour and stopped trying`
    : "The drain kept failing and stopped trying"),
  held_ready: (_item, detail) => (detail.task_hold
    ? "Ready, but held on purpose"
    : "Ready, but held without a reason"),
  parked_lock: (_item, detail) => (detail.blocked_count > 0
    ? `Nobody moves it, and ${counted(detail.blocked_count, "other")} ${detail.blocked_count === 1 ? "waits" : "wait"} for it`
    : "Nobody moves it, and others wait for it"),
  provider_limit_wait: (_item, detail) => (detail.provider
    ? `Waits until ${detail.provider} has usage left`
    : "Waits until its provider has usage left"),
  final_recovery_wait: () => "Waits to be tried again",
  delivery_stale_base: (_item, detail) => {
    const base = detail.base || "the main line";
    return detail.ahead > 0
      ? `Nothing is delivered: ${base} has commits here that nobody else has`
      : `Nothing is delivered: ${base} is behind and has unsaved changes`;
  },
};

/// Whether this condition states that a task cannot start yet.
export function attentionPreventsStart(item) {
  const kind = item?.kind;
  const detail = item?.detail && typeof item.detail === "object" ? item.detail : {};
  if (kind === "pilot_hold" || kind === "blocked" || kind === "provider_limit_wait" || kind === "final_recovery_wait") {
    return true;
  }
  if (kind === "pilot_warning" && detail.held === true) return true;
  return kind === "decision_open"
    && (detail.gate === "pilot_admission" || detail.gate === "proposed_approval" || detail.gate === "block_triage");
}

/// Wording for a `held_ready` condition shown beside another condition on the
/// same task that prevents the task from starting, avoiding a ready/not-ready
/// contradiction.
export function attentionHeldAlsoText(item) {
  return item?.detail?.task_hold ? "Also held on purpose" : "Also held without a reason";
}

/// The one sentence that says what happened. A kind (or a value of its detail)
/// without words gets a plain one; the item's reason is behind it. `hosts` names
/// every host of a line that stands for the same trouble on several.
export function attentionSentence(item, hosts = [item?.host?.name || "A host"]) {
  const write = Object.hasOwn(KIND_SENTENCES, item?.kind) ? KIND_SENTENCES[item.kind] : null;
  const sentence = write ? write(item, item.detail && typeof item.detail === "object" ? item.detail : {}, hosts) : "";
  return sentence || "Something needs a look";
}

// Kinds whose reason is a title a person wrote. Act requests never stand bare
// by their asker's question; Orbit's own question or sentence names them.
const TITLED_BY_REASON = new Set(["friction_untriaged", "notice_open"]);

/// The words of an item's row where nothing else names it: Orbit's own question
/// for an act request, the title a person gave a notice or record, else the
/// sentence.
export function attentionRowText(item) {
  if (item?.kind === "act_open") {
    return String(item.detail?.question || "").trim() || attentionSentence(item);
  }
  const title = TITLED_BY_REASON.has(item?.kind) ? String(item.reason || "").trim() : "";
  return title || attentionSentence(item);
}

/// What the sentence is about: the task's title without its bracketed prefix,
/// or the title of the notice or record. `prefix` is that prefix.
export function attentionSubject(item) {
  if (item?.kind === "act_open") {
    const target = item.detail?.target_task?.title;
    if (target) return attentionSubject({ task: { title: target } });
    return { title: String(item.detail?.question || "").trim(), prefix: "" };
  }
  if (item?.kind === "act_failed") return { title: "", prefix: "" };
  if (TITLED_BY_REASON.has(item?.kind)) return { title: String(item.reason || "").trim(), prefix: "" };
  const title = String(item?.task?.title || "").trim();
  const prefixed = /^\[([^\]]+)\]\s*(\S.*)$/s.exec(title);
  return prefixed ? { title: prefixed[2], prefix: prefixed[1] } : { title, prefix: "" };
}
