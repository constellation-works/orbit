---
subgroup: rust
title: Rust
status: active
created_date: 2026-12-07
tags: [rust]
binds:
  globs: ["**/*.rs"]
---

# Language and source style: Rust

## Rules

### Rust profile

- **R11.** *rustfmt at width 100.* The Rust formatter is rustfmt, run in CI as `cargo fmt --all --check` on the stable toolchain. `max_width` MUST be 100, rustfmt's default; a checked-in `rustfmt.toml` sets only options that are stable. This is R3 and R5's width for Rust.
- **R12.** *Blank lines are checked by a script.* R4 MUST be enforced by a check script in CI, because rustfmt's `blank_lines_lower_bound` is not available on the stable toolchain. The script fails a file where the module documentation, the `mod` block, the `use` block, a top-level item or a method inside an `impl` follows the previous one with no blank line between them. Consecutive `mod x;` declarations form one block, like the `use` block: they MUST NOT have a blank line between them, and the script fails one, so R20's `mod` group stays one group and reads one way. R20's test module, a `#[cfg(test)]` `mod` declaration, MAY follow the block after one blank line; it is then not part of the block, and rustfmt leaves it last instead of sorting it in. An inline module (`mod x { ... }`) is an item, not part of the block. Attributes and doc comments belong to the item they precede.
- **R13.** *Line width is checked by a script.* R5 MUST be enforced by a check script in CI that fails any line of a `.rs` file longer than `max_width`, apart from a line that is one string literal or URL, because rustfmt's `error_on_line_overflow` is not available on the stable toolchain.
- **R14.** *No one-letter bindings.* R2 MUST be enforced by `clippy::min_ident_chars` at warn, with `allowed-idents-below-min-chars = []` in `clippy.toml` so its default list (`i`, `j`, `x`, `y`, `z`, `w`, `n`) is not exempt. The lint does not flag a generic type parameter.
- **R15.** *No glob imports.* A `use` MUST NOT import with `*`, enforced by `clippy::wildcard_imports` and `clippy::enum_glob_use`. The exceptions are the lint's defaults: `use super::*` in a test module and a `pub use` re-export. A prelude module is not an exception for a module the project defines: the project defines no prelude.
- **R16.** *One module per `use`.* A `use` statement MUST import items from one module: braces may group items of that module (`use foo::bar::{Bar, Baz};`) but hold no path (`use foo::{Foo, bar::Bar};` is two statements). rustfmt's `imports_granularity = "Module"` is not available on the stable toolchain, so a check script in CI fails a brace group that holds `::`.
- **R17.** *Types bare, functions through their module.* A type or trait SHOULD be imported and used by its bare name, and a free function SHOULD be called through its module (`store::open(…)`, not `open(…)` after `use store::open`). A type name that collides or misleads when bare (`io::Error` beside the project's `Error`) is used through its module or renamed on import.
- **R18.** *Public items are documented.* Every public item MUST carry a doc comment, enforced by the `missing_docs` lint at warn. A comment SHOULD say what the code does not already say: the contract, the guarantee, the reason, a panic or an unsafe invariant, not a restatement of the signature.
- **R19.** *`#[rustfmt::skip]` only for alignment or generated code.* `#[rustfmt::skip]` MUST be used only for hand-aligned code (a table, a matrix) or generated code, and MUST carry a comment on the line before it saying which. A check script in CI fails a `rustfmt::skip` without that comment.
- **R20.** *Top-level order in a Rust file.* A Rust file MUST read, in this order: its module documentation; its `mod` items (declarations and inline modules); its `use` items (re-exports included); its `macro_rules!` definitions; its constants and statics; its types, each with its impl blocks; its free functions; and its test module last. Order within a group is not checked; rustfmt sorts the `mod` and `use` items. A `macro_rules!` that a child module uses MAY precede that `mod` line, with `#![expect(clippy::arbitrary_source_item_ordering, reason = "...")]` (STD-02 §R35). This is R6 for Rust, and it is a gate.
- **R21.** *A type and its impls are adjacent.* A type MUST be followed by its inherent impl and then its trait impls, standard-library traits before the project's, and no other item sits between them.
- **R22.** *Order inside an inherent impl.* An inherent impl MUST list, in this order: associated constants and types; associated functions with no receiver, constructors first (a constructor returns `Self`); `with_*` methods, whatever their receiver; methods taking `&self`; methods taking `&mut self`; methods that take `self` by value. Within each of these groups, methods private to the module follow the ones visible outside it.
- **R23.** *Struct literal field order.* A struct literal MUST list its fields in the order the struct declares them, whether a field is written in full or as a shorthand.
- **R26.** *`super` reaches one level.* A path MUST NOT contain `super::super`; an item further away is named from `crate::`.
- **R27.** *`use` items form four groups.* A Rust file's `use` items form four groups, each its own run separated from the next by a blank line, in this order: (1) imports from outside the crate (`std`, `core`, `alloc` and other crates, in the order rustfmt sorts them); (2) imports from inside the crate (`crate::`, `super::`, `self::` and child modules), cfg-gated private imports included; (3) re-exports (`pub use`, `pub(crate) use`); (4) re-exports gated on a test-only feature (`#[cfg(feature = "test-support")]`), last. A group with no items is omitted. rustfmt sorts within each blank-line-separated run, so each group MUST be its own run; a check script in CI enforces the grouping and the order, because rustfmt's `group_imports` is not available on the stable toolchain. The four groups together are R20's `use` group and R12's `use` block.
