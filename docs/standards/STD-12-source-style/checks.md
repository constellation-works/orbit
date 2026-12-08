# Machine checks — STD-12 Language and source style

The gate that enforces each common rule in [STD-12](STD-12.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only. Gates for the Rust subgroup live in [`rust/checks.md`](rust/checks.md).

The check scripts are built in `rust-cli-template` first, as `scripts/check-source-style.sh` run by its `make ci`; a project made from the template inherits them. Until a script exists, its rule is a deviation the adopting repo records. No constellation repository carries these scripts at v1.

| Rule | Gate |
|---|---|
| R1 | A CI step that fails on a plural module, source directory or source file name outside an allow-list of toolchain-fixed names (`tests`, `examples`, `benches`). It reads names, so it cannot tell a plural from a singular ending in `s` (`status`, `address`): the repository keeps those in the same allow-list. |
| R2 | Each profile's lint; Rust: R14. |
| R3 | The profile's formatter in check mode in CI; Rust: R11. |
| R4 | The profile's check script; Rust: R12. |
| R5 | The profile's check script; Rust: R13. |
| R6 | review-only |
| R7 | review-only |
| R8 | review-only |
| R9 | review-only |
| R10 | review-only |
| R24 | review-only |
| R25 | review-only |
