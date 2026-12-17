# Machine checks — STD-12 Language and source style

The gate that enforces each common rule in [STD-12](STD-12.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only. Gates for the Rust subgroup live in [`rust/checks.md`](rust/checks.md).

The Rust profile's layout checks (R12, R13, R16, R19, R21, R22, R26 and R27; see [`rust/checks.md`](rust/checks.md)) are one portable script, [`checks/source_style.py`](checks/source_style.py), vendored with this standard and run by each adopter's `check.sh` since v12. R1's names check is still each repository's own script, first built in `rust-cli-template`. A profile with no check script yet records the missing gate as a deviation.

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
