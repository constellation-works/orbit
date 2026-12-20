# Executing a task: refusals and special handoffs

Contents:

- [Upgrade admission refusal](#upgrade-admission-refusal)
- [Verified no-change implementation](#verified-no-change-implementation)
- [Invalid review finding](#invalid-review-finding)
- [Sanctioned sandbox deferral](#sanctioned-sandbox-deferral)
- [Read-only delegation](#read-only-delegation)

## Upgrade admission refusal

An `orbit` command run inside a managed activity can be refused at once with
`upgrade admission refused: [upgrade_pending] a generation switch is pending: …`
while an Orbit upgrade holds admission. The refusal is not a
`task_blocked_by_agent` outcome and is not a transient error to work around. Do
not retry the command, wait for the upgrade to finish, or reach the same result
another way. The owner can still block a task after its shared upgrade-readmission
episode is exhausted.

Stop the step and leave the
worktree as it is: keep every uncommitted change, and do not commit, revert or
clean up. Return `result.blocker` with kind `upgrade_pending` and the refusal
text as `evidence`, saying in that evidence what is done and what is not run.
Use this kind only for this refusal; a failing check or a missing prerequisite
is a different outcome. A reviewer whose step is refused the same way follows
this too.

The owner counts each distinct held owner run (`upgrade_pending`) or claimed
release in one per-task upgrade-readmission episode shared across hosts. An
owner-local `upgrade_pending` run ends `held` (`upgrade_pending`), not
`failed`. The first two qualifying refusals return the task to `backlog`
under history event `upgrade_pending_requeued`. For a claimed leaf, the
settlement also has phase `revoked` and `last_event`
`upgrade_pending_requeued`.

The third qualifying refusal blocks the task with its candidate kept under
`upgrade_readmission_exhausted`; a claimed settlement has phase `failed` and
that same `last_event`. This limit is three outcomes per episode, with no time
window. Alternating refusal kinds, hosts or builds still count.

To identify a readmission hold, inspect the task with `orbit task show
<task-id>` (`orbit.task.show`). Its status is `blocked` and history has an
`upgrade_readmission_exhausted` event whose note starts `upgrade readmission
exhausted:` and names the attempt IDs, candidate, blocker, last progress and next
action. For a claimed leaf, also inspect `orbit run settlements --json`; the
settlement has phase `failed` and `last_event` `upgrade_readmission_exhausted`.

A separate per-task **claim-release budget** counts qualifying claimed releases
only, not owner runs. An ordinary `upgrade_pending` refusal carries neither
`provider_limit` nor `owner_busy`, so it counts toward the limit of two releases
in 24 hours.

When this budget alone is exhausted, identify the hold by task status `blocked`
and history event `claim_release_budget_exhausted`, whose note starts `release
budget exhausted (2 in 24h):`; the system comment starts `Blocked: follower
drains released this claim` and lists the counted timestamps, failure classes
and reasons.

The settlement has phase `failed` and `last_event`
`claim_release_budget_exhausted` (`release.budget_exhausted: true` on the stored
claim).

A claimed refusal can exhaust both limits on the same release. The task history
then uses `upgrade_readmission_exhausted`; the settlement's
`release.budget_exhausted: true` marks the claim-budget cutoff, and there is no
second `claim_release_budget_exhausted` event.

An owner `task_pr_pipeline` run spends no claim-release budget. The run ends
`held` with `upgrade_pending`. Its first two qualifying refusals return the
task to `backlog` under `upgrade_pending_requeued`; the third blocks it under
`upgrade_readmission_exhausted`. The owner pipeline commits the candidate and
pushes it to `refs/orbit/candidates/<task-id>/<run-id>` on `origin`, without
opening a pull request.

An episode ends only when the task moves to `review` or `done`, or an operator
records `upgrade_readmission_reset`. Requeues, probes, waiting and time do not
end it. To reset an exhausted episode, confirm `orbit doctor` reports the
upgrade settled, then requeue the task (`orbit task requeue <task-id> --reason
'<why>'` from an operator shell, or from an agent session raise
`orbit.task.recover` action `requeue` as an `orbit` act via `orbit.decision`
action `raise`).

Requeue rechecks that the installed binary is compatible with live Orbit
processes and that no upgrade is waiting to switch the store generation. If the
upgrade is pending, processes still refuse the binary, or compatibility cannot
be observed, it refuses without writing. A successful requeue records the
operator, reason and prior attempts in `upgrade_readmission_reset`.

A resident cannot perform this reset. A claim-release-budget-only block uses the
operator requeue after its cutoff and does not write
`upgrade_readmission_reset`.

A claimed PR leaf that already published its head reuses it and needs no extra
ref. A run on another host resumes the candidate only when it was pushed or
published. If `origin` refuses the push, the candidate stays on the host that held
it: a run there still resumes it, and a run on any other host starts the task
afresh.

For an owner run, the task's `candidate_held` history entry records which
case applied; a refused push reads `host-local` there and in the `## Orbit
upgrade` comment. For a claimed leaf, read the owner's `claim_candidate_kept`
entry instead: a refused push reads `only on <machine>` there, and no
`candidate_held` entry or comment exists. Do not push or repair the candidate ref
yourself.

## Verified no-change implementation

This section applies only to tasks without `no-diff-expected`. When the
implementation correctly needs no file changes, and all required
validation passes, attach `no-diff.json` and one captured validation log per
check with `orbit.task.artifact` action `put`. This is only for a genuine validated
no-op; never use it to bypass failed validation or pending worktree changes.
The evidence must match the pinned task, current run (or its recorded retry
lineage), and tested HEAD:

```json
{
  "schema_version": 1,
  "task_id": "<current-task-id>",
  "run_id": "<current-run-id>",
  "tested_head": "<pinned-head-sha>",
  "reason": "The requested behavior already holds; no change is required.",
  "validation": [
    {
      "command": "<required validation command>",
      "exit_code": 0,
      "log_artifact": "validation.json"
    }
  ]
}
```

Each referenced validation log is JSON with `run_id`, `tested_head`,
`command`, `exit_code` set to `0`, and captured `output`. Commands must be
non-empty and unique. The commit verifier also requires a clean worktree and
the current HEAD to equal `tested_head`; otherwise reconcile the changes and
rerun validation before attaching the evidence.

Every required check must pass directly or be the gate of a
[sanctioned deferral](#sanctioned-sandbox-deferral). For a deferred gate,
include its exit-0 log in the no-diff report and return the deferral record at
the top level: the claim host replays it. The in-worker skip alone is not
evidence, and it is not a reason to block on `sandbox.seatbelt_unavailable`.
Any other old, missing, failed or unavailable check rules this route out:
report a validation blocker.

## Invalid review finding

A review-filed bug (type `bug` tagged `code-review`, `delivery-code-review`,
`qa-full-sweep`, `qa-sweep` or `security-review`) can be wrong. Confirm the
defect at your base before editing.

When it does not exist there (the code does not do what
the finding claims, or the claimed consequence cannot happen), change
nothing, run no workspace gates, and attach `finding-invalid.json` with
`orbit.task.artifact` action `put`. It is not for a defect already fixed (use
already-landed or no-diff) or one you judge not worth fixing (that is the
operator's call):

```json
{
  "schema_version": 1,
  "task_id": "<current-task-id>",
  "run_id": "<current-run-id>",
  "tested_head": "<pinned-head-sha>",
  "finding_fingerprint": "<finding_fingerprint from your task context>",
  "reasoning": "Why the defect as described does not exist at tested_head.",
  "evidence": [
    {"location": "src/path.rs:42", "note": "What this line shows."}
  ]
}
```

Each `location` is a repository-relative `path:line` naming an existing
line at `tested_head`; at least one is required, and every `note` is
non-empty. The commit step requires a clean worktree at `tested_head` and a
report from this run or its retry lineage. It then records a REJECTED
finding verdict (source `implementer`), moves the task to `rejected`, and
lands nothing.

The fingerprint binds the report to the finding you judged: if
the task was edited or left `in-progress` since your prompt, the commit step
refuses the report and the task keeps its state. Still write the execution summary with `Outcome: success`,
saying the finding is invalid; a failed outcome refuses the handoff. A
claimed run cannot reject the owner's task: return `result.blocker` with
kind `finding_invalid` and the same evidence instead.

## Sanctioned sandbox deferral

Before attempting or claiming a sandbox deferral, read and follow this
subsection.

Only a required affected-test gate or a required `orbit plugin test` gate in a macOS worker may qualify, and it must exit 0 while
printing only notices for tests whose nested sandbox the agent lane refuses:
`DEFERRED: agent lane sandbox cannot nest Bubblewrap:` on Linux, `SKIP:
sandbox-exec cannot apply a profile:` on macOS, or `DEFERRED: ps denied:` on a
claimed macOS leaf.

Older recorded evidence may still use `DEFERRED: bubblewrap unavailable:`; new
notices name the lane sandbox as the cause.

A single gate may report multiple notice kinds only
when every corresponding sandbox probe refuses in the implementer's lane.
For an eligible case, use this route instead of failing the step for the
deferred test coverage.

On macOS, a worker already inside Seatbelt cannot apply a second
`sandbox-exec` profile. A focused Seatbelt test (an `orbit-exec` sandbox
test, for example) therefore compiles and then skips at its guard with a
`SKIP: sandbox-exec cannot apply a profile:` notice, or — with
`ORBIT_REQUIRE_SANDBOX_EXEC=1` set — fails before its child launches.

Neither focused result is deferrable evidence or a blocker. Do not set
`ORBIT_REQUIRE_SANDBOX_EXEC=1` for the gate run, and do not declare
`task_blocked_by_agent` for the nested refusal: on the same macOS host that
blocker fails the claim (a candidate failure), but the candidate attaches
independently and candidate carry can preserve dirty work as a partial
candidate — so a failed claim does not lose recoverable work when carry
succeeds. Use sanctioned deferral below instead.

Verify compilation and the non-sandbox checks instead, then run the
required affected-test gate without `ORBIT_REQUIRE_SANDBOX_EXEC=1`, as
below. When that gate exits 0 printing only the eligible notices, hand
it off through `deferred_sandbox_validation` so the claim host replays
it outside Seatbelt, and record the deferred coverage as `not_run`.

A focused test that skips on its own proves nothing; only the required
gate with its validation summary defers. Compilation failures,
non-sandbox failures, and probe failures other than a nested refusal
stay ordinary failures.

Run the gate with its comparison base pinned to `input.base_sha` and set
`ORBIT_VALIDATION_SUMMARY` to a new file under `.orbit/tmp/`. The summary must
record the gate command, exit status, executed-test count, pinned base and
notices. Return only the summary path in this handoff:

```json
{"deferred_sandbox_validation":{"summary":".orbit/tmp/<file>.json"}}
```

The deferral field contains only `summary`; do not add other keys inside it.
For a verified Bubblewrap partial, also return a sibling `unmet_criteria` entry
with `status: "partial"`, `owed_to: "bubblewrap_tests"` and the exact deferred
nextest identities in `bubblewrap_tests`. See
[pipeline evidence](task-fields-delivery-criteria.md#unmet-criteria-owed-to-pipeline-evidence).

Orbit derives and checks the record from the summary, including that the command is a required gate, the exit status is 0,
tests ran, the base matches, and every notice is eligible for this lane. Orbit
runs one refusal probe for each notice kind; every probe must refuse.

It then
replays the gate outside the agent sandbox before delivery, and the replay must
run tests without deferral. In the execution summary, name the gate, summary
path and notices, and mark the deferred coverage `not_run`, never passed.

A required `orbit plugin test` gate in a macOS worker defers only when its
backend needs a Seatbelt profile and the lane's Seatbelt apply probe reports
a nested refusal. In that nested-refusal case the run must also set
`ORBIT_VALIDATION_SUMMARY`, `ORBIT_VALIDATION_GATE` to the gate exactly as
configured, and `ORBIT_VALIDATION_BASE` to `input.base_sha`.

A missing summary, a missing gate, or a missing base value there fails the
route with `validation_route_unavailable` and runs no case instead of
deferring. `ORBIT_REQUIRE_SANDBOX_EXEC=1` refuses there instead of deferring
too.

Outside that case — an unsandboxed (`sandbox: none`) backend, a lane where
the probe applies or the host is not macOS, or a lane where the probe
reports an absent or broken wrapper — the run executes its normal fail-closed
conformance and missing variables cause no refusal.

An absent or broken wrapper is not a nested refusal and cannot qualify for
deferral: the confined backend spawn refuses an absent or non-executable
trusted wrapper, and any other spawn or profile failure stays a conformance
failure.

No other check can be deferred. This includes a nonzero exit, any other `SKIP:`
or `skipping` notice, a gate that ran or selected no tests, a notice for a
sandbox this lane does not refuse, `DEFERRED: ps denied:` outside a claimed
macOS leaf, a host-required criterion, a `baseline_red` command, and every
other required command such as formatting, lint, goldens or static analysis.

## Read-only delegation

When the provider supports read-only subagents, use them only for focused
reading questions. Never delegate edits, validation, commits or dispatch.
Read the cited files yourself before relying on an answer. Orbit no longer
provides a separate explorer tool or activity.
