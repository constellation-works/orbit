# Auto-tasks: seeded definitions, reviews and sweeps

## Contents

- [The 18 seeded definitions](#the-18-seeded-definitions)

## The 18 seeded definitions

`orbit workspace init` seeds the defaults `seeding.auto_tasks` selects (`"all"`
by default) from this catalog, disabled, except any you deleted (see
[Deleting a definition](auto-tasks-deleting.md#deleting-a-definition)).
`host-health` seeds disabled like every default.

In an existing workspace, `orbit workspace sync` or `orbit workspace init` turns
off a `host-health` no operator configured (file still holds Orbit's bytes and
no `orbit auto-task toggle` set its flag); `orbit init` leaves existing files
alone. After a toggle or file edit, that choice wins:
`orbit auto-task toggle host-health on` keeps it on. Only the workspace owner
mints it; a replica never does.

For ongoing selection and reconciliation, follow [Seeding policy](configuration-layers.md#seeding-policy):

- **`qa-sweep`** (`medium`) — hourly. Exercises recent changes hands-on through
  their real user-facing paths, not just the test suite, and files a task per
  non-duplicate issue. In agent-executor sandboxes and linked job-run worktrees
  the managed `.git` mount is read-only by design; never work around it by chmod
  or host-side gitdir writes.
  - Use `mkdir -p .orbit/tmp && mktemp -d .orbit/tmp/qa-base.XXXXXX` for a new,
    empty directory, then `git archive <sha> | tar -x -C <that path>` for a
    baseline revision without writing `.git`, and `git show HEAD:<path> >
    <path>` to revert a tracked file when `git checkout --` cannot take
    `index.lock`.
- **`friction-curation`** (`medium`) — daily. Deduplicates open friction against
  task history, verifies each survivor still reproduces, resolves those that
  don't and files fix tasks for those that do. A survivor owned by another
  workspace is re-homed there, or marked `rehome_to` if that workspace is
  unreachable, instead of blocking the run. → [friction.md](../../orbit/references/friction.md)
- **`security-review`** (`hard`) — weekly. Pins the reviewed commit and checks
  role and room authorization, secret handling in shipped procedures, update
  provenance, command rendering, generated context trust, dependencies, secret
  handling, and configuration with supporting tests or source evidence (or an
  explicit gap and follow-up owner for every applicable guarantee).

  Also checks prior confirmed misses from private owner records for a checklist
  change and a surviving regression guard while keeping undisclosed details
  private. Files a durable Orbit task per non-duplicate finding and attaches
  `security-review-evidence.json`, distinguishing a `clean` zero-finding pass
  from `incomplete` coverage. Live adoption is recorded separately from source
  delivery. `orbit workspace sync`:

  - refreshes a managed copy whose body is unedited to the current shipped body;
  - upgrades a settings-only copy of a recognized shipped body, moving its
    settings into the settings table before restoring the bundled body;
  - preserves every other copy's body: a body fork (an edited body), and an
    unmanaged definition that matches neither the current shipped body nor a
    recognized settings-only copy of it.

  A preserved copy keeps its own checklist and does not gain the evidence
  contract. Before it classifies copies, sync rewrites each legacy
  `required_tools` name in an unmanaged definition, one with no recorded digest
  (`orbit.task.artifact.put` becomes `orbit.task.artifact:put`), changing only
  those list items.

  A tracked body fork, a copy Orbit wrote whose bytes now differ from its
  recorded digest, is skipped whole, so its old names wait for the next mint,
  scheduler tick or dispatch. A layout the rewrite cannot reproduce exactly is
  left as it is, unmanaged copies included.
- **`code-review`** (`hard`) — every six hours. Reviews the two least recently
  reviewed bounded, disjoint modules, read in full at one pinned integration
  commit. Each confirmed high or critical finding is its own task; a module's
  medium and low findings go into its single cleanup task tagged
  `code-review`. Per-delivery diff review is `delivery-code-review`. Rotation
  history is the `reviewed-modules.json` artifact; `sweep-cursor.json` is the
  scheduler cursor.
- **`full-code-review`** (`medium`) — on demand (`orbit auto-task mint
  full-code-review`); its monthly cron is off until enabled. The minted task is
  a coordinator: it pins the integration branch's tip and counts only source in
  programming or scripting languages, tests, build and maintenance scripts, and
  CI workflow definitions.

  It excludes documentation and prose, lockfiles, dependency manifests and
  declarative configuration, test fixtures and other test data, and generated,
  vendored, minified, binary and static asset files, recording exclusions as
  path patterns with reasons and file counts. It splits candidates above 25,000
  included lines, then merges every candidate below 10,000 lines with related
  ones while the combined area stays within 25,000 lines.

  Included code of 25,000 lines or fewer makes one area. An area under 5,000
  lines is filed only when no in-bound merge is possible, with the reason in
  `full-review-areas.json`. At most 24 area-review chores per run (hardest and
  least recently reviewed first; the rest recorded as `deferred`), each tagged
  `full-code-review` and `no-diff-expected` (never `code-review`), at `hard`
  complexity or below, no pinned crew.

  Each area reviewer reads its whole area at that commit in partitions of at
  most 10,000 lines and files confirmed findings as bugs tagged `code-review`
  and `full-code-review`; a clean area is a successful no-op.
- **`qa-full-sweep`** (`medium`) — on demand (`orbit auto-task mint
  qa-full-sweep`); its monthly cron is off until enabled. `qa-sweep` checks only
  changes since its cursor and `full-code-review` reads the tree without running
  it; this sweep runs the whole product.

  The minted coordinator pins the integration branch's tip, inventories the
  user-facing surface from the repository's docs and entry points (or its own
  full-QA runbook or harness if it ships one), attaches
  `qa-full-sweep-inventory.json` with the areas and every exclusion, and files
  one surface-QA chore per area of at most 20 required scenarios, tagged
  `qa-full-sweep` and `no-diff-expected`, at `hard` complexity or below, no
  pinned crew.

  The area-task filing payload omits `crew`, so runtime policy may store a
  compatible, automatically selected crew. Area tasks remain portable because
  the coordinator does not pin a crew or add an `os:` tag.

  Each area tester builds that commit and exercises the area through its real
  boundaries in disposable roots, recording every scenario as `PASS`, `FAIL`,
  `BLOCKED` or `NOT_RUN` in a resumable `qa-progress.json`; a check needing a
  missing capability is never `PASS`. Non-duplicate failures become bugs tagged
  `qa-full-sweep`.

  A build that fails at that commit is recorded with its output, filed or
  matched as a finding, and leaves the scenarios it prevents `BLOCKED` or
  `NOT_RUN`, so the area still completes.

  The coordinator also files a roll-up chore depending on every area that
  records the release decision in `qa-full-sweep-decision.json`: `PASS` only
  when every area is done and every required scenario passed at the pinned SHA,
  otherwise `INCOMPLETE`, including when an area's progress is missing,
  unreadable, or names another SHA or area. The roll-up's description and
  acceptance criteria carry an owner-evidence contract.

  A claimed worker can read ordinary task records and non-review artifacts for
  any task in its claimed workspace; `review-*` artifact reads stay limited to
  the claimed task. The roll-up still requires owner-local evidence by policy,
  so preparation records `required_machine` and only the owning machine runs
  it. The roll-up filing payload also omits `crew` and has no `os:` tag; its
  owner-local routing comes from that evidence contract.

  If open area tasks or roll-ups belong to another coordinator, even at the
  same SHA, the coordinator records their IDs and finishes without filing or
  rewiring tasks. A resumed coordinator reuses its own roll-up at the pinned
  SHA, identified by its `spawned_from` relation to that coordinator.

  For a new or resumed sweep, the coordinator sets any missing dependencies
  with `orbit.task.update` on the owner and finishes only when the roll-up's
  `dependencies` field lists every area.
  If a needed write is unavailable it returns a `qa_rollup_dependencies_unwired`
  blocker for the owner to apply; a comment naming the IDs is not the wiring.

  The roll-up carries `auto-task:qa-full-sweep`, so the schedule mints no new
  sweep until it is done, and records the swept commit as the
  `skip_if_unchanged` cursor.

  A workspace's own `qa-full-sweep.yaml` stays its active definition: sync
  preserves its body, with the legacy `required_tools` rewrite above applying
  only when the copy is unmanaged, and warns that it occupies the bundled
  default's name.
- **`delivery-code-review`** (`hard`) — reviews each frozen delivery batch and
  records typed coverage evidence: per delivery, the changed paths examined (or
  skipped, with a reason) matching the frozen diff, a verdict and a rationale. A
  review whose agent persists no execution summary leaves its batch owed.
  Hands-on QA of recent changes is `qa-sweep`; of the whole product at one
  commit, `qa-full-sweep`.

  A security-behaviour finding is filed tagged `security-review` as well as
  `delivery-code-review`, with a title that names the change, not the gap. The
  pull request body carries the task's description, acceptance criteria and
  execution summary by default.

  The gap's evidence therefore stays in `context_files` and in the finding entry
  of the review's `automation-coverage.json`. The filed description points to it
  by review task ID without describing the gap. A run granted
  `orbit.task.update` (claimed runs are not) also comments it on the filed task.

  A defect in a copy that the workspace guide, a header or a lock/checksum file
  marks as owned elsewhere gets no task to edit it. The review follows the
  guide's route for it or, if there is none, records it in the delivery
  examination and execution summary. A confirmed defect with no filed task ID
  appears in the delivery's verdict as `unfiled: <path>: <defect>`.
- **`doc-duties`** (`low`) — daily. Validates a small batch of the
  least-recently-attempted workspace documentation against current behavior,
  correcting factual drift and broken links. Each run attaches a
  `doc-duties-ledger.json` artifact with an outcome (`clean`, `fixed`,
  `partial` or `skipped`) and attempt date per selected document, plus a
  cumulative `state` map of every path's two latest attempts.

  A run finds each candidate's artifacts through the metadata-only
  `orbit.task.show` (`field: "artifacts"`) projection and fetches a ledger only
  when listed, so absent ledgers cause no failed artifact read. It reads only
  the newest listed ledger's `state` (older ledgers without it are read through
  the 60-run window), so attempts survive task-history truncation.

  Selection orders by latest attempt, then `last_validated` frontmatter, then
  git last-touched date, so a skipped document rotates to the back. A document
  whose two latest attempts were `skipped` or `partial` is held back and
  reported as needing its own task.

  A completed `doc-duties-escalation` task for that path, created after the
  latest attempt, releases the hold. A later `skipped` or `partial` attempt,
  even on the same day, holds it again. A ledger row with no `attempted_at`
  time is compared by date, so a same-day task releases it.

  A security gap found while validating a page is filed first as a
  `security-review` task. Until its repair lands the page keeps only a true
  general statement, never a claim that the protection is complete; that
  document's outcome is `partial`. The filed task is named by ID only, in the
  ledger, the execution summary, the commit message and the PR body, never on
  the page; its details stay in the task.

  A batch already accurate is a successful no-diff run with validated no-diff
  evidence.

  Its template declares seven selectors: `dir:docs`, `README.md`,
  `CONTRIBUTING.md`, `AGENTS.md`, `SECURITY.md`, `ARCHITECTURE.md` and
  `RELEASING.md`, covering the docs tree and the tracked root contributor docs
  its brief validates without locking the whole tree. It omits
  `no-diff-expected` so it holds a lock on that scope while correcting drift.

  The worker selects the batch at run time; task-pilot preparation keeps the
  template selectors and does not replace them with the batch or with a document
  the brief excludes.
- **`comment-hygiene`** (`low`) — daily. The code-comment counterpart of
  `doc-duties`: checks at most six tracked source files and about 1,500 lines
  against a generic comment standard in its body (comments say why, doc
  comments state the contract, no history narration or commented-out code, no
  ownerless TODOs, escape hatches state their reason, stale comments are bugs,
  density stays low), which a workspace can sharpen through a
  `comment-hygiene` tag instruction.

  Each run attaches a `comment-hygiene-ledger.json` artifact with an outcome
  (`clean`, `fixed`, `partial` or `skipped`), attempt date and
  `checked_through` commit per selected file, plus the same cumulative `state`
  carry-forward as `doc-duties`. A file unchanged since its last
  `clean`/`fixed` check is not re-read, files in an open task's footprint are
  skipped, and two `skipped`/`partial` outcomes in a row escalate to a
  dedicated task.

  Completing that task releases the hold, as for `doc-duties`.

  Its diff is comment-only (everything outside comments and doc comments stays
  byte-identical); a stale comment revealing a real defect is filed as a task
  (at most two per run), not fixed in place.

  Like `doc-duties` it mints as `proposed`; unlike it, it declares no
  `context_files`, so a minted instance is no backlog whole-tree holder.
  Pre-admission preparation (the task pilot, or an operator by hand) selects the
  batch and persists exactly its `file:` selectors before the task is approved
  to `backlog`; the run reads them back and edits only those files. A clean
  batch is a successful no-diff run with validated no-diff evidence; the ledger
  is attached on every run.
- **`host-health`** (`low`) — disabled-by-default weekly review of host-local
  `orbit doctor --json` findings, Orbit service logs, and a read-only Orbit
  version and migrations check.

  That check records `orbit --version`, the executable path, SHA-256 and any
  recorded local-candidate source commit, `orbit update --check`, how far that
  commit trails the workspace integration branch, `orbit update --preflight`,
  `orbit migrate --dry-run` per workspace (`orbit workspace list --all`), and
  doctor's `retired-config-keys` findings.

  Preparation records `required_machine` for that owner and refuses any other
  machine, so automatically pinned follower collectors are unavailable and
  other hosts show missing coverage, not a drift finding.

  It files standing doctor, migration and update findings and recurring log
  errors — deferring `provider-limits:*` warnings that name a gate deadline in
  the report and cursor until a later pass after that deadline (or filing them
  if they carry no deadline) — routing operator fixes to the human crew with
  runnable `## Resolve` steps naming the install-type command or the printed
  migrate remediation.

  Doctor findings only this run's sandbox sees stay `unconfirmed` and are not
  filed unless a host log agrees.

  It never installs, confirms a migration, adopts authority, or removes retired
  keys.
