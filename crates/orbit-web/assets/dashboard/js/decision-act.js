// Approval cards show Orbit's summary first. A complete preview can fold
// exact calls, but a command, unfamiliar call, or current refusal stays open.
// The detailed account keeps the stored inputs, digest and raiser's words.
import {
  bindRunLink, bindTaskLink, copyWithFeedback, el, formatDateTime, pinnedInfoHint, relativeTime, statusPill,
} from './common.js';

function answers(request) {
  return Array.isArray(request?.answers) ? request.answers : [];
}

function actsOf(answer) {
  return Array.isArray(answer?.acts) ? answer.acts : [];
}

// Why this session cannot answer `request`, or "" when it can. The request's
// own read carries the owner's verdict.
export function answerRefusal(request) {
  const capability = request?.capabilities?.decision_answer;
  if (!capability || capability.authorized === true) return "";
  return capability.reason || "Answering requires the operator session.";
}

// Shown once above the disabled answers, its reason behind the info icon.
export function answerReadOnlyNote(reason) {
  return el("div", { class: "decision-read-only" }, ["Read-only", pinnedInfoHint(reason)]);
}

// Whether a decision answer refusal means the request is no longer open
// (superseded, expired, already answered, or gone).
export function isStaleDecisionRefusal(error) {
  return error?.code === "request_superseded"
    || error?.code === "request_expired"
    || error?.code === "request_not_found";
}

// One plain line describing why an answer to a closed request was refused.
export function staleDecisionLine(error, requestState = "", supersededReason = "") {
  if (requestState === "answered" || /already answered/i.test(error?.message || "")) {
    return "This decision was already answered — nothing was applied.";
  }
  if (requestState === "expired" || error?.code === "request_expired") {
    return "This decision expired — nothing was applied.";
  }
  if (requestState === "superseded" || error?.code === "request_superseded") {
    const reason = typeof supersededReason === "string" ? supersededReason.trim() : "";
    return reason
      ? `This decision was withdrawn because ${reason} — nothing was applied.`
      : "This decision was superseded — nothing was applied.";
  }
  return "This decision is no longer open — nothing was applied.";
}

// One plain line for a decision card whose request is no longer open.
export function closedDecisionLine(state, supersededReason = "") {
  if (state === "answered") return "This decision was already answered.";
  if (state === "expired") return "This decision expired.";
  if (state === "superseded") {
    const reason = typeof supersededReason === "string" ? supersededReason.trim() : "";
    return reason
      ? `This decision was withdrawn because ${reason}.`
      : "This decision was superseded.";
  }
  return "This decision is no longer open.";
}

// Whether an attached act card says Orbit refuses the call right now.
export function actCardRefused(card) {
  if (!card || typeof card !== "object") return false;
  if (card.admission?.allowed === false) return true;
  if (card.unavailable) return true;
  if (card.bytes_changed === true) return true;
  if (card.at_head_matches === false) return true;
  if (card.args !== undefined && !Array.isArray(card.args)) return true;
  return false;
}

// Whether any act on `answer` is currently refused by Orbit's own check.
export function answerIsRefused(answer) {
  return actsOf(answer).some((act) => actCardRefused(act?.card));
}

// Provenance of one answer's recommendation. Only a matching, non-refused
// `orbit_checked` recommendation carries `checked: true` and the unqualified
// "Recommended" label.
export function recommendationMark(request, answer) {
  const answerId = String(answer?.id ?? "");
  if (!answerId) return null;
  const found = request?.recommendation;
  const selected = request?.recommended != null
    ? String(request.recommended) === answerId
    : answer.recommended === true;
  // Closed records preserve the pick but omit its check at the time.
  if (request?.state && request.state !== "open") {
    if (!selected) return null;
    return request.raised_by === "agent_request"
      ? { checked: false, label: "Agent pick", raiserLabel: " · agent pick" }
      : { checked: false, label: "Suggested", raiserLabel: " · suggested" };
  }
  if (found === null) return null;
  if (found && typeof found === "object") {
    if (String(found.answer ?? "") !== answerId) return null;
    if (found.source === "orbit_checked") {
      if (typeof request?.recommended === "string" && request.recommended && request.recommended !== answerId) {
        return null;
      }
      if (answerIsRefused(answer)) return null;
      return { checked: true, source: "orbit_checked", label: "Recommended", raiserLabel: " · recommended" };
    }
    if (found.source === "agent_opinion") {
      return { checked: false, source: "agent_opinion", label: "Agent pick (unchecked)", raiserLabel: " · raiser's pick (unchecked)" };
    }
    return { checked: false, source: found.source || "not_checked", label: "Suggested (unchecked)", raiserLabel: " · suggested (unchecked)" };
  }
  if (selected) {
    return { checked: false, source: "not_checked", label: "Suggested (unchecked)", raiserLabel: " · suggested (unchecked)" };
  }
  return null;
}

// The recommended answer id when Orbit checked it and no act card refuses it;
// null otherwise. Never treats an unchecked selection or refusal as recommended.
export function effectiveRecommended(request) {
  const found = request?.recommendation;
  if (found?.source !== "orbit_checked") return null;
  const answerId = typeof found.answer === "string" && found.answer ? found.answer : null;
  if (!answerId) return null;
  if (typeof request?.recommended === "string" && request.recommended && request.recommended !== answerId) {
    return null;
  }
  const answer = answers(request).find((candidate) => String(candidate.id) === answerId);
  if (!answer || answerIsRefused(answer)) return null;
  return answerId;
}

// Resume guidance for a blocked run whose requeue lacks a failure-handoff
// receipt, or a clear notice when resumability could not be checked without
// side effects.
export function buildDecisionResumeHint(request) {
  const check = request?.resume_check;
  if (!check || typeof check !== "object") return null;
  if (check.state === "resumable" && typeof check.command === "string" && check.command.trim()) {
    const command = check.command.trim();
    const copy = el("button", {
      class: "doctor-copy",
      type: "button",
      text: "copy",
      "aria-label": `Copy command ${command}`,
      "aria-description": `Copy: ${command}`,
    });
    copy.setAttribute("aria-live", "polite");
    copy.addEventListener("click", (event) => {
      event.stopPropagation();
      copyWithFeedback(copy, command);
    });
    return el("div", { class: "decision-resume-hint" }, [
      el("span", { class: "decision-resume-label", text: "Resume the run" }),
      el("div", { class: "decision-resume-row" }, [
        el("code", { class: "mono", text: command }),
        copy,
      ]),
    ]);
  }
  if (check.state === "unavailable") {
    const reason = typeof check.reason === "string" && check.reason.trim()
      ? `: ${check.reason.trim()}`
      : ".";
    return el("p", {
      class: "decision-resume-unavailable",
      role: "status",
      text: `Orbit could not check without side effects whether this run can be resumed${reason}`,
    });
  }
  return null;
}

// Whether any option of `request` carries an act.
export function requestHasActs(request) {
  return answers(request).some((answer) => actsOf(answer).length > 0);
}

// Requests whose details the reader opened: a card is rebuilt on every read.
const openDetails = new Set();

// What stands behind a request's own words: the exact finding and route Orbit
// recorded for whoever works at a shell. Empty when it recorded none.
export function decisionDetailText(request) {
  return typeof request?.operator_detail === "string" ? request.operator_detail.trim() : "";
}

export function buildDecisionDetails(request) {
  const text = decisionDetailText(request);
  if (!text) return null;
  const details = el("details", { class: "decision-details" }, [
    el("summary", { text: "Details" }),
    el("p", { text }),
  ]);
  details.open = openDetails.has(request.id);
  details.addEventListener("toggle", () => {
    if (details.open) openDetails.add(request.id);
    else openDetails.delete(request.id);
  });
  return details;
}

// A JSON value as the call carries it: strings quoted, objects in full.
function jsonText(value) {
  return JSON.stringify(value === undefined ? null : value, null, 2);
}

function row(label, value, options = {}) {
  const dd = el("dd", { class: options.mono ? "act-value mono" : "act-value" });
  if (value instanceof Node) dd.appendChild(value);
  else dd.textContent = value;
  return [el("dt", { class: options.mono ? "act-label mono" : "act-label", text: label }), dd];
}

function hint(value) {
  if (value === true) return "yes";
  if (value === false) return "no";
  return "not declared";
}

// What the registry declares about the tool, one line.
function registryLine(registry) {
  return [
    registry.writes === false ? "reads" : "writes",
    `destructive ${hint(registry.destructive)}`,
    `idempotent ${hint(registry.idempotent)}`,
    `open world ${hint(registry.open_world)}`,
    `operator-only ${hint(registry.operator_only)}`,
    `plugin ${registry.plugin || "no"}`,
  ].join(" · ");
}

function dryRunLine(admission) {
  if (admission?.allowed === true) return "Would be admitted";
  const parts = ["Would be refused"];
  if (admission?.denial) parts.push(admission.denial);
  const missing = Array.isArray(admission?.missing) ? admission.missing.filter(Boolean) : [];
  if (missing.length) parts.push(`missing input: ${missing.join(", ")}`);
  return parts.join(" — ");
}

// Who approves the call and why, as the card resolved it. Nothing when the
// card carries none (an answered request's act has no card).
function approvalRows(card) {
  const approval = card?.approval;
  if (!approval || typeof approval.approval !== "string") return [];
  return row("Approval", `${approval.approval} — ${approval.reason || ""}`);
}

function isScript(act) {
  return act?.kind === "script";
}

function isFreeForm(act) {
  return act?.kind === "free_form";
}

// What the act runs: the tool it calls, `script:<name>` or `free_form`.
function actTarget(act) {
  if (isFreeForm(act)) return "free_form";
  return isScript(act) ? `script:${act.script || ""}` : act?.tool || "";
}

// The act's input, field by field.
function inputRow(act) {
  const input = act.input && typeof act.input === "object" && !Array.isArray(act.input) ? act.input : {};
  const fields = Object.entries(input);
  const inputList = el("dl", { class: "act-input-fields" });
  for (const [field, value] of fields) inputList.append(...row(field, jsonText(value), { mono: true }));
  return row("Input", fields.length ? inputList : "No fields");
}

function capabilityText(caps) {
  if (!caps) return "none";
  const parts = [`network ${caps.network || "none"}`, `host ${caps.host_role || "owner"}`];
  if (caps.read_roots?.length) parts.push(`read ${caps.read_roots.join(", ")}`);
  if (caps.write_roots?.length) parts.push(`write ${caps.write_roots.join(", ")}`);
  if (caps.env_pass?.length) parts.push(`env ${caps.env_pass.join(", ")}`);
  if (caps.timeout_seconds != null) parts.push(`timeout ${caps.timeout_seconds}s`);
  if (caps.output_max_files != null) parts.push(`≤${caps.output_max_files} outputs`);
  if (caps.output_max_file_bytes != null) parts.push(`≤${caps.output_max_file_bytes} B/output`);
  return parts.join(" · ");
}

function diffNode(card) {
  const lines = String(card.diff).split("\n").map((line) => {
    const kind = line.startsWith("+++") || line.startsWith("---") ? "head"
      : line.startsWith("+") ? "add"
      : line.startsWith("-") ? "del"
      : line.startsWith("@@") ? "hunk" : "ctx";
    return el("span", { class: `script-diff-${kind}`, text: `${line}\n` });
  });
  if (card.diff_truncated) lines.push(el("span", { class: "script-diff-hunk", text: "(truncated)\n" }));
  const details = el("details", { class: "script-diff" }, [
    el("summary", { text: card.granted ? "Diff since the granted bytes" : "Files to grant" }),
    el("pre", {}, lines),
  ]);
  details.open = true;
  return details;
}

function grantLine(grant) {
  const parts = [grant?.detail || grant?.state || ""];
  if (grant?.grantor) parts.push(`by ${grant.grantor} at ${grant.granted_at || "-"} (${grant.provenance || "-"})`);
  return parts.join(" · ");
}

// A `script` act's card: the script, its grant, the input and arguments.
function scriptFields(list, act, card) {
  list.append(...row("Script", act.script || "", { mono: true }));
  if (card?.description) list.append(...row("Description", card.description));
  if (card?.entry) list.append(...row("Entry", card.entry, { mono: true }));
  list.append(...inputRow(act));
  if (!card) return;
  if (card.unavailable) {
    const unavailable = row("Script", `${card.unavailable.code}: ${card.unavailable.message}`);
    unavailable[1].classList.add("act-refused");
    list.append(...unavailable);
    return;
  }
  const args = Array.isArray(card.args) ? card.args : null;
  const argsRow = row("Arguments", args
    ? (args.length ? args.join(" ") : "None")
    : card.args?.error || "", { mono: Boolean(args?.length) });
  if (!args) argsRow[1].classList.add("act-refused");
  list.append(...argsRow);
  const grant = row("Grant", grantLine(card.grant));
  if (card.grant_and_run) grant[1].classList.add("act-refused");
  list.append(...grant);
  if (card.bytes_changed) {
    const changed = row("Script bytes", "Changed since the act was raised. Approving is refused: nothing runs and the request stays open.");
    changed[1].classList.add("act-refused");
    list.append(...changed);
  }
  if (!card.grant_and_run) {
    list.append(...row("Capabilities", capabilityText(card.granted)));
    return;
  }
  list.append(...row("Grant and run", "Approving grants the script first, with you as grantor, then runs it once"));
  list.append(...row("Requested", capabilityText(card.requested)));
  list.append(...row("Granted", capabilityText(card.granted)));
  if (card.diff) list.append(...row("Diff", diffNode(card)));
}

function nameList(names) {
  const listed = Array.isArray(names) ? names.filter(Boolean) : [];
  return listed.length ? listed.join(", ") : "none";
}

// What a line runs with, as the card states it.
function runsWithText(runsWith) {
  const shell = Array.isArray(runsWith.shell) ? runsWith.shell.join(" ") : "";
  return [
    `${runsWith.capability || "host"} capability, for this one run`,
    shell,
    runsWith.detail || "",
  ].filter(Boolean).join(" · ");
}

function refusedRow(label, value) {
  const refused = row(label, value);
  refused[1].classList.add("act-refused");
  return refused;
}

// A `free_form` act's card: the line whole, then where and as whom it runs,
// read now, then what it asks for. An answered request's act has no card and
// shows what the act itself holds.
// A value in the fixed-width face under a label in the ordinary one.
function fixedRow(label, value) {
  const fixed = row(label, value, { mono: true });
  fixed[0].classList.remove("mono");
  return fixed;
}

function freeFormFields(list, act, card, showLine) {
  if (showLine) {
    const line = fixedRow("Line", act.command || "");
    line[1].classList.add("act-line");
    list.append(...line);
  }
  if (card) {
    list.append(...row("Host", card.host || "this host"));
    list.append(...row("User", card.user || "not known"));
  }
  list.append(...fixedRow("Directory", act.cwd || "not recorded"));
  if (card?.unavailable) {
    list.append(...refusedRow("Cannot run", `${card.unavailable.code}: ${card.unavailable.message}`));
  }
  if (card?.workspace) {
    list.append(...row("Workspace", card.workspace));
    list.append(...row("Branch", card.branch || "none"));
    list.append(...fixedRow("Head", card.head || "no commit"));
  }
  if (act.at_head) {
    list.append(...fixedRow("Runs only at", act.at_head));
    if (card?.at_head_matches === false) {
      list.append(...refusedRow("Head moved", "The directory is not at that commit now. Approving is refused: nothing runs and the request stays open."));
    }
  }
  list.append(...fixedRow("Environment", nameList(act.env)));
  list.append(...row("Timeout", `${act.timeout_seconds}s`));
  if (card?.runs_with) list.append(...row("Runs with", runsWithText(card.runs_with)));
  const before = Number(card?.approved_before) || 0;
  if (before > 0) {
    list.append(...row("Approved before", `${before === 1 ? "once" : `${before} times`}. A line run twice belongs in a script`));
  }
}

// One call as Orbit reads it. An answered request's acts carry no card, so
// they show the call alone.
function callNode(act, position, count, commandAbove = null) {
  const card = act.card && typeof act.card === "object" ? act.card : null;
  const list = el("dl", { class: "act-call-fields" });
  if (isFreeForm(act)) {
    freeFormFields(list, act, card, act !== commandAbove);
    list.append(...approvalRows(card));
    list.append(...row("Digest", act.digest || "", { mono: true }));
    return el("div", { class: "act-call" }, [
      el("div", { class: "act-call-head", text: count > 1 ? `Call ${position} of ${count} · command line` : "Command line" }),
      list,
    ]);
  }
  if (isScript(act)) {
    scriptFields(list, act, card);
    list.append(...approvalRows(card));
    list.append(...row("Digest", act.digest || "", { mono: true }));
    return el("div", { class: "act-call" }, [
      el("div", { class: "act-call-head", text: count > 1 ? `Call ${position} of ${count} · script run` : "Script run" }),
      list,
    ]);
  }
  list.append(...row("Tool", act.tool || "", { mono: true }));
  if (card?.command) list.append(...row("Command", card.command, { mono: true }));
  list.append(...inputRow(act));
  if (Array.isArray(act.bindings) && act.bindings.length) {
    list.append(...row("Bindings", jsonText(act.bindings), { mono: true }));
  }
  if (card) {
    const registry = card.registry || {};
    list.append(...row("Tool declares", registryLine(registry)));
    if (registry.rationale) list.append(...row("Operator-only", registry.rationale));
    const targets = Array.isArray(card.targets) ? card.targets : [];
    list.append(...row("Targets now", targets.length
      ? el("div", { class: "act-targets" }, targets.map((target) => el("span", { text: String(target) })))
      : "None the tool routes by id"));
    list.append(...row("Preview", card.preview || ""));
    const admission = card.admission || {};
    const dryRun = row("Dry run", dryRunLine(admission));
    if (admission.allowed !== true) dryRun[1].classList.add("act-refused");
    list.append(...dryRun);
    list.append(...approvalRows(card));
  }
  // A press that runs one call at once binds no digest; an act always has one.
  if (act.digest) list.append(...row("Digest", act.digest, { mono: true }));
  return el("div", { class: "act-call" }, [
    el("div", { class: "act-call-head", text: count > 1 ? `Call ${position} of ${count}` : "Call" }),
    list,
  ]);
}

// One call a press runs at once, outside any act request: the same account
// an act card gives of its call (§3.1).
export function buildCallAccount(call) {
  return callNode(call, 1, 1);
}

function optionHead(index, acts) {
  const calls = acts.length === 0
    ? "no calls; approving it runs nothing"
    : acts.length === 1 ? "1 call" : `${acts.length} calls, made in this order`;
  return el("div", { class: "act-option-head", text: `Option ${index + 1} · ${calls}` });
}

// Orbit's account of every option's calls.
function accountNode(request, commandAbove) {
  return el("div", { class: "act-account" }, answers(request).map((answer, index) => {
    const acts = actsOf(answer);
    return el("div", { class: "act-option" }, [
      optionHead(index, acts),
      ...acts.map((act, position) => callNode(act, position + 1, acts.length, commandAbove)),
    ]);
  }));
}

// The act council, when one was seated: members by name, ballots cast and
// where it stands. The request's record seals the ballots while it is open
// (a count in place of them) and carries a tally only where the sealing rule
// allows one; this shows the tally only when present and never a ballot.
function councilNode(request) {
  const council = request?.act_council;
  if (!council || typeof council !== "object") return null;
  const panel = council.panel || {};
  const members = (Array.isArray(council.members) ? council.members : [])
    .map((member) => member?.member).filter(Boolean);
  const cast = Number.isInteger(panel.votes_cast)
    ? panel.votes_cast
    : (Array.isArray(panel.ballots) ? panel.ballots.length : 0);
  const list = el("dl", { class: "act-call-fields" });
  const standing = [String(council.state || "open").replaceAll("_", " "), `approval ${council.approval || ""}`];
  if (council.shadow) standing.push("shadow: ballots are recorded and the operator decides");
  list.append(...row("Standing", standing.join(" · ")));
  list.append(...row("Members, by role", members.length
    ? `${members.join(", ")} (${members.length} seated, ${panel.required ?? "?"} approval(s) needed)`
    : "None"));
  list.append(...row("Ballots cast", `${cast} of ${members.length}`));
  if (council.to_operator) list.append(...row("Handed to the operator", council.to_operator));
  if (panel.tally && typeof panel.tally === "object") {
    const counts = Object.entries(panel.tally).map(([verdict, count]) => `${verdict} ${count}`);
    list.append(...row("Tally", counts.length ? counts.join(" · ") : "No ballots"));
  } else {
    list.append(...row("Tally", council.shadow
      ? "Sealed until the operator answers"
      : "Sealed until the council hands the request to you or you answer"));
  }
  return el("div", { class: "act-call act-council" }, [
    el("div", { class: "act-call-head", text: "Council" }),
    list,
  ]);
}

// The raiser's own words, marked as theirs. A session's label is its claim.
function raiserNode(request) {
  const raiser = actAsker(request);
  const list = el("dl", { class: "act-raiser-fields" });
  if (request.summary) list.append(...row("Question", request.summary));
  if (request.topic) list.append(...row("Topic", request.topic));
  answers(request).forEach((answer, index) => {
    const mark = recommendationMark(request, answer);
    const recommended = mark?.raiserLabel || "";
    list.append(...row(`Option ${index + 1}${recommended}`, answer.label || String(answer.id)));
    if (answer.consequence) list.append(...row("Consequence", answer.consequence));
    actsOf(answer).forEach((act, position) => {
      if (act.reason) list.append(...row(`Reason for call ${position + 1}`, act.reason));
    });
  });
  return el("div", { class: "act-raiser" }, [
    el("div", { class: "act-raiser-head" }, [
      el("span", { class: "act-raiser-title", text: "The raiser's words" }),
      el("span", { class: "act-raiser-meta" }, [
        el("bdi", { text: raiser }), ", as claimed · Orbit did not write or check these",
      ]),
    ]),
    list,
  ]);
}

function oneAct(request) {
  const acts = answers(request).flatMap(actsOf);
  return acts.length === 1 ? acts[0] : null;
}

function actEffect(act) {
  if (act.summary?.effect) return act.summary.effect;
  if (isFreeForm(act)) return "Orbit can’t say what this command does. Read the line.";
  return act.card?.previewed === true && act.card.preview
    ? act.card.preview : "Orbit can’t say what this call does. Read the exact call.";
}

export function actAnswerEffect(request, answer) {
  const stored = answers(request).find((candidate) => String(candidate.id) === String(answer.id));
  return actsOf(stored).map(actEffect).join(" ");
}

function actAsker(request) {
  return request.act_asker || "an unnamed raiser";
}

function quotedWordsAttribution(asker) {
  if (!asker || asker === "an unnamed raiser" || asker.startsWith("“")) {
    return el("small", { text: "Quoted words are the asker’s, as claimed, not checked by Orbit" });
  }
  return el("small", {}, [
    "Quoted words are ", el("bdi", { text: asker }), "’s, as claimed, not checked by Orbit",
  ]);
}

function recordedOptions(request) {
  const result = [];
  for (const answer of answers(request)) {
    if (!answer.recorded_as || typeof answer.recorded_as !== "object") continue;
    const label = typeof answer.recorded_as.label === "string" ? answer.recorded_as.label : "";
    const consequence = typeof answer.recorded_as.consequence === "string" ? answer.recorded_as.consequence : "";
    if (!label && !consequence) continue;
    result.push({ button: actAnswerLabel(request, answer), label, consequence });
  }
  return result;
}

function recordedQuestionOf(request) {
  return typeof request?.recorded_question === "string" ? request.recorded_question : "";
}

function recordedRow(recordedQuestion, recorded, asker) {
  return el("div", {}, row("Recorded as", el("div", { class: "act-summary-recorded" }, [
    recordedQuestion
      ? el("div", { class: "act-recorded-line" }, [
        el("span", { class: "act-recorded-button", text: "Question: " }),
        el("q", {}, [el("bdi", { text: recordedQuestion })]),
      ])
      : null,
    ...recorded.map((item) => el("div", { class: "act-recorded-line" }, [
      el("span", { class: "act-recorded-button", text: `${item.button}: ` }),
      item.label ? el("q", {}, [el("bdi", { text: item.label })]) : null,
      item.label && item.consequence ? " " : null,
      item.consequence ? el("q", {}, [el("bdi", { text: item.consequence })]) : null,
    ])),
    quotedWordsAttribution(asker),
  ])));
}

function taskIdText(text) {
  return text.split(/\b([A-Z][A-Z0-9]{0,19}-[0-9]+)\b/).map((part, index) =>
    index % 2 ? el("span", { class: "act-task-id", text: part }) : part);
}

function summaryTask(task, linkTask) {
  if (!task?.id) return null;
  const link = el("a", { class: "act-summary-task-link", text: task.id });
  return el("div", { class: "act-summary-task" }, [
    el("div", {}, [linkTask ? linkTask(link, task.id) : bindTaskLink(link, task.id), task.status ? statusPill(task.status) : null]),
    task.title ? el("bdi", {}, taskIdText(task.title)) : null,
  ]);
}

function summaryRows(act, answer, asker, linkTask, { hideWhyAttribution = false, recordedQuestion = "", recorded = null } = {}) {
  const list = el("dl", { class: "act-summary-rows" });
  const append = (label, value) => list.append(el("div", {}, row(label, value)));
  append("What happens", el("span", {}, taskIdText(actEffect(act))));
  const target = summaryTask(act.summary?.task, linkTask);
  if (target) append("Task", target);
  const command = act.summary?.command;
  if (command?.where) append("Where", command.where);
  if (command?.time_limit) append("Time limit", command.time_limit);
  append("Undo", answer.undo?.sentence || "Orbit can’t tell.");
  const why = act.summary?.why;
  const instructions = act.summary?.repair_instructions === true;
  if (why || instructions) {
    append("Why", el("div", { class: "act-summary-why" }, [
      why ? el("q", {}, taskIdText(why)) : null,
      why && !hideWhyAttribution ? quotedWordsAttribution(asker) : null,
      instructions ? el("small", { text: "Includes repair instructions." }) : null,
    ]));
  }
  if (recordedQuestion || recorded?.length) list.append(recordedRow(recordedQuestion, recorded || [], asker));
  return list;
}

/// Orbit's summary and the exact account used by the dashboard decision views.
export function buildActAccount(request, { linkTask } = {}) {
  const asker = actAsker(request);
  const single = oneAct(request);
  const commandAbove = isFreeForm(single) ? single : null;
  const entries = answers(request).filter((answer) => actsOf(answer).length);
  const recordedQuestion = recordedQuestionOf(request);
  const recorded = recordedOptions(request);
  const hasRecorded = Boolean(recordedQuestion) || recorded.length > 0;
  const question = single?.summary?.question
    || (commandAbove ? "Run this command?" : entries.length > 1 ? "Which option should run?"
      : single ? "Approve this call?" : "Approve these calls?");
  const time = (value) => el("time", {
    datetime: value,
    title: formatDateTime(value),
    text: relativeTime(value) || formatDateTime(value),
  });
  const open = !request.state || request.state === "open";
  const meta = [
    "Asked by ", el("bdi", { text: asker }), ", as claimed",
    ...(request.raised_at ? [" · ", time(request.raised_at)] : []),
    ...(open && request.expires_at ? [" · expires ", time(request.expires_at)] : []),
  ];
  const council = councilNode(request);
  const exact = [accountNode(request, commandAbove), raiserNode(request)];
  // An older owner, a current refusal, or a mixed option can leave part of the
  // effect unaccounted for. Keep every call visible in those requests.
  const foldable = entries.length > 0 && entries.every((answer) =>
    !answerIsRefused(answer) && actsOf(answer).every((act) =>
      act.kind === "orbit" && act.card?.complete === true && act.card.admission?.allowed === true));
  const instructions = entries.some((answer) => actsOf(answer).some((act) => act.summary?.repair_instructions === true));
  const account = foldable
    ? buildActDetails(request, exact, instructions)
    : el("div", { class: "act-exact-account" }, exact);
  const inlineRecorded = Boolean(single) && hasRecorded;
  return el("div", { class: "act-card" }, [
    el("header", { class: "act-summary-head" }, [
      el("h3", { text: question }), el("p", {}, meta),
    ]),
    commandAbove ? el("pre", { class: "act-summary-command mono", text: commandAbove.command || "" }) : null,
    ...entries.map((answer) => {
      const calls = actsOf(answer);
      return el("div", { class: "act-summary-option" }, [
        entries.length > 1 ? el("h4", { text: actAnswerLabel(request, answer) }) : null,
        ...calls.flatMap((act, index) => [
          calls.length > 1 ? el(entries.length > 1 ? "h5" : "h4", {
            class: "act-summary-call-heading", text: "Call " + (index + 1),
          }) : null,
          summaryRows(act, answer, asker, linkTask, {
            hideWhyAttribution: hasRecorded,
            recordedQuestion: inlineRecorded ? recordedQuestion : "",
            recorded: inlineRecorded ? recorded : null,
          }),
        ]),
      ]);
    }),
    !inlineRecorded && hasRecorded
      ? el("dl", { class: "act-summary-rows" }, [recordedRow(recordedQuestion, recorded, asker)])
      : null,
    account,
    council,
  ]);
}

function buildActDetails(request, exact, instructions) {
  const details = el("details", { class: "act-exact-account" }, [
    el("summary", { text: instructions ? "Exact call and repair instructions" : "Exact call and instructions" }),
    el("div", { class: "act-exact-details" }, exact),
  ]);
  const key = `act-account:${request.id}`;
  details.open = openDetails.has(key);
  details.addEventListener("toggle", () => {
    if (details.open) openDetails.add(key);
    else openDetails.delete(key);
  });
  return details;
}

// The press control's label comes from Orbit's summary or the call kind.
export function actAnswerLabel(request, answer) {
  const options = answers(request);
  const index = options.findIndex((candidate) => String(candidate.id) === String(answer.id));
  const selected = options[index];
  const acts = actsOf(selected);
  const single = oneAct(request);
  if (single && acts.length) {
    if (single.summary?.label) return single.summary.label;
    if (isFreeForm(single)) return "Run command";
  }
  if (single && !acts.length && options.length === 2 && selected && !selected.option) {
    return single.summary?.decline || (isFreeForm(single) ? "Don’t run" : "Don’t allow");
  }
  const name = `option ${index + 1}`;
  if (acts.some((act) => isScript(act) && act.card?.grant_and_run)) return `Grant and run ${name}`;
  return acts.length ? `Approve ${name}` : `Choose ${name}`;
}

export function confirmActAnswer(request, answer) {
  const effect = actAnswerEffect(request, answer);
  if (!effect || typeof window.confirm !== "function") return true;
  return window.confirm(`${actAnswerLabel(request, answer)}?\n\n${effect}`);
}

const ROW_TEXT = {
  pending: "Pending",
  running: "Running",
  applied: "Applied",
  failed: "Failed",
  not_run: "Not run: an earlier call did not apply",
  unknown: "Unknown: the process making the call ended before its outcome was written; read the target before raising again",
};

// How a line ended, from the exit record its row keeps.
function exitText(output) {
  if (!output || typeof output !== "object") return null;
  if (output.timed_out) return "timed out";
  if (output.signal) return `signal ${output.signal}`;
  return output.exit_code == null ? null : `exit ${output.exit_code}`;
}

// The acts of the answered option, in order, beside their rows.
function answeredActs(request) {
  const answerId = request.resolution?.answer_id;
  return actsOf(answers(request).find((answer) => String(answer.id) === String(answerId)));
}

// One line per act of an answered request: the call, and how it ended. A
// failed row keeps the tool's code and message in full.
export function buildActRows(request) {
  const rows = request?.resolution?.act_apply?.rows;
  if (!Array.isArray(rows) || !rows.length) return null;
  const acts = answeredActs(request);
  return el("ol", { class: "act-rows" }, rows.map((actRow, index) => {
    let state = String(actRow.state || "pending");
    // A started script act's row stays pending until its run records it.
    if (state === "pending" && actRow.run_id) state = "running";
    const act = acts[index];
    const line = isFreeForm(act) || actRow.tool === "free_form";
    const outcome = [ROW_TEXT[state] || state];
    const exit = line ? exitText(actRow.output) : null;
    if (exit) outcome.push(exit);
    if (actRow.code) outcome.push(`(${actRow.code})`);
    const call = line
      ? act?.command || "free_form"
      : `${actRow.tool || actTarget(act)} ${act ? JSON.stringify(act.input ?? {}) : ""}`.trim();
    const body = el("div", { class: "act-row-body" }, [
      el("span", { class: "act-row-call mono", text: call }),
      el("span", { class: `act-row-state act-row-${state}`, text: outcome.join(" ") }),
    ]);
    if (actRow.run_id) {
      const link = el("a", { class: "act-row-run mono", text: `run ${actRow.run_id}` });
      body.appendChild(bindRunLink(link, actRow.run_id));
    }
    if (actRow.message) body.appendChild(el("span", { class: "act-row-message", text: actRow.message }));
    if (!line && actRow.output !== undefined && actRow.output !== null) {
      body.appendChild(el("span", { class: "act-row-message mono", text: jsonText(actRow.output) }));
    }
    return el("li", { class: "act-row" }, [body]);
  }));
}

// One sentence for the task notice after a press.
export function actOutcomeNotice(request) {
  const rows = request?.resolution?.act_apply?.rows;
  if (!Array.isArray(rows) || !rows.length) return null;
  const applied = rows.filter((actRow) => actRow.state === "applied").length;
  const failed = rows.findIndex((actRow) => actRow.state === "failed");
  if (failed >= 0) return `${applied} of ${rows.length} calls applied; call ${failed + 1} failed`;
  const running = rows.find((actRow) => actRow.state === "pending" && actRow.run_id);
  if (running) return `${applied} of ${rows.length} calls applied; script running as ${running.run_id}`;
  const unknown = rows.filter((actRow) => actRow.state === "unknown").length;
  if (unknown) return `${applied} of ${rows.length} calls applied; ${unknown} unknown`;
  return `${applied} of ${rows.length} calls applied`;
}
