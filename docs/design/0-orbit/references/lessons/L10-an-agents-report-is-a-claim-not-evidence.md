---
type: context
summary: What an agent says it did is a claim; look at the artifact, the diff or the check's own output before relying on it.
created_date: 2026-12-06
last_validated: 2026-12-06
---

# L10. An agent's report is a claim, not evidence

Agents report success in the same confident voice whether or not the work is sound. In the crews' archived notes ([ORB-33319]), 31 tasks involved a check that passed while part of it exercised nothing: a test that could not fail, a gate whose selection matched no test, an assertion on the wrong thing. On the same task, a reviewer found 23 evidence ids missing from a table that had been built from another agent's summary of the source instead of from the source.

**Lesson**: verify the artifact, not the account of it. Read the diff, run the check, open the file. Say what was not checked.

Where it shows in Orbit: handoffs list each command as passed, failed or not run and never say "tested" ([`AGENTS.md`](../../../../../AGENTS.md)), a gate that ran zero tests fails ([STD-04](../../../../standards/STD-04-testing-and-verification/STD-04.md) §R10), and review is done by a crew that did not implement the work ([`review-gate`](../../../review-gate/1_overview.md)).
