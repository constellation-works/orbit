---
id: STD-06-design-docs-and-feature-tracking
title: Design docs and feature tracking — one folder per feature, a delivery stage separate from doc approval, a generated feature board, admitted decisions, and tasks tagged with their feature
summary: Normative rules for how a project keeps feature designs and knows where each feature stands — one docs/design/<feature>/ folder scaffolded with an overview, a design and a decisions doc, required frontmatter, a `stage` and `next` on the overview kept apart from the doc's approval `status`, a generated and CI-checked feature board, decision entries admitted only when they explain surprising code or govern future choices, and every implementation task tagged with its feature slug so live progress is read from the tracker; follow it in any project with design docs.
tags: [standard, docs]
version: 8
status: active
concern: "Is the design recorded where and how the next reader will look for it?"
created_date: 2026-10-25
updated_date: 2026-12-19
last_validated: 2026-10-25
related: [STD-04-testing-and-verification]
binds:
  globs: ["docs/design/**"]
---

# Design docs and feature tracking

These rules cover where a project writes down its feature designs, how it records how far each feature is built, and how that record stays tied to the work tracker. They exist so that one read of a generated board answers "what are we building, and where does each thing stand", and one tag query answers "which tasks belong to it".

Every rule is portable. A project with three features and a plain issue tracker can comply. The minimum is:
- one folder per designed feature with `1_overview.md`, `2_design.md` and `4_decisions.md`, each starting with frontmatter;
- `stage` and `next` on `1_overview.md`;
- a script that renders the board and fails CI when a stage is missing;
- the feature slug as a tag on each task that implements the feature.

Orbit is the worked example, not the audience. Orbit paths are relative to `codebases/orbit/`. "Tracker" means the project's task system (Orbit, for constellation repos).

Other standards own the neighbouring rules, and this one does not repeat them:
- **Docs claims as contracts** (a documented behaviour is tested or marked) are [STD-04](../STD-04-testing-and-verification/STD-04.md) §R13 and §R14. This standard covers the design record, not user documentation.
- **Regenerated artifacts checked in CI** are STD-04 §R11. §R9 below applies it to the feature board.

The keywords MUST, MUST NOT and SHOULD are normative. A rule marked *review-only* in [`checks.md`](checks.md) has no automated gate, so a reviewer enforces it.

This standard is a directory. This file holds the binding text: the rules, where they apply, and how to deviate. Beside it, [`why.md`](why.md) gives the reason for each rule, [`checks.md`](checks.md) the gate that enforces it, [`exemplars.md`](exemplars.md) worked examples in Orbit, and [`CHANGELOG.md`](CHANGELOG.md) what changed in each version.

## Rules

### Where designs live

- **R1.** Each designed feature MUST have exactly one folder, `docs/design/<feature>/`. The slug is lowercase, hyphenated and singular, and it MUST NOT be renamed while tasks carry it (§R12); a rename retags every open task in the same change.
- **R2.** Each designed feature MUST keep its own folder under docs/design/<feature>/ and scaffold 1_overview.md, 2_design.md and 4_decisions.md from the start. The project's whole-design folder, `docs/design/0-<project>/`, MUST also keep 3_vision.md, and a feature whose direction is not yet settled SHOULD keep one; elsewhere it is optional. A vision draws the high-level picture of where the work is heading. It MUST NOT hold sections on the intended audience, non-goals, a definition of done, the smallest proof or the signals that would change course: those belong in the overview or the design. Keep these documents filled and current as the feature progresses. The only permitted top-level numbered files are those four; mechanism documents belong under specs/ and lookup material under references/. An empty 4_decisions.md is permitted until a decision entry qualifies under R10. Migrate existing 1_scope.md documents to this format, preserving their substance.
- **R3.** A feature folder MUST NOT hold a `README.md`, roadmap, changelog or tutorial, or any top-level file other than the four numbered files §R2 permits. Roadmaps live in the tracker, changelogs in git, tutorials in user docs.

### Frontmatter and stage

- **R4.** Every numbered doc MUST start with YAML frontmatter carrying `title`, `owner` (the accountable person or agent family), `created_date` and `updated_date` (both `YYYY-MM-DD`; `updated_date` changes with every content edit), `status`, `feature` (the slug), `doc_role` and a one-line `summary`. A `last_validated` field, where present, is the date the doc was last checked against the code. `status` is `Draft` until the feature lead approves the doc, then `Accepted`, and `Deprecated` when archived (§R14). It records the doc's approval and nothing else.
- **R5.** The entry doc, `1_overview.md`, MUST carry `stage`, one of:
  - `idea`: problem stated, no agreed design, nothing built;
  - `designing`: design written or under review, nothing implemented and nothing approved to build;
  - `building`: implementation landed or approved, but the design's committed scope (not its vision) is incomplete;
  - `shipped`: the committed scope is implemented and in use; what remains is vision work;
  - `parked`: deliberately on hold or superseded.

  Delivery state MUST NOT be expressed through `status`.
- **R6.** The entry doc MUST carry `next`: one line, at most about 100 characters, naming what has to happen next and the task that does it when one exists. A `shipped` feature with nothing pending uses `—`; a `parked` one says why.
- **R7.** `stage` and `next` MUST change in the same change that moves the feature: the change that approves the first implementation task, lands the last committed slice, or parks the work. Design approval alone does not move a feature to `building`.
- **R8.** Body text MUST NOT contradict `stage`. A new doc SHOULD NOT carry a prose status banner at all; an existing banner is corrected or removed when the stage changes.
- **R18.** The entry doc MUST carry `id`, a permanent design number `DS-nn`, given once in the order designs begin within the repository and never reused or changed; the folder keeps its slug, and the id stays out of the path. A repository that keeps a design of the project as a whole keeps it in `docs/design/0-<repository>/`, so it sorts first, and it is `DS-00`; feature designs count from `DS-01`. The board (§R9) adds a view of every design in `id` order. Its generator MUST reject a missing, malformed or duplicate `id`, and a project folder not named for the repository or without 3_vision.md (§R2).

### The board

- **R9.** The project MUST generate standalone `docs/design/FEATURES.md` from entry frontmatter by `stage` with `next` and owner. CI MUST check it; the generator MUST reject missing or unknown `stage`. Never hand-edit the board.

### Decisions

- **R10.** A `4_decisions.md` entry MUST be admitted through one of two doors:
  - it explains code a future reader would rightly think is wrong, and names that code (`**Code anchors:**` or `**Paths:**`, as `path::symbol` where one exists); or
  - it governs future decisions: a standing preference written so it applies to a case nobody has seen yet.

  Either way it MUST name a real alternative and carry at least one `Cost:` line. Other choices go in design prose.
- **R11.** A decision entry is addressed by its unique `##` title. Supersession MUST be a `**Superseded by:**` title link, and the superseded entry stays in place.
- **R15.** A design doc tracked in a public repository MUST NOT quote a person's chat words. Record an approval as a fact (the role or owner, the date, the decision) and keep the words in the private record (the scribe entry or the task). Naming a role rather than a person SHOULD be preferred outside the `owner` field §R4 requires. This rule binds new and changed text and does not require a scrub of existing docs.
- **R16.** Each `4_decisions.md` entry MUST carry a `**Principles:**` line naming, as `CP-n`, the canon principles (`docs/standards/principles/principles.md`) that decided it, and any principle it traded off, written `CP-a over CP-b` followed by the reason in one clause: for example `**Principles:** CP-2 over CP-4: the layout is copied into every repo.` An entry that names none was decided by default taste, and a reviewer reports it. This rule binds new and changed entries and does not require a scrub of existing docs.
- **R17.** A new prompt, brief, record, comment, report or tool output MUST state, in its task or design doc before it ships: who reads it, what each reader reads it for, and its size at steady state and after realistic repetition (for example 24 cycles of an 8-hour mandate). A design that cannot state these is not ready.

### Tasks and progress

- **R12.** Every task that implements, repairs or retires part of a designed feature MUST carry the feature slug as a tag, set when the task is filed or, at the latest, when it is promoted for work. A task that changes several features carries each slug. Whoever files or promotes the task owns the tag; an implementer does not add it after the fact.
- **R13.** Live progress (open, in-flight, blocked and done counts) MUST be read from the tracker by the feature tag, never copied into design docs. Docs cite task ids as plain text with a verb phrase saying what the task did, and each numbered doc ends with a **Task References** list of the ids it cites.

### Retirement

- **R14.** A feature that is gone for good MUST either be deleted with its inbound links fixed, or archived: `status: Deprecated`, a one-line pointer to the replacement or reason at the top of the entry doc, and the folder moved to `docs/design/_archived/<feature>/`. A feature only on hold stays in place as `stage: parked`.

## Applies to

- `universal`: R1 to R17. Any project that keeps design docs, of any size or language, and any author or operator, human or agent.
- R12 and R13 bind on whoever files and promotes tasks: in constellation repos that is the orchestrator or operator, not the implementing worker.

## Deviations

An adopting repo that departs from a rule records a decision in its own design docs, citing `STD-06@<version> §Rn` and the reason, for example `STD-06@1 §R2`. It never edits its vendored copy of this standard.

Some deviations are expected, and the decision still needs to be recorded:
- A small repo with only a handful of features may render the board into its README instead of a separate index, under `STD-06@1 §R9`, as long as CI still checks it.
- A repo that cannot migrate its existing `1_scope.md` docs at once records the deviation, citing `STD-06@5 §R2`, in each such doc until it migrates them.

Known deviations in the exemplar itself, so adopters do not copy them:
- At the time of v1, several Orbit entry docs still carry prose `Status:` banners written before `stage` existed, and some contradict it (against R8).
- `docs/design/executors/` and `docs/design/project-learnings/` have no `1_` entry doc; the generator falls back to `4_decisions.md` (against R2).
- `docs/design/plugins/1_scope.md` has no `owner`, `status`, `feature` or `doc_role` (against R4), and every `1_scope.md` in Orbit, Formation, orbit-graph and rust-cli-template awaits migration under v5 (against R2).
- Orbit's `docs/design/CONVENTIONS.md` §11 calls its conventions recommendations; adoption makes them binding where this standard states them.
- Feature tags on Orbit tasks are used by some features and not others (against R12).
