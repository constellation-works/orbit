// For you closes with one line: how many open items are not the operator's, and
// the way to them. It claims no number over a read that failed.

import { el } from './common.js';
import { acknowledgedOf, degradedEntries, unansweredHosts } from './attention.js';
import { nobodyOnDuty } from './for-you-words.js';

// Whether one read covers every host, workspace and source `hides` names. A cut
// list leaves the others uncounted only on a host that ignores `awaits`.
function bodyCovers(body, hides) {
  return Boolean(body)
    && (Boolean(body.others) || !body.counts?.truncated)
    && !acknowledgedOf(body).length
    && !unansweredHosts(body).length
    && !degradedEntries(body).some(hides);
}

/// Whether one read has complete open-incident notice evidence.
export function bodyCoversIncidents(body) {
  return bodyCovers(body, mayHideIncident);
}

// Whether the reads cover all that the line counts: every host and workspace
// answered whole, and no source that may hold such an item was left out.
function covers(read, bodies) {
  if (read.pending || read.lost) return false;
  return bodies.every((body) => bodyCovers(body, mayHideOtherItem));
}

// Kinds whose every item waits for the operator (awaited_party.rs Rule::All(Operator)).
// Every ByDetail kind, kind "all", empty or unknown kind may hide agent or held items.
const OPERATOR_ONLY_KINDS = new Set([
  "decision_open",
  "act_open",
  "act_failed",
  "blocked",
  "drain_breaker_open",
  "delivery_stale_base",
]);

const TRUNCATION_CODES = new Set(["item_cap", "response_truncated"]);

const isTruncatedGap = (entry) => TRUNCATION_CODES.has(entry.code);

// Whether a degraded entry may hide an open incident notice. A host-scoped
// capability denial only withholds doctor health checks, not notices.
function mayHideIncident(entry) {
  if (!entry.kind || entry.kind === "notice_open" || entry.kind === "all") return true;
  if (isTruncatedGap(entry)) return true;
  if (entry.scope.startsWith("host:")) {
    return !(entry.kind === "host_unhealthy" && entry.code === "capability");
  }
  return false;
}

// Whether a degraded entry may hide an item with an agent or on hold. Only a
// workspace-scoped, non-truncated gap of a strictly operator-only kind cannot.
function mayHideOtherItem(entry) {
  if (!entry.scope.startsWith("workspace:") || isTruncatedGap(entry)) return true;
  if (!OPERATOR_ONLY_KINDS.has(entry.kind)) return true;
  return entry.awaits === "agent" || entry.awaits === "held";
}

// Whether the residents of every workspace that was read are off.
function nobodyHasThem(read) {
  const off = new Set(read.items.filter(nobodyOnDuty).map((item) => item.workspace?.id));
  const places = read.bodies.flatMap((body) => body.filters?.workspace || []).map((place) => place?.id || place);
  return off.size > 0 && places.length > 0 && places.every((place) => off.has(place));
}

function restText(read) {
  if (read.failure) return "";
  const { count, body } = read.others;
  const whole = covers(read, body ? [body] : read.bodies);
  if (!count) return whole ? "Nothing else is open." : "";
  const things = count === 1 ? "1 more thing is open" : `${count} more things are open`;
  const open = whole ? things : `At least ${things}`;
  return nobodyHasThem(read) ? `${open}. Nobody has them yet.` : `${open}, with agents or on hold.`;
}

/// The closing line. It stands under every read, so the way to Attention is
/// always there.
export function restNode(read) {
  const text = restText(read);
  const node = el("p", { class: "for-you-rest" }, [
    text ? `${text} ` : "",
    el("a", { href: "#attention", text: text && read.others.count ? "See them in Attention" : "Open Attention" }),
  ]);
  node.dataset.key = "for-you-rest";
  node.dataset.hash = text;
  return node;
}
