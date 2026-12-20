---
type: pattern
summary: "Keep public paths predictable by exposing each subject through its owning parent."
created_date: 2026-12-19
updated_date: 2026-12-19
last_validated: 2026-12-19
---

# Module hierarchy and public interfaces

When two callers need a capability, find the subject that owns it. Then give the callers a stable path through that subject. A reader should be able to find an operation without knowing the name of its implementation file.

## A parent controls the path

Imagine the [head check](dependency_injection.md) belongs to a pull request module. The parent exposes the check and the reader contract. The implementation file can move without changing consumers.

```text
pr/
├── mod.rs
├── head.rs          HeadCheck and HeadReader
└── checks/
    ├── mod.rs
    └── required.rs  RequiredChecks
```

```rust
// pr/mod.rs
pub(crate) mod checks;
mod head;

pub(crate) use head::{HeadCheck, HeadReader};
```

```rust
// pr/checks/mod.rs
mod required;

pub(crate) use required::RequiredChecks;
```

A caller uses `pr::HeadCheck` or `pr::checks::RequiredChecks`. The first path hides a private file. The second preserves a child subject with its own interface. Repeating every export at the VCS root would erase that distinction.

| Change | Where it belongs |
| --- | --- |
| Replace a parser used only by the head check | A private helper in `head.rs`. |
| Share an implementation detail between immediate siblings | The common parent's private subtree, with `pub(super)` where needed. |
| Expose a capability to another domain | The owner's declared interface. Each intervening parent must deliberately expose the path. |
| Add behavior that depends on state or policy | An `impl` on the type responsible for that state or decision. A focused utility leaf may expose a standalone operation. |

A file with no child modules can still own business policy. File depth alone does not qualify it as a utility.

## Visibility and dependency direction

Visibility answers whether Rust can resolve a path. The architecture determines which consumers may use it. For example, suppose the only permitted direct edges are these.

```text
delivery → candidate → validation
```

Delivery can request a candidate judgment. It cannot import validation directly, even through a renamed export. If delivery needs a missing fact, ask whether the candidate can return that fact in its own outcome. If the caller genuinely needs a new capability, review the direct edge and update the dependency gate with the architecture map.

Apply the same reasoning among siblings. A parent can coordinate two children that would otherwise call each other. Keep each child responsible for its own decision. Rust permits access throughout the parent subtree with `pub(super)`, so a strict sibling rule also needs a dependency check.

## Review a change

1. Read the parent's module summary and exports. Can you find the operation there?
2. Rename a private implementation file mentally. Which callers would have to change?
3. Trace each cross-module type, call and callback to its owner. Check direct edges for cycles and shortcuts, including those hidden by aliases.

[Host resources](../../crates/orbit-runtime/src/host/resource/mod.rs) illustrates both choices. It exposes `forecast` and `profile` as subjects while exposing `HostResourceMonitor` from a private file. The [VCS proposal](../design/vcs-domain/2_design.md#allowed-dependencies) applies the pattern to eight domains. Its particular dependency table is local to that proposal.
