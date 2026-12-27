---
type: context
summary: "Full text of the AGENTS.md gate rules: which checks a diff runs before handoff, when local CodeQL is owed, and what a security review checks."
created_date: 2026-11-22
---

# Gate rules

The full text behind the `## Gates` and `## Local Rust CodeQL` bullets of the root [`AGENTS.md`](../../AGENTS.md): which checks a diff runs before handoff, and when local CodeQL is owed. The last section lists what a security review checks.

## Gates

- There is no required local full-suite gate for a diff. The required PR checks (Check / Clippy / Test and Test shards 1–3) cover formatting, lint, goldens and the full suite; a red check is repaired through the PR. Don't run `make ci`, `ci-fast`, `ci-lint`, `goldens` or `ci-test-affected` as blanket pre-handoff gates. Run what the change needs: tests of the changed behavior and `make goldens` when CLI help, MCP text or another golden surface changes (`UPDATE=1` regenerates; review the diff). A managed delivery's final validation runs `task.final_validation_commands`. See [development reference](../development/validation-and-ci.md#validation-and-ci).
- Before handing off a diff, run `make ci-guards` and `cargo fmt --all -- --check`. Also run `rustfmt --check --edition <crate edition> <path>…` for changed test `.rs` files. For changed root-workspace crates, run `make ci-lint-affected` as the pre-handoff lint check (production, all-target and rustdoc wrapper checks per changed crate; see [Validation and CI](../development/validation-and-ci.md#validation-and-ci)); for `desktop/`, run strict Cargo Clippy.
- When an edit changes a generated row of `docs/INDEX.md` or the feature board in `docs/design/FEATURES.md` (indexed frontmatter, first heading or summary), run `make docs-index` and `scripts/docs/generate-doc-indexes.sh --check`, and commit the generated changes with the source.
- `no-diff-expected` tasks run no workspace gates or validation commands and attach no `no-diff.json` or validation logs; run only what the brief requires.
- `skip-validation` and `skip-review` skip local validation (including docs-index) and review only while every changed path matches `workflow.light_delivery_paths`; any other path voids both. Only filing or an operator sets them. See [configuration reference](../config/04-workflow-tags.md#light-delivery-skip-review-and-skip-validation).

## Local Rust CodeQL

Hosted CodeQL (`.github/workflows/codeql.yml`) analyses `main` pushes and runs daily on `agent-main`, not on PRs. A docs-only push whose parent already has a successful completed run of this workflow skips the analysis jobs; the parent's code-scanning result still covers that unchanged code. A non-docs path, a parent without that proof, and the daily schedule still run every analysis job, as does `workflow_dispatch`. Its alerts become repair tasks. Run it locally only when the task repairs a CodeQL finding, is tagged `security` or `security-review`, or edits `.github/codeql/**` or `scripts/codeql-rust-local.sh`. Then follow the [local CodeQL runbook](../runbooks/RB-04-codeql-local.md):

- Extraction checks are required evidence; results from incomplete extraction can't confirm a repair.
- Run once per delivery against the final candidate, in the foreground with a timeout of at least 45 minutes, and read that run's `results.sarif`. An interrupted run starts over.
- Only Linux extracts every module. Elsewhere the script exits 3, and the check is owed by a Linux run recorded as `codeql` external evidence.

## Security review checklist

A security review checks each item below that the change touches, and names its evidence: a test through the real entry point, or the gap. An item that can't be decided counts as broken. Each one is a guarantee that a [published advisory](https://github.com/constellation-works/orbit/security/advisories?state=published) covers; add or extend an item only after its advisory is published. Rules are [STD-05](../standards/STD-05-security-boundaries/STD-05.md) unless named.

- **Authority comes from the host (§R1, §R2, §R3).** Who is calling is decided from something the host made: a run's own identity, a browser the operator enrolled, the owner-only forward socket. The environment, a label, a payload or reaching a local port proves nothing, and an unverified session is never recorded as a verified one. Check every write route in `crates/orbit-web/src/api/`, `orbit mcp serve`, `orbit tool run` and the plugin broker in `crates/orbit-runtime/src/host/plugin/broker/`.
- **The operator's acts stay with the operator (§R3, §R4).** Some acts only the operator approves, such as granting a script, granting tools to a task or enabling a plugin. No run, plugin, council or setting can do them, and a new act of that kind joins the floor in `crates/orbit-common/src/governance/floor.rs`. Check that file, `crates/orbit-core/src/app/task/decision/` and every other path that approves, installs or enables something.
- **A run can't write what Orbit trusts (§R1).** Records, settings, approvals, custom tools, plugin registrations and grants, and the audit log are closed to an agent's or a plugin's sandbox on both platforms. A call that changes something is recorded before it runs, and refused when it can't be. Check `crates/orbit-core/src/adapter/engine_host/actions/sandbox/`, `crates/orbit-tools/src/plugin/backend/` and `crates/orbit-core/src/adapter/command/dispatch/execute/`.
- **A file rule holds on every route to the file (§R6).** Where Orbit enforces a rule ([known limits](../../SECURITY.md#sandbox-model-and-known-limits)), it holds for the exact name, byte for byte; through a linked folder; with a wildcard anywhere in the path; for a real folder name that contains `*` or `?`; in both the repository folder and the run's own copy; and after a rename of the file or a folder above it. Check agent, review and recovery runs and plugins, on macOS and Linux: `crates/orbit-types/src/policy/`, `crates/orbit-exec/src/macos_sandbox/`, `linux_sandbox/` and `linux_landlock/`.
- **What a sandbox opens is checked first (§R6, §R7).** Every extra mount or write grant, such as Git data, the build cache or a grant derived from the workspace, is resolved to its physical path and confirmed to be what it claims. A pointer file alone is not enough. Check `git.rs`, `mounts.rs` and `write_grants.rs` in `crates/orbit-exec/src/linux_sandbox/`, and the macOS grants.
- **What runs is what was approved (§R7, §R21).** An approval binds to the content, including the interpreter and the staged copy of a plugin. Changed content needs a new approval. Check `crates/orbit-runtime/src/host/exec/scripts.rs`, `crates/orbit-runtime/src/host/plugin/grants.rs` and `crates/orbit-core/src/app/plugin/install/`.
- **Stored text holds no credential (§R13, §R14).** Redaction learns the credential-named values a run is given before any of its output is kept, including runtime defaults, crew values and values that change during the run. Check `crates/orbit-common/src/security/redaction/`, `crates/orbit-config/src/resolved/execution_env.rs` and each writer of provider output.
- **Text from elsewhere stays text (§R27, §R28).** The dashboard shows another host's logs as plain text, and a command printed for someone to paste quotes every value in it. Check `crates/orbit-web/assets/dashboard/js/` and each caller that builds a suggested command, which quotes through `crates/orbit-types/src/plugin/shell.rs` or `crates/orbit-common/src/process/shell.rs`.
- **Unknown is not a pass (STD-05, "Fail closed"; STD-02 §R29).** Landing waits for every check the branch requires, including one that has not reported yet. Check `crates/orbit-engine/src/executor/automation/vcs/pr/` and `crates/orbit-core/src/app/task/external_merge/`.
