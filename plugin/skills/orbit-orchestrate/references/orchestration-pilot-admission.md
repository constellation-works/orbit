# Prepare a task footprint with task-pilot

## Contents

- [Prepare selectors before dispatching under traffic](#prepare-selectors-before-dispatching-under-traffic)
  - [Hold a task for an explicit wait](#hold-a-task-for-an-explicit-wait)
  - [Skip a stale pilot](#skip-a-stale-pilot)
  - [Clear a stable-tier breaking hold](#clear-a-stable-tier-breaking-hold)
  - [Choose a re-check or full assessment](#choose-a-re-check-or-full-assessment)

## Prepare selectors before dispatching under traffic

Conflict detection and file reservation read `context_files`; an empty surface
holds no context lock and protects no files.

**Never file with `--status backlog`, or promote, a task with empty
`context_files` while a drain is live.** File it `proposed`, pilot it or set
selectors, then promote. On 2026-10-10 three such tasks in a live four-slot drain
were admitted together, all edited the then-shared website stylesheet, and two runs
were cancelled.

A drain or ship with more than one slot treats such a task (no `context_files`,
no `no-diff-expected` tag, no operator `readiness-waived` tag, and at least one
enabled preparation routine) as a whole-tree footprint.

It waits (`awaiting_footprint`) while an enabled task-pilot routine this host
owns would still prepare it; after that, or once the pilot left it empty, it
starts only with no other leaf in flight (`awaiting_exclusive_slot`) and admits
no other editing work while it runs. A single-slot drain and `orbit run ship
<id>` admit it as before.

A `readiness-waived` task — and any selector-free task while no preparation
routine is enabled — is admitted like ready work, beside other editing work,
with no file lock or whole-tree reservation.

Do **not** fill selectors inline. `orbit run task-pilot` audits tasks read-only in
bounded partitions; its apply step persists only validated selectors.

```bash
orbit run task-pilot                            # zero-input discovery
orbit run task-pilot <id> <id>                  # audit exactly these
orbit run task-pilot <id> --json                # machine-readable dispatch output
```

The first pilot runs automatically once per eligible task. Creators may add
`no-pilot` when footprint, complexity, testable criteria and deduplication are
settled; readiness still applies.

An explicit pilot of a task tagged `no-pilot`
is refused unless forced with `orbit.task.recover` action `repilot`
with `force: true` (agent session, via `orbit.decision` action `raise`), or
`orbit task repilot <id> --force` (operator shell).

Tasks tagged `no-diff-expected` or its alias `no-diff-needed` are skipped
automatically only by the `task_pilot` routine; explicit CLI, dashboard, MCP,
decision `re_pilot`, edit `repilot: true` and `--approve-proposed` drain
requests still pilot them without `--force`.

The routine queues a later pilot only when a certified description or
acceptance-criteria edit stales the applied assessment of a proposed or backlog
task that no live execution claim or unresolved failed pilot holds. So does a
person's or agent session's `context_files` edit when the latest assessment
holds a warning or admission hold; that edit also releases an unresolved failed
pilot.

Comments, plan and execution-summary updates, the pilot's own selector writes
and a run's `context_files_widened` records queue nothing.

Other material edits (title, plan, other selector edits) and policy edits never
queue one through the routine; request it with `orbit.task.recover` action
`repilot` (with `id` and owning `workspace`), raised as an `orbit` act via
`orbit.decision` action `raise` (agent session), or `orbit task repilot <id>`
or the update flag (operator shell).

The update flag needs operator capability, and the task must stay in `proposed`
or `backlog` through the update.

An `--approve-proposed` drain queues a fresh pilot when a stale explicit/routine
assessment's certified description/criteria or other material drifted; scheduled
discovery, only on certified description/criteria drift. Both require no live
execution claim. A failed repilot holds the task until its meaning changes again or
an operator acts. A standalone selector-only repilot that fails on a task-dependent
outcome records no hold.

Operator requests submit one pending pilot and refuse a second while a pilot is
pending or running, while delivery holds the task, or on a replica, with one stable
`code` across CLI, MCP and dashboard (`task_pilot_unsupported_status`,
`task_pilot_human_crew`, `task_pilot_already_running`,
`task_pilot_delivery_running`, `task_pilot_replica_checkout` or
`task_pilot_no_diff_task`). A decision option with action `re_pilot` also requests
one pilot, without a rewrite.

An answered decision rewriting an assessed task's description or acceptance
criteria queues a pilot when the task returns to backlog with a stale assessment;
dispatch proceeds once the new assessment clears admission. If submission fails, the
task comment names the operator command to request it. `orbit run task-pilot <id>`
remains an explicit assessment command.

### Hold a task for an explicit wait

Use a task hold to record a deliberate wait. `reason` explains why; `until`
lists every release condition, including any open decision and its required
outcome.

Before release, reread the plan and comments; release once no decision is
open and every `until` condition is met.

### Skip a stale pilot

**Skipping a stale pilot.** Once an operator has settled a task's edited
requirements, adding `no-pilot` (the dashboard Readiness card's "Skip pilot", or
`orbit task update <id> --tag <current tags>,no-pilot`, since `--tag` replaces the
list) makes drain, `orbit run ship` and pull admission ignore the
`pilot_assessment_stale` hold and ordinary receipt holds (operator validation,
native OS, duplicate, already landed).

A current host-operational hold is the exception: the tag does not release it, Skip
pilot is not offered for `host_operational_handoff`, and dispatch waits. Re-scope the
acceptance criteria, or record an operator decision (`task-pilot-admission: evaluated`,
`clear` or `approve-anyway`, with the evidence on the following lines).

Readiness gaps, context locks, dependencies and delivery holds still apply; removing
the tag restores the released holds. With a pilot receipt or pending pilot this is
operator authority: a managed agent's `orbit.task.update` adding the tag is refused,
and the operator's write records `pilot_skipped` in history with the resulting requirements
digest. Never add it from a managed run to pass your own gate or a host-operational
hold.

### Clear a stable-tier breaking hold

**Stable-tier breaking hold.** A `proposed` task tagged `stable-tier-breaking` is
held from promotion only where the workspace defines a stable-tier sign-off rule.
With no such rule, the tag holds nothing.

The rule is read from the repository-root `ARCHITECTURE.md`, `AGENTS.md` or
`CLAUDE.md`, in that order. The first file that requires owner or operator sign-off
for a breaking change to a stable tier counts, either under a "Stability tiers"
heading or by naming the stable tier.

The hold does not depend on the pilot. The assessment cannot add or remove it, and
`no-pilot` and `no-diff-expected` do not release it. A task already in `backlog` or
a later status is never held retroactively. An untagged task gets no hold from this
rule; if the pilot judges its description a stable-tier breaking change, the pilot
raises its own holding warning.

**Where it shows.** Drain promotion and CI-sweep admission withhold the task. A
drain records `withhold` with classification `stable_tier_breaking`. The
`pilot_hold` attention item, read with `orbit attention --kind pilot_hold --json`,
carries `detail.hold: stable_tier_breaking` and names the next step: record an
operator sign-off, or remove the tag.

**Clear it by sign-off.** Only a person clears this hold: a human-attributed
operator, never an agent, system or pilot actor. Add a comment whose first line is
`task-pilot-admission: clear` or `task-pilot-admission: approve-anyway`, with the
evidence on the following lines:
`orbit task update <task-id> --comment $'task-pilot-admission: clear\n<evidence>'`.
A first line with no evidence after it is refused.

`evaluated` does not clear this hold, and a comment with that first line leaves the
hold in place. A free-text comment saying the change is approved does not clear it
either.

**Clear it by removing the tag.** Only an operator can remove
`stable-tier-breaking` while the hold stands; removing it releases the hold at
once and records no sign-off:
`orbit task update <task-id> --tag <remaining tags>`. `--tag` replaces the whole
list, so repeat every tag that stays.

**What stays refused.** While the hold stands, only an operator can take the task
toward work. Orbit refuses any other writer (an agent, the system or an
`orbit.task.update` tool call) that:

- removes the tag;
- moves the task to `backlog`, `in-progress`, `someday` or `blocked`, by an update,
  a start or an approval.

Rejecting or archiving the task stays open to every writer. A task rejected from
`proposed` without a sign-off keeps both refusals, so reopening it needs an
operator. A managed resident is refused the same way.

A sign-off given before the tag was removed does not carry over: re-adding the tag
needs a fresh sign-off. Editing the title, description or acceptance criteria does
not release the hold.

**How a reader sees it cleared.** A sign-off appends a `stable_tier_breaking_resolved`
history entry, attributed to the human actor and carrying its verdict, and its
comment stays on the task. Read them with `orbit.task.show`, naming `history` and
`comments` in `fields`. The stable-tier hold is cleared when:

- `orbit attention --kind pilot_hold --json` no longer lists the task with
  `detail.hold` `stable_tier_breaking`. The task may still be listed under another
  pilot hold; and
- the next approval drain (`--approve-proposed`, see
  [proposed approval](orchestration-proposed-approval.md)) no longer records
  `withhold` with classification `stable_tier_breaking` for it. The drain may still
  withhold it for another reason, such as `no-auto-approve` or a pilot warning.

Clearing does not promote the task by itself; the drain still decides promotion.
Removing the tag leaves the tag change in the task's history rather than a sign-off
entry.

### Choose a re-check or full assessment

**Re-check and full modes.** An explicit re-pilot of a task whose latest assessment
holds promotion runs as a *re-check*: the pilot gets the prior assessment, its
holding findings (ids such as `blocked_by[0]` or `duplicate_of`) and a field-level
diff of title and description (with word-overlap similarity), criteria, context
files, tags, dependencies, relations and answered decisions.

It returns a verdict per holding finding (`resolved`, `still_holds`, or `changed`
with the replacement) and only the fields the diff touched. Apply keeps other prior
fields, drops resolved findings, records `mode: recheck` and `prior_assessment_id`,
and validates with a full assessment's source-revision proofs. A re-check missing a
holding finding's verdict goes to repair. A pilot may instead return a complete
assessment, recorded as full with `mode_reason: recheck_escalated`.

| When to run a full assessment |
|---|
| The pilot runs a full assessment, recording why as `mode_reason`, when: no held prior assessment exists; the operator passed `orbit task repilot <id> --full` (`full: true`; job input `full_pilot: true`); the prior is older than job input `recheck_max_age_hours` (default 72; 0 disables re-checks); the prior was a re-check; the prior receipt predates the recorded re-check basis; the objects at the task's selector paths changed between prior and current source revisions; the shipped feasibility-rule digest changed (`feasibility_rules_changed`); or the title or description was rewritten beyond the bounded edit threshold (word-set similarity below 0.6) or first added. |

Analytics › Agents › Pilots reports `pilot_modes`: per-mode assessments, runs,
median and total run seconds and tokens, re-checks later followed by a full pilot,
and the combined re-check-to-full rate.

Dispatch fails closed as `pilot_assessment_stale` when the description or
acceptance criteria changed, or the latest receipt predates the shipped pilot
feasibility rules. A new assessment clears the stale hold; an authorized
operator can also bypass it with `no-pilot`.

Routine preparation, scheduled discovery and an `--approve-proposed` drain
queue a fresh assessment when the feasibility-rule digest is outdated and no
live claim holds the task. If an explicit re-check finds that outdated digest,
it runs a full assessment with `mode_reason: feasibility_rules_changed`.

A held warning keeps one pending decision across routine windows; routine ticks
add no pilot, triage or decision for it.

Explicit ids on different crews get one homogeneous `orbit run task-pilot` run per
crew, each auditing only its own group. The shipped pilot steps take their crew from
`workflow.purpose_crews.task_pilot`, else `workflow.low_complexity_crews`; neither
`--crew` nor `--input crew=<name>` changes them. Inspect the effective job and pool
before promising a provider; see [crew selection](loop-crew.md#select-an-allowed-crew).

Zero-input mode discovers eligible `proposed`/`backlog` tasks in the invoking
workspace needing a first assessment, and tasks whose applied assessment became
stale after certified requirements, feasibility rules, or a qualifying selector
edit changed. For eligible stale tasks, existing selectors and the prior applied
assessment do not exclude rediscovery.

A live execution claim or an unchanged
failed repilot holds it; exempt tags, active preparations and forge feasibility
requirements still apply. An unavailable assessment excludes that task. Active
prepare checkpoints are reported with the owning run ID.

Explicit `task_ids` audits exactly the named `proposed` and `backlog` tasks, even
ones with selectors. Two layers treat a non-assessable named task differently:

- **Native CLI preflight** (`orbit run task-pilot <id>`) reads every named task
  first. If any is not `proposed` or `backlog`, it refuses the whole selection,
  naming each refused task and status; nothing is submitted or changed, and eligible
  siblings do not run alone.
- **Prepare** (a direct pipeline caller, or a status move after the CLI read) does
  not refuse on status. It excludes each non-assessable task as
  `status_not_eligible` (with `status`) and one held by another active run as
  `already_preparing` with `prepared_by_run_ids`, and continues with the rest.

A child pilot, such as an approve-proposed drain's, is not an operator request: it
reuses an explicit or routine pilot's certified assessment without calling the
provider.

Apply settles each held task as `superseded` with reason `piloted_elsewhere`, and,
for an explicit run with no CI-sweep caller, each non-assessable skip as
`superseded` with reason `status_not_eligible`. A run whose named tasks are all held
or skipped succeeds with an empty assessment and no provider call, recording each
outcome. Inspect or resume the owning run for a held task's assessment.

A CI-sweep child needs exactly one prepared task; if prepare skipped its filed task
for status, it fails at apply with
`CI-sweep admission requires exactly one prepared task`. A held CI-sweep task with
valid holder evidence still settles as `piloted_elsewhere`.

The dashboard task panel's **Run pilot** on a `proposed` or `backlog` task makes this
single-task submission (`POST /api/tasks/<id>/pilot`, operator session required). It
is refused, with a typed reason and no run, when a pilot run holds the task, a
delivery run carries it, it is not `proposed`/`backlog`, or the checkout is a
replica. On success the panel shows `piloting…` with a run link until it settles. It
never promotes or dispatches.
