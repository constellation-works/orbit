// Orbit dashboard Work › For you: the open entry.
// Pure vanilla JS, split into ES modules with no build step.
//
// A card says what happened and, for every answer, what it does and whether it
// can be undone. Only an answer Orbit has just checked is recommended, and only
// that one is green. An answer that cannot be undone, or does not say so, asks
// once more in its own place.

import { captureWorkspaceVisit, el, formatClock, isHttpUrl, refusalText } from './common.js';
import {
  bindItemNavLink,
  buildAttentionDetailParts,
  buildNextPressButton,
  canDismissCardWithoutOpenRequest,
  dismissClosedItem,
  readDecision,
  rereadDecision,
  submitDecisionAnswer,
} from './attention-actions.js';
import { answerIsRefused, answerReadOnlyNote, buildActAccount, buildDecisionResumeHint, closedDecisionLine, requestHasActs } from './decision-act.js';
import { approvalCard, forgetDeliveries, mergeCard, mergedCard, startOverChoice } from './for-you-delivery.js';
import { asSentence, nobodyOnDuty, waitsMerged } from './for-you-words.js';

// The most characters of a refusal that stand open on a card.
const LONG_REASON = 240;

// The answer that asks once more, by item: its choice and the words typed so far.
const asking = new Map();
// Items whose answer is on its way.
const sending = new Set();
// What the operator unfolded: the calls of a request, the reason of a refusal.
const unfolded = new Set();
// Why the last answer to an item was refused.
const refusals = new Map();

/// Whether the operator is in the middle of an answer. The page is not read
/// again then.
export function answering() {
  return asking.size > 0 || sending.size > 0;
}

export function forgetCards() {
  asking.clear();
  refusals.clear();
  unfolded.clear();
  forgetDeliveries();
}

function clockText(value) {
  return formatClock(new Date(value), { seconds: false, zone: false });
}

function button(label, tone, onPress, { description = null, disabled = false } = {}) {
  const node = el("button", { class: `delivery-button${tone ? ` ${tone}` : ""}`, type: "button", text: label, "aria-description": description });
  node.disabled = disabled;
  if (onPress) node.addEventListener("click", onPress);
  return node;
}

// ---- a request's answers ----

const READING = "Reading the answers…";

function recommendationOf(request, answer) {
  const found = request.recommendation;
  if (found?.source !== "orbit_checked" || String(found.answer) !== String(answer.id)) return null;
  return { reason: found.reason, checkedAt: found.checked_at };
}

/// The words under a request that say where its recommendation stands, when no
/// answer is marked as recommended.
function unmarkedNote(request) {
  const found = request.recommendation;
  if (found?.source === "orbit_checked") return "";
  if (requestHasActs(request)) return "Orbit has not checked this request.";
  const label = found && request.answers.find((answer) => String(answer.id) === String(found.answer))?.label;
  if (!label) return "";
  return found.source === "agent_opinion"
    ? `The agent suggests “${label}”. Orbit has not checked that.`
    : `Orbit suggested “${label}” and could not check it now.`;
}

/// An older Orbit does not say whether an answer can be undone.
const UNSTATED = { state: "not_stated", sentence: "This Orbit does not say whether this can be undone." };

/// Everything a press would run, as Orbit reads it.
function accountNode(request) {
  return keepsFold(el("details", { class: "for-you-account" }, [
    el("summary", { text: "See exactly what would run" }),
    buildActAccount(request),
  ]), request.id);
}

/// A fold that stays as the operator left it when the card is drawn again.
function keepsFold(details, key) {
  details.open = unfolded.has(key);
  details.addEventListener("toggle", () => {
    if (details.open) unfolded.add(key);
    else unfolded.delete(key);
  });
  return details;
}

/// One call in a sentence, as Orbit reads it.
function callWords(act) {
  const card = act.card || {};
  const mono = (text) => el("span", { class: "mono", text });
  if (act.kind === "free_form") return ["Runs ", mono(act.command || ""), ` on ${card.host || "this host"}${card.user ? ` as ${card.user}` : ""}. `];
  if (act.kind === "script") return ["Runs the script ", mono(act.script || ""), ". "];
  return card.preview ? [`${card.preview}. `] : ["Calls ", mono(act.tool || ""), ". "];
}

/// The words of an answer that may run something: Orbit's, never the agent's
/// own label.
function actWords(answers, answer) {
  const runs = (candidate) => (candidate.acts || []).length > 0;
  const alike = answers.filter((candidate) => runs(candidate) === runs(answer));
  const which = alike.length > 1 ? `option ${answers.indexOf(answer) + 1}` : "";
  if (!runs(answer)) return { label: which ? `Choose ${which}` : "Refuse", does: "Nothing runs, and the agent is told." };
  return { label: `Allow ${which || "it"}`, more: "…", does: [...answer.acts.flatMap(callWords), "Orbit does it, not the agent."] };
}

/// What a request says, with its writer named: only Orbit's own words stand bare.
function askedWords(item, request) {
  if (!request.summary) return "";
  const plugin = item.detail?.plugin || request.plugin_apply?.plugin;
  const writer = {
    act_request: "The agent",
    agent_request: "The agent",
    plugin_request: plugin ? `The ${plugin} plugin` : "The plugin",
  }[request.gate];
  return writer ? `${writer} writes: “${request.summary}”` : request.summary;
}

function decisionCard(item, hooks) {
  const { load, outcome, answering: busy, refusal } = readDecision(item, hooks);
  if (load.state === "loading") return { pending: READING, choices: [] };
  if (load.state === "error" && load.code !== "request_not_found" && load.status !== 404) {
    return { why: [[`The answers could not be read: ${load.message}`]], reread: () => rereadDecision(item, hooks), choices: [] };
  }
  const { request } = load;
  if (!request || request.state !== "open") {
    return {
      why: [[request ? closedDecisionLine(request.state) : load.message || "This request is no longer open."]],
      choices: [{ id: "dismiss", label: "Take it off the page", does: "Changes nothing.", run: () => dismissClosedItem(item, hooks), local: true }],
    };
  }
  const acts = requestHasActs(request);
  const answers = Array.isArray(request.answers) ? request.answers : [];
  const why = [askedWords(item, request), request.human_action && `Do this: ${request.human_action}`].filter(Boolean).map((text) => [text]);
  if (request.derived_answers?.state === "unavailable") {
    why.push([`Some answers could not be checked: ${request.derived_answers.reason || "the evidence is not available"}`]);
  }
  // An answer Orbit has just refused stays on the card, switched off.
  const off = outcome?.state === "refused" && !outcome.lost ? String(outcome.answer) : null;
  const choices = answers.map((answer) => (String(answer.id) === off || answerIsRefused(answer) ? {
    id: String(answer.id),
    label: (acts && actWords(answers, answer).label) || answer.label || String(answer.id),
    does: String(answer.id) === off ? "Not possible now." : "Not possible now. “See exactly what would run” says why.",
    disabled: true,
  } : {
    id: String(answer.id),
    label: answer.label || String(answer.id),
    does: answer.consequence || "",
    ...(acts ? actWords(answers, answer) : {}),
    undo: answer.undo || UNSTATED,
    recommended: recommendationOf(request, answer),
    refusal,
    busy,
    // A request that closed meanwhile takes the entry off the page with a line
    // of its own: this answer did nothing and must not be reported as given.
    run: async () => {
      let closed = false;
      await submitDecisionAnswer(item, request, String(answer.id), "", {
        ...hooks,
        onStaleDecision: (...args) => { closed = true; hooks.onStaleDecision(...args); },
      });
      return { closed };
    },
    refused: () => {
      const last = readDecision(item, hooks).outcome;
      return last?.state === "refused" ? last.text : "";
    },
    done: `${item.refs.task_id || request.id}: “${(acts && actWords(answers, answer).label) || answer.label || answer.id}”.`,
  }));
  // A stopped task Orbit asks about can also begin anew. Leaving it comes last.
  if (request.gate === "block_triage" && request.raised_by === "final_recovery") {
    const last = choices.findIndex((choice) => choice.id === "dismiss");
    choices.splice(last < 0 ? choices.length : last, 0, { ...startOverChoice(item), refusal, busy });
  }
  const refused = off && answers.find((answer) => String(answer.id) === off);
  choices.sort((left, right) => Number(Boolean(right.recommended)) - Number(Boolean(left.recommended)));
  return {
    why,
    choices,
    before: [buildDecisionResumeHint(request), acts ? accountNode(request) : null],
    refused: outcome?.state === "refused" ? { ...outcome, label: refused && ((acts && actWords(answers, refused).label) || refused.label) } : null,
    note: unmarkedNote(request),
  };
}

// ---- everything else ----

/// An item whose next step stands elsewhere, or is one call.
function plainCard(item, action, hooks) {
  const reason = (typeof item.reason_full === "string" && item.reason_full) || item.reason || "";
  if (action.press) {
    const node = buildNextPressButton(item, item.next, null, hooks, { label: action.label, className: "delivery-button" });
    return { why: [[reason]], choices: [{ id: "press", node, does: item.next.summary || "" }] };
  }
  if (action.open) {
    const choices = canDismissCardWithoutOpenRequest(item)
      ? [{ id: "dismiss", label: "Take it off the page", does: "Changes nothing. It stays in Tasks.", run: () => dismissClosedItem(item, hooks), local: true }]
      : [];
    return { why: [[reason]], before: [buildAttentionDetailParts(item, hooks).next], choices };
  }
  return { why: [[reason]], choices: [{ id: "lead", node: action.node, does: item.next?.summary || "" }] };
}

/// A host that needs a person to sign in. Orbit reads the sign-in with the page.
function signInCard(item, hooks) {
  const failing = (item.detail.checks || []).filter((check) => check?.status !== "ok");
  const host = item.host?.name || "that host";
  const github = failing.length > 0 && failing.every((check) => check.check === "github-auth");
  const why = github
    ? ["Orbit cannot sign in for you. On ", el("span", { class: "mono", text: host }), ", run ", el("span", { class: "mono", text: "gh auth login" }), "."]
    : [`Orbit cannot sign in for you. ${item.next?.summary || item.reason || ""}`];
  return {
    why: [why],
    choices: [{
      id: "check",
      label: "Check again",
      does: "Reads the sign-in once more. This entry goes when it works.",
      undo: { state: "yes", sentence: "Changes nothing." },
      local: true,
      run: () => hooks.reread(),
    }],
  };
}

/// Residents that cannot wake: the page where a person sees to them. Where its
/// next step can be made here, the card offers that press; otherwise it leads
/// to the residents.
function residentCard(item, action, hooks) {
  const why = [["The routine that wakes the residents is off. What agents would settle stays open until it is on again."]];
  if (action.press) {
    const node = buildNextPressButton(item, item.next, null, hooks, { label: action.label, className: "delivery-button" });
    return { why, choices: [{ id: "lead", node, does: item.next?.summary || "" }] };
  }
  const node = action.node || bindItemNavLink(el("a", { class: "delivery-button", text: "Open residents" }), "#tasks/residents", item);
  return {
    why,
    choices: [{
      id: "lead",
      node,
      does: "Leads to the page of the residents.",
      undo: { state: "yes", sentence: "Changes nothing." },
    }],
  };
}

function contentOf(item, action, hooks) {
  if (item.refs?.decision_id) return decisionCard(item, hooks);
  const waiting = item.kind === "review_waiting" ? item.detail?.waiting_on : "";
  if (waiting === "completion_hold") return mergeCard(item, hooks.redrawDetail);
  if (waiting === "approval" && item.refs.claim_id) return approvalCard(item, hooks.redrawDetail);
  if (waitsMerged(item)) return mergedCard(item);
  if (item.kind === "host_unhealthy" && item.detail?.sign_in_needed === true) return signInCard(item, hooks);
  if (nobodyOnDuty(item)) return residentCard(item, action, hooks);
  return plainCard(item, action, hooks);
}

// ---- drawing ----

function finalWords(undo) {
  if (!undo?.sentence) return null;
  const final = undo.state !== "yes";
  const text = undo.state === "not_stated" ? `${undo.sentence} Take it as final.` : undo.sentence;
  return el("span", { class: final ? "for-you-final" : "", text });
}

function doesNode(choice) {
  const { recommended } = choice;
  const parts = Array.isArray(choice.does) ? choice.does : [choice.does];
  const checked = recommended?.checkedAt ? ` Checked at ${clockText(recommended.checkedAt)}.` : "";
  return el("p", { class: "for-you-does" }, [
    recommended
      ? el("span", { class: "for-you-recommended" }, [el("b", { text: "Recommended:" }), ` ${recommended.reason}${checked}`])
      : null,
    ...parts,
    choice.undo ? " " : null,
    finalWords(choice.undo),
  ].filter(Boolean));
}

/// Send one answer. A refusal stays on the card; an answer that went through
/// takes the entry off the page.
async function answer(item, choice, words, hooks) {
  if (sending.has(item.id)) return;
  const visit = captureWorkspaceVisit();
  sending.add(item.id);
  asking.delete(item.id);
  refusals.delete(item.id);
  hooks.redrawDetail();
  let refused = "";
  let result = null;
  try {
    result = await choice.run(words);
    refused = choice.refused?.() || "";
  } catch (error) {
    refused = refusalText(error);
    refusals.set(item.id, { text: refused, lost: error?.unconfirmed === true });
  }
  sending.delete(item.id);
  if (!visit.isCurrent()) return;
  // The pressed button is switched off now, and would take the focus with it.
  if (refused) hooks.redrawDetail({ focus: ".for-you-card" });
  else if (choice.local || result?.closed === true) hooks.redrawDetail();
  else hooks.answered(item, typeof choice.done === "function" ? choice.done(result) : choice.done, choice.takeBack);
}

function askNode(item, choice, hooks) {
  const state = asking.get(item.id);
  const close = () => {
    asking.delete(item.id);
    hooks.redrawDetail({ focus: ".for-you-card" });
  };
  if (!choice.ask) {
    return el("div", { class: "for-you-ask final", role: "group", "aria-label": `${choice.label}?` }, [
      el("p", {}, [el("b", { text: `${choice.label}?` }), " ", ...[choice.loses || choice.does].flat(), " ", finalWords(choice.undo)]),
      el("div", { class: "for-you-ask-acts" }, [
        button(choice.label, "recover", () => { void answer(item, choice, "", hooks); }),
        button(choice.keep || "Go back", "", close),
      ]),
    ]);
  }
  const field = el("textarea", { class: "for-you-words", rows: "3", "aria-label": choice.ask.words });
  field.placeholder = choice.ask.words;
  field.value = state.words;
  const confirm = button(choice.ask.confirm, "", () => { void answer(item, choice, field.value.trim(), hooks); }, { disabled: !state.words.trim() });
  field.addEventListener("input", () => {
    state.words = field.value;
    confirm.disabled = !field.value.trim();
  });
  return el("div", { class: "for-you-ask" }, [
    field,
    el("div", { class: "for-you-ask-acts" }, [confirm, button("Go back", "", close)]),
  ]);
}

function choiceNode(item, choice, hooks) {
  if (asking.get(item.id)?.id === choice.id) return el("li", { class: "for-you-choice" }, [askNode(item, choice, hooks)]);
  let control = choice.node;
  if (choice.href) {
    control = isHttpUrl(choice.href)
      ? el("a", { class: "delivery-button", href: choice.href, target: "_blank", rel: "noopener noreferrer", text: choice.label })
      : el("span", { text: choice.label });
  } else if (!control) {
    const asks = Boolean(choice.ask) || (choice.undo && choice.undo.state !== "yes");
    control = button(`${choice.label}${choice.more || ""}`, choice.recommended ? "go" : "", () => {
      if (!asks) {
        void answer(item, choice, "", hooks);
        return;
      }
      asking.set(item.id, { id: choice.id, words: "" });
      // Never on the button that makes a final answer: a second Enter would press it.
      hooks.redrawDetail({ focus: choice.ask ? ".for-you-ask textarea" : ".for-you-ask button:last-child" });
    }, { description: choice.refusal || null, disabled: Boolean(choice.disabled || choice.refusal || choice.busy) || sending.has(item.id) });
  }
  return el("li", { class: "for-you-choice" }, [control, doesNode(choice)]);
}

/// `lost` is an answer that was sent and got no reply: what it did is not known.
/// A long reason is written for a terminal, with paths and commands, and folds.
function refusalNode({ text, lost, label }, key) {
  if (lost) return el("div", { class: "for-you-told bad", role: "alert" }, [el("p", { text })]);
  const reason = asSentence(text.replace(/^Refused( \([^)]*\))?: /, "").replace(/ Nothing was changed\./, ""));
  const head = el("b", { text: label ? `“${label}” was refused. Nothing changed.` : "Nothing changed." });
  return el("div", { class: "for-you-told bad", role: "alert" }, reason.length > LONG_REASON
    ? [el("p", {}, [head]), keepsFold(el("details", { class: "for-you-causes" }, [el("summary", { text: "Why" }), el("p", { text: reason })]), key)]
    : [el("p", {}, [head, ` ${reason}`])]);
}

/// What a card says and offers for one item: the reason, the answers, and what
/// Orbit could not check. `action` is the item's one action where it has no
/// answers of its own.
export function cardBody(item, action, hooks) {
  const content = contentOf(item, action, hooks);
  const refused = refusals.get(item.id) || content.refused;
  const readOnly = content.choices.find((choice) => choice.refusal)?.refusal;
  return [
    ...(content.why || []).filter((parts) => parts.some(Boolean)).map((parts) => el("p", { class: "for-you-why" }, parts)),
    content.pending ? el("p", { class: "for-you-why for-you-pending", role: "status", text: content.pending }) : null,
    refused ? refusalNode(refused, `refusal ${item.id}`) : null,
    ...(content.before || []),
    readOnly ? answerReadOnlyNote(readOnly) : null,
    content.reread ? el("div", { class: "for-you-ask-acts" }, [button("Read it again", "", content.reread)]) : null,
    content.choices.length
      ? el("ul", { class: "for-you-choices", role: "list" }, content.choices.map((choice) => choiceNode(item, choice, hooks)))
      : null,
    content.note ? el("p", { class: "for-you-why", text: content.note }) : null,
  ].filter(Boolean);
}
