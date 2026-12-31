# Auto-tasks: seeded definitions, audits and promotion

## Contents

- [Seeded definitions: audits and health](#seeded-definitions-audits-and-health)
- [Shipped defaults are promoted on proven yield](#shipped-defaults-are-promoted-on-proven-yield)

## Seeded definitions: audits and health

- **`architecture-audit`** (`hard`) — every 14 days. Audits the package and
  module dependency graph, from the ecosystem's metadata tool or an import scan
  (method named in the run summary): cycles, including up-calls hidden in
  behavior attached to another module's shared type; distributed types;
  public-surface width; concept placement; sizes with rebuild reach. All go in
  an `architecture.json` artifact carried between passes, plus one scored area
  read in full.

  Layering is judged against the repository's documented architecture if any;
  otherwise the run reports the layers it inferred and files only true cycles
  and up-calls, never layering-drift tasks. A split, merge or move candidate
  resting on unmeasured numbers is filed first as a `no-diff-expected`
  measurement task with a go/no-go, then as a restructuring task depending on
  it.

  At most 3 `proposed` improvement tasks per run plus measurement
  prerequisites, each with `context_files` and a `spawned_from` relation to the
  minted chore. The chore is tagged `no-diff-expected` and never builds or runs
  tests.
- **`escape-to-guard`** (`medium`) — weekly. Classifies `unclassified` and
  absent regression escapes from the regression task and the culprit's landed
  diff, recording each through the supported `orbit.task.update` relations write
  (or in its artifact plus one deduplicated gap task when that write cannot
  change an existing link).
  - Caps classification at 20 links per run, oldest regression `created_at`
    first, recording the remainder and every attempted link left unsettled by a
    transient failure in `pending_classification` (IDs, reason and count); each
    subsequent run reads the previous artifact, re-verifies its recorded
    classifications by reading the links back, and resumes from
    `pending_classification`.
  - Clusters at most 20 classified links per run (regression task and culprit
    diff), oldest first, recording the rest in `pending_clustering` (IDs,
    layer, reason and count). The next run resumes from that list.

    Cluster rows record `member_links` alongside `regression_ids`; rows lacking
    `member_links` are re-queued instead of guessing culprit pairs. A cluster
    marked `read_settled` is left unread unless a new link shares its nature,
    escape and layer. A partial cluster files no remedy. It files at most 3
    `proposed` remedy tasks for clusters of 3 or more regressions in 30 days.

  Remedies take the highest-reliability expressive rung: mechanical guard in an
  existing gate, in-line hazard comment, nested regular `AGENTS.md` and
  `CLAUDE.md` files (`CLAUDE.md` importing `@AGENTS.md` where the repository
  accepts it; never a symlink), tag instruction, then global instruction, saying
  why each higher rung cannot work.

  Review-instruction remedies remain available for `review_missed`. Rungs 3–5
  and review instructions remove or merge an existing rule with no word-count
  growth per edited file, or leave the choice to the operator; comments are
  exempt.

  Tag remedies explain tag assignment; host-config mapping stays an operator
  step outside acceptance criteria. It proposes no new required status checks,
  merge gates or human-only steps, and never edits guidance.

  Rung tags, structured cluster keys and filing counts let every landed remedy
  be followed up. Each run counts at most 3 earlier remedies and inspects at
  most 20 candidate regression tasks, recording the rest in
  `pending_remedy_counts` (remedy ID, reason, cursor, recurring IDs and count).

  The next run finishes unsettled counts first. Every follow-up row records
  `inspected_through`, including a `count_settled` row: a `(created_at,
  regression_task_id)` pair, `{"exclusive_end":"<end>"}` on a settled row with
  no ledger link in its bounds (legacy settled `null` normalizes to that), or
  `null` when unsettled, empty or before the first in-bounds link.

  A `count_settled` row stays uninspected unless the current bounds
  `[L, min(L + 30 days, current_scan_time))` contain a classified link
  sharing its nature, escape and layer strictly after `inspected_through` (at
  or after `<end>` for `exclusive_end`).

  It also reopens for a link the previous artifact listed in
  `pending_classification` that this run classified to that triple. A link
  at or before the cursor does not reopen it, including one already
  inspected and rejected because the mechanism differed.

  A link past the cursor reopens the row for that link only, and mechanism
  is matched during the inspection. An actionable hold (still in
  `pending_classification` or in this run's classification queue) clears
  `count_settled`, holds the cursor strictly before that link, and
  withholds any verdict. A terminal gap does not.

  That gap is an in-bounds `unclassified` or `absent` link that aged out of
  the 30-day classification window, was already evaluated as `unclassified`,
  or will not be queued again. Record it in `terminal_classification_gaps`,
  leave `verdict` null, and do not pin the cursor or keep the remedy in
  `pending_remedy_counts`.

  Candidates are oldest regression `created_at` first, tie-broken by
  regression task ID. A link the previous artifact listed in
  `pending_classification` is inspected once classified to this triple even
  when its key is at or before the cursor. A partial count gets no
  verdict, and neither does a settled count that records a terminal gap.

  A settled count with no terminal gap is `observing` until 30 days after
  verified delivery, then `effective` for zero recurrences, `partial` for
  fewer than at filing (kept), or `ineffective` for the same or more in
  the first 30 days.

  Ineffective guards compete for strengthening under the normal cap; ineffective
  instructions get deduplicated retirement proposals, at most 3 separately per
  run, with a higher-reliability replacement where possible.

  A run that hits the classification, clustering or remedy-count cap is a
  successful partial pass. Later sections stay inside their own limits. A run
  that finds zero regression links is a successful no-op.

  Each such run, and every run that starts classification, writes and attaches
  schema-version-3 `escape-to-guard.json` (`pending_classification`,
  `pending_clustering`, `pending_remedy_counts`, cluster partial and
  read-settled flags, rungs, rejection reasons, classification counts, landing
  dates, filing and post-landing counts, `inspected_through`, terminal
  classification gaps, verdicts and retirement IDs).

  The version-1 and version-2 artifacts remain comparable (marking missing
  fields unavailable, never zero).

  Legacy review-instruction remedies are included. A workspace with no
  regression links is a successful no-op.
- **`code-health-sweep`** (`hard`) — every 3 days. Discovers languages, source
  roots, gate commands and public surface from tracked files, scans for dead
  code, inventories compatibility paths, and reads one churn-selected area in
  full for duplication, simplification and architectural drift.

  A dead-code candidate is kept only after the macro, string-registry,
  serialization, FFI and reflection routes are checked; a public command-line,
  API, configuration or persisted-format surface is never filed for deletion.
  Compatibility retirement tasks are filed only when the repository documents a
  support window; otherwise the inventory goes in the run summary and nothing
  is filed.

  It does not count lint suppressions (a workspace's own `suppression-ratchet`
  definition owns that, if any). Each run records a `code-health.json` artifact
  carried between passes and files at most 6 `proposed` tasks, each with
  `context_files` and a `spawned_from` relation to the minted chore. The chore
  is tagged `no-diff-expected` and never builds or runs tests.
- **`dependency-freshness`** (`medium`) — monthly. Inventories direct
  dependencies in every detected ecosystem (e.g. `Cargo.toml`/`Cargo.lock`,
  `package.json` with a lockfile, `pyproject.toml`/`uv.lock`, `go.mod`) with
  each ecosystem's outdated, unused and duplicate tooling, recording missing
  tooling as a gap.

  It reports declared and locked versions wherever
  observable, newest versions and behind classifications when tooling reports
  them, measurable usage counts, and reasons for unavailable values or
  unused/duplicate results instead of guessing.

  Dependencies under a security advisory or an open advisory task are
  excluded (security sweeps own them).

  Each run attaches `dependency-freshness.json` diffed against the previous run
  and files at most 3 `proposed` upgrade or removal tasks ranked by how far
  behind × import or call-site usage, each quoting the applicable breaking
  changes from upstream release notes. It never bumps the repository's own
  version, tags or publishes; with no network or registry access it is a
  successful no-op stating why.
- **`path-risk-review`** (`medium`) — every 3 days. Reads codebase analytics for
  paths that keep regressing, land outside their declared footprint, block, get
  rejected or contend for locks, and follows the tasks behind the riskiest.
  - Files at most three `proposed` fixes per run, each tagged `path-risk-review`
    and `no-auto-approve`, each changing a mechanism (a footprint or lock rule,
    a generator check, or splitting a coupling hotspot) rather than patching one
    regression. If every ranking is below `min_support`, the run is a successful
    no-op that reports each ranking's below-support counts and files nothing.
- **`auto-task-yield-review`** (`medium`) — monthly.
  - Reports whether each enabled auto-task definition in this workspace paid for
    itself over 30 days: minted chores by final status, delivered chores and
    no-op successes, cost per run from run evidence (unknown, never zero, when
    missing), tasks filed through `spawned_from` and their outcomes, filed tasks
    that later regressed, duplicate or invalid rejections, landed output per run
    and cost per landed output (counting filed-task landings and delivered
    chores).
  - Each run attaches `auto-task-yield.json` diffed against the previous run and
    files at most 3 `proposed` retuning tasks (cadence, merge, template fix or
    disable), each naming its definition and numbers. It never edits, toggles or
    mints definitions.

- **`regression-label-audit`** (`medium`) — weekly. Re-labels 10
  `regression_from` links from the last 7 days filed by another model family,
  blind to the filer's labels and to any model, provider or crew name of the
  filer or of the culprit's implementer or reviewer.

  The filer's labels travel in the task-list response's `relations` field, so
  the judging model never reads that response: the brief carries a small Python
  helper that lists, filters and draws outside the model's context and prints
  only each link's filing and culprit task ids and the evidence packet (title,
  description, criteria, context files).

  It uses `created_by` and `created_by_model` only to skip the auditor's own
  family, never printing them, and reads the recorded labels only after the
  model saved its second labels, then scores agreement. Sample size and period
  are definition fields in the brief.

  Each run attaches `regression-label-audit.json` with the second escape,
  nature and severity and per-field agreement; the execution summary reports
  each field's disagreement rate. It never edits a regression link, scorecard
  or rank. The run needs a shell with `python3` and `orbit` on its path.

- **`agent-guidance-audit`** (`medium`) — every 3 days. Audits agent guidance
  (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.claude/skills/`, `.agents/skills/`,
  `copilot-instructions.md` under `.github`, and Cursor rule files) at one
  pinned commit, least-recently audited first, at most 8 files and about 2,000
  lines. A generated skills mirror is reviewed only at its source.
  - Each run attaches `agent-guidance-audit.json` for the next run and files at
    most 3 `proposed` tasks for stale or contradictory claims, each with file,
    line, claim and evidence; no stylistic rewrites. The minted chore is tagged
    `no-diff-expected` and does not edit the repository. A workspace-authored
    `skill-validation` definition is left in place.

Read them before enabling; they are also the best examples of how much
instruction a minted body should carry.

Finding tasks tagged `qa-sweep`, `security-review`, `code-review` or
`friction-curation` get the matching bracketed title prefix at the shared
task-creation boundary. With several, precedence is fixed: `qa-sweep`,
`security-review`, `code-review`, then `friction-curation`, regardless of tag
order. Existing matching prefixes are not duplicated. Scheduler-minted parent
tasks keep `[auto-task] `, which wins when an `auto-task:<name>` provenance tag
is present.

## Shipped defaults are promoted on proven yield

A definition starts workspace-local (`orbit auto-task add`) and joins the
shipped catalog only after proven yield in at least one workspace: filed tasks
that landed, or its own merged diff, with a low share of duplicate or invalid
rejections, as `auto-task-yield-review` measures. A proposal to ship a new
default cites the workspace, window, runs, landed tasks or merged diffs, and
rejection share. A default that stops paying for itself is demoted the same way.

Demoted for unproven yield: `backlog-hygiene`, `ci-budget-watch`,
`design-sync`, `flaky-test-hunt`, `pilot-block-patterns`,
`recovery-fault-audit`, `run-failure-patterns`, `structure-sweep`,
`suppression-ratchet` and `workflow-health-audit`. `blocked-task-triage` was
retired earlier, superseded by final recovery; `crew-ladder-review` was retired
with the crew ladder it reviewed.

Orbit no longer seeds a demoted default, but an existing copy stays:
`orbit workspace sync` leaves the file, settings and schedule, reports it once
as `migrated`, and drops its managed provenance. It is then workspace-local,
sync no longer refreshes it, and `seeding.auto_tasks` still accepts its name.
Remove it with `orbit auto-task remove <name>`.
