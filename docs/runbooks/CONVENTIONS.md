---
type: runbook
summary: Authoring and maintenance conventions for Orbit operator, contributor, and release runbooks.
tags: [docs, operations, runbooks]
paths: ["docs/runbooks/**"]
related_features: []
related_artifacts: []
last_validated: 2026-11-19
---

# Runbook Conventions

Runbooks under `docs/runbooks/` are command-first procedures for operating Orbit after
installation, developing it, and releasing it. They optimize for a reader arriving with
a concrete goal or symptom, not for explaining system design from first principles.

## 1. Scope

Create or extend a runbook when the reader needs to do one of these things:

- perform a repeatable operational task;
- diagnose a recognizable failure mode;
- recover state safely;
- verify that a runtime surface is healthy; or
- build, validate, or release Orbit.

Keep reference material in [configuration reference](../config/README.md), implementation rationale under
[`docs/design/`](../design/), and reusable code shapes under
[`docs/design-patterns/`](../design-patterns/). Host inventories, credentials, ports, unit
enablement, and machine-specific sync topology belong in a private operations knowledge base.

## 2. Files and frontmatter

- Use one operator goal or tightly coupled failure mode per file.
- Follow STD-09@5 §R28 for runbooks: name each file `RB-<nn>-<slug>.md`,
  where `nn` is the next free two-digit number and `slug` is lowercase kebab-case.
  Never reuse a number, even after a runbook is removed. Set the frontmatter `id`
  to the filename stem, for example `RB-25-example-procedure`.
- Do not create a `README.md`; [`../INDEX.md`](../INDEX.md#runbooks) is the generated index.
- `CONVENTIONS.md` is the authoring guide, not a runbook.

Runbooks keep the existing YAML header as ordinary Markdown metadata. `type` and
`summary` make the generated index useful; `id` matches the filename stem. The remaining fields are optional.

```yaml
---
id: RB-25-example-procedure
type: runbook
summary: One-line retrieval hook naming the operator goal or symptom.
tags: [operations, recovery]
paths: ["crates/orbit-store/**"]
related_features: [orbit-core]
related_artifacts: ["<task-id>"]
---
```

Use `paths` only for source areas to which the procedure genuinely applies. Use
`related_artifacts` for the tasks, retained ADR references, or frictions that establish the behavior;
do not invent IDs for documentation-only edits.

## 3. Recommended structure

Start with an H1 that names the operator outcome. Follow it with a short sentence saying
when to use the runbook. Then use only the sections the procedure needs, normally in this
order:

1. **Prerequisites or safety** — required state, backups, service-stop requirements, and
   destructive effects.
2. **Inspect or diagnose** — commands that establish the actual state before mutation.
3. **Procedure** — ordered, copyable steps with placeholders explained before use.
4. **Verification** — the observable success condition and expected exit status/output.
5. **Rollback or escalation** — how to return to the prior state or what evidence to gather
   when the procedure fails.
6. **Related references** — links to configuration, design, or adjacent runbooks.

Do not add empty boilerplate sections. A read-only inspection runbook may need only an
inspection sequence and interpretation notes.

## 4. Commands and safety

- Prefer commands that can be copied as written. Mark placeholders with angle brackets and
  define them nearby.
- Establish the exact binary, config path, workspace, branch, and relevant environment
  overrides before diagnosing unexpected behavior.
- Put a warning immediately before destructive or irreversible commands. Name what will be
  deleted, overwritten, restarted, or made unavailable.
- For SQLite in WAL mode, never recommend copying only the live main database file. Stop
  writers or use a consistent snapshot mechanism.
- Show expected output only when it helps the operator distinguish success from a dangerous
  partial result. Label excerpts as examples rather than promises of byte-for-byte output.
- Prefer public CLI surfaces over direct database edits. When recovery requires `sqlite3`,
  explain why and require a backup first.
- Never embed secrets, machine-specific credentials, or private hostnames.

## 5. Maintenance and porting

- Update the runbook in the same change as behavior that makes a command, path, state
  transition, or expected output stale.
- Keep [`../INDEX.md`](../INDEX.md#runbooks) generated and short; substantive procedures
  belong here and should not be duplicated in the index.
- When splitting a large document, preserve operational detail, repair relative links, and
  replace section-number references with direct file links.
- Search the repository for incoming links before moving or renaming a runbook. Prefer a
  stable index or short redirect over silently breaking established paths.
- Run the repository's documentation checks after substantial edits.

## 6. Section index

Do not edit [`../INDEX.md`](../INDEX.md#runbooks) by hand. Give each runbook a precise H1 and
one-line `summary`, then run `scripts/docs/generate-doc-indexes.sh` from the repository root. Use
`scripts/docs/generate-doc-indexes.sh --check` to verify that the top-level doc index is current.

The generator's `runbook_group` function maps filenames to exactly one audience group:

- **Operate Orbit** is the default for runbooks about installed Orbit, including onboarding,
  health checks, state recovery, and runtime administration.
- **Develop and release** contains these authoring conventions and the explicitly mapped
  build-budget, compiler-cache, CodeQL, perf-timing-protocol, website-validation, web-memory-soak,
  full-QA-sweep, and release procedures.

When adding a contributor or release procedure, add its filename to the generator's
**Develop and release** case. New runbooks otherwise appear automatically under
**Operate Orbit**. Grouping is maintained in this map, not in a frontmatter field.

The same index discovers top-level Markdown guides (excluding `INDEX.md`), all Markdown
design patterns, and QA Markdown records, including their `README.md`. It uses their H1
and frontmatter `summary`, falling back to the filename and first body paragraph when
needed. Add documentation in those locations and regenerate the index; no guide list
needs manual maintenance.
