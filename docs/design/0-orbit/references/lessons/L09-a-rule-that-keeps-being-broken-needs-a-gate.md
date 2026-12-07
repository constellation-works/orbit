---
type: context
summary: A rule that is broken again and again needs a check a machine runs, not a second rule that says the same thing.
created_date: 2026-12-06
last_validated: 2026-12-06
---

# L09. A rule that keeps being broken needs a gate

When the crews' own notes on what went wrong were sorted ([ORB-33319]), the most repeated lesson was that prose which states a behaviour must match the code it names. Ten crews had written it down, across 93 tasks. It was already a MUST in the testing standard ([STD-04](../../../../standards/STD-04-testing-and-verification/STD-04.md) §R13). The second most repeated, a fix that reached one path and missed its sibling, had 67 tasks behind it and was already a MUST too ([STD-02](../../../../standards/STD-02-rust-architecture-and-errors/STD-02.md) §R24).

Both rules had been in Orbit's vendored standards since 2026-11-08, and the crews wrote these notes in the two weeks that followed. Not every task was checked against that date, so some of the mistakes may be older than the rule. For the rest, the agents had the rule and broke it anyway, because nothing stopped the change that broke it. Writing either rule again would have changed nothing.

**Lesson**: fix a mistake on sight, write a rule when it recurs, and build a gate when a machine can see it. A rule that keeps being broken is asking for the gate.

Where it shows in Orbit: the static guards that `make ci-guards` runs, the generated indexes that fail when they are stale ([`doc-layout`](../../../doc-layout/1_overview.md)), and [refuse, not degrade](../../../../principles/07-refuse-not-degrade.md) at runtime.
