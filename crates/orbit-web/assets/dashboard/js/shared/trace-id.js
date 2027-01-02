import { copyWithFeedback, el } from "./dom.js";

// One ID for each request that can change something. The server writes it to
// its log and audit record, so what this page shows leads to both, also when
// no answer came.
export const TRACE_ID_HEADER = "x-orbit-trace-id";

const TRACE_ID = "tr_[0-9a-f]{24}";
const ONE_ID = new RegExp(`^${TRACE_ID}$`);
const NOTE = new RegExp(`\\s*\\(trace ID (${TRACE_ID})\\)`);
const NOTE_START = "(trace ID tr_";

/// `tr_` and 24 lowercase hex digits, from 96 random bits.
export function newTraceId() {
  const bytes = crypto.getRandomValues(new Uint8Array(12));
  return `tr_${Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

/// `words` with the ID of the request they are about. Every view draws a
/// failed write as text, so the ID travels in the text and is drawn small with
/// its Copy button wherever that text lands.
export function withTraceId(words, traceId) {
  if (!ONE_ID.test(traceId || "")) return words;
  drawTraceIds();
  return `${words} (trace ID ${traceId})`;
}

export function withoutTraceId(words) {
  return String(words).replace(NOTE, "");
}

/// Name the request on the error a view shows: the ID the server answered
/// with, or the one this page sent.
export function noteTraceId(error, sent) {
  const answered = error.body?.trace_id;
  error.traceId = ONE_ID.test(answered || "") ? answered : sent;
  setErrorMessage(error, withTraceId(error.message, error.traceId));
}

/// An aborted request's error has a read-only message, so define it instead.
export function setErrorMessage(error, message) {
  Object.defineProperty(error, "message", { value: message, configurable: true, writable: true });
}

// Starts with the first failed write, so an ordinary page watches nothing.
let drawing = false;
function drawTraceIds() {
  if (drawing) return;
  drawing = true;
  new MutationObserver((changes) => {
    for (const change of changes) {
      if (change.type === "characterData") drawIn(change.target);
      else for (const node of change.addedNodes) drawIn(node);
    }
  }).observe(document.body, { childList: true, characterData: true, subtree: true });
}

function drawIn(root) {
  if (!root.isConnected || !root.textContent.includes(NOTE_START)) return;
  const texts = [];
  if (root.nodeType === Node.TEXT_NODE) texts.push(root);
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  while (walker.nextNode()) texts.push(walker.currentNode);
  for (const text of texts) {
    const line = text.parentElement;
    // A control cannot hold another one: there the ID stays plain text.
    if (!line || line.closest("button, a, option, textarea, title")) continue;
    for (let found = NOTE.exec(text.data); found; found = NOTE.exec(text.data)) {
      text.data = text.data.replace(NOTE, "");
      line.append(traceNote(found[1]));
    }
  }
}

function traceNote(traceId) {
  const copy = el("button", {
    class: "trace-copy", type: "button", text: "Copy", "aria-label": `Copy trace ID ${traceId}`, "aria-live": "polite",
  });
  copy.addEventListener("click", (event) => {
    event.stopPropagation();
    copyWithFeedback(copy, traceId);
  });
  return el("span", { class: "trace-note" }, ["Trace ID ", el("code", { text: traceId }), copy]);
}
