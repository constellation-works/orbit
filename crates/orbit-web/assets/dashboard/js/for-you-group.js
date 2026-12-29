// Orbit dashboard Work › For you: one answer for several entries.
// Pure vanilla JS, split into ES modules with no build step.
//
// Orbit marks the proposals it would start from a list, as nothing about them
// needs a look of its own. They are one step with one button. Orbit judges each
// again when it is pressed and answers for each: one refusal stops no other.

import { captureWorkspaceVisit, el, postJson, refusalText } from './common.js';
import { bindItemNavLink, itemEndpoint } from './attention-actions.js';
import { plural } from './for-you-words.js';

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

/// Send the ticked entries, one list for each workspace, and sort them by what
/// Orbit answered. A list that got no answer leaves its entries as they were.
async function start(items) {
  const lists = new Map();
  for (const item of items) {
    const { url } = itemEndpoint(item, "/api/tasks/answer");
    if (!lists.has(url)) lists.set(url, []);
    lists.get(url).push(item);
  }
  const started = [];
  const refused = [];
  for (const [url, listed] of lists) {
    const tasks = listed.map((item) => ({
      id: item.refs.task_id, version: item.detail.listed_start.version, request: item.refs.decision_id,
    }));
    try {
      const { results } = await postJson(url, { answer: "start_proposal", tasks });
      const byId = new Map((results || []).map((result) => [result.id, result]));
      for (const item of listed) {
        const result = byId.get(item.refs.task_id);
        if (result?.done) started.push(item);
        else refused.push({ item, reason: reasonWords(result?.reason || "Orbit gave no answer for it.", item.refs.task_id) });
      }
    } catch (error) {
      for (const item of listed) refused.push({ item, reason: refusalText(error) });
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
  const link = bindItemNavLink(el("a", { class: "for-you-meta mono", text: id }), `#tasks/${encodeURIComponent(id)}`, item);
  return el("li", { class: "for-you-pick" }, [
    el("label", {}, [box, el("span", { text: item.task?.title || id })]),
    link,
  ]);
}

/// The open card of the group: the entries, and the button that answers them.
/// `hooks.answered(started, refused)` takes the started ones off the page.
export function groupBody(items, hooks) {
  const ticked = items.filter((item) => !unticked.has(pickKey(item)));
  const press = el("button", { class: "delivery-button", type: "button", text: ticked.length ? `Start ${plural(ticked.length, "task")}` : "Start" });
  press.disabled = busy || !ticked.length;
  press.addEventListener("click", async () => {
    if (busy) return;
    const visit = captureWorkspaceVisit();
    busy = true;
    hooks.redraw();
    const { started, refused } = await start(ticked);
    busy = false;
    if (visit.isCurrent()) hooks.answered(started, refused);
  });
  return [
    el("p", { class: "for-you-why", text: "Every check before the start has passed. To reject one, open it." }),
    el("ul", { class: "for-you-picks", role: "list" }, items.map((item) => pickNode(item, hooks))),
    el("div", { class: "for-you-choices" }, [
      el("div", { class: "for-you-choice" }, [
        press,
        el("p", { class: "for-you-does", text: "Puts them in the queue. The first runs can start within a minute. Until then you can take a task back. After that you can stop its run, but what the run has used is spent." }),
      ]),
    ]),
  ];
}
