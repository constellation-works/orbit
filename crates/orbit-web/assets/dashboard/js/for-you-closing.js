// For you closes with one line each: the drain, the open incidents, and the open
// items that are not the operator's. Each leads to its page. The drain's words
// are the drain page's own; the two counts come from For you's reads. No line
// claims anything over a read that failed.

import { el, isAggregateView, isCurrentHostToken, workspaceDisplayName } from './common.js';
import { acknowledgedOf, degradedEntries, unansweredHosts } from './attention.js';
import { bindItemNavLink } from './attention-actions.js';
import { drainRead } from './operations-drain.js';
import { drainSentence, drainUnansweredWords, refreshDrainSentenceFacts } from './operations-drain-phone.js';
import { selectedWorkspace } from './operations-shared.js';
import { isSmallViewport } from './task-shared.js';

function closingLine(key, text, page, hash, item = null) {
  const link = el("a", { class: "for-you-rest", href: hash }, [
    el("span", { text }),
    el("span", { class: "for-you-rest-target", text: page }),
  ]);
  // One incident is shown on the page of the workspace that holds it.
  if (item) bindItemNavLink(link, hash, item);
  link.dataset.key = key;
  link.dataset.hash = JSON.stringify([text, page, link.getAttribute("href")]);
  return link;
}

// The drain the Drain page shows: the selected workspace's, or the one its card
// was pointed at. The line names its workspace and host where the header does not.
// On a phone a line says nothing that already stands above it: why a read
// failed, and the title of the incident the banner shows.
function drainNode(read, repaint) {
  const { payload, scope, failure, host } = drainRead();
  let text = "Reading the drain…";
  let workspaceId = selectedWorkspace()?.id;
  if (failure) {
    const saidAbove = isSmallViewport() && Boolean(read.failure);
    text = drainUnansweredWords(failure.error, failure.hostName, failure.workspaceId, { saidAbove });
    workspaceId = failure.workspaceId || workspaceId;
  } else if (payload && !scope && isAggregateView() && !payload.host_unreachable) {
    text = "Which drain to show is not known.";
  } else if (payload) {
    text = drainSentence(payload, scope).text;
    workspaceId = scope?.workspace?.id || workspaceId;
    // For you is painted while other pages show too; only on screen does it read.
    if (document.getElementById("for-you-body")?.offsetParent) refreshDrainSentenceFacts(payload, scope, repaint);
  }
  const workspace = workspaceId && isAggregateView() ? workspaceDisplayName(workspaceId) : "";
  const where = [workspace, host && !isCurrentHostToken(host) ? host : ""].filter(Boolean).join(" on ");
  return closingLine("for-you-drain", where ? `${where}: ${text}` : text, "Drain", "#tasks?dock=drain");
}

// Whether one read covers every host, workspace and source `hides` names. A cut
// list leaves the others uncounted only on a host that ignores `awaits`.
function bodyCovers(body, hides) {
  return Boolean(body)
    && (Boolean(body.others) || !body.counts?.truncated)
    && !acknowledgedOf(body).length
    && !unansweredHosts(body).length
    && !degradedEntries(body).some(hides);
}

// Whether one read has complete open-incident notice evidence.
export function bodyCoversIncidents(body) {
  return bodyCovers(body, mayHideIncident);
}

// Whether the reads cover all that a line counts: every host and workspace
// answered whole, and no source `hides` names was left out.
function covers(read, hides, bodies = read.bodies) {
  if (read.pending || read.lost) return false;
  return bodies.every((body) => bodyCovers(body, hides));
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

function incidentNode(read) {
  const line = (text, item = null) => closingLine("for-you-incidents", text, "Notices", "#notices", item);
  if (read.failure) return line("Open incidents not read.");
  if (!read.known) return line("Reading open incidents…");
  const found = [...new Map(read.others.incidents.map((item) => [item.refs?.notice_id || item.id, item])).values()];
  const whole = covers(read, mayHideIncident);
  // "Not all read" is for reads that have ended.
  if (!found.length && !whole) return line(read.pending ? "Reading open incidents…" : "Open incidents not all read.");
  if (!found.length) return line("No open incident.");
  const count = found.length === 1 ? "1 open incident" : `${found.length} open incidents`;
  const title = found.length === 1 ? String(found[0].reason || "").trim() : "";
  const banner = document.querySelector("#notice-banner:not([hidden]) .notice-incident .notice-banner-title");
  const named = title && !(isSmallViewport() && banner?.textContent.trim() === title);
  const words = `${whole ? count : `At least ${count}`}${named ? `: ${title}` : "."}`;
  return line(words, found.length === 1 ? found[0] : null);
}

// What is open and needs nothing from the operator. Incidents have their own
// line, and host warnings that need nobody are on Health only.
function othersNode(read) {
  const line = (text) => closingLine("for-you-rest", text, "Attention", "#attention");
  if (read.failure) return line("What agents hold was not read.");
  if (!read.known) return line("Reading what agents hold…");
  const { count, body } = read.others;
  const whole = covers(read, mayHideOtherItem, body ? [body] : read.bodies);
  if (!count && !whole) return line(read.pending ? "Reading what agents hold…" : "What agents hold was not all read.");
  if (!count) return line("Nothing else is with agents or on hold.");
  const items = count === 1 ? "1 open item is" : `${count} open items are`;
  return line(`${whole ? items : `At least ${items}`} with agents or on hold.`);
}

/// The three closing lines, as one block. `repaint` draws the page again when a
/// later read lands.
export function closingNode(read, repaint) {
  const lines = [drainNode(read, repaint), incidentNode(read), othersNode(read)];
  const block = el("nav", { class: "for-you-closing", "aria-label": "How the rest is doing" }, lines);
  block.dataset.key = "for-you-closing";
  block.dataset.hash = JSON.stringify(lines.map((line) => line.dataset.hash));
  return block;
}
