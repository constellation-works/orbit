---
type: context
summary: "Task tags that change delivery, review and the task pilot: light delivery, review-skip tags, per-tag instructions, pilot notes and the no-drain hold."
reader: "an operator or maintainer who tunes how Orbit delivers, reviews and pilots tagged tasks"
question: "what can I set, and what does each key do?"
created_date: 2026-11-27
---

# Workflow tags

This page lists the task tags that change how Orbit delivers, reviews or pilots a task, and the `[workflow]` settings behind them. It is for an operator who wants a tag to do something specific.

A tag is a label on a task. Most tags only label. The ones below also change what Orbit does.

**On this page**

- [Which tag do I want?](#which-tag-do-i-want)
- [Skip review or validation for a docs-only task](#skip-review-or-validation-for-a-docs-only-task)
- [Skip review for a tag you define](#skip-review-for-a-tag-you-define)
- [Give tagged tasks extra instructions](#give-tagged-tasks-extra-instructions)
- [Give the task pilot a note](#give-the-task-pilot-a-note)
- [Hold proposals for a person](#hold-proposals-for-a-person)
- [Keep a task out of drains](#keep-a-task-out-of-drains)

## Which tag do I want?

| I want to | Use | Section |
|---|---|---|
| Land a docs or CI change on the hosted checks alone | `skip-review` and `skip-validation` | [Skip review or validation](#skip-review-or-validation-for-a-docs-only-task) |
| Skip review for low-risk work outside docs | A tag you map in `[workflow.review_skip_tags]` | [Skip review for a tag you define](#skip-review-for-a-tag-you-define) |
| Give agents extra text for one kind of task | `[workflow.tag_instructions.<tag>]` | [Extra instructions](#give-tagged-tasks-extra-instructions) |
| Make the task pilot weigh something on every task | `[workflow.pilot_notes.<label>]` | [Pilot notes](#give-the-task-pilot-a-note) |
| Stop drains picking up a task I am working on | `no-drain` | [Keep a task out of drains](#keep-a-task-out-of-drains) |
| Have a person approve every proposal of one kind | A tag you list in `workflow.approval_hold_tags` | [Hold proposals for a person](#hold-proposals-for-a-person) |
| Make a change get a passing review before it lands | `security-state-review` | [Require review](#require-review-with-security-state-review) |

<a id="light-delivery-skip-review-and-skip-validation"></a>

## Skip review or validation for a docs-only task

Two task tags let a documentation or CI change land on the hosted pull-request checks alone.

- `skip-review` skips agent review of the change.
- `skip-validation` skips local validation by the implementer and by Orbit.

Tag a task with both to skip review and every local check. Neither tag skips hosted CI. This is called light delivery. A candidate is the set of changes a run proposes to land.

```toml
[workflow]
light_delivery_paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]
```

That is the default list. A tag applies only while every path the candidate changes matches it. Anything else gets normal review and validation.

### Who can set the tags

Only filing a task, or an operator update, can add either tag. An agent's update is refused when it adds one, including the implementer's own update during its run. So is an update from a caller that Orbit cannot identify as the operator, such as a script without `ORBIT_OPERATOR=1` or a dashboard without an operator session. These tags do not by themselves restrict removal. If either is also listed in `workflow.approval_hold_tags`, that setting still prevents a non-operator from removing it while the task is proposed; see [Hold proposals for a person](#hold-proposals-for-a-person).

Orbit treats each of these as that agent, even when the server process has no agent environment:

- A session crew, set by `ORBIT_AGENT_*` or the MCP `--orchestrator` crew.
- The CLI `--model` flag.
- A `model` key on a tool call that updates a task. MCP tool schemas do not advertise `model`.

### What each tag skips

| Tag | What it skips |
|---|---|
| `skip-review` | Before-PR review (`review.timing = before_pr`), before-landing review (`review.timing = before_landing`, `review.before_landing_hosts`), and after-landing delivery-code-review sampling. A task that requires `security-state-review` is still reviewed |
| `skip-validation` | All local validation. The implementer runs no `AGENTS.md` gates and no required or final validation commands |

With `skip-validation`:

- The implementer's task context carries no `final_validation_commands`.
- Its `light_delivery` field names the tags and the allow-list, and Orbit's shipped tag instruction says so.
- Required validation (`candidate_validate`, and `claim_validate` on a claimed leaf) records `skipped_light_delivery`.
- A handoff without validation logs is accepted.

`review.baseline_commands` are the reviewer's own checks. They run only when a review runs.

### When a tag applies

A tag applies when both of these hold:

- Every path the final candidate changes since its synchronized base matches `workflow.light_delivery_paths`. Deletions count, and a rename counts as both paths.
- Every task the candidate delivers carries the tag.

The globs follow `workflow.unlocked_context_paths`: `*` stays within a component and `**` crosses components. A leading `!` excludes what it matches. A path is light when some plain pattern matches it and no `!` pattern does.

The default covers these paths:

- `docs/**`
- Markdown outside `crates/**` and `plugin/**`
- `.github/**`
- `scripts/ci-*` and `scripts/ci/ci-*`
- `scripts/**/test-*-workflow*.py`

A candidate that changes any other path, or nothing at all, ignores both tags. An empty list, `[]`, disables both tags.

### See the decision

Orbit records each decision once per candidate in the task's history. The event is `light_delivery_applied` or `light_delivery_ignored`. It names the tag, the candidate and the first path outside the list. The decision rests on the Git diff alone, never on what an agent reports it changed.

### Light delivery on a distributed claim

A distributed claim lets one machine, the owner, hand a task to another, the follower leaf, to run.

- The owner captures its list in the claim's validation gates. The leaf judges its candidate against that copy, never its own config.
- An owner too old to capture a list leaves the leaf with none, so neither tag applies.
- The owner judges the handed-off candidate again in its own checkout when it accepts, approves or lands the handoff. It records the decision in the task's history, because a leaf cannot write history.

### Require review with `security-state-review`

A candidate containing a task tagged `security-state-review` requires a passing review before landing. Review skip tags do not waive this.

- It keeps the captured pre-landing layer, if one is enabled.
- An owner pull-request delivery with review off uses before-landing review.
- Local-only delivery, and claims without a captured review layer, hold these candidates.
- Agent updates cannot remove the tag.

<a id="review-skip-tags-workflowreview_skip_tags"></a>

## Skip review for a tag you define

Map your own tag to a review skip for low-risk work outside `workflow.light_delivery_paths`. A workspace config, or the global config, can hold the mapping. Mappings layer per tag, like `[workflow.tag_instructions]`.

```toml
[workflow.review_skip_tags.comment-hygiene]
paths = ["crates/**"]
guard = "scripts/check-comment-only-diff.sh"
```

A candidate skips every agent review layer for a mapped tag only when all of these hold:

- Every task it delivers carries the tag.
- Every path it changes since its synchronized base matches that tag's `paths`. The syntax is the same as `workflow.light_delivery_paths`, and `["**"]` allows every path. Deletions count, a rename checks both paths, and an empty diff does not qualify.
- The `guard`, when set, exits 0. A guard missing at the base revision, a nonzero exit or a timeout keeps normal review.

The layers are before-PR review, before-landing review and after-landing delivery-code-review sampling. Any other candidate gets normal review.

A mapped tag skips review only, never validation. Required validation, workspace gates and hosted CI still run.

Mapped tags match trimmed and ignoring case. A workspace mapping overrides the global one for the same tag, and its `paths` array replaces the global one whole.

### Who can set a mapped tag

The same rule as `skip-review` holds. Only filing a task, including an auto-task definition, or an operator update may add one. An agent's update that adds one is refused, even if the tag is also listed in `workflow.approval_hold_tags`. The review-skip rule by itself does not restrict removal. If the tag is also an approval hold, a non-operator cannot remove it from a proposed task; see [Hold proposals for a person](#hold-proposals-for-a-person).

The built-in `skip-review` and `skip-validation` tags keep their behaviour and cannot be remapped.

### Write a guard

A guard is a repository-provided executable, never a shell command. Commit it before you rely on the mapping. Orbit only runs it, so a language-specific check lives in the workspace. For example, a guard can check that the non-comment content is unchanged.

- Orbit reads the guard from the delivery's base revision, never the worktree, so a delivery cannot weaken its own guard.
- It runs the way required validation commands run, with the same environment and sandbox rules.
- It runs in a throwaway detached checkout of the candidate's head commit. It sees the candidate's `HEAD` and files, and the owner's branch and edits are untouched.
- It receives the candidate's base and head commits as its first two arguments.
- It also receives them as `ORBIT_REVIEW_SKIP_BASE` and `ORBIT_REVIEW_SKIP_HEAD`, and the tag as `ORBIT_REVIEW_SKIP_TAG`.

### What config validation refuses

Config validation names the key when it refuses a mapping that:

- Reuses a built-in tag name.
- Has a missing, empty or malformed `paths`. The key is required.
- Has a `guard` that is absolute or contains `..`.

At most 32 tags may be mapped.

### See which review skips applied

Orbit records each decision once per candidate in the task's history, as `light_delivery_applied` or `light_delivery_ignored`. It names the tag, its profile key and the failed condition. The failed condition is one of these:

- A task without the tag.
- The first path outside `paths`.
- The guard's exit status.
- A guard missing at the base.

Check them with `orbit task show`. `orbit config show` lists the effective mappings under `Review skip tags:`, and as `review_skip_tags` in `--json`.

### Dry runs and previews

Delivery automation dry runs defer mapped-tag decisions, including profiles without a guard. They run no guard and record no task history.

Unless a before-PR certificate or the built-in `skip-review` rule already covers a landing, the preview counts it as work requiring review. Real evaluation applies the mapped profile and records its decision, so it may find less review work than the preview reports.

### Mappings Orbit seeds

The seeded template maps the `auto-task:<name>` provenance tag of selected shipped auto-tasks. An auto-task is a recurring task Orbit files for itself. All the mappings are limited to the documentation and CI paths shown above. Report-only `host-health` passes need no mapping.

- A release can demote a default to workspace-local. It then loses its seeded mapping, but an existing config keeps any mapping it already has.
- The template is not migrated into existing config files. `orbit init` leaves an existing config alone unless run with `--force`.

To opt in on an existing install, add the same tables to its `config.toml`. Each table has the same `paths` value:

```toml
[workflow.review_skip_tags."auto-task:agent-guidance-audit"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:auto-task-yield-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:architecture-audit"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:delivery-code-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:dependency-freshness"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:code-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:code-health-sweep"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:doc-duties"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:escape-to-guard"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:friction-curation"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:full-code-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:path-risk-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:qa-full-sweep"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:qa-sweep"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]

[workflow.review_skip_tags."auto-task:security-review"]
paths = ["docs/**", "**/*.md", "!crates/**", "!plugin/**", ".github/**", "scripts/ci-*", "scripts/ci/ci-*", "scripts/**/test-*-workflow*.py"]
```

These mappings apply only to the auto-task that carries its provenance tag.

Do not map finding tags such as `code-review`, `delivery-code-review`, `security-review` or `qa-sweep`. Fixes filed by those reviews must keep normal agent review. A wider mapping for a future auto-task should stay disabled unless its config includes an appropriate repository-specific guard.

### Review skips on a distributed claim

- The owner captures its mappings in the claim's validation gates, alongside `workflow.light_delivery_paths`.
- The leaf judges its candidate against that copy, guard included.
- The owner judges the handed-off candidate again, guard included, when it accepts. It records the decision in the task's history.
- An owner too old to capture mappings leaves the leaf with none, so no mapped tag applies.

<a id="workflowtag_instructionstag--extra-instructions-for-tagged-tasks"></a>

## Give tagged tasks extra instructions

Map a tag to a file of instructions, and Orbit adds that text to the prompt of every task carrying the tag. An activity is one step of a run, such as implementing or reviewing a task.

```toml
[workflow.tag_instructions.migration]
implement = "docs/agents/migration-implement.md"
review = "docs/agents/migration-review.md"

[workflow.tag_instructions.ui]
review = false            # switch off Orbit's shipped reviewer default
```

| Key | Default | What it does |
|---|---|---|
| `workflow.tag_instructions.<tag>.implement` | unset | File whose text `agent_implement` receives for a task tagged `<tag>`. QA sweeps run as implement tasks tagged `qa-sweep`, so `[workflow.tag_instructions.qa-sweep] implement = …` instructs QA |
| `workflow.tag_instructions.<tag>.review` | unset | File for the reviewers: `agent_review_repair` and `review_reconciliation_review` |
| `workflow.tag_instructions.<tag>.recovery` | unset | File for `step_failure_recovery`, `final_recovery` and `pr_conflict_recovery` |

Edit `config.toml` directly. `orbit config set` does not write these keys. Commit each mapped file to the base branch before you use the tag.

### Rules for the values

- Each value is a path relative to the repository root, with `/` separators, no `..` and no absolute path. It can also be `false`.
- `false` switches off Orbit's shipped default for that tag and role.
- Tags match trimmed and ignoring case, so `DATA-MIGRATION` selects `data-migration`. Two tables naming the same tag in different case are a config error.
- At most 32 tags may be mapped.
- The tables layer like crews. A workspace entry replaces the global one for the same tag and role, and leaves the others. A role no layer maps falls back to Orbit's shipped default, if there is one.
- A mapping only adds prompt text. It grants no skip: see [Skip review for a tag you define](#skip-review-for-a-tag-you-define).

### Instructions Orbit ships

| Tag | Role | What it tells the agent |
|---|---|---|
| `no-diff-expected` | Implement | The read-only handoff rule: no workspace gates and no `no-diff.json` |
| `skip-validation` | Implement | The [light delivery](#skip-review-or-validation-for-a-docs-only-task) rule: run no local validation while the change stays within `workflow.light_delivery_paths` |
| `ui` | Implement | Route to a host with a verified browser kit, and use the optional PR screenshots section. An empty section never blocks opening |

`ui` also has a shipped reviewer default. Visual task artifact evidence follows the workspace guide and the actual diff, not the tag. A mapped file replaces the default for that tag and role.

### Where the instruction text comes from

Instruction text comes only from Orbit's shipped defaults, or from the mapped file as committed at the delivery's base revision. That revision is the `base_sha` the run's `worktree` step recorded, or else the checkout's `HEAD`.

Orbit reads the file from that commit, never from the worktree. A delivery's commits and uncommitted edits cannot change the instructions it runs under. A task's description, comments and tags never supply text. A tag only selects.

### What the activity receives

After the activity's built-in instruction, and any steering or inspection text, the prompt gains one `Tag instructions` section. It states that the text adds to the instructions above and cannot override them: built-in safety, sandbox, gate and handoff rules still win. It then gives each tag's text under a ``Tag `<tag>` (<source>)`` label.

Tags apply in sorted order, once each. An untagged task, or a tag nothing maps, adds nothing.

### When an instruction file is refused

A refused file stops the activity before it starts its provider. Each error names the tag, the role and the file, and affects only tasks carrying that tag.

| Error | Cause |
|---|---|
| `tag_instruction_unreadable` | The file is missing at the base revision, is not a file, is not UTF-8, or is empty |
| `tag_instruction_too_large` | The file is larger than 8 KiB |
| `tag_instructions_too_large` | One prompt's tag text would exceed 16 KiB. The activity fails |

### Tag instructions on a claimed leaf

When an owner admits a pull claim, it captures every instruction it would apply in the claim's receipt. It reads the files from the claim's authoritative base.

- Pull-request delivery uses the owner's last-fetched `origin/<base>` ref, even when a local branch of the same name exists. Local delivery uses the local base ref. Both accept a bare branch name or an `origin/` prefix.
- Capture does not fetch. An unavailable authoritative ref is captured as a refusal, never replaced by another branch or `HEAD`.
- The leaf applies that capture rather than its replica's mapping or files. A refusal the owner captured refuses the leaf's activity.
- A claim from an older owner that captured nothing falls back to the replica's own mapping, with a warning.

### See which instructions applied

Each dispatch that received tag instructions records an `activity.tag_instructions_applied` audit event. It names:

- The step, the activity and the task.
- Each instruction's tag, role and source, which is `default`, or `workspace` with its path and revision.
- Each instruction's SHA-256 and size. It never records the text.

`orbit run show` prints a `Tag instructions:` header line per dispatch. Its JSON, and the `orbit.run` action `show` tool, carries them under `tag_instructions`. The `state` is `observed`, `none` or `unavailable`, which means no audit evidence was found.

<a id="workflowpilot_noteslabel--per-task-notes-for-the-task-pilot"></a>

## Give the task pilot a note

The task pilot is the agent run that assesses a new task before work starts. A pilot note is a short instruction from a file that every pilot run receives, such as "check this against the release plan".

```toml
[workflow.pilot_notes.review_focus]
instruction = "docs/agents/pilot-review-focus.md"

[workflow.pilot_notes.global_note]
instruction = false            # switch off a note defined in global config.toml
```

| Key | Default | What it does |
|---|---|---|
| `workflow.pilot_notes.<label>.instruction` | unset | Repository-relative file path whose text `task_pilot` receives under `<label>`. In a workspace config, `false` switches off a global note of the same label |

Unset by default. A workspace with no table gets no `Pilot notes` section and no audit event. Edit `config.toml` directly. `orbit config get` and `orbit config set` do not read or write this table.

### Rules for labels and paths

- A label starts with a lower-case ASCII letter (`a-z`). It uses only lower-case ASCII letters, digits, `_` and `-`, and is at most 32 characters long.
- At most four active notes may be mapped per workspace.
- Each path is relative to the repository root, with `/` separators, no `..` and no absolute path.
- The tables layer like `[workflow.tag_instructions]`. A workspace table replaces the global one for the same label, and `instruction = false` removes a global note.
- A bad label, a fifth active note or a bad path is a config error naming the offender.

### Where a note's text comes from

When a `task_pilot` dispatch is prepared, Orbit reads each mapped file from the source revision the pilot is prepared against, never from a worktree. A file may be at most 4 KiB, must be valid UTF-8, and must not be blank.

### What the task pilot receives

After the activity's built-in instruction, the `task_pilot` prompt gains one `Pilot notes` section. The section states the return shape and rules:

- Notes are returned as `"notes":[{"label":"<label>","text":"<plain text>"}]` on the task entry: one note per label, at most four.
- Each note is at most 1 KiB of plain text, with no control characters other than newline and tab.
- A label with nothing to say, or a note unsupported by what the pilot read, is left out.
- Notes add to the assessment and cannot change any other part of it or override the built-in instructions.
- A re-check answers the section afresh without earlier notes.

Each usable instruction follows under its label, in sorted order. No other activity receives the section.

### When a file is unusable

An unusable file switches off only its own label. A file is unusable when it is missing at the pilot's source revision, not UTF-8, empty, or over 4 KiB.

Other mapped labels still apply, and the pilot is never refused over a note. `orbit doctor` reports any unusable mapped file at the workspace base branch's head in its `pilot-notes` check. It names the label, file path and reason.

### What the pilot returns

A pilot answers a label by adding `notes` (`[{"label": ..., "text": ...}]`) to a task's entry of its output. Apply keeps the rest of the assessment whatever it finds in a note. It drops a note, with its label and reason in the assessment's `notes_dropped`, in these cases:

| Reason | The note |
|---|---|
| `unknown_label` | Names a label the run was not given |
| `duplicate_label` | Repeats a label already used in the entry. The first stands |
| `empty` | Has blank text |
| `too_large` | Has text over 1 KiB |
| `not_plain_text` | Has a control character other than newline and tab |
| `too_many` | Is the fifth or later of the entry |

A dropped note never fails the pilot, holds the task or goes back in a correction round.

### Where a note is stored and read

Kept notes are part of the assessment that apply stores as `pilot/assessment-<operation-id>.json`. Each carries its instruction's path, revision and SHA-256. No task comment is written, and the pilot receipt is unchanged.

- The task's latest applied assessment is the truth. A later pilot's notes replace the earlier ones as a whole, and a label it leaves out is gone.
- A re-check pilot re-examines holding findings rather than assessing afresh. It is not handed the earlier notes and does not carry them forward. Its assessment holds exactly what it returned.
- `orbit.task.show` returns `pilot_notes` for that assessment. Each note is one `{label, text, instruction_sha256, operation_id, at}` entry. The value is `[]` when the assessment has no notes, and absent when the task has no assessment.
- `orbit.task.list` returns `pilot_notes` when `fields` names it.
- `orbit task show` prints a `Pilot notes:` block after the comments.
- The dashboard's task detail lists the notes under the pilot summary as plain text.
- An unreadable assessment shows no notes beside its `pilot_assessment_unavailable` finding.

### Treat a note as untrusted

A note is a model's text about a task anyone may have written, so treat it as untrusted. Orbit never acts on it. Freshness, admission, attention and the drain do not read it, and no prompt Orbit builds carries it.

### See which notes applied

Each `task_pilot` dispatch in a workspace that maps notes records an `activity.pilot_notes_applied` audit event. It names each label, its path, the revision, the SHA-256 and byte size, or the reason it was switched off. It never records the text.

`orbit run show` prints a `Pilot notes:` header line per dispatch. Its JSON, and `orbit.run` action `show`, carries them under `tag_instructions.pilot_notes`.

<a id="workflowapproval_hold_tags--proposals-that-wait-for-a-person"></a>

## Hold proposals for a person

List a tag here, and no drain, CI sweep, resident or act council approves a proposal carrying it. It waits until a person, or a session that may approve work, approves it.

```toml
[workflow]
approval_hold_tags = ["security", "security-review", "breaking-change"]
```

| Key | Default | What it does |
|---|---|---|
| `workflow.approval_hold_tags` | `["security", "security-review", "breaking-change"]` | Tags whose `proposed` tasks no `--approve-proposed` drain, CI sweep, resident or act council approves, however clean the pilot's assessment. `[]` holds no tag |

The shipped review jobs file their security findings with `security-review`, and breaking changes carry `breaking-change`, so the default holds all three tags. To let a drain approve `security-review` findings while keeping the other holds, set `["security", "breaking-change"]`. The weekly security review itself is no proposal: its task is created in the backlog and starts on its own.

`workflow.approval_hold_tags` holds only `proposed` tasks. If a worker adds `breaking-change` during a run (after the proposal was already approved), the proposal hold never saw it. To keep that change in `review` before merge, add a [`[[completion.hold]]`](11-review.md#completionhold--keep-risky-completions-in-review) rule:

```toml
[[completion.hold]]
name = "breaking-change"
tags = ["breaking-change"]
```

Tags match trimmed and ignoring case. A blank entry is a config error.

### Release a held proposal

Approve it. The tag can stay: a task in the backlog is not affected, and a drain takes it like any other. Nobody is asked twice.

Any approval that does not come from a drain, a CI sweep, a resident or an act council works as before.

### Add a listed tag

The approval-hold setting itself does not restrict adding a listed tag. If that tag is also a built-in light-delivery tag or a mapped review-skip tag, the separate review-skip rule refuses an agent update that adds it. Filing a task and operator updates can add it.

### Remove a listed tag

Only an operator can remove a listed tag from a `proposed` task, with an operator task update or on the dashboard. Every non-operator write is refused if it removes the tag, replaces the tag list without it or combines removal with a start. This still applies when the tag is also a built-in or mapped review-skip tag: those rules do not weaken the proposal hold. In other task statuses, the approval-hold removal guard does not apply.

### What the hold does

- **Reported by name.** `orbit run readiness` and the drain's report hold the task as `approval_hold_tag`, with the tag and what releases it. Another hold can be reported instead: an open plugin decision (`decision_pending`), a human crew (`human_crew`), or the `no-drain` or `no-auto-approve` opt-out (the tag's name).
- **Still assessed.** A drain sends no pilot for a held proposal. The task-pilot routine and an explicit pilot assess it as usual.
- **Low in `orbit attention`.** A pilot warning on a held proposal has `detail.held: true`.
- **Outside every resident right.** A resident cannot approve or start the proposal or remove the tag, even with `promote_held`. A task with a listed tag also keeps its `accept_shortfall` and `archive_superseded` with the operator. `security` and `design` stay excluded there when the list is empty.
- **Yours as an act.** An [act](13-operations.md#who-may-approve-an-act) that would approve the proposal or move it elsewhere waits for your press, even while the act council is on. An act that would remove a listed tag is refused, even after the press: remove it with `orbit task update` or on the dashboard. A proposal held by `no-drain` or `no-auto-approve` waits for your press the same way, and so does an act that would remove either of them.
- **Short in the pull request.** The PR carries the title, the execution summary and the check results, not the description, the criteria or the review's findings. See [Keep a held task's text off the pull request](12-delivery.md#keep-a-held-tasks-text-off-the-pull-request).
- **Not closed on its own.** Orbit archives a verified-as-fixed finding only when no listed tag is on it.

### Who can change the list

The list decides who may approve work, so it is the operator's.

- A workspace list replaces the global one whole. A workspace can add tags, and it can also drop `security`, `security-review` or `breaking-change`.
- No resident and no act can set it. Use `orbit config set`, or edit `config.toml`.

<a id="the-no-drain-task-tag"></a>

## Keep a task out of drains

Tag a task `no-drain` when an interactive session owns it and no drain should pick it up. A drain is a run of `orbit run auto`, which works through the backlog.

`no-drain` is a reserved task tag, not a config key. There is no `workflow.drain_exclude_tags` setting.

### Record why

Record why the task is held with a hold. A reason and a release condition each take 1 to 240 characters of single-line text.

| Where | How |
|---|---|
| `orbit.task.add` or `orbit.task.update` | Pass `hold: {"reason":"My session owns this task","until":"My session closes"}` |
| Task CLI | Use both `--hold-reason` and `--hold-until` |

The write adds the tag and records the writer and the time. If you also supply a replacement tag list, include `no-drain`. Tag-only writes still work.

To read the hold, use `orbit task show`, or `orbit.task.show`. `orbit.task.list` returns it when `fields` contains `hold`.

### Where the dashboard shows it

- Adding the tag asks for both texts.
- Task detail shows the hold, or says when no reason is recorded.
- A reason or release condition wraps onto as many lines as it needs and shows in full as plain text.
- The Readiness row keeps the admission consequence and does not repeat that text.
- `orbit run readiness` still includes the reason and release condition.

### What the tag does

- **Excluded from automatic backlog dispatch.** `orbit run auto` drains and pull-drain followers skip a backlog task carrying `no-drain`. `orbit run readiness` and the backlog-exclusion listing report it with reason `no_drain_tag`.
- **Excluded from scheduled backlog pilots.** A task-pilot routine skips a `no-drain` backlog task so it is available for manual start. An operator can still request an explicit pilot.
- **Implies `no-auto-approve`.** Drain-window auto-approval (`select_proposed_approvals`) never approves a proposed `no-drain` task, even with a clean pilot assessment. It is held as `no-drain`. The task pilot may still assess it.
- **Outside resident held promotion.** The `promote_held` right applies to eligible `no-auto-approve` proposals. A `no-drain` proposal, or one [held by its tag](#hold-proposals-for-a-person), stays outside that right.
- **Explicit dispatch still works.** `orbit run ship <id>` runs it. An agent or human can also claim it to `in-progress` and deliver it by hand.

### What a hold does to a delivery that already runs

A recorded hold, one with a reason and a release condition, also stops the merge. A bare `no-drain` tag does not.

- **The work goes on until its merge.** Orbit prepares the merge, then reads the hold one last time, directly before it sends the merge or moves the base branch. This holds for a run's own completion, the owner's landing, `orbit.workflow` land, a landing answer to a decision request, and local delivery. A batch waits when any of its tasks is held.
- **Nobody is exempt.** A person who lands the task is refused too. The refusal names the reason, the release condition, who set the hold and the command that releases it.
- **The wait has no end of its own.** The run or landing stops as [`delivery_task_held`](30-validation-holds.md#delivery_task_held) and spends no retry.
- **The answer tells you what still moves.** Setting a hold on a task with a live run, an open claim or a delivery in review returns a warning that names it.
- **Under an execution claim, only the operator can set or release the hold.** No agent and no MCP call can, so an agent asks the operator. Change nothing else in the same command, because a claimed or handed-off task refuses every other write. The claim, its handoff and its review stay as they are. A bare `no-drain` tag cannot be released there, because it is no hold.
- **A release is not an approval.** It ends this hold only. On the owner's pass, an open decision request, a recorded completion hold or a missing required review still stops the merge. An [unmet criterion](11-review.md#unmet-criteria-hold) still keeps the task in `review`. A [held batch or local delivery](30-validation-holds.md#delivery_task_held) is finished by a person.

That last read is the limit: a hold set after it comes too late for that merge. A hold also does not reach a merge that someone makes on the forge itself, such as GitHub's automatic merge. Switch that off on the pull request.

The reason and the release condition stay in the task's history. A workspace that [publishes its tasks](../runbooks/RB-19-task-publication.md) exports them with it, so write nothing there that its readers should not see.

### How `orbit attention` reports a hold

Orbit leaves the hold in place until a writer releases it. To wait for a date, use `not_before`. To wait for other tasks, use dependencies.

A backlog task that is ready but for the tag for two hours is a `held_ready` item in `orbit attention`. It is ready when its dependencies are done, it has no human crew, and its `not_before` has passed.

- Severity is low when a hold is recorded.
- Severity is medium when the tag has no hold, and high after 24 hours.
- Read `--kind held_ready --severity medium` for the unexplained holds.

A `no-drain` task that sits in `review` or `in-progress` for two hours can also raise a `parked_lock` item. That happens when its footprint locks keep an eligible backlog task out of every drain.

### Release the hold

Removing the tag releases the hold. Any of these clears the record, removes the exclusion on the next admission pass and ends the wait of a [held delivery](30-validation-holds.md#delivery_task_held):

- Send `hold: {}` on update.
- Use `orbit task update --release-hold`.
- Send the full tag list without `no-drain`.
