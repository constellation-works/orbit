# Unmet criteria owed to pipeline evidence

Contents:

- [Unmet criteria owed to pipeline evidence](#unmet-criteria-owed-to-pipeline-evidence)
- [Choose required_checks or base_ci](#choose-required_checks-or-base_ci)
- [What each route observes](#what-each-route-observes)

## Unmet criteria owed to pipeline evidence

A `partial` entry in `unmet_criteria` may name pipeline evidence in `owed_to`:

```json
{"criterion": 2, "status": "partial", "reason": "CI proves it", "owed_to": "required_checks"}
```

- `required_checks`: every required check passed for the exact PR head
  merged (at least one passed; none failed, pending or unreported). On
  `pr_complete` and claimed PR owner landing, skipped/neutral counts only
  when complete history shows no prior failure. Both read checks on the
  merged head. `orbit.workflow` action `land` and owner auto-landing check them before
  merging and record them with that merge, so retries after a failed
  settlement read count them only for that merge.
- `bubblewrap_tests`: hosted Linux CI passed the verified deferred tests
  listed as `"bubblewrap_tests": ["binary-id module::test"]`. The listed tests
  and all required checks must explicitly pass on the exact merged PR head.
  Normal PR completion and claimed PR owner landing read hosted evidence; batch
  PR merge verifies it before merging. Manual and auto-landing anticipate the
  evidence and verify it before merge.
- `merged`: the verified PR head merged into its target. Observed by
  `pr_complete`, confirmed batch PR merge (`git_merge` `pr_merge`), claimed
  PR owner landing (ordinary and intent reconciliation), `orbit.workflow`
  action `land`, owner auto-landing, and ordinary external-merge settlement
  (including rescued claims).
- `base_ci`: base-branch CI passed on the commit the delivery merged as. No
  step observes it yet, so the criterion always holds for a person.

## Choose required_checks or base_ci

Use `required_checks` when the pull request's CI will prove the criterion. That
includes a suite that also fails locally on the unmodified base, and a platform
the worker does not have. Use `base_ci` only when the criterion is about the
merged commit itself, and say which proof it needs:

```json
{"criterion": 4, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "all"}}
{"criterion": 2, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "tests", "platform": "linux",
             "tests": ["binary-id module::test"]}}
```

The implement step, and the owner accepting a claimed handoff, refuse a missing
`base_ci` object, one on another kind, an empty or inexact test name, a platform
other than `linux`, and a test whose path no acceptance criterion names. An
older report without the object stays readable and holds the task. `orbit task
settle-merged <task-id>` then answers `scope_missing`, lists the base CI runs on
the merge commit and names the command that accepts the shortfall.

## What each route observes

These paths observe no evidence: local fast-forward (`task_complete`), no-diff
or already-landed completions, non-PR owner landings (`LocalCandidate`,
`NoDiff`, `AlreadyLanded`), and settlement of a `handed_off` claim whose
completion authority was revoked.

Settlement of a `handed_off` claim whose landing stopped, with that authority
intact, observes the owed `merged`, `required_checks` and `bubblewrap_tests` on
the merged head. An operator's approval of that handoff accepts its readable
shortfall; an unreadable report still holds.

Batch preflight also observes `required_checks`.
External-merge settlement observes `merged` from the forge and can reuse
required-check and Bubblewrap evidence recorded for a native manual or
auto-landing merge only when the PR, head and merge commit match.

`owed_to` is refused on `unmet` entries. Matching evidence records each
partial in `unmet_criteria_met_by_pipeline`, with run, criterion, kind and evidence.

Clearing every reported criterion removes only the unmet-criteria hold (no
`unmet_criteria_held` entry is written). The task still stays in `review` (or
its current status on settlement) when an independent hold applies:
outstanding post-deploy criteria (`owed_criteria`), a matching
`[[completion.hold]]` rule, or unapplied mutation proposals / non-local
resolves on settlement.

An `unmet` criterion, a `partial` without `owed_to`, a `partial` whose
evidence was not observed or could not be read (including absent or malformed
`post_handoff_evidence` on owner landing), or an unreadable newest report
(or unreadable task history on settlement) still holds the task in `review`
(or its current status on external settlement); the hold names only the
remaining criteria or the unreadability reason.

Operator approval and operator merges follow separate rules:

- Claimed handoff approval (`workflow.distributed_completion = "review"` or
  **Approve for landing**) accepts a readable shortfall: it is exempt from the
  unmet-criteria hold, records no `unmet_criteria_met_by_pipeline` entry,
  and skips the Bubblewrap preflight; outstanding post-deploy criteria still
  hold completion in `review`.
- It does not accept an unreadable newest report: approving a handoff whose
  newest report cannot be read says so on the approval (the report cannot
  be read, with the unreadability reason), the change may still land, and
  after the merge the task stays in `review`
  under an `unmet_criteria_held` entry naming the unreadable report until a
  person resolves it.
- On external-merge settlement of an unclaimed `review` task with no
  `unmet_criteria_held` entry on its current report whose newest delivery run
  (single-task or multi-task) never carried completion authority, the
  operator's merge of the PR releases the unmet-criteria hold; unreadable
  history and outstanding post-deploy criteria still hold.

On ordinary external-merge settlement of a verified merge, when post-deploy
criteria are all met and the report is readable, a `merged`-owed partial is
still recorded in `unmet_criteria_met_by_pipeline` once per merge even when
another criterion keeps the task held. `handed_off` claim settlement records
nothing met while any criterion holds.

`orbit.workflow` action `land` and owner auto-landing anticipate `required_checks` and
`merged` at candidate selection so a task whose only partials are owed to
them is not refused pre-merge merely for owing them, then settle on evidence observed for that
merge.

A skipped or neutral required check is inconclusive, so ordinary direct and sweep
landing refuse before merging (no merge intent is recorded and no merge is sent) rather
than merging and withholding `required_checks`.

That refusal is specific to Orbit's own landing. Ordinary settlement of a pull
request already merged outside Orbit does not re-read the checks on the merged
head: its evidence is the verified merge plus any recorded native-landing
proof whose pull request, head and merge commit match. Refreshing the checks
on the forge therefore cannot satisfy a `required_checks` hold there. A PR an
operator linked by hand is different: its settlement reads those checks.

Without that recorded proof the criterion stays held (the merge stands) until
an operator approval or release path above applies. An exact native retry
settles from the recorded passing proof alone, without operator approval, even
if later forge results differ.

On external-merge settlement, four unclaimed routes verify the merged head's
live checks — interrupted completion, a pull request preserved by a requeue
for a `backlog` task, replacement settlement, and a linked delivery — plus a
stopped `handed_off` claim with completion authority intact when its report
owes `required_checks` or `bubblewrap_tests`. There, missing or inconclusive
proof refuses settlement until passing proof exists on that exact head.
