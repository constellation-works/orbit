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
  buildNextPressOutcome,
  canDismissCardWithoutOpenRequest,
  dismissClosedItem,
  linkHostFor,
  readDecision,
  rereadDecision,
  submitDecisionAnswer,
} from './attention-actions.js';
import { actAnswerEffect, actAnswerLabel, actOutcomeNotice, answerIsRefused, answerReadOnlyNote, buildActAccount, buildDecisionResumeHint, closedDecisionLine, requestHasActs } from './decision-act.js';
import { approvalCard, forgetDeliveries, mergeCard, mergedCard, startOverChoice } from './for-you-delivery.js';
import { asSentence, closedAnswerStatus, credentialConfigCheckNames, nobodyOnDuty, signInCheckNames, waitsMerged, workStoppingCheckNames } from './for-you-words.js';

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

/// A fold that stays as the operator left it when the card is drawn again.
function keepsFold(details, key) {
  details.open = unfolded.has(key);
  details.addEventListener("toggle", () => {
    if (details.open) unfolded.add(key);
    else unfolded.delete(key);
  });
  return details;
}

/// Put the effect in the confirmation. The act card already shows it.
function actWords(request, answer) {
  const effect = actAnswerEffect(request, answer);
  return {
    label: actAnswerLabel(request, answer),
    does: effect || "This choice runs no calls.",
    confirmAction: Boolean(effect),
    compact: true,
  };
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
  const refused = outcome?.state === "refused" ? outcome : null;
  if (load.state === "loading") return { pending: READING, refused, choices: [] };
  if (load.state === "error" && load.code !== "request_not_found" && load.status !== 404) {
    return {
      why: [[`The answers could not be read: ${load.message}`]],
      refused,
      reread: () => rereadDecision(item, hooks),
      choices: [],
    };
  }
  const { request } = load;
  if (!request || request.state !== "open") {
    return {
      why: [[request ? closedDecisionLine(request.state, request.superseded_reason) : load.message || "This request is no longer open."]],
      choices: [{ id: "dismiss", label: "Take it off the page", does: "Changes nothing.", run: () => dismissClosedItem(item, hooks), local: true }],
    };
  }
  const acts = requestHasActs(request);
  const answers = Array.isArray(request.answers) ? request.answers : [];
  const untrustedSummary = ["act_request", "agent_request", "plugin_request"].includes(request.gate);
  const heading = !acts && !untrustedSummary && typeof request.summary === "string" ? request.summary.trim() : "";
  const why = [acts || heading ? null : askedWords(item, request), request.human_action && `Do this: ${request.human_action}`].filter(Boolean).map((text) => [text]);
  if (request.derived_answers?.state === "unavailable") {
    why.push([`Some answers could not be checked: ${request.derived_answers.reason || "the evidence is not available"}`]);
  }
  // An answer Orbit has just refused stays on the card, switched off.
  const off = refused?.answer != null && !refused.lost ? String(refused.answer) : null;
  const itemAnswers = Array.isArray(item.answers) ? item.answers : [];
  const choices = answers.map((answer) => {
    const id = String(answer.id);
    if (id === off || answerIsRefused(answer)) {
      return {
        id,
        label: (acts && actWords(request, answer).label) || answer.label || id,
        does: id === off ? "Not possible now." : "Not possible now. The exact call says why.",
        disabled: true,
      };
    }
    const listedAnswer = itemAnswers.find((entry) => String(entry?.id) === id);
    const noChange = listedAnswer?.changes === false
      || ((id === "leave" || id === "dismiss") && !answer.option && !(Array.isArray(answer.acts) && answer.acts.length));
    const undo = answer.undo || UNSTATED;
    return {
      id,
      label: answer.label || id,
      does: answer.consequence || "",
      ...(acts ? actWords(request, answer) : {}),
      undo,
      hideUndo: noChange && Boolean(answer.consequence) && undo.state === "yes",
      recommended: recommendationOf(request, answer),
      refusal,
      busy,
      run: () => submitDecisionAnswer(item, request, id, "", hooks),
      done: `${item.refs.task_id || request.id}: “${(acts && actWords(request, answer).label) || answer.label || id}”.`,
    };
  });
  // A stopped task Orbit asks about can also begin anew. Leaving it comes last.
  if (request.gate === "block_triage" && request.raised_by === "final_recovery") {
    const last = choices.findIndex((choice) => choice.id === "dismiss");
    choices.splice(last < 0 ? choices.length : last, 0, { ...startOverChoice(item), refusal, busy });
  }
  const refusedAnswer = off && answers.find((answer) => String(answer.id) === off);
  choices.sort((left, right) => Number(Boolean(right.recommended)) - Number(Boolean(left.recommended)));
  return {
    heading,
    ownHeading: acts,
    why,
    choices,
    actChoices: acts,
    before: [buildDecisionResumeHint(request), acts ? buildActAccount(request, {
      linkTask: (link, id) => bindItemNavLink(link, `#tasks?open=${encodeURIComponent(id)}`, item),
    }) : null],
    refused: refusedAnswer
      ? { ...refused, label: (acts && actWords(request, refusedAnswer).label) || refusedAnswer.label }
      : refused,
    note: acts ? "" : unmarkedNote(request),
  };
}

// ---- everything else ----

/// An item whose next step stands elsewhere, or is one call.
function plainCard(item, action, hooks, heading = "") {
  const raw = (typeof item.reason_full === "string" && item.reason_full) || item.reason || "";
  const trimmed = raw.trim();
  const reason = !trimmed || trimmed === String(heading || "").trim() ? "" : raw;
  const why = reason ? [[reason]] : [];
  if (action.press) {
    const node = buildNextPressButton(item, item.next, null, hooks, { label: action.label, className: "delivery-button" });
    return {
      why,
      before: [buildNextPressOutcome(item, null, hooks)],
      choices: [{ id: "press", node, does: item.next.summary || "" }],
    };
  }
  if (action.open) {
    const choices = canDismissCardWithoutOpenRequest(item)
      ? [{ id: "dismiss", label: "Take it off the page", does: "Changes nothing. It stays in Tasks.", run: () => dismissClosedItem(item, hooks), local: true }]
      : [];
    return { why, before: [buildAttentionDetailParts(item, hooks).next], choices };
  }
  return { why, choices: [{ id: "lead", node: action.node, does: item.next?.summary || "" }] };
}

function checkStatusPill(status) {
  const tone = status === "error" ? "danger" : "warning";
  return el("span", { class: "pill for-you-check-status", "data-tone": tone, text: status || "warning" });
}

function workspaceLabel(item) {
  const name = item.workspace?.name || "";
  const id = item.workspace?.id || "";
  if (name && id && name !== id) return `${name} (${id})`;
  return name || id || "";
}

function hostScopeFacts(item) {
  const host = item.host?.name || item.host?.machine_id || "Unknown host";
  const ws = workspaceLabel(item);
  const rows = [
    el("div", { class: "attention-fact" }, [
      el("dt", { class: "attention-fact-label", text: "Host" }),
      el("dd", { class: "attention-fact-value mono", text: host }),
    ]),
  ];
  if (ws) {
    rows.push(el("div", { class: "attention-fact" }, [
      el("dt", { class: "attention-fact-label", text: "Workspace" }),
      el("dd", { class: "attention-fact-value", text: ws }),
    ]));
  }
  return el("dl", { class: "attention-facts for-you-host-facts" }, rows);
}

function checkRow(check, host, isSignIn) {
  const isGithub = isSignIn && check.check === "github-auth";
  const message = isGithub
    ? ["Orbit cannot sign in for you. On ", el("span", { class: "mono", text: host }), ", run ", el("span", { class: "mono", text: "gh auth login" }), "."]
    : isSignIn
      ? ["Orbit cannot sign in for you.", check.message ? ` ${check.message}` : ""]
      : [check.message || ""];
  const children = [
    el("div", { class: "for-you-check-head" }, [
      el("span", { class: "for-you-check-name mono", text: check.check || "check" }),
      checkStatusPill(check.status),
    ]),
    message.some(Boolean) ? el("p", { class: "for-you-check-message" }, message) : null,
    !isGithub && check.remediation
      ? el("p", { class: "for-you-check-remediation", text: check.remediation })
      : null,
  ].filter(Boolean);
  return el("li", { class: "for-you-check-item" }, children);
}

function checkGroupNode(label, checks, host, isSignIn) {
  return el("section", { class: "for-you-check-group" }, [
    label ? el("h4", { class: "for-you-check-group-title", text: label }) : null,
    el("ul", { class: "for-you-check-list", role: "list" }, checks.map((check) => checkRow(check, host, isSignIn))),
  ].filter(Boolean));
}

function isDoctorHostItem(item) {
  if (item?.kind !== "host_unhealthy") return false;
  return item.detail?.cause === "doctor" || (!item.detail?.cause && Array.isArray(item.detail?.checks));
}

/// A host whose doctor checks failed or warned: shows the affected host and
/// workspace, separates blocking checks, credential configuration and genuine
/// sign-in guidance, and describes honestly what Check again re-reads.
function hostHealthCard(item, action, hooks) {
  const detail = item.detail || {};
  const host = item.host?.name || item.host?.machine_id || "that host";
  const allChecks = (Array.isArray(detail.checks) ? detail.checks : []).filter((check) => check && check.status !== "ok");
  const hasTypedSignIn = Array.isArray(detail.sign_in_checks);
  const signInSet = new Set(signInCheckNames(item));
  const credConfigSet = new Set(credentialConfigCheckNames(item));
  const workStoppingSet = new Set(workStoppingCheckNames(item));
  const matchesSignIn = (check) => (hasTypedSignIn
    ? signInSet.has(check.check)
    : detail.sign_in_needed === true
      && (check.check === "github-auth" || String(check.check || "").startsWith("provider-auth:")));
  const signInChecks = allChecks.filter(matchesSignIn);
  const blockingChecks = allChecks.filter((check) => !matchesSignIn(check)
    && (check.status === "error" || workStoppingSet.has(check.check)));
  const credConfigChecks = allChecks.filter((check) => !matchesSignIn(check)
    && !blockingChecks.includes(check)
    && credConfigSet.has(check.check));
  const otherChecks = allChecks.filter((check) => !matchesSignIn(check)
    && !blockingChecks.includes(check)
    && !credConfigChecks.includes(check));
  const signInOnly = detail.sign_in_needed === true
    && signInChecks.length > 0
    && blockingChecks.length === 0
    && credConfigChecks.length === 0
    && otherChecks.length === 0
    && !detail.checks_truncated;

  const before = [hostScopeFacts(item)];
  const why = [];
  if (signInOnly && signInChecks.length === 1 && signInChecks[0].check === "github-auth") {
    why.push(["Orbit cannot sign in for you. On ", el("span", { class: "mono", text: host }), ", run ", el("span", { class: "mono", text: "gh auth login" }), "."]);
  } else if (allChecks.length) {
    const groups = [];
    if (blockingChecks.length) groups.push(checkGroupNode("Blocking checks", blockingChecks, host, false));
    if (signInChecks.length) groups.push(checkGroupNode("Sign-in required", signInChecks, host, true));
    if (credConfigChecks.length) groups.push(checkGroupNode("Credential configuration", credConfigChecks, host, false));
    if (otherChecks.length) groups.push(checkGroupNode("Other warnings", otherChecks, host, false));
    before.push(el("div", { class: "for-you-check-groups" }, groups));
    if (detail.checks_truncated) {
      before.push(el("p", { class: "for-you-why for-you-pending", text: "Additional checks are omitted here. Run orbit doctor to see all." }));
    }
  } else if (detail.sign_in_needed === true) {
    why.push([`Orbit cannot sign in for you. ${item.next?.summary || item.reason || ""}`]);
  } else {
    why.push([(typeof item.reason_full === "string" && item.reason_full) || item.reason || ""]);
    if (item.next?.summary) why.push([item.next.summary]);
  }

  const checkAgainDoes = signInOnly
    ? "Re-reads the health report for this workspace. Clears only when the sign-in check passes."
    : detail.sign_in_needed === true
      ? "Re-reads the health report for this workspace. Unrelated failing checks remain until fixed."
      : "Re-reads the health report for this workspace.";

  const choices = [];
  if (action.node) {
    choices.push({
      id: "lead",
      node: action.node,
      does: "Opens Doctor for the checks above.",
      undo: { state: "yes", sentence: "Changes nothing." },
    });
  }
  choices.push({
    id: "check",
    label: "Check again",
    does: checkAgainDoes,
    undo: { state: "yes", sentence: "Changes nothing." },
    local: true,
    run: () => hooks.reread(),
  });

  return { why, before, choices };
}

/// Residents that cannot wake: the page where a person sees to them. Where its
/// next step can be made here, the card offers that press; otherwise it leads
/// to the residents.
function residentCard(item, action, hooks) {
  const why = [["The routine that wakes the residents is off. What agents would settle stays open until it is on again."]];
  if (action.press) {
    const node = buildNextPressButton(item, item.next, null, hooks, { label: action.label, className: "delivery-button" });
    return {
      why,
      before: [buildNextPressOutcome(item, null, hooks)],
      choices: [{ id: "lead", node, does: item.next?.summary || "" }],
    };
  }
  const node = action.node || (linkHostFor(item) !== undefined
    ? bindItemNavLink(el("a", { class: "delivery-button", text: "Open residents" }), "#tasks/residents", item)
    : null);
  if (!node) return { why, choices: [] };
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

function contentOf(item, action, hooks, heading = "") {
  if (item.refs?.decision_id) return decisionCard(item, hooks);
  const waiting = item.kind === "review_waiting" ? item.detail?.waiting_on : "";
  if (waiting === "completion_hold") return mergeCard(item, hooks.redrawDetail);
  if (waiting === "approval" && item.refs.claim_id) return approvalCard(item, hooks.redrawDetail);
  if (waitsMerged(item)) return mergedCard(item);
  if (isDoctorHostItem(item)) return hostHealthCard(item, action, hooks);
  if (nobodyOnDuty(item)) return residentCard(item, action, hooks);
  return plainCard(item, action, hooks, heading);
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
  const showUndo = !choice.compact && !choice.hideUndo && Boolean(choice.undo);
  return el("p", { class: "for-you-does" }, [
    recommended
      ? el("span", { class: "for-you-recommended" }, [el("b", { text: "Recommended:" }), ` ${recommended.reason}${checked}`])
      : null,
    ...(choice.compact ? [] : parts),
    showUndo ? " " : null,
    showUndo ? finalWords(choice.undo) : null,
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
  let result = null;
  let failed = false;
  try {
    result = await choice.run(words);
  } catch (error) {
    failed = true;
    const status = closedAnswerStatus(error);
    refusals.set(item.id, {
      text: status || refusalText(error),
      neutral: Boolean(status),
      lost: error?.unconfirmed === true,
    });
  }
  sending.delete(item.id);
  if (!visit.isCurrent()) return;
  // The pressed button is switched off now, and would take the focus with it.
  if (failed || result?.refused === true) hooks.redrawDetail({ focus: ".for-you-card" });
  else if (choice.local || result?.applied === false) hooks.redrawDetail();
  else {
    const done = typeof choice.done === "function" ? choice.done(result) : choice.done;
    const rows = result?.request?.resolution?.act_apply?.rows;
    const failedCall = Array.isArray(rows) && rows.some((row) => row.state === "failed" || row.state === "unknown");
    hooks.answered(item, done, choice.takeBack, failedCall ? actOutcomeNotice(result.request) : null);
  }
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
    const asks = choice.confirmAction || Boolean(choice.ask) || (choice.undo && choice.undo.state !== "yes");
    const tone = choice.recommended ? "go" : choice.confirmAction ? "act-approval" : "";
    control = button(`${choice.label}${choice.more || ""}`, tone, () => {
      if (!asks) {
        void answer(item, choice, "", hooks);
        return;
      }
      asking.set(item.id, { id: choice.id, words: "" });
      // Never on the button that makes a final answer: a second Enter would press it.
      hooks.redrawDetail({ focus: choice.ask ? ".for-you-ask textarea" : ".for-you-ask button:last-child" });
    }, { description: choice.refusal || null, disabled: Boolean(choice.disabled || choice.refusal || choice.busy) || sending.has(item.id) });
  }
  return el("li", { class: "for-you-choice" }, [control, choice.compact && !choice.recommended ? null : doesNode(choice)]);
}

/// `lost` is an answer that was sent and got no reply: what it did is not known.
/// A long reason is written for a terminal, with paths and commands, and folds.
function refusalNode({ text, lost, neutral, unconfirmed, label }, key) {
  if (neutral) return el("div", { class: "for-you-told neutral", role: "status" }, [el("p", { text })]);
  if (lost || unconfirmed) return el("div", { class: "for-you-told bad", role: "alert" }, [el("p", { text })]);
  const reason = asSentence(text.replace(/^Refused( \([^)]*\))?: /, "").replace(/ Nothing was changed\./, ""));
  const head = el("b", { text: label ? `“${label}” was refused. Nothing changed.` : "Nothing changed." });
  return el("div", { class: "for-you-told bad", role: "alert" }, reason.length > LONG_REASON
    ? [el("p", {}, [head]), keepsFold(el("details", { class: "for-you-causes" }, [el("summary", { text: "Why" }), el("p", { text: reason })]), key)]
    : [el("p", {}, [head, ` ${reason}`])]);
}

/// What a card says and offers for one item: the reason, the answers, and what
/// Orbit could not check. `action` is the item's one action where it has no
/// answers of its own. `shownHeading` names a heading already rendered above
/// this body so a matching reason is not repeated.
export function cardBody(item, action, hooks, { heading = "", shownHeading = "" } = {}) {
  const content = contentOf(item, action, hooks, heading || shownHeading);
  const refused = refusals.get(item.id) || content.refused;
  const readOnly = content.choices.find((choice) => choice.refusal)?.refusal;
  const title = content.ownHeading ? "" : (content.heading || heading);
  return [
    title ? el("h3", { class: "for-you-detail-title", text: title }) : null,
    ...(content.why || []).filter((parts) => parts.some(Boolean)).map((parts) => el("p", { class: "for-you-why" }, parts)),
    content.pending ? el("p", { class: "for-you-why for-you-pending", role: "status", text: content.pending }) : null,
    refused ? refusalNode(refused, `refusal ${item.id}`) : null,
    ...(content.before || []),
    readOnly ? answerReadOnlyNote(readOnly) : null,
    content.reread ? el("div", { class: "for-you-ask-acts" }, [button("Read it again", "", content.reread)]) : null,
    content.choices.length
      ? el("ul", {
        class: content.actChoices ? "for-you-choices for-you-act-choices" : "for-you-choices",
        role: "list",
      }, content.choices.map((choice) => choiceNode(item, choice, hooks)))
      : null,
    content.note ? el("p", { class: "for-you-why", text: content.note }) : null,
  ].filter(Boolean);
}
