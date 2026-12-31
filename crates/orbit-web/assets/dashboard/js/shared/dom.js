export function el(tag, opts = {}, children = []) {
  const node = document.createElement(tag);
  if (opts.id) node.id = opts.id;
  if (opts.class) node.className = opts.class;
  if (opts.text != null) node.textContent = opts.text;
  // STD-07 R41: a button shows no native tooltip. A title given for one
  // becomes its accessible description instead, unless it only repeats the
  // button's label or accessible name.
  if (opts.title != null) {
    if (tag === "button") {
      if (opts["aria-description"] == null && opts.title !== opts.text && opts.title !== opts["aria-label"]) {
        node.setAttribute("aria-description", String(opts.title));
      }
    } else {
      node.title = opts.title;
    }
  }
  if (opts.style) Object.assign(node.style, opts.style);
  for (const [name, value] of Object.entries(opts)) {
    if (
      value != null &&
      name !== "id" &&
      name !== "class" &&
      name !== "text" &&
      name !== "title" &&
      name !== "style"
    ) {
      node.setAttribute(name, String(value));
    }
  }
  // `append` inserts a string child as a text node, never as markup.
  for (const child of children) {
    if (child != null) node.append(child);
  }
  return node;
}

// STD-07 R44: a dialog, panel, drawer, popover or floating bar that Esc closes
// labels that control "esc". The visible word stays lowercase. `name` is the
// accessible name and says what the control closes, for example
// "Close task details (Esc)". There is no title and no hover bubble (R41).
// Width follows the word (R42); the stylesheet matches the height of the
// header buttons beside it.
export function labelEscClose(button, name, { description = null } = {}) {
  button.type = "button";
  button.textContent = "esc";
  button.classList.add("esc-close");
  button.setAttribute("aria-label", name);
  button.removeAttribute("title");
  if (description) button.setAttribute("aria-description", description);
  else button.removeAttribute("aria-description");
  return button;
}

export function escCloseButton(name, { className = "", description = null, onClick = null } = {}) {
  const button = el("button", {
    type: "button",
    class: className ? `esc-close ${className}` : "esc-close",
  });
  labelEscClose(button, name, { description });
  if (onClick) button.addEventListener("click", onClick);
  return button;
}

// STD-07 R41: a count badge inside a tab button carries its detail in the
// button's accessible description, never in a native tooltip on the badge.
// Several badges in one button join their details.
export function setBadgeDescription(node, text) {
  if (!node) return;
  node.removeAttribute("title");
  if (text) node.dataset.badgeDescription = text;
  else delete node.dataset.badgeDescription;
  const host = node.closest ? node.closest("button, a") : null;
  if (!host) return;
  const parts = [...host.querySelectorAll("[data-badge-description]")]
    .map((badge) => badge.dataset.badgeDescription).filter(Boolean);
  if (parts.length) host.setAttribute("aria-description", parts.join(" · "));
  else host.removeAttribute("aria-description");
}

// Keep the compact reading ready for the phone bar and the full wording in the
// accessible name and on the labelled rail. Drain also reveals the full
// wording in the phone bar whenever its slot has room.
export function setRailCountText(node, full, compact) {
  node.replaceChildren(
    el("span", { class: "rail-count-full", text: full }),
    el("span", { class: "rail-count-compact", text: compact, "aria-hidden": "true" }),
  );
}

// A focusable "i" that shows an explanation on hover or keyboard focus, so a
// fact reads as a short value and its caveat is one gesture away. The text
// stays in the DOM (visually hidden until shown), so a screen reader reads it
// in place. The bubble spans the value column of the nearest positioned row;
// a row sets `--hint-left` to its label width. `id` names the text, so a
// control can point aria-describedby at it. `label` grants an explicit
// accessible name (`role="note"` + `aria-label`) linked to `id` when set.
export function infoHint(text, { id = null, label = null } = {}) {
  const note = el("span", { class: "info-hint-text", text });
  if (id) note.id = id;
  const attrs = { class: "info-hint" };
  if (label) {
    attrs.role = "note";
    attrs["aria-label"] = label;
    if (id) attrs["aria-describedby"] = id;
  }
  const hint = el("span", attrs, [note]);
  hint.tabIndex = 0;
  return hint;
}

// An infoHint whose bubble is fixed to the viewport, so no scroll box clips it:
// a 44px target that also opens on tap, even in a browser that does not focus
// a tapped span, and closes on Escape. Lines in `text` stay separate lines.
// The bubble flips above the icon when it would run off the bottom. The
// stylesheet shows it on hover and focus; this only says where it goes. A
// supplied trigger keeps its own appearance and link navigation, if any.
// preserveAction leaves button activation and dialog Escape handling untouched.
let pinnedHintFollowsScroll = false;

function placePinnedInfoHint(hint) {
  if (!pinnedHintFollowsScroll) {
    pinnedHintFollowsScroll = true;
    document.addEventListener("scroll", () => {
      const open = document.querySelector(".info-hint-pinned:hover, .info-hint-pinned:focus-within");
      if (open) placePinnedInfoHint(open);
    }, { capture: true, passive: true });
  }
  const bubble = hint.querySelector(".info-hint-text");
  if (!bubble) return;
  const gutter = 12;
  const width = Math.min(320, window.innerWidth - gutter * 2);
  const icon = hint.getBoundingClientRect();
  hint.style.setProperty("--hint-tip-width", `${width}px`);
  const bubbleWidth = bubble.getBoundingClientRect().width;
  const left = Math.max(gutter, Math.min(icon.left + icon.width / 2 - bubbleWidth / 2, window.innerWidth - bubbleWidth - gutter));
  hint.style.setProperty("--hint-tip-left", `${left}px`);
  const height = bubble.getBoundingClientRect().height;
  // Center the 14px circle inside the target height and keep a 5px gap.
  const inset = hint.classList.contains("info-hint") ? (icon.height - 14) / 2 - 5 : -4;
  const below = icon.bottom - inset;
  const top = below + height + gutter > window.innerHeight ? Math.max(gutter, icon.top + inset - height) : below;
  hint.style.setProperty("--hint-tip-top", `${top}px`);
}

const COVERAGE_REASONS = {
  no_tool_name: "with no tool name",
  diagnostic_surface: "from failure-only diagnostic surfaces",
  denied: "denied",
  not_callable: "from tools with no callable calls",
  no_unexpected_failure: "from tools with no unexpected failure",
  no_success: "from tools with no successful call",
  below_minimum_calls: "from tools with under 5 comparable calls",
  other_outcome: "denied or failed as expected",
  not_scanned: "not read by the capped incident scan",
  tool_not_scanned: "from tools with failed or denied events the capped incident scan did not read",
  no_path: "naming no path",
  no_run: "without a run",
  large_footprint: "over the file cap",
  single_path: "naming one path",
  no_recorded_landing: "with no recorded landing",
  bulk_change: "over the file cap",
  path_not_changed: "that did not change this file",
  changed_alone: "that changed only this file",
  row_limit: "past the row limit",
  below_support: "below minimum support",
  nothing_to_rank: "with nothing to rank",
  no_failure: "with no failure or denial",
};

function coverageReasons(counts) {
  return Object.entries(counts || {})
    .filter(([, value]) => Number(value) > 0)
    .map(([reason, value]) => `${Number(value).toLocaleString("en-US")} ${COVERAGE_REASONS[reason] || reason.replaceAll("_", " ")}`)
    .join(", ");
}

// What a grouped figure covers, from the API's coverage record: the records
// counted of the population, the ones left out by reason, the groups not
// listed, and whether groups share records. Empty without a coverage record.
export function figureCoverageText(coverage, groupNoun = "groups") {
  if (!coverage || coverage.population == null) return "";
  const number = (value) => (Number(value) || 0).toLocaleString("en-US");
  const unit = String(coverage.unit || "record").replaceAll("_", " ");
  const parts = [`Covers ${number(coverage.counted)} of ${number(coverage.population)} ${unit}s.`];
  const excluded = coverageReasons(coverage.excluded);
  if (excluded) parts.push(`Left out: ${excluded}.`);
  const omitted = coverageReasons(coverage.groups_omitted);
  if (omitted) parts.push(`${number(coverage.groups)} ${groupNoun} found; not listed: ${omitted}.`);
  if (coverage.groups_overlap) parts.push(`One ${unit} can count under several ${groupNoun}, so they do not add up to a total.`);
  return parts.join(" ");
}

// Groups that qualify for a ranking but fall past its row limit.
export function groupsPastLimit(coverage) {
  return Number(coverage?.groups_omitted?.row_limit) || 0;
}

export function pinnedInfoHint(text, { trigger = null, preserveAction = false, id = null, label = null } = {}) {
  // STD-07 R41: a button trigger gets no bubble; the text is its accessible
  // description. Non-button triggers (links, truncated labels) keep theirs.
  if (trigger && (trigger.tagName === "BUTTON" || trigger.getAttribute?.("role") === "button")) {
    if (text && !trigger.getAttribute("aria-description")) trigger.setAttribute("aria-description", text);
    return trigger;
  }
  const hint = trigger || infoHint(text, { id, label });
  if (trigger) hint.appendChild(el("span", { class: "info-hint-text", text }));
  hint.classList.add("pinned-hint-trigger");
  hint.classList.add("info-hint-pinned");
  const place = () => placePinnedInfoHint(hint);
  hint.addEventListener("mouseenter", place);
  hint.addEventListener("focus", place);
  hint.addEventListener("pinned-hint-refresh", place);
  if (!preserveAction) hint.addEventListener("click", (event) => {
    if (event.target.closest(".info-hint-text")) {
      event.stopPropagation();
      return;
    }
    if (hint.tagName !== "A") event.preventDefault();
    event.stopPropagation();
    hint.focus();
    place();
  });
  if (!preserveAction) hint.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      document.activeElement?.blur();
    }
  });
  return hint;
}

// ORB-11658: expanding a row is the dashboard's primary interaction, so it has
// to be operable without a mouse. For a row that holds no controls of its own,
// the row itself carries the button semantics — wrapping the cells in a real
// <button> would break the CSS grid every row type lays out in — so this is the
// one place that grants the tab stop, the ARIA role and state, and the
// Enter/Space binding, and it binds `click` from the same handler so pointer
// and keyboard can never drift apart. A row that holds selects or buttons uses
// `makeRowDisclosure` instead: a button cannot contain other controls.
//
// `expanded` is omitted for rows that navigate instead of disclosing; those get
// button semantics with no expansion state. `controls` names the detail node
// when the row renders one with a stable id. `description` sets
// `aria-description` when the row's label does not state its full effect.
export function makeToggleRow(node, { expanded, onToggle, controls, description } = {}) {
  node.tabIndex = 0;
  node.setAttribute("role", "button");
  if (expanded != null) node.setAttribute("aria-expanded", String(!!expanded));
  if (controls) node.setAttribute("aria-controls", controls);
  if (description) node.setAttribute("aria-description", description);
  node.addEventListener("click", onToggle);
  node.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    // Key events target whatever holds focus. A nested select or button is its
    // own tab stop and owns its keys; only the row's own activation belongs to
    // the row, so a bubbled key press must not toggle it.
    if (event.target !== node) return;
    event.preventDefault();
    onToggle(event);
  });
  return node;
}

// ORB-14495: a row that holds controls (copy-id, selects, actions) cannot itself
// be a button — a screen reader announces one button whose children are
// controls. One cell becomes the real <button> that discloses or opens the row;
// the row stays a plain pointer target so a click anywhere outside its controls
// still toggles. The button's own Enter/Space click bubbles to that same
// listener, so pointer and keyboard share one handler. Nested controls stop
// their clicks from reaching the row themselves.
//
// `expanded`, `controls` and `current` map to aria-expanded, aria-controls and
// aria-current; each is omitted when null.
export function makeDisclosure(host, button, { expanded, controls, current, onToggle } = {}) {
  button.type = "button";
  button.classList.add("disclosure");
  if (expanded != null) button.setAttribute("aria-expanded", String(!!expanded));
  if (controls) button.setAttribute("aria-controls", controls);
  if (current) button.setAttribute("aria-current", "true");
  host.addEventListener("click", onToggle);
  return host;
}

/// `makeDisclosure` for a row in a list that `enableRovingRows` manages: the row
/// and its button are marked so the list can move focus between rows.
export function makeRowDisclosure(row, button, opts = {}) {
  row.dataset.rovingRow = "";
  button.dataset.rowFocus = "";
  return makeDisclosure(row, button, opts);
}

// ORB-14495: a list of rows is one Tab stop. Only the current row's controls
// (its disclosure button first among them, then its selects and actions) are
// in the tab order; Up/Down/Home/End move between rows' disclosure buttons.
// The current row is the one that last held focus, remembered by its keyed
// identity so it survives the rebuild a refresh does, which is also what lets
// `captureFocus` hand focus back to a rebuilt disclosure.
const ROW_CONTROLS = "button, select, input, textarea, a[href]";
const rovingLists = new WeakMap();

function rowIdentity(row) {
  for (let node = row; node; node = node.parentNode) {
    if (node.dataset && node.dataset.key) return node.dataset.key;
  }
  return null;
}

export function syncRovingRows(container) {
  const state = rovingLists.get(container);
  if (!state || typeof container.querySelectorAll !== "function") return;
  const rows = Array.from(container.querySelectorAll("[data-roving-row]"));
  const current = rows.find((row) => state.key !== null && rowIdentity(row) === state.key) || rows[0];
  for (const row of rows) {
    const tabIndex = row === current ? 0 : -1;
    for (const control of row.querySelectorAll(ROW_CONTROLS)) {
      if (control.tabIndex !== tabIndex) control.tabIndex = tabIndex;
    }
  }
}

//
// `letterKeys` adds j/k as Down/Up; `onMove(button)` runs after a key moved
// focus to another row's button. Options apply from the first registration.
export function enableRovingRows(container, { letterKeys = false, onMove = null } = {}) {
  if (!container || rovingLists.has(container)) return;
  rovingLists.set(container, { key: null });
  container.addEventListener("focusin", (event) => {
    const row = event.target && event.target.closest ? event.target.closest("[data-roving-row]") : null;
    if (!row || !container.contains(row)) return;
    const key = rowIdentity(row);
    const state = rovingLists.get(container);
    if (state.key === key) return;
    state.key = key;
    syncRovingRows(container);
  });
  container.addEventListener("keydown", (event) => {
    const from = event.target;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (!from || !from.matches || !from.matches("[data-row-focus]")) return;
    const buttons = Array.from(container.querySelectorAll("[data-row-focus]"))
      .filter((button) => button.getClientRects().length > 0);
    const at = buttons.indexOf(from);
    const key = letterKeys && event.key === "j" ? "ArrowDown" : letterKeys && event.key === "k" ? "ArrowUp" : event.key;
    let next;
    if (key === "ArrowDown") next = buttons[at + 1];
    else if (key === "ArrowUp") next = buttons[at - 1];
    else if (key === "Home") next = buttons[0];
    else if (key === "End") next = buttons[buttons.length - 1];
    else return;
    event.preventDefault();
    if (!next) return;
    next.focus();
    if (onMove) onMove(next);
  });
}

// ORB-11655: a panel refresh rebuilds its nodes every 30 s, but disclosure is
// operator state, not payload state — a <details> the operator opened has to
// come back open. Keyed in one store so every rebuilt panel restores the same
// way; `key` must identify the disclosure across renders, not the node.
const expandedDetails = new Set();

export function detailsPanel(key, opts = {}) {
  const panel = el("details", opts);
  panel.open = expandedDetails.has(key);
  panel.addEventListener("toggle", () => {
    if (panel.open) expandedDetails.add(key);
    else expandedDetails.delete(key);
  });
  return panel;
}

export function normalizeTaskStatus(status) {
  return String(status || "unknown").replaceAll("_", "-");
}

// Host and provider resource verdicts use the same marker palette.
export function resourcePillTone(severity) {
  return { critical: "danger", elevated: "warning", ok: "success", stale: "unknown", off: "unknown" }[severity];
}

export function statusPill(status) {
  status = normalizeTaskStatus(status);
  const pill = el("span", { class: "pill", text: status });
  pill.dataset.status = status;
  return pill;
}

export function auditActorLabel(role) {
  return role === "unverified" ? "Unconfirmed caller" : role || "-";
}

// The five failure classes as Health › Incidents names its tiles. Shared, so the
// Analytics failure-categories card and the tiles cannot disagree on a name.
export const INCIDENT_CLASS_TITLES = {
  unexpected: "Unexpected failures",
  expected: "Expected refusals",
  denied: "Policy denials",
  diagnostic: "Lifecycle diagnostics",
  deferred: "Deferred, not failed",
};

export function incidentClassLabel(key, label) {
  return key === "expected" ? "Expected refusal" : label || key || "failure";
}

export function stateCell(state) {
  const node = el("span", { class: "pill", text: state });
  node.dataset.state = state;
  return node;
}

// The async clipboard API exists only in secure contexts (HTTPS or localhost),
// and rejects when the page is not focused. A dashboard served over plain HTTP
// on a LAN address has neither, so fall back to the legacy selection copy.
function legacyCopy(text) {
  if (typeof document.execCommand !== "function") return false;
  const scratch = document.createElement("textarea");
  scratch.value = text;
  scratch.setAttribute("readonly", "");
  scratch.style.position = "fixed";
  scratch.style.opacity = "0";
  const previous = document.activeElement;
  document.body.appendChild(scratch);
  scratch.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch (_) {
    copied = false;
  }
  scratch.remove();
  if (previous && typeof previous.focus === "function") previous.focus();
  return copied;
}

/// Puts `text` on the clipboard. Resolves true only when the browser accepted
/// it, so a caller never reports a copy that did not happen.
export async function copyText(text) {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (_) {
    // Fall through to the legacy path.
  }
  return legacyCopy(text);
}

const COPY_FEEDBACK_MS = 1000;

/// Copies `text` and shows the outcome on `node` for a moment: "copied!" only
/// when the clipboard took it, "copy failed" otherwise. The node's own text is
/// remembered once, so clicking again mid-flash cannot leave the feedback
/// word behind as the node's permanent label.
export async function copyWithFeedback(node, text) {
  if (node.dataset.copyLabel === undefined) node.dataset.copyLabel = node.textContent;
  const copied = await copyText(text);
  node.textContent = copied ? "copied!" : "copy failed";
  node.style.color = copied ? "var(--state-success)" : "var(--state-error)";
  clearTimeout(node.copyFeedbackTimer);
  node.copyFeedbackTimer = setTimeout(() => {
    node.textContent = node.dataset.copyLabel;
    node.style.color = "";
    delete node.dataset.copyLabel;
  }, COPY_FEEDBACK_MS);
}

/// A "click to copy" identifier as a real <button>: it takes a tab stop, Enter
/// and Space activate it natively, and the copied!/copy failed text that
/// `copyWithFeedback` writes into it is announced through its polite live
/// region. The click is kept from reaching a row that toggles on click, and a
/// key press already stays with the button (see `makeToggleRow`).
export function makeCopyButton(value, { class: className = "", text = value, description = "Copy to clipboard" } = {}) {
  const button = el("button", { class: `copy-id ${className}`.trim(), text, "aria-description": description });
  button.type = "button";
  button.setAttribute("aria-live", "polite");
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    copyWithFeedback(button, value);
  });
  return button;
}
