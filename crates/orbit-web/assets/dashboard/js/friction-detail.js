// Orbit dashboard friction detail: the Knowledge tab's detail pane (and its
// one-column accordion twin) laid out like a task's detail. The head carries
// the copyable id, the title, the editable status pill and the friction's own
// tags; the metadata card and the body use the task detail's classes; Resolve
// sits in the sticky action footer.

import { recordActorValue } from './record-actor.js';
import {
  captureWorkspaceVisit, el, formatDateTime, hostWriteRefusal, makeCopyButton, patchJson, postJson, syncNodes, workspaceDisplayName,
} from './common.js';
import { buildInlineFieldEditor } from './field-editor.js';
import { TASK_FIELD_EDITORS, markdownView, taskMarkdownPanel } from './task-fields.js';
import { STATUS_LABELS } from './task-shared.js';
import { buildStatusSelectCell } from './task-status-controls.js';

// A friction's status set. `open` and `triaged` are the work in flight;
// `resolved` is what the footer's Resolve and the pill's last option both reach.
export const FRICTION_STATUSES = ["open", "triaged", "resolved"];

const TAGS_SPEC = TASK_FIELD_EDITORS.tags;

// The id a friction is shown and copied by: its canonical `FR-` id, or the
// workspace-scoped monthly id of a record not yet given one.
export function frictionDisplayId(friction) {
  return friction.canonical_id || friction.id;
}

// What tells two cards apart in the shared list. Monthly ids repeat across
// workspaces, so a record without a canonical id is keyed by its origin too.
export function frictionKey(friction) {
  return friction.canonical_id || `${friction.workspace_id || ""}/${friction.id}`;
}

// The display name of the workspace a friction was observed in.
export function frictionOriginName(friction) {
  const id = friction.workspace_id;
  if (friction.origin_workspace_name) return friction.origin_workspace_name;
  return id ? workspaceDisplayName(id) : "";
}

// The workspaces a friction is tagged as specific to, by display name.
export function frictionApplicableNames(friction) {
  const ids = Array.isArray(friction.applicable_workspace_ids) ? friction.applicable_workspace_ids : [];
  return ids.map((id) => workspaceDisplayName(id));
}

/* Paint `friction` into `detail`. `ctx`:
     knownTags      the tags the workspace already uses (shown as the editor's hint)
     openTask(id)   open a task from the During task link
     onChanged(key) a write landed: reselect the friction `key` names and reload the list */
export function paintFrictionDetail(detail, friction, ctx) {
  // An open tag editor holds text the operator is still typing. Keep that
  // cell mounted and still repaint the rest of the pane from the saved
  // record, as the task detail does. Skipping the whole paint leaves the
  // status pill and the Resolve footer (stuck on "wait") showing the
  // friction from before the write, and cancelling the editor does not
  // paint again. Both the wide detail pane and a mounted accordion section
  // take this path.
  const draftCell = frictionTagsDraftCell(detail, frictionKey(friction));
  if (draftCell) {
    // Keep the open editor DOM mounted so the draft survives, while updating
    // the saved record it displays on Cancel/Escape and seeds on reopen.
    draftCell.updateRecord?.(friction, ctx);
    if (repaintFrictionAroundTagsDraft(detail, friction, ctx)) return;
  }

  detail.dataset.frictionId = frictionKey(friction);
  detail.classList.add("friction-pane");

  // The write handlers report a failure on the content card, under the head.
  const content = el("div", { class: "row-detail task-detail friction-content" });
  const write = frictionWrite(content, friction, ctx);

  const levers = el("div", { class: "task-levers" }, [
    frictionStatusCell(friction, write),
    el("div", { class: "task-levers-tags" }, [draftCell || buildFrictionTagsEditor(friction, ctx)]),
  ]);
  const title = el("h2", { class: "task-pane-title", text: friction.title || frictionDisplayId(friction) });
  const head = el("div", { class: "task-pane-head" }, [
    el("div", { class: "task-pane-bar" }, [
      makeCopyButton(frictionDisplayId(friction), { class: "id mono", description: "Copy friction ID" }),
    ]),
    title,
    levers,
  ]);

  content.append(
    buildMetaCard(friction, ctx),
    taskMarkdownPanel(markdownView(friction.body || friction.title || "_No body._")),
    ...[buildResolveFooter(friction, write)].filter(Boolean),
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

// A selected host that refuses forwarded writes (a read-only session) cannot
// take any of the three friction edits, so their controls are not drawn.
function readOnlyScope() {
  return Boolean(hostWriteRefusal());
}

function frictionStatusCell(friction, write) {
  const status = friction.status || "open";
  if (readOnlyScope()) {
    const cell = el("span", { class: "status-cell" }, [
      el("span", { class: "task-status-readout mono", text: STATUS_LABELS[status] || status }),
    ]);
    cell.dataset.status = status;
    return cell;
  }
  const targets = FRICTION_STATUSES.filter((value) => value !== status);
  const label = `Update status for ${frictionDisplayId(friction)}`;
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
  if (!content || !title || !oldStatus || !oldCard || !oldPanel) return false;

  const write = frictionWrite(content, friction, ctx);
  for (const node of content.querySelectorAll(".action-error")) node.remove();
  title.textContent = friction.title || frictionDisplayId(friction);
  oldStatus.replaceWith(frictionStatusCell(friction, write));
  oldCard.replaceWith(buildMetaCard(friction, ctx));
  oldPanel.replaceWith(taskMarkdownPanel(markdownView(friction.body || friction.title || "_No body._")));
  const footer = buildResolveFooter(friction, write);
  if (oldFooter && footer) oldFooter.replaceWith(footer);
  else if (oldFooter) oldFooter.remove();
  else if (footer) content.append(footer);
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
  if (readOnlyScope()) {
    wrap.appendChild(el("div", { class: "field-editor" }, [TAGS_SPEC.renderView(friction)]));
    return wrap;
  }
  wrap.appendChild(buildInlineFieldEditor({
    label: "tags",
    value: () => TAGS_SPEC.toText(currentFriction),
    renderView: () => TAGS_SPEC.renderView(currentFriction),
    multiline: false,
    placeholder: TAGS_SPEC.placeholder,
    hint: knownHint,
    editTitle: `Edit tags for ${frictionDisplayId(friction)}`,
    save: (text) => {
      const payload = TAGS_SPEC.toPayload(text);
      if (payload.tags.length === 0) return Promise.reject(new Error("A friction needs at least one tag."));
      return patchJson(frictionPath(visit, currentFriction), payload);
    },
    onSaved: () => {
      if (visit.isCurrent()) currentCtx.onChanged(frictionKey(currentFriction));
    },
  }));
  return wrap;
}

// Origin, model, when it was reported (and resolved), the workspaces it is
// tagged as specific to and the task it happened during: the task detail's
// property rows. The id, status and tags live in the head.
function buildMetaCard(friction, ctx) {
  const row = (kind, text, value) =>
    el("div", { class: `property-row fact task-delivery-row ${kind}` }, [el("span", { class: "label", text }), value]);
  const textValue = (text) => el("span", { class: "value", text });
  const rows = [];
  const origin = frictionOriginName(friction);
  if (origin) rows.push(row("origin", "Origin", textValue(origin)));
  const applies = frictionApplicableNames(friction);
  if (applies.length > 0) rows.push(row("applies-to", "Applies to", textValue(applies.join(", "))));
  if (friction.canonical_id && friction.id && friction.id !== friction.canonical_id) {
    rows.push(row("legacy-id", "Legacy ID", el("span", { class: "value mono", text: friction.id })));
  }
  if (friction.actor) rows.push(row("reporter", "Reported by", recordActorValue(friction.actor)));
  else if (friction.model) rows.push(row("model", "Model", textValue(friction.model)));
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

// Null when there is nothing to offer: a read-only scope cannot resolve, and a
// resolved friction has nothing left to resolve.
function buildResolveFooter(friction, write) {
  if (readOnlyScope() || friction.status === "resolved") return null;
  const resolve = el("button", {
    class: "action approve",
    text: "resolve",
    "aria-description": `Resolve ${frictionDisplayId(friction)}`,
  });
  resolve.type = "button";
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

// The canonical id names the same record from any workspace. A record not yet
// given one falls back to its monthly id, which only means something inside
// its origin workspace, so the call names that workspace.
function frictionPath(visit, friction, suffix = "") {
  if (friction.canonical_id) return visit.path(`/api/frictions/${encodeURIComponent(friction.canonical_id)}${suffix}`);
  const path = `/api/frictions/${encodeURIComponent(friction.id)}${suffix}`;
  return visit.path(friction.workspace_id ? `${path}?workspace=${encodeURIComponent(friction.workspace_id)}` : path);
}

// One write from the pill or the footer: clear the last failure, run it, then
// hand the saved record back so the list reloads, or show why it failed and
// `restore` the control. A reply that lands after a workspace switch is dropped.
async function runFrictionWrite(content, friction, ctx, request, restore) {
  const visit = captureWorkspaceVisit();
  for (const node of content.querySelectorAll(".action-error")) node.remove();
  try {
    await request(visit);
    if (!visit.isCurrent()) return;
  } catch (error) {
    if (!visit.isCurrent()) return;
    content.prepend(el("div", { class: "action-error", text: error.message || "friction update failed" }));
    restore();
    return;
  }
  // The panel owns reload errors; the write has already succeeded.
  try { await ctx.onChanged(frictionKey(friction)); } catch (_) { /* panel reports the reload failure */ }
}
