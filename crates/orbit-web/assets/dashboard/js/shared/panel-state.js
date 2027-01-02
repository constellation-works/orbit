import { syncNodes } from "./dialogs-sync.js";
import { el } from "./dom.js";
import { READ_TIMEOUT_MS, boundedFetch, isRequestTimeout } from "./fetch.js";
import { getWorkspaceRevision, onWorkspaceChange } from "./scope.js";
import { formatDateTime } from "./time.js";
import { setErrorMessage, withTraceId, withoutTraceId } from "./trace-id.js";

// Inline text shown in place of a per-workspace panel's body while the aggregate
// view is active, instead of erroring or holding stale content.
export const AGGREGATE_PANEL_PLACEHOLDER = "Select a workspace to view this panel";

export function renderPanelPlaceholder(bodyId) {
  const body = document.getElementById(bodyId);
  if (!body) return;
  panelRequests.delete(bodyId);
  body.setAttribute("aria-busy", "false");
  const note = el("div", { class: "panel-placeholder", text: AGGREGATE_PANEL_PLACEHOLDER });
  note.dataset.key = "aggregate-placeholder";
  note.dataset.hash = "aggregate-placeholder";
  syncNodes(body, [note]);
}

// One state per rendered panel. Revision plus request identity rejects A→B→A
// responses and overlapping refreshes, even when their URLs happen to match.
export const panelRequests = new Map();

// A message area lists its notices newest first: the slot that last took new
// text moves to the top through its flex order, so its live region stays put.
let messageSlotOrder = 0;
export function raiseMessageSlot(node) {
  if (node && node.style) node.style.order = String(-(++messageSlotOrder));
}

/// What a failed read says next, where the page reads again by itself.
export const READ_RETRIES = "Trying again automatically.";

/// A past time: the clock today, the date with it before that.
export function readTime(value) {
  const text = formatDateTime(value);
  const today = formatDateTime(new Date().toISOString());
  return text.slice(0, 10) === today.slice(0, 10) ? text.slice(11) : text;
}

/// Why a read failed, in the words every page uses.
export function readFailureCause(error) {
  if (error?.routeMissing) return "This host's Orbit does not offer this view yet.";
  if (error?.networkFailure) return "Orbit cannot be reached.";
  return `The read failed: ${String(error?.message || error).replace(/[.\s]+$/, "")}.`;
}

/// A failed read, said one way everywhere: why, how old what is on screen is
/// (`readAt`, when something is), and the way out on this page. A route the
/// host lacks cannot be retried, so it names the upgrade.
export function readFailureWords(error, { readAt = 0, next = READ_RETRIES } = {}) {
  const cause = readFailureCause(error);
  if (error?.routeMissing) return `${cause} Upgrade it to see this view.`;
  const age = readAt ? ` Showing what was read at ${readTime(readAt)}.` : "";
  return `${cause}${age} ${error?.remedy || next}`;
}

/// A write that got no answer, said one way everywhere. It may have arrived,
/// so it is neither refused nor failed; `advice` is what to do on this page and
/// `traceId` names the request.
export function writeUnknownWords(advice = "Look before you press again.", traceId = "") {
  const words = ["Orbit could not be reached. It is not known whether this arrived.", advice].filter(Boolean).join(" ");
  return withTraceId(words, traceId);
}

/// On a phone a press's words can land outside the screen: above a scrolled
/// task, or under the bar. Watch for them to be drawn and bring them in; nothing
/// moves when they already show, or above 760px.
export function revealWords(words) {
  if (!words || !window.matchMedia("(max-width: 760px)").matches) return;
  const drawn = new Set();
  const observer = new MutationObserver((changes) => {
    for (const change of changes) {
      for (const node of change.type === "childList" ? change.addedNodes : [change.target]) drawn.add(node);
    }
    requestAnimationFrame(reveal);
  });
  const stop = () => { observer.disconnect(); clearTimeout(expiry); };
  const reveal = () => {
    for (const node of drawn) {
      if (!node.isConnected || !node.textContent.includes(words)) continue;
      // The deepest element that holds the words.
      let target = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
      for (let child = target; child; child = [...target.children].find((inner) => inner.textContent.includes(words))) target = child;
      const box = target.getBoundingClientRect();
      if (!box.height) continue;
      stop();
      const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      if (box.top < 0 || box.bottom > window.innerHeight || !target.contains(hit)) {
        target.scrollIntoView({ block: "center", inline: "nearest" });
      }
      return;
    }
  };
  const expiry = setTimeout(stop, 3000);
  observer.observe(document.body, { childList: true, characterData: true, subtree: true });
}

/// The words of a write that did not go through, brought into view once drawn.
export function revealFailure(error) {
  revealWords(error.unconfirmed ? "It is not known whether this arrived" : withoutTraceId(error.message));
}

/// A failed write as a view shows it: `words` is what the view says of an
/// answer the server gave.
export function writeFailureText(error, words) {
  return error?.unconfirmed ? error.message : words;
}

/// A refused press, with the server's code where it gave one.
export function refusalText(error) {
  const message = error && error.message ? error.message : String(error);
  return writeFailureText(error, error && error.code ? `Refused (${error.code}): ${message}` : `Refused: ${message}`);
}

const reconnectListeners = [];
let awaitingReconnect = false;

/// Called once Orbit answers again after a write got no answer, so a view can
/// read what did arrive. Nothing is sent again.
export function onReconnect(listener) {
  reconnectListeners.push(listener);
}

function awaitReconnect() {
  if (awaitingReconnect) return;
  awaitingReconnect = true;
  const probe = () => boundedFetch("/healthz", { cache: "no-store" }, { timeoutMs: READ_TIMEOUT_MS }).then((response) => {
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    awaitingReconnect = false;
    for (const listener of reconnectListeners) listener();
  }).catch(() => setTimeout(probe, 3000));
  setTimeout(probe, 1000);
}

/// Mark a write whose request got no answer (a `TypeError` or a request
/// deadline abort): it takes the common words, and the views read again once
/// Orbit is back.
export function noteLostWrite(error) {
  if (!(error instanceof TypeError) && !isRequestTimeout(error)) return;
  error.networkFailure = true;
  error.unconfirmed = true;
  setErrorMessage(error, writeUnknownWords());
  awaitReconnect();
}

function writeReadFailure(note, error, options) {
  note.replaceChildren(el("span", { class: "read-failure-words", text: readFailureWords(error, options) }));
  note.dataset.cause = readFailureCause(error);
  sayReadFailuresOnce();
}

/// A failure note for a view that draws its own body.
export function readFailureNote(error, options) {
  const note = el("div", { class: "panel-placeholder action-error" });
  note.dataset.panelStatus = "true";
  note.setAttribute("role", "status");
  writeReadFailure(note, error, options);
  return note;
}

/// The note above `body` for a view outside `requestPanel`; no `error` removes it.
export function setReadFailure(body, error, options) {
  if (!body) return;
  const held = body.previousElementSibling?.dataset?.panelStatus ? body.previousElementSibling : null;
  if (error) {
    if (held) writeReadFailure(held, error, options);
    else body.before(readFailureNote(error, options));
  } else if (held) {
    held.remove();
    sayReadFailuresOnce();
  }
}

// A page says one failed read once: of the notes on screen that give the same
// cause, the first keeps the words. A callout that names a cause with
// `data-cause` (such as Settings's readback callout with Retry) counts as
// stating that cause without being hidden itself. Ask again whenever a note
// goes, and once other notes come on screen.
let sayingOnce = false;
export function sayReadFailuresOnce() {
  if (sayingOnce) return;
  sayingOnce = true;
  queueMicrotask(() => {
    sayingOnce = false;
    const said = new Set();
    for (const note of document.querySelectorAll("[data-panel-status], [data-cause]")) {
      note.classList.remove("said-elsewhere");
      if (!note.dataset.cause || !note.getClientRects().length) continue;
      if (said.has(note.dataset.cause)) {
        if (note.dataset.panelStatus) note.classList.add("said-elsewhere");
      } else {
        said.add(note.dataset.cause);
      }
    }
  });
}
// A panel whose body names a message area (`data-messages`, the Tasks list)
// keeps its status note there, so a load error never moves its rows.
function panelStatusHost(body) {
  const id = body.dataset ? body.dataset.messages : null;
  return (id && document.getElementById(id)) || body;
}

export function panelMessage(bodyId, state) {
  const body = document.getElementById(bodyId);
  if (!body) return;
  // A poll's re-read of a panel that already shows data is quiet: the panel
  // keeps reading as settled, so a tick that changes nothing writes nothing.
  const busy = state.pending && !(state.loaded && state.poll) ? "true" : "false";
  if (body.getAttribute("aria-busy") !== busy) body.setAttribute("aria-busy", busy);
  const host = panelStatusHost(body);
  let note = Array.from(host.children).find(node => node.dataset.panelStatus);
  if (!note) {
    note = el("div", { class: "panel-placeholder" });
    note.dataset.panelStatus = "true";
    note.setAttribute("role", "status");
    note.setAttribute("aria-live", "polite");
    host.insertBefore(note, host.children[0] || null);
  }
  const previousText = note.textContent;
  // Only a cold load and an error need to take up room in the panel. "Updated"
  // and "Refreshing" stay in the live region for assistive tech but are not
  // painted, so a 30s poll never shifts the rows under the reader. A message
  // area (`host !== body`) paints only errors: a refresh, page change or first
  // load writes its loading note to the live region and nothing above the dock.
  const quiet = !state.error && (state.loaded || !state.pending || host !== body);
  note.className = state.error
    ? "panel-placeholder action-error"
    : quiet ? "panel-placeholder quiet" : "panel-placeholder";
  if (state.error) {
    writeReadFailure(note, state.error, { readAt: state.loaded ? state.readAt : 0 });
    // A panel with nothing to show still says why it is empty when another
    // note has the cause (STD-07 R22).
    note.classList.toggle("unread", !state.loaded);
  } else {
    if (note.dataset.cause) {
      delete note.dataset.cause;
      sayReadFailuresOnce();
    }
    if (state.pending) note.textContent = state.loaded ? "Refreshing… showing previous data." : "Loading…";
    else note.textContent = state.settledText || "Updated.";
  }
  if (host !== body && !quiet && note.textContent !== previousText) raiseMessageSlot(note);
  for (const listener of panelStatusListeners) listener(bodyId);
}

// Told after a panel's status changes, for a view that says its failure too.
const panelStatusListeners = new Set();
export function onPanelStatus(listener) {
  panelStatusListeners.add(listener);
}

/// The failure of a panel's last settled read, with the time of what it shows.
export function panelFailure(bodyId) {
  const state = panelRequests.get(bodyId);
  return state?.failure ? { error: state.failure, readAt: state.loaded ? state.readAt : 0 } : null;
}

export function panelCanRender(bodyId) {
  const state = panelRequests.get(bodyId);
  return !state || state.loaded;
}

export function teardownNode(node) {
  if (!node) return;
  if (typeof node.teardown === "function") {
    node.teardown();
  }
  if (typeof node.cleanup === "function") {
    node.cleanup();
  }
  if (typeof node.disconnectOutline === "function") {
    node.disconnectOutline();
  }
  if (node.children) {
    for (const child of node.children) {
      teardownNode(child);
    }
  }
}

export function resetPanel(bodyId, countId) {
  const state = { loaded: false, pending: true, countId };
  panelRequests.set(bodyId, state);
  const body = document.getElementById(bodyId);
  if (body) {
    teardownNode(body);
    body.textContent = "";
  }
  const count = document.getElementById(countId);
  if (count) count.textContent = "—";
  panelMessage(bodyId, state);
  sayReadFailuresOnce();
}

onWorkspaceChange(() => {
  for (const [bodyId, state] of panelRequests) resetPanel(bodyId, state.countId);
});

// Set while the visible tab's poll starts its panel requests (runPanelPoll).
let pollingPanels = false;

/// Start a refresh's panel requests; `poll` marks them as the background tick.
export function runPanelPoll(poll, start) {
  const previous = pollingPanels;
  pollingPanels = Boolean(poll);
  try {
    return start();
  } finally {
    pollingPanels = previous;
  }
}

/// True while a background poll tick starts its panel requests, so a panel can
/// skip a read that a refresh would make but a tick should not repeat.
export function isPanelPoll() {
  return pollingPanels;
}

// `settledNote(payload)`, when given, is the text the panel status note shows
// once this request settles, in place of "Updated."; it must not throw.
export async function requestPanel(bodyId, scope, request, render, countId, settledNote = null) {
  const revision = getWorkspaceRevision();
  const previous = panelRequests.get(bodyId);
  if (!previous || previous.scope !== scope) resetPanel(bodyId, countId);
  const state = { ...panelRequests.get(bodyId), scope, pending: true, error: null, poll: pollingPanels };
  panelRequests.set(bodyId, state);
  panelMessage(bodyId, state);
  const current = () => revision === getWorkspaceRevision() && panelRequests.get(bodyId) === state;
  try {
    const payload = await request();
    if (!current()) return;
    const { loaded } = state;
    state.loaded = true;
    state.pending = false;
    state.settledText = settledNote ? settledNote(payload) : null;
    // Kept through a re-read in flight; only an answer clears it.
    delete state.failure;
    try {
      render(payload);
    } catch (error) {
      // Set before the render for its local redraws; a throw loads nothing.
      state.loaded = loaded;
      throw error;
    }
    state.readAt = Date.now();
  } catch (error) {
    if (!current()) return;
    state.error = error;
    state.failure = error;
    throw error;
  } finally {
    if (current()) {
      state.pending = false;
      panelMessage(bodyId, state);
    }
  }
}

/// For a render that kept nothing from the panel's earlier read, so that a
/// failure does not name that read's time.
export function forgetPanelReadTime(bodyId) {
  const state = panelRequests.get(bodyId);
  if (state) state.readAt = 0;
}

// Update a retained panel's settled status without hiding pending/error notices.
export function updatePanelSettledNote(bodyId, text) {
  const state = panelRequests.get(bodyId);
  if (!state || !state.loaded || state.settledText === text) return;
  state.settledText = text;
  panelMessage(bodyId, state);
}
