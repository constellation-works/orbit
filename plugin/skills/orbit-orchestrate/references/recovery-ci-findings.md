# Route fresh CI and QA findings into repairs

## Contents

- [CI and QA: verify freshness before filing](#ci-and-qa-verify-freshness-before-filing)

## CI and QA: verify freshness before filing

Use `ci_failure_sweep_pipeline` for CI discovery. Its admission path files
proposed repairs, runs pilot, and can promote its own warning-free,
selector-backed tasks; it does not implement them. Inspect the resulting task
and admission evidence instead of duplicating that work. See
[workflows-ci-sweep.md](workflows-ci-sweep.md).

Name a failing test from nextest's failing verdict line and the run summary,
never from a `panicked at` line or other panic text. A failing verdict line is
`FAIL [`, or `TIMEOUT [` for a test that `slow-timeout` terminated; the summary
counts `failed` and `timed out` separately. A passing test's stderr is printed
under its `PASS` block, so panic text there is not a failure.

For example, a log with `PASS [ 0.031s] orbit-core::runtime cleanup_on_timeout`,
then `panicked at …`, then `FAIL [ 0.210s] orbit-core::runtime flaky_reader` and
`Summary [ 4.100s] 12 tests run: 11 passed, 1 failed` fails on `flaky_reader`
alone. With no `FAIL [` line, a passing test's panic, then
`TIMEOUT [ 60.001s] orbit-core::runtime times_out`, and
`Summary [ 60.003s] 2 tests run: 1 passed, 1 timed out, 0 skipped` fails on
`times_out` alone; the `TIMEOUT [` row repeats after the summary.

Before filing or dispatching a repair, compare the failing run/job and SHA with
the current landing branch and prior fix PRs. An old failure can arrive after
the repair merged; the sweep holds such failures in `pending_supersession`
instead of filing them, so read that list in the sweep's step output before
filing by hand.

A red run is held there for a newer push run still in flight at a descendant
commit only while it is a lone failure: once the previous completed run failed
the same job with the same normalized error signature, the sweep files it
(`reproduced_on`), and a hold older than `pending_supersession_window_minutes`
(default 30) is filed with the pending run named in the task
(`held_past_window`).

A failure sitting in `pending_supersession` across sweeps on a busy branch is
not waiting on you; one never filed is a sweep defect. Attach the exact failing
command/log excerpt and current reproducibility evidence to one bounded task.
Search open and closed history; reject proven duplicates with a link to the
delivered fix. Cancel a duplicate's active child only within authorization and
after inspecting its state; never cancel the whole drain.

When a hand fix is open, archive the sweep finding with a `covered_by` relation
in the same task update. Preserve all existing relations and append
`{"type":"covered_by","target":"<covering task id>"}` or
`{"type":"covered_by","target":"github-pr:https://github.com/OWNER/REPO/pull/NUMBER"}`.
`github-pr:NUMBER` uses the checkout's GitHub repository.

This is durable operator coverage of the evidenced cause: later sweeps report
`covered` with the archived owner and cover, and create no pilot candidate. A
compiler error's key includes the checkout, so the hold also follows the same
complete diagnostic set (paths and messages, ignoring line and column) to later
checkouts.

A legacy archived or rejected owner can still establish that set from retained
complete evidence: its complete-cause digest must match the retained
diagnostics, or a typed excerpt marked complete must reproduce its stored
signature.

Partial, truncated, omitted, or otherwise unverified excerpts do not establish
cross-checkout coverage. Without retained proof of the complete set, an owner
filed before that set was recorded in its description holds only at its own
checkout. A rejected finding can carry the same relation.

A missing or unreadable cover stays withheld with `operator_cover_unavailable`;
inspect that reason rather than assume the PR is open. A closed, unmerged PR (or
archived/rejected cover task) releases the key. Once a merged cover's commit is
in the failing checkout, the sweep files a new repair naming that cover as a fix
that did not hold; older checkouts stay covered while waiting for the fix.

A plain archive or rejection without `covered_by` suppresses an equivalent
evidenced cause (and, for compiler errors, the same diagnostic set at later
checkouts) for a fixed 6 hours from the recorded status decision. A historical
job/step key alone does not establish equivalence: a different retained
diagnostic can file a new repair.

When the cause cannot be established, `archive_identity_unavailable` holds
filing within the same window; a finding with a cover stays held for
reconciliation without attributing the uncertain cause to that cover. Such
entries name only a `candidate_owner`, with no confirmed `owner` or `cover`; a
hold for cover reconciliation has no expiry. The report entry is `withheld`,
with the owner, expiry and `archive_actor`.

Its reason is `operator_archived` for a human status decision,
`automation_archived` for automation (including task-pilot's automatic
`verified_no_diff` archival), or `archive_provenance_unavailable` when no status
actor was retained. Later metadata edits neither change that actor nor restart
the window. After expiry a current failure can file again.

Matching normalized failing-test signatures across jobs share one task with all
job names and source identities; different signatures stay separate. Read
`file.withheld` and its matching audit entries alongside `skipped_existing` and
`pending_supersession` when assessing CI relief.

Post-merge code review and QA follow the same loop. Exercise real user paths and
report concrete defects; never substitute an agent's claim that the change is
correct for verification. Pilot and promptly promote authorized repairs while
independent work continues.

Run an authorized sweep on the owning workspace with:

```bash
orbit run job ci_failure_sweep_pipeline
```

Check first whether its routine or a manual invocation is already active.
