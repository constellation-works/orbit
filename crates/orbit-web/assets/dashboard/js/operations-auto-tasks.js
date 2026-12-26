// Auto-task operations [ORB-10876].

import { el, fetchJson, getHost, getWorkspace, pinnedInfoHint, postJson, requestPanel, statusPill, relativeTime } from './common.js';
import { conditionStateLabel, renderAutomation, renderCondition } from './automation.js';
import { openAutoTaskCreate } from './auto-task-create.js';
import { holdRowFocus, listPair, listRow, openListRow, phoneRows } from './list-row.js';
import { autoTaskDraft, autoTaskScheduleEditor, closeEditors, editingIn, editorObserved, isOpen, openEditor, scheduleEditButton } from './schedule-editor.js';

import {
  $,
  actionReason,
  clockHm,
  cronDraftText,
  cronText,
  explainUnavailable,
  feedback,
  field,
  inactivePluginGroup,
  inactivePluginToggle,
  lastMintedText,
  nextEvaluationText,
  noteCronZone,
  operationCell,
  operationColumns,
  operationDetails,
  operationGroup,
  operationStat,
  operationSwitch,
  operationsState,
  orbitDefaultBadge,
  pendingOperations,
  registerOperationsReset,
  runOperation,
  selectedWorkspace,
  selectedWorkspaceName,
  selectionSnapshot,
  setRailSubtabCount,
  taskLink,
  time,
  whenCell,
  withInactivePlugins,
  workspaceReadOnlyReason,
  workspaceSelectionReason
} from './operations-shared.js';
import { jobIdFromTarget } from './operations-routines.js';

const UNCONDITIONAL_MINT_WARNING = "Manual mint ignores this definition's schedule, enabled flag, and scheduler dedupe policy.";

// ---------------------------------------------------------------------------
// Auto-tasks
// Presentation bound for the definition list: each group initially renders
// at most this many rows. The filter and the per-group reveal below make
// every definition reachable without rendering all of them.
const AUTO_TASK_GROUP_LIMIT = 8;
let autoTaskFilterQuery = "";
const autoTaskRevealedGroups = new Set();
const autoTaskDeleteStates = new Map();

function createAutoTaskDeleteState() {
  return { reason: "", error: "", openTasks: null, paint: null };
}

function clearAutoTaskDeleteState(key, expectedState = null) {
  const current = autoTaskDeleteStates.get(key);
  if (!current || (expectedState && current !== expectedState)) return false;
  current.paint = null;
  autoTaskDeleteStates.delete(key);
  return true;
}

registerOperationsReset(() => {
  $("auto-task-create-dialog")?.remove();
  $("auto-task-create-action")?.replaceChildren();
  closeEditors("auto-task");
  autoTaskFilterQuery = "";
  autoTaskRevealedGroups.clear();
  for (const state of autoTaskDeleteStates.values()) state.paint = null;
  autoTaskDeleteStates.clear();
  // The rail count is the left workspace's until this one's read lands.
  setRailSubtabCount("rail-count-ops-auto-tasks", "");
});

function autoTaskMatchesFilter(definition, query) {
  if (!query) return true;
  const haystack = [
    definition.name,
    definition.template_summary,
    definition.template?.title,
    definition.schedule_summary,
  ].filter(Boolean).join(" ").toLowerCase();
  return haystack.includes(query);
}

// A phone row keeps an open editor or delete confirmation inside
// `.list-row-detail`, and that panel is `[hidden]` while the row is collapsed.
// List controls follow what is on screen, as Routines do for a trigger editor.
function autoTaskNodeVisible(node, root) {
  for (let parent = node.parentElement; parent && parent !== root; parent = parent.parentElement) {
    if (parent.matches("details:not([open]), [hidden]")) return false;
  }
  return true;
}

function autoTaskDraftVisible(root = $("auto-tasks-body")) {
  if (!root) return false;
  const shown = (selector) => [...root.querySelectorAll(selector)].some((node) => autoTaskNodeVisible(node, root));
  return (editingIn("auto-task") && shown(".schedule-editor"))
    || (autoTaskDeleteStates.size > 0 && shown(".auto-task-delete-confirm"));
}

function autoTaskDraftOpen() {
  return autoTaskDraftVisible();
}

function syncAutoTaskListControls() {
  const blocked = autoTaskDraftVisible();
  const payload = operationsState.lastAutoTasks;
  if (payload) renderCreateAction(payload);
  const input = $("auto-tasks-filter-input");
  if (input) {
    input.disabled = blocked;
    input.title = blocked ? "Close the open editor or confirmation to filter" : "";
  }
  const clear = input?.closest(".auto-tasks-filter")?.querySelector("button");
  if (clear) clear.disabled = blocked;
  const body = $("auto-tasks-body");
  if (!body) return;
  for (const button of body.querySelectorAll(".auto-tasks-reveal")) button.disabled = blocked;
}

// The row toggle flips `[hidden]` in its own click handler before this bubbles.
let autoTaskRowToggleBound = false;
function bindAutoTaskRowToggle(body) {
  if (autoTaskRowToggleBound) return;
  autoTaskRowToggleBound = true;
  body.addEventListener("click", (event) => {
    if (event.target.closest(".list-row-toggle")) syncAutoTaskListControls();
  });
}

function renderCreateAction(payload) {
  const action = $("auto-task-create-action");
  if (!action) return;
  const reason = actionReason(payload, "auto_task_create");
  const draftOpen = autoTaskDraftOpen();
  const unavailableReason = reason || (draftOpen ? "Close the open editor or confirmation before creating an auto-task" : "");
  const previous = $("auto-task-create-button");
  if (previous && (previous.getAttribute("aria-description") || "") === unavailableReason) return;
  const selection = selectionSnapshot();
  const button = el("button", {
    id: "auto-task-create-button",
    class: "operation-button primary",
    type: "button",
    text: "Create",
    "aria-label": "Create auto-task",
  });
  button.disabled = Boolean(unavailableReason);
  button.setAttribute("aria-description", unavailableReason);
  button.addEventListener("click", () => {
    if (!selection.current() || $("auto-task-create-dialog") || autoTaskDraftOpen()) return;
    openAutoTaskCreate({
      selection,
      onClose: () => $("auto-task-create-button")?.focus(),
      onCreated: async (definition) => {
        autoTaskFilterQuery = definition.name;
        const message = [`Created ${definition.name}.`, ...(definition.warnings || [])].join(" ");
        feedback("auto-task-operation-feedback", "success", message);
        try {
          await fetchAndRenderAutoTasks({ force: true });
        } catch (failure) {
          if (selection.current()) {
            feedback("auto-task-operation-feedback", "error", `${message} List refresh failed: ${failure.message}`);
          }
        }
      },
    });
  });
  action.replaceChildren(explainUnavailable(button, unavailableReason));
}

function autoTaskFilterBar(payload, total, matched, visible) {
  const query = autoTaskFilterQuery.trim();
  const input = el("input", {
    class: "auto-tasks-filter-input",
    type: "search",
    "aria-label": "Filter auto-task definitions by name",
  });
  input.id = "auto-tasks-filter-input";
  if (autoTaskDraftOpen()) { input.disabled = true; input.title = "Close the open editor or confirmation to filter"; }
  input.value = autoTaskFilterQuery;
  input.placeholder = "Filter definitions by name…";
  input.addEventListener("input", () => {
    autoTaskFilterQuery = input.value;
    renderAutoTasks(payload);
  });
  const status = phoneRows.matches && !query ? null : el("span", {
    class: "auto-tasks-filter-status",
    text: query
      ? `${matched} of ${total} definitions match the filter`
      : `Showing ${visible} of ${total} definitions`,
    role: "status",
    "aria-live": "polite",
  });
  const children = status ? [input, status] : [input];
  if (query) {
    const clear = el("button", { class: "operation-button secondary", text: "Clear filter" });
    clear.type = "button";
    if (autoTaskDraftOpen()) clear.disabled = true;
    clear.addEventListener("click", () => {
      autoTaskFilterQuery = "";
      renderAutoTasks(payload);
      const nextInput = $("auto-tasks-filter-input");
      if (nextInput) {
        nextInput.focus({ preventScroll: true });
        const end = nextInput.value.length;
        try { nextInput.setSelectionRange(end, end); } catch { /* search inputs may not support selection */ }
      }
    });
    children.push(clear);
  }
  return el("div", { class: "auto-tasks-filter" }, children);
}

function autoTaskGroupReveal(payload, title, matchedCount, visibleCount) {
  if (matchedCount <= AUTO_TASK_GROUP_LIMIT) return null;
  const revealed = autoTaskRevealedGroups.has(title);
  const button = el("button", {
    class: "operation-button secondary auto-tasks-reveal",
    text: revealed
      ? `Show fewer ${title} definitions`
      : `Show all ${matchedCount} ${title} definitions (${matchedCount - visibleCount} more)`,
  });
  button.type = "button";
  if (autoTaskDraftOpen()) button.disabled = true;
  button.setAttribute("aria-expanded", revealed ? "true" : "false");
  button.addEventListener("click", () => {
    if (revealed) autoTaskRevealedGroups.delete(title);
    else autoTaskRevealedGroups.add(title);
    renderAutoTasks(payload);
  });
  return el("div", { class: "auto-tasks-group-more" }, [button]);
}


function lastEvaluationText(definition) {
  const evaluation = definition.last_evaluation;
  const pass = definition.condition?.last_pass;
  if (!evaluation && pass?.at) return `${time(pass.at)} · ${pass.matched} matched, ${pass.fired} fired`;
  if (!evaluation) return "Never evaluated";
  if (evaluation.kind === "fired") {
    const task = evaluation.last_task_id ? ` · ${evaluation.last_task_id}` : "";
    return `${time(evaluation.last_fired_at || evaluation.last_slot)}${task}`;
  }
  return `Baselined ${time(evaluation.baseline_at)}; no fire yet`;
}

// Grouping, counts, row state and the switch follow the effective switch.
// The raw `enabled` flag stays the compare-and-set token the toggle posts.
function autoTaskOn(definition) {
  return definition.effective_enabled ?? Boolean(definition.enabled);
}

// A held slot is an enabled skip-if-open definition whose open instance makes
// the scheduler skip the due slot. Disabled definitions never hold: the
// scheduler returns disabled before due/dedupe checks, and an always-fire
// definition mints again only while enabled.
function heldByOpenInstance(definition) {
  return Boolean(definition.open_duplicate) && definition.dedupe !== "always" && autoTaskOn(definition);
}

function autoTaskToggleButton(payload, definition) {
  const selection = selectionSnapshot();
  const on = autoTaskOn(definition);
  const nextEnabled = !on;
  const key = `auto-task-toggle:${selection.workspace}:${definition.name}`;
  const reason = actionReason(payload, "auto_task_toggle");
  const verb = nextEnabled ? "Enable" : "Disable";
  const pending = pendingOperations.has(key);
  const button = operationSwitch({
    name: `Auto-task: ${definition.name}`,
    on,
    text: pending ? "Pending…" : verb,
    pending,
    reason: reason || "",
  });
  if (!reason) button.setAttribute("aria-description", `${verb} ${definition.name}`);
  button.addEventListener("click", () => {
    if (reason || !selection.current() || pendingOperations.has(key)) return;
    const workspace = selectedWorkspace();
    const summary = definition.template_summary || definition.template?.title || definition.name;
    if (!window.confirm(`${verb} auto-task "${definition.name}" in workspace "${workspace?.name || workspace?.id}"?\n\nTarget: ${summary}\nThis writes the definition's enabled field.`)) return;
    return runOperation({
      selection, key, feedbackId: "auto-task-operation-feedback",
      pending: `${verb} ${definition.name}…`, failure: "Auto-task change failed",
      render: () => { if (operationsState.lastAutoTasks) renderAutoTasks(operationsState.lastAutoTasks); },
      request: () => postJson("/api/auto-tasks/toggle", {
        name: definition.name, expected_enabled: definition.enabled, enabled: nextEnabled,
      }),
      refresh: fetchAndRenderAutoTasks,
      success: (result) => `${result.message}: ${definition.name}.`,
    });
  });
  return explainUnavailable(button, reason);
}

function autoTaskMintButton(payload, definition) {
  const selection = selectionSnapshot();
  const key = `auto-task-mint:${selection.workspace}:${definition.name}`;
  const reason = actionReason(payload, "auto_task_mint");
  const button = el("button", {
    class: "operation-button secondary",
    text: pendingOperations.has(key) ? "Pending…" : "Mint now",
    "aria-description": reason || "Mint one task now, ignoring schedule, enabled, and dedupe",
  });
  button.type = "button";
  button.disabled = Boolean(reason) || pendingOperations.has(key);
  button.addEventListener("click", async () => {
    if (reason || !selection.current() || pendingOperations.has(key)) return;
    const workspace = selectedWorkspace();
    const template = definition.template || {};
    const duplicateLine = definition.may_create_open_duplicate
      ? "An open instance already exists; this will create another open task."
      : "No open instance is currently tagged for this definition.";
    const confirmText = [
      `Mint auto-task "${definition.name}" now in workspace "${workspace?.name || workspace?.id}"?`,
      "",
      `Resulting task: ${definition.template_summary || template.title || definition.name}`,
      `Crew: ${template.crew || "none"} · Status: ${template.status || "backlog"} · Priority: ${template.priority || "medium"}`,
      "",
      `WARNING: ${payload.unconditional_mint_warning || UNCONDITIONAL_MINT_WARNING}`,
      duplicateLine,
    ].join("\n");
    if (!window.confirm(confirmText)) return;
    return runOperation({
      selection, key, feedbackId: "auto-task-operation-feedback",
      pending: `Minting ${definition.name} now…`, failure: "Manual mint failed",
      render: () => { if (operationsState.lastAutoTasks) renderAutoTasks(operationsState.lastAutoTasks); },
      request: () => postJson("/api/auto-tasks/mint", {
        name: definition.name, acknowledge_unconditional: true,
      }),
      refresh: fetchAndRenderAutoTasks,
      success: (result) => `${result.message}. Task created; no delivery was started.`,
    });
  });
  return explainUnavailable(button, reason);
}

function autoTaskTrigger(definition) {
  const schedule = definition.schedule || {};
  if (schedule.deliveries != null || schedule.deliveries_landed || /deliver/i.test(definition.schedule_summary || "")) return "delivery";
  return "schedule";
}

function autoTaskBadge(text, tone) {
  return el("span", { class: "badge mono", "data-tone": tone, text, title: text });
}

function autoTaskRowKey(definition) {
  return `auto-task:${getWorkspace()}:${definition.name}`;
}

function autoTaskEditKey(definition) {
  return `auto-task-schedule:${getWorkspace()}:${definition.name}`;
}

function autoTaskEditButton(payload, definition) {
  const key = autoTaskEditKey(definition);
  return scheduleEditButton({
    key,
    label: `${definition.name} schedule`,
    reason: definition.plugin_inactive ? "Seeded by a plugin that is off here" : actionReason(payload, "auto_task_schedule"),
    onOpen: () => {
      openEditor(key, "auto-task", autoTaskDraft(definition.schedule), { schedule: definition.schedule });
      renderAutoTasks(operationsState.lastAutoTasks || payload, { force: true });
    },
  });
}

function autoTaskEditor(definition) {
  const key = autoTaskEditKey(definition);
  if (!isOpen(key)) return null;
  const selection = selectionSnapshot();
  return autoTaskScheduleEditor({
    key,
    definition,
    cronPreview: (cron) => cronDraftText(cron, definition.schedule?.cron, definition.next_evaluation?.at),
    save: (schedule) => {
      const observed = editorObserved(key);
      return postJson("/api/auto-tasks/schedule", {
        name: definition.name, expected_schedule: observed ? observed.schedule : definition.schedule, schedule,
      }).then((result) => {
        if (selection.current()) feedback("auto-task-operation-feedback", "success", `${result.message}: ${definition.name}.`);
        return result;
      });
    },
    onClose: (saved) => {
      if (saved) fetchAndRenderAutoTasks()?.catch?.(() => {});
      else if (operationsState.lastAutoTasks) renderAutoTasks(operationsState.lastAutoTasks, { force: true });
    },
  });
}

function autoTaskDeleteKey(definition) {
  return `auto-task-delete:${getWorkspace()}:${definition.name}`;
}

function syncAutoTaskDeleteButton(key) {
  const body = $("auto-tasks-body");
  if (!body) return;
  const pending = pendingOperations.has(key);
  for (const button of body.querySelectorAll("[data-auto-task-delete-key]")) {
    if (button.dataset.autoTaskDeleteKey !== key) continue;
    button.textContent = pending ? "Pending…" : "Delete";
    button.disabled = Boolean(button.dataset.unavailable) || pending;
  }
}

function autoTaskDeleteButton(payload, definition) {
  const selection = selectionSnapshot();
  const key = autoTaskDeleteKey(definition);
  const reason = actionReason(payload, "auto_task_delete");
  const pending = pendingOperations.has(key);
  const button = el("button", {
    class: "operation-button danger",
    text: pending ? "Pending…" : "Delete",
    "aria-description": reason || `Delete ${definition.name}`,
    "aria-label": `Delete auto-task ${definition.name}`,
  });
  button.type = "button";
  button.dataset.autoTaskDeleteKey = key;
  if (reason) button.dataset.unavailable = "1";
  button.disabled = Boolean(reason) || pending;
  button.addEventListener("click", () => {
    if (reason || !selection.current() || pendingOperations.has(key)) return;
    for (const [openKey, openState] of autoTaskDeleteStates) {
      if (openKey !== key && !pendingOperations.has(openKey)) clearAutoTaskDeleteState(openKey, openState);
    }
    if (!autoTaskDeleteStates.has(key)) {
      autoTaskDeleteStates.set(key, createAutoTaskDeleteState());
    }
    renderAutoTasks(operationsState.lastAutoTasks || payload, { force: true });
  });
  return explainUnavailable(button, reason);
}

function autoTaskDeletePlace() {
  const workspace = selectedWorkspace();
  const workspaceLabel = workspace?.name || workspace?.id || getWorkspace();
  const host = getHost();
  const parts = [workspaceLabel, host ? `on ${host}` : ""].filter(Boolean);
  return parts.length ? ` in ${parts.join(" ")}` : "";
}

function autoTaskDeleteConfirm(definition) {
  const key = autoTaskDeleteKey(definition);
  const state = autoTaskDeleteStates.get(key);
  if (!state) return null;
  const selection = selectionSnapshot();
  const panel = el("div", {
    class: "auto-task-delete-confirm",
    role: "group",
    "aria-label": `Delete ${definition.name}`,
  });
  panel.dataset.formKey = key;
  const reasonInput = el("textarea", { class: "schedule-input", "aria-label": "Reason (optional)" });
  reasonInput.rows = 2;
  reasonInput.placeholder = "Why this definition is being deleted";
  reasonInput.value = state.reason;
  reasonInput.addEventListener("input", () => {
    state.reason = reasonInput.value;
  });
  const error = el("p", { class: "schedule-error", role: "alert" });
  const refusal = el("div", { class: "auto-task-delete-refusal" });
  const confirm = el("button", { class: "operation-button danger", text: "Delete" });
  confirm.type = "button";
  const cancel = el("button", { class: "operation-button secondary", text: "Cancel" });
  cancel.type = "button";

  const submit = async (force) => {
    if (!selection.current() || pendingOperations.has(key) || autoTaskDeleteStates.get(key) !== state) return;
    const reason = state.reason.trim();
    pendingOperations.add(key);
    state.error = "";
    state.openTasks = null;
    state.paint?.();
    feedback("auto-task-operation-feedback", "pending", `Deleting ${definition.name}…`);
    try {
      const result = await postJson("/api/auto-tasks/delete", {
        name: definition.name,
        reason: reason || null,
        force,
      });
      pendingOperations.delete(key);
      if (!selection.current() || autoTaskDeleteStates.get(key) !== state) return;
      clearAutoTaskDeleteState(key, state);
      feedback("auto-task-operation-feedback", "success", result.message || `Deleted ${definition.name}.`);
      try {
        await fetchAndRenderAutoTasks();
      } catch (refreshError) {
        if (!selection.current()) return;
        feedback("auto-task-operation-feedback", "error", `${result.message || "Deleted."} Refresh failed: ${refreshError.message}`);
        if (operationsState.lastAutoTasks) renderAutoTasks(operationsState.lastAutoTasks, { force: true });
      }
    } catch (failure) {
      pendingOperations.delete(key);
      if (!selection.current() || autoTaskDeleteStates.get(key) !== state) return;
      const openTasks = failure.code === "open_minted_tasks" && Array.isArray(failure.body?.open_tasks)
        ? failure.body.open_tasks.filter(Boolean).map(String)
        : null;
      if (openTasks && openTasks.length) {
        state.error = "";
        state.openTasks = openTasks;
        state.paint?.();
        feedback("auto-task-operation-feedback", "error", failure.message || "Delete refused while a minted task is open");
        return;
      }
      state.openTasks = null;
      state.error = failure.message || "Delete failed";
      state.paint?.();
      feedback("auto-task-operation-feedback", "error", state.error);
    } finally {
      pendingOperations.delete(key);
      syncAutoTaskDeleteButton(key);
    }
  };

  // Each rebuild owns a new panel, while the reason, error and refusal live in
  // `state`. Retargeting `state.paint` here ensures an in-flight delete settles
  // into the live panel rather than a detached node from before a repaint.
  const paint = () => {
    const busy = pendingOperations.has(key);
    const hasOpenTasks = Array.isArray(state.openTasks) && state.openTasks.length > 0;
    const hasError = !hasOpenTasks && Boolean(state.error);
    error.hidden = !hasError;
    error.textContent = hasError ? state.error : "";
    refusal.hidden = !hasOpenTasks;
    refusal.replaceChildren();
    if (hasOpenTasks) {
      refusal.setAttribute("role", "alert");
      refusal.append(el("p", {
        text: `${definition.name} still has open minted tasks. Delete removes the definition while those tasks stay open.`,
      }));
      const list = el("ul", { class: "auto-task-delete-open-tasks" });
      for (const id of state.openTasks) list.append(el("li", {}, [taskLink(id, selection.workspace)]));
      refusal.append(list);
      const anyway = el("button", { class: "operation-button danger", text: "Delete anyway" });
      anyway.type = "button";
      anyway.disabled = busy;
      anyway.addEventListener("click", () => submit(true));
      refusal.append(anyway);
    } else {
      refusal.removeAttribute("role");
    }
    reasonInput.disabled = busy;
    confirm.disabled = busy;
    cancel.disabled = busy;
    syncAutoTaskDeleteButton(key);
  };

  confirm.addEventListener("click", () => submit(false));
  cancel.addEventListener("click", () => {
    if (pendingOperations.has(key)) return;
    clearAutoTaskDeleteState(key, state);
    if (operationsState.lastAutoTasks) renderAutoTasks(operationsState.lastAutoTasks, { force: true });
  });
  panel.append(
    el("p", { class: "schedule-editor-head" }, [
      el("span", { text: "Delete " }),
      el("strong", { text: definition.name }),
      el("span", { text: `${autoTaskDeletePlace()}?` }),
    ]),
    el("p", {
      class: "schedule-note",
      text: "Deletion removes this definition and its schedule state. A shipped default will not be reseeded.",
    }),
    el("label", { class: "schedule-field" }, [
      el("span", { class: "schedule-field-label", text: "Reason (optional)" }),
      reasonInput,
    ]),
    error,
    refusal,
    el("div", { class: "schedule-editor-controls" }, [confirm, cancel]),
  );
  state.paint = paint;
  paint();
  return panel;
}

// Put the focus in a delete confirmation's reason field once it is on screen,
// unless the reader is already in a form, whose control must keep it.
function focusDeleteReason(confirm) {
  const reason = confirm.querySelector("textarea");
  if (!reason) return;
  requestAnimationFrame(() => {
    if (!reason.isConnected || reason.disabled || !reason.checkVisibility() || document.activeElement?.closest("[data-form-key]")) return;
    reason.focus({ preventScroll: true });
  });
}

function autoTaskRow(payload, definition, workspaceId) {
  const on = autoTaskOn(definition);
  const state = on ? "enabled" : "disabled";
  const detailsKey = `auto-task:${definition.name}`;
  const template = definition.template || {};
  const duplicate = definition.open_duplicate ? "Yes — mint will create another" : "No";
  const held = heldByOpenInstance(definition);
  const schedulerId = definition.last_evaluation?.last_task_id;
  const mintSource = definition.last_minted_task_id && schedulerId && definition.last_minted_task_id !== schedulerId
    ? "manual mint"
    : schedulerId ? "scheduler" : "";
  const lastMinted = definition.last_minted_task_id
    ? [
      el("span", { class: "operation-cell-main operation-outcome" }, [
        taskLink(definition.last_minted_task_id, workspaceId),
        definition.last_minted_task_status ? statusPill(definition.last_minted_task_status) : null,
      ].filter(Boolean)),
      el("span", { class: `operation-cell-sub${held ? " warn" : ""}`, text: definition.open_duplicate
        ? (held ? "still open · scheduler will skip" : on ? "still open · next due slot mints another" : "still open · paused, no scheduled mint")
        : mintSource === "manual mint" ? mintSource : [mintSource, relativeTime(definition.last_evaluation?.last_fired_at)].filter(Boolean).join(" · "),
      title: mintSource === "manual mint" ? "" : definition.last_evaluation?.last_fired_at ? time(definition.last_evaluation.last_fired_at) : "" }),
    ]
    : [el("span", { class: "operation-cell-main muted", text: lastEvaluationText(definition) })];
  const schedule = definition.schedule || {};
  const cronLabel = schedule.cron ? cronText(schedule.cron, definition.next_evaluation?.at) : null;
  const minutes = schedule.every_minutes;
  let scheduleLabel = definition.schedule_summary || "—";
  if (Number.isInteger(minutes) && minutes > 0) {
    const unit = minutes % 1440 === 0 ? [1440, "day"] : minutes % 60 === 0 ? [60, "hour"] : null;
    if (unit) {
      const count = minutes / unit[0];
      scheduleLabel = scheduleLabel.replace(/^every \d+ minutes?\b/, `every ${count} ${unit[1]}${count === 1 ? "" : "s"}`);
    }
  }
  const next = definition.next_evaluation;
  const triggerSub = [schedule.cron && cronLabel !== schedule.cron ? schedule.cron : null, definition.condition ? conditionStateLabel(definition.condition) : null, definition.dedupe === "always" ? "always fire" : "skip if open"].filter(Boolean).join(" · ");
  const templateText = [template.crew && `crew ${template.crew}`, template.priority && `priority ${template.priority}`, template.complexity && `complexity ${template.complexity}`, `→ ${template.status || "backlog"}`].filter(Boolean).join(" · ");
  if (phoneRows.matches) {
    return autoTaskPhoneRow(payload, definition, { on, cronLabel, scheduleLabel, triggerSub, templateText, lastMinted, duplicate });
  }
  const nextCell = next?.state === "scheduled" && next.at
    ? whenCell("Next mint", next.at)
    : operationCell("Next mint", [el("span", { class: `operation-cell-main${on ? "" : " muted"}`, text: nextEvaluationText(next, null, definition.schedule) })]);
  const card = el("article", { class: `operation-row auto-task-card ${state}` });
  card.append(
    el("div", { class: "operation-row-head" }, [
      operationCell("", [autoTaskToggleButton(payload, definition)], "operation-cell-control"),
      operationCell("Definition", [
        el("div", { class: "operation-identity" }, [
          el("strong", { text: definition.name }),
          definition.condition?.stall ? el("span", { class: "operation-state blocked", text: "stalled" }) : null,
        ]),
        el("span", { class: "operation-cell-sub operation-chips" }, [
          definition.orbit_default ? orbitDefaultBadge() : null,
          template.crew ? autoTaskBadge(template.crew, "accent") : null,
          template.priority ? autoTaskBadge(template.priority) : null,
        ].filter(Boolean)),
      ], "operation-cell-identity"),
      operationCell("Trigger", [
        el("span", { class: "operation-cell-main", text: cronLabel || scheduleLabel }),
        el("span", { class: "operation-cell-sub", text: triggerSub }),
        autoTaskEditButton(payload, definition),
      ]),
      nextCell,
      operationCell("Last minted", lastMinted),
      operationCell("", [
        el("div", { class: "auto-task-actions" }, [
          autoTaskMintButton(payload, definition),
          autoTaskDeleteButton(payload, definition),
        ]),
      ], "operation-cell-action"),
    ]),
    operationDetails(detailsKey, [
      el("div", { class: "operation-target mono", text: definition.template_summary || template.title || "" }),
      el("div", { class: "operation-grid" }, [
        field("Schedule", scheduleLabel),
        field("Dedupe", definition.dedupe === "always" ? "always fire" : "skip if open"),
        field("Last scheduler evaluation", lastEvaluationText(definition)),
        field("Last minted task", lastMintedText(definition)),
        field("Next evaluation", nextEvaluationText(definition.next_evaluation, null, definition.schedule)),
        field("Open duplicate", duplicate),
        field("Template", templateText),
      ]),
      renderAutomation(definition.automation, `${detailsKey}:automation`, { kind: "auto-task", name: definition.name, workspace: getWorkspace() }),
      renderCondition(definition.condition, `${detailsKey}:condition`, { kind: "auto-task", name: definition.name }),
      definition.description ? el("p", { class: "operation-description", text: definition.description }) : null,
      el("p", {
        class: "operation-control-note operation-mint-warning",
        text: payload.unconditional_mint_warning || UNCONDITIONAL_MINT_WARNING,
      }),
    ]),
  );
  const editor = autoTaskEditor(definition);
  if (editor) card.insertBefore(editor, card.lastChild);
  const confirm = autoTaskDeleteConfirm(definition);
  if (confirm) {
    card.insertBefore(confirm, card.lastChild);
    focusDeleteReason(confirm);
  }
  return card;
}

// What stands at the right of a row: when the definition next mints, unless it
// will not, because it is off or stalled.
function nextMintFigure(definition, on) {
  if (!on) return el("span", { class: "muted", text: "off" });
  if (definition.condition?.stall) return el("span", { class: "list-row-failed", text: "stalled" });
  const next = definition.next_evaluation;
  if (next?.state === "scheduled" && next.at) return relativeTime(next.at);
  return (next?.state || "").replaceAll("_", " ");
}

// The phone form of a definition: name and next mint, then trigger, priority and
// `off`. Everything the wide row and its Details hold is in the opened row.
function autoTaskPhoneRow(payload, definition, { on, cronLabel, scheduleLabel, triggerSub, templateText, lastMinted, duplicate }) {
  const detailsKey = `auto-task:${definition.name}`;
  const template = definition.template || {};
  const next = definition.next_evaluation;
  const stall = definition.condition?.stall;
  const editor = autoTaskEditor(definition);
  const confirm = autoTaskDeleteConfirm(definition);
  if (confirm) focusDeleteReason(confirm);
  const nextMint = on && stall
    ? el("span", { text: "Stalled" })
    : next?.state === "scheduled" && next.at
      ? el("span", { class: "mono", text: `${relativeTime(next.at) || ""} · ${clockHm(next.at)}`, title: time(next.at) })
      : el("span", { text: nextEvaluationText(next, null, definition.schedule) });
  return listRow({
    key: autoTaskRowKey(definition),
    title: definition.name,
    figure: nextMintFigure(definition, on),
    facts: [cronLabel || scheduleLabel, template.priority],
    alert: stall ? el("p", { class: "list-row-alert", text: `Stalled ${time(stall.at)}: ${stall.detail}. Nothing fires until the stall is cleared.` }) : null,
    body: [
      el("div", { class: "list-row-work", text: definition.template_summary || template.title || "" }),
      listPair("Enabled", autoTaskToggleButton(payload, definition)),
      listPair("Trigger", [el("span", { class: "list-row-text", text: [cronLabel || scheduleLabel, triggerSub].filter(Boolean).join(" · ") }), autoTaskEditButton(payload, definition)]),
      editor,
      cronLabel ? listPair("Schedule", el("span", { text: scheduleLabel })) : null,
      listPair("Next mint", nextMint),
      listPair("Last minted", lastMinted),
      listPair("Last check", el("span", { text: lastEvaluationText(definition) })),
      listPair("Open duplicate", el("span", { text: duplicate })),
      listPair("Template", el("span", { text: templateText })),
      definition.orbit_default ? listPair("Source", orbitDefaultBadge()) : null,
      renderAutomation(definition.automation, `${detailsKey}:automation`, { kind: "auto-task", name: definition.name, workspace: getWorkspace() }),
      renderCondition(definition.condition, `${detailsKey}:condition`, { kind: "auto-task", name: definition.name }),
      definition.description ? el("p", { class: "operation-description", text: definition.description }) : null,
      el("p", { class: "operation-control-note operation-mint-warning", text: payload.unconditional_mint_warning || UNCONDITIONAL_MINT_WARNING }),
      el("div", { class: "auto-task-actions" }, [autoTaskMintButton(payload, definition), autoTaskDeleteButton(payload, definition)]),
      confirm,
    ],
  });
}

const AUTO_TASKS_INFO = "Enabled definitions create tasks automatically when their trigger is due. Definitions are stored in .orbit/auto_tasks/ and evaluated on the host sweep clock. Toggle enables or disables a definition; Mint now bypasses its schedule, enabled flag and duplicate checks.";

function ensureAutoTasksHint() {
  const title = document.querySelector("#auto-tasks-panel > header > span:first-child");
  if (!title || document.getElementById("auto-tasks-info-hint")) return;
  const hint = pinnedInfoHint(AUTO_TASKS_INFO, { id: "auto-tasks-info-text", label: "About auto-tasks" });
  hint.id = "auto-tasks-info-hint";
  title.appendChild(hint);
}

// Where the workspace defines an auto_task_scheduler routine, a paused one
// silently stops every scheduled definition, so the pane says so instead of
// leaving "next mint" looking live. Standing prose sits behind the panel's
// header info icon.
export function syncAutoTaskSchedulerNote() {
  ensureAutoTasksHint();
  const note = $("auto-tasks-scheduler-note");
  if (!note) return;
  const workspace = selectedWorkspaceName();
  const scheduler = workspace && operationsState.lastOperations
    ? (operationsState.lastOperations.routines || []).find((routine) => routine.source === workspace && jobIdFromTarget(routine.target) === "auto_task_scheduler_pipeline")
    : null;
  note.textContent = "";
  note.className = "operation-control-note auto-tasks-scheduler-note";
  note.removeAttribute("title");
  if (!scheduler) {
    note.hidden = true;
    return;
  }
  const link = el("a", { class: "operation-run-link operation-routine-link operation-link", text: scheduler.name });
  link.href = "#operations/routines";
  note.hidden = false;
  if (!scheduler.enabled) {
    note.className += " warn";
    note.appendChild(el("span", { text: "The " }));
    note.append(link, el("span", { text: " routine is paused, so scheduled tasks will wait until it resumes." }));
    return;
  }
  note.appendChild(el("span", { text: "Scheduled by " }));
  note.append(link, el("span", { text: ` (${cronText(scheduler.cron, scheduler.next_evaluation?.at || scheduler.next_due)}).` }));
}

// The stats strip counts every open duplicate; only enabled skip-if-open ones
// are held. Paused definitions never mint on schedule.
function openDuplicateNote(duplicates, held, enabledOpen) {
  if (!duplicates) return null;
  if (!held) return enabledOpen ? "always-fire definitions mint again when due" : "paused · no scheduled mint";
  return held === duplicates ? "scheduler skips these slots" : `scheduler skips ${held} of these slots`;
}

export function renderAutoTasks(payload, { force = false } = {}) {
  noteCronZone(payload);
  operationsState.lastAutoTasks = payload;
  const body = $("auto-tasks-body");
  if (!body) return;
  bindAutoTaskRowToggle(body);
  renderCreateAction(payload);
  // A visible schedule editor or delete confirmation holds a draft on screen.
  // Leave those rows alone until it closes. A phone row hides the same draft
  // inside `.list-row-detail[hidden]`; that one is not on screen, so a refresh
  // may repaint and rebuild it from module state. Success clears the
  // confirmation first, so the refresh that follows still repaints.
  if (!force && autoTaskDraftVisible(body)) return;
  const currentFilter = $("auto-tasks-filter-input");
  const preserveFilterFocus = currentFilter && document.activeElement === currentFilter;
  let filterSelection = null;
  if (preserveFilterFocus) {
    try {
      if (currentFilter.selectionStart !== null && currentFilter.selectionEnd !== null) {
        filterSelection = {
          start: currentFilter.selectionStart,
          end: currentFilter.selectionEnd,
          direction: currentFilter.selectionDirection,
        };
      }
    } catch { /* search inputs may not support selection */ }
  }
  const restoreRowFocus = holdRowFocus(body);
  for (const state of autoTaskDeleteStates.values()) state.paint = null;
  body.textContent = "";
  const workspace = selectedWorkspace();
  const readable = Boolean(workspace) && !workspaceSelectionReason();
  const reason = workspaceReadOnlyReason("auto-task definitions are workspace-scoped") || payload.read_only_reason || "";
  const listed = readable ? (payload.definitions || []) : [];
  const definitions = listed.filter((definition) => !definition.plugin_inactive);
  const inactive = listed.filter((definition) => definition.plugin_inactive);
  if (reason) {
    body.appendChild(el("div", { class: "operations-readonly-note", text: reason }));
  }
  if (definitions.length === 0 && inactive.length === 0) {
    body.appendChild(el("div", {
      class: "empty-state",
      text: readable ? "No auto-task definitions are defined by this workspace." : "Select a workspace to list its auto-task definitions.",
    }));
  } else if (definitions.length) {
    const enabled = definitions.filter(autoTaskOn);
    const duplicates = definitions.filter((definition) => definition.open_duplicate).length;
    const held = definitions.filter(heldByOpenInstance).length;
    const enabledOpen = definitions.filter((definition) => definition.open_duplicate && autoTaskOn(definition)).length;
    const nextMint = enabled
      .filter((definition) => !phoneRows.matches || !definition.condition?.stall)
      .map((definition) => definition.next_evaluation?.state === "scheduled" ? new Date(definition.next_evaluation.at || NaN).getTime() : NaN)
      .filter(Number.isFinite)
      .sort((a, b) => a - b)[0];
    // The four figures are one line on a phone.
    body.appendChild(phoneRows.matches
      ? el("p", { class: "operation-control-note auto-tasks-summary-line", text: [
        `${enabled.length} of ${definitions.length} on`,
        nextMint ? `next ${relativeTime(nextMint)}` : null,
        duplicates ? `${duplicates} open duplicate${duplicates === 1 ? "" : "s"}` : null,
      ].filter(Boolean).join(" · ") })
      : el("div", { class: "operation-summary auto-tasks-summary" }, [
        operationStat("", "Definitions", definitions.length),
        operationStat("active", "Enabled", enabled.length),
        operationStat("accent", "Next mint", nextMint ? relativeTime(nextMint) : "—", nextMint ? clockHm(nextMint) : "no scheduled definition"),
        operationStat(held ? "warn" : "", "Open duplicates", duplicates, openDuplicateNote(duplicates, held, enabledOpen)),
      ]));
    const schedulerNote = el("p", { class: "operation-control-note auto-tasks-scheduler-note" });
    schedulerNote.id = "auto-tasks-scheduler-note";
    body.appendChild(schedulerNote);
    const query = autoTaskFilterQuery.trim().toLowerCase();
    const groups = [
      ["active", "On a schedule", "", enabled.filter((definition) => autoTaskTrigger(definition) === "schedule")],
      ["accent", "On delivery", "minted after landed deliveries, not on a clock", enabled.filter((definition) => autoTaskTrigger(definition) === "delivery")],
      ["paused", "Disabled", "kept in the repo, never evaluated", definitions.filter((definition) => !autoTaskOn(definition))],
    ];
    // Filtering reveals every match; without a filter each group is capped
    // and revealed on demand. Summary stats above stay on the full list.
    const presented = groups.map(([tone, title, hint, members]) => {
      const matched = members.filter((definition) => autoTaskMatchesFilter(definition, query));
      const visible = query || autoTaskRevealedGroups.has(title)
        ? matched
        : matched.slice(0, AUTO_TASK_GROUP_LIMIT);
      return { tone, title, hint, members, matched, visible };
    });
    const matchedTotal = presented.reduce((sum, group) => sum + group.matched.length, 0);
    const visibleTotal = presented.reduce((sum, group) => sum + group.visible.length, 0);
    body.appendChild(autoTaskFilterBar(payload, definitions.length, matchedTotal, visibleTotal));
    const columns = ["", "Definition", "Trigger", "Next mint", "Last minted", ""];
    if (query && matchedTotal === 0) {
      body.appendChild(el("div", {
        class: "empty-state",
        text: `No definitions match "${autoTaskFilterQuery.trim()}". Clear the filter to see all ${definitions.length} definitions.`,
      }));
    }
    for (const { tone, title, hint, members, matched, visible } of presented) {
      if (!members.length) continue;
      if (query && !matched.length) continue;
      const count = query ? matched.length : members.length;
      const detail = query
        ? [hint, `${matched.length} of ${members.length} match the filter`].filter(Boolean).join(" · ")
        : matched.length > visible.length
          ? [hint, `showing ${visible.length} of ${members.length}`].filter(Boolean).join(" · ")
          : hint;
      const group = operationGroup(tone, title, count, detail);
      if (visible.length && !phoneRows.matches) group.appendChild(operationColumns(columns));
      for (const definition of visible) group.appendChild(autoTaskRow(payload, definition, workspace.id));
      if (!query) {
        const reveal = autoTaskGroupReveal(payload, title, matched.length, visible.length);
        if (reveal) group.appendChild(reveal);
      }
      body.appendChild(group);
    }
  }
  if (inactive.length) {
    body.appendChild(inactivePluginGroup(inactive.map((definition) => ({ name: definition.name, detail: definition.schedule_summary, reason: definition.skipped_reason })), "minted"));
  }
  if (readable) {
    const toggle = inactivePluginToggle(payload.inactive_plugin_count || 0);
    if (toggle) body.appendChild(toggle);
  }
  syncAutoTaskSchedulerNote();
  const count = $("auto-tasks-count");
  const enabledCount = definitions.filter(autoTaskOn).length;
  if (count) {
    count.textContent = readable ? `${enabledCount} enabled of ${definitions.length} · ${workspace.name}` : "read-only";
    count.title = count.textContent;
  }
  setRailSubtabCount("rail-count-ops-auto-tasks", readable && definitions.length ? `${enabledCount}/${definitions.length}` : "");
  restoreRowFocus();
  if (preserveFilterFocus) {
    const input = $("auto-tasks-filter-input");
    if (input) {
      input.focus({ preventScroll: true });
      if (filterSelection) {
        const length = input.value.length;
        const start = Math.min(filterSelection.start, length);
        const end = Math.min(filterSelection.end, length);
        try { input.setSelectionRange(start, end, filterSelection.direction); } catch { /* search inputs may not support selection */ }
      }
    }
  }
  syncAutoTaskListControls();
}

function openEditedAutoTaskRows(payload) {
  if (!getWorkspace()) return;
  for (const definition of payload.definitions || []) {
    if (isOpen(autoTaskEditKey(definition)) || autoTaskDeleteStates.has(autoTaskDeleteKey(definition))) {
      openListRow(autoTaskRowKey(definition));
    }
  }
}

phoneRows.addEventListener("change", () => {
  if (!operationsState.lastAutoTasks) return;
  if (phoneRows.matches) openEditedAutoTaskRows(operationsState.lastAutoTasks);
  renderAutoTasks(operationsState.lastAutoTasks, { force: true });
});

function operationCountId(bodyId) {
  return bodyId === "clock-body" ? "clock-host" : bodyId.replace("-body", "-count");
}

function loadOperationPanel(bodyId, path, render) {
  return requestPanel(bodyId, path, () => fetchJson(path), render, operationCountId(bodyId));
}

export function fetchAndRenderAutoTasks(options) {
  return loadOperationPanel("auto-tasks-body", withInactivePlugins("/api/auto-tasks"), (payload) => renderAutoTasks(payload, options));
}
