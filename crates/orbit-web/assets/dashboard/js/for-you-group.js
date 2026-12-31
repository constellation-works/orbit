// Orbit dashboard Work › For you: one answer for several entries.
// Pure vanilla JS, split into ES modules with no build step.
//
// Orbit marks the proposals it would start from a list, as nothing about them
// needs a look of its own. They are one step with one button. Orbit judges each
// again when it is pressed and answers for each: one refusal stops no other.

import { captureWorkspaceVisit, el, refusalText, requestJson } from './common.js';
import { bindItemNavLink, itemEndpoint, linkHostFor } from './attention-actions.js';
import { answerReadOnlyNote } from './decision-act.js';
import { closedAnswerStatus, plural } from './for-you-words.js';

// Matches `MAX_LISTED_TASKS` on `POST /api/tasks/answer`.
const MAX_LISTED_TASKS = 100;

// Entries the operator took out of the list, by item and state.
const unticked = new Set();
let busy = false;

const pickKey = (item) => `${item.id}:${item.fingerprint || ""}`;

/// Whether a list may answer this item.
export function startsInAList(item) {
  return item.kind === "decision_open" && Boolean(item.detail?.listed_start?.version && item.refs?.task_id) && Boolean(itemEndpoint(item, "").url);
}

export function startStepSentence(count) {
  return `${count} proposals can start`;
}

export function startingGroup() {
  return busy;
}

export function forgetGroup() {
  unticked.clear();
}

/// Why one entry did not start. Orbit's sentence names the task and says that
/// nothing changed, which beside those that did start would be untrue.
function reasonWords(reason, id) {
  if (/changed since it was shown/.test(reason)) return "it changed after you opened this page. Look at it again below.";
  return reason.replace(/^invalid input: /, "").replace(`Task ${id} needs an answer of its own: `, "").replace(/ Nothing was changed\./, "");
}

/// The first host write refusal across `items`, or "" when every target can
/// accept a write.
function targetRefusal(items) {
  for (const item of items) {
    const { url, refusal } = itemEndpoint(item, "/api/tasks/answer");
    if (refusal) return refusal;
    if (!url) return "This host cannot be reached from here.";
  }
  return "";
}

/// Send the ticked entries, one list for each workspace (chunked at
/// `MAX_LISTED_TASKS`), and sort them by what Orbit answered. A target with a
/// write refusal is never sent. A list that got no answer leaves its entries as
/// they were. Stops before sending another chunk once `visit` is no longer
/// current; requests already sent may finish.
async function start(items, visit) {
  const lists = new Map();
  const started = [];
  const refused = [];
  for (const item of items) {
    const { url, refusal } = itemEndpoint(item, "/api/tasks/answer");
    if (!url || refusal) {
      refused.push({ item, reason: refusal || "This host cannot be reached from here." });
      continue;
    }
    if (!lists.has(url)) lists.set(url, []);
    lists.get(url).push(item);
  }
  // Keep each `itemEndpoint`-resolved URL intact so an unprefixed serving-host
  // target is never rewritten under a later host selection.
  const requestVisit = { ...visit, path: (path) => path };
  for (const [url, listed] of lists) {
    for (let offset = 0; offset < listed.length; offset += MAX_LISTED_TASKS) {
      if (!visit.isCurrent()) return { started, refused };
      const chunk = listed.slice(offset, offset + MAX_LISTED_TASKS);
      const tasks = chunk.map((item) => ({
        id: item.refs.task_id, version: item.detail.listed_start.version, request: item.refs.decision_id,
      }));
      try {
        const { results } = await requestJson(url, "POST", { answer: "start_proposal", tasks }, requestVisit);
        if (!visit.isCurrent()) return { started, refused };
        const byId = new Map((results || []).map((result) => [result.id, result]));
        for (const item of chunk) {
          const result = byId.get(item.refs.task_id);
          if (result?.done) started.push(item);
          else {
            const rawReason = result?.reason || "Orbit gave no answer for it.";
            const reason = reasonWords(rawReason, item.refs.task_id);
            refused.push({ item, reason, status: closedAnswerStatus(rawReason) });
          }
        }
      } catch (error) {
        if (!visit.isCurrent() || error?.code === "stale_workspace_visit") {
          return { started, refused };
        }
        for (const item of chunk) refused.push({ item, reason: refusalText(error), status: closedAnswerStatus(error) });
      }
    }
  }
  return { started, refused };
}

function pickNode(item, hooks) {
  const box = el("input", { type: "checkbox" });
  box.checked = !unticked.has(pickKey(item));
  box.disabled = busy;
  box.addEventListener("change", () => {
    if (box.checked) unticked.delete(pickKey(item));
    else unticked.add(pickKey(item));
    hooks.redraw();
  });
  const id = item.refs.task_id;
  const ref = linkHostFor(item) !== undefined
    ? bindItemNavLink(el("a", { class: "for-you-meta mono", text: id }), `#tasks/${encodeURIComponent(id)}`, item)
    : el("span", { class: "for-you-meta mono", text: id });
  return el("li", { class: "for-you-pick" }, [
    el("label", {}, [box, el("span", { text: item.task?.title || id })]),
    ref,
  ]);
}

/// The open card of the group: the entries, and the button that answers them.
/// `hooks.answered(started, refused)` takes the started ones off the page.
export function groupBody(items, hooks) {
  const ticked = items.filter((item) => !unticked.has(pickKey(item)));
  const refusal = targetRefusal(ticked);
  const press = el("button", {
    class: "delivery-button",
    type: "button",
    text: ticked.length ? `Start ${plural(ticked.length, "task")}` : "Start",
    "aria-description": refusal || null,
  });
  press.disabled = busy || !ticked.length || Boolean(refusal);
  press.addEventListener("click", async () => {
    if (busy || refusal) return;
    const visit = captureWorkspaceVisit();
    busy = true;
    hooks.redraw();
    const { started, refused } = await start(ticked, visit);
    busy = false;
    if (visit.isCurrent()) hooks.answered(started, refused);
    else hooks.redraw();
  });
  return [
    el("p", { class: "for-you-why", text: "Every check before the start has passed. To reject one, open it." }),
    refusal ? answerReadOnlyNote(refusal) : null,
    el("ul", { class: "for-you-picks", role: "list" }, items.map((item) => pickNode(item, hooks))),
    el("div", { class: "for-you-choices" }, [
      el("div", { class: "for-you-choice" }, [
        press,
        el("p", { class: "for-you-does", text: "Puts them in the queue. The first runs can start within a minute. Until then you can take a task back. After that you can stop its run, but what the run has used is spent." }),
      ]),
    ]),
  ].filter(Boolean);
}
