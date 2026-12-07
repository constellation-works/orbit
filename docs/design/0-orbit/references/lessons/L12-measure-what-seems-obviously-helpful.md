---
type: context
summary: Giving agents their own past lessons looked certain to help and a randomised experiment found no benefit at higher cost; measure an addition before keeping it.
created_date: 2026-12-06
last_validated: 2026-12-06
---

# L12. Measure what seems obviously helpful

Crew memory gave each implementing agent the lessons its own model had recorded from earlier work. It was hard to imagine it not helping. The live experiment (`exp-5342a4d6`, 419 tasks, memory on against memory off) read out "no difference" on 2026-11-21. First-pass acceptance was 66.9% without memory and 59.0% with it (a difference of −7.7 points, 95% interval −17.8 to +3.0). Cost per task was $1.56 against $1.97, and agents with memory read 62 KB more before their first edit. The feature's external surface was removed after the readout, while its runtime machinery was initially kept dormant for other variants. A later decision retired that machinery, and commit `b5be46094` deleted it ([crew-memory decisions](../../../_archived/crew-memory/4_decisions.md)).

**Lesson**: context is not free, and intuition about what helps an agent is often wrong. Ship an addition behind a randomised comparison, decide beforehand what would count as a win, and remove it when the readout does not favour it.

Where it shows in Orbit: [`experiments`](../../../experiments/1_overview.md), and the rule the crew-memory design set for itself, [experimental until a randomised readout favours it](../../../_archived/crew-memory/4_decisions.md#experimental-until-a-randomised-readout-favours-it).
