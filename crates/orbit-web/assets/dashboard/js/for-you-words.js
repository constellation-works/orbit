// Orbit dashboard Work › For you: the words of an entry.
// Pure vanilla JS, split into ES modules with no build step.
//
// An entry is headed by what it asks of the operator. Attention heads the same
// item by what happened, so a kind without a sentence here uses Attention's.

import { attentionAsksChoice, attentionSentence, listed } from './attention-words.js';

export function plural(n, word) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

/// How long something has waited, in one unit.
export function spanText(seconds) {
  const minutes = Math.floor(seconds / 60);
  if (minutes < 1) return "less than a minute";
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  return hours < 24 ? `${hours} h` : plural(Math.floor(hours / 24), "day");
}

/// Seconds since an item began, or null when that is not known.
export function waitedSeconds(item) {
  const since = Date.parse(item.since || "");
  if (Number.isFinite(since)) return Math.max(0, (Date.now() - since) / 1000);
  return Number.isFinite(item.age_seconds) ? item.age_seconds : null;
}

/// Whether work stands still until this item is settled.
export function stopsWork(item) {
  if (item.kind === "drain_breaker_open") return true;
  return item.kind === "host_unhealthy" && item.detail?.work_stopped === true;
}

/// A check that fails because a person must sign in names GitHub or not.
function signInPlace(item) {
  const failing = (item.detail?.checks || []).filter((check) => check?.status === "error");
  return failing.length && failing.every((check) => check.check === "github-auth") ? " to GitHub" : "";
}

function hostSentence(item, hosts) {
  if (item.detail?.sign_in_needed !== true) return attentionSentence(item, hosts);
  const place = signInPlace(item);
  if (stopsWork(item)) return `Work stands still until ${listed(hosts)} can sign in${place}`;
  return `${listed(hosts)} ${hosts.length > 1 ? "need" : "needs"} you to sign in${place}`;
}

function reviewSentence(item) {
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

const STOPPED = "Choose how a stopped task goes on";

const SENTENCES = {
  act_open: () => "An agent asks to act in your name",
  blocked: (item) => (attentionAsksChoice(item) ? STOPPED : attentionSentence(item)),
  decision_open: requestSentence,
  host_unhealthy: hostSentence,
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
  const counted = one
    .replace(/^An? (pull request|finished change|agent) (waits|has a|asks)/, (_all, what, verb) => {
      const verbs = { "waits": "wait", "has a": "have a", "asks": "ask" };
      return `${count} ${what}s ${verbs[verb]}`;
    });
  return counted === one ? `${one} (${count})` : counted;
}
