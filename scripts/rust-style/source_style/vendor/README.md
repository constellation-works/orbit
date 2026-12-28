# Rust parser assets

The style checker uses unmodified release files from two npm tarballs.
Their exact versions and archive integrity values are in `package-lock.json`.
Dependabot tracks these packages through this directory's npm manifest.
The checker never installs the packages and only loads these release files.

| Package | Files copied from the archive's `package/` directory |
| --- | --- |
| `web-tree-sitter` | `web-tree-sitter.cjs`, `web-tree-sitter.wasm`, `LICENSE` as `web-tree-sitter.LICENSE` |
| `@vscode/tree-sitter-wasm` | `wasm/tree-sitter-rust.wasm` as `tree-sitter-rust.wasm`, `LICENSE` as `vscode-tree-sitter-wasm.LICENSE` |

The Rust grammar uses Tree-sitter language ABI 15. Its upstream MIT
license is in `tree-sitter-rust.LICENSE`.

To refresh, update the exact versions in `package.json` and regenerate the
lockfile with `npm install --package-lock-only --ignore-scripts`
in this directory. Use `npm pack --ignore-scripts` to obtain each tarball, verify
its SHA-512 against the updated lockfile, and copy only the listed files.
Refresh the corresponding SHA-256 entries in `check-source-style-diff.py` and
run `make ci-guards` and `python3 scripts/rust-style/test-check-source-style-diff.py`
from the repository root.
