---
title: Auto-tasks — Design
owner: claude
created_date: 2026-07-12
updated_date: 2027-01-01
last_validated: 2026-11-08
status: Accepted
feature: auto-tasks
doc_role: design
type: design
summary: Current implementation of the auto-task record, due-math, host-local cursor, generic scheduler, CRUD surfaces, the on-demand manual mint, and the dashboard Operations surface.
tags: [auto-tasks]
paths: ["crates/orbit-core/src/app/auto_task/**", "crates/orbit-core/src/adapter/tool_host/dispatch.rs", "crates/orbit-web/src/api/auto_tasks.rs", "crates/orbit-web/assets/dashboard/js/operations-auto-tasks.js"]
related_features: [auto-tasks, routines]
related_artifacts: [ORB-10149, ORB-10439, ORB-10441, ORB-10446, ORB-10472, ORB-10583, ORB-10800, ORB-10876, ORB-11095, ORB-11315, ORB-11730, ORB-12665, ORB-12698, ORB-13422, ORB-15327, ORB-20704]
---

# Auto-tasks — Design

This doc covers the shipped implementation: the definition record, discovery,
due computation, cursor state, the scheduler pass, and the CRUD surfaces. The shared
host clock and routine due-math it uses are documented under `docs/design/routines/`.

The [shared automation-trigger proposal](../automation-triggers/1_overview.md)
from [ORB-11315] specifies delivery thresholds, preparation/failure eligibility,
immutable batches and separate successful-coverage checkpoints. Its delivery-trigger
consumers and `preparation_eligible` state routines are implemented on the existing
sweep clock with durable batches and checkpoints ([ORB-11330], [ORB-11331]); the
broader batching and mode design remains proposed. Existing scheduling and action
semantics remain current.

## 1. The definition record

`AutoTaskDefinition` (`crates/orbit-types/src/workflow/auto_task/definition.rs`) is a
`deny_unknown_fields` struct: `schemaVersion`, `name`, `description`, `enabled`,
`schedule`, `template`, `dedupe`, the optional `skip_if_unchanged` (§4b) and
`skip_unless_blocked_candidates` (§4c) preconditions, the optional `completion`
contract a job step requires ([auto-task steps](../activity-job/specs/auto-task-step.md#phase-3-as-built)), and
provenance (`created_by/at`, `updated_by/at`). `schedule` is an untagged enum
— exactly one of `{ cron: "…" }`, `{ every_minutes: N }`,
`{ deliveries_landed: { … } }`, or `{ condition: { … } }`. A `condition` fires once per subject edge on the workspace owner; the other forms take an optional `when` guard ([condition triggers](../condition-triggers/1_overview.md)). Delivery schedules use source evaluation and
durable coverage state rather than time-slot due-math. `template` carries `title`, `description`,
`acceptance_criteria`, `task_type`, `tags`, `priority`, optional `complexity`,
`crew`, optional `required_tools` and `context_files`, and `status` (default `backlog`).
At mint time, `backlog` becomes `proposed` unless the normalized minted tags
include `no-diff-expected`; explicit non-backlog statuses are preserved.
This applies to bundled and workspace-forked definitions without re-seeding.
No-diff tasks retain their configured or default status and pilot path.
The creation history records the effective initial status under `system`,
and the task's `auto-task:<name>` tag identifies its source definition.
See [the initial-status decision](4_decisions.md#implementation-auto-tasks-enter-proposed-at-mint-time).
Context selectors are copied into minted tasks, dropping a file or directory
anchor the target checkout lacks, so a minted task never names a missing lock
anchor the pilot would drop with a promotion-holding warning [ORB-28151].
Diff-producing chores must declare a scope in their YAML template; otherwise
admission holds them for task-pilot. Older definitions without selectors
remain readable.
`doc-duties` declares a bounded template footprint (`dir:docs` plus the
tracked top-level `README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `SECURITY.md`,
`ARCHITECTURE.md` and `RELEASING.md`). A file the target checkout lacks loses
its selector at mint time, so the task mints without that selector. Its brief
assigns batch selection to the executing worker, which drops generated indexes,
archives and records the repository identifies as historical, including
paths on the repository's link-check or doc-index exclusion list. The task
pilot keeps that template footprint. It does not replace the bound with a
guessed batch, and it does not add a selector that names a document the
brief excludes. A directory bound the brief declares as the lock is kept
even when some files under it are excluded from the batch: the worker
applies that exclusion at selection time. Repository-specific exclusion
lists stay in the brief's referenced lists and repository guidance. The
pilot rule names no repository path.
`comment-hygiene` (§4e) has a selector-free template: its batch is known only
after selection, so it mints selector-free as `proposed` and its footprint
is prepared before admission — the task pilot or an operator persists the
selected selectors and the task is approved to `backlog` — rather than
entering a drain as selector-free backlog work. Preparation there follows
the brief's selection steps, including its exclusion rule, and persists
only the selected `file:` selectors.
An explicit complexity must be an
assessed `low`, `medium`, `hard`, or `xhard` value and is copied to every minted task.
The bundled defaults all carry reviewed explicit assessments. Legacy and custom
definitions that omit `complexity` remain valid and mint
`complexity: unassessed`, preserving the historical automated-creation behavior
without pretending it is an assessment. Per [Run budgets are provider-neutral: wall-clock timeouts, never turn caps](./4_decisions.md#run-budgets-are-provider-neutral-wall-clock-timeouts-never-turn-caps) there are **no turn-based knobs**; `deny_unknown_fields`
makes a stray `max_turns`/`turns` a hard parse error.

Definitions are gitignored per-user files at
`<registered-checkout>/.orbit/auto_tasks/<name>.yaml` for the host clock.
Discovery (`loader.rs`) scans the directory, parses each file fail-closed, and
rejects any file whose stem ≠ its `name`, so the on-disk identity and the
`auto-task:<name>` provenance tag stay in lockstep. The host clock calls
`collect_auto_tasks` with the registered checkout's local Orbit directory.
Gitignored copies in linked worktrees are separate files and do not reach that
clock. Cursor state remains under the shared runtime root.

`auto_task_show` and manual `auto_task_mint` use the same directory boundary.
The lookup name must be one definition stem, so an absolute path or a
parent-directory traversal is rejected before the filesystem is consulted. The
`auto_tasks` directory must be a real directory directly under the Orbit
directory, and `<name>.yaml` must be a regular file. A symlinked directory, a
symlinked definition, or any other non-regular entry is refused before its
bytes are read. A missing regular file remains absence; mint of an unknown
in-scope name stays `InvalidInput`. Discovery already skipped those escapes,
and the direct lookup follows that confinement [ORB-13422].

`auto-task show` reports `definition_source.root` and
`definition_source.path` in JSON, plus the same root and path in plain text, so
the inspected YAML is never implicit. A logical `--workspace` name or `ws_*`
ID issued from a cwd that is **not** a Git-linked worktree of that workspace
still opens the registered primary checkout. Direct CLI calls from a Git-linked
worktree still use that worktree's `local_root` for candidate inspection and
local definition edits. A managed job run's `orbit.auto_task` action `add` and
`orbit.auto_task` action `update` (including an `enabled` change) tool calls are instead
brokered to the owning host process. The host checks the worker's workspace
binding and runs CRUD with its registered checkout as `local_root`. Before
writing, CRUD rejects loader errors, including a file stem/name mismatch. The
child receives no raw write grant to the registered checkout's `auto_tasks`
directory. A worktree-local write or shadow is never reported as a host update.

To inspect a candidate definition in isolation from a cwd that is not that
worktree, pass the linked checkout's absolute path:

```bash
orbit --workspace /absolute/path/to/linked-worktree auto-task show <name> --json
```

The path must resolve to the registered checkout or a Git-linked worktree for
it; unrelated and invalid selectors fail closed. Only the read-only `show`
and `list` operations open that explicit path as a candidate local definition
root. Writable auto-task operations given a linked path from another cwd
retain the registered primary checkout as their local root. Shared
task/runtime state always remains on the registered primary; `--root` pointed
at a worktree `.orbit` is still refused as a store shadow. Candidate
inspection therefore neither redirects a mutation from an unrelated cwd,
creates a worktree-local shadow task store, nor uses `--root` as a
candidate-source override.

## 2. Due computation and catch-up collapse

`schedule::decide_due(schedule, baseline, last_slot, now)` returns `NotDue` or
`Fire { slot }`. The effective exclusive floor is `last_slot` when the
definition has fired before, else `baseline` (its first-observed slot). Cron
reuses `routines::due::due_decision` under `MissedRunPolicy::CatchUpOnce`;
interval math jumps straight to the most recent boundary
`baseline + floor((now-baseline)/interval)·interval`. Either way a downtime gap
collapses to **one** fire, never one per missed slot.

## 2b. Catch-up eligibility is not the next scheduled occurrence

`decide_due` answers **catch-up eligibility**: is there an unconsumed slot this
pass may fire? After downtime that answer is a slot *already in the past* — a
fire the scheduler still owes. `schedule::next_scheduled_slot(schedule,
baseline, now)` answers a different question: when does the schedule **next
come around**? It is always strictly after `now`, and it is what operator
surfaces render as next evaluation. The two disagree exactly while a missed
slot is pending, and that disagreement is correct — neither output is a check
on the other.

Both derive every slot from one place so the two views stay anchored
identically. `routines::due::next_occurrence` is the cron owner: it pins each
occurrence to its minute, as the due path does, so a slot is stable across
polls within one minute. Interval slots share one anchoring rule
(`baseline + n·interval`), one range check, and checked date arithmetic — an
out-of-range interval or an extreme cursor baseline is an error, never a
wrapped slot the scheduler would mistake for a due boundary. Interval
projections need the cursor's baseline to anchor to; cron projections are
absolute and need no cursor.

## 3. Cursor state

`state.rs` stores one cursor per definition in
`<orbit_dir>/state/auto-tasks.json` (`{ baseline_at, last_slot, last_fired_at,
last_task_id, pending?, last_skip? }`). This is workspace-local, gitignored
runtime state (the scoreboard precedent, L-0041), so a scheduler fire never rewrites the
definition YAML and a definition edit never races the scheduler's cursor writes.
The same file records `inactive_plugin_warnings`, the (definition, plugin, version)
keys a plugin-inactive skip has already warned about, so each clock-tick process
does not warn again. It also records `settlement_refusals`: open settlement-pass
refusals that task history does not already remember, and the time of each pass's
last hourly summary, persisted across process restarts and clock ticks so a later
pass does not log the same refusal again.

Admission and persistence share one stable sidecar lock,
`.auto-tasks.json.lock`. The JSON file is replaced by rename, so exclusion is
not tied to the inode being replaced and a reader never observes truncated
JSON. Updates re-read under that lock, so concurrent upserts for different
definitions keep both cursors, and overlapping settlement passes serialize
per-key load, decision, merge, and save so newer keys, newer reasons, newer
removals, and monotonic `summary_at` timestamps are preserved. An older pass
does not re-add or warn about a reason it knew when it opened once another pass
has removed it.

A missing file is empty state and may baseline on first observation. An
existing file that cannot be read or parsed is an explicit error; the bytes
are left unchanged for investigation. The dashboard list surfaces that error
instead of rendering a silent never-observed baseline.

`pending` is durable in-flight evidence: `{ slot, task_id? }`. It is written
before mint and cleared only after the consumed-slot checkpoint. It is not a
cross-store exactly-once token.

`last_skip` is the most recent precondition skip: `{ at, slot, reason, ref?,
cursor_sha?, tip_sha?, cursor_task_id?, detail? }`. A `skip_if_unchanged` skip
fills the ref and SHAs; a `no_blocked_candidates` skip (§4c) leaves them out
and carries `detail` instead. It explains why a due
definition minted nothing — `orbit auto-task show <name>` renders it under
`cursor`, and the dashboard carries it on `last_evaluation.last_skip`. A fire
clears it.

`orbit.auto_task` action `list` returns one compact row per definition: name, title,
schedule, enabled state and last fire, without the template body. With `name` it
returns that one full definition. Both project the same cursor into a bounded
`last_fire` [ORB-19112]:
`{ kind: "fired", at, task_id, task_status }` for a fire,
`{ kind: "skipped", at, skip_reason }` for the latest precondition skip, or
`null` before either. The fired projection reads the task's current status by
its ID. It exposes no run ID, logs, step output, or skip comparison metadata.

Delivery schedules never write that cursor, so their `last_fire` reads
scheduler-owned automation records instead [ORB-19122]: the active batch's
latest minted task, including the preceding attempt while a retry waits for
admission [ORB-19131], or
the newest accepted receipt's task, whichever was minted later. `at` is the minted task's creation time, falling back to the recorded
batch or receipt time when the task is gone. A leftover cursor from an
earlier time schedule never shadows a delivery fire, and a delivery
definition that has not fired reports `null`.

## 4. The scheduler pass

`scheduler::run_auto_task_scheduler_at` loads the workspace's definitions,
then per definition holds the sidecar lock, re-reads cursors, and
either baselines, skips, or fires. Under that lock it first revalidates the
loaded revision: a definition deleted since discovery skips as
`definition_removed`, and one whose file no longer loads to the same
definition skips as `definition_changed`, so a disable or template edit that
completed before admission never mints (or evaluates a delivery) from the old
revision. The next pass admits the current revision. Dry-run never writes. On first sight it
records a baseline and fires nothing; otherwise it evaluates due-math. On
`Fire`, if `dedupe = skip_if_open` and a task tagged `auto-task:<name>` is
still open, it skips **without claiming or advancing the cursor** — so the
pending occurrence fires (once, collapsed) the moment the queue drains.
Otherwise it claims the slot, mints a `system_created` task from the template
(tagged for provenance and carrying its assessed complexity, or `unassessed`
for a legacy omission), and checkpoints
`last_slot` / `last_task_id`. Every minted title is `[auto-task] ` followed
by the template title; the prefix is applied at the shared template-to-task
mapping, so definition YAML titles stay clean and an already-prefixed
template is not double-prefixed.

Recovery on the next locked pass:

- Mint failure rolls the claim back; the slot is not consumed and a later
  pass may fire it.
- `pending.task_id` set: checkpoint the already-minted task, do not remint.
- `pending` without `task_id`: report `unresolved_pending` and leave the
  file alone. The scheduler will not silently consume an unminted slot or
  remint an uncertain one. An operator inspects tagged tasks and
  `auto-tasks.json`.
- Checkpoint write failure reports `fired` with the task id and best-effort
  mint evidence; retry reconciles from `pending.task_id` or stays
  unresolved.

Pending recovery runs before the enabled check: disabling a definition stops
new mints while still reconciling an already-recorded mint. Dry-run inspects
the pending claim in the same order. A claim with a task id previews `fired`
with that task and slot, while a claim without one reports `unresolved_pending`.
Neither preview writes cursor state or mints a task.

### 4b. `skip_if_unchanged`: nothing landed, nothing to mint

`dedupe` answers "is a prior instance still open"; it cannot answer "is there
anything to do". A periodic review or validation sweep on a quiet integration
branch therefore booted a worktree and an agent every interval only to report
an empty window. The optional `skip_if_unchanged` block is the mint-time
precondition that closes that gap:

```yaml
skip_if_unchanged:
  ref: agent-main                      # integration branch whose tip is compared
  cursor:
    tags: [code-review, no-diff-expected, auto-task:code-review]
    legacy_tags: [code-review-sweep, no-diff-expected]
```

Evaluated after dedupe, on `Fire` only. `orbit-core`'s
`auto_task::change_probe` resolves the ref's tip, selects the sweep whose
cursor applies, reads that sweep's cursor, and answers `Unchanged`, `Changed`
or `Unknown`:

- **Cursor task.** The newest `done` chore carrying every tag in `cursor.tags`;
  `legacy_tags` is consulted only when the current tags select nothing, so a
  rename does not reset the cursor. Newer `created_at` wins and the
  lexicographically smaller id breaks a tie. The chore filter is load-bearing:
  a `bug` finding filed by the sweep shares its tags and never records a
  cursor. The `auto-task:<name>` provenance tag in `cursor.tags` is load-bearing
  too: only minted sweeps carry it, so a hand-filed or full-review chore that
  shares the other tags cannot become the cursor task. This mirrors the
  selection the sweep templates describe, which remains the single
  description of the rule.
- **Cursor value.** The `sweep-cursor.json` task artifact
  (`{ schema_version: 1, ref, cursor }`), written by the sweep templates. It is
  a structured record, never prose parsed out of an execution summary.
- **Comparison.** `Unchanged` when the tip equals the cursor commit or
  `git merge-base --is-ancestor <tip> <cursor>` succeeds — both revisions are
  verified commits first, so a non-zero exit is git's answer, not a failure to
  answer.

`Unchanged` skips **without claiming or advancing the cursor** (like
`dedupe_open`), so the first commit past the cursor fires the pending
occurrence. The skip is recorded as `last_skip` and as the tick report's
reason, naming both SHAs and the cursor task.

Everything else **fails open and mints**: no completed sweep, no artifact, a
malformed or foreign-branch record, an unresolvable commit, an unresolvable
ref, or a probe error. The tick report's reason then says which. A
precondition that cannot be answered must never be the reason a sweep stops
running.

`code-review`, `qa-sweep` and `qa-full-sweep` carry the block; the
delivery-triggered definitions do not need it (they never fire on a quiet
tree). `qa-full-sweep`'s cursor task is its roll-up chore, the one task of a
sweep tagged `qa-full-sweep-rollup`, so neither the coordinator nor an area
chore of a later sweep can shadow the last decided sweep.

### 4c. `skip_unless_blocked_candidates`: nothing blocked awaits triage

`skip_unless_blocked_candidates: true` is the second mint-time precondition,
evaluated after `skip_if_unchanged` on `Fire` only. The host's
`probe_blocked_candidates` reads every blocked task and applies the
the block-episode candidate rule (`triage_candidacy` in
`crates/orbit-core/src/app/task/blocked_recovery/triage.rs`): the
latest transition into `blocked` is one episode, and it qualifies when its
claimed leaf requires an operator-resolved external prerequisite, its final-recovery
decision escalated, or it has no decision and is older than the backstop's 72 hours, unless a human set or touched it or it was already
triaged (final recovery decides blocked tasks now, but the rule still names the episodes nothing has settled). `None` skips like `Unchanged` — the slot is not consumed, the skip is
recorded as `last_skip` with reason `no_blocked_candidates` and a `detail`
naming how many blocked tasks were read, and the tick report says the same.
`Qualifying` mints. A probe error or `Unknown` **fails open**: the definition
mints and the tick report's reason says the precondition was inconclusive. No
shipped default carries it any more: the retired `blocked-task-triage` default
did, and final recovery now decides blocked tasks
([automation triggers §6.2](../automation-triggers/2_design.md#62-retired-escalated-blocks-block_escalated)).

The host tick calls `run_auto_task_scheduler_at` directly for every registered
owner checkout after routine evaluation and under the host sweep lock. The pass
is bounded by the finite discovered workspace and definition collections. Its
sidecar lock remains the per-workspace exclusion boundary. No scheduler routine,
job, activity, or job run is created, and fires do not appear on
`GET /api/routines`; the tick report and Operations auto-task panel expose them.

### 4d. The shipped whole-tree reviews: `code-review` rotation, `full-code-review` on demand

`code-review` is the steady whole-tree review, run as a **module rotation**.
It no longer reviews the commits merged since its last cursor — per-delivery
diff review is owned by `delivery-code-review` — because that window re-read
recent changes and never re-read stable code. Each fired run pins one
integration-branch SHA, partitions the tracked tree into modules with the
partition rule below, and reads in full the **2 modules reviewed least
recently**. This `code-review` rotation includes source, tests, documentation
and authored assets, including files at the root; its partition rule is
separate from the code-only `full-code-review` area rule. A module's ID is its
selectors; a module whose boundaries shift (it grows past the bound and is
split, or a new file moves a file-set chunk boundary) inherits from the records
covering its files. A file is covered when it is in the file set of some
recorded module at that module's own pinned SHA; a module with no covered file
is never-reviewed. Otherwise the baseline is the covering record with the
oldest last-reviewed time (the smaller task ID on a tie). Its time and pinned
SHA are the inherited baseline, and its SHA is the single eligibility cutoff:
each uncovered file is tested only at that SHA, never at a newer covering
record's. A file present at the cutoff keeps the module never-reviewed; a file
absent there was added after the baseline review, does not disqualify, and the
commit count from the same SHA reaches it, even when it already existed at a
newer covering record's SHA. The count baseline and the cutoff are therefore
one SHA.

Worked fixture, reproducible in a scratch repository:

```sh
git init -q fx && cd fx
echo a > A && echo e > E && git add A E && git commit -qm s1 && S1=$(git rev-parse HEAD)
echo c > C && git add C && git commit -qm "add C"          # in no record
echo b > B && git add B && git commit -qm s2 && S2=$(git rev-parse HEAD)
echo d > D && git add D && git commit -qm head             # all-new file
```

Records: R1 (older, pinned `S1`) covered `A` (`E` is in no record); R2 (pinned `S2`) covered `B` in a
different chunk. Verdicts for the shifted module, with `git cat-file -e
<cutoff>:<path>` as the existence test and `git rev-list --count
<cutoff>..HEAD -- <paths>` as the count:

| Current module | Covering records | Baseline, cutoff | Uncovered files at cutoff | Verdict |
| --- | --- | --- | --- | --- |
| `A B C` | R1, R2 | R1, `S1` | `C` absent | inherits R1's time and `S1`; count 2: the `add C` and `s2` commits |
| `A B C E` | R1, R2 | R1, `S1` | `E` present | never-reviewed |
| `D` | none | none | not applicable | never-reviewed (all new) |

The rotation state is durable and artifact-carried. Each completed run
attaches `reviewed-modules.json` (`schema_version`, the pinned SHA, and per
reviewed module its ID/selectors, line count and filed finding IDs). The next
run builds its last-reviewed map only from those artifacts on done chores
carrying `auto-task:code-review`, taking each module's most recent review; a
sweep without the artifact — including every legacy merged-window sweep —
counts as reviewing nothing. Selection is never-reviewed first, then oldest
last-reviewed time, with ties broken by more commits since the last review
and then the smaller module ID. Both selected modules are read in full at
the pinned SHA (partitions or subagents for large modules, every line, no
sampling), so the rotation also surfaces defects older than any recent
change. Each confirmed high or critical finding is filed as its own task; a
module's medium and low findings are grouped into at most one cleanup `bug`
per module, listing each finding with its file:line evidence, unioning their
`context_files`, and carrying at most one classified `regression_from` per
distinct culprit of an attributable finding. Findings sharing a culprit stay
listed in the description; when their nature or escape classifications differ,
the description states those differences and the single link is classified
`unclassified`. The run also still attaches `sweep-cursor.json` with
the pinned SHA, and its `skip_if_unchanged` gate (§4b) is unchanged, so the
scheduler still skips a tick on a quiet tree. At two modules per fired
six-hourly run, a tree of about 55 modules is covered in about a week of
fired runs.

`full-code-review` is the **on-demand snapshot** review, not a scheduled one.
It ships `enabled: false` and is meant to be run by a manual mint
(`orbit auto-task mint full-code-review`, §5b) — for example before a release
or for a newly onboarded repository — even though the definition carries a
cron expression for an operator who chooses otherwise. A scheduled full
review is deliberately not the steady state: one run fans the whole tree out
as one area chore per 25,000-line area in a single mint (about 55 area chores
on a 1.3M-line tree), which floods the backlog, while the `code-review`
rotation already provides steady whole-tree coverage a little at a time. The
coordinator therefore files at most 24 area chores per run, hardest areas and
least recently reviewed first, and records the remainder as `deferred` for the
next run: runs that filed 48 to 71 areas at once had about half archived
unread, while runs of 9 to 11 completed every area. The snapshot stays available for the moments a complete, single-SHA reading of
the entire tree is worth that fan-out.

### 4e. `comment-hygiene`: the doc-duties ledger over code comments

`comment-hygiene` is the daily comment counterpart of `doc-duties`: disabled
by default, `low` complexity, tagged `comment-hygiene`, and shipped in
`DEFAULT_AUTO_TASK_FILES` beside the other defaults. Each run checks at most
six tracked source files and about 1,500 lines against a generic,
language-agnostic comment standard stated in its body (comments say why, doc
comments state the contract, no history narration or commented-out code, no
ownerless TODOs, escape hatches state their reason, stale comments are bugs,
density stays low). A workspace sharpens that standard through a
`comment-hygiene` tag instruction (`[workflow.tag_instructions.comment-hygiene]`);
the shipped body stays project- and language-agnostic. Fixes are ordered
contradicting comments, history narration, restating comments, then the rest.

It reuses the `doc-duties` ledger scheme rather than inventing a second one:
each run attaches `comment-hygiene-ledger.json` (`schema_version` 2) with one
row per selected file and a cumulative `state` map carrying each path's two
most recent attempts forward, read back through the same newest-ledger
sequence. Two differences follow from the subject matter. Each row also
records `checked_through`, the commit the check covered, and a file unchanged
since its last `clean`/`fixed` check is not a candidate — a comment mostly
goes stale when its own file changes. Selection is therefore files changed
since their last check (oldest check first), then never-checked files (oldest
git date first), ties by path; a missing or unreadable ledger, including a
predecessor read the run's tool scope refuses, is stated explicitly instead
of falling back to prose. Outcomes are the same `clean`/`fixed`/`partial`/`skipped`;
a file over 800 lines is taken alone or as recorded line ranges and is not
`clean` until every range is checked; two `skipped`/`partial` outcomes in a
row hold the file back for a dedicated task (`doc-duties` applies the same
hold to documents); and a clean batch is a
successful no-diff run. The ledger is attached on every run, including
all-skipped ones. Carry-forward across real instances is confirmed
post-deploy on the owner host, from the second minted instance's `state`;
the definition itself is proven by loading and seeding it through the
existing loader.

Only the rolling run writes ledger rows and it never selects a held path, so
the escalation task's completion releases the hold, for both definitions. A
`done` task tagged `<definition>-escalation` that names `file:<path>` releases
it when its `created_at` is at or after the newest row's `attempted_at`, and no
second escalation is filed for those rows. The creation time is used because it
never moves, and an escalation is filed after the rows it answers. A released
path that is `skipped` or `partial` again, even on the same day, is held again.
A row without `attempted_at` carries only `attempted_on`, so it is compared by
date and a same-day escalation releases it.

Unlike `doc-duties`, which locks `dir:docs` plus the tracked top-level
`README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `SECURITY.md`, `ARCHITECTURE.md`
and `RELEASING.md` and keeps that bound through task-pilot
preparation (the worker selects the batch inside it, and the pilot does
not name a document the brief excludes), `comment-hygiene` declares no
`context_files` and mints as `proposed`: a selector-free instance is not a
backlog drain candidate, so it never becomes the unknown-footprint
whole-tree holder that stalls unrelated editing work, with or without a
pilot. Batch selection is pre-admission preparation — `prepare_task_pilot` computes
the bounded deterministic batch against the pinned source revision, carried
ledgers and open-task footprints (`comment_hygiene_batch` /
`partition.comment_hygiene_batches`), the task pilot verifies repository-guide
exclusions against that bounded candidate list without guessing or sampling
(and an operator preparing by hand follows the same steps), `apply_task_pilot_results`
enforces the ordering, cap and hold contract and persists exactly the selected
`file:` selectors, and only then is the task approved to `backlog`. A completed
predecessor whose artifact manifest lists no `comment-hygiene-ledger.json` is
skipped and recorded in `ledger.notes` when an older readable ledger resolves
the carried state; preparation returns `status: "hold"` with empty selectors and
empty ranked candidates (and apply refuses provisional selectors and persists an
honest `footprint_unresolved` hold) when the task or open-task listing is
unavailable or truncated, when an open task selector is unparseable, when a
scanned predecessor's manifest or listed ledger is unreadable, malformed or
unsupported, when completed predecessors exist but no predecessor ledger can be
read at all within the 60-task window, or when more than 60 predecessors lack a
`schema_version` 2 ledger in the window. That write precedes any
execution claim, so the route never
depends on a scope update a protecting claim refuses or on
`context_files_added` returned after editing; in claimed mode the
selectors simply travel with the owner-prepared task. Without preparation
the instance waits in `proposed`. Files in the footprint of an open or
in-progress task are skipped during selection. The executing run reads the
prepared selectors back with `orbit.task.show`, quotes them in the
execution summary, edits only files they name (dropping one as `skipped`
is safe; adding one is not), and edits nothing if it was admitted without
preparation. The diff is comment-only: everything
outside comments and doc comments stays byte-identical, confirmed before
handoff by hunk inspection and the repository's normal validation (or a
comment-stripped comparison where the language tooling offers one). A stale
comment that reveals a real code defect is filed as a deduplicated task —
at most two per run, `spawned_from` the hygiene task — never fixed in place,
so each delivery stays a trivially reviewable comment-only change through
normal validation and CI.

### 4f. Former defaults kept workspace-local

`design-sync`, `workflow-health-audit` and six other former defaults are no
longer shipped: they were demoted for unproven yield, and a workspace's
existing copy is kept as a workspace-local definition
([overview](1_overview.md#demoted-defaults)). Their design lives with the
workspaces that keep them.

## 5. CRUD surfaces

`crud.rs` is the single choke point behind both the CLI (`orbit auto-task
add/list/show/update/toggle`) and the registry tools (`orbit.auto_task.*`). Add
checks for duplicate names, clears stale settings, and writes the definition
under the cursor sidecar lock shared with the other writers. A settings failure
leaves no definition behind, so the same add can be retried after repair.
Update patches present fields (on a managed shipped
default, settings fields go to the settings table, §5c); toggle (the CLI command,
or `orbit.auto_task` action `update` with `enabled`) flips `enabled`
(disabling pauses and preserves; removal is `delete`, below). Update and
toggle re-read the definition and write it while holding the cursor sidecar
lock (without loading the cursor, so a malformed cursor cannot block the
kill-switch). Scheduler admission revalidates under the same lock, and
concurrent edits each patch the latest committed definition instead of
overwriting one another. CLI template flags are passed as a per-field patch
and merged only after the lock is acquired, so unnamed fields retain edits
committed while the command was waiting. The registry tool's `template`
object remains a full replacement: omitted fields take the template defaults,
including clearing optional crew and complexity. Both surfaces validate the schedule
(cron parse / interval from 1 through 525,600 minutes / delivery-trigger validation)
and crew at write time, so a bad definition is never
persisted. Successful writes replace the target atomically; a staging or rename
failure leaves the previous definition bytes intact. In a primary checkout the
local and shared roots are identical, preserving the operator-facing path.

On a review Orbit ships, a caller without operator authority may only tighten
it: switch it on, run it more often, or append every paragraph or criterion of
the bundled body that the definition omits, in bundled order. Every other edit, adding a
definition under its name, deleting it, and waiving a failed delivery batch need
operator authority (`orbit.auto_task.stop_review`). A definition is a shipped review when
its bundled body carries a template tag ending in `code-review` or
`security-review`; an edited local copy does not change that. A call that names
an agent or model is not an operator's, and neither is one from a confined
process.

`review_stop.rs` judges an update against the definition it replaces, under the
cursor lock. Any field other than the three changes above must not move.
`runs_more_often` (`orbit-automation`, `auto_tasks/frequency.rs`) decides "more
often", and answers no whenever it cannot prove it:

| Trigger | More often only when |
|---|---|
| Interval | the interval is shorter |
| Delivery | the threshold is lower and every other trigger field is unchanged |
| Cron | every time and date of the old expression is one of the new, and the new adds a run |

The `when:` guard must not change, and no other kind of trigger is compared. A
cron with one fixed daily time and any other cron cannot be compared, because
the two treat daylight-saving transitions differently.

`delete.rs` owns removal (`orbit auto-task remove`; there is no MCP delete).
Delete refuses while a minted task is open unless forced. Under the cursor
lock it removes the definition and its cursor, then tears a delivery consumer
down through the audited reset, and writes an audit event. Deleting a shipped
default also records it under `optedOut` in the auto-task managed-asset
manifest. Reconciliation then leaves it absent and doctor does not report it
missing. `orbit auto-task restore` writes the shipped content back and clears
the opt-out under the same cursor lock, from the existence check through the
manifest update and definition write. Restore clears stale settings and updates
the manifest before publishing the definition, so a manifest failure leaves the
name available for retry. The opt-out and cursor removal come before
the reset because they can be undone: a failed delete puts the definition,
cursor and manifest back.
The reset cannot be, so a ref release failing after it leaves only that
audited reset applied.

Reset resolves the configured branch remotely first, retaining its local head
before fetching so preview, applied reset and forced deletion can recover even
when origin consumes the entire source deadline. A successful fetch still wins,
including when there is no local branch. Pin inspection and release use a fresh
bounded local source pass, as does deletion's final pin cleanup, so a spent
fetch budget cannot prevent audited teardown.

`list` is fail-closed-aware. The loader collects a per-file `AutoTaskLoadError`
for every definition it rejects, and after [ORB-10800] those errors are no longer
discarded: each is logged, and `list` errors outright only when *nothing* loaded,
so one malformed file cannot hide the definitions that still work. A definition
that silently stopped firing is discoverable as a `faulty` row on the
`orbit doctor` artifacts surface rather than only via the one command that
happens to touch it.

The CLI's `auto-task add` and `auto-task update` accept `--complexity
<low|medium|hard|xhard>`. Registry-tool callers supply the same optional field inside
the template object. Add, update, YAML persistence, list/show, and mint all use
the shared typed template, so an explicit value round-trips without a separate
projection or default. Omitting the field remains supported for compatible
custom and legacy definitions.

### 5a. Managed seeding

Default definitions are seeded manifest-aware after [ORB-10800] / [All five definition-artifact kinds carry managed provenance, and doctor reports it](../activity-job/4_decisions.md#all-five-definition-artifact-kinds-carry-managed-provenance-and-doctor-reports-it):
`.orbit/auto_tasks/` carries a `.orbit-managed-assets.json` recording the digest
Orbit wrote for each shipped default, so a default dropped from a later release
can be retired by content provenance instead of remaining loadable forever.
Seeding still never overwrites an existing definition, and an operator-edited
default is preserved under `.retired-managed/auto_tasks/` rather than deleted.

Workspace sync, workspace initialization and create-only seeding hold the
workspace cursor sidecar for the complete auto-task manifest
read/materialize/write transaction. Delete holds it through definition removal,
opt-out persistence and any rollback; restore holds it through clearing the
opt-out. These operations therefore cannot overwrite each other's manifest
snapshots or recreate a concurrently deleted shipped default. Read-only sync
checks remain lock-free and may report a concurrent operation's earlier state.

A workspace definition that existed before a default of the same name shipped
(Orbit's own `qa-full-sweep` predates the generic default) has no recorded
digest. Sync preserves it in place byte for byte, records no provenance for
it, and warns on each run that it occupies the bundled default's name; it is
never retired, because retirement only considers names the previous manifest
recorded. It stays the active definition and reports `body: forked` against
the bundled body, so the settings-only fork migration leaves it alone too.

A default demoted for unproven yield (`orbit_config::DEMOTED_DEFAULT_AUTO_TASKS`)
is not retired. Before reconciliation, `auto_task::demoted` drops each demoted
name from the manifest and reports one `migrated` action, so reconciliation sees
no recorded digest and leaves the file in place; the settings-table entry, which
the loader applies by name, keeps applying. Create-only seeding releases
nothing, `--check` reports the release without writing, and doctor's deprecated
check and `--fix-stale-artifacts` skip those names while the manifest still
records them. A compile-time assertion keeps the demoted list disjoint from the
shipped and retired lists.

### 5c. Operator settings over bundled bodies

A shipped default's YAML is its *body*; `orbit workspace sync` refreshes it
only while its bytes match the recorded digest. The fields an operator is meant
to tune are kept out of the body, in one settings table beside the definitions:
`.orbit/auto_tasks/.orbit-auto-task-settings.json` (JSON, so discovery never
loads it as a definition), keyed by definition name
(`orbit_automation::auto_tasks::settings`). Settings fields are `enabled`,
`schedule`, `dedupe`, and the template's `crew`, `priority`, `complexity` and
tag additions (tags appended after the body's own); each entry also carries the
edit's `updated_by`/`updated_at`. The loader applies an entry over its body, so
the scheduler, admission revalidation, mint, list, show and doctor all see the
same effective definition. An unreadable settings table fails every definition
closed, since any of them may carry settings.

`update` and `toggle` on a shipped default whose body is still managed (file
digest equals the manifest's) write only the settings table when the edited
definition differs from the body in settings fields alone, so the body keeps
refreshing and the settings keep applying. A body edit — description, title,
criteria, required tools, context files, removing a body tag, clearing a crew or
complexity — forks the file as before: the whole effective definition is
written to the YAML and its settings entry is dropped, so the fork alone is
authoritative. On that transition for a shipped default that `seeding.auto_tasks`
includes (not on a settings-only edit, not on a further edit of an
already-forked definition, and not for a demoted default),
`orbit auto-task update` and `orbit.auto_task` action `update` report the fork
in CLI text and as a typed `forked` JSON object carrying `fields` (the edited
body fields), `effect` (future Orbit releases no longer update this
definition), and `restore_command`
(`orbit auto-task remove <name> && orbit auto-task restore <name>`, quoted when
needed). When `seeding.auto_tasks` excludes the shipped default or the workspace
seeding policy cannot be read, both surfaces omit the `forked` notice and
`restore_command` (the edit itself still forks), avoiding a restore command
that would be refused or may not run. Every later edit of a fork or
user-authored definition writes
its file. `delete` and `restore` drop the entry, as does `add` for a reused name.
`orbit auto-task show` reports `layering.body` (`managed`, `forked`,
`user_authored`), the stored `layering.settings`, and for a fork its
`forked_fields` and `settings_fields`.

`orbit workspace sync` migrates a fork of a shipped default whose differences
from the current or a previously shipped body are only settings fields
(ignoring `created_*` and `updated_*`): it writes those fields into the settings table, restores the
bundled body, and records its digest (`migrated`). A fork with any body edit is
preserved, and so is one carrying a YAML comment the matching shipped body lacks
(body field `comments`): no settings entry can hold the operator's note.
`orbit doctor`'s `artifacts-auto-tasks` row reports a settings-only
fork as `stale` with `orbit workspace sync` as its remedy, and a body fork as
`forked` naming the differing body and settings fields; neither remedy moves
or renames the file.

Previously shipped bodies are recognized by the per-default canonical SHA-256
digests compiled from [body-history.json](../../../crates/orbit-core/assets/auto_tasks/body-history.json).
This works even when a checkout's managed manifest no longer records the old
bytes. A digest covers the parsed definition with settings and edit stamps
removed; JSON keys are sorted, `template.required_tools` is sorted and
deduplicated by exact tool name as in the Rust deserializer, and
`skip_if_unchanged.ref` uses the bundled base-branch placeholder after workspace
rendering (including the historical
hardcoded `agent-main`). Each history entry also
records its source revision, the original settings and body tags,
and its `#` lines. The original tags, crew and complexity distinguish body
edits from upstream changes; tag removal, clearing a shipped crew or complexity,
and added notes remain body edits. A historical copy's shipped `crew: system`, retired with the system lane [ORB-15663], is an upstream change: migration drops it rather than carrying it into the settings table, so the template draws from its complexity pool; an explicit settings-table crew still wins. Existing settings-table overrides take
precedence and keep their edit stamp. A recognized historical copy upgrades
to the current bundled body, and doctor calls it a **stale shipped body (will
upgrade on sync)** rather than a body fork.

Representable settings differences are measured against the current default,
preserving the copy's effective values even when an older release also used
those values as defaults. Body fields newly introduced upstream still arrive
with the current body, including tags or a previously absent complexity.

In the same change that edits a bundled body, run
`python3 scripts/assets/update-auto-task-body-history.py` (requires PyYAML) and commit
the resulting history together with that edit: the edit supersedes the landed
body, and the script records a body once it is superseded, so the superseded
landed body belongs in the history in that same change.
The script scans the first-parent history of the integration branch, limited to
revisions that are ancestors of HEAD, so task-branch commits never count and a
base merge counts however many commits follow it. Without an integration ref it
scans HEAD's first-parent history, plus each parent's at a merge head. It
recomputes existing records from their source revisions
(or intact saved source fixtures in shallow clones), and never records uncommitted
asset edits. An existing pre-squash revision stays recorded when its body also
appears in that history; an available draft with an unlanded body is removed.
When a fixture substitutes a removed corpus path, a shallow checkout retains the
original recorded metadata instead; `substituted.json` identifies those fixtures,
since a literal placeholder can also be part of an intact source. It also
regenerates the CLI history source fixtures and substitution metadata; commit
all generated files together. Run
`python3 scripts/assets/update-auto-task-body-history.py --check` to verify the history
and fixtures without changing them. Revisions absent from a shallow checkout
are verified from intact saved source fixtures; available revisions are still
recomputed from Git history. For substituted fixtures, the original digest cannot
be reconstructed: shallow check accepts the record, fixture and substitution
marker only when they match an available committed integration ref, or HEAD if
no integration ref exists. A substituted revision the snapshot records and the
checkout lacks must keep all three in the candidate; removing any fails. Each baseline ref is resolved to one commit before its
three files are read, so a ref that advances mid-check cannot mix snapshots. This
verifies candidate changes against that snapshot, not the snapshot's historical
correctness. If they differ or no snapshot is
available, the diagnostic names the historical revision to fetch; full history
is needed to independently verify substituted metadata, including changes already
committed in the baseline. `make ci-guards` runs this check through
`scripts/ci/ci-guardrails.sh --static`, so it catches stale history before handoff.
Hosted CI runs the same check through one of two routes by change scope: the
`CI guardrails` job runs `scripts/ci/ci-guardrails.sh --guards-core` for code
changes, and the `Docs guards` job runs `--static` for docs-only changes. Both
checkouts fetch full history (`fetch-depth: 0`), which lets the check recompute
all available first-parent revisions. Both routes need PyYAML; the script's
preflight stops before Cargo or any repository guard when it is missing. On a
code change the required Check / Clippy / Test job waits for `CI guardrails`,
so a failure still fails that required check; on a docs-only change the
`Docs guards` job runs in its place. Every superseded
first-parent body must be recorded, including
the last landed body when the checkout contains an uncommitted successor.
Current bodies are compared directly and need no history entry until they
become historical. The CLI regression exercises representative shipped bodies
through workspace sync, including a settings-edited doc-duties copy, without
needing Git history.
The fingerprint format follows the v1 definition's serde defaults; update the
generator together with any schema change. Unrecognized bodies are preserved
conservatively; the manifest's exact-byte provenance behavior is unchanged.

Apply-mode migration holds the same workspace auto-task cursor sidecar lock as
CRUD from the settings-table load through the table write, body restoration and
digest update and the subsequent managed reconciliation, with one acquisition
covering both operations. A concurrent toggle or update therefore commits before
migration loads its settings, or after migration completes; neither its entry nor its
body edit can be overwritten by migration's stale view. Check mode reports
without taking the write lock, and create-only seeding does not migrate forks.

## 5b. Manual mint — `mint` (ORB-10439, renamed by ORB-10446)

`orbit auto-task mint <name>` mints one task from a definition on demand, so
a new or edited definition can be exercised without waiting for its slot (weekly
definitions otherwise cost a week per typo). It lives on `crud.rs` alongside the
other verbs and delegates to `scheduler::mint_task` — the scheduler's mint path
is already separable from due-math (it needs only the definition), so there is
exactly one template→task mapping and a manually minted task is field-for-field
identical to a fired one: same field mapping, same `[auto-task] ` title
convention, same `auto-task:<name>` tag, same `system_created` marker, same
template-supplied status.
It also carries the template's explicit complexity; a template that omits the
field receives the compatibility fallback `unassessed` at this one mapping.

The CLI, plain MCP, acknowledged MCP and dashboard mints share one admission
operation, `auto_task_mint_command` in `app/auto_task/mint.rs`. The CLI and plain
MCP mint unconditionally and need no acknowledgement. An MCP call that sends
`acknowledge_unconditional`, and the dashboard, require it; `false` is refused with
a typed refusal. Inside the operation, a replica's checkout-role refusal runs
before the acknowledgement check. The dashboard HTTP handler checks the
acknowledgement before it submits the write, so an unacknowledged dashboard mint on
a replica gets the acknowledgement refusal, not the owner-machine guidance. The
operation then calls `crud::auto_task_mint`, so the mapping above stays the only
template→task path [ORB-33726]. The operation returns an `AutoTaskMintReport`; each
surface then builds its receipt with `project_auto_task_mint_receipt` in the same
module.

Title provenance is enforced by `app::task::add_task_with_options`, the
shared creation boundary used by CLI, MCP, dashboard, scheduler, and internal
callers. An `auto-task:<name>` tag maps to `[auto-task] ` and takes precedence
for scheduler-minted parent tasks. Otherwise finding tags use this fixed,
input-order-independent precedence: `qa-sweep`, `security-review`,
`code-review`, then `friction-curation`. The selected prefix is idempotent.

The mint is **unconditional**. It ignores schedule due-math, `dedupe`, and
`enabled`, and it neither reads nor writes the host-local cursor — an operator
naming a definition explicitly means it, and a manual mint must not perturb
scheduler state. Lookup and task creation share that cursor's lock with
deletion and scheduler admission. The definition is read again under the lock:
a delete that wins removes the file before a task exists, and a mint that wins
is an open task by the time a non-force delete checks. The lock is not a
cursor save, so the cursor bytes stay identical, including when no cursor file
exists. Unknown names fail loudly (`InvalidInput` naming the
definition), so the CLI exits non-zero rather than silently no-op'ing. Mint
loads that definition through the confined show lookup above, so an escaped
name or a symlinked definition is the same `InvalidInput` and creates no task.
A regular in-scope definition remains mintable with those scheduling gates
ignored.

Deliberately rejected:

- **A mint-local mint implementation.** A second template→task mapping
  would drift from the scheduler's, and the provenance parity that makes the
  feature worth having is precisely what drift destroys.
- **Honoring `enabled`/`dedupe`/due-math.** That makes `mint` a "run the
  scheduler early" button, which `orbit clock tick` already is. The gap being
  closed is *manual mint*, not *early fire*.
- **Advancing the cursor.** It would consume a real scheduled slot, silently
  cancelling the next automatic fire.
- **`--dry-run` / `--force` flags.** `--force` has nothing to override — the mint
  is already unconditional — and `--dry-run` would only re-print the template
  that `auto-task show` already renders. The surface is `<name>` plus `--json`,
  matching the sibling subcommands.

One consequence follows from parity and is intended: because a manually minted task
carries the provenance tag, an open one is visible to `skip_if_open` on the next
scheduler pass and defers that fire, exactly as an open fired instance does. The
cursor does not advance, so the deferred occurrence fires once when the queue
drains. This is the behavior the hand-copy workaround could not provide.

Advertisement follows who does the work [ORB-10798]. Reading the definitions
(`list`), minting one on demand (`orbit.auto_task` action `mint`), and host-brokered
edits (`add`, and `update`, which also enables or disables a definition) are
registered at `McpToolScope::WorkspaceRequired`. `show` is `register_inactive`,
reachable through `orbit auto-task show` but absent from MCP `tools/list`, where
`list` with `name` reads one full definition;
`toggle`, `delete`, and `restore` are CLI subcommands with no registered tool. The MCP tool is a thin
adapter over the same `auto_task_mint`, so the mint stays unconditional and
cursor-neutral on every surface.

## 5c. Dashboard Operations surface [ORB-10876]

The dashboard Automation tab (`#operations`) exposes the same CRUD/mint runtime rather than a
second scheduler. `#operations/auto-tasks` lists the selected workspace's
definitions (name, enabled, schedule, template summary including complexity,
dedupe, last scheduler evaluation, last minted task id, and a structured
next-evaluation state). Next evaluation is the schedule's next occurrence (§2b) computed by
the scheduler's own arithmetic, never catch-up eligibility: a definition owed
a make-up fire still shows the upcoming slot, not the owed one. It is also
never an unqualified future timestamp: disabled rows show `Disabled` (a
theoretical slot is labeled hypothetical), delivery rows show
waiting-for-deliveries, a missing cursor is never observed, and inspect
failures are unavailable. Last scheduler evaluation is the host-local
cursor; last minted task is the newest tagged instance and is labeled a
manual mint when the two ids differ. Grouping, the enabled count, row state
and the switch follow `effective_enabled`, falling back to the raw `enabled`
flag when a payload omits it. Enable/disable posts that raw flag as
`expected_enabled` and the opposite of the effective state as `enabled`.
Compare-and-swap stays on the raw flag. The handler runs the observed
profile of the shared `auto_task_toggle_command`, which treats the definition
as already in the requested state only when that matches the effective switch,
so Disable on a legacy-enabled consumer (raw flag still false) reaches the
write and the operator stamp clears the legacy enablement. The governed dashboard operation is `auto_task.toggle`, with a
dashboard-operations audit row. `Mint now` calls
`auto_task_mint` after the operator acknowledges the unconditional warning
(`acknowledge_unconditional: true`); the request is refused without that
disclosure. All-workspace and inactive/unknown workspace selections stay
read-only. Refresh and hash navigation only GET — they never replay a toggle
or mint.

**Create** opens a form for the selected workspace. It takes a name,
description, schedule and task template, with optional template settings
and dedupe under Advanced options. Enabled starts off. On refusal the
form keeps the draft and shows the command's error. On success it closes
and filters the refreshed list to the new definition.

`POST /api/auto-tasks/create` accepts the structured add fields `name`,
`description`, `schedule`, `template`, `granted_tools` and `dedupe`,
plus the initial `enabled` flag. Omit `enabled` to use the CLI defaults.
The form sends the flag explicitly so creation is one write under the
cursor lock. The route shares validation and persistence with
`orbit auto-task add`, returns the created definition with HTTP 201 and
audits the operation as `auto_task.create`. The audit records the target,
the requested enabled state and a digest of the structured add fields.

**Delete** removes one definition with `POST /api/auto-tasks/delete`, a body of
`name`, an optional `reason` and an optional `force` flag, scoped to the selected
workspace. The governed operation is `auto_task.delete`, operator-only like the
other auto-task writes; the row's Delete button is disabled with the
`auto_task_delete` capability's reason when that decision is refused. Core removes
the definition file, its scheduler cursor and, for a delivery trigger, the consumer
state its audited reset owns. Deleting a shipped default's name also records a
managed-asset opt-out, so `orbit workspace init --force` and `orbit workspace sync`
do not reseed it; the success message then says the shipped default will not be
reseeded. While a task minted from the definition is still open, the delete returns
`409` with `code: "open_minted_tasks"` and an `open_tasks` list of those task ids,
and it removes nothing. The confirmation names those tasks as links and offers
**Delete anyway**, which posts the same request with `force: true`; the open tasks
stay open. A refused delete changes nothing. A failure before the delivery consumer
reset restores the definition, cursor and opt-out; the reset runs last and is not
undone, so a failure after it leaves the reset applied under its own audit record.
Every attempt writes a dashboard-operations audit row for `auto_task.delete` that
records the reason and force flag the request sent. The row is `denied` when operator
authority is missing, `failure` for a core refusal (including the 409, whose message
it keeps), and `success` otherwise.

The dashboard's `GET /api/auto-tasks` lists task metadata once per request,
after one index freshness pass, selecting from the index only the tasks that
carry a listed definition's provenance tag, and groups them by that tag. It
reads no task bodies, and no envelopes of other tasks, on the indexed path, and
uses each group's newest instance for `last_minted_*`.
Both duplicate flags use the scheduler's shared listed-set rule: done,
archived, rejected and someday instances do not count as open. Delivery-schedule
automation diagnostics reuse the same open-instance result. The projection is
recomputed on each request; it does not cache instance state.
Each HTTP definition row carries `orbit_default`, true when the name is in
`orbit_config::SHIPPED_DEFAULT_AUTO_TASKS`. The dashboard shows it as an
"Orbit default" badge in the definition's chip row; an operator's edit to a
default keeps the badge, because seeding keys shipped defaults by name.

`GET /api/auto-tasks` returns separate `capabilities` decisions for
`auto_task_create`, `auto_task_toggle`, `auto_task_mint`, `auto_task_schedule`
and `auto_task_delete`.
Each decision uses the same governed operation as its POST endpoint
(`auto_task.create`, `auto_task.toggle`, `auto_task.mint`, `auto_task.set_schedule` and
`auto_task.delete`); no client-side grant is inferred from another action. All
five currently require operator authority, while bounded-window submission has a
separate policy. Routine toggle and the clock capabilities are on the routines
list response instead. The legacy `controls_authorized` field remains for existing
API consumers and still answers only for toggle and mint.

`POST /api/auto-tasks/schedule` decodes the body, binds the trusted caller and
runs the observed profile of the shared `auto_task_schedule_command`;
operation auditing follows the command's outcome. An authorization denial is
audited separately before the command runs. The command owns the rest: a
missing definition is a 404 `auto_task_not_found`, a schedule that differs
from `expected_schedule` is a 409 `stale_auto_task_schedule` carrying
`actual_schedule`, and a request the stored schedule already satisfies answers
`changed: false`; none of those validates, writes, stamps or audits. A read
error likewise returns without an operation audit. Only a real change reaches
the write, which rejects retired coverage, rechecks `expected_schedule` under
the cursor lock (a later mismatch is an ordinary control error, not the 409),
validates and stamps; the route then audits the written change, and audits a
write error with its failure message before returning the control error. The
ordinary `update` tool runs the unconditional profile steps inside
its single locked edit, so a schedule combined with other fields is still one
write and always validates and stamps.

One session-access explanation appears above Operations. Dashboard authority
comes from the **server's `--operator` flag**, not from opening a browser or
terminal, and not from the server's own terminal or `ORBIT_OPERATOR`
([ORB-23047]). For deliberate operator access, restart the server with
`orbit web serve --operator`, preserving its existing root, port, and
workspace options, then reload the page. No dashboard button grants authority.
Unavailable actions retain a keyboard-focusable explanation, including host
and workspace restrictions.

Toggle and mint controls remain pending through server readback. Failures stay
inline; mint success links to the created task in its originating workspace
and never dispatches delivery. The confirmation warns when an open duplicate
exists and preserves unconditional manual-mint semantics. Workspace changes
invalidate old controls, list responses, and feedback, including switching
away and back while a request is pending. The in-flight guard survives that
switch until the request settles; it is a UI duplicate-click guard, not a
server-side idempotency promise for manual mint. A failed readback preserves
the successful action result and task link, so a refresh failure does not
invite another mint.

Rust API tests exercise the canonical handlers and persisted state.

## 6. Concerns & Honest Limitations

The seeded `qa-sweep` definition is disabled by default. When enabled, its
`50 * * * *` cron mints a backlog task from the medium complexity pool at minute 50 each hour,
dedupes while one remains open, and asks the executor to validate recent changes
hands-on and file real findings through Orbit. Its `no-diff-expected` tag lets workflow handoff succeed when the
validation correctly produces only task-side effects.

The workspace-local `model-price-audit` definition (ORB-10583) is an enabled
weekly report-only consumer: it runs Monday at 06:00 in the host-local timezone,
uses `skip_if_open`, mints a backlog chore with its configured crew, and carries
`model-price-audit`, `pricing`, and `no-diff-expected`. Its template compares
exact `InvocationRecord.model` strings and every current price-table row against
authoritative provider pricing/model/cache documentation. It records source
URLs, retrieval timestamps, rates, units, tiers, and effective boundaries; it
never edits pricing. A proven material drift may produce at most one deduplicated
proposed remediation task for normal human review, while unavailable,
contradictory, or ambiguous official evidence produces a report without a
remediation task. No routine or portable seeded default is added for this
workspace-local definition.

Operators may inspect it with `orbit auto-task show model-price-audit --json` and
use scheduler dry-run inspection before the weekly slot. The generated task's
`execution_summary` is the audit report and must include observed models,
checked sources, and effective periods when the table is
accurate.

- **Definitions are not full-text indexed.** Auto-task YAML is not in a
  SQLite/search index; discovery is a directory scan. Acceptable
  at the expected cardinality (a handful of chores per workspace).
- **Workspace-local definitions, host-wide tick.** The scheduler loads definitions
  from the current runtime's workspace. The host tick evaluates auto-task
  definitions in every registered owner checkout after routine evaluation and
  under the host sweep lock; each checkout uses its own task store and cursor.
- **Repo-global chores run once per owner.** Everything the
  scheduler touches is host-local, so N owner checkouts of one repository are N
  independent schedules by design. A definition whose effect lands on the shared
  remote (a dependency bump, a release chore) is minted by each owner's clock;
  `skip_if_open` sees only the local store and cannot dedupe that. Such a
  definition must dedupe against the remote itself or must not ship as an
  embedded default.
- **Description secrets are not redacted** in the definition YAML (task creation
  still redacts when minting). Definitions are operator-authored, so this is
  low-risk, but not zero.

## Task References

- [ORB-11315] — proposes shared state-driven triggers and durable coverage semantics.
- [ORB-11330] — implements delivery-trigger consumers on the sweep clock with
  durable batches and coverage checkpoints.
- [ORB-11331] — implements bounded state-preparation consumers with Store
  checkpoints.
- [ORB-13422] — confines auto-task show and mint to the definition path.

- [ORB-10876] — dashboard Operations inspection, toggle, and manual mint.
- [ORB-10800] — doctor check for stale, deprecated and faulty definition
  artifacts plus `--fix-stale-artifacts`.
- [ORB-10149] — Auto-task primitive.
- [ORB-10439] — on-demand manual mint (renamed to `orbit auto-task mint <name>` by ORB-10446).
- [ORB-10446] — renamed `orbit auto-task generate` to `orbit auto-task mint`.
- [ORB-10441] — mint-time visible title provenance.
- [ORB-10472] — worktree-local, atomic definition refresh.
- [ORB-10583] — workspace-local weekly official model-price audit definition.
- [ORB-10798] — narrowed the auto-task MCP surface to list and mint.
- [ORB-11095] — centralized tag-derived title provenance and the canonical
  `code-review` auto-task name.
- [ORB-15663] — retired the system lane: system work routes through the
  complexity pools instead.
- [ORB-19112] — `orbit.auto_task` action `list` reports each definition's last fire.
- [ORB-19122] — delivery auto-tasks report their actual last fire.
- [ORB-19131] — keeps the delivery `last_fire` visible while a retry backs off.
- [ORB-11730] — made auto-task slot minting concurrency-safe and preserved
  corrupt cursor evidence.
- [ORB-12665] — made writable auto-task CRUD in a managed worktree write
  definition YAML to the worktree's local root.
- [ORB-12698] — skipped minting the periodic code-review and qa-sweep tasks
  when nothing changed since the last completed sweep.
- [ORB-15327] — shipped the generic `qa-full-sweep` default auto-task.
- [ORB-20704] — demoted eight unproven defaults and made proven yield the
  condition for shipping a default.
- [ORB-23047] — made dashboard operator authority the server's `--operator` flag, not the browser, the server terminal, or `ORBIT_OPERATOR`.
- [ORB-28151] — dropped footprint anchors provably absent from the target checkout at mint time, so doc-duties stops minting a selector for a missing file.
- [ORB-33726] — shared manual-mint admission and receipt across the surfaces in `app/auto_task/mint.rs`.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
