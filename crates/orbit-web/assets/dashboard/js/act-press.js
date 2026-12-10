// Orbit dashboard act presses: one Orbit call a next step names, shown as
// the act card of the operator-act design (§3.1) and, on Run, made at once as
// the operator with no act request. The "why stuck" panel presses a blocked
// task's steps with it.

import { el, openModalDialog } from './common.js';
import { buildCallAccount } from './decision-act.js';

let pressSequence = 0;

function needsOf(shown) {
  return Array.isArray(shown?.needs)
    ? shown.needs.filter((name) => typeof name === "string" && name.trim())
    : [];
}

// Show the card read `shown` ({ tool, input, needs, card }) in a dialog, with
// a field for each input the step needs. Resolves with `{ values }` (the
// typed needs) on Run, or null on Cancel, Escape or dismissal. Run stays
// disabled until every need is typed.
export function confirmActPress({ title, shown }) {
  const sequence = ++pressSequence;
  return openModalDialog({
    title,
    className: "act-press-dialog",
    fallback: () => null,
    build: (settle) => {
      const fields = needsOf(shown).map((name) => {
        const id = `act-press-${sequence}-${name}`;
        const input = el("input", { class: "act-press-input", type: "text", id, autocomplete: "off", "aria-required": "true" });
        return { name, input, nodes: [el("dt", { class: "act-label" }, [el("label", { for: id, text: name })]), el("dd", { class: "act-value" }, [input])] };
      });
      const children = [buildCallAccount(shown)];
      if (fields.length) {
        children.push(el("dl", { class: "act-call-fields act-press-needs" }, fields.flatMap((field) => field.nodes)));
      }
      const body = el("div", { class: "dialog-body" }, children);
      const run = el("button", {
        class: "action ship",
        type: "button",
        text: "Run",
        "aria-description": "Make this call once, now, as the operator",
      });
      const cancel = el("button", { class: "action cancel", type: "button", text: "Cancel" });
      const sync = () => { run.disabled = fields.some((field) => !field.input.value.trim()); };
      for (const field of fields) field.input.addEventListener("input", sync);
      sync();
      run.addEventListener("click", () => {
        if (run.disabled) return;
        settle({ values: Object.fromEntries(fields.map((field) => [field.name, field.input.value.trim()])) });
      });
      cancel.addEventListener("click", () => settle(null));
      return {
        body,
        actions: el("div", { class: "dialog-actions" }, [run, cancel]),
        initialFocus: fields.length ? fields[0].input : cancel,
      };
    },
  });
}
