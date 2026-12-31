// Orbit dashboard Work › For you: the words of an entry.
// Pure vanilla JS, split into ES modules with no build step.
//
// An entry is headed by what it asks of the operator. Attention heads the same
// item by what happened, so a kind without a sentence here uses Attention's.

import { attentionAsksChoice, attentionSentence, listed } from './attention-words.js';

export function plural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

/// Words from elsewhere as a sentence of their own: a capital letter and an end.
export function asSentence(text) {
  const words = String(text || "").trim();
  if (!words) return "";
  return `${words[0].toUpperCase()}${words.slice(1)}${/[.!?…][”"’)]*$/.test(words) ? "" : "."}`;
}

/// How long something has waited, in one unit.
export function spanText(seconds) {
  const minutes = Math.floor(seconds / 60);
  if (minutes < 1) return "less than a minute";
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? `${hours} h` : plural(Math.floor(hours / 24), "day");
}

/// Seconds an item had waited at `at`, or null when that is not known.
export function waitedSeconds(item, at = Date.now()) {
  const since = Date.parse(item.since || "");
  if (Number.isFinite(since)) return Math.max(0, (at - since) / 1000);
  return Number.isFinite(item.age_seconds) ? item.age_seconds : null;
}

/// Whether work stands still until this item is settled.
export function stopsWork(item) {
  if (item.kind === "drain_breaker_open") return true;
  return item.kind === "host_unhealthy" && item.detail?.work_stopped === true;
}

/// Check names that require a person to sign in. Uses the server's typed list
/// when present.
export function signInCheckNames(item) {
  const detail = item?.detail;
  return Array.isArray(detail?.sign_in_checks)
    ? detail.sign_in_checks.filter((name) => typeof name === "string" && name)
    : [];
}

/// Check names that need credential or auth configuration (not a sign-in).
export function credentialConfigCheckNames(item) {
  const detail = item?.detail;
  return Array.isArray(detail?.credential_config_checks)
    ? detail.credential_config_checks.filter((name) => typeof name === "string" && name)
    : [];
}

/// Check names that stop work.
export function workStoppingCheckNames(item) {
  const detail = item?.detail;
  return Array.isArray(detail?.work_stopping_checks)
    ? detail.work_stopping_checks.filter((name) => typeof name === "string" && name)
    : [];
}

/// Whether work stands still because a sign-in check failed (never because an
/// unrelated error occurred alongside a sign-in warning).
export function signInStopsWork(item) {
  if (item?.kind !== "host_unhealthy" || item.detail?.sign_in_needed !== true) return false;
  if (typeof item.detail.sign_in_work_stopped === "boolean") {
    return item.detail.sign_in_work_stopped;
  }
  // Older hosts omit `sign_in_work_stopped`: only attribute stopped work to
  // sign-in when every failing error check is a sign-in check.
  if (!stopsWork(item)) return false;
  const errors = (Array.isArray(item.detail.checks) ? item.detail.checks : [])
    .filter((check) => check?.status === "error");
  return errors.length > 0 && errors.every((check) => check.check === "github-auth" || String(check.check || "").startsWith("provider-auth:"));
}

/// A sign-in check that fails names GitHub when every sign-in check is `github-auth`.
function signInPlace(item) {
  const names = signInCheckNames(item);
  if (names.length) {
    return names.every((name) => name === "github-auth") ? " to GitHub" : "";
  }
  const failing = (Array.isArray(item.detail?.checks) ? item.detail.checks : []).filter((check) => check?.status === "error");
  return failing.length && failing.every((check) => check.check === "github-auth") ? " to GitHub" : "";
}

function hostSentence(item, hosts) {
  const detail = item.detail || {};
  const many = hosts.length > 1;
  if (detail.sign_in_needed !== true) {
    if (detail.credential_config_needed === true) {
      const errors = (Array.isArray(detail.checks) ? detail.checks : []).filter((check) => check?.status === "error").length;
      if (errors) {
        return `${listed(hosts)} ${many ? "fail" : "fails"} ${plural(errors, "health check")} and ${many ? "need" : "needs"} credential setup`;
      }
      return `${listed(hosts)} ${many ? "need" : "needs"} credential setup`;
    }
    return attentionSentence(item, hosts);
  }
  const place = signInPlace(item);
  if (signInStopsWork(item)) {
    return place ? `Nothing is delivered until ${listed(hosts)} can sign in${place}` : `Work stands still until ${listed(hosts)} can sign in`;
  }
  const signIns = new Set(signInCheckNames(item));
  const otherErrors = (Array.isArray(detail.checks) ? detail.checks : [])
    .filter((check) => check?.status === "error" && (signIns.size ? !signIns.has(check.check) : check.check !== "github-auth" && !String(check.check || "").startsWith("provider-auth:"))).length;
  if (otherErrors) {
    return `${listed(hosts)} ${many ? "fail" : "fails"} ${plural(otherErrors, "health check")} and ${many ? "need" : "needs"} you to sign in${place}`;
  }
  return `${listed(hosts)} ${many ? "need" : "needs"} you to sign in${place}`;
}

/// Whether an item is about a task whose change is merged and that is not
/// closed, because something stands against it.
export function waitsMerged(item) {
  if (item.kind === "merge_settlement_refused") return true;
  return item.kind === "review_waiting" && item.detail?.waiting_on === "unmet_criteria_held" && item.detail.landed === true;
}

/// What stands against closing a merged task. The run that reported the criteria
/// is on the task; here it would be a code.
export function againstClosing(item) {
  const criteria = item.detail?.waiting_on === "unmet_criteria_held" && Array.isArray(item.detail.criteria) ? item.detail.criteria : [];
  if (!criteria.length) return asSentence(item.reason_full || item.reason);
  const how = item.detail.partial_only ? "only partly met" : "not fully met";
  if (criteria.length === 1) return `Its worker reported criterion ${criteria[0]} as ${how}.`;
  return `Its worker reported criteria ${criteria.slice(0, -1).join(", ")} and ${criteria.at(-1)} as ${how}.`;
}

/// Whether no resident of a workspace can wake, so nobody takes what agents
/// would settle there.
export function nobodyOnDuty(item) {
  return item.kind === "resident_stalled" && item.detail?.cycle_routine_disabled === true;
}

const MERGED = "Decide whether a merged task is done";

function reviewSentence(item) {
  if (waitsMerged(item)) return MERGED;
  const what = item.refs?.pr_number ? "A pull request" : "A finished change";
  if (item.detail?.waiting_on === "completion_hold") return `${what} waits for your merge`;
  if (item.detail?.waiting_on === "approval") return `${what} waits for your approval`;
  return attentionSentence(item);
}

function requestSentence(item) {
  if (item.detail?.gate === "agent_request") return "An agent has a question";
  if (item.detail?.gate === "block_triage" && attentionAsksChoice(item)) return STOPPED;
  return attentionSentence(item);
}

const PROPOSAL = "Needs your answer before it can start";
const STOPPED = "Choose how a stopped task goes on";

const SENTENCES = {
  act_open: () => "An agent asks to act in your name",
  blocked: (item) => (attentionAsksChoice(item) ? STOPPED : attentionSentence(item)),
  decision_open: requestSentence,
  host_unhealthy: hostSentence,
  merge_settlement_refused: () => MERGED,
  resident_stalled: (item) => (nobodyOnDuty(item) ? "No agent is on duty" : attentionSentence(item)),
  review_waiting: reviewSentence,
};

/// What an item asks of the operator, in one sentence.
export function forYouSentence(item, hosts = [item.host?.name || "A host"]) {
  return (SENTENCES[item.kind] || attentionSentence)(item, hosts);
}

/// What several items with one sentence ask, as the head of their step.
export function forYouStepSentence(item, count) {
  const one = forYouSentence(item);
  if (one === STOPPED) return `Choose how ${count} stopped tasks go on`;
  if (one === MERGED) return `Decide whether ${count} merged tasks are done`;
  if (one === PROPOSAL) return `${count} proposals need your answer before they can start`;
  const counted = one
    .replace(/^An? (pull request|finished change|agent) (waits|has a|asks)/, (_all, what, verb) => {
      const verbs = { "waits": "wait", "has a": "have a", "asks": "ask" };
      return `${count} ${what}s ${verbs[verb]}`;
    });
  return counted === one ? `${one} (${count})` : counted;
}

/// A write can have nothing left to do because an earlier change settled it.
/// Keep these known terminal states distinct from failures and lost replies.
export function closedAnswerStatus(error) {
  if (error?.unconfirmed) return "";
  const raw = typeof error === "string" ? error : error?.message || "";
  const prefixed = raw.match(/^(request_expired|request_superseded):\s*(.*)$/i);
  const code = error?.code || (prefixed ? prefixed[1].toLowerCase() : "");
  const message = prefixed ? prefixed[2] : raw;
  if (code === "request_expired" || /^decision request `[^`]+` expired\b/i.test(message)) {
    return "This decision expired.";
  }
  if (/^decision request `[^`]+` was already answered\b/i.test(message)) {
    return "This decision was already answered.";
  }
  if (/^decision request `[^`]+` no longer matches the hold\b/i.test(message)) {
    return "This decision was superseded.";
  }
  if (/^(?:the )?(?:decision )?request was withdrawn\b/i.test(message)) {
    return "This decision was withdrawn.";
  }
  if (/^(?:the )?task (?:[A-Z][A-Z0-9]*-\d+ )?(?:is|was) already (?:finished|done|closed)\b/i.test(message)) {
    return "The task is already finished.";
  }
  return "";
}
