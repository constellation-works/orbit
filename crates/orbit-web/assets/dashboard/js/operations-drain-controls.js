import { AUTO_DRAIN_APPROVE_RULE, drainCheckout } from './drain-start.js';
import { revealDockStart } from './log-tail.js';
import { captureWorkspaceVisit, describePullSettlements, el, getHost, infoHint, pinnedInfoHint, postJson, requestJson, reviewLayerText, submissionNoticeLines, writeFailureText, writeUnknownWords, revealWords } from './common.js';
import { $, autoDrainNumber, feedback, operationsState, pendingOperations, selectedWorkspace } from './operations-shared.js';
import { phoneRows } from './list-row.js';
import { autoDrainAdmissionHold, autoDrainCounts, autoDrainLiveWindow, autoDrainPhase, autoDrainReasons } from './operations-drain-capacity.js';

let drainControlCallbacks = null;

export function configureOperationsDrainControls(callbacks) {
  drainControlCallbacks = callbacks;
}

// All workspaces, and a follower chosen on an owner's concrete board, supply
// an independent card scope. The owner's own host keeps the board's visit.
function autoDrainControlScope(payload = operationsState.lastAutoDrain) {
  return drainControlCallbacks.scope?.(payload);
}

function autoDrainControlReasons(payload) {
  return autoDrainReasons(payload, autoDrainControlScope(payload)?.refusal);
}

function autoDrainControlVisit(payload) {
  return autoDrainControlScope(payload) || captureWorkspaceVisit();
}

// A Start or Stop in flight belongs to the host, workspace and visit it was
// sent in; another scope's card must not show it pending.
function autoDrainOperationKey(payload, operation) {
  const visit = autoDrainControlVisit(payload);
  const workspace = autoDrainControlWorkspace(payload);
  return `auto-drain:${operation}:${visit.revision ?? ""}:${visit.host || visit.hostName || ""}:${workspace?.id || ""}`;
}

function autoDrainControlWorkspace(payload) {
  return autoDrainControlScope(payload)?.workspace || selectedWorkspace();
}

// The Tasks dock's Start card.
const AUTO_DRAIN_DURATION_MIN_HOURS = 1;
const AUTO_DRAIN_DURATION_MAX_HOURS = 24;
const AUTO_DRAIN_DURATION_PROBLEM = "Window length must be a whole number of hours, 1 to 24 (for example, 3h).";
const AUTO_DRAIN_APPROVE_WARNING = "The window will approve qualifying proposed tasks, including ones filed while it runs.";
const AUTO_DRAIN_COMPLETE_WARNING = "Grants completion authority: a shipped change may land and its task moves to done. A landed task with an active completion hold stays in review.";
// Window length, parallel tasks and the four toggles belong to the selected
// host. The first visit uses the defaults; a later visit keeps that host's
// choices. Another host never sees them. A same-host workspace change keeps
// the current host's choices, including a carried completion toggle.
// `review` "" keeps workspace review policy; "before-landing" adds that layer.
const autoDrainFormsByHost = new Map();

function autoDrainHostForm(key = autoDrainControlScope()?.host ?? getHost() ?? "") {
  let form = autoDrainFormsByHost.get(key);
  if (!form) {
    const defaults = { duration: "1h", concurrency: null, complete: false, approveProposed: false, autoFix: false, review: "" };
    let saved = {};
    try { saved = JSON.parse(localStorage.getItem(`orbit.drain.form.${key}`)) || {}; } catch (_) { /* storage unavailable */ }
    const values = { ...defaults };
    for (const name of Object.keys(defaults)) {
      if (typeof saved[name] === typeof defaults[name] || (name === "concurrency" && typeof saved[name] === "string")) values[name] = saved[name];
    }
    form = new Proxy(values, { set(target, name, value) {
      target[name] = value;
      try { localStorage.setItem(`orbit.drain.form.${key}`, JSON.stringify(target)); } catch (_) { /* keep in memory */ }
      return true;
    } });
    autoDrainFormsByHost.set(key, form);
  }
  return form;
}
// The server takes concurrency as a whole number from 1 (a `u32`). Anything
// else typed into the field would be refused by the readiness read the next
// poll makes (a 400 that blanks the card) and by Start (a 422), so it is held
// back here with the reason shown beside the field.
const AUTO_DRAIN_CONCURRENCY_MAX = 4_294_967_295;
const AUTO_DRAIN_CONCURRENCY_PROBLEM = "Parallel tasks must be a whole number, 1 or more. Leave it blank for the runtime default.";

function autoDrainConcurrencyValid(concurrency = autoDrainHostForm().concurrency) {
  if (!concurrency) return true;
  if (!/^\d+$/.test(concurrency)) return false;
  const value = Number(concurrency);
  return value >= 1 && value <= AUTO_DRAIN_CONCURRENCY_MAX;
}

export function autoDrainConcurrencyValue(host) {
  const { concurrency } = autoDrainHostForm(host);
  return autoDrainConcurrencyValid(concurrency) ? concurrency : null;
}

// A Start-card field's label with its help as an info hint beside it; `warn`
// tints the hint amber. The hint sits outside the <label>, so pressing it never
// focuses or toggles the control.
function drainFieldHead(label, help, { warn = false, id = null } = {}) {
  const head = el("span", { class: "drain-field-head" }, [label]);
  if (help) {
    const hint = infoHint(help, { id });
    if (warn) hint.classList.add("warn");
    head.appendChild(hint);
  }
  return head;
}

// Why Start is unavailable stays visible text in the footer: a disabled button
// with no reason in view reads as broken.
function drainFieldRefusal(text, id = null) {
  if (!text) return null;
  const note = el("p", { class: "drain-field-hint warn", text });
  if (id) note.id = id;
  return note;
}

// An on/off choice: the label and its hint on the left, a switch on the right.
// [ORB-22789] A refusal leads the hint text and turns the hint amber, rather
// than sitting as amber text under the label; the amber hint marks the row and
// the switch's description still carries the refusal for a screen reader.
function drainSwitchField({ id, label, help, warn = false, checked, disabled = false, title = "", refusal = "", extraClass = "", onChange }) {
  const input = el("input", { class: "drain-switch", role: "switch" });
  input.id = id;
  input.type = "checkbox";
  input.checked = checked;
  input.disabled = disabled;
  input.dataset.drainFocus = id;
  if (title) input.title = title;
  const hint = refusal && refusal !== help ? `${refusal}\n\n${help}` : help;
  input.setAttribute("aria-describedby", `${id}-help`);
  input.addEventListener("change", () => onChange(input.checked));
  const name = el("label", { class: "drain-field-label", text: label });
  name.htmlFor = id;
  return el("div", { class: `drain-field drain-field-row${extraClass ? ` ${extraClass}` : ""}` }, [
    el("div", { class: "drain-field-text" }, [drainFieldHead(name, hint, { warn: warn || Boolean(refusal), id: `${id}-help` })]),
    input,
  ]);
}

// Window length is the same − value + stepper as Parallel tasks: whole
// hours, 1 through 24, shown as "<n>h". Typing never rebuilds the card (that
// would drop the caret), so the field, its message, the step buttons and
// Start are brought in line by hand.
function autoDrainDurationHours(value = autoDrainHostForm().duration) {
  const match = /^\s*(\d+)\s*[hH]?\s*$/.exec(value ?? "");
  if (!match) return null;
  const hours = Number(match[1]);
  return hours >= AUTO_DRAIN_DURATION_MIN_HOURS && hours <= AUTO_DRAIN_DURATION_MAX_HOURS ? hours : null;
}

function autoDrainDurationValid() {
  return autoDrainDurationHours() !== null;
}

function autoDrainDurationControl(payload, form) {
  const label = el("label", { class: "drain-field-label", text: "Window length" });
  label.htmlFor = "auto-drain-duration";
  const input = el("input", { class: "drain-stepper-value mono", title: "Window length in whole hours, 1 to 24 (for example, 3h)" });
  input.id = "auto-drain-duration";
  input.type = "text";
  input.inputMode = "numeric";
  input.autocomplete = "off";
  input.spellcheck = false;
  input.value = autoDrainHostForm().duration;
  input.dataset.drainFocus = "duration";
  // The message sits under the whole settings row, not in this narrow column.
  const problem = el("div", { class: "operation-control-note drain-stop-note disabled-reason" });
  problem.id = "auto-drain-duration-problem";
  problem.setAttribute("role", "alert");
  problem.hidden = true;
  form.durationProblem = problem;
  input.setAttribute("aria-describedby", problem.id);
  // Typing does not rebuild the card (that would drop the caret), so the
  // field, its message, the step buttons and the Start button are brought in
  // line by hand.
  form.syncDuration = () => {
    const hours = autoDrainDurationHours();
    const valid = hours !== null;
    input.setAttribute("aria-invalid", valid ? "false" : "true");
    problem.textContent = valid ? "" : AUTO_DRAIN_DURATION_PROBLEM;
    problem.hidden = valid;
    minus.disabled = valid && hours <= AUTO_DRAIN_DURATION_MIN_HOURS;
    plus.disabled = valid && hours >= AUTO_DRAIN_DURATION_MAX_HOURS;
    if (form.start && !pendingOperations.has(autoDrainOperationKey(payload, "start"))) {
      const label = valid ? `${hours}h` : autoDrainHostForm().duration;
      form.start.textContent = `${payload.capacity?.drain_phase === "draining" ? "Start another" : "Start"} ${label} window`;
    }
    if (form.start) form.start.disabled = autoDrainStartBlocked(payload, form);
  };
  // Store the raw text so a readiness repaint between keystrokes restores
  // what was typed ("1" on the way to "15"), not a normalized "<n>h" form.
  // Normalization happens on change, stepper clicks and Start.
  input.addEventListener("input", () => {
    autoDrainHostForm().duration = input.value.trim();
    form.syncDuration();
  });
  // Leaving the field rewrites a bare but valid number to its "<n>h" form.
  input.addEventListener("change", () => {
    const hours = autoDrainDurationHours();
    if (hours !== null) {
      autoDrainHostForm().duration = `${hours}h`;
      input.value = `${hours}h`;
      form.syncDuration();
    }
  });
  const step = (delta, name, key) => {
    const button = el("button", { class: "drain-step", text: delta < 0 ? "−" : "+" });
    button.type = "button";
    button.dataset.drainFocus = key;
    button.setAttribute("aria-label", `${name} window length`);
    button.addEventListener("click", () => {
      const current = autoDrainDurationHours() ?? AUTO_DRAIN_DURATION_MIN_HOURS;
      const next = Math.min(AUTO_DRAIN_DURATION_MAX_HOURS, Math.max(AUTO_DRAIN_DURATION_MIN_HOURS, current + delta));
      autoDrainHostForm().duration = `${next}h`;
      input.value = `${next}h`;
      form.syncDuration();
    });
    return button;
  };
  const minus = step(-1, "Decrease", "duration-1");
  const plus = step(1, "Increase", "duration1");
  form.syncDuration();
  input.setAttribute("aria-describedby", `${problem.id} auto-drain-duration-hint`);
  return el("div", { class: "drain-field drain-field-row" }, [
    el("div", { class: "drain-field-text" }, [
      drainFieldHead(label, "Admissions stop when the window closes; tasks already started run to the end.", { id: "auto-drain-duration-hint" }),
    ]),
    el("div", { class: "drain-stepper" }, [minus, input, plus]),
  ]);
}

// Concurrency is the same blank-means-runtime-default number input as before,
// with − / + around it; the stepper clamps at the input's own minimum of 1.
function capacityDefault(payload) {
  return payload.capacity?.default_max_active_leaf_runs ?? 5;
}

function autoDrainConcurrencyControl(payload, form, retainedInput = null) {
  const capacity = payload.capacity || {};
  const limit = autoDrainNumber(capacity.max_active_leaf_runs);
  const fallback = Number.isFinite(limit) && limit >= 1 ? String(Math.trunc(limit)) : "5";
  const previous = autoDrainNumber(capacity.last_drain_max_active_leaf_runs);
  if (autoDrainHostForm().concurrency === null && Number.isFinite(previous) && previous >= 1) {
    autoDrainHostForm().concurrency = String(Math.trunc(previous));
  }
  const label = el("label", { class: "drain-field-label", text: "Parallel tasks" });
  label.htmlFor = "auto-drain-concurrency";
  const input = retainedInput || el("input", { class: "drain-stepper-value mono", title: "Leaf-run concurrency (blank = runtime default)" });
  input.id = "auto-drain-concurrency";
  input.type = "number";
  input.min = "1";
  input.placeholder = `auto (${capacity.default_max_active_leaf_runs ?? 5})`;
  if (!retainedInput) input.value = autoDrainHostForm().concurrency;
  input.dataset.drainFocus = "concurrency";
  // The message sits under the whole settings row, not in this narrow column.
  const problem = el("div", { class: "operation-control-note drain-stop-note disabled-reason" });
  problem.id = "auto-drain-concurrency-problem";
  problem.setAttribute("role", "alert");
  problem.hidden = true;
  form.problem = problem;
  form.concurrencyInput = input;
  input.setAttribute("aria-describedby", problem.id);
  // Typing does not rebuild the card (that would drop the caret), so the field,
  // its message and the Start button are brought in line by hand.
  form.syncConcurrency = () => {
    const valid = !input.validity?.badInput && autoDrainConcurrencyValid();
    input.setAttribute("aria-invalid", valid ? "false" : "true");
    problem.textContent = valid ? "" : AUTO_DRAIN_CONCURRENCY_PROBLEM;
    problem.hidden = valid;
    if (form.start) form.start.disabled = autoDrainStartBlocked(payload, form);
  };
  input.oninput = () => {
    // Invalid text in <input type="number"> (such as "--" or "e") reports
    // value === "" with validity.badInput === true; keep the stored value
    // intact so it does not validate as blank/default.
    if (!input.validity?.badInput) {
      autoDrainHostForm().concurrency = input.value.trim();
    }
    form.syncConcurrency();
  };
  const step = (delta, name) => {
    const button = el("button", { class: "drain-step", text: delta < 0 ? "−" : "+" });
    button.type = "button";
    button.dataset.drainFocus = `concurrency${delta}`;
    button.setAttribute("aria-label", `${name} concurrency`);
    button.addEventListener("click", () => {
      const current = Math.trunc(Number(autoDrainHostForm().concurrency || fallback || 1));
      autoDrainHostForm().concurrency = String(Math.max(1, (Number.isFinite(current) ? current : 1) + delta));
      input.value = autoDrainHostForm().concurrency;
      form.syncConcurrency();
    });
    return button;
  };
  form.syncConcurrency();
  input.setAttribute("aria-describedby", `${problem.id} auto-drain-concurrency-hint`);
  return el("div", { class: "drain-field drain-field-row" }, [
    el("div", { class: "drain-field-text" }, [
      drainFieldHead(label, "Upper bound; the forecast may admit fewer.", { id: "auto-drain-concurrency-hint" }),
    ]),
    el("div", { class: "drain-stepper" }, [step(-1, "Decrease"), input, step(1, "Increase")]),
  ]);
}

const AUTO_DRAIN_REVIEW_STOP = "Off: shipped tasks stay in review; a separate action completes them.";

// Completion: off stops each shipped task at review, on marks it done. On is
// the riskier choice, so its hint turns amber with the warning.
function autoDrainCompletionControl(payload, reasons) {
  const unavailable = Boolean(reasons.complete) && !autoDrainHostForm().complete;
  return drainSwitchField({
    id: "auto-drain-complete",
    label: "Mark shipped tasks done",
    help: unavailable ? reasons.complete : autoDrainHostForm().complete ? AUTO_DRAIN_COMPLETE_WARNING : AUTO_DRAIN_REVIEW_STOP,
    warn: autoDrainHostForm().complete || unavailable,
    checked: autoDrainHostForm().complete,
    disabled: unavailable,
    title: unavailable ? reasons.complete : "",
    // A checked choice can still block Start (a carried-over choice on a
    // replica); its help describes the choice, so the refusal is named here.
    refusal: autoDrainHostForm().complete ? reasons.complete : "",
    extraClass: "drain-field-complete",
    onChange: (on) => {
      autoDrainHostForm().complete = on;
      drainControlCallbacks.render(payload);
    },
  });
}

// Approving proposed tasks, off by default; on acts on work nobody has looked
// at yet, so its hint turns amber. The qualification rule and any refusal are
// in the hint.
function autoDrainApproveControl(payload, reasons) {
  return drainSwitchField({
    id: "auto-drain-approve",
    label: "Approve qualifying proposals",
    help: autoDrainHostForm().approveProposed ? `${AUTO_DRAIN_APPROVE_WARNING}\n${AUTO_DRAIN_APPROVE_RULE}` : `Off: proposed tasks stay proposed until you approve them.\n${AUTO_DRAIN_APPROVE_RULE}`,
    warn: autoDrainHostForm().approveProposed,
    checked: autoDrainHostForm().approveProposed,
    disabled: Boolean(reasons.approve) && !autoDrainHostForm().approveProposed,
    title: reasons.approve || "",
    refusal: reasons.approve && !reasons.submit ? reasons.approve : "",
    extraClass: "drain-field-approve",
    onChange: (on) => {
      autoDrainHostForm().approveProposed = on;
      drainControlCallbacks.render(payload);
    },
  });
}

const AUTO_DRAIN_AUTO_FIX_HELP = "Repair failed required checks and merge conflicts on this window's PRs. Merging still requires Mark shipped tasks done.";

function autoDrainAutoFixControl(payload, reasons) {
  return drainSwitchField({
    id: "auto-drain-auto-fix",
    label: "Auto-fix PR blockers",
    help: AUTO_DRAIN_AUTO_FIX_HELP,
    checked: autoDrainHostForm().autoFix,
    // Keep an unavailable selected option clearable after authority changes.
    disabled: Boolean(reasons.autoFix) && !autoDrainHostForm().autoFix,
    refusal: reasons.autoFix || "",
    onChange: (on) => {
      autoDrainHostForm().autoFix = on;
      drainControlCallbacks.render(payload);
    },
  });
}

const AUTO_DRAIN_REVIEW_HELP = "Adds a second-agent review before landing to every task this window admits.";

// The review layer workspace policy applies, as readiness reports it; ""
// for none or a server that does not report it.
// [ORB-20519] A replica reports its own local policy, but a pull start never
// sends review and the owner's policy decides the claims it hands out, so the
// replica-local timing must not read as a locked-on workspace layer.
function workspaceReviewTiming(payload) {
  if (drainCheckout(payload).replica) return "";
  const timing = payload?.start_options?.review?.timing;
  return timing === "before-landing" || timing === "before-pr" ? timing : "";
}

// [ORB-20510] Review before landing for this window only. Where workspace
// policy already applies a layer the switch shows it on and is locked: a
// window can add review, never remove it. Otherwise on adds before-landing
// review for this window; configuration is unchanged.
function autoDrainReviewControl(payload, reasons) {
  const policy = workspaceReviewTiming(payload);
  const source = payload?.start_options?.review?.source || "workspace";
  const help = policy === "before-pr"
    ? `Workspace policy applies before-PR review (review.timing = before_pr, ${source}; deprecated). Change it in configuration.`
    : policy
      ? `Workspace policy applies it (review.timing = before_landing, ${source}). Change it in configuration.`
      : autoDrainHostForm().review ? AUTO_DRAIN_REVIEW_HELP : `Off: workspace policy applies no review before landing. ${AUTO_DRAIN_REVIEW_HELP}`;
  return drainSwitchField({
    id: "auto-drain-review",
    label: "Review before landing",
    help,
    checked: Boolean(policy) || autoDrainHostForm().review === "before-landing",
    // Keep an unavailable chosen layer clearable after the view changes.
    disabled: Boolean(policy) || (Boolean(reasons.review) && !autoDrainHostForm().review),
    refusal: policy ? "" : reasons.review || "",
    onChange: checked => {
      autoDrainHostForm().review = checked ? "before-landing" : "";
      drainControlCallbacks.render(payload);
    },
  });
}

// A replica starts a pull from its owner; an owner starts its own backlog.
function autoDrainStartRefusal(payload) {
  const scope = autoDrainControlScope(payload);
  if (scope?.refusal) return scope.refusal;
  const checkout = drainCheckout(payload, autoDrainControlWorkspace(payload)?.id);
  return checkout.replica ? checkout.pullRefusal || (!checkout.ownerHost || !checkout.workspaceId && !checkout.pullSelector
    ? "The owner's host and workspace are unavailable. Reload the page before starting a pull window."
    : "") : "";
}

// Why Start is off, in one place so typing in the concurrency field can
// re-evaluate it without a rebuild.
function autoDrainStartBlocked(payload, form = null) {
  const reasons = autoDrainControlReasons(payload);
  return autoDrainControlScope(payload)?.isCurrent() === false
    || Boolean(reasons.submit || autoDrainStartRefusal(payload))
    || pendingOperations.has(autoDrainOperationKey(payload, "start"))
    || !autoDrainDurationValid()
    || !autoDrainConcurrencyValid()
    || Boolean(form?.concurrencyInput?.validity?.badInput)
    || (autoDrainHostForm().complete && Boolean(reasons.complete))
    || (autoDrainHostForm().approveProposed && Boolean(reasons.approve))
    || (autoDrainHostForm().autoFix && Boolean(reasons.autoFix))
    || (Boolean(autoDrainHostForm().review) && !workspaceReviewTiming(payload) && Boolean(reasons.review));
}

function autoDrainStartButton(payload, form) {
  const key = autoDrainOperationKey(payload, "start");
  const reasons = autoDrainControlReasons(payload);
  const pending = pendingOperations.has(key);
  const startHours = autoDrainDurationHours();
  const startLabel = startHours !== null ? `${startHours}h` : autoDrainHostForm().duration;
  const button = el("button", {
    class: "operation-button drain-start primary",
    text: pending ? "Starting…" : `${payload.capacity?.drain_phase === "draining" ? "Start another" : "Start"} ${startLabel} window`,
    "aria-description": reasons.submit || autoDrainStartRefusal(payload) || "Submit orbit.workflow action auto with this duration and concurrency",
  });
  button.type = "button";
  button.dataset.drainFocus = "start";
  button.disabled = autoDrainStartBlocked(payload, form);
  form.start = button;
  form.syncDuration?.();
  form.syncConcurrency?.();
  button.addEventListener("click", async () => {
    const visit = autoDrainControlVisit(payload);
    if (!visit.isCurrent() || autoDrainStartBlocked(payload, form)) return;
    const workspace = autoDrainControlWorkspace(payload);
    const checkout = drainCheckout(payload, workspace?.id);
    const counts = autoDrainCounts(payload);
    // A bare valid number ("15" without blur) still submits "<n>h".
    const durationHours = autoDrainDurationHours();
    const duration = durationHours !== null ? `${durationHours}h` : autoDrainHostForm().duration;
    if (durationHours !== null) autoDrainHostForm().duration = duration;
    const completeLine = checkout.replica
      ? "The owner decides completion and review for work this replica claims."
      : autoDrainHostForm().complete
        ? `WARNING: ${AUTO_DRAIN_COMPLETE_WARNING}`
      : "Shipped tasks stay in review; a separate action completes them.";
    const approveProposed = autoDrainHostForm().approveProposed;
    const autoFix = autoDrainHostForm().autoFix;
    const review = workspaceReviewTiming(payload) ? "" : autoDrainHostForm().review;
    const confirmText = [
      checkout.replica
        ? `Start pulling from ${checkout.ownerHost} in workspace "${workspace?.name || workspace?.id}"?`
        : `Start a bounded auto-delivery window in workspace "${workspace?.name || workspace?.id}"?`,
      `Duration: ${duration} · Concurrency: ${autoDrainHostForm().concurrency || `auto (${capacityDefault(payload)})`} parallel`,
      `Review before landing: ${checkout.replica ? "owner policy" : review ? `add ${review} review` : "workspace policy"}`,
      `Currently eligible: ${counts.eligible} · waiting: ${counts.waiting}`,
      "",
      completeLine,
      ...(autoFix ? [`Auto-fix PR blockers: ${AUTO_DRAIN_AUTO_FIX_HELP}`] : []),
      ...(approveProposed ? [`${AUTO_DRAIN_APPROVE_WARNING} ${AUTO_DRAIN_APPROVE_RULE}`] : []),
    ].join("\n");
    if (!window.confirm(confirmText)) return;
    pendingOperations.add(key);
    feedback("auto-drain-operation-feedback", "pending", `Starting a ${duration} auto-delivery window…`);
    drainControlCallbacks.render(payload);
    try {
      const body = checkout.replica
        ? { for_duration: duration, pull: checkout.workspaceId || checkout.pullSelector, host: checkout.ownerHost }
        : { for_duration: duration, complete: autoDrainHostForm().complete, approve_proposed: approveProposed, auto_fix: autoFix };
      if (!checkout.replica && review) body.review = review;
      const concurrency = autoDrainConcurrencyValue();
      if (concurrency) body.concurrency = Number(concurrency);
      const result = autoDrainControlScope(payload)
        ? await requestJson("/api/workflows/auto", "POST", body, visit)
        : await postJson(visit.path("/api/workflows/auto"), body);
      if (!visit.isCurrent()) return;
      const runId = result?.run_id ?? null;
      const state = result?.state ?? "submitted";
      const completion = result?.completion ?? "review";
      const parallel = result?.max_active_leaf_runs ?? "unknown";
      const receipt = checkout.replica
        ? `Run ${runId ?? "(no run id)"} ${state} (${parallel} parallel): pulling from ${result?.selector || checkout.pullSelector || checkout.ownerHost}.`
        : `Run ${runId ?? "(no run id)"} ${state} (${parallel} parallel, completion: ${completion}).`;
      // The receipt draws under the Start bar on a phone.
      revealWords(receipt);
      feedback("auto-drain-operation-feedback", "success", [`${receipt}${result?.approve_proposed === true ? " Approving qualifying proposed tasks." : ""}`, ...(result?.auto_fix === true ? ["Auto-fix PR blockers enabled."] : []), ...(result?.auto_concurrency?.mode ? [`Auto-concurrency: ${result.auto_concurrency.mode} (${result.auto_concurrency.source}).`] : []), ...(result?.review?.timing ? [`Review before landing: ${reviewLayerText(result.review)}.`] : []), ...submissionNoticeLines(result)].join("\n"));
      await refreshDrainAfterAction();
    } catch (error) {
      if (visit.isCurrent()) feedback("auto-drain-operation-feedback", "error", error.unconfirmed
        ? writeUnknownWords("Check the window and run history before starting again.", error.traceId)
        : error.status
          ? `Auto-delivery window failed to start: ${error.message}`
          : `Submission outcome unknown: ${error.message}. Check the window and run history before starting again; this request was not retried.`);
    } finally {
      pendingOperations.delete(key);
      if (operationsState.lastAutoDrain) drainControlCallbacks.render(operationsState.lastAutoDrain);
    }
  });
  return button;
}

// Re-read the card once Start or Stop has reported. The action has already
// happened by then, so a failed read must not replace its result with a
// failure message (the panel's own note says the refresh failed), and the
// state change the action caused must not be announced over that result.
export async function refreshDrainAfterAction() {
  drainControlCallbacks.holdAnnouncement(true);
  try {
    await drainControlCallbacks.fetch();
  } catch (_) {
    /* reported by the panel's own status note */
  } finally {
    drainControlCallbacks.holdAnnouncement(false);
  }
}

const AUTO_DRAIN_STOP_CONFIRM = "Stop new admissions for the active auto-delivery window? Already admitted workers keep running under their captured completion authority. This is not cancellation. Any settlement already recorded is also delivered to its owner.";
// The pull drain's stop reads differently from the auto window's: its leaves
// were assigned by the owner and stay claimed there until they settle.
const PULL_DRAIN_STOP_CONFIRM = "Stop new admissions for this replica's pull drain? Leaves it already admitted keep running and stay claimed by their owner. This is not cancellation, and cancelling one leaf fails its claim on the owner. Any settlement already recorded is also delivered to its owner.";
const AUTO_DRAIN_SETTLE_CONFIRM = "Send completed task results to their owner? This retries results waiting to be delivered, even after the drain has finished. Running tasks keep running.";

// [ORB-12728] Counterpart to `orbit run auto --stop`: stops new admissions on
// the live coordinator without cancelling it or the workers it already
// admitted, then runs the settle-only pass that delivers recorded settlements
// [ORB-13663]. That pass needs no live window, so with none (or with
// admissions already stopped) the button stays usable as "Send pending results" —
// the remedy for leaves stuck `settling` and claims stranded `running`.
// Only a read-only view or a missing operator session disables it, and the
// reason is visible text beside the button rather than a title alone.
// [ORB-20501] The settle-only pass delivers a replica's pull settlements to
// its owner; an owner has none to send, so with no window open there it
// offers nothing ("none") rather than a button that cannot do anything.
function autoDrainStopMode(payload) {
  const live = autoDrainLiveWindow(payload);
  const autoOpen = live.runId && !live.admissionsStopped;
  const pullOpen = live.pullRunId && !live.pullAdmissionsStopped;
  if (autoOpen || pullOpen) return "stop";
  return drainCheckout(payload, selectedWorkspace()?.id).replica ? "settle" : "none";
}

// The windows a Stop would close now, named for confirm and status text.
function autoDrainStopTargets(live) {
  const targets = [];
  if (live.runId && !live.admissionsStopped) targets.push(`auto window ${live.runId}`);
  if (live.pullRunId && !live.pullAdmissionsStopped) targets.push(`pull drain ${live.pullRunId}`);
  return targets;
}

function autoDrainStopCopy(payload) {
  const live = autoDrainLiveWindow(payload);
  if (autoDrainStopMode(payload) === "stop") {
    const autoOpen = live.runId && !live.admissionsStopped;
    const pullOpen = live.pullRunId && !live.pullAdmissionsStopped;
    const confirm = autoOpen && pullOpen
      ? `${AUTO_DRAIN_STOP_CONFIRM} The pull drain ${live.pullRunId} on this replica is stopped too; its admitted leaves stay claimed by their owner.`
      : autoOpen ? AUTO_DRAIN_STOP_CONFIRM : PULL_DRAIN_STOP_CONFIRM;
    const description = autoOpen
      ? "Stop starting new tasks in this window. Started tasks keep running; completed results go to their owner."
      : "Stop starting new tasks on this replica. Started tasks keep running; completed results go to their owner.";
    return { label: "Stop", busy: "Stopping…", aria: "Stop admissions", confirm, description };
  }
  const stoppedBy = (stop) => (stop?.actor ? ` (by ${stop.actor})` : "");
  const stopped = [];
  if (live.runId) stopped.push(`${live.runId}${stoppedBy(live.stop)}`);
  if (live.pullRunId) stopped.push(`pull drain ${live.pullRunId}${stoppedBy(live.pullStop)}`);
  const already = stopped.length
    ? `Admissions are already stopped for ${stopped.join(" and ")}. `
    : "No auto-delivery window is live. ";
  return { label: "Send pending results", busy: "Sending…", aria: "Send pending task results", confirm: AUTO_DRAIN_SETTLE_CONFIRM, description: `${already}Send completed task results to their owner.` };
}

// The outcome word for the admissions half of a stop result.
function autoDrainStopHeadline(outcome) {
  if (outcome === "idle") return "No auto-delivery window was live";
  if (outcome === "unchanged") return "Admissions were already stopped";
  if (outcome === "cancelled_queued") return "Queued window cancelled";
  return `Admissions ${outcome ?? "stop requested"}`;
}

export function autoDrainStopButton(payload) {
  const mode = autoDrainStopMode(payload);
  if (mode === "none") return null;
  const key = autoDrainOperationKey(payload, "stop");
  const reasons = autoDrainControlReasons(payload);
  const live = autoDrainLiveWindow(payload);
  const copy = autoDrainStopCopy(payload);
  const pending = pendingOperations.has(key);
  const button = el("button", {
    class: `operation-button drain-stop${autoDrainStopMode(payload) === "settle" ? " settle" : ""}`,
    text: pending ? copy.busy : copy.label,
    "aria-description": reasons.stop || `${copy.description}${autoDrainStopMode(payload) === "settle" ? " (deliver recorded settlements)" : ""}`,
  });
  button.type = "button";
  button.dataset.drainFocus = "stop";
  button.setAttribute("aria-label", pending ? copy.busy : copy.aria);
  button.disabled = Boolean(reasons.stop) || pending;
  button.addEventListener("click", async () => {
    const visit = autoDrainControlVisit(payload);
    if (!visit.isCurrent() || reasons.stop || pendingOperations.has(key)) return;
    const workspace = autoDrainControlWorkspace(payload);
    const targets = autoDrainStopTargets(live);
    const windowLine = targets.length ? `Window: ${targets.join(" and ")} in workspace "${workspace?.name || workspace?.id}"` : `Workspace "${workspace?.name || workspace?.id}"`;
    if (!window.confirm(`${copy.confirm}\n\n${windowLine}`)) return;
    pendingOperations.add(key);
    feedback("auto-drain-operation-feedback", "pending", autoDrainStopMode(payload) === "stop" ? `Stopping admissions for ${targets.join(" and ")}…` : "Sending completed task results…");
    drainControlCallbacks.render(payload);
    try {
      const result = autoDrainControlScope(payload)
        ? await requestJson("/api/workflows/auto/stop", "POST", {}, visit)
        : await postJson(visit.path("/api/workflows/auto/stop"), {});
      if (!visit.isCurrent()) return;
      const coordinators = Array.isArray(result?.coordinators) ? result.coordinators : [];
      const remaining = coordinators.reduce((sum, change) => sum + (Array.isArray(change?.remaining_children) ? change.remaining_children.length : 0), 0);
      const changes = coordinators.map((change) => `${change?.run_id ?? "(no run id)"}: ${change?.outcome ?? "?"}`).join(", ");
      const settlements = describePullSettlements(result?.pull_settlements);
      const headline = [
        autoDrainStopHeadline(result?.outcome),
        changes ? `(${changes})` : "",
        remaining > 0 ? `· ${remaining} admitted worker${remaining === 1 ? "" : "s"} still running.` : ".",
      ].filter(Boolean).join(" ");
      // A settlement that did not reach its owner is not a plain success: the
      // stop happened, but the operator still has something to wait out or do.
      feedback(
        "auto-drain-operation-feedback",
        settlements.attention ? "error" : "success",
        settlements.text ? `${headline} Settlements: ${settlements.text}.` : headline,
      );
      await refreshDrainAfterAction();
    } catch (error) {
      if (visit.isCurrent()) feedback("auto-drain-operation-feedback", "error", writeFailureText(error, `${copy.label === "Stop" ? "Stopping admissions" : "Settling"} failed: ${error.message}`));
    } finally {
      pendingOperations.delete(key);
      if (operationsState.lastAutoDrain) drainControlCallbacks.render(operationsState.lastAutoDrain);
    }
  });
  return mode === "stop"
    ? el("div", { class: "drain-stop-control" }, [button, pinnedInfoHint(copy.description)])
    : button;
}

// A refusal stays visible. Settle mode keeps its guidance; an available Stop
// explains itself in the focusable hint beside the button.
export function autoDrainStopNote(payload) {
  const mode = autoDrainStopMode(payload);
  if (mode === "none") return null;
  const reasons = autoDrainControlReasons(payload);
  if (mode === "stop" && !reasons.stop) return null;
  return el("div", {
    class: reasons.stop ? "operation-control-note drain-stop-note disabled-reason" : "operation-control-note drain-stop-note",
    text: reasons.stop || autoDrainStopCopy(payload).description,
  });
}

// The Tasks dock's Start card: window length, parallel tasks and admission
// control, then what happens after a task ships (completion, proposed tasks,
// auto-fix, review). Each choice explains itself in an info hint beside its
// label; a switch's refusal leads its hint, which turns amber, and Start's
// refusal is visible text in the footer.
// A sunk footer sums the window up, warns when a throttle will hold its
// admissions, and holds Start.
// The fold lives on the card, which polls do not rebuild, so an open form stays open.
function wireDrainStartToggle(card) {
  const toggle = $("auto-drain-start-toggle");
  if (!toggle || toggle.dataset.wired) return;
  toggle.dataset.wired = "true";
  toggle.addEventListener("click", () => {
    toggle.setAttribute("aria-expanded", String(card.classList.toggle("drain-start-open")));
  });
}

export function renderAutoDrainStart(payload, reasons) {
  const card = $("auto-drain-quick-start");
  const body = $("auto-drain-quick-start-body");
  if (!card || !body) return;
  // A number input hides an unfinished exponent from its value property.
  // Keep that editor itself across a repaint of the same visit so its text
  // and badInput state survive until the operator corrects or clears it.
  const oldInput = body.querySelector("#auto-drain-concurrency");
  const visitKey = autoDrainOperationKey(payload, "editor");
  const retainedInput = oldInput?.validity.badInput && oldInput.dataset.drainVisit === visitKey ? oldInput : null;
  body.textContent = "";
  const scope = autoDrainControlScope(payload);
  card.hidden = Boolean(reasons.submit) && !scope;
  const title = $("auto-drain-quick-start-title");
  const pullTitle = scope && drainCheckout(payload).replica ? `Start pulling on ${scope.hostName}` : "";
  if (title) title.textContent = pullTitle || "Start a window";
  const toggle = $("auto-drain-start-toggle");
  if (toggle) toggle.textContent = pullTitle || "Start another window";
  if (card.hidden) return;
  const { phase, pulling } = autoDrainPhase(payload);
  card.classList.toggle("drain-start-live", pulling || phase !== "idle");
  wireDrainStartToggle(card);
  const counts = autoDrainCounts(payload);
  const sub = $("auto-drain-quick-start-sub");
  // A phone shows no count of nothing.
  if (sub) sub.textContent = [[counts.eligible, "eligible now"], [counts.waiting, "waiting"]]
    .filter(([count]) => count > 0 || !phoneRows.matches)
    .map(([count, word]) => `${count} ${word}`).join(" · ");
  // The duration field, the concurrency field and the Start button are built
  // apart but depend on each other; they meet here.
  const form = {};
  body.append(
    autoDrainDurationControl(payload, form),
    form.durationProblem,
    autoDrainConcurrencyControl(payload, form, retainedInput),
    form.problem,
    autoDrainCompletionControl(payload, reasons),
    autoDrainApproveControl(payload, reasons),
    autoDrainAutoFixControl(payload, reasons),
    autoDrainReviewControl(payload, reasons),
    autoDrainStartFoot(payload, form),
  );
  form.concurrencyInput.dataset.drainVisit = visitKey;
  revealDockStart();
}

function autoDrainStartFoot(payload, form) {
  const pull = drainCheckout(payload, selectedWorkspace()?.id).replica;
  const hold = autoDrainAdmissionHold(payload.capacity || {}, { pull });
  const held = hold
    ? el("p", { class: "drain-start-held" }, [
      el("span", { class: "drain-banner-icon small", "aria-hidden": "true" }),
      el("span", { text: hold.summary }),
    ])
    : null;
  return el("div", { class: "drain-start-foot" }, [held, drainFieldRefusal(autoDrainStartRefusal(payload)), autoDrainStartButton(payload, form)]);
}
