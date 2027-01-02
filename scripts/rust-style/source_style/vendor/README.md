# Rust parser assets

The style checker uses release files from two npm tarballs. They are unmodified
except for [one line](#local-patch) of `web-tree-sitter.cjs`.
Their exact versions and archive integrity values are in `package-lock.json`.
Dependabot tracks these packages through this directory's npm manifest.
The checker never installs the packages and only loads these release files.

| Package | Files copied from the archive's `package/` directory |
| --- | --- |
| `web-tree-sitter` | `web-tree-sitter.cjs`, `web-tree-sitter.wasm`, `LICENSE` as `web-tree-sitter.LICENSE` |
| `@vscode/tree-sitter-wasm` | `wasm/tree-sitter-rust.wasm` as `tree-sitter-rust.wasm`, `LICENSE` as `vscode-tree-sitter-wasm.LICENSE` |

The Rust grammar uses Tree-sitter language ABI 15. Its upstream MIT
license is in `tree-sitter-rust.LICENSE`.

## Local patch

`web-tree-sitter.cjs` 0.27.3 carries one changed line, in `addEmJs`:

| Release | Here |
| --- | --- |
| `jsArg.replace("*", "")` | `jsArg.replaceAll("*", "")` |

The release removes only the first `*` of a pointer argument, so `char**` leaves
one behind. Code scanning reports that as `js/incomplete-sanitization`. The Rust
grammar loaded here holds no such function, so the checker never runs the line.

`test-check-source-style-diff.py` undoes the patch and compares the result with
the SHA-256 of the release file. It fails when the patch is missing and when
anything else in the file differs from the release.

## Refresh

To refresh, update the exact versions in `package.json` and regenerate the
lockfile with `npm install --package-lock-only --ignore-scripts`
in this directory. Use `npm pack --ignore-scripts` to obtain each tarball, verify
its SHA-512 against the updated lockfile, and copy only the listed files.
Then look at `addEmJs` in the new `web-tree-sitter.cjs`:

- If the release still removes only the first `*`, apply the patch again and set
  `RELEASED_PARSER_SHA256` in the test to the SHA-256 of the release file.
- If the release removes every `*`, drop the patch: delete the section above,
  the test and its constants, and restore the first sentence of this page and
  the comment in `.gitattributes`.

Refresh the corresponding SHA-256 entries in `check-source-style-diff.py` and
run `make ci-guards` and `python3 scripts/rust-style/test-check-source-style-diff.py`
from the repository root.
