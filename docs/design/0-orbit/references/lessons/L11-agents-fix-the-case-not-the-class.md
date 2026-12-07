---
type: context
summary: An agent fixes the input it was shown and misses the near variant and the sibling path; ask for the class and test both sides of the edge.
created_date: 2026-12-06
last_validated: 2026-12-06
---

# L11. Agents fix the case, not the class

Given a failing case, an agent makes that case pass. The same defect then returns for a close variant (another spelling, a value with a space in it, an unreadable file where a missing one was handled) or on a sibling path that reaches the same state by another route. In the crews' archived notes ([ORB-33319]) these were two of the largest groups: 45 tasks for the near variant and 67 for the missed path.

**Lesson**: name the class in the task, not only the case. When a change adds a matcher, a guard or an exemption, test the case that prompted it, a near variant of it, and an input the change is not about.

Where it shows in Orbit: one implementation of a rule in the path every entry point crosses ([STD-02](../../../../standards/STD-02-rust-architecture-and-errors/STD-02.md) §R24), regression tests that drive the real entry point ([STD-04](../../../../standards/STD-04-testing-and-verification/STD-04.md) §R1), and the [task pilot](../../../task-pilot/1_overview.md), which checks a brief against the code before it is queued.
