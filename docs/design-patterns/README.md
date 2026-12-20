---
type: context
summary: Reusable implementation patterns, listed by the problem they help solve.
reader: "a contributor choosing a pattern for an implementation"
question: "which established implementation pattern fits this problem?"
tags: [docs, design-patterns]
created_date: 2026-12-10
updated_date: 2026-12-19
---

# Reusable design patterns

Choose a pattern by the boundary or invariant your implementation needs to preserve.

| Subject | What you find there |
|---|---|
| [Module hierarchy](module_hierarchy.md) | Decide which parent exposes a capability and which siblings may use it. |
| [Dependency injection](dependency_injection.md) | Give an operation the collaborators it needs and keep request data separate. |
| [Composition root](composition_root.md) | Select implementations and lifetimes when assembling an operation. |
| [Command Pattern](command.md) | Model an operation as a tool with validated input and a narrow execution boundary. |
| [Crate-Boundary Error Translation](error_translation.md) | Keep crate errors typed internally and translate them to `OrbitError` at the public boundary. |
| [Newtype Wrapper](newtype.md) | Carry a validated invariant in a type so downstream callers do not repeat checks. |
| [RAII Guard Pattern](raii_guard.md) | Pair a scoped side effect with cleanup in `Drop`, including error and unwind exits. |
| [Task/Reservation Commit Boundary](task_commit_boundary.md) | Publish task state, reservations and related coordination as one durable decision across stores. |
| [Per-Module Sibling `tests/` Directory](test_layout.md) | Keep module tests beside their source in a sibling `tests/` directory. |
| [Boundary-First Testing](test_strategy.md) | Choose integration, golden or end-to-end tests for public behavior, using unit tests for complex local branches. |
