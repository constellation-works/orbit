---
type: design
summary: "Glossary: Auto-concurrency"
last_validated: 2026-11-07
created_date: 2026-10-11
---

# Glossary: Auto-concurrency

Terms the auto-concurrency proposal gives a specific meaning. Claim, pull and
pulled leaf are defined by the distributed-drain glossary and are not
repeated here.

| Term | Meaning |
|------|---------|
| **Admit thresholds** | The configured host CPU ceiling and the fixed non-reclaimable memory ceiling (75% of host memory, a constant since ORB-22808) that forecast load plus a candidate's profile must stay under. The memory ceiling must remain below the throttle's high mark. [2_design.md §5.1](../2_design.md#51-gap-fit) |
| **Backstop** | The existing resource throttle, which can hold admission under real pressure regardless of the forecast. CPU-only pressure may still admit reserved CPU-light tasks. [2_design.md §5.1](../2_design.md#51-gap-fit) |
| **Baseline** | Load attributed to work outside the recorded deliveries, held flat over the forecast. The settled host minute minus delivery load is floored by a live estimate after subtracting delivery load; without a recent host minute, use live load minus deliveries' current use. [2_design.md §4](../2_design.md#4-the-load-forecast) |
| **Delivery** | All runs of one task admitted together (a local chain or one claimed run), sampled as one series from the admission minute. [2_design.md §2](../2_design.md#2-sampling-each-task) |
| **Gap fit** | Admitting a candidate because forecast load plus its profile stays under the admit thresholds for its whole horizon. [2_design.md §5.1](../2_design.md#51-gap-fit) |
| **Horizon** | A candidate's 90th-percentile duration from its profile, capped at the fixed horizon cap (120 minutes, a constant since ORB-22808); the span gap fit checks. [2_design.md §3](../2_design.md#3-profiles) |
| **Load forecast** | Expected host CPU and memory for each coming minute: running deliveries' profiles at their ages, reservations and the baseline. [2_design.md §4](../2_design.md#4-the-load-forecast) |
| **Reservation** | An admission decided but not yet running, counted in the forecast so two drains cannot fill one gap. [2_design.md §5.2](../2_design.md#52-serializing-drains-on-one-host) |
| **Resource profile** | Per minute since admission: the chance a delivery is still running, mean CPU, and 90th-percentile and mean memory. Profiles are keyed by host, workspace and work class; `no-diff` and `change` profiles also use complexity, while `auto-task:` profiles use the template. Each key has a union across crew models and separate crew-model profiles when data is available. [2_design.md §3.3](../2_design.md#33-the-profile) |
| **Work class** | The kind of work a task does, read from its tags at admission: an `auto-task:` template, `no-diff` (`no-diff-expected`), or `change`. The `no-diff-expected` tag skips workspace validation gates for a clean tree; a task's brief may still require product checks, and templates that build by design are declared explicitly. [2_design.md §3.1](../2_design.md#31-work-class) |
