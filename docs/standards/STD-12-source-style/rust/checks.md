# Machine checks — STD-12 Language and source style, Rust

The gate that enforces each rule in the [`rust`](rules.md) subgroup of [STD-12](../STD-12.md), or `review-only`.

The Rust lints go in the workspace lint table beside STD-02 §R22's baseline, so `cargo clippy --all-targets -- -D warnings` fails on them:

```toml
[workspace.lints.rust]
missing_docs = "warn"

[workspace.lints.clippy]
min_ident_chars = "warn"
wildcard_imports = "warn"
enum_glob_use = "warn"
```

and in `clippy.toml`:

```toml
allowed-idents-below-min-chars = []
```

The layout checks rustfmt cannot make on the stable toolchain (R12, R13, R16, R19, R21, R22, R26 and R27) are one portable script, [`checks/source_style.py`](../checks/source_style.py), which the adopter's generated `check.sh` runs as `python3 -I -B` from the repository root. It reads every tracked or new `.rs` file outside `target/`, skips a file whose leading comments say `@generated`, and prints one `STD-12 §Rn <path>:<line>: <what>` line per finding. Its docstring states each check and its known limits. An adopter that cannot meet one of these rules yet records a deviation and admits the findings to its `canon.baseline`; it does not keep its own copy of the checker.

| Rule | Gate |
|---|---|
| R11 | `cargo fmt --all --check` in CI on the stable toolchain; `rustfmt.toml` holds no option that stable rustfmt warns is unstable. |
| R12 | `checks/source_style.py`: a missing blank line after the module documentation, around the `mod` block and the `use` block, between top-level items or between an impl's methods, and a blank line inside a run of `mod x;` declarations other than the one before R20's `#[cfg(test)]` module. |
| R13 | `checks/source_style.py`: a line of a `.rs` file longer than 100 characters, apart from one string literal or URL, and a `max_width` in `rustfmt.toml` other than 100. |
| R14 | `clippy::min_ident_chars` with `allowed-idents-below-min-chars = []`. |
| R15 | `clippy::wildcard_imports` and `clippy::enum_glob_use`, with the lint's default exceptions. |
| R16 | `checks/source_style.py`: a `use` whose brace group holds `::`. |
| R17 | review-only |
| R18 | The `missing_docs` lint for presence; the content clause is review-only. |
| R19 | `checks/source_style.py`: a `rustfmt::skip` without a comment on the line before it. |
| R20 | `clippy::arbitrary_source_item_ordering` at warn, with `source-item-ordering = ["module"]`, `module-item-order-groupings` (modules: extern_crate, mod, foreign_mod; use: use; macros: macro; constants: static, const; types: ty_alias, enum, struct, union, trait, trait_alias, impl; functions: fn, global_asm) and `module-items-ordered-within-groupings = "none"` in `clippy.toml`, run by `cargo clippy --all-targets -- -D warnings` (STD-02 §R22). |
| R21 | `checks/source_style.py`: an impl that does not directly follow its type and the type's other impls, or impls out of the inherent, standard-library, project order. |
| R22 | `checks/source_style.py`: an inherent impl's member out of R22's order. |
| R23 | clippy::inconsistent_struct_constructor at warn, with check-inconsistent-struct-field-initializers = true in clippy.toml. |
| R26 | `checks/source_style.py`: a path that holds `super::super`. |
| R27 | `checks/source_style.py`: a `use` run that mixes groups, a group split by a blank line, or groups out of order. |
| R28 | review-only. A repository MAY gate the lines a change adds; Orbit does, with `scripts/rust-style/check-source-style-diff.py`, and cleans up the older ones apart from it. |
