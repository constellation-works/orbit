// Orbit dashboard Analytics › Experiments: the confirmation behind Start, Pause
// and Resume, and the Pause and Resume controls on one experiment's page. A
// running experiment offers Pause and a paused one offers Resume; no other
// state offers either. Each action asks for an optional reason, then posts to
// /api/diagnostics/experiments/{id}/start, .../pause or .../resume, which runs
// core's own operation, so core's refusal comes back as the message shown
// here. A session without operator authority sees no control. A draft's Start
// button is in experiment-form.js. Every node is built with DOM calls.

import { el, captureWorkspaceVisit, onWorkspaceChange, requestJson } from './common.js';

const ENDPOINT = "/api/diagnostics/experiments";

/// A draft's Start. `key` names an operation in the page's `authoring` payload
/// and is its route's last segment.
export const START = {
  key: "start", label: "Start", verb: "start", progressText: "Starting",
  reasonLabel: "Reason for starting", confirmClass: "exf-confirm-start", groupClass: "",
};

// The action each started state offers.
const ACTIONS = {
  running: {
    key: "pause", label: "Pause", verb: "pause", progressText: "Pausing", tone: "preview",
    reasonLabel: "Reason to pause", confirmClass: "exl-confirm", groupClass: "exl-confirm-group",
  },
  paused: {
    key: "resume", label: "Resume", verb: "resume", progressText: "Resuming", tone: "save",
    reasonLabel: "Reason to resume", confirmClass: "exl-confirm", groupClass: "exl-confirm-group",
  },
};

// In-flight and open confirmations by experiment id, so a poll that rebuilds
// a card or the header keeps an open confirmation and its typed reason.
const confirmations = new Map();

onWorkspaceChange(() => confirmations.clear());

/// The open confirmation for `action` on experiment `id`, or null. One for
/// another action is stale once the experiment's state has moved, so it is dropped.
export function confirmationState(id, action) {
  const current = confirmations.get(id) || null;
  if (current && current.action !== action.key) {
    confirmations.delete(id);
    return null;
  }
  return current;
}

/// Open an empty confirmation for `action` on experiment `id`.
export function openConfirmation(id, action) {
  confirmations.set(id, { action: action.key, reason: "", pending: false, status: "" });
}

/// The confirmation state included in the experiments panel's render hash, so
/// a change to it repaints the page.
export function confirmationRenderState() {
  return [...confirmations.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([id, state]) => [id, state.action, state.reason, state.pending, state.status]);
}

/// The Pause or Resume control for an experiment in a state that offers one,
/// or null when that state offers none or this session lacks the operator's
/// authority. `refresh` re-reads the page after the change lands.
export function lifecycleControl(experiment, payloadAuthoring, refresh, rerender) {
  const action = ACTIONS[experiment.status];
  if (!action || !payloadAuthoring?.[action.key]?.authorized) return null;
  const host = el("div", { class: "exl-lifecycle" });
  host.dataset.key = `lifecycle-${experiment.id}`;
  const paint = () => {
    const current = confirmationState(experiment.id, action);
    host.replaceChildren(current
      ? confirmationGroup(experiment, action, current, { paint, refresh, rerender })
      : opener(experiment, action, paint, host));
  };
  paint();
  return host;
}

function opener(experiment, action, paint, host) {
  const button = el("button", { class: `action ${action.tone} exl-open`, type: "button", text: action.label });
  button.addEventListener("click", () => {
    openConfirmation(experiment.id, action);
    paint();
    host.querySelector("textarea")?.focus();
  });
  return button;
}

/// The confirmation `openConfirmation` opened: the reason field, Confirm and
/// Cancel, and core's refusal. `summary` nodes lead it. `paint` redraws the
/// control that holds it, `rerender` the page around that control, and
/// `refresh` re-reads the page after the change lands.
export function confirmationGroup(experiment, action, state, { paint, refresh, rerender, summary = [] }) {
  const reason = el("textarea", { class: "exf-control", "aria-label": action.reasonLabel });
  reason.rows = 2;
  reason.value = state.reason;
  reason.disabled = state.pending;
  reason.addEventListener("input", () => { state.reason = reason.value; });
  const confirm = el("button", {
    class: `action ship ${action.confirmClass}`,
    type: "button",
    text: state.pending ? `${action.progressText}…` : `Confirm ${action.verb}`,
  });
  confirm.disabled = state.pending;
  const back = el("button", { class: "action cancel", type: "button", text: "Cancel" });
  back.disabled = state.pending;
  back.addEventListener("click", () => {
    confirmations.delete(experiment.id);
    paint();
  });
  confirm.addEventListener("click", async () => {
    const visit = captureWorkspaceVisit();
    state.pending = true;
    state.status = "";
    paint();
    try {
      const why = state.reason.trim();
      await requestJson(
        `${ENDPOINT}/${encodeURIComponent(experiment.id)}/${action.key}`,
        "POST",
        why ? { reason: why } : {},
        visit,
      );
    } catch (error) {
      if (!visit.isCurrent() || confirmations.get(experiment.id) !== state) return;
      state.pending = false;
      state.status = error?.message || `Could not ${action.verb} the experiment.`;
      // Repaint the control this click painted. On a repeated identical refusal
      // the page's render hash is unchanged, so rerender alone keeps the pending
      // DOM. The rerender still settles a header rebuilt while the request was in flight.
      paint();
      rerender();
      return;
    }
    if (!visit.isCurrent()) return;
    confirmations.delete(experiment.id);
    await refresh();
  });
  return el("div", { class: `exf-confirm ${action.groupClass}`.trim(), role: "group", "aria-label": `${action.label} ${experiment.name}` }, [
    ...summary,
    el("label", { class: "exf-field" }, [el("span", { text: `Reason (recorded with the ${action.verb})` }), reason]),
    el("div", { class: "exf-buttons" }, [confirm, back]),
    state.status ? el("p", { class: "exf-error", role: "alert", text: state.status }) : null,
  ]);
}
