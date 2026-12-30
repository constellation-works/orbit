---
type: context
summary: "Orbit agent guide: rules, branching, gates, code, tests, CodeQL"
last_validated: 2026-12-08
---

# Orbit — agent guide

Orbit is a local-first Rust coding-agent runtime. `CLAUDE.md` imports it; use the `orbit` skill for lifecycle work.

## Rules

- Stay in scope. In managed activities, the pipeline owns commits and delivery transitions. Implementation and PR requests don't authorize merges.
- Use `orbit.task.add` for IDs and `orbit.task.update` for edits. Never invent IDs or edit task files.
- Don't add cross-crate deps without updating [`ARCHITECTURE.md`](ARCHITECTURE.md).
- Judge from current code, tests and requirements, not historical ADRs.
- Don't touch `CHANGELOG.md`; compiled at release time ([`RELEASING.md`](RELEASING.md)).
- For [breaking changes](RELEASING.md#versioning), tag the task `breaking-change` and add one execution-summary line `Breaking: <x removed → use y>`; the reviewer confirms both.
- Update affected docs in the code PR. Stale docs block review. Document new features separately.
- Edit `AGENTS.md` only for affected rules, commands or pointers. Remove obsolete guidance.
- List `docs/config/` in `context_files` only for docs-only edits there. Code tasks update those pages in the same PR.
- Keep `last_validated` for `doc-duties` in root `AGENTS.md`, `CONTRIBUTING.md`, `SECURITY.md`, `ARCHITECTURE.md` and `RELEASING.md`.
- At handoff list commands as passed, failed or not run. Never say "tested" or count unavailable checks as passes.
- Never commit secrets: not in code, docs, records, commit messages or filenames.

## Branching

Reserve `main` for releases and hotfixes. Task PRs target `agent-main`; hotfixes land there first except as in [RELEASING.md](RELEASING.md).

## Gates

- Required PR checks (Check/Clippy/Test, Test shards 1–3) cover format, lint, goldens and full suite; fix PR failures. Don't run `make ci`, `ci-fast`, `ci-lint`, `goldens` or `ci-test-affected` as blanket gates. Run what the change needs: affected tests and `make goldens` when CLI help, MCP text or other golden surfaces change (`UPDATE=1` regenerates; review the diff). See [dev docs](docs/development/validation-and-ci.md#validation-and-ci).
- Anchor focused `cargo test -p <crate> …` on `-p orbit-cli` to share one feature set and reuse the cached build.
- Before handoff, run `make ci-guards`, `cargo fmt --all -- --check`, and `make ci-lint-affected` for changed root-workspace crates. Pre-handoff checks, the `docs/INDEX.md` rule and `no-diff-expected`: [gate rules, Gates](docs/agents/gate-rules.md#gates). Light-delivery tags: [workflow tags](docs/config/04-workflow-tags.md#light-delivery-skip-review-and-skip-validation).
- Cargo gates sharing a target directory run sequentially; overlapping ones need separate `CARGO_TARGET_DIR`s; a rebuilt `orbit` binary in `target/debug/` breaks generation-bound fixtures (F2026-10-118).

## Code

- Layering, scoping: [`ARCHITECTURE.md`](ARCHITECTURE.md). Reusable patterns: [`docs/design-patterns/`](docs/design-patterns/).
- `[workspace.lints]` warns on `unwrap`/`expect`. Propagate `OrbitError` across crates. Use `tracing`. No `print!` or locks across `.await`. `missing_docs` warns in `orbit-cli` (binary), `orbit-clock`, `orbit-common`, `orbit-config`, `orbit-web` and `orbit-desktop`. Other library roots opt out.
- Default to `pub(crate)`, `.workspace = true` deps, bounded channels, typed `thiserror` variants.
- Prefer the fewest moving parts: delete dead code and stale docs together; compatibility only for an external contract or persisted format.
- Past ~800 lines, split a file with more than one responsibility along those; don't scatter closely related code.
- Greppable names, the skill-doc sync command and footprint companions (files a plan must declare): [code rules](docs/agents/code-rules.md).
- Never expose internal task/friction IDs in user-facing output, CLI help (Clap renders `///`) or MCP text.
- User-facing CLI help/errors, MCP descriptions and UI text must stand alone: no source-tree paths or repo docs, only verified published docs or installed resources. Contributor docs and user-workspace paths like `.orbit/tmp/` may cite source paths.

## Tests

- Never add UI tests (browser, Playwright or DOM-stub) of the dashboard, web pages, docs site or desktop UI, not even for a bug fix.
- Test admission, text matching, layout and the CI budget: [test and QA rules, Tests](docs/agents/test-and-qa-rules.md#tests). Check UI changes with manual QA, screenshots and STD-07 UI review: [QA](docs/agents/test-and-qa-rules.md#qa).

## Local Rust CodeQL

Required only for CodeQL fixes, `security` or `security-review` tasks, or edits to `.github/codeql/**` or `scripts/codeql-rust-local.sh`. Only Linux extracts every module; elsewhere the script exits 3. Record the required Linux run as `codeql` external evidence. See [gate rules, Local Rust CodeQL](docs/agents/gate-rules.md#local-rust-codeql).

<!-- canon:begin -->
<!-- Managed by canon sync; edits inside this block are overwritten. -->
## Standards from the constellation canon

This repository adopts these standards from the `constellation` canon, vendored read-only in `docs/standards/` (each a directory: `STD-nn.md` holds the rules, `why.md` and `checks.md` the reasons and gates):

- `STD-01@9` — [STD-01.md](docs/standards/STD-01-cli-surface/STD-01.md): CLI surface — command grammar, inputs and effects, output modes, errors, help, and golden-tested public surfaces
- `STD-02@21` — [STD-02.md](docs/standards/STD-02-architecture-and-errors/STD-02.md): Architecture and errors — layering, boundaries, typed errors, failure semantics, idiom and naming, logging, and test…
- `STD-03@3` — [STD-03.md](docs/standards/STD-03-concurrency-and-process-safety/STD-03.md): Concurrency and process safety — locks, channels, durable writes, state evolution, subprocess lifecycles, destructive…
- `STD-04@7` — [STD-04.md](docs/standards/STD-04-testing-and-verification/STD-04.md): Testing and verification — test design, hermetic tests, honest gates, docs as contracts, and evidence-based…
- `STD-05@5` — [STD-05.md](docs/standards/STD-05-security-boundaries/STD-05.md): Security boundaries — authority, filesystem containment, child environments, redaction, local network surfaces, supply…
- `STD-06@8` — [STD-06.md](docs/standards/STD-06-design-docs-and-feature-tracking/STD-06.md): Design docs and feature tracking — one folder per feature, a delivery stage separate from doc approval, a generated…
- `STD-07@22` — [STD-07.md](docs/standards/STD-07-ui-ux/STD-07.md): UI and UX — consistent spacing, shared edges, one type scale, minimal words, show each thing once, honest charts…
- `STD-09@9` — [STD-09.md](docs/standards/STD-09-project-docs/STD-09.md): Project docs — a shared structure for the README and common repository documentation
- `STD-11@7` — [STD-11.md](docs/standards/STD-11-agent-context/STD-11.md): Agent context — skills, instruction files, and any context an agent rereads
- `STD-12@13` — [STD-12.md](docs/standards/STD-12-source-style/STD-12.md): Language and source style — names, layout and idiom, as a common core with one subgroup per language
- `STD-16@3` — [STD-16.md](docs/standards/STD-16-release-engineering/STD-16.md): Release engineering

Follow them; they are normative. To deviate from a rule, record a decision in this repository's design docs citing `STD-nn@<version> §Rn` and list it under `[[adopt.deviation]]` in `canon.toml`; never edit `docs/standards/` (`sh docs/standards/check.sh` enforces this).
Reviewers check every change against the adopted standards and report violations as `STD-nn §Rn` with file:line evidence.
If a vendored standards file is wrong, attach a patch for the canon to the task and stop; never sync from a local canon clone.
Profile: [cli, rust, service, stateful, ui]
Principles v1: [principles/principles.md](docs/standards/principles/principles.md)
<!-- canon:end -->
