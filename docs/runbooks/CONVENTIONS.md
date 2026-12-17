---
type: runbook
summary: How to write, name, check and index an Orbit runbook, so a person can follow it while something is broken.
reader: "a contributor or agent who writes or edits a runbook"
question: "how do I write a runbook that a person can use while something is broken?"
tags: [docs, operations, runbooks]
paths: ["docs/runbooks/**"]
related_features: []
related_artifacts: []
last_validated: 2026-11-19
created_date: 2026-07-16
---

# Runbook Conventions

A runbook is a command-first procedure for a reader who arrives with a goal or a symptom, and these rules say how to write one. Each page opens with at most two sentences, then its first command.

The page rules follow STD-09 v7, R31 to R42. Orbit does not vendor that standard yet, so these rules are the working copy.

**On this page**

- [Decide whether it needs a runbook](#decide-whether-it-needs-a-runbook)
- [Name the file and write the frontmatter](#name-the-file-and-write-the-frontmatter)
- [Write the page](#write-the-page)
- [Write the procedure](#write-the-procedure)
- [Keep commands safe](#keep-commands-safe)
- [Keep links working](#keep-links-working)
- [Keep a runbook current](#keep-a-runbook-current)
- [List the runbook](#list-the-runbook)

## Decide whether it needs a runbook

Create or extend a runbook when the reader needs to do one of these:

- perform a repeatable operational task;
- diagnose a recognizable failure mode;
- recover state safely;
- verify that a runtime surface is healthy; or
- build, validate, or release Orbit.

Other material has its own home:

- Reference material goes in the [configuration reference](../config/README.md).
- Implementation rationale goes under [`docs/design/`](../design/).
- Reusable code shapes go under [`docs/design-patterns/`](../design-patterns/).
- Host inventories, credentials, ports, unit enablement and machine-specific sync topology belong in a private operations knowledge base.

## Name the file and write the frontmatter

- Use one operator goal, or one tightly coupled failure mode, per file.
- Name each file `RB-<nn>-<slug>.md`, as STD-09@5 §R28 requires. `nn` is the next free two-digit number and `slug` is lowercase kebab-case.
- Never reuse a number, even after a runbook is removed.
- Set the frontmatter `id` to the filename stem, for example `RB-25-example-procedure`.
- `CONVENTIONS.md` is the authoring guide, not a runbook.
- `README.md` lists every runbook by subject. See [List the runbook](#list-the-runbook).

Runbooks keep a YAML header as ordinary Markdown metadata. `type`, `summary`, `reader` and `question` are required, and `id` matches the filename stem. The other keys are optional.

```yaml
---
id: RB-25-example-procedure
type: runbook
summary: One-line retrieval hook naming the operator goal or symptom.
reader: "an operator whose queue has stopped"
question: "why did it stop, and how do I restart it?"
tags: [operations, recovery]
paths: ["crates/orbit-store/**"]
related_features: [orbit-core]
related_artifacts: ["<task-id>"]
last_validated: 2026-01-31
---
```

| Key | What it holds |
|---|---|
| `reader` | Who the page is for, in quotes. |
| `question` | The one question the page answers, in quotes. |
| `summary` | A one-line hook. Fix it when the page no longer matches it. |
| `paths` | Source areas the procedure genuinely applies to. |
| `related_artifacts` | The tasks, retained ADR references or frictions that establish the behavior. Never invent IDs for documentation-only edits. |
| `last_validated` | The date the commands were last really re-run. See [Keep a runbook current](#keep-a-runbook-current). |

A reference page has the same keys, with a question such as "what can I set, and what does each key do?".

## Write the page

These rules apply to every page, including a runbook.

### Open with the answer

- The first sentence after the title answers the page's question.
- A runbook opens with at most two sentences: what it fixes or does, and how to tell it is the right one.
- The first command follows at once.
- On a page over 1,200 words, a contents list follows the first command. It links every `##` section.

### Keep each piece short

- A paragraph is at most 80 words, a list item 60 and a table cell 40.
- Count the words a reader sees, not code blocks or link addresses.
- Aim for sentences of about 14 words.
- A page has no length limit. Split text that is over a limit, or move it under its own heading. Never squeeze it into fewer words or drop a fact.

### Give each page one reader and one question

- If a page answers several questions, split it. The old file keeps its name and its main question, links the new pages, and keeps every old anchor.
- Each old anchor leads on to the text's new home.
- If a page is mostly internals, move them to a reference page, or link the design record that already says them.
- The docs script does not check this. Read the page and check.

### Order and shape the content

- Put what most readers came for first. Rare cases, exceptions and background come after, each under a heading that names it.
- Three or more cases that share a form go in a table, one case to a row. A case that does not fit a cell gets its own heading.
- Explain or link each Orbit term where it first appears.
- A heading names what the reader wants to do or know.

## Write the procedure

Use only the sections the procedure needs. Normally they come in this order, after the opening and its first command:

1. **Safety**: required state, backups, service-stop requirements and destructive effects.
2. **Diagnose**: commands that establish the actual state before you change anything.
3. **Procedure**: ordered, copyable steps, with placeholders explained before use.
4. **Verification**: the observable success condition and the expected exit status or output.
5. **Rollback or escalation**: how to return to the prior state, or what evidence to gather when the procedure fails.
6. **Related references**: links to configuration, design or adjacent runbooks.

Do not add empty boilerplate sections. A read-only inspection runbook may need only an inspection sequence and notes on how to read the result.

- Split a long step into numbered steps, one action each.
- Keep a warning immediately before the step it protects. Never drop or soften one to meet a word limit. Split it into two sentences or a list.
- Carry commands, flags, their order and every warning over exactly when you rewrite a runbook. If the code shows one is wrong, fix it and list the fix in the task's execution summary with the file and line.

## Keep commands safe

- Prefer commands that can be copied as written. Mark placeholders with angle brackets and define them nearby.
- Establish the exact binary, config path, workspace, branch and relevant environment overrides before you diagnose unexpected behavior.
- Put a warning immediately before a destructive or irreversible command. Name what it will delete, overwrite, restart or make unavailable.
- For SQLite in WAL mode, never recommend copying only the live main database file. Stop writers, or use a consistent snapshot mechanism.
- Show expected output only when it helps the operator tell success from a dangerous partial result. Label excerpts as examples, not as byte-for-byte promises.
- Prefer public CLI surfaces over direct database edits. When recovery needs `sqlite3`, explain why and require a backup first.
- Never embed secrets, machine-specific credentials or private hostnames.

## Keep links working

Agents and unattended jobs follow runbooks too. Before you rename a heading or move a runbook, search for incoming links:

- the shipped skills in `plugin/skills/` and `crates/orbit-core/assets/skills/`;
- activities and auto-tasks;
- scripts and printed text;
- `docs/`, the root Markdown files, `website/`, `crates/`, `desktop/` and `.github/`.

Search for both the path and the anchor. When you rename a heading that anything links to, put `<a id="old-anchor"></a>` above the new one. Prefer a stable index or short redirect to silently breaking an established path.

When you split a large document, preserve operational detail, repair relative links and replace section-number references with direct file links.

## Keep a runbook current

- Update the runbook in the same change as any behavior that makes a command, path, state transition or expected output stale.
- Move `last_validated` only when you really re-ran the commands. Reading the code is not enough.
- Run the repository's documentation checks after substantial edits.

## List the runbook

Three files describe the runbooks, and each has one job.

| File | What it holds |
|---|---|
| `README.md` | One line per runbook saying what the reader finds there, grouped by subject, never by kind of page. You maintain it by hand. |
| [`../INDEX.md`](../INDEX.md#runbooks) | The generated catalogue. Never edit it by hand. |
| `CONVENTIONS.md` | These rules. |

When you add a runbook, add its one line to `README.md` under the subject it belongs to. A subject can be upgrades, drains or backups, for example.

`README.md` has no `id` and is not a runbook. The generator accepts it as the one file in this folder that is not named `RB-<nn>-<slug>.md`, and leaves it out of the runbook tables.

### Regenerate the catalogue

Give each runbook a precise H1 and a one-line `summary`, then run this from the repository root:

```sh
scripts/docs/generate-doc-indexes.sh
```

Run it with `--check` to verify that the top-level doc index is current.

### Pick the audience group

The generator's `runbook_group` function maps filenames to exactly one audience group:

- **Operate Orbit** is the default. It covers runbooks about installed Orbit, including onboarding, health checks, state recovery and runtime administration.
- **Develop and release** holds these conventions and the explicitly mapped runbooks: build budget, compiler cache, CodeQL, perf timing protocol, website validation, web memory soak, full QA sweep and release.

To add a contributor or release procedure, add its filename to the generator's **Develop and release** case. Other new runbooks appear under **Operate Orbit** automatically. The grouping lives in that map, not in a frontmatter field.

### Other pages the index finds

The same index discovers top-level Markdown guides, except `INDEX.md`, all Markdown design patterns, and QA Markdown records, including their `README.md`. It uses their H1 and frontmatter `summary`. It falls back to the filename and first body paragraph when it must. Add documentation in those places and regenerate the index. No guide list needs manual maintenance.
