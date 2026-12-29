---
type: context
summary: "Guide to the dated QA, review and incident evidence records kept while developing Orbit."
created_date: 2026-10-24
---

# Agent records

These are dated evidence records produced while developing Orbit, not rules: nothing under `records/` describes the current tree.

- [`qa/`](./qa/README.md) holds QA evidence: command, MCP tool and workflow coverage records, plus the MCP Apps probe and its evidence template.
- [`rca/`](./rca/) holds incident root cause analyses, and the [run failure log](./rca/failure-log.md) of open task-run failure causes (an entry is removed once its fix lands).
- [`reviews/`](./reviews/) holds test-audit reviews: unit-test audits, per-crate admission records and test-budget reports. Two dated reports kept beside the per-crate records: the [unit-test admission audit](./reviews/unit-test-audit-2026-10-12.md) and the [CLI process and workspace test budget candidate](./reviews/cli-lifecycle-test-budget-2026-10-13.md).
