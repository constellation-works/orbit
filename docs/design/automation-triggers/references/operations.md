---
type: design
summary: "Delivery automation operations [ORB-11330]"
tags: [automation-triggers]
last_validated: 2026-12-29
created_date: 2026-09-05
updated_date: 2026-12-31
---

# Delivery automation operations [ORB-11330]

Delivery auto-tasks are opt-in. The host clock tick evaluates routines and auto-task
definitions in-process. Routines submit ordinary jobs; auto-task definitions mint
ordinary tasks through the normal approval/admission lifecycle. A `backlog`
template becomes `proposed` unless its normalized minted tags include
`no-diff-expected`, and explicit non-`backlog` statuses are preserved. There is
no new daemon or coverage submission tool.

Delivery observation reuses recorded provider results, including a confirmed
absence of a PR. A lookup that fails or returns ambiguous identities retries
after one minute, then five minutes, then every thirty minutes. The checkpoint
stores each unresolved lookup's last attempt time and count; older checkpoints
without this information remain readable and get an immediate first attempt.
Grouping and owner evidence still run for recorded associations, so missing
landing evidence can arrive without another provider lookup.

Within one clock tick, routine and auto-task consumers share the fetched head
for the same repository, branch and Git object store, and share each commit's
provider response (or failure). Independent clones fetch their own objects.
The cache ends with the tick, and each observation retains its own command
deadline. Exhausted or failed delivery batches report `needs_attention` before
observation, in both preview and live evaluation, while keeping their retained
debt unchanged until recovery. Reconciliation and definition adoption still
precede that hold.

## Configuration and migration

Existing `schemaVersion: 1` cron and `every_minutes` definitions retain their
behavior. Existing `code-review` and `qa-sweep` defaults are unchanged.
`delivery-code-review` ships disabled. The former `delivery-qa` default is
retired and is not seeded; hands-on QA is `qa-sweep` and `qa-full-sweep`. An
unmodified seeded copy of that retired default is removed by managed-asset
refresh. A locally modified copy stays in the catalog until that refresh, and
`orbit doctor` warns that the default is no longer shipped; refresh then keeps
the operator's bytes under `.orbit/.retired-managed/` instead of deleting them.
Initialization
does not overwrite existing workspace definitions. After-landing review is
`delivery-code-review`'s own `enabled` flag (`orbit auto-task enable|disable
delivery-code-review`) [ORB-13992]; the deprecated
`operation.review_policy = after-landing` no longer enables it. See the [review
gate](../../review-gate/2_design.md). The shipped defaults carry a
`__ORBIT_BASE_BRANCH__` placeholder for `branch`; `orbit workspace init` and
`orbit workspace sync` render it to the workspace's registered base branch, so a
`main`-based workspace observes `main` rather than another repository's
integration branch. An unedited seeded definition is refreshed onto a changed
base branch by the next sync; an edited one is preserved and must be updated by
hand.

Use one schedule form. A delivery auto-task uses:

```yaml
schemaVersion: 1
name: delivery-code-review
enabled: false
schedule:
  deliveries_landed:
    branch: main  # rendered from the workspace base branch when seeded
    threshold: 3
    max_wait_minutes: 360
    coverage: landed_code_review_v1
    max_items: 20
    retries: 1
# Retain the normal template, dedupe and attribution fields.
```

`owner_machine` is optional and selects the stable registered machine ID shown by
preview. Omitted, the definition is owned by the machine registered as this
workspace's owner, so an unambiguously owned workspace needs no redundant
per-definition configuration. Cmd supplies both the local identity and the
registered workspace owner through the runtime binding; Core does not read the
registry itself. An explicit `owner_machine` stays authoritative and overrides
that default, and because the epoch is derived from the resolved owner, dropping
an explicit owner that names the same machine keeps the consumer's state, frozen
batches, receipts and coverage.

A machine that is not the resolved owner fails closed as `owned_elsewhere`: it
reconciles work it already admitted and admits nothing new, so a replica cannot
claim a workspace by omitting the field. When no owner can be resolved at all —
no registered workspace owner, or a workspace record and replica checkout naming
different owners — an enabled definition reports `ownership_unresolved` rather
than `disabled`, and `disabled` continues to mean the operator disabled it.
Preview, inspection and real evaluation report the same effective owner and the
same refusal, and so do the two surfaces an operator reads first [ORB-12867]:
`orbit auto-task list` renders such a definition as `skipped` rather than
`enabled`, with the refusal, the resolved owner machine and this host in its
`skipped_reason` (table and `--format json` alike), and `orbit doctor` warns
under `automation-consumers` instead of reporting `ok`. Both stay quiet for a
definition this host owns and for one the operator disabled, where `disabled`
already says why nothing fires; `orbit doctor` also skips the
`automation-consumers` ownership warning for `delivery-code-review` on a replica
whose configured owner and registered workspace owner both match the
definition's resolved owner. Neither surface changes who may admit: an
unadmittable definition was already refused and stays refused. Fix it by
registering the workspace owner or by setting `owner_machine` explicitly.
Reassigning ownership is a definition change: retain and settle the old owner's
debt and preview the new baseline first.

A delivery review definition mints its tasks with the crew named in its own
template, exactly like any other auto-task, with one exception: while
`workflow.purpose_crews.review` is set, `delivery-code-review` mints with that crew
instead [ORB-13896]. The crew is applied at mint time and is not part of the
consumer's epoch. While this consumer is enabled, `orbit doctor` also fails its
`review` row when the consumer is missing, unowned (except on a replica whose
configured owner and registered workspace owner both match
`delivery-code-review`'s resolved owner), wedged, stalled, held for
an operator, on a branch or crew that does not resolve, or when its observed
commit trails `refs/remotes/origin/<branch>` and the oldest unobserved
first-parent commit has waited at least the batch's `max_wait_minutes`, even
if newer pending commits are recent (or that remote history has diverged, or the remote-tracking
ref is missing after a cursor exists). The row names the observed commit and
the remote-tracking head. It does not fetch; the observation pass is what
updates that ref. The same row, `orbit config show` and the drain probe report
whether it is on and when its next batch is due. See the
[review gate](../../review-gate/2_design.md).

The coverages a new delivery trigger may select are `landed_code_review_v1` and
`scoped_security_review_v1`. The security coverage fires immediately on a delivery
that touches a trust boundary or an unmapped path, without waiting for `threshold`
or `max_wait_minutes`, and a before-PR code-review certificate never excludes a
landing from it. The optional `security_policy` (`boundaries`, `low_risk_paths`)
extends the built-in path rules and is accepted with either coverage. With
`landed_code_review_v1` it also classifies each landing: a trust-boundary or unmapped
landing makes review due at once, and every batch carries a security scope that its
coverage evidence must settle, even when all its landings are low risk. Changing it leaves the existing consumer held
with its debt retained; `recover --adopt-settings` refuses with
`security_policy_changed` when it differs from the recorded one. Restore the
recorded definition to resume that consumer under its existing policy.
`integrated_qa_v1` is retired. Persisted batches, coverage evidence, automation
state, and a not-yet-refreshed definition still decode it; auto-task add and a
schedule update refuse to select it. Threshold must be
positive and at most `max_items` (maximum 50). Maximum wait is positive and retries
are 0–5. Defaults are 50 items and zero retries; the shipped
`delivery-code-review` definition sets one retry, so a single unusable evidence
file does not hold its batch for an operator. Retries have five-minute backoff
and a captured 24-hour automatic-retry deadline. A task waiting for approval is
still the same action; waiting does not mint another task. A task that closes
(done, rejected or archived) without accepted evidence — none attached, or bytes
that fail validation — settles its attempt: the coverage gap is retained, the
reason (including any parse error) is recorded on the attempt, and the next
attempt is admitted within the captured budget. A spent budget holds the batch
as exhausted for an operator. An action never stays `admitted` behind a terminal
task. Jobs are replaced the same way only once known to have stopped.

For job-only routines, replace `trigger.cron` with the same
`trigger.deliveries_landed` object, retain `target: job:<existing-job>`, use
`policy.overlap: forbid`, and pin at most one host. The existing routine placement
and pause controls still apply. Routine retry limits may reduce the delivery
budget. Normal job admission still checks capacity and grants.

The existing CLI supports `orbit auto-task add` / `update` with
`--deliveries-landed '<JSON trigger object>'`, mutually exclusive with cron and
interval flags. MCP add/update accept the same object in `schedule`. Creation
remains disabled. Preview a definition before enabling it to inspect the
resolved owner:

```sh
orbit auto-task show delivery-code-review --preview --json
```

For a new disabled definition with no recorded state, preview reports the
resolved owner and `disabled` without reading the branch head, so there is no
proposed baseline to inspect yet. Resolve ownership before enabling. Once the
owned definition is enabled but has not had its first real evaluation, preview
projects the configured branch head as `would_baseline` without writing state.
After an evaluator pass records a baseline, preview reports that recorded
baseline and any existing debt. It reads the configured integration branch,
independent of the executor worktree HEAD, and never creates tasks, submits jobs
or moves checkpoints. The first enabled observation records an explicit baseline
exclusion; it does not certify that old history was examined. Source repository
identity and branch are retained.

To migrate, first inspect and disable the corresponding legacy time-triggered
consumer, finish any existing open sweep, review the delivery template, resolved owner and branch,
preview its baseline, and explicitly enable the delivery definition through the
existing toggle surface. Enable the existing scheduler routine/clock separately
if needed. No shipped change activates live automation or imports prose cursors
as coverage. Manual mint remains unconditional and has no automatic batch claim;
`skip_if_open` prevents new automatic admission while a manual instance is open.

## Delivery identity and source gaps

A provider PR is one landing, even when it closes an epic and several tasks or
spans several rebased first-parent commits. Provider commit associations establish
the span; a task marker never establishes identity. Squash and merge anchors use
the same PR key. Manual PRs need no Orbit task. A distinct revert is a new landing.
A no-diff PR, task completion or epic closure alone contributes zero.

Each delivery's `task_ids` come from the landing record, never commit text. A PR
delivery lists every task carrying its `github-pr:<number>` reference, which
promotion stamps on each bundle member before the merge. It also lists the task
of every handoff the owner accepted for that exact repository, landing branch and
PR number: a distributed-drain follower's PR carries no reference on the owner's
task, so the accepted handoff is the record that names it. A direct landing lists
its run's submitted `task_ids`; a handoff landing that fast-forwards an
owner-local candidate lists the handoff's task. When the record names no task, `task_ids` is
empty and `unattributed` says why (`no_landing_task`, or
`task_records_unreadable` on a checkout that cannot read task records); a task
store read failure defers the pass instead. `auto-task show` displays both
fields. Facts recorded before attribution keep their empty `task_ids` and carry
no `unattributed` reason.

The direct-delivery owner retains its authorized before/after intent before a
fast-forward merge. It counts only after the exact resulting commits and trees
are verified on the configured branch. If the owner stops immediately after Git
merges, the next source observation can recover from that intent. A multi-commit
bundle remains one delivery. Unattributed commits and unavailable/ambiguous
provider evidence remain explicit obligations; they are not zero-change results.

Each pass reads at most 200 new first-parent commits, makes bounded provider
lookups, and revisits unresolved identities with a rotating cursor. Commands have
a two-second limit, a one-MiB output limit and a shared 30-second source budget.
Provider lookup work stops early to leave time for classification. State admits
at most 1,000 pending landings and 5,000 commits; backpressure stops new observation
while already retained debt remains eligible for admission. A batch is at most
one MiB. Missing objects and non-ancestral history fail closed.

## Evidence submission

Every automatically minted task contains the immutable batch input and a complete
JSON evidence template. Inspect its exact `(from_exclusive, through_inclusive]`
range, including unattributed neighbors. Fill in the actual checks and findings,
replace the action ID placeholder with the current task ID, and attach:

```sh
orbit tool run orbit.task.artifact --input '{"action":"put","id":"<assigned task>","source_path":".orbit/tmp/automation-coverage.json","path":"automation-coverage.json"}'
```

The version-2 schema has these required fields:

| Fields | Required meaning |
| --- | --- |
| `schema_version`, `batch_id`, `consumer`, `epoch`, `input_digest` | Exact frozen identity; version is 2. |
| `action_id`, `attempt`, `coverage` | This admitted action and examination class. |
| `from_exclusive`, `through_inclusive` | Exact objects, each with `commit` and `tree`. |
| `examined_commits`, `examined_deliveries` | Complete ordered arrays of commit-SHA and delivery-key strings from the input, not frozen objects. |
| `examination_complete` | True only when all obligations were examined. |
| `delivery_examinations` | One entry per frozen delivery, described below. |
| `checks` | Nonempty array of objects with nonempty string `subject`, `method` and `observation` fields. |
| `findings` | Array of finding reference/description strings; it may be empty. |

Each `delivery_examinations` entry names its `delivery` key and records what
the reviewer read:

| Field | Required meaning |
| --- | --- |
| `examined_paths` | Changed paths of the delivery that were read. |
| `skipped_paths` | Changed paths not read, each `{path, reason}` with a nonblank reason. |
| `verdict` | `"clean"`, or `{"findings": [<finding task IDs>]}` with at least one entry. `delivery-code-review` enters a confirmed defect with no filed task ID as `unfiled: <path>: <defect>`. |
| `rationale` | Why the verdict holds: at least 40 characters, different for each delivery. |

Examined and skipped paths together must be exactly the paths `git diff
--name-only --no-renames <before.commit> <after.commit>` lists for that
delivery, which the owner reads from the verified source at settlement. A
missing, duplicated or extra path, or a missing entry, is refused with a typed
reason (`missing_delivery_examination`, `duplicate_delivery_examination`,
`examined_paths_mismatch`, `skipped_path_without_reason`, `invalid_verdict`,
`trivial_rationale`). Version-1 evidence named commits only, which a reviewer
can write without reading anything: settlement refuses new version-1 bytes as
`unsupported_schema_version`, while receipts accepted under version 1 stay
settled and still read.

A review task must also carry its agent's own execution summary. While the
task is open, evidence waits for it; once the task closes with no summary, or
only the summary Orbit derived from its evidence at delivery, the attempt
settles as `review_closed_without_execution_summary`: coverage stays owed and
the retry budget applies. `orbit auto-task show` reports the reason on the
active attempt.

`orbit.task.artifact` action `put` — and any task update attaching
`automation-coverage.json` — refuses a file that does not parse as this schema
and stores nothing, returning the field/index and parse error (for example
`checks[0].observation: invalid type: map, expected a string at line 137 column 4`).
Correct that field using the assigned task's evidence template, preserve its
version and frozen identity, then re-put the corrected file inside its run.
For a local task with an open delivery batch attempt, the put also requires the
task's own Orbit run and compares the evidence's frozen identity with that
attempt before storing it. A mismatch stores nothing; restore the frozen fields
from the assigned template and re-put in the same run. Settlement still checks
identity, membership, completeness, authority and the examinations. Claimed
work carries its evidence through the owner handoff for settlement.

For example, the following checks/findings fragment has the correct element
shapes. Replace the examples with actual observations and finding references;
use `"findings": []` when there are no findings. Batch/action IDs, `consumer`,
`epoch`, `input_digest` and each `commit`, `tree`, delivery key, path and finding
reference are strings, not copies of frozen objects. Verdict findings also contain task-ID strings:
`{"findings":["<finding task ID>"]}`.

```json
{
  "checks": [{
    "subject": "src/lib.rs",
    "method": "git diff <before> <after> -- src/lib.rs",
    "observation": "The error branch drops the caller's retry token."
  }],
  "findings": ["<finding task ID>: retry token lost; introduced by <culprit task ID> at <commit SHA>"]
}
```

Unknown fields, changed identities, partial membership, empty checks, unavailable
source objects or false completion cannot advance coverage. Findings may remain
open after complete examination. Skipped required checks mean incomplete evidence.
Task `done`, process success, summary prose and ordinary attachments are insufficient
on their own.

Authority comes from the transport-supplied executor run, its persisted task
assignment and the task's assigned run ID. A self-reported model name is attribution,
not authorization. The artifact Store writes the reserved
`automation-evidence-authority.json` with the run and exact content digest under
the existing task lock. Callers cannot upload that reserved artifact. This also
works through the checkoutless hub: the hub retains origin, while the batch owner
verifies its source and run assignment during evaluation. An upload without valid
executor context can be stored, but cannot certify coverage.

A review task a follower claimed runs on a host whose run records the owner
never holds. Its put reaches the owner as a claim mutation, and the owner writes
the witness in the same commit as the bytes, also naming the claim it
authenticated and the follower machine. Settlement verifies that witness
against the owner's claim journal: the claim was admitted for this task to that
machine and bound to exactly that run, and the task still links that run and
machine. It does not need a live claim, so coverage stays verifiable after the
claim lands, and it reads no mutation receipts, which are pruned a week after
settlement. A witness without a claim never certifies a follower's run.
Coverage a follower submitted before owners stamped claimed puts has no witness
and stays `unauthorized_submitter`; the only supported recovery is an audited
`orbit auto-task recover <name> --reissue-action --reason <why>` over the same
frozen obligations. No witness is added to, and no artifact rewritten on, the
earlier task.

For a job-only routine, the assigned job returns a `coverage_evidence` object in
an existing persisted step result. It must match the immutable `input.automation`
batch and the admitted run ID. No additional tool is needed. Once a terminal
job's owner is confirmed stopped, missing coverage evidence settles the attempt
as failed and leaves coverage owed. Only an ordinary `Failed` run can use the
frozen automatic retry budget. `Held` and `Timeout`, like cancellation and
interruption, require explicit operator recovery; they report `needs_attention`
instead of remaining `batch_pending`. A terminal record whose owner is still
alive or cannot be proved stopped continues waiting.

## Inspection and recovery

`orbit auto-task show --json`, routine status/show and
the dashboard expose baseline, observed/covered boundaries, pending membership,
unresolved evidence, active attempt/action and recent accepted receipt metadata.
Open **Delivery coverage** on a dashboard operation card to inspect the immutable
input, gaps and validation reason. **Accepted evidence** downloads the accepted
bytes; replacing the current task artifact does not change that receipt. Usage is
shown as unknown until an authoritative measurement exists.

Every delivery diagnostic also carries `ownership`: the resolved
`owner_machine`, the `authority` that supplied it (`definition`, `workspace`,
`missing` or `conflicting`) and whether it is `owned_here`.

Read-only inspection reports persisted scheduling reasons including
`awaiting_baseline`, `disabled`, `owned_elsewhere`, `ownership_unresolved`,
`definition_changed`, `open_instance`, `threshold_reached`, `max_wait_reached`,
`batch_pending`, `retry_backoff`, `retry_deadline_expired`, `needs_attention`,
and `evidence_unavailable`. A delivery auto-task whose edit the next tick would
adopt automatically reports the reason it will have once adopted; one held at
`definition_changed` also carries `refusals`, naming why it was not adopted. It
does not fetch source or provider evidence: source history failures are reported
by an evaluation run, not fabricated by inspection.
The one source fact inspection does read is whether the configured branch
resolves: a consumer that has no baseline yet and whose branch git cannot
resolve reports that failure in place of `awaiting_baseline`, because no tick
will ever end that wait.

A failed source command never defers with a bare token. The reason carries the
command line and the first line of its stderr, for example
`evidence_unavailable: git rev-parse --verify --end-of-options
refs/heads/agent-main^{commit}: fatal: Needed a single revision`, and the same
text appears in the sweep row, `orbit auto-task show` and
`orbit auto-task recover`. A branch that does not exist is a definition error,
not backpressure: `orbit doctor` reports every enabled definition this host owns
whose branch does not resolve under `automation-consumers`, naming the branch,
git's text and the fix (point `schedule.deliveries_landed.branch` at the
workspace base branch, or create the branch). The same check reports
enabled definitions whose resolved owner is not this host, naming the refusal
(`owned_elsewhere` or `ownership_unresolved`), the owner machine and this host's,
and pointing at `orbit auto-task show <name> --preview` for the coverage debt it
is holding. The ownership warning skips `delivery-code-review` on a replica
when the resolved owner matches the registered workspace owner and the replica's
owner. The check also reports a consumer *wedged* on a claimed or admitted
action whose task closed without acceptable evidence, reporting its terminal
status and recorded validation reason. Evaluation settles such an action even
while its definition has changed, so a wedged consumer indicates that evaluation
has yet to reach it. The remediation names `orbit auto-task recover <name>
--reissue-action --reason <why>` and `orbit auto-task reset`.
An unminted retry can retain the closed task's failure reason while its own
action ID is empty. Recovery checks the preceding attempt's durable action
key and terminal outcome; it does not mistake that scheduled retry for a live
task. Adoption alone preserves its attempt, backoff and frozen obligations,
and explicit reissue remains available without discarding any debt. A minted
retry is checked against its own task, and an unknown or open action still
refuses recovery. These checks also apply when settings change on a later
tick, after the original task was reconciled.
Validation failures such as `unauthorized_submitter`, `batch_or_attempt_mismatch`
and `incomplete_examination` remain attached to the relevant admission or evidence
operation. State read failures are reported separately; corrupted delivery state is
never treated as a new baseline.

Observation, admission and coverage are separate durable transitions. A claimed
batch replays the same task/job action key after a crash. Job admission atomically
seeds ordinary pipeline state. Accepted receipt bytes and the coverage checkpoint
commit in one transaction, so replay accepts once. Later arrivals remain outside
the frozen batch and become the next obligations.

Disablement retains debt and still permits reconciliation of an already admitted
action. Definition edits retain the old epoch/input and pause new admission; restore
the original definition to resume that epoch, or adopt the new one through the
audited recovery below. Do not delete state to clear an error.
Unreadable existing task bundles are retained for repair rather than erased during
key replay. Restore missing source objects or repair the recorded bundle before
retrying. Exhausted, failed and waived states are distinct from coverage; waivers are explicit through the existing definition update:

```sh
orbit auto-task update delivery-code-review --waive-batch <batch-id> --waiver-reason "<reason>"
orbit tool run orbit.auto_task --input '{"action":"update","name":"delivery-code-review","waive_batch":{"batch_id":"<batch-id>","reason":"<reason>"}}'
```

Waiving needs operator authority on both routes (`orbit.auto_task.stop_review`).
Only the current settled failed/exhausted batch may be waived. The archived
disposition removes its landings from threshold eligibility, retains the full
code gap and never advances coverage. A later examination can still cover that
code as neighboring context. The waiver is recorded before the response is built,
so the command exits zero even when the definition's `required_tools` names a
tool that is no longer registered; that problem is reported as a `warnings`
entry, not a failure.

### Recovering a consumer stalled by a settings change [ORB-12295]

Retuning a threshold, wait, batch size, retry count, template, crew or dedupe
moves the definition's epoch. For an enabled delivery auto-task owned here, the
next evaluation adopts such a settings-only edit itself [ORB-14033]: it runs the
same refusals and the same audited recovery as `--adopt-settings`, under a
recovery record attributed to `system:automation` whose reason names the
changed settings, and keeps every covered, pending, unresolved, waived and
excluded landing and every receipt. It logs one warning (`<name>: settings
changed (threshold) — adopted automatically, coverage debt retained`), files one
friction deduplicated on the consumer and its old and new identity, and
continues the same pass, so the consumer keeps admitting and `orbit doctor`
stays healthy. Later ticks see the adopted identity and repeat nothing.

The evaluator never adopts an edit `--adopt-settings` would refuse — a changed
branch, repository, owner machine, coverage class or security policy, or an
action still claimed or admitted whose task remains open or whose liveness is
unknown — nor one it cannot judge alone: legacy state with no recorded
trigger (`coverage_unverifiable`), a state-member consumer, or a consumer
already stalled for an operator (`consumer_stalled`). Those still report
`definition_changed` and admit nothing while every obligation stays retained.
`orbit auto-task show --json` carries the refusals, and the `review` doctor row
names them (`not adopted automatically: branch_changed`). Delivery routines are
never adopted automatically.

For those cases, `orbit auto-task recover` is the supported way forward for a
delivery auto-task. It never waives a batch, advances the covered cursor,
reopens a terminal task or edits a state file.

Preview first; with neither operation flag the command only reads:

```sh
orbit auto-task recover delivery-code-review --json
```

The preview reports the consumer key, the recorded and configured epoch, the
settings that differ by name, the retained debt (covered/observed boundaries,
pending landings and commits, unresolved evidence, waived and excluded landings,
accepted receipts), the frozen obligations of any stalled action, the refusals
that apply, and the audited recoveries already recorded.

Adopt the retuned settings, then reissue an action that closed without accepted
evidence, in one explicitly authorized request:

```sh
orbit auto-task recover delivery-code-review \
  --adopt-settings --reissue-action \
  --reason "adopt tonight's review threshold and re-examine the unpaid landing"
```

Adoption replaces only the recorded configuration identity. The covered cursor,
pending window, unresolved evidence, waived and excluded landings, accepted
receipt bytes and the frozen batch all arrive unchanged, and the replaced
identity is retained in an immutable recovery record.

A reissue authorizes exactly one further attempt over the *same* frozen batch:
the next evaluation admits a new task under a new action key, carrying the
identical obligations and naming the action it replaces. The closed task is left
exactly as it settled — nothing reopens it — and the authorized attempt has its
own 24-hour admission deadline rather than a widened retry policy. Coverage
still requires complete evidence from the reissued task's assigned executor;
evidence frozen against the replaced attempt cannot certify it, and a second
failure settles the batch again until another explicit reissue.

Any refusal aborts the whole request before the write, naming every reason that
applied: `unknown_consumer`, `member_consumer`, `owned_elsewhere`,
`ownership_unresolved`, `branch_changed`, `repository_changed`, `owner_changed`, `coverage_changed`,
`coverage_unverifiable`, `active_execution`, `settings_unchanged`,
`recovery_mode_conflict` (replay combined with adopt or reissue),
`security_policy_changed` (the path rules differ from the recorded policy),
`no_settled_action`, `action_evidenced`, `definition_changed` (a reissue that
does not also adopt the identity it would run under) or `missing_authorization`
(no reason or actor). A change of workspace, owner machine, repository, branch
or coverage class is never adopted: those change what the retained debt means,
so settle the old consumer's debt and preview a new baseline instead. A changed
`security_policy` is also never adopted because it changes how retained debt is
classified. Restore the recorded definition and let the old consumer settle its
debt under that policy. To move to a new policy, settle all old-policy debt
first. Then update the policy, preview `orbit auto-task reset <name> --json` and
inspect the new baseline. Apply the reasoned reset only after confirming it
will not discard outstanding obligations; reset starts the new consumer
position at the branch head. An action
that is claimed or admitted and still live has to settle first. A claimed or admitted action whose task
is already terminal without evidence its settlement would accept counts as
settled: it is reissuable and does not refuse as `active_execution`, even
before an evaluation has run. This includes a task minted before a crash left
its id unrecorded on the claim: the consumer looks up its permanent action key
without replaying creation against the edited definition. Read failures keep
liveness unknown and continue to refuse recovery.
The liveness proof is tied to the inspected consumer generation: a concurrent
admission defers recovery instead of treating the replacement action as closed.

A tick reconciles the closed task before judging a compatible settings edit.
When the frozen retry budget remains, it schedules the next attempt with its
existing backoff and adopts the edit in the same pass. Pending deliveries,
accepted receipts and frozen obligations remain unchanged; terminal tasks are
never reopened. An exhausted batch still requires explicit reissue. Before
that tick, doctor's review row reports the closed task's status and gives
the recover command, adding `--adopt-settings` when the recorded identity is
stale. Reset is not needed to retain the debt.

Only this host, as the resolved owner, may recover its own consumer, and only
delivery auto-tasks are covered: delivery routines and state-member consumers
still follow the restore-the-definition path. A consumer baselined before its
resolved trigger was recorded proves its examination contract from the frozen
batch instead; one with neither is refused as `coverage_unverifiable`.

Verify a recovery from its own response, whose `applied` names exactly what
changed, and afterwards from a fresh preview: `history` carries the audit
record, and `orbit auto-task show delivery-code-review --json` must still report the same
covered boundary and pending membership as before.

### Replaying a consumer after a legitimate branch rebase [ORB-12312]

Use the separate replay mode only when evaluation reports `history_diverged`.
The flag alone is an inert preview:

```sh
orbit auto-task recover delivery-code-review --replay-history --json
```

The preview captures the configured branch head and consumer generation, shows
the unique orphan-to-canonical mapping proof, and lists newly inserted delivery
keys that will remain unpaid. Apply the already-previewed repair with an audit
reason; settings adoption and action reissue cannot be combined with this mode:

```sh
orbit auto-task recover delivery-code-review --replay-history \
  --reason "reconcile the verified Sep 8 content-preserving rebase"
```

Replay never rewrites Git. It preserves the baseline, covered cursor, accepted
receipts, waiver records, and the complete active batch/action/input digest.
Pending deliveries, unresolved commits, and provider associations are replaced
only through stable delivery keys and exact commit mapping; inserted commits use
the normal provider association path. A retained waived or excluded landing
stays waived or excluded, keeping its certificate and decision time, and moves
onto exactly the mapped images of its commits. That lets an excluded prefix
retire, and lets an accepted batch clear waivers and exclusions, against
canonical commits. A replay that cannot restate such a landing over that exact
mapping is refused. A mapped unresolved-only orphan keeps its
exact reason on the canonical commit without acquiring a fabricated provider
association. Retained provider associations keep their PR identity and map
their shared delivery anchor through the complete proven commit mapping;
replay refuses an anchor without that proof. State and its immutable recovery
record commit in one generation-fenced transaction. The command also compares the
captured branch head immediately before that transaction and refuses a moved
head. Restore unavailable objects or provider evidence and retry; do not reset
the consumer or treat missing proof as coverage.

### Automatic replay, and the stall that replaces a silent retry loop [ORB-12346]

`history_diverged` no longer defers forever. When observation reports it, the
evaluator runs the same replay proof `--replay-history` previews, in the same
pass:

- **The proof succeeds** — every observed commit maps onto a canonical commit
  with an identical `.orbit` tree and parent-relative patch. The evaluator
  applies the replay itself under a recovery record attributed to
  `system:automation`, files one friction so the rewrite is not invisible, and
  keeps observing. The tick reports `history_replayed`; the next tick is
  ordinary observation. No operator is in the loop for a proven-safe rebase.
- **The proof is refused** — `history_mapping_ambiguous`, `history_debt_lost`,
  `history_contract_drift`, `provider_proof_unavailable`,
  `coverage_unverifiable` or any other refusal. The consumer records a
  `stall` marker naming the orphaned revision, the head, the refusal and the
  obligations it could not map; files one friction carrying that list and the
  two commands that clear it; and stops evaluating. The live tick reports
  `stalled: history_diverged` — but a default `orbit clock tick` does not
  print it: the default output filters out the `delivery` row, so
  `orbit clock tick --json` or `--verbose` shows the reason [ORB-39238]. For a delivery
  auto-task, `--dry-run` cannot record the stall or attempt the replay, so a
  newly detected divergence appears there as an `error` row naming
  `history_diverged`, not as `stalled: history_diverged`. A dry run shows
  `stalled: history_diverged` only for a stall a live pass has already
  recorded.
  `recover`'s stall classifier reports
  `history_diverged` rather than `not_stalled`, and `orbit doctor` lists the
  consumer under `automation-consumers`.

Frictions are deduped on repository, branch, reason and the orphaned revision,
so repeated ticks and every sibling consumer watching the same branch share one
record. The eventual recovery or reset links it (`friction_id`).

Deferred reasons are classified rather than treated alike.
`history_diverged`, `repository_changed`, `provider_identity_missing` and
`state_missing` are *stuck*: they read identically on every future tick, so they
stall the consumer instead of retrying. Everything else — `source_backpressure`,
`concurrent_evaluation`, `source_deadline`, `source_budget`, `source_fetch_failed`,
a superseded claim — keeps the silent retry and writes nothing, because marking
a transient deferral would put a fenced state write on the path of the pass
that is making progress. `source_fetch_failed` is that retry: the pass does not
fall back to the local branch, and it does not advance the cursor. A later
doctor read still sees the remote-tracking ref from the last successful fetch,
so a cursor that has fallen behind past `max_wait_minutes` is not reported `ok`.
A fetch that keeps failing while that ref is missing, or still matches the
cursor, is visible on each tick as `source_fetch_failed`; doctor does not
contact the network to rediscover it.

A `history_diverged` stall escalates immediately: as soon as the proof is
refused it is logged once at `warn` and filed once as friction, with no
60-minute wait. A recorded stall for any other stuck reason that outlives
60 minutes (fixed since [ORB-22808]) is likewise logged once at `warn` and
filed once as friction; before that window it is recorded but quiet. A
`history_diverged` stall clears itself only when the orphaned revision is
provably reachable from the branch head again, which moves no debt and needs no
audit.

`crew_os_ineligible` is a held admission rather than a deferred reason. Before
it mints a claimed batch's review task, the evaluator runs the review-pool
query: it first drops every `workflow.purpose_crews.review` member whose
executor declares a `host_os` outside the definition's `os:` tags, then drops
every remaining member whose Muse or Antigravity model this host's provider
account was verified to refuse. When no eligible member remains, the claim
stays as it is and the consumer records a stall whose `crew_hold` names the
definition, the pool key, each OS-excluded crew with its executor and `host_os`,
each model-refused crew with its model and when the refusal lapses, and the tags;
the tick reports `stalled: crew_os_ineligible` instead of an error —
though a default `orbit clock tick` does not print it, because the default
output filters out the `delivery` row; `orbit clock tick --json` or
`--verbose` shows the reason [ORB-39238]. Every later live tick asks again and refreshes
the names. `--dry-run` cannot find a new hold, because it never admits a claim:
a claim without a recorded stall reads `batch_pending` there, and a new due
claim reads its due reason. The hold clears once an
evaluation admits a positive-weight crew that passes both filters the hold
still applies: the task's effective `os:` tags, and provider-model access
on this host and account. An OS-only
hold (nothing model-refused) clears at the first evaluation whose
configuration admits an OS-capable crew. A model-refusal hold clears once a
refusal lapses, once a verified success of its model lands on this host and
account, or once the pool admits an OS-capable crew whose model is not
refused there; editing `os:` tags alone cannot clear a refusal. A mixed hold
also clears when an existing OS-compatible member becomes eligible because
its model refusal expires or a newer verified success for that model is
recorded on this host and account; adding a compatible replacement is
optional. Each tick recomputes both filters, and the held batch mints once any
positive-weight member passes both.

Clearing the hold and minting the claim are separate steps. The pass that
clears the hold continues into admission, so an attempt that is out of backoff
and still within its deadline mints in that same pass. A retry (attempt 2 or
later) whose deadline passed while it was held mints nothing. That pass marks
the attempt `exhausted` with reason `retry_deadline_expired`, clears the stall
and reports `retry_deadline_expired`. The deadline is `retry_until`, 24 hours
after the batch is created, or the reissue window when an operator reissued the
attempt. Ticks after that report `needs_attention` until an operator reissues
the attempt over the same frozen obligations with
`orbit auto-task recover <name> --reissue-action --reason <why>`. While the hold
persists the deadline is not checked: each live tick keeps reporting
`stalled: crew_os_ineligible` (visible with `orbit clock tick --json` or
`--verbose`, since the default output filters out the `delivery` row;
`--dry-run` shows the stored marker but never checks the deadline) [ORB-39238], so an
expired retry surfaces only on the tick that clears the hold. Read-only
inspection does not wait for the hold: it reads the deadline from persisted
state and can show `retry_deadline_expired` for that claim before the tick
does. A first attempt has no deadline check at admission and mints when the
hold clears, however long it waited.

No recovery or reset is needed for the hold itself, and its friction (after the
window) names the configuration change that clears it instead of those commands.
An expired retry deadline is the exception: it needs the reissue above.

`--dry-run` previews stored state and runs no replay or admission. It attempts
no automatic `history_diverged` replay and no crew admission, so it cannot
record a new stall or hold. It does not refresh the names in a recorded
`crew_os_ineligible` marker, and it does not clear a hold or a
`history_diverged` stall, even one the branch has since converged over. It
never reaches the retry-deadline check, so a held retry does not show
`retry_deadline_expired` in preview. The live order stays as described above:
clear the hold, check the deadline, then admit. `--json` and `--verbose` change
only what prints, and they run the live evaluator. A default `orbit clock tick`
keeps its output filter; `--dry-run`, like `--verbose`, prints every row [ORB-39258].

### Resetting a consumer whose debt cannot be reconciled [ORB-12346]

`orbit auto-task reset` is the audited counterpart to recovery: the only
operation that *forgets* obligations. Use it when no recovery can repair the
consumer — a destructive rewrite, or pre-0.21.0 state with neither a recorded
trigger nor a frozen batch, which recovery refuses as
`coverage_unverifiable`.

Without `--reason` it previews and writes nothing:

```sh
orbit auto-task reset delivery-code-review --json
```

The preview names the consumer key, its generation and epoch, the debt that
would be forgotten (pending deliveries and commits, unresolved evidence, waived
and excluded landings, accepted receipts), any executing action, a recorded
stall, and the head the consumer re-baselines at.

```sh
orbit auto-task reset delivery-code-review \
  --reason "agent-main was rewritten past the observed commit"
```

An apply writes one immutable record into the recovery history
table — kind `reset`, carrying `by`/`at`/`reason`, the previous epoch and
generation, the forgotten-debt inventory, the abandoned action and the new
baseline — drops the consumer row in the same transaction, and deletes the
`refs/orbit/automation/<consumer digest>/*` pins of the forgotten batches. The
next evaluation seeds a fresh baseline at the configured branch head *with* its
resolved trigger, so a later recovery can always prove its coverage contract.

Reset has deliberately no compatibility refusals: a branch, repository, owner or
coverage class that moved is exactly when it is needed. It refuses
`action_executing` unless `--force` is passed (the admitted task or run is
abandoned, not cancelled) — an admitted task already terminal without acceptable
evidence is not executing and needs no `--force` — `member_consumer`, `unknown_consumer`,
`owned_elsewhere` and `missing_authorization`. Forgotten debt is not coverage:
the discarded landings never appear in a receipt, and the record is the only
trace they existed.

Both preview and apply bind action liveness to the exact inspected consumer
snapshot, including its generation and action identity. If an evaluation settles
that action or admits a retry before reset loads the checkpoint, reset returns
`concurrent_evaluation` before deleting state, writing an audit record or releasing
pins. Inspect and retry against the current consumer. `--force` permits abandoning
a live action in that inspected snapshot; it does not bypass concurrent movement.

## Rollback and limits

Disable delivery definitions and allow admitted work to settle before rolling back.
Move unsupported delivery YAML outside the old binary's discovery directories;
retain the existing legacy definitions/cursors and all host database/task data.
Re-enable legacy scheduling only deliberately. Auxiliary admission tables preserve
the existing task/allocator format. The reserved authority file is an ordinary
artifact in the existing manifest format, so older readers can retain it. New host
Store feature records do not replace the old scheduler state or require a new DB.

Source objects are pinned under `refs/orbit/automation/<consumer digest>/<batch>/`.
Retain those refs while any obligation is unresolved and throughout the desired
audit window. Explicit retention cleanup after that window may delete the refs;
no automatic GC policy is added here. `orbit auto-task reset` deletes the pins of
the batches it forgets, and records which ones it released.

State-member attempts pin their frozen source in a namespace owned by one
Orbit root and workspace [ORB-14164]:
`refs/orbit/pins/v1/<owner digest>/<attempt id>`. Several roots and workspaces
can share one Git common directory while each keeps its consumers and runs in
its own store, so only the owner's state can prove a pin unused. The owner is
the canonical Orbit root, the workspace partition, the machine identity and the
canonical Git common directory; the digest of that record names the namespace,
and the record itself is written once, create-only, under
`refs/orbit/pin-owners/v1/<owner digest>`. A canonical alias of a root resolves
to the same owner; a copied or moved root or repository resolves to a new one
and never adopts the pins it left behind. Attempt ids, receipts and action keys
are unchanged.

The checkpoint that settles, exhausts or retires the attempt releases its owned
pin once it commits; a retry keeps it, and a checkpoint that loses the
generation fence releases nothing. A release first requires the owner record to
match, then deletes the ref only while it still names the attempt's commit; a
refusal or failure is logged and leaves the pin. Admission refuses to pin into
a namespace whose record names another owner, and never rebinds an existing pin
to a different commit.

Releases before owner scoping pinned every attempt at the shared top level,
`refs/orbit/automation/<attempt id>`. Those pins carry no owner, so they are
never written or deleted by settlement or cleanup. `orbit doctor
--fix-automation-pins` reclaims this owner's leaked pins: under the routine
sweep lock it lists the owned namespace, then inventories this owner's
consumers and this workspace's live pilot runs, keeps every pin an in-flight
attempt or a live run names, and deletes the rest at their listed commit,
including a pin that only an accepted assessment names. It reports legacy pins
and other owners' namespaces as retained without listing their contents
([health-checks runbook](../../../runbooks/RB-10-health-checks.md#release-leaked-automation-attempt-pins)).

The source currently understands GitHub PR evidence and authorized local direct
landings. Other/manual direct changes stay unresolved until an authoritative
receipt exists. A history rewrite is replayed only on deterministic proof, and
otherwise stalls the consumer for an operator; nothing resets itself. Automatic
policy migration and complete usage accounting remain separately scoped work.
No review exclusions are inferred from tags or summaries, and QA coverage never
substitutes for review.

## Before-PR coverage exclusions [ORB-11333]

Passed before-PR certificates (see the [review
gate](../../review-gate/2_design.md)) are the only exclusion producer.
When observation first sees a landing, Core looks up passed certificates
whose final tree equals the landed tree, verifies that the certificate's
objects still exist and every task still has the reviewed meaning, and asks
`orbit_automation::review::exclusion` for the decision: same base tree, same
final tree, no contradicting managed landing record. When the provider
reports the landed pull request's head as a certificate's final candidate
commit, a landing on a base that moved after review is also excluded, with
assurance `rebased_clean`, if a conflict-free merge of the reviewed change
onto the actual base reproduces the landed tree exactly ([review gate
§7](../../review-gate/2_design.md#7-delivery-coverage)). A `landed_code_review_v1`
consumer moves an accepted landing into its `excluded` list; it does not
count toward the threshold, is absent from `examined_deliveries`, and does
not mint an examination receipt. An exclusively excluded prefix advances the
covered cursor and leaves the pending window so later uncovered landings can
still be observed. Interleaved exclusions travel with the next frozen batch
as readable context (`exclusions`) and retire with that examined range.
A decoded `integrated_qa_v1` record ignores exclusions entirely. New definitions
cannot select that coverage. A different base
tree outside that rule, any later edit, an unreviewed conflict repair, task drift, missing
objects, or an external landing race keeps the landing an ordinary
obligation. Inspection surfaces and the dashboard list
excluded landings with their certificate and assurance label.

## State preparation [ORB-11331]

> Failed-run triage is retired ([distributed-drain §7.2](../../distributed-drain/2_design.md#72-failed-run-triage)), but the `execution_failed`
> kind still parses and observes qualifying blocked incidents. Its retired stock target is skipped
> only when no valid workspace job with that name resolves. `finding_unverified` still parses but
> observes no members; `pilot_warnings_held` is retired at trigger load [ORB-22844].
> `preparation_eligible` schedules work.

The same routine sweep accepts `trigger.state`. `finding_unverified` [ORB-15662]
targeted `job:finding_verification_pipeline` until [ORB-22844] removed the stock job; the kind
still parses and observes nothing. The loader does not retire it by trigger kind: if a workspace
catalog defines a valid job with that name, the routine loads active but has no members; without
that job, the missing-stock-job rule reports the routine as retired. It observed review-filed bug findings (type `bug` tagged `code-review`,
`delivery-code-review`, `security-review` or `qa-sweep`) in `proposed`,
`someday` or `backlog` that carried no CONFIRMED verdict. See
[archived finding verification](../../_archived/finding-verification/2_design.md#7-state-trigger).
`execution_failed` targeted the removed stock job `task_triage_pipeline`. It continues to observe
qualifying blocked incidents and can submit the configured target when a workspace catalog defines
a valid job with that name; otherwise the missing-stock-job rule reports the routine as retired.
`pilot_warnings_held` targeted `job:escalation_triage_pipeline` and is retired with its seeded
`pilot_warning_triage.yaml` [ORB-22844]; the dashboard's Triage action still runs that job for
one held task. See
[Pilot warning holds](../2_design.md#61-pilot-warning-holds-pilot_warnings_held).
`block_escalated` is retired: final recovery decides blocked tasks, so the
seeded `blocked_task_triage.yaml` is gone and the loader skips a routine on that
trigger before target lookup, even if its target resolves; see
[Retired escalated blocks](../2_design.md#62-retired-escalated-blocks-block_escalated). Core
supplies authoritative task envelopes, pinned source and run/history evidence;
`orbit-automation::members` owns due decisions, material fingerprints, incident
identity, frozen attempts and receipt acceptance. Store uses its existing
consumer/coverage transaction and generation fence. No new database or clock is
introduced. Source retention uses an owner-scoped pin namespace: each admitted
attempt pins its source until it settles, exhausts or is retired (see
[Rollback and limits](#rollback-and-limits)).

The shipped `task_pilot.yaml` uses this state-triggered form, introduced in
[ORB-12745]. `orbit workspace init` seeds it with `enabled: true` in new
workspaces, resolving `owner_machine` from the host's registered machine ID
and `branch` from the workspace's registered base branch (the same branch the
delivery defaults observe). Existing workspaces keep their `enabled` setting.
The cron form it replaces is kept as a superseded template shape, so
`orbit workspace sync` refreshes an unmodified — or merely opted-in — cron
`task_pilot.yaml` onto the state form owned by this host, keeping `enabled`; a
cron file whose template-owned fields were hand-edited is preserved and
reported. For any other routine, migration is an explicit edit of that
definition: disable its old temporal owner, settle any existing run, and
replace only that definition's trigger. Preserve the user's policy. Do not run
both old and new definitions. A sweep preview reports
`duplicate_routine_ownership` for an enabled definition whose enabled peer on
the same source and target conflicts with it: a temporal (cron) routine and a
state routine, or two state routines of the same trigger kind. Two state
routines with different kinds on one target do not conflict, because each owns
a distinct consumer and member set, so state routines of different kinds on one
target run side by side. `orbit routine show` and
`list` report the same skip for a skipped state routine instead of the
evaluator's dry-run reason, so it never reads as `debouncing`.

```yaml
schemaVersion: 1
name: task-pilot-<workspace>
enabled: true
target: job:task_pilot_pipeline
trigger:
  state:
    kind: preparation_eligible
    owner_machine: hm_your_registered_machine   # seed-time: this host
    branch: agent-main                          # seed-time: registered base branch
    debounce_minutes: 2
    max_wait_minutes: 10
    max_items: 50
    batch_size: 5                               # optional; default 5, never above max_items
    retries: 1
    deadline_minutes: 90
    eligibility:                                # optional; seeded routine predicate (non-default)
      statuses: [proposed, backlog]               # default statuses
      exclude_tags: [no-diff-expected, no-diff-needed, no-pilot]  # default is [no-pilot]
      require_tags: []                            # default: no required tags
      task_types: []                              # default: every type
    freshness:                                  # optional; overrides config per key
      material_fields: [title, description, criteria, plan, selectors]
      source_sensitivity: ignore                # ignore | context_files | any
policy:
  overlap: forbid
  timeout_minutes: 90
  retries: {max: 1, backoff_minutes: 5}
```

`eligibility` [ORB-12745] is the predicate a `preparation_eligible` consumer
evaluates. By default, it admits proposed or backlog tasks of any type,
requires no tags and excludes `no-pilot`. Only the seeded `task_pilot` routine
(`.orbit/routines/task_pilot.yaml`, named `task-pilot-<workspace>`) also skips
`no-diff-expected` and `no-diff-needed` automatically. Other routines
can list either tag explicitly in `exclude_tags`. The operator's `no-pilot`
opt-out still applies with a custom filter.
`statuses` must be a non-empty subset of those two; `task_types` empty admits
every type; unknown keys, blank tags, and a tag both required and excluded fail
the definition closed, and a non-default block is rejected on any other trigger kind.
One resolved value governs observation (the status filter and the
`task_ineligible` withhold), the admission recheck, the prepare/apply
fingerprint of a claimed run. The resolved
predicate is material input: a non-default value is folded into the
fingerprint, so changing it invalidates assessments accepted under the old
one, while the default adds nothing. The seeded routine's explicit three-tag
block is non-default under the current default, so it is folded into the
fingerprint; claims made under the stock routine hash differently from the
bare default. Explicit and other non-routine runs use the default predicate
and do not exclude `no-diff-expected` / `no-diff-needed` tasks.

An explicit pilot started for one task id skips only a task tagged `no-pilot`
([ORB-38455] superseded the broader explicit exclusion in [ORB-30933] for
no-diff tags): `orbit task repilot`, `orbit.task.repilot`, task update
`repilot: true`, a decision option action `re_pilot` and the dashboard's
explicit submit refuse `no-pilot` with the typed code `task_pilot_no_diff_task`,
which Incidents classes as expected. Tasks tagged `no-diff-expected` or its
alias `no-diff-needed` are excluded as `no_diff_task` only when selected by the
`task_pilot` routine (including a claimed routine run whose task was tagged
after the claim, or routine discovery), not by manual CLI, dashboard, MCP,
decision, edit or child runs. An operator pilots `no-pilot` (or forces a
routine run) only with `orbit task repilot <id> --force` (the run's
`force_no_diff` input). A task carrying a `no-diff-expected` or `no-diff-needed`
tag shows no pilot hold or warning, whatever its latest receipt recorded.

Scheduled task pilots also withhold approved backlog tasks tagged `no-drain`
(`excluded_tag: no-drain`). The routine checks this at observation and again
before admitting a pending member. A criteria edit or a context-creation grant
cannot queue a new routine pilot on this manual-start path. Proposed tasks can
still receive routine preparation, and an operator can request an explicit
pilot for a `no-drain` backlog task. Live local run ownership and protecting
execution claims still guard manual starts.

`freshness` [ORB-13638] selects the material checked for drift during pilot
preparation and apply. Eligibility selects never-assessed tasks for their first
automatic pilot. Once a task has an applied assessment, unrelated material or
policy edits leave it settled. The routine, drain and scheduled discovery
queue a fresh pilot when the description or criteria changed after the applied
assessment, or when the shipped feasibility rules changed, and no live execution
claim holds the task. The feasibility-rule trigger skips a backlog task that
keeps a publication (`has_kept_publication`: a final-recovery publication, or a requeued failure-handoff `[BLOCKED]` pull request the next run would still adopt, [2_design.md section 6](../2_design.md#6-pilot-eligibility-and-freshness)). A failed repilot holds it until its meaning changes again or an
operator acts. Request another pilot explicitly with
`orbit task repilot <id>`, `orbit.task.recover` action `repilot`, task update `repilot: true`, or a
decision option action `re_pilot`. Requirements edits hold dispatch as
`pilot_assessment_stale` until a new assessment completes, and so do outdated
feasibility rules, except for a backlog task that keeps a publication
(`has_kept_publication`) with no unresolved failed repilot; an operator can skip
pilot admission with `no-pilot`. Adding the tag after a receipt or while a pilot is pending requires operator authority. Unverified review findings and other readiness and delivery holds still apply. When the latest assessment holds promotion, that request runs as a re-check [ORB-21124]: the pilot gets the prior assessment, its holding findings and a field-level task diff, returns `resolved`, `still_holds` or `changed` per holding finding, and apply keeps the untouched prior fields under the same revision proofs (`mode: recheck`, `prior_assessment_id`). It falls back to a full assessment, recording `mode_reason`, when the prior receipt lacks the current feasibility rules, selector-path objects changed since the prior source revision, the title or description changed beyond a 0.6 word-set similarity, the prior is older than the `task_pilot_pipeline` input `recheck_max_age_hours` (default 72, 0 disables), the prior was itself a re-check, or the operator asked for `--full` (`full_pilot: true`). Each key resolves routine block, then `config.toml`
`[workflow.task_pilot_freshness]`, then the default: `material_fields`
`[title, description, criteria, plan, selectors]` and `source_sensitivity:
ignore`. The opt-in fields are `tags`, `crew` (with the resolved
model/provider), `tools`, `type`, `complexity`, `relations`, `dependencies`
(resolved dependency status and meaning) and `instructions` (pinned repository
instruction files). `source_sensitivity: context_files` makes a head move
material only when it changes the object at one of the task's selector paths
(a directory selector covers everything under it; at most 50 selector paths
are compared, beyond which the member defers with `selector_scan_budget`);
`any` makes every head move material. An empty `material_fields` or an
unknown field fails closed, and a non-empty block is rejected on any other
trigger kind. Scheduling, the prepare/apply fingerprint check, promotion
readiness and `pilot_fingerprint` resolve the same value for a consumer, and
a non-default one is folded into the fingerprint. Pilots still pin and record
the source revision they assessed against, whichever mode applies.

An accepted atomic task receipt settles automatic preparation across unrelated
material or consumer policy changes; description/criteria edits make an eligible
proposed or backlog task due for reassessment when no live execution claim or
unresolved failed pilot holds it. A member receipt certified under the retired
pre-2026-09-27 fingerprint contract is piloted again; its owned source pin is
released at settlement, and doctor cleanup reclaims one that only that receipt
still names. Scheduling reuse does not certify edited
requirements for dispatch: new receipts seal description/criteria independently
of configurable fingerprints, and older recorded component hashes are compared
when available. Future requirement edits to older receipts that lack those hashes
record a receipt-scoped stale marker in the same task mutation, including
desktop edits. Unchanged legacy task receipts remain usable across upgrades;
requirement edits queue reassessment through the same automatic path.

Cron, deliveries and state triggers are mutually exclusive; state kinds have
fixed pipeline targets, require one owner and forbid overlap. Retry limits are
the minimum of the trigger and routine policy. `max_items` bounds the candidate
admission checks in a pass, not worker concurrency. The source page contains at
most 50 task envelopes and retains a continuation.

Due members are admitted in batches [ORB-12746]. One pass claims up to
`batch_size` due members (default 5; an explicit value must lie in
`1..=min(50, max_items)`; the default is capped by `max_items`) that Core admits
and that share one pinned source, oldest first, into a single attempt, and
dispatches one pipeline run carrying every member's task id as an explicit
`task_ids` entry. Finding verification (removed in [ORB-22844]) also required one stored `task.crew`
[ORB-12761], so a member whose crew disagrees stays pending for the next
admission. Task-pilot preparation admits every due crew in that batch
([ORB-16839]): prepare partitions the run by each task's stored crew and then
into groups of at most five, so two crews are assessed in that one run as
separate partitions instead of one rejected bundle. Run start admits a mixed
pilot bundle for the run the live preparation attempt admitted, checked against
that attempt and its action key [ORB-16860], or for a pilot dispatched by a live
`--approve-proposed` drain. The latter must be recorded as a child dispatch of
that drain; a forged record or an ended drain is refused. The supported
`orbit run task-pilot` command groups explicit ids by stored crew and submits one
homogeneous run per crew. A
hand-assembled direct `orbit run job task_pilot_pipeline` with mixed crews, or
any other job whose input merely carries a claim, is still refused at run
start.

For CLI pilots, `--base-branch` names a branch on `origin` (or a local
branch when there is no origin). A locally resolvable commit passed in its
place is refused before any run is submitted or task changed. An exact
remote branch takes precedence even when its name looks like a commit ID;
preparation still fetches and pins that branch's head. If the origin check
fails, correct the remote access and retry. To inspect a specific commit,
keep the branch identity separate and pass the existing pipeline input:

```bash
orbit run job task_pilot_pipeline --input base_branch=agent-main \
  --input source_revision=<FULL_COMMIT_ID>
```

`source_revision` must be a full hexadecimal object ID available in the
workspace's Git object store and resolving to a commit; names and abbreviated
IDs are refused. An annotated-tag object ID peels to its commit, and an
uppercase ID resolves to lowercase. Preparation pins the resulting canonical
commit ID independently of the branch head and passes it to inspection.

A burst of *N* same-crew eligible tasks still yields one run with ⌈N/5⌉ pilot
partitions and up to five concurrent workers instead of *N* serial runs;
members beyond the batch stay pending for the next admission. The attempt's
retry budget, backoff and absolute deadline are per attempt: a run that stops
before any apply output retries the whole batch, while a member whose input
goes stale before acknowledgement leaves the batch without failing its
siblings. Apply outcomes are per member: every member whose partition returned
a valid assessment is certified by the attempt's single receipt (the receipt
evidence lists the applied members and, keyed by member, why each remaining
member did not apply), and each remaining member is recorded failed at its
fingerprint so it does not refire until its material changes. A member whose
partition needed repair settles with the repair apply. Member state persisted
before batching, whose active attempt names a single `member`, still
deserializes as a batch of one and completes through the same path.

Preparation includes populated selectors when their assessment is missing or
stale. The material fingerprint covers the eligibility verdict, the fields and
source sensitivity the consumer's resolved `freshness` names (by default title,
description, criteria, plan and selectors), and the consumer's non-default
resolved eligibility and freshness. Comments,
audit writes, priority and execution summaries never invalidate it. Accepted
apply records certify the resulting fingerprint, retaining the original input
and exact resulting assessment in immutable receipt bytes. A fresh unready result
is an assessment, and does not repeatedly dispatch. Changing a material input
creates new work; the quiet period coalesces edits up to the maximum wait.

Normal stale-owner reconciliation and the existing evidence-gated already-landed
path remain in place. No automatic disposition writes remain: a terminal failure
leaves its task blocked until a human moves it.

Action-key lookup recovers a run admitted before its scheduler acknowledgement.
Retries preserve consumed attempts and an absolute deadline across restarts;
failed inputs stay visible and unchanged exhausted inputs do not refire. An
unrelated pending member can proceed after an exhausted member. Successful apply
step evidence is read independently of wrapper status. Pilot fan-in accepts any
successful partition so apply can retain valid results before the final guard
reports missing or invalid partitions.

A consumer retains at most 1,000 distinct members across its pending, assessed
and withheld entries; a pending member's withheld reason or superseded
assessment does not count again, so recording why a member waits or failed never
needs room. When an observation page does not fit, the evaluator asks the source
by identity, not by page, which retained keys it still observes — a task while
its status is one the consumer queries, an incident while the current inventory
has it — and retires the working state and failed records of the rest. Their
receipts stay durable, and a member that returns is assessed afresh. At
capacity, a retained member's fresh fingerprint replaces its superseded
assessment; a new member waits for room and the pass reports
`source_backpressure`. The scan still advances, and due members are still
admitted.

A consumer also keeps at most 1,000 failed records. A record holds only while it
still withholds its member: one whose member is pending at a new fingerprint is
dropped, and the store refuses dropping one whose member is in flight or pending
at the fingerprint it failed at. When failed records leave no room for a full
batch, the evaluator first retires those of members the source no longer
observes. A member without a failed record then joins a batch only while there is
room to record its failure, so retiring an attempt always commits; when none
fits the pass reports `failure_capacity` until failed members change or leave
the source. A consumer that claimed past the cap before that reservation existed
retires the failed records of departed members when the attempt settles; if
every failed member is still observed, moving those tasks out of the statuses
the consumer queries frees the room.

Each failed record holds only its own member: the exhausted attempt's identity,
attempt number, budget, deadline and action with that one member at the
fingerprint it failed at, so failed state grows with the members retained
rather than with their batches. The store accepts a new record only as the
exact record of the attempt the checkpoint retires, for a member that attempt
carried and its receipt did not certify. The record keeps the single-member
shape every release since batching reads as a batch of one, so a running older
client decodes, honours and commits over it unchanged. A record an older
release wrote with its whole batch still reads and suppresses as before; the
next observation pass compacts it to its own member, a rewrite the store
accepts only when it keeps that member exactly.

`orbit routine show --json`, routine status and the dashboard expose the shared
state projection: pending fingerprints, fresh/unready assessments, withheld
reasons, consumed attempts, absolute deadlines, continuation and immutable
receipt links. `orbit clock tick --dry-run` and `orbit routine show` also list
the batch: each member the pass would admit with why it is due (`settled` or
`max_wait`), or, while an attempt is in flight, each admitted
member, beside the existing `debouncing` / `fresh` / `needs_attention`
reasons (`batch` in the JSON report). Usage stays unknown when no measurement exists. Readiness is
positive evidence only; this trigger grants no promotion, commit, merge or
implementation authority. Operation mode, which once supplied this evaluator a
grant scope and due interval and let the drain promote in-scope tasks, was
removed on 2026-09-21 ([orbit-core decisions](../../orbit-core/4_decisions.md)).

State routine inspection (`orbit routine list` / `show`, dashboard
`GET /api/routines`, and dry-run clock sweeps) does not fetch origin. A
preparation routine compares the existing remote-tracking ref with its local
branch, retaining the local head when it is ahead or the tracking ref is
unavailable. Its pending-member and scheduling reasons retain that local
fallback when the ref has never been fetched. A real clock tick still
best-effort fetches before selecting the preparation source; incident routines
remain local-only. Status polling therefore reflects cached source evidence
until a real evaluation refreshes it.

To opt out of scheduled task pilots or pause them for rollout review, set
`enabled: false` in the routine definition. Inspect `orbit routine list`,
`orbit routine show <name> --json` (which reports the resolved owner, branch and
eligibility), and `orbit clock tick --dry-run`. A disabled routine reports
`disabled`. An enabled routine with nothing to prepare reports `fresh`. Timing
and eligibility edits retain active budgets. An eligibility edit re-fingerprints
pending members and withholds the ones it no longer admits. Changes to trigger kind,
owner, target or branch return `definition_changed`; restore the original
definition to settle it rather than deleting state. (Delivery auto-tasks, by
contrast, adopt a settings-only edit automatically; see
[Recovering a consumer stalled by a settings change](#recovering-a-consumer-stalled-by-a-settings-change-orb-12295).) Rollback disables
new admissions and preserves receipts; a binary without state-trigger support
rejects the unknown configuration key, and one that predates `batch_size`
rejects that key. Automatic host/epoch transfer and automatic promotion are not
part of this implementation.

## Task References

- [ORB-11330] — delivery automation operations: opt-in triggers, shared
  per-tick observation, and the no-new-daemon contract.
- [ORB-11331] — bounded state preparation: pilot freshness and causal triage
  on the same Store checkpoint path.
- [ORB-11333] — before-PR coverage exclusions.
- [ORB-12295] — recovering a consumer stalled by a settings change.
- [ORB-14033] — a settings-only edit is adopted by the next evaluation.
- [ORB-12312] — replaying a consumer after a legitimate branch rebase.
- [ORB-12346] — automatic replay, and the stall that replaces a silent retry
  loop; also resetting a consumer whose debt cannot be reconciled.
- [ORB-12745] — the shipped `task_pilot.yaml` form and the `eligibility`
  predicate.
- [ORB-12746] — due members are admitted in batches.
- [ORB-12761] — a member whose crew disagrees stays pending for the next pass.
- [ORB-13638] — configurable task-pilot freshness inputs.
- [ORB-16839] — prepare partitions the run by each task's stored crew.
- [ORB-16860] — run start admits the crew mix only for the live attempt,
  checked against its action key.
- [ORB-15662] — the `finding_unverified` state trigger target.
- [ORB-12867] — list and doctor render an unadmittable delivery definition as
  `skipped` with its `skipped_reason`, instead of `enabled`/`ok`.
- [ORB-13896] — `delivery-code-review` mints with
  `workflow.purpose_crews.review` while it is set.
- [ORB-13992] — after-landing review is the `delivery-code-review`
  definition's own `enabled` flag.
- [ORB-14164] — state-member attempt pins live under one Orbit root and
  workspace namespace.
- [ORB-21124] — made a pilot request on a held assessment run as a targeted
  re-check (`mode: recheck`) rather than a full assessment.
- [ORB-22808] — fixed the automation stall interval and retired unused configuration.
- [ORB-22844] — retired finding-verification and pilot-warning-triage routines.
- [ORB-30933] — added explicit and edit-triggered no-diff task pilot exclusions.
- [ORB-38455] — limited no-diff pilot exclusions to the `task_pilot` routine.
- [ORB-39238] — documented that default clock output filters delivery stall rows.
- [ORB-39258] — distinguished live stall detection from stored markers in dry-run output.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
