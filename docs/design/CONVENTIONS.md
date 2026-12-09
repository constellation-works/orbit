---
title: Design Doc Conventions
owner: daniel
updated_date: 2026-12-09
last_validated: 2026-11-28
status: Accepted
---

# Design Doc Conventions

Conventions that feature leads follow when writing and maintaining design docs under `docs/design/<feature>/`. The goal is a set of feature folders that read as one coherent documentation system regardless of which agent authored them. The scaffold and `stage` rules are required by [STD-06@5](../standards/STD-06-design-docs-and-feature-tracking/STD-06.md); §11 says which of them the generator enforces and which are review-only.

This doc is itself the source of truth for the conventions. When a convention changes, update this doc and then update existing feature folders to match — do not silently diverge.

---

## 1. Folder Layout (per feature)

Every feature folder carries the [STD-06@5](../standards/STD-06-design-docs-and-feature-tracking/STD-06.md) §R2 scaffold: an overview, a design and a decisions doc from the start, with an optional vision doc.

```
docs/design/<feature>/
├── 1_overview.md       required — what and why; the entry doc that carries `stage` and `next`
├── 2_design.md         required — current mechanisms and contracts
├── 3_vision.md         optional — forward-looking
├── 4_decisions.md      required — titled decisions; may hold no entry until one clears the admission test (§4a)
├── specs/              optional folder
│   └── <mechanism>.md  one mechanism per file
└── references/         optional folder
    └── glossary.md     lookup-style docs
```

The four numbered files are the only top-level files. Keep each one filled and current as the feature moves; a small feature keeps them short rather than leaving one out.

- Folder name: lowercase, hyphenated, singular (`host-registry`, `task-artifacts`).
- No `README.md`, `roadmap.md`, `changelog.md`, `tutorial.md` at this level.
- No top-level files outside the numbered files.

**Starting a new feature?** Copy the scaffold, then fill the placeholders:

```sh
cp -r docs/design/_templates/full docs/design/<feature>
mv docs/design/<feature>/specs/_mechanism.md docs/design/<feature>/specs/<mechanism>.md
```

Delete `3_vision.md`, `specs/` or `references/` when the feature has no use for them.

### The project design

[`docs/design/0-orbit/`](./0-orbit/1_overview.md) is the design for Orbit as a whole. The `0-` prefix sorts it first, and its entry doc carries `id: DS-00`. It follows the same scaffold with four differences:

- It links to the doc that owns a fact and restates none: stances are in `docs/principles/`, the code map in `docs/architecture/`, mechanisms in the feature designs.
- `3_vision.md` is required. It gives the high-level picture Orbit is striving towards, then open questions and references. It does not say how, for whom or by what measure; those belong in the overview and the design. It has no Prior Work or What May Be Distinctive section.
- It holds the lessons: one file each under `references/lessons/`, summarized in `2_design.md`.
- Its `1_overview.md` maps every feature folder once. A change that adds, archives or renames a feature folder updates that map in the same pull request.

Feature designs are to carry ids `DS-01` onward in the order they began. Those ids are not assigned yet.

The [`_templates/`](./_templates/) files carry the required frontmatter and section skeletons. They are the canonical copy source — the sections below describe only the *rules*, and point at the template they instantiate instead of repeating the boilerplate.

---

## 2. Required Frontmatter (all numbered docs)

Every numbered design doc starts with the YAML frontmatter carried by the [`_templates/`](./_templates/) `N_*.md` files — copy it and fill the placeholders. The fields:

- `title` mirrors the H1 verbatim.
- `owner` is the accountable agent family, not a committer list or full model string.
- `created_date` is the document's creation date in `YYYY-MM-DD` form; use its first introducing commit date when known.
- `updated_date` is the date of the last meaningful content change in `YYYY-MM-DD` form. Trivial reformat commits should not reset it.
- `status` is `Draft` until the doc is approved by the feature lead, then `Accepted`. It moves back to `Draft` if a structural rewrite is in flight.
- `stage` (entry doc only: `1_overview.md`) is how far the feature is built, separate from the doc's `status`. One of:
  - `idea`: problem stated, no agreed design, nothing built.
  - `designing`: design written or under review; nothing implemented and nothing approved to build.
  - `building`: implementation landed or approved, but the design's committed scope (not its vision) is incomplete.
  - `shipped`: committed scope implemented and in use; what remains is vision or someday work.
  - `parked`: deliberately on hold or superseded; say why in `next`.

  The feature lead sets it when the feature moves, in the same change that moves it. Design approval alone does not move a feature to `building`; approved implementation tasks do.
- `next` (entry doc only) is one line, at most about 100 characters, naming what has to happen next and the task that does it when one exists. A `shipped` feature with nothing pending uses `—`.
- `feature` is the folder slug (e.g. `host-registry`, `task-artifacts`). It is descriptive metadata; the current generated index groups design rows by directory path.
- `doc_role` is one of `overview`, `design`, `vision`, `decisions` — corresponds 1:1 with the filename (`1_overview.md`, `2_design.md`, `3_vision.md`, `4_decisions.md`).

`paths` and the `related_*` fields are optional; add them only when they help.

The generated feature board in [`docs/design/FEATURES.md`](./FEATURES.md) reads `title`, `owner`, `stage` and `next` from each Git-visible active feature's `1_overview.md` and groups features by `stage`; archived folders keep the entry doc they were archived with. `scripts/docs/generate-doc-indexes.sh` derives a missing title from the document and defaults a missing owner. It fails when a Git-visible active feature folder has no `1_overview.md`, or when a `1_overview.md` that Git sees has a `stage` that is missing or unknown (§11 lists the checks and the Git-visibility rule that scopes them); it does not otherwise validate a design-frontmatter schema. Run `make docs-index` and `scripts/docs/generate-doc-indexes.sh --check` after changing board inputs. The other fields are descriptive metadata that the board does not query. When using `related_artifacts`, follow the reference forms below as a writing convention, not an enforced schema. Decisions are addressed by their titles and links, not artifact IDs, so they do not need artifact references.

---

## 3. Required Sections per Numbered Doc

| File | Required sections (in order) |
|------|------------------------------|
| **1_overview.md** | Elevator paragraph · §1 Motivation · §2 Core Concepts · §3 At a Glance (table: concern → file → task) · Task References |
| **2_design.md** | Scope paragraph · mechanism sections (variable count, numbered) · §N Concerns & Honest Limitations (mandatory last section) · Task References |
| **3_vision.md** | Scope paragraph · §1 Open Questions (numbered) · §2 Prior Work (subsections by category) · §3 What May Be Distinctive · §4 References (Orbit-internal + External) · Task References |
| **4_decisions.md** | Scope explainer · titled entries, each with Recorded provenance · Context · Decision · Consequences (incl. `Cost:`) |

Every numbered doc ends with a **Task References** section listing only the task IDs cited in that doc, plus the line:

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---

## 4. Decisions

**`4_decisions.md` keeps the reasoning.** A decision is a titled section in its feature's `4_decisions.md`, reviewed in the same change as the code it describes. Orbit tasks carry identity, lifecycle, ownership, and delivery provenance; the decision section carries only the reasoning that should outlive the task.

### 4a. What earns a decision entry

A decision entry is admitted through exactly one of two doors. Most implementation choices go through neither.

**Door 1 — it explains surprising code.** A future reader will hit a specific site, think *this looks wrong*, and be right to think so until they know the decision. The test is concrete: name the file, ideally the function.

**Door 2 — it governs future decisions.** A standing preference or constraint that decides tradeoffs the project has not yet encountered — "prefer coverage over precision when the two conflict," "fail closed rather than degrade silently." These cannot be anchored to a site because they apply everywhere, and they are load-bearing precisely because they are invoked repeatedly across unrelated work.

Door 2 has one discipline, and the convention collapses without it: **the entry must be applicable to a case nobody has seen yet.** Write it as a rule a reader could apply to tomorrow's decision. A retrospective account of a choice already made — "we chose a native primitive over a flat markdown directory" — reads like Door 2 and is not: it settles one past question and governs nothing. That belongs in `2_design.md` prose.

Whichever door, the entry must still name a **real alternative** (a different choice was on the table and would have produced a materially different design) and a **non-trivial cost** (something a reader could not infer from the decision itself). No cost line means the decision wasn't real.

Everything else — organizational choices, crate boundaries, the obvious next instance of an existing pattern — is design prose. Put it in `2_design.md`, or cite the task on the existing decision's `Recorded` line.

### 4b. Why IDs and lifecycle records were retired

Measured over the 210 accepted-and-superseded records the store held: 39% were cited from code, 55% only from other design docs, and 24% from nowhere at all. The split was qualitatively clean — code-cited entries described runtime behaviour contracts; doc-only entries described how the tree was arranged. Against that, the store cost ten CLI subcommands, an MCP write surface whose supersede path silently half-worked, a `proposed/` partition that the workspace-init gitignore template hid inside run worktrees — requiring a host-side staging handoff just to ship a draft — a dashboard API, a search index redundant with the docs corpus, and a dormant hub-global sequence allocator. Two systems of record for one decision, and the expensive one was not the one being read.

Migration was mechanical rather than a rescue: the tracked bodies moved verbatim into their feature's `4_decisions.md` before the duplicate store and tool surface were retired by [ORB-10726]. Orbit tasks already supply allocation-safe IDs, lifecycle state, ownership, and review handoff, so assigning a second identity to the reasoning added no durable capability.

Dropping decision IDs keeps every title and narrative while removing the remaining allocation and cross-link bureaucracy. Door 2 was added after the first draft of this rule made code-citation the sole test, which would have discarded the project's standing preferences along with the noise.

### 4c. Format and links

Copy the entry skeleton from [`_templates/full/4_decisions.md`](./_templates/full/4_decisions.md). Each entry is a unique `## <title>` heading followed by **Recorded**, **Context**, **Decision**, and **Consequences**, the last carrying at least one `Cost:` line.

- **Titles are the address.** Make the title specific and unique within the file. Link directly to its generated Markdown anchor: `[Decision title](./4_decisions.md#decision-title)`.
- **Cross-repository references use prose.** Name the repository and decision title; a relative anchor cannot cross repository boundaries honestly.
- **Door 1 entries carry `**Code anchors:**` or `**Paths:**`.** Prefer `path::symbol` when a stable symbol exists. The code site may link back to the decisions file in ordinary prose, but it does not carry a second decision identifier.
- **Door 2 entries state their reach in the Decision prose.** Do not add lifecycle or scope metadata solely to classify the entry.
- **Supersession is a title link:** `**Superseded by:** [New title](#new-title)`. The old entry and body stay in place so the reason the earlier architecture existed is not rewritten after the fact.
- **Provenance is task-backed.** `**Recorded:** <date> · [ORB-NNNNN]` preserves when and why the reasoning entered the project. It is historical context, not a second lifecycle.

### 4d. Tasks carry the tracking job

An executing agent adds or updates a decision entry only when the task and the admission test above require it. The task remains the searchable allocation key and lifecycle record. If a choice does not clear the admission test, capture it in the design prose or execution summary instead of creating a durable decision section.

### 4e. Rollup decisions

When a cluster of entries all instantiate the same underlying decision (e.g. "added language X to the tree-sitter extractor set"), fold the cluster into a single rollup entry:

- Expand the parent body with a per-instance table, or add a newly titled rollup that lists the cluster.
- Each folded entry keeps its heading and gets a title-based `**Superseded by:**` link.
- The rollup must preserve every Cost line from the folded entries that doesn't duplicate a cost already named.
- Compaction is normal maintenance, not emergency cleanup. Fold when the third instance lands, not the tenth.

---

## 5. Glossary Format

Copy [`_templates/full/references/glossary.md`](./_templates/full/references/glossary.md): an intro paragraph (scope and deliberate exclusions) followed by an alphabetized `Term | Meaning` table.

Rules:

- Alphabetized.
- Orbit-specific vocabulary only. Standard industry terms (hunk, blob, content-addressed, TTL) are excluded by default unless the feature gives them a specific meaning.
- Every entry references the doc where the term is used, so definitions don't drift from implementation.

---

## 6. Spec Format (`specs/<mechanism>.md`)

Copy [`_templates/full/specs/_mechanism.md`](./_templates/full/specs/_mechanism.md): a one-paragraph contract statement, a **Why This Exists** section, mechanism-specific sections, and an optional **Agent Signature**.

A spec is **prescriptive**. It names invariants ("writes do not fall back"), failure modes ("detached HEAD errors"), and migration paths. It is *not* a design-rationale doc — rationale lives in feature `4_decisions.md` entries.

---

## 7. Status Lifecycle (per doc)

`status` records only the doc's approval, as [STD-06@5](../standards/STD-06-design-docs-and-feature-tracking/STD-06.md) §R4 requires. Delivery is not a status: whether the feature is built is the entry doc's `stage` (§2). A shipped feature's docs therefore stay `Accepted`; `stage: shipped` in `1_overview.md` records the delivery. A doc that still reads `status: Implemented` predates this rule; set it to `Accepted` when the doc is next edited.

- **Draft** — pre-first-review. Owner is still shaping it.
- **Accepted** — reviewed, approved, load-bearing. It stays `Accepted` after the feature ships. A feature on hold keeps it too and sets `stage: parked` (STD-06 §R14).
- **Deprecated** — superseded or retired. The doc is kept for history, is not authoritative, and lives under [`_archived/`](./_archived/README.md).

A feature that is gone for good (nothing worth keeping as reference) may still be deleted outright in the retiring change, with inbound links fixed; git history preserves the old docs. Live docs that must mention a deleted feature name the decision and its task ID in plain text instead of linking to the deleted folder.

### Archiving a design

1. Set `status: Deprecated` in the entry doc's frontmatter (and bump its `updated_date`).
2. Add a one-line pointer near the top of the entry doc: the replacement design, or the reason it is parked or retired.
3. Move the folder into `docs/design/_archived/<feature>/` with `git mv` and fix inbound links (the move adds one `../` to every relative link out of the folder).

[`_archived/README.md`](./_archived/README.md) says what belongs there. The generated board in [`docs/design/FEATURES.md`](./FEATURES.md) lists archived designs under their own heading.

---

## 8. Cross-link Conventions

- Relative paths only, always with `./` or `../` prefix: `[foo](./foo.md)`, `[bar](../other/bar.md)`.
- Never link a task ID — `[ORB-00042]` stays as plain bracketed text. It's searchable via `git log --grep=` regardless of where tasks are stored.
- Section references use full paths: `[2_design.md §6.3]`, not a bare `§6.3` from a sibling doc.

---

## 9. Task ID Citation Format

- Inline: plain bracketed text `[ORB-00042]`.
- In decisions: on the `Recorded` line after the date.
- Never cite a task without naming what that task did — `([ORB-00042])` alone is opaque; always give a verb phrase.

---

## 10. What NOT to Create

| Anti-pattern | Why |
|--------------|-----|
| `README.md` at the feature folder | Duplicates `1_overview.md` |
| `roadmap.md` | Belongs in Orbit task system |
| `changelog.md` | Covered by git history + task IDs |
| `tutorial.md` | Belongs at top-level project README |
| Task-artifact mirrors in `references/` | Decision entries or design prose should absorb the "why"; rot risk otherwise |
| Top-level doc outside the numbered files | If it's important, it belongs inside one of them |

---

## 11. Enforcement

Two kinds of rule apply. The generator gate is mechanical. Everything else is review-only: reviewers check it against this doc and [STD-06@5](../standards/STD-06-design-docs-and-feature-tracking/STD-06.md) when a change touches it.

**Generator gate.** `make ci-guards` runs `scripts/docs/generate-doc-indexes.sh --check`, and `make docs-index` regenerates the same output. Git visibility scopes the gate. Git sees a file when it is tracked, or untracked and not Git-ignored, and sees a folder when at least one file in it is. The generator fails when:

- a folder directly under `docs/design/`, other than `_templates/` and `_archived/`, that Git sees has no `1_overview.md` (STD-06 §R2). This is the discovery rule. A folder Git does not see is local-only and exempt: every file in it is Git-ignored, or it holds no file. The generator skips it, so it needs no overview and never reaches the board. A Git-visible folder whose `1_overview.md` is Git-ignored but present passes this check, and the stage check below skips it.
- a `1_overview.md` that Git sees (tracked, or untracked and not ignored) has a `stage` that is missing or not one of `idea`, `designing`, `building`, `shipped` or `parked` (STD-06 §R5). This overview stage check is separate from the discovery rule above. It runs only on overviews Git sees, so Git-ignored overviews skip it.
- an `_archived/` folder has no top-level Markdown file.
- `docs/design/FEATURES.md` or `docs/INDEX.md` is stale against what the generator renders (STD-06 §R9).
- `git ls-files` fails under `docs/`, so Git's view of the docs tree is unknown. The generator then exits before it renders or writes either file, in write mode and in `--check` mode alike.

The generator checks nothing else about feature folders. A missing `next` or `owner` renders as `—` on the board, and a missing `2_design.md` or `4_decisions.md` is not reported.

**Review-only rules.** No gate checks these. Reviewers check them when a change touches them:

- the rest of the scaffold: `2_design.md` and `4_decisions.md` in every feature folder, no top-level file beyond the four numbered files, and no `README.md`, roadmap, changelog or tutorial (§1; STD-06 §R2, §R3);
- frontmatter fields and their values (§2; STD-06 §R4), and `next` (§2; STD-06 §R6);
- `stage` and `next` changing in the same change that moves the feature, and body text that does not contradict `stage` (§2; STD-06 §R7, §R8);
- decision entries admitted through exactly one door, with a `Cost:` line and title links that resolve (§4; STD-06 §R10, §R11);
- the feature tag on each task (STD-06 §R12), and a Task References list in each numbered doc (§3; STD-06 §R13);
- archiving (§7; STD-06 §R14).

**Lints not yet built.** Five checks would make some review-only rules mechanical. None exists today. Each would be optional and never blocking:

1. Lint: every numbered doc has required frontmatter + Task References section.
2. Lint: every decision has a Cost line.
3. Lint: every decision is admitted through exactly one door and carries concrete code/path anchors when it uses Door 1.
4. Lint: every path in a `Code anchors` or `Paths` line exists.
5. Lint: every title-based decision link resolves, including supersession links.

Check 4 also gives a maintenance signal worth acting on: a Door 1 entry whose paths no longer exist has stopped explaining live code and is a demotion candidate.

Until those exist, cross-review and author judgment are the quality mechanism. When one agent reviews the other's docs, the reviewer treats this doc as a checklist and gives feedback on deviations; the author decides whether the deviation is justified for that folder. A justified departure from an STD-06 rule is recorded as a decision in the feature's design docs, citing `STD-06@5 §Rn`.

---

## 12. Ownership

The `Lead` value mirrors each feature folder's frontmatter `owner:` field and
uses the canonical agent family (`codex`, `claude`, `gemini`, or `grok`).
Retired features are removed from this table along with their folder.

| Feature | Folder | Lead |
|---------|--------|------|
| Activity / Job | [docs/design/activity-job/](./activity-job/) | codex |
| Application Approvals (archived) | [docs/design/_archived/application-approvals/](./_archived/application-approvals/) | claude |
| Agent Families | [docs/design/agent-families/](./agent-families/) | grok |
| Agent Scorecards | [docs/design/agent-scorecards/](./agent-scorecards/) | claude |
| Auditability | [docs/design/auditability/](./auditability/) | codex |
| Auto-concurrency | [docs/design/auto-concurrency/](./auto-concurrency/) | claude |
| Auto-tasks | [docs/design/auto-tasks/](./auto-tasks/) | claude |
| Automation Triggers | [docs/design/automation-triggers/](./automation-triggers/) | codex |
| Cloud Dispatch | [docs/design/cloud-dispatch/](./cloud-dispatch/) | claude |
| Crew Credentials | [docs/design/crew-credentials/](./crew-credentials/) | claude |
| Distributed Drain | [docs/design/distributed-drain/](./distributed-drain/) | claude |
| Experiments | [docs/design/experiments/](./experiments/) | claude |
| Eval Harness | [docs/design/eval-harness/](./eval-harness/) | claude |
| Executors | [docs/design/executors/](./executors/) | claude |
| Federated MCP | [docs/design/federated-mcp/](./federated-mcp/) | grok |
| Fleet Notices | [docs/design/fleet-notices/](./fleet-notices/) | claude |
| Hidden Acceptance (archived) | [docs/design/_archived/hidden-acceptance/](./_archived/hidden-acceptance/) | claude |
| Host Registry | [docs/design/host-registry/](./host-registry/) | codex |
| MCP Bridge | [docs/design/mcp-bridge/](./mcp-bridge/) | codex |
| MCP Session Context | [docs/design/mcp-session-context/](./mcp-session-context/) | codex |
| Operations as Data | [docs/design/operations-as-data/](./operations-as-data/) | claude |
| Orbit Core | [docs/design/orbit-core/](./orbit-core/) | codex |
| Orbit Search | [docs/design/orbit-search/](./orbit-search/) | codex |
| Path Leases | [docs/design/path-leases/](./path-leases/) | claude |
| Policy & Sandboxing | [docs/design/policy-sandbox/](./policy-sandbox/) | claude |
| Process Inventory | [docs/design/process-inventory/](./process-inventory/) | claude |
| Process Supervision | [docs/design/process-supervision/](./process-supervision/) | claude |
| Project Learnings (archived) | [docs/design/_archived/project-learnings/](./_archived/project-learnings/) | claude |
| Remote Access | [docs/design/remote-access/](./remote-access/) | codex |
| Resident Orchestrator | [docs/design/resident-orchestrator/](./resident-orchestrator/) | claude |
| Review Gate | [docs/design/review-gate/](./review-gate/) | codex |
| Routines | [docs/design/routines/](./routines/) | claude |
| Signal Acknowledgement | [docs/design/signal-acknowledgement/](./signal-acknowledgement/) | claude |
| State Compatibility | [docs/design/state-compatibility/](./state-compatibility/) | claude |
| Symbol Risk Index | [docs/design/symbol-risk-index/](./symbol-risk-index/) | claude |
| Task Artifacts | [docs/design/task-artifacts/](./task-artifacts/) | codex |
| Task Migration | [docs/design/task-migration/](./task-migration/) | claude |
| Task Publication | [docs/design/task-publication/](./task-publication/) | codex |
| Terminal Interface | [docs/design/terminal-interface/](./terminal-interface/) | claude |
| Usage Pressure | [docs/design/usage-pressure/](./usage-pressure/) | claude |
| User Interface | [docs/design/user-interface/](./user-interface/) | gemini |
| Backlog Forecast | [docs/design/backlog-forecast/](./backlog-forecast/) | claude |
| Condition Triggers | [docs/design/condition-triggers/](./condition-triggers/) | claude |
| Context Index | [docs/design/context-index/](./context-index/) | claude |
| Conflict Budget | [docs/design/conflict-budget/](./conflict-budget/) | claude |
| Distributions | [docs/design/distributions/](./distributions/) | claude |
| Granted Tools | [docs/design/granted-tools/](./granted-tools/) | claude |
| Human Decision Channel | [docs/design/human-decision-channel/](./human-decision-channel/) | claude |
| Mid-Run Steering | [docs/design/mid-run-steering/](./mid-run-steering/) | codex |
| Operator Attention | [docs/design/operator-attention/](./operator-attention/) | claude |
| Owner Failover | [docs/design/owner-failover/](./owner-failover/) | claude |
| Plugins | [docs/design/plugins/](./plugins/) | claude |
| Scheduled Tasks | [docs/design/scheduled-tasks/](./scheduled-tasks/) | claude |
| Script Steps | [docs/design/script-steps/](./script-steps/) | claude |
| Task Risk | [docs/design/task-risk/](./task-risk/) | codex |
| Standing Residents | [docs/design/standing-residents/](./standing-residents/) | claude |
| Resident Consensus | [docs/design/resident-consensus/](./resident-consensus/) | claude |
| Operator Command Form | [docs/design/operator-command-form/](./operator-command-form/) | gemini |

Ownership means: the lead is accountable for keeping the folder's docs in sync with implementation, for recording task provenance when decisions change, and for responding to cross-review comments. Ownership does not preclude other agents from editing — it names who's on the hook when things drift.
