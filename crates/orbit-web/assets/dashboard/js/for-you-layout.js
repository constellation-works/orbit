// Orbit dashboard Work › For you: the queue and its one movable detail pane.
// Attention supplies the shared frame and row styles.

import { el, formatClock, formatDateTime, relativeTime, syncNodes } from './common.js';
import { attentionSubject } from './attention-words.js';
import { forYouSentence, spanText, stopsWork, waitedSeconds } from './for-you-words.js';

const NARROW_LAYOUT = window.matchMedia("(max-width: 900px)");

export function isNarrowQueue() {
  return NARROW_LAYOUT.matches;
}

export function rowKind(item) {
  if (["blocked", "claim_stale", "review_delivery_stalled", "delivery_stale_base", "act_failed"].includes(item.kind) ||
      item.detail?.gate === "block_triage" || stopsWork(item)) return ["stopped", "Stops work"];
  if (item.kind === "act_open") return ["act", "Act request"];
  if (["review_waiting", "merge_settlement_refused"].includes(item.kind)) {
    return ["delivery", item.detail?.waiting_on === "completion_hold" ? "Merge" : "Approval"];
  }
  if (item.detail?.listed_start || ["proposed_approval", "pilot_admission"].includes(item.detail?.gate)) {
    return ["proposal", "Proposal"];
  }
  if (item.kind === "notice_open") return ["decision", "Notice"];
  if (item.kind === "pilot_hold") return ["decision", "Held"];
  if (item.kind === "host_unhealthy") return ["decision", "Host"];
  return ["decision", "Decision"];
}

export function stepKind(step) {
  if (step.batch) return ["proposal", "Proposal"];
  return rowKind(step.entries[0].lead);
}

function hostPlace(entry) {
  const hosts = [...new Set(entry.items.map((item) => item.host?.name || item.host?.machine_id).filter(Boolean))].sort();
  const workspaces = [...new Set(entry.items
    .map((item) => item.workspace?.name || item.workspace?.id || "")
    .filter(Boolean))].sort();
  const hostText = hosts.join(", ");
  if (!workspaces.length) return hostText;
  const wsText = workspaces.length > 2
    ? `${workspaces.slice(0, 2).join(", ")} +${workspaces.length - 2}`
    : workspaces.join(", ");
  return hostText ? `${hostText} · ${wsText}` : wsText;
}

function rowWords(entry, asOf = null) {
  const { lead, hosts } = entry;
  const [kind, label] = rowKind(lead);
  const host = lead.kind === "host_unhealthy";
  const isActOpen = lead.kind === "act_open";
  const actTarget = isActOpen ? lead.detail?.target_task : null;
  const actQuestion = isActOpen ? String(lead.detail?.question || "").trim() : "";
  const place = host ? hostPlace(entry) : lead.workspace?.name || lead.workspace?.id;
  const task = isActOpen
    ? (actTarget?.id || null)
    : lead.kind === "act_failed" ? null : lead.refs?.task_id;
  const actTitle = actTarget?.title ? attentionSubject({ task: actTarget }).title : "";
  const subject = isActOpen
    ? { title: actTitle || actQuestion }
    : task && lead.task?.title ? attentionSubject({ task: lead.task }) : attentionSubject(lead);
  const title = subject.title || forYouSentence(lead, hosts);
  const sub = isActOpen && actTitle && actQuestion ? actQuestion : "";
  const waited = waitedSeconds(lead, asOf ?? Date.now());
  const since = lead.since ? new Date(lead.since) : null;
  const age = host && since ? `since ${formatClock(since, { seconds: false, zone: false })}`
    : waited === null ? "" : spanText(waited);
  const left = lead.expires_at ? Date.parse(lead.expires_at) - Date.now() : Infinity;
  return {
    kind, label, task, title, place: [place, sub].filter(Boolean).join(" · "), age,
    ageTitle: since ? `Since ${formatDateTime(since)}` : null,
    idle: host && lead.detail?.sign_in_needed === true && !stopsWork(lead) ? "Nothing waits for it yet" : "",
    closes: asOf === null && left < 86_400_000 ? `Closes ${relativeTime(lead.expires_at)}` : "",
  };
}

// A plain row names a clipped value in a tooltip. A row that is a button shows
// none (STD-07 §R41): its description carries `ageTitle` instead.
function rowContent({ label, task, title, place, age, ageTitle, idle, closes }, { tooltips = false } = {}) {
  return [
    el("span", { class: "attention-row-head" }, [
      el("span", { class: "for-you-kind", text: label }),
      task ? el("span", { class: "attention-ref mono", text: task }) : null,
      age ? el("span", { class: "attention-age mono", text: age, title: tooltips ? ageTitle : null }) : null,
    ]),
    el("bdi", { class: "attention-preview for-you-title", text: title, title: tooltips ? title : null }),
    place || idle || closes ? el("span", { class: "attention-row-meta" }, [
      place ? el("span", { class: "attention-scope", text: place, title: tooltips ? place : null }) : null,
      idle ? el("span", { text: idle }) : null,
      closes ? el("span", { text: closes }) : null,
    ]) : null,
  ];
}

export function oldQueueRow(entry, asOf) {
  const words = rowWords(entry, asOf);
  const row = el("div", { class: `for-you-old for-you-kind-${words.kind}` }, rowContent(words, { tooltips: true }));
  row.dataset.key = `old:${entry.key}`;
  row.dataset.hash = JSON.stringify(words);
  return row;
}

function queueButton(key, expanded, className, parts, choose, hash, controls = null, description = null) {
  const row = el("button", {
    class: className, type: "button", "aria-expanded": String(expanded), "aria-controls": controls,
    "aria-description": description,
  }, parts);
  row.dataset.key = key;
  row.dataset.hash = JSON.stringify(hash);
  row.addEventListener("click", choose);
  return row;
}

export function focusQueueRow(key) {
  const queue = document.querySelector(".for-you-triage > .attention-queue");
  const row = [...(queue?.querySelectorAll("button[data-key]") || [])].find((node) => node.dataset.key === key);
  row?.focus({ preventScroll: true });
}

export function newQueueFrame() {
  const frame = el("div", { class: "attention-triage for-you-triage" }, [
    el("div", { class: "attention-queue", role: "region", "aria-label": "Requests waiting for you" }),
    el("aside", { class: "attention-detail for-you-detail", id: "for-you-detail", "aria-label": "Selected request" }),
  ]);
  frame.dataset.key = "for-you-queue";
  return frame;
}

/// Move the same detail between desktop and inline positions. The caller
/// supplies keyed cards so live reads preserve inputs and keyboard focus.
export function drawQueue(frame, steps, { selection, folded, groupTitle, choose, fold, card }) {
  const queue = frame.firstElementChild;
  const detail = frame.querySelector("#for-you-detail");
  const active = document.activeElement;
  const inDetail = detail.contains(active);
  const narrow = NARROW_LAYOUT.matches;
  frame.classList.toggle("has-detail", !narrow);
  detail.hidden = narrow && !selection;

  const previous = new Map([...queue.children].map((section) => [section.dataset.key, section]));
  const groups = steps.map((step) => {
    const section = previous.get(step.key) || el("section", { class: "for-you-step" });
    section.dataset.key = step.key;
    return section;
  });
  const selectedIndex = steps.findIndex((step) => selection?.stepKey === step.key);
  if ((!narrow || selectedIndex < 0 || groups[selectedIndex] !== detail.parentElement) &&
      detail.parentElement !== frame) frame.append(detail);
  syncNodes(queue, groups);

  for (const [index, step] of steps.entries()) {
    const section = groups[index];
    const [kind] = stepKind(step);
    section.className = `for-you-step for-you-kind-${kind}`;
    const isGroup = step.entries.length > 1;
    const open = !folded.has(step.key);
    const children = [];
    const add = (row, selected) => {
      children.push(row);
      if (selected && narrow) children.push(detail);
    };
    if (isGroup) {
      const title = groupTitle(step);
      const toggle = queueButton(`group:${step.key}`, open, "for-you-step-toggle", [
        el("span", { class: "for-you-chevron", "aria-hidden": "true" }),
        el("span", { text: title }),
      ], () => fold(step), [title, open]);
      const batchSelected = step.batch && selection?.stepKey === step.key && selection.entryKey === null;
      const bulk = step.batch
        ? queueButton(`batch:${step.key}`, batchSelected, "for-you-step-bulk", [
          `Start ${step.entries.length}`,
        ], () => choose(step, null), [step.entries.length, batchSelected], detail.id)
        : null;
      const head = el("div", { class: "for-you-step-head" }, [toggle, bulk]);
      head.dataset.key = `head:${step.key}`;
      head.dataset.hash = JSON.stringify([title, open, step.batch ? step.entries.length : 0, batchSelected]);
      section.setAttribute("aria-label", title);
      children.push(head);
      if (batchSelected && narrow) children.push(detail);
    } else section.removeAttribute("aria-label");
    if (open) {
      for (const entry of step.entries) {
        const words = rowWords(entry);
        const selected = selection?.stepKey === step.key && selection.entryKey === entry.key;
        add(queueButton(`entry:${entry.key}`, selected, `attention-row for-you-kind-${words.kind}`,
          rowContent(words), () => choose(step, entry.key), [words, selected], detail.id, words.ageTitle), selected);
      }
    }
    syncNodes(section, children);
  }

  const selected = steps[selectedIndex];
  const selectedEntry = selected?.entries.find((entry) => entry.key === selection?.entryKey);
  const selectedKind = selected
    ? (selectedEntry ? rowKind(selectedEntry.lead)[0] : stepKind(selected)[0])
    : "";
  detail.className = selectedKind
    ? `attention-detail for-you-detail for-you-kind-${selectedKind}`
    : "attention-detail for-you-detail";
  const node = selected ? card(selected, selection.entryKey)
    : el("p", { class: "for-you-detail-empty", text: "No request selected" });
  if (!selected) node.dataset.key = "for-you-no-selection";
  syncNodes(detail, [node]);
  if (inDetail && active.isConnected && document.activeElement !== active) active.focus({ preventScroll: true });
}

export function onQueueLayoutChange(render) {
  NARROW_LAYOUT.addEventListener("change", render);
}
