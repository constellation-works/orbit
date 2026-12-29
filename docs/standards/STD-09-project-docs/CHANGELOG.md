# Changelog — STD-09 project docs

Version history of [STD-09](STD-09.md). Adopting repos pin the `version:` in its frontmatter as `STD-09@<version>`; a version changes only when a rule is added, removed or changed in meaning.

- **v1 (2026-11-21):** initial publication, R1–R14. From the owner's direction in the chief's chat on 2026-11-21, with Orbit's README at `e83ed04050` as the base.
- **Editorial (2026-11-23, version unchanged):** the frontmatter drops `status`, which nothing read (ORB-27289).
- **v2 (2026-11-25):** R15 added: YAML frontmatter (type, summary) on root and docs/ Markdown; README and root agent files exempt (scribe standard-9, ORB-27809). R16 added: docs/INDEX.md generated from summaries; CI fails when stale (scribe standard-9, ORB-27809). R17 added: links and heading anchors resolve in every §R15 document, checked in CI (scribe standard-9, ORB-27809). R18 added: CHANGELOG.md opens with Unreleased, then one section per release (scribe standard-9, ORB-27809). R19 added: breaking changes under ### Breaking, each with a one-line migration (scribe standard-9, ORB-27809). R20 added: CHANGELOG.md compiled at release time from merged work; tasks never edit it (scribe standard-9, ORB-27809). R21 added: root ARCHITECTURE.md holds the layering rules and the dependency table (scribe standard-9, ORB-27809). R22 added: a script enforces every dependency-table edge; table updated in the same commit (scribe standard-9, ORB-27809). R23 added: docs/architecture/ data-flow README and one page per component (scribe standard-9, ORB-27809). R24 added: runbooks cover one goal or failure mode, command first, no inventory or credentials (scribe standard-9, ORB-27809). R25 added: SECURITY.md with private reporting, scope and known limits (scribe standard-9, ORB-27809). R26 added: CONTRIBUTING.md with setup, required checks, and agent use (scribe standard-9, ORB-27809).
- **v3 (2026-11-25):** Define one source line per Markdown prose block in the constellation canon (scribe standard-19).
- **Editorial (2026-11-25, version unchanged):** Name the canon lint gate (`line_wrapped`) for R27 (ORB-28282).
- **v4 (2026-11-25):** R28 (runbook file naming), R29 (`created_date` and `updated_date`) and R30 (`last_validated`) added, moved unchanged from STD-13 v1 §R1–§R3 (scribe standard-10, ORB-28209). STD-13 is retired into this version on the owner's direction that these rules belong in `docs/standards/STD-09-project-docs`.
- **Editorial (2026-11-27, version unchanged):** existing lines in `why.md` and `CHANGELOG.md` that quoted a person's chat words now record them as facts (the role or owner, the date, the decision), with the raw words kept in the scribe entries and tasks (scribe standard-29).
- **v5 (2026-11-27):** Link the feature board once rather than indexing each feature design document (scribe standard-30).
- **Editorial (2026-11-29, version unchanged):** lines that named the owner by name now say "the owner", so the canon names no person now that it is vendored into public repositories (canon design §14 step 8; chief, g-9, under canon-wording, ORB-30750).
- **v6 (2026-11-30):** R21 changed: the root ARCHITECTURE.md is a slim overview that defers to docs/architecture/ (layering rules, the dependency table and one link per component page); module trees and other per-component detail live in docs/architecture/<component>.md, and a gate that reads the architecture map reads it from there (scribe standard-40).
- **Editorial (2026-12-09, version unchanged):** R12 gate cell cites Orbit's scripts at their folders since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **Editorial (2026-12-09, version unchanged):** R12's reason cites Orbit's link checker at its folder since orbit#13718 (7b5cdf5dcd); no rule changed (ORB-34370).
- **Editorial (2026-12-09, version unchanged):** the R12 exemplar cites Orbit's `check-doc-links.py` and `ci-guardrails.sh` at their folders since orbit#13718 (7b5cdf5dcd). No rule changed (ORB-34370).
- **v7 (2026-12-10):** R31 added: a start page that maps the project's subjects (ORB-34975).
  - R32 added: a list of pages in each folder, by subject (ORB-34975).
  - R33 added: every guide within three links, and records kept apart (ORB-34975).
  - R34 added: a guide names its reader and question (ORB-34975).
  - R35 added: the answer comes first, in one sentence (ORB-34975).
  - R36 added: a contents list past 1,200 words, and no length limit (ORB-34975).
  - R37 added: what most readers came for goes first (ORB-34975).
  - R38 added: a term is explained where it first appears (ORB-34975).
  - R39 added: caps of 80, 60 and 40 words (ORB-34975).
  - R40 added: split or move long text, never squeeze it (ORB-34975).
  - R41 added: cases that share a form go in a table (ORB-34975).
  - R42 added: new pages meet the rules, and old ones as they are edited. The scope now tells a guide from a record, and takes in reference docs (ORB-34975).
  - R16 changed: the index is a catalogue, and the start page is the way in (ORB-34975).
  - R24 changed: at most two sentences before the command, and a runbook directory may have a README, since R32 asks for one (ORB-34975).
- **v8 (2026-12-10):** R36 and R39 are checked by `checks/project-docs.py`, which is vendored with the standard and only warns. It also warns about part of R31 to R35. R42 is checked in review, because no script reads what a change touched. No rule's words change (ORB-35058).
- **Editorial (2026-12-13, version unchanged):** Replaced cross-links to retired `STD-08` with `CP-4` and `STD-11` (`related:`, intro neighbour bullet, and *Applies to*). No rule changed (ORB-33298).
- **v9 (2026-12-24):** R20 changed: the change that compiles the changelog also opens the next `## Unreleased` section, and any other change may repair a heading or the order of the sections but no entry (ORB-41101, ORB-34277)
- **Editorial (2026-12-24, version unchanged):** the R2 and R12 gate cells, and R12's reason and exemplar, now say what Orbit's `scripts/docs/check-doc-links.py` checks since `83f5a0014a`: the README's size and relative HTML links. No rule changed (ORB-37006).
- **Editorial (2026-12-28, version unchanged):** R29 clarifies that `updated_date` records the date of the latest content edit. Edits on the same day share that date (source: ORB-42697).
