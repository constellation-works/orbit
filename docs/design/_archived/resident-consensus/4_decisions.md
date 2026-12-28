---
title: Resident Consensus — Decisions
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-23
status: Deprecated
feature: resident-consensus
doc_role: decisions
type: design
summary: "Retirement decision for resident consensus, ordered for the Orbit 1.0.0 boundary and shipped in v0.62.0, and the standing rules the former design held"
tags: [resident-consensus, resident-orchestrator]
related_features: [resident-orchestrator, standing-residents, human-decision-channel]
related_artifacts: [ORB-32037]
---

# Resident Consensus — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

One entry is recorded below — [Retire resident consensus at 1.0.0](#retire-resident-consensus-at-100) (2026-12-20, [ORB-38942]). Before that retirement, an entry landed in the change that built what it describes, the design was approved and its decisions were settled ([1_overview.md §4](./1_overview.md#4-decisions)), and the rules in [2_design.md](./2_design.md) were standing rules, each to become an entry here when it was built. They are kept here as history:

- **Consensus only adds a hold.** No list, vote or approval lets a resident do what its rights do not cover ([2_design.md §1](./2_design.md#1-three-layers)).
- **The floor is code, not configuration.** Widening rights, changing the consensus configuration and answering an authority request are the operator's whatever the lists say ([2_design.md §11](./2_design.md#11-the-floor-and-the-operators-view)).
- **An approval is for one exact call, once.** Peers never hand out a class of acts ([2_design.md §4](./2_design.md#4-holds-and-requests)).
- **A peer answer is never a human answer.** Nothing a seat records counts as the operator's resolution ([2_design.md §4](./2_design.md#4-holds-and-requests)).
- **A seat is known by its seat, never by its model.** Any surface a resident reads about another seat carries no crew, model or provider ([2_design.md §10](./2_design.md#10-blind-seats)).

The former design's [2_design.md §13](./2_design.md#13-recorded-decisions-this-changes) listed three existing records with the after-state it planned for each. Those were plans, not recorded changes: the build did not make the planned changes, and the linked resident-orchestrator records still state the rules that §13 planned to change.

## Retire resident consensus at 1.0.0

**Recorded:** 2026-12-20 · [ORB-38942] (enacting the admiral's order of 2026-12-19 and settled route `req-g-22-439a583a`, option D; code removal in [ORB-38936], [ORB-38937], [ORB-38938], [ORB-38939], [ORB-38940])
**Principles:** CP-7 over CP-4: shed an unused, complex peer-review subsystem at the 1.0.0 boundary rather than maintaining dormant machinery or building a replacement.

### Context

The admiral ordered the removal of resident consensus at the Orbit 1.0.0 boundary on 2026-12-19 (decision recorded on `req-g-22-439a583a`, option D). It shipped in v0.62.0 (2026-12-22). Polity's planned external replacement epic ([ORB-35544]) was archived as not planned on 2026-12-19, so no peer-review subsystem replaces resident consensus.

The alternatives were keeping resident consensus (leaders, leases, quorum panels, blind seats, disputes and elections) as a dormant or maintained feature in 1.0.0, or finishing an external replacement such as Polity before removing Orbit's built-in consensus.

### Decision

Retire resident consensus completely and archive this design under `docs/design/_archived/resident-consensus/` with `status: Deprecated` (STD-06 §R14). Leave nothing replacing peer review: residents act within their granted rights, irreversible and spend decisions go to the operator, and residents reach `config set`, `auto-task add`/`update` and store GC by raising act requests to the act council or the operator ([operator act](../../operator-act/1_overview.md)). Keep historical `consensus_call` and `consensus_decision` records readable read-only, keep append-only migration history and retained checkpoint floors intact, and drop the ephemeral `consensus_lease` table at store schema v116 ([ORB-38940]).

### Consequences

- Removes the `orbit consensus` CLI/app ([ORB-38937]), held resident calls/leases/quorum/disputes/elections ([ORB-38938]), the `[consensus]` config table ([ORB-38939]), and the `consensus_lease` table ([ORB-38940]), while preserving the act council ballot rules ([ORB-38936]).
- Leaves `resident-consensus` archived for history; future readers consult [operator act](../../operator-act/1_overview.md) for how residents request privileged operations.
- Cost: residents lose peer-to-peer review, leader leases, disputes and elections; privileged requests outside direct rights now wait for the operator or an enabled act council, and historical records remain read-only residue across code and docs.

## Task References

- [ORB-32037] — wrote this design
- [ORB-35544] — Polity replacement epic, archived as not planned on 2026-12-19
- [ORB-38936] — moved act council ballot rules off the resident consensus module
- [ORB-38937] — removed the `orbit consensus` command and its app
- [ORB-38938] — removed resident consensus runtime, routed privileged calls through acts, and archived this folder
- [ORB-38939] — retired the `[consensus]` configuration table
- [ORB-38940] — dropped the `consensus_lease` table at store schema v116 and kept old records readable
- [ORB-38942] — recorded this retirement decision and swept remaining design references

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
