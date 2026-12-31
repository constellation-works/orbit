// Orbit dashboard Work › For you: the queue and its one movable detail pane.
// Attention supplies the shared frame and row styles.

import { el, formatClock, formatDateTime, relativeTime, syncNodes } from './common.js';
import { attentionSubject } from './attention-words.js';
import { forYouSentence, spanText, stopsWork, waitedSeconds } from './for-you-words.js';

const NARROW_LAYOUT = window.matchMedia("(max-width: 900px)");

function rowKind(item) {
  if (["blocked", "claim_stale", "review_delivery_stalled", "delivery_stale_base", "act_failed"].includes(item.kind) ||
      item.detail?.gate === "block_triage" || stopsWork(item)) return ["stopped", "Stopped"];
  if (item.kind === "act_open") return ["act", "Act request"];
  if (["review_waiting", "merge_settlement_refused"].includes(item.kind)) {
    return ["delivery", item.detail?.waiting_on === "completion_hold" ? "Merge" : "Approval"];
  }
  if (item.detail?.listed_start || ["proposed_approval", "pilot_admission"].includes(item.detail?.gate)) {
    return ["proposal", "Proposal"];
  }
  return ["decision", "Decision"];
}

function rowWords({ lead, hosts }, asOf = null) {
  const [kind, label] = rowKind(lead);
  const host = lead.kind === "host_unhealthy";
  const place = host ? lead.host?.name : lead.workspace?.name || lead.workspace?.id;
  const task = lead.kind === "act_open" || lead.kind === "act_failed" ? null : lead.refs?.task_id;
  const subject = task && lead.task?.title ? attentionSubject({ task: lead.task }) : attentionSubject(lead);
  const title = subject.title || forYouSentence(lead, hosts);
  const waited = waitedSeconds(lead, asOf ?? Date.now());
  const since = lead.since ? new Date(lead.since) : null;
  const age = host && since ? `since ${formatClock(since, { seconds: false, zone: false })}`
    : waited === null ? "" : spanText(waited);
  const left = lead.expires_at ? Date.parse(lead.expires_at) - Date.now() : Infinity;
  return {
    kind, label, task, title, place, age,
    ageTitle: since ? `Since ${formatDateTime(since)}` : null,
    idle: host && lead.detail?.sign_in_needed === true && !stopsWork(lead) ? "Nothing waits for it yet" : "",
    closes: asOf === null && left < 86_400_000 ? `Closes ${relativeTime(lead.expires_at)}` : "",
  };
}

function rowContent({ label, task, title, place, age, ageTitle, idle, closes }) {
  return [
    el("span", { class: "attention-row-head" }, [
      el("span", { class: "for-you-kind", text: label }),
      task ? el("span", { class: "attention-ref mono", text: task }) : null,
      age ? el("span", { class: "attention-age mono", text: age, title: ageTitle }) : null,
    ]),
    el("bdi", { class: "attention-preview for-you-title", text: title, title }),
    place || idle || closes ? el("span", { class: "attention-row-meta" }, [
      place ? el("span", { class: "attention-scope", text: place, title: place }) : null,
      idle ? el("span", { text: idle }) : null,
      closes ? el("span", { text: closes }) : null,
    ]) : null,
  ];
}

export function oldQueueRow(entry, asOf) {
  const words = rowWords(entry, asOf);
  const row = el("div", { class: `for-you-old for-you-row-${words.kind}` }, rowContent(words));
  row.dataset.key = `old:${entry.key}`;
  row.dataset.hash = JSON.stringify(words);
  return row;
}

function queueButton(key, expanded, className, parts, choose, hash, controls = null) {
  const row = el("button", {
    class: className, type: "button", "aria-expanded": String(expanded), "aria-controls": controls,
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
    const isGroup = step.entries.length > 1;
    const open = !folded.has(step.key);
    const children = [];
    const add = (row, selected) => {
      children.push(row);
      if (selected && narrow) children.push(detail);
    };
    if (isGroup) {
      const title = groupTitle(step);
      const header = queueButton(`group:${step.key}`, open, "for-you-step-toggle", [
        el("span", { class: "for-you-chevron", "aria-hidden": "true" }),
        el("span", { text: title }),
      ], () => fold(step), [title, open]);
      section.setAttribute("aria-label", title);
      children.push(header);
    } else section.removeAttribute("aria-label");
    if (open) {
      if (step.batch) {
        const selected = selection?.stepKey === step.key && selection.entryKey === null;
        add(queueButton(`batch:${step.key}`, selected, "attention-row for-you-row-proposal", [
          el("span", { class: "for-you-title", text: "Choose proposals to start" }),
        ], () => choose(step, null), [selected], detail.id), selected);
      }
      for (const entry of step.entries) {
        const words = rowWords(entry);
        const selected = selection?.stepKey === step.key && selection.entryKey === entry.key;
        add(queueButton(`entry:${entry.key}`, selected, `attention-row for-you-row-${words.kind}`,
          rowContent(words), () => choose(step, entry.key), [words, selected], detail.id), selected);
      }
    }
    syncNodes(section, children);
  }

  const selected = steps[selectedIndex];
  const node = selected ? card(selected, selection.entryKey)
    : el("p", { class: "for-you-detail-empty", text: "Select a request to see its details." });
  if (!selected) node.dataset.key = "for-you-no-selection";
  syncNodes(detail, [node]);
  if (inDetail && active.isConnected && document.activeElement !== active) active.focus({ preventScroll: true });
}

export function onQueueLayoutChange(render) {
  NARROW_LAYOUT.addEventListener("change", render);
}
