// Orbit dashboard decision section: a task's open decision requests as the
// first thing under its title, each with the evidence that explains it.

import { el } from './common.js';
import { blockDecision, buildDecisionCard, buildOpenDecisionsUnavailableBanner, decisionsByUrgency, pilotHoldDecision } from './task-decision.js';
import { buildPilotFindings } from './task-readiness.js';
import { buildBlockEvidence } from './task-why-stuck.js';

// What the decision settles, from the notice it replaces: a block's
// escalation, run and diagnosis, or the pilot's findings.
function decisionEvidence(task, request, detail, card) {
  if (request === blockDecision(task)) return buildBlockEvidence(task, request, detail, card.decisionDetailText);
  if (request !== pilotHoldDecision(task)) return [];
  const findings = buildPilotFindings(task);
  if (!findings) return [];
  return [el("details", { class: "task-block-details" }, [
    el("summary", { text: "Pilot warnings" }),
    findings,
  ])];
}

// One section per open request, the most urgent first. The first one's head
// says how many follow it. When unreadable pilot evidence prevented checking
// a pending pilot-admission request, append an unavailable callout so unknown
// never reads as none.
export function buildDecisionSections(task, detail, context) {
  const sections = decisionsByUrgency(task).map((request, index, requests) => {
    const more = requests.length - 1;
    const title = el("h3", { class: "task-attention-title task-decision-title" }, [
      el("span", { text: request.gate === "act_request" ? "Approval needed" : "Decision needed" }),
      index === 0 && more ? el("span", { class: "task-decision-more", text: `${more} more below` }) : null,
    ]);
    title.id = `decision-heading-${request.id}`;
    const card = buildDecisionCard(task, request, detail, context);
    const section = el("section", { class: "task-attention warning task-decision", "aria-labelledby": title.id, tabindex: "-1" }, [
      el("span", { class: "task-attention-icon", "aria-hidden": "true" }),
      el("div", { class: "task-attention-content" }, [
        title,
        card,
        ...decisionEvidence(task, request, detail, card),
      ]),
    ]);
    return section;
  });
  const unavailable = buildOpenDecisionsUnavailableBanner(task);
  if (unavailable) sections.push(unavailable);
  return sections;
}
