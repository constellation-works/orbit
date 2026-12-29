import { el, escCloseButton, syncRovingRows } from "./dom.js";
import {
  panelMessage,
  panelRequests,
  sayReadFailuresOnce,
  teardownNode,
} from "./panel-state.js";
import { clockZone } from "./time.js";

let modalDialogSequence = 0;

// Wrap keyboard focus inside an open dialog, including from a focused status line.
export function trapDialogFocus(dialog, event) {
  if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) return;
  const controls = [...dialog.querySelectorAll('a[href], button, input, select, textarea, [tabindex]')]
    .filter(node => node.tabIndex >= 0 && !node.matches(":disabled") && !node.closest('[hidden]') && node.getClientRects().length);
  if (!controls.length) return;
  const active = document.activeElement;
  const atStart = active === controls[0] || !controls.some(node => node.compareDocumentPosition(active) & Node.DOCUMENT_POSITION_FOLLOWING);
  if (event.shiftKey ? !atStart : active !== controls[controls.length - 1]) return;
  event.preventDefault();
  (event.shiftKey ? controls[controls.length - 1] : controls[0]).focus();
}

// The builder receives a settle function and returns body, actions and initialFocus.
export function openModalDialog({ title, className = "", label = "Cancel (Esc)", fallback = () => null, build }) {
  if (typeof document === "undefined" || typeof document.createElement !== "function") return Promise.resolve(fallback());
  const dialog = document.createElement("dialog");
  if (!dialog || typeof dialog.showModal !== "function") return Promise.resolve(fallback());
  return new Promise(resolve => {
    const id = `modal-heading-${++modalDialogSequence}`;
    const previous = document.activeElement;
    let settled = false;
    const onEscape = event => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      settle(null);
    };
    const settle = value => {
      if (settled) return;
      settled = true;
      document.removeEventListener("keydown", onEscape, true);
      if (dialog.open) dialog.close();
      dialog.remove();
      if (previous && typeof previous.focus === "function") previous.focus();
      resolve(value);
    };
    const { body, actions, initialFocus } = build(settle);
    const heading = el("h3", { id }, [title].flat());
    dialog.className = `${className} dialog-surface`.trim();
    dialog.setAttribute("aria-labelledby", id);
    if (body) {
      body.id = `modal-body-${modalDialogSequence}`;
      dialog.setAttribute("aria-describedby", body.id);
    }
    dialog.append(el("header", { class: "dialog-header" }, [heading, escCloseButton(label, { onClick: () => settle(null) })]));
    if (body) dialog.append(body);
    if (actions) dialog.append(actions);
    dialog.addEventListener("cancel", event => { event.preventDefault(); settle(null); });
    dialog.addEventListener("close", () => settle(null));
    dialog.addEventListener("keydown", event => trapDialogFocus(dialog, event));
    dialog.addEventListener("click", event => { if (event.target === dialog) settle(null); });
    document.addEventListener("keydown", onEscape, true);
    document.body.appendChild(dialog);
    dialog.showModal();
    initialFocus?.focus();
  });
}

export function confirmForceOverride({ heading, guard, effect }) {
  const fallback = () => typeof window.confirm === "function" ? window.confirm(`${heading}\n\n${guard}\n\n${effect}`) : false;
  return openModalDialog({ title: heading, className: "force-override-dialog", fallback, build: settle => {
    const body = el("div", { class: "dialog-body" }, [el("p", { text: guard }), el("p", { text: effect })]);
    const force = el("button", { class: "action force", text: "Force", type: "button" });
    const cancel = el("button", { class: "action cancel", text: "Cancel", type: "button" });
    force.addEventListener("click", () => settle(true));
    cancel.addEventListener("click", () => settle(false));
    return { body, actions: el("div", { class: "force-override-actions dialog-actions" }, [force, cancel]), initialFocus: cancel };
  } }).then(Boolean);
}

// A control keeps its first class through state changes (`config-chip` gains
// and loses `on`), so that is what identifies it across a rebuild.
const firstClass = (node) => String(node.className || "").split(/\s+/)[0];
const isFocusable = (node) => !!node && typeof node.focus === "function" && node.tabIndex >= 0;

function findKeyed(root, key) {
  for (const child of root.children || []) {
    if (child.dataset && child.dataset.key === key) return child;
    const found = findKeyed(child, key);
    if (found) return found;
  }
  return null;
}

/// A panel refresh or an expand rebuilds nodes rather than mutating them, and a
/// browser drops focus to <body> when the focused node is removed, so a keyboard
/// user loses their place on every Enter. Call this before the rebuild and the
/// function it returns afterwards: it hands focus to the rebuilt counterpart.
///
/// The counterpart is found by the nearest ancestor carrying `data-key` (a
/// stable identity) plus the child-index path below it; a control deeper than
/// the keyed node must also match in tag and leading class, otherwise focus goes to the
/// keyed node itself when that is focusable. Nothing happens when focus was
/// outside `container`, still sits in it, or the user has since moved on.
export function captureFocus(container) {
  const active = document.activeElement;
  if (!container || !active || active === container || !container.contains(active)) return () => {};
  const chain = [];
  for (let node = active; node && node !== container; node = node.parentNode) chain.unshift(node);
  let ownerAt = -1;
  chain.forEach((node, index) => {
    if (node.dataset && node.dataset.key) ownerAt = index;
  });
  const key = ownerAt >= 0 ? chain[ownerAt].dataset.key : null;
  const path = [];
  for (let index = ownerAt + 1; index < chain.length; index++) {
    path.push(Array.prototype.indexOf.call(chain[index].parentNode.children, chain[index]));
  }
  const remembered = {
    tagName: active.tagName,
    kind: firstClass(active),
    selection: typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd] : null,
  };
  return () => {
    if (container.contains(active)) return;
    const now = document.activeElement;
    if (now && now !== active && now !== document.body) return;
    const owner = key === null ? container : findKeyed(container, key);
    if (!owner) return;
    let leaf = owner;
    for (const index of path) {
      const next = leaf.children[index];
      if (!next) break;
      leaf = next;
    }
    const exact = leaf !== owner && leaf.tagName === remembered.tagName && firstClass(leaf) === remembered.kind;
    const target = exact ? leaf : owner;
    if (!isFocusable(target)) return;
    try {
      target.focus({ preventScroll: true });
      if (exact && remembered.selection && typeof target.setSelectionRange === "function") {
        target.setSelectionRange(...remembered.selection);
      }
    } catch (_) {
      // A control that cannot take focus or a selection just keeps the default.
    }
  };
}

export function syncNodes(container, newNodesArr) {
  const restoreFocus = captureFocus(container);
  const state = panelRequests.get(container.id);
  if (state) {
    panelMessage(container.id, state);
    const note = Array.from(container.children).find(node => node.dataset.panelStatus);
    if (note) newNodesArr = [note, ...newNodesArr];
  }
  const oldNodes = Array.from(container.children);
  const oldMap = new Map();
  for (const node of oldNodes) {
    if (node.dataset.key) oldMap.set(node.dataset.key, node);
  }

  const tornDown = new Set();
  const teardownOnce = (node) => {
    if (!node || tornDown.has(node)) return;
    tornDown.add(node);
    teardownNode(node);
  };

  const placed = newNodesArr.map((newNode) => {
    const key = newNode.dataset.key;
    let nodeToPlace = newNode;

    if (key && oldMap.has(key)) {
      const oldNode = oldMap.get(key);
      if (oldNode.dataset.hash === newNode.dataset.hash) {
        if (readsOnThisClock(oldNode, newNode)) nodeToPlace = oldNode;
      } else {
        nodeToPlace.classList.add("data-changed");
      }
    } else if (key) {
      nodeToPlace.classList.add("data-new");
    }

    if (newNode !== nodeToPlace) {
      teardownOnce(newNode);
    }
    if (key && nodeToPlace.dataset.clockZone !== clockZone) nodeToPlace.dataset.clockZone = clockZone;
    return nodeToPlace;
  });

  // Nodes leaving the list, a replaced row's old node among them, go first.
  // Placing then moves only nodes whose order changed, so one changed row is
  // one swap in place rather than a shift of every sibling after it.
  const kept = new Set(placed);
  for (const node of oldNodes) {
    if (!kept.has(node)) {
      container.removeChild(node);
      teardownOnce(node);
      if (node.dataset?.panelStatus) sayReadFailuresOnce();
    }
  }

  placed.forEach((node, i) => {
    const current = container.children[i];
    if (current === node) return;
    if (current) container.insertBefore(node, current);
    else container.appendChild(node);
  });

  if (state) panelMessage(container.id, state);
  syncRovingRows(container);
  restoreFocus();
}

// A row hash covers the data, not the clock it is read on, so a UTC/Local
// switch leaves it alone. A node placed before the switch is kept only while
// it reads the same as its rebuild: one showing a time gives way, one without
// keeps its input and state.
function readsOnThisClock(oldNode, newNode) {
  const placed = oldNode.dataset.clockZone;
  if (!placed || placed === clockZone || oldNode === newNode) return true;
  return clockReading(oldNode) === clockReading(newNode);
}

function clockReading(node) {
  if (typeof node.querySelectorAll !== "function") return null;
  // aria-description can carry a time too (audit event and incident rows), so
  // it reads like a title: a zone switch rebuilds a row whose time changed.
  const described = Array.from(node.querySelectorAll("[title], [aria-description]"), (item) => [item.getAttribute("title"), item.getAttribute("aria-description")]);
  return JSON.stringify([node.textContent, node.getAttribute("title"), node.getAttribute("aria-description"), described]);
}

// One entry per admission a follower's settle-only pass carried (`orbit run
// cancel` / `orbit run auto --stop`). Each outcome maps to a plain-language
// clause; `attention` outcomes are the ones an operator has to act on or wait
// out, so the summary never reports them as plain success.
const SETTLEMENT_CLAUSES = [
  { outcomes: ["settled"], text: (n) => `${n} ${n === 1 ? "settlement" : "settlements"} delivered` },
  { outcomes: ["closed_obsolete"], text: (n) => `${n} closed locally (the owner had already ended ${n === 1 ? "its claim" : "their claims"} — check the ${n === 1 ? "task's" : "tasks'"} status on the owner)` },
  { outcomes: ["leaf_running"], text: (n) => `${n} still running (${n === 1 ? "settles" : "settle"} on ${n === 1 ? "its" : "their"} own when finished)` },
  { outcomes: ["awaiting_drain"], text: (n) => `${n} waiting for a live drain to carry ${n === 1 ? "it" : "them"}` },
  { outcomes: ["idle", "refused", "unanswered_request"], text: (n) => `${n} with nothing held on the owner` },
  { outcomes: ["owner_unreachable"], attention: true, text: (n) => `${n} waiting for the owner (unreachable) — run Stop again once it is reachable` },
  { outcomes: ["pending_delivery", "pending"], attention: true, text: (n) => `${n} recorded but not delivered — run Stop again once the owner is reachable` },
  { outcomes: ["no_owner_route"], attention: true, text: (n) => `${n} without a route to the owner — check the workspace's owner connection` },
  { outcomes: ["launch_uncertain"], attention: true, text: (n) => `${n} launch uncertain — the leaf may still be running; recover the claim on the owner's dashboard and do not start another attempt` },
];
const SETTLEMENT_TASKS_SHOWN = 3;

/// Summarize a `pull_settlements` list as `{ text, attention }`. `text` is ""
/// when nothing was carried. `attention` is true when any outcome still needs
/// the operator (or the owner) before the work is delivered.
export function describePullSettlements(entries) {
  const list = Array.isArray(entries) ? entries.filter((entry) => entry && typeof entry === "object") : [];
  if (list.length === 0) return { text: "", attention: false };
  const known = new Set(SETTLEMENT_CLAUSES.flatMap((clause) => clause.outcomes));
  const clauses = SETTLEMENT_CLAUSES.map((clause) => ({ clause, entries: list.filter((entry) => clause.outcomes.includes(entry.outcome)) }));
  const unrecognized = list.filter((entry) => !known.has(entry.outcome));
  const parts = [];
  let attention = false;
  for (const { clause, entries: matched } of clauses) {
    if (matched.length === 0) continue;
    let part = clause.text(matched.length);
    if (clause.attention) {
      attention = true;
      const tasks = [...new Set(matched.map((entry) => entry.task_id).filter(Boolean))];
      if (tasks.length > 0) {
        const shown = tasks.slice(0, SETTLEMENT_TASKS_SHOWN).join(", ");
        part += ` [${shown}${tasks.length > SETTLEMENT_TASKS_SHOWN ? `, +${tasks.length - SETTLEMENT_TASKS_SHOWN} more` : ""}]`;
      }
    }
    parts.push(part);
  }
  if (unrecognized.length > 0) {
    attention = true;
    parts.push(`${unrecognized.length} in an unrecognized state — run "orbit run auto --stop" in the workspace for details`);
  }
  return { text: parts.join(" · "), attention };
}

// A URL from a manifest, task record, or API payload is assigned straight to
// an anchor, so only the two schemes a hyperlink may carry are drawn; anything
// else (`javascript:`, `data:`) is rendered as text by the caller.
export function isHttpUrl(url) {
  const scheme = String(url || "").trimStart().toLowerCase();
  return scheme.startsWith("http://") || scheme.startsWith("https://");
}

/// Cuts `text` to `max` characters and ends a cut string with an ellipsis.
/// A missing value is empty.
export function truncate(text, max) {
  if (text == null) return "";
  if (text.length <= max) return text;
  return text.slice(0, max) + "\u2026";
}

/// A count for a narrow badge: plain below 10,000, then thousands to one
/// decimal (`12.3k`). A missing value is `-`.
export function formatBigInt(n) {
  if (n == null) return "-";
  if (n >= 10000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}
