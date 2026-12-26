// A list row on a phone is read, not filled in: two lines that open on a tap.
// At 760px and below a view draws its rows with `listRow`; above that it keeps
// its own columns. The styles are in components.css.
import { el } from './common.js';
import { PHONE_SHEET_QUERY } from './task-shared.js';

/// Whether views draw these rows. A view redraws when the answer changes.
export const phoneRows = window.matchMedia(PHONE_SHEET_QUERY);

// The rows the reader opened, by key. A key names the view, the workspace and
// the thing, so a row stays as it was left when the page reads again.
const openedRows = new Set();
let rowNumber = 0;

/// Mark a phone row open before a repaint, e.g. when narrowing across 760px
/// with an inline editor or confirmation open in desktop columns.
export function openListRow(key) {
  openedRows.add(key);
}

/// A long id wraps after an underscore or a hyphen, not inside a word.
export function breakable(id) {
  return String(id).split(/(?<=[_-])/).flatMap((part) => [part, el("wbr")]);
}

/// Line one is `title`, in at most two lines (`wholeTitle` for words that must
/// not be cut), with `figure` on its right; line two is `facts`, cut at its end. The two lines are one button that opens
/// `body` in place. `openWhole` lifts the cut once the row is open, for a title
/// that `body` does not repeat. `alert` is a failure the operator must act on: it stays in
/// view, whole, while the row is closed.
export function listRow({ key, title, mono = false, wholeTitle = false, openWhole = false, figure, facts, alert = null, body }) {
  const open = openedRows.has(key);
  rowNumber += 1;
  const detail = el("div", { class: "list-row-detail", id: `list-row-${rowNumber}` }, body.filter(Boolean));
  detail.hidden = !open;
  const button = el("button", {
    class: "list-row-toggle", type: "button", "aria-expanded": String(open), "aria-controls": detail.id,
  }, [
    mono
      ? el("span", { class: "list-row-title mono" }, breakable(title))
      : el("span", { class: `list-row-title${wholeTitle ? " whole" : ""}${openWhole ? " open-whole" : ""}`, text: title }),
    el("span", { class: "list-row-figure" }, [figure].flat().filter(Boolean)),
    el("span", { class: "list-row-facts", text: facts.filter(Boolean).join(" · ") }),
  ]);
  button.addEventListener("click", () => {
    const next = button.getAttribute("aria-expanded") !== "true";
    button.setAttribute("aria-expanded", String(next));
    detail.hidden = !next;
    if (next) openedRows.add(key);
    else openedRows.delete(key);
  });
  const row = el("article", { class: "operation-row list-row" }, [button, alert, detail].filter(Boolean));
  row.dataset.listRow = key;
  return row;
}

/// One label and its value on one row of an opened row.
export function listPair(label, children) {
  return el("div", { class: "operation-field" }, [
    el("span", { class: "operation-field-label", text: label }),
    el("span", { class: "operation-field-value" }, [children].flat().filter(Boolean)),
  ]);
}

const CONTROLS = "button, a[href], input, select, textarea, summary";

// A control's kind is its tag and first class. A rebuilt row can gain or lose a
// control before the focused one (a `Used by` link, say), so the control is
// found among the row's controls of its own kind, not by its place among all.
const kindOf = (node) => `${node.tagName} ${String(node.className || "").split(/\s+/)[0]}`;
const controlsOfKind = (row, kind) => Array.from(row.querySelectorAll(CONTROLS)).filter((node) => kindOf(node) === kind);

// Finds the control in the rebuilt copy of its nearest named form.
function controlPlace(container, active, selector, name) {
  const scope = active.closest(selector);
  if (!scope) return () => null;
  const key = scope.dataset[name];
  const at = Array.from(scope.querySelectorAll(CONTROLS)).indexOf(active);
  return () => {
    const next = Array.from(container.querySelectorAll(selector)).find((node) => node.dataset[name] === key);
    return next?.querySelectorAll(CONTROLS)[at] ?? null;
  };
}

/// Call before a view rebuilds its rows, and call the result afterwards: the
/// control that held the focus takes it back, or its row does. A control of an
/// editor or confirmation marked `data-form-key` is found by its form, which
/// desktop columns hold without a list row, and keeps its caret. Once that form
/// has closed, or its control is gone or disabled, the focus goes to the row's
/// toggle: the row's own buttons are not the form's, so their place is not a match.
export function holdRowFocus(container) {
  const active = document.activeElement;
  if (!container.contains(active)) return () => {};
  const inForm = controlPlace(container, active, "[data-form-key]", "formKey");
  const inEditor = active.closest("[data-form-key]") !== null;
  const { selectionStart, selectionEnd, selectionDirection } = active;
  const row = active.closest("[data-list-row]");
  const key = row?.dataset.listRow;
  const kind = row ? kindOf(active) : null;
  const at = row && !inEditor ? controlsOfKind(row, kind).indexOf(active) : -1;
  return () => {
    if (document.activeElement !== document.body && document.activeElement !== active) return;
    const field = inForm();
    if (field && !field.disabled) {
      field.focus({ preventScroll: true });
      if (selectionStart != null) field.setSelectionRange(selectionStart, selectionEnd, selectionDirection);
      return;
    }
    if (!key) return;
    const next = Array.from(container.querySelectorAll("[data-list-row]"))
      .find((node) => node.dataset.listRow === key);
    if (!next) return;
    const control = at >= 0 ? controlsOfKind(next, kind)[at] : null;
    const target = control && !control.disabled ? control : next.querySelector(".list-row-toggle");
    target?.focus({ preventScroll: true });
  };
}
