---
id: STD-12-source-style
title: Language and source style — names, layout and idiom, as a common core with one subgroup per language
summary: Normative rules for how source code reads on the page — singular module and file names, blank lines between items, a line-width limit, named bindings, file order and the formatter as the CI gate plus checks for what it misses — as a core every language follows and a subgroup per language (Rust first) that names its formatter, lints and checks; follow them in every constellation code repository.
tags: [standard, style, naming, formatting]
version: 11
status: active
concern: "Does the source read the same way everywhere: names, layout and idiom?"
created_date: 2026-11-25
updated_date: 2026-12-10
last_validated: 2026-11-25
related: [STD-02-architecture-and-errors, STD-09-project-docs]
binds:
  globs: ["**/*.rs", "**/*.py", "**/*.ts", "**/*.tsx", "**/*.sh"]
---

# Language and source style

How source code reads on the page: what modules and files are named, where blank lines go, how wide a line may be, and which gates keep it that way. A formatter settles most of this, but not all: rustfmt on the stable toolchain inserts no blank line between items and leaves a statement it cannot fit unformatted while `cargo fmt --check` still passes. This standard names what the formatter must settle and adds a check for each thing it misses.

The standard is a **common core** and one **subgroup** per language. The common core (the `Core:` clusters below) states what every language must settle and binds any code repository. A language subgroup (`<key>/rules.md`) spells the core out for one language: its formatter and configuration, its lints and its check scripts, plus rules only that language needs. Rust ([`rust/rules.md`](rust/rules.md)) is the first subgroup. A repository applies the common core and only the subgroups of the languages in its profile. Like any new rule, a subgroup's rules take the next free numbers in this standard's single sequence, so a part is found by its directory and cluster heading, not by a number range.

Neighbouring standards own the rest, and their rules are not repeated here:
- Rust API naming, abbreviations and boolean mode parameters: STD-02 §R36 and §R37. Panics on fallible paths: STD-02 §R13. The shared lint baseline and how a suppression is written: STD-02 §R22 and §R35.
- Markdown and project documentation: STD-09.

This standard is a directory. This file holds the common binding text: the common rules, where the standard applies, and how to deviate. Beside it, [`why.md`](why.md) gives the reason for each common rule, [`checks.md`](checks.md) the gate that enforces it, [`exemplars.md`](exemplars.md) worked examples, [`CHANGELOG.md`](CHANGELOG.md) what changed in each version, [`INDEX.md`](INDEX.md) the generated rule index, and each language subgroup (`rust/`) holds its own `rules.md`, `why.md`, `checks.md` and `exemplars.md`.

## Rules

A MUST here is machine-checked: [`checks.md`](checks.md) names the CI gate for each. A SHOULD is reviewed.

### Core: names

- **R1.** *Singular names.* A module, source directory or source file MUST be named in the singular, for one of the things it holds or for the role it plays, never for the collection: `app/note/`, `contract/note.rs`, `driver/sqlite/`, `repository/note.rs`, `schema/note.rs`; not `apps/`, `contracts/` or `repository/notes.rs`. A database table follows the same rule (`note`, not `notes`). A name that a toolchain fixes as plural (Cargo's `tests/`, `examples/` and `benches/`) or that belongs to an external interface is exempt. Repository-level and documentation directories (`docs/`, `docs/runbooks/`, `operations/`) are out of scope.
- **R2.** *Bindings are named for what they hold.* A variable, parameter or loop variable MUST NOT be named with a single letter, closure parameters included. A generic type parameter and a lifetime may be a single letter when the letter says what it stands for.

### Core: layout

- **R3.** *The formatter is the gate.* Each profile MUST name one formatter and its checked-in configuration, and CI MUST run it in check mode on the toolchain the project builds with. A layout rule the formatter cannot enforce on that toolchain gets a check script in CI; it is not left to review.
- **R4.** *A blank line between items.* A blank line MUST separate a file's header documentation, its import block, and each top-level item, and MUST separate the members of a type (the methods of an implementation, the functions of a class).
- **R5.** *Line width.* A source line MUST NOT exceed the profile's width. The width is checked on the source as written, not only by the formatter, because a formatter may leave a line it cannot fit unformatted and still pass. A line that cannot be broken (one string literal or URL) is exempt, and the check recognises it.
- **R6.** *File order.* A source file SHOULD read in this order: header documentation, the declarations of its child modules, imports, constants, types, functions, and its tests last.
- **R7.** *Steps a reader can see.* Within a function, a blank line SHOULD separate the logical steps, and an operation SHOULD stay beside the handling of its error, not several lines below it.
- **R24.** *One subject per file.* A source file SHOULD hold one subject, one main type with its small satellites (its error, its options, its builder) or one group of functions on one subject, and be named for it. A file that needs a divider comment between sections SHOULD be split.
- **R25.** *Callers before callees.* Among a file's free functions, and among its private methods, the entry point SHOULD come first and each helper SHOULD follow the function that calls it.

### Core: shape

- **R8.** *A guarantee gets a name.* A step that carries a guarantee its caller relies on SHOULD be its own named function, so the name states the guarantee: for example, creating a missing key where a concurrent creator must win and both callers read the winning key. A step that carries no such guarantee stays inline; this is not a reason to extract a helper every few lines.
- **R9.** *No unnamed tuple of three or more.* A function SHOULD NOT return an unnamed tuple of three or more values; it returns a named type.
- **R10.** *Embedded SQL is laid out and its limits are named.* A SQL statement longer than one short line SHOULD be written across lines with its clauses indented, and a literal limit or size in it (a row cap, a batch size, a timeout) SHOULD be a named constant.

## Applies to

- `universal`: the rules in the `Core:` clusters, in every constellation code repository, whatever its languages.
- `rust`: the rules in the [`rust/`](rust/rules.md) subgroup (`Rust profile`), in every repository that contains Rust source, on top of the core.

Rules R4, R5 and the Rust profile's checks apply to source the project writes. Generated code that the project checks in is exempt where its file says it is generated.

**Adopting v1.** A new project meets every MUST from its first commit, with the gates in [`checks.md`](checks.md) in its CI. An existing project adds the gates in the change that adopts this standard and fixes what they find there, or records the gates it has not yet added as a deviation (below) until it does. The SHOULD rules bind new and changed code; an existing file is brought into line when a change touches it for another reason.

Left out on purpose: a cap on function length (dense code passes a length cap more easily than readable code, so a cap rewards the habit this standard stops), and a ban on implementation in a module's `mod.rs` (a driver's `mod.rs` holds its open call by design).

## Deviations

An adopting repo that departs from a rule records a decision in its own design docs, citing `STD-12@<version> §Rn` and the reason. It never edits its vendored copy of this standard.
