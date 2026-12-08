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

| Rule | Gate |
|---|---|
| R11 | `cargo fmt --all --check` in CI on the stable toolchain; `rustfmt.toml` holds no option that stable rustfmt warns is unstable. |
| R12 | `scripts/check-source-style.sh`, blank-line check. To be built in the template. |
| R13 | `scripts/check-source-style.sh`, line-width check against `max_width`. To be built in the template. |
| R14 | `clippy::min_ident_chars` with `allowed-idents-below-min-chars = []`. |
| R15 | `clippy::wildcard_imports` and `clippy::enum_glob_use`, with the lint's default exceptions. |
| R16 | `scripts/check-source-style.sh`, a `use` whose brace group holds `::`. To be built in the template. |
| R17 | review-only |
| R18 | The `missing_docs` lint for presence; the content clause is review-only. |
| R19 | `scripts/check-source-style.sh`, a `rustfmt::skip` without the comment on the line before it. To be built in the template. |
| R20 | `clippy::arbitrary_source_item_ordering` at warn, with `source-item-ordering = ["module"]`, `module-item-order-groupings` (modules: extern_crate, mod, foreign_mod; use: use; macros: macro; constants: static, const; types: ty_alias, enum, struct, union, trait, trait_alias, impl; functions: fn, global_asm) and `module-items-ordered-within-groupings = "none"` in `clippy.toml`, run by `cargo clippy --all-targets -- -D warnings` (STD-02 §R22). |
| R21 | scripts/check-source-style.sh, to be built in the template. |
| R22 | scripts/check-source-style.sh, to be built in the template. |
| R23 | clippy::inconsistent_struct_constructor at warn, with check-inconsistent-struct-field-initializers = true in clippy.toml. |
| R26 | `scripts/check-source-style.sh`: a text match for `super::super` in `.rs` files (the script is to be built in the Rust CLI template) |
| R27 | `scripts/check-source-style.sh`: fails a `use` run that mixes groups, or groups out of order. To be built in the template. |
