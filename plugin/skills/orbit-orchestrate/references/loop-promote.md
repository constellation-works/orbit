# Prepare and promote ready work

## Prepare context with task-pilot

```bash
orbit run job task_pilot_pipeline
```

Zero-input discovery finds proposed/backlog tasks in the selected workspace
with empty selectors, unassessed complexity, or an eligible assessment needing
a fresh pilot: an outdated or missing feasibility-rule digest, changed
certified requirements, or a recorded selector edit naming the latest
assessment when it has a holding warning or admission hold.

The already-scoped exclusion applies only to tasks that have both selectors
and an assessed complexity, and the stale-assessment waiver lifts that reason
alone.

The other exclusions stay independent of it: status, `no-pilot`, human crew,
active preparation and PR forge gates still apply. A live execution claim also
prevents a fresh pilot. Only the `task_pilot` routine automatically skips
`no-diff-expected` / `no-diff-needed` tasks. A later requirements edit or
recorded selector change can release an unresolved failed-repilot hold, but the
task must still qualify for a fresh pilot. Metadata edits alone do not release it.

Normal preparation needs no task IDs. Use
`orbit run task-pilot <task-id>` only for a deliberate targeted re-audit,
including of a task that already has selectors. Do not clear valid context to
force automatic discovery.

The pilot reads a pinned source revision; deterministic apply validates and
persists context selectors. Read applied task IDs and partition outcomes from
`orbit run show <run-id> --json`, then the tasks themselves. A failed pilot may
still have applied independent valid partitions: do not rerun all of them or
infer success from the agent's prose. Source preparation, partial apply and
checkpoints: [orchestration-pilot-apply.md](orchestration-pilot-apply.md).

An enabled routine may already prepare tasks; inspect its schedule and live
runs before adding another. Adjust frequency to arrival rate within existing
authorization and avoid overlapping assessments. If you pause a routine,
record its previous state and restore it when the intervention ends.

## Promote promptly when ready

Inspect applied selectors and the evidence behind duplicate/already-landed
warnings. Resolve real ambiguity in the task, not with a new agent output
schema. Once the task carries verified `context_files` (or a
`no-diff-expected` tag) and promotion is authorized, set status `backlog`:

```bash
orbit tool run orbit.task.show --input '{"workspace":"<selector>","id":"<task-id>"}'
orbit tool run orbit.task.update --input '{"workspace":"<selector>","id":"<task-id>","status":"backlog"}'
```

**Never file with `--status backlog`, or promote, a task whose
`context_files` is empty while a drain is live.** File it as `proposed`, run
the pilot (or set selectors yourself), then promote. Empty context holds no
file lock: on 2026-10-10 three website tasks filed straight into a live
four-slot drain's backlog each edited the then-shared stylesheet concurrently,
and two runs had to be cancelled.

With an enabled preparation routine, a multi-slot drain holds such a task
(`awaiting_footprint`, then `awaiting_exclusive_slot`) and runs it only alone,
serializing the drain behind it, unless an operator tagged it `readiness-waived`;
agents never add that tag.

The footprint rule is waived when the pilot is off — clean absence or explicit
disablement (every routine definition read and parsed, and none an enabled
preparation routine) — and then the task runs beside other editing work with no
file lock or whole-tree reservation.

A catalog that cannot be read, listed or parsed is not the pilot off: both
guards stay, the task still runs only alone, and the drain reports the
configuration problem on its task-pilot warning instead of reporting the pilot
as off.
Task add and update warn when they leave one in the backlog.

Attribution is your session, not a `model` argument. Ordinary pilot runs
prepare context but do not promote. The CI sweep has a separate, explicit
admission path that can pilot and promote its own warning-free repairs.

A real unmet dependency can stay on a prepared backlog task; readiness holds it
until satisfied. It is no reason to erase the dependency or keep unrelated
tasks proposed. Reject or narrow a duplicate or already-delivered change with
evidence before promotion.

## Dispatch and observe

Follow [authorization.md](authorization.md) for `--complete`, duration,
concurrency and crew filters. If a live authorized drain already owns the
workspace, let it claim newly eligible tasks instead of also shipping them
manually; otherwise submit only the authorized work.

Submission returns a durable run ID, not a completed delivery. Verify run
state, task state and PR merge independently. While a process is confirmed
live, observe that run with sensible backoff. An observation timeout is not a
failed worker and no grounds for restarting it.

Feed CI/QA/operational findings through [recovery-ci-findings.md](recovery-ci-findings.md).
Keep user updates to changed outcomes, actionable blockers and decisions.
