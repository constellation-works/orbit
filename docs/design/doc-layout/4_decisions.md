---
title: Doc Layout — Decisions
owner: claude
created_date: 2026-11-28
updated_date: 2026-12-17
status: Draft
feature: doc-layout
doc_role: decisions
type: design
summary: "Where Orbit's project docs deviate from STD-09, and the debt each deviation carries."
tags: [doc-layout, docs, principles, index]
---

# Doc Layout — Decisions

Record non-obvious decisions here by title. Task references carry provenance; superseded decisions remain in place so their original reasoning stays legible. See [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and required `Cost:` line.

Other layout choices are design prose in [2_design.md](./2_design.md).

## Licence, conduct and changelog files carry no frontmatter (STD-09@8 §R15)

**Recorded:** 2026-12-09 · [ORB-34409]
**Paths:** `CHANGELOG.md`, `LICENSE.md`, `CODE_OF_CONDUCT.md`

### Context

STD-09 §R15 asks every Markdown file at the repository root to open with frontmatter carrying `type` and `summary`.

### Decision

`LICENSE.md` and `CODE_OF_CONDUCT.md` hold only their text, with no frontmatter. `CHANGELOG.md` carries none either, as in formation's decision *The changelog carries no frontmatter*: it is compiled at release time (§R20). The same applies to any future licence, conduct or changelog file at the root.

### Consequences

- Cost: these three files have no summary row in `docs/INDEX.md`; readers reach them from the README.

## The link check skips historical records (STD-09@8 §R17)

**Recorded:** 2026-12-09 · [ORB-34409]
**Code anchors:** `scripts/docs/check-doc-links.py::EXCLUSIONS`

### Context

STD-09 §R17 asks CI to resolve every relative link and heading anchor in the documents §R15 covers. Decision logs, design templates, RCAs and the changelog record the tree as it stood when they were written.

### Decision

`check-doc-links.py` skips the paths in `EXCLUSIONS`: `docs/design/*/4_decisions.md`, `docs/design/_templates/*`, `docs/design/CONVENTIONS.md`, `docs/agents/records/rca/*` and `CHANGELOG.md` (85 files when recorded). A history entry is not rewritten when the file it names moves. Any new kind of historical record gets the same treatment, by adding its pattern to `EXCLUSIONS`.

### Consequences

- Cost: links in those files rot unseen. When recorded, checking them reported 143 broken links in 26 files.

## Released changelog headings stay as released (STD-09@8 §R18)

**Recorded:** 2026-12-09 · [ORB-34409] · **Resolved:** 2026-12-14 · [ORB-34412]
**Paths:** `CHANGELOG.md`, `RELEASING.md`

### Context

STD-09 §R18 asks for release headings in the form `## <version> - <YYYY-MM-DD>`. Orbit's released headings use an em dash, and RELEASING.md's template documented that separator.

### Decision

Released `## <version> — <date>` headings are frozen history and stay as released. The RELEASING.md template and future releases use a plain hyphen. The website parser accepts both forms.

### Consequences

- Cost: the changelog mixes two heading separators. A reader or tool that parses it must accept both.

## Breaking changes follow STD-09 §R19 (STD-09@8 §R19)

**Recorded:** 2026-12-09 · [ORB-34409] · debt: [ORB-34411] · **Resolved:** 2026-12-14 · [ORB-34411]
**Paths:** `RELEASING.md`, `scripts/release/release-breaking-changes.py`, `scripts/release/check-changelog-style.sh`

### Context

STD-09 §R19 asks for a `### Breaking` heading with one line per change, in the form `X -> do Y`. Orbit wrote `### Breaking Changes`, and each entry was a theme bullet followed by a migration line using `→`. The release tooling drafted and checked that shape.

### Decision

New release sections use `### Breaking`, one line per change in the form `X -> do Y`. [ORB-34411] moved RELEASING.md, the draft script and the style check to the §R19 shape. Released sections keep the shape they shipped with.

### Consequences

- Cost: the changelog mixes two breaking-change shapes. A reader or tool that parses it must accept both.

## Runbook openings meet STD-09@8 §R24

**Recorded:** 2026-12-09 · [ORB-34409] · resolved by [ORB-34413]
**Paths:** `docs/runbooks/`

### Context

Version 8 permits up to two opening sentences before the first command. Of the 48 runbooks checked on 2026-12-13, RB-32, RB-33 and RB-48 have three.

### Decision

[ORB-34413] shortened those three openings and aligned runbook openings with the first action. New runbooks follow the two-sentence limit.

### Consequences

- Cost: maintainers must keep the opening concise and the first command immediately after it.

## Docs carry no updated_date (STD-09@8 §R29)

**Recorded:** 2026-12-09 · [ORB-34409] · **Resolved:** 2026-12-16 · [ORB-34414]
**Paths:** `docs/`

### Context

STD-09 §R29 asks every document with frontmatter to carry `created_date` and an `updated_date` that changes with every content edit. Orbit lands many document changes in parallel, under [optimistic merging](../../principles/03-optimistic-merging.md).

### Decision

A document need not carry `updated_date`. If it did, every concurrent change to that document would conflict on the same line. Git history records each edit, and `last_validated` (§R30) records when the content was last checked. `created_date` is required, and legacy `created`, `updated` and `last_updated` keys are not allowed. The `created_date` backfill is complete: existing documents were backfilled from first-addition history and legacy modification dates were removed in [ORB-34414], with the remaining root project docs completed in [ORB-38161]; Git history preserves the edit history. The waiver that still applies is only the `updated_date` waiver recorded in `canon.toml`. A document that already carries `updated_date` may keep it. This waiver covers only STD-09 §R29; numbered design docs remain bound by the independent STD-06 §R4 rule, which still requires `updated_date` to change with every content edit.

### Consequences

- Cost: a reader needs git to learn when a document last changed.

## Task References

- [ORB-34409]: adopt STD-09 and record these deviations.
- [ORB-34412]: change the R18 release heading template while retaining the released-heading waiver.
- [ORB-34411], [ORB-34413], [ORB-34414]: address the remaining deviations recorded as debt.
- [ORB-38161]: complete the root project `created_date` backfill left by [ORB-34414].

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
