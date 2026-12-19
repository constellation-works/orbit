---
type: context
summary: Agents can write faster than a person can decide, so design for what calls the operator back and spend as little of their attention as the work allows.
created_date: 2026-12-06
last_validated: 2026-12-06
---

# L13. The operator's attention is the scarce resource

Once several agents run in parallel, the limit on what gets delivered is no longer how fast code is written. It is how many things one person can read, decide and unblock in a day. A backlog that waits on its operator is idle however many agents are free.

**Lesson**: design for what calls the person back, not for how much the agents can produce. Ask only for decisions that are the operator's, bring one recommendation with each, and put everything that is waiting in one place.

Where it shows in Orbit: [`operator-attention`](../../../operator-attention/1_overview.md), [`human-decision-channel`](../../../human-decision-channel/1_overview.md), [`signal-acknowledgement`](../../../_archived/signal-acknowledgement/1_overview.md), and residents that supervise so the operator does not have to ([`resident-orchestrator`](../../../resident-orchestrator/1_overview.md)). [Operator admission](../../../../principles/05-operator-admission.md) is why the decisions stay with the person.
