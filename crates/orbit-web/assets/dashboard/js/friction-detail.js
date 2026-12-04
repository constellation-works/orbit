// Orbit dashboard friction detail: the Knowledge tab's detail pane (and its
// one-column accordion twin) laid out like a task's detail. The head carries
// the copyable id, the title, the editable status pill and the friction's own
// tags; the metadata card and the body use the task detail's classes; Resolve
// sits in the sticky action footer.

import { captureWorkspaceVisit, el, formatDateTime, makeCopyButton, patchJson, postJson, syncNodes } from './common.js';
import { buildInlineFieldEditor } from './field-editor.js';
import { TASK_FIELD_EDITORS, markdownView, taskMarkdownPanel } from './task-fields.js';
import { buildStatusSelectCell } from './task-status-controls.js';

// A friction's status set. `open` and `triaged` are the work in flight;
// `resolved` is what the footer's Resolve and the pill's last option both reach.
export const FRICTION_STATUSES = ["open", "triaged", "resolved"];

const TAGS_SPEC = TASK_FIELD_EDITORS.tags;

/* Paint `friction` into `detail`. `ctx`:
     knownTags      the tags the workspace already uses (shown as the editor's hint)
     openTask(id)   open a task from the During task link
     onChanged(id)  a write landed: reselect `id` and reload the list */
export function paintFrictionDetail(detail, friction, ctx) {
  // An open tag editor holds text the operator is still typing. Keep that
  // cell mounted and still repaint the rest of the pane from the saved
  // record, as the task detail does. Skipping the whole paint leaves the
  // status pill and the Resolve footer (stuck on "wait") showing the
  // friction from before the write, and cancelling the editor does not
  // paint again. Both the wide detail pane and a mounted accordion section
  // take this path.
  const draftCell = frictionTagsDraftCell(detail, friction.id);
  if (draftCell) {
    // Keep the open editor DOM mounted so the draft survives, while updating
    // the saved record it displays on Cancel/Escape and seeds on reopen.
    draftCell.updateRecord?.(friction, ctx);
    if (repaintFrictionAroundTagsDraft(detail, friction, ctx)) return;
  }

  detail.dataset.frictionId = friction.id;
  detail.classList.add("friction-pane");

  // The write handlers report a failure on the content card, under the head.
  const content = el("div", { class: "row-detail task-detail friction-content" });
  const write = frictionWrite(content, friction, ctx);

  const levers = el("div", { class: "task-levers" }, [
    frictionStatusCell(friction, write),
    el("div", { class: "task-levers-tags" }, [draftCell || buildFrictionTagsEditor(friction, ctx)]),
  ]);
  const title = el("h2", { class: "task-pane-title", text: friction.title || friction.id });
  const head = el("div", { class: "task-pane-head" }, [
    el("div", { class: "task-pane-bar" }, [
      makeCopyButton(friction.id, { class: "id mono", description: "Copy friction ID" }),
    ]),
    title,
    levers,
  ]);

  content.append(
    buildMetaCard(friction, ctx),
    taskMarkdownPanel(markdownView(friction.body || friction.title || "_No body._")),
    buildResolveFooter(friction, write),
  );
  syncNodes(detail, [head, content]);
}

// The tags cell whose editor is open for this same friction, or null when
// the pane is showing another record or the editor is closed.
function frictionTagsDraftCell(detail, frictionId) {
  if (detail.dataset.frictionId !== frictionId) return null;
  const cell = detail.querySelector(".task-levers-tags .field-editor-cell");
  if (!cell || !cell.querySelector(".field-editor-input")) return null;
  return cell;
}

function frictionWrite(content, friction, ctx) {
  return (request, failure) => runFrictionWrite(content, friction, ctx, request, failure);
}

function frictionStatusCell(friction, write) {
  const status = friction.status || "open";
  const targets = FRICTION_STATUSES.filter((value) => value !== status);
  const label = `Update status for ${friction.id}`;
  return buildStatusSelectCell({
    status,
    label,
    title: label,
    targets,
    onSelect: (next, select) => write(
      (visit) => patchJson(frictionPath(visit, friction), { status: next }),
      () => { select.value = ""; },
    ),
  });
}

// Replace every painted part except the open tags cell. Returns false when
// the pane is not the structure a previous paint left, so the caller builds
// it again and moves the draft cell across.
function repaintFrictionAroundTagsDraft(detail, friction, ctx) {
  const content = detail.querySelector(":scope > .friction-content");
  const title = detail.querySelector(":scope > .task-pane-head .task-pane-title");
  const oldStatus = detail.querySelector(":scope > .task-pane-head .task-levers > .status-cell");
  const oldCard = content && content.querySelector(":scope > .task-delivery-card");
  const oldPanel = content && content.querySelector(":scope > .task-markdown-panel");
  const oldFooter = content && content.querySelector(":scope > .task-action-footer");
  if (!content || !title || !oldStatus || !oldCard || !oldPanel || !oldFooter) return false;

  const write = frictionWrite(content, friction, ctx);
  for (const node of content.querySelectorAll(".action-error")) node.remove();
  title.textContent = friction.title || friction.id;
  oldStatus.replaceWith(frictionStatusCell(friction, write));
  oldCard.replaceWith(buildMetaCard(friction, ctx));
  oldPanel.replaceWith(taskMarkdownPanel(markdownView(friction.body || friction.title || "_No body._")));
  oldFooter.replaceWith(buildResolveFooter(friction, write));
  return true;
}

function buildFrictionTagsEditor(friction, ctx) {
  const visit = captureWorkspaceVisit();
  let currentFriction = friction;
  let currentCtx = ctx;
  const knownHint = () => {
    const known = Array.isArray(currentCtx.knownTags) ? currentCtx.knownTags : [];
    return known.length ? `Known tags: ${known.join(", ")}` : "";
  };
  const wrap = el("div", { class: "field-editor-cell" });
  wrap.dataset.field = "tags";
  wrap.updateRecord = (nextFriction, nextCtx) => {
    currentFriction = nextFriction;
    currentCtx = nextCtx;
  };
  wrap.appendChild(buildInlineFieldEditor({
    label: "tags",
    value: () => TAGS_SPEC.toText(currentFriction),
    renderView: () => TAGS_SPEC.renderView(currentFriction),
    multiline: false,
    placeholder: TAGS_SPEC.placeholder,
    hint: knownHint,
    editTitle: `Edit tags for ${friction.id}`,
    save: (text) => {
      const payload = TAGS_SPEC.toPayload(text);
      if (payload.tags.length === 0) return Promise.reject(new Error("A friction needs at least one tag."));
      return patchJson(frictionPath(visit, currentFriction), payload);
    },
    onSaved: (updated) => {
      if (visit.isCurrent()) currentCtx.onChanged(updated?.id || currentFriction.id);
    },
  }));
  return wrap;
}

// Model, when it was reported (and resolved) and the task it happened during:
// the task detail's property rows. The id, status and tags live in the head.
function buildMetaCard(friction, ctx) {
  const row = (kind, text, value) =>
    el("div", { class: `property-row fact task-delivery-row ${kind}` }, [el("span", { class: "label", text }), value]);
  const textValue = (text) => el("span", { class: "value", text });
  const rows = [];
  if (friction.model) rows.push(row("model", "Model", textValue(friction.model)));
  rows.push(row("reported", "Reported", textValue(formatDateTime(friction.created_at))));
  if (friction.resolved_at) rows.push(row("resolved", "Resolved", textValue(formatDateTime(friction.resolved_at))));
  if (friction.during_task) {
    const open = el("button", {
      class: "mono task-delivery-relation",
      type: "button",
      text: friction.during_task,
      "aria-description": `Open ${friction.during_task}`,
    });
    open.addEventListener("click", (event) => {
      event.stopPropagation();
      ctx.openTask(friction.during_task);
    });
    rows.push(row("during-task relation", "During task", el("span", { class: "value task-delivery-relations" }, [open])));
  }
  return el("div", { class: "card card-flush card-raised task-delivery-card" }, rows);
}

function buildResolveFooter(friction, write) {
  const resolve = el("button", {
    class: "action approve",
    text: "resolve",
    "aria-description": `Resolve ${friction.id}`,
  });
  resolve.type = "button";
  resolve.disabled = friction.status === "resolved";
  resolve.addEventListener("click", (event) => {
    event.stopPropagation();
    resolve.disabled = true;
    resolve.textContent = "";
    resolve.append(el("span", { class: "spinner" }), "wait");
    write((visit) => postJson(frictionPath(visit, friction, "/resolve")), () => {
      resolve.disabled = false;
      resolve.textContent = "resolve";
    });
  });
  const actions = el("div", { class: "actions task-action-row lifecycle-actions" }, [resolve]);
  return el("div", { class: "task-action-footer", role: "region", "aria-label": "Friction actions" }, [actions]);
}

// The canonical id names the same record from any workspace; a record not yet
// given one falls back to its workspace-scoped monthly id.
function frictionPath(visit, friction, suffix = "") {
  const id = friction.canonical_id || friction.id;
  return visit.path(`/api/frictions/${encodeURIComponent(id)}${suffix}`);
}

// One write from the pill or the footer: clear the last failure, run it, then
// hand the saved record back so the list reloads, or show why it failed and
// `restore` the control. A reply that lands after a workspace switch is dropped.
async function runFrictionWrite(content, friction, ctx, request, restore) {
  const visit = captureWorkspaceVisit();
  for (const node of content.querySelectorAll(".action-error")) node.remove();
  try {
    const updated = await request(visit);
    if (!visit.isCurrent()) return;
    await ctx.onChanged(updated?.id || friction.id);
  } catch (error) {
    if (!visit.isCurrent()) return;
    content.prepend(el("div", { class: "action-error", text: error.message || "friction update failed" }));
    restore();
  }
}
