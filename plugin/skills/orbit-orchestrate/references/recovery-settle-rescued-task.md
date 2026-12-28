# Settle a rescued blocked task

## Contents

- [Close a rescued blocked task](#close-a-rescued-blocked-task)

## Close a rescued blocked task

When a delivery PR is merged by hand, Orbit settles the task to `done` from the
merge. Each `orbit run auto` pass settles a `blocked`, `in-progress`, `review` or eligible preserved `backlog`
task whose delivery PR is among recent merges into its target branch, when no
run or claim of its own is live. To settle one now, run
`orbit task settle-merged <task-id>` in the owning workspace's checkout.

It reads each PR Orbit recorded for the task, including a held or kept PR from a
released or failed claim without an accepted handoff. The PR must name the task
and be merged into the landing branch its claim's admission receipt recorded; a
missing or expired receipt cannot prove it.

A held local delivery's PR is pinned to its publication's number, branch and
head, and settles at that exact published head.

An eligible non-backlog native delivery also settles at the authenticated final
candidate of an accepted complete review (a replacement, below), and at a
verified clean base refresh of either starting point (such as
`gh pr update-branch`), when every commit after that head is only a clean merge
of target-branch commits. A preserved backlog owner publication settles only at
its exact published head.

A merge that rests on a commit other than the published head (or its clean base
refresh) is a replacement. Orbit authenticates one in either of two ways:

- a successor the delivery run's publication chain reaches, such as a recorded
  auto-fix push or authorized retry; or
- an accepted, complete review of that run's final candidate for the same
  repository, base and task.

A replacement needs its own check proof on the exact merged head: a known check
policy and at least one explicit required success, with no failed, pending,
unreported, skipped, neutral or missing required check. This applies even when
the policy does not require checks. A preserved backlog owner publication that a
host-authenticated push replaced needs the same proof.

A merged head with any other commit does not, unless it is such a replacement.
An owed post-deploy measurement still needs the operator's met record.

A PR opened by hand is not a delivery PR, whatever its branch or body says, and
settlement refuses with `Orbit recorded no delivery pull request for it`. An
operator links it, as part of the handoff: `orbit task update <task-id>
--delivery-pr <number> --delivery-head <commit>`, or `orbit.task.update` with
`delivery_pr` and `delivery_head` from a session served with `orbit mcp serve
--operator` (alone or with the move to `review`).

Where the owner host sets `machine.delivery.agent_link`, an identified agent
session may link the open pull request with the same call. Its link closes less:
the merge stays `not_approved` or `approval_insufficient` where an operator's
approval is still needed.

Any other session gets `capability_denied`: raise the refused update as an
`orbit` act for the operator, and never set an authority variable. The PR must
target the task's delivery branch; no input names another base.

Once linked, the same pass and command settle the task from a merge of exactly
that head, with a readable check policy and no failed, pending, unreported,
skipped or neutral required check. A link is not a review: where the
workspace, the run or a `security-state-review` tag requires Orbit's review,
its certificate must cover the merged head, else the task stays open.

A stale link (changed task contract, later run, shelved task) or another
merged head refuses and asks for a new link. Orbit never merges or refreshes a
linked PR, but it can close one.

A PR closes only when its head branch is `orbit/<TASK-ID>-…`, its body names the
task, and its author is a delivery login or an accepted follower handoff's PR.
A terminal or requeue move also needs a recorded delivery (a `github-pr`
reference or an accepted follower handoff), which a link alone lacks.

When a replacement or interrupted completion is refused for check proof, rerun
the checks on that exact merged head where they can run, then retry
`orbit task settle-merged <task-id>` in the owning workspace once the evidence
reads complete. Compare both commits against the run's publication and review
records first. A comment cannot supply that evidence. If the identity or the
checks cannot be established, keep the task open for independent operator review.

An implementer's unmet-criteria report holds a merged delivery the same way
unless observed pipeline evidence or an operator merge clears it: a refusal
leaves the task in its current status (`review`, `blocked`, `in-progress` or
eligible preserved `backlog`).

Interrupted completions, replacements and linked PRs read fresh check evidence
on the exact merged head.

On ordinary external-merge settlement (unclaimed tasks and rescued claims after
recovery), verifying a merge with no matching recorded observations observes
`merged` only, never `required_checks` or `base_ci`. A `partial` owed
to `merged` is recorded met in `unmet_criteria_met_by_pipeline`, so a task
whose only partials are owed to `merged` settles to `done` unless an
independent hold such as an outstanding post-deploy measurement still applies.

Orbit observes the required checks on the head before requesting the native
merge; the `required_checks` proof is persisted only after the forge returns
the merge commit, as a best-effort write bound to that exact PR, head and
merge commit.

A retry of a merge Orbit's own landing made, after its first post-merge read
failed (manual land or sweep), reuses that persisted `required_checks` and
Bubblewrap proof only when it names that exact PR, head and merge commit, and
records a `required_checks`- or `bubblewrap_tests`-owed partial met.
`base_ci` is never observed.

When that post-merge persistence write failed or never ran (the process died
or the store write failed), no durable proof exists and the
`required_checks`-owed partial stays held.

A `handed_off` claim uses no recorded proof.

When another criterion keeps an ordinary task held (and post-deploy criteria
are all met), verifying the merge still records each `merged`-owed partial
once per merge and refuses naming only the remaining criteria.

For an unclaimed `review` task with no `unmet_criteria_held` entry on its
current report whose newest delivery run (single-task or multi-task) never
carried completion authority, the operator's merge of the PR releases the
unmet-criteria hold (unreadable history and outstanding post-deploy criteria
still hold).

While any `unmet` criterion, `partial` without `owed_to`, or `partial` owed to
unobserved evidence (`base_ci`, or `required_checks` or `bubblewrap_tests`
with no recorded proof bound to the merge) remains, settlement
refuses with a reason naming only the remaining shortfalls (for example,
`criterion 2 partial`). While the newest report cannot be read, settlement
refuses with an unreadability reason instead, naming the report — not the
criteria.

Run `orbit task settle-merged <task-id>` to see the reason on a held task.

Owner auto-landing and `orbit.workflow` action `land` (operator authority, or
a resident cycle holding `merge`; MCP and `orbit tool run` only) include a
task whose partials are owed only to `required_checks`, `merged` and/or
reported `bubblewrap_tests` in native pre-merge candidate selection. A
Bubblewrap-only report is eligible there, but that does not mean the PR is
ready to merge.

Before requesting the merge, Orbit verifies every owed Bubblewrap test through
hosted Linux evidence and all required checks on the current head. Missing or
stale hosted evidence, or evidence that omits any named test, prevents the
merge: direct landing refuses and auto-landing skips the candidate. After
merge, settlement uses only the evidence actually observed.

Owner-policy claimed PR completion (`workflow.distributed_completion = "done"`)
records a `bubblewrap_tests`-owed partial met when the named evidence is
observed: hosted Linux evidence proves the named tests on the exact merged head
with all required checks explicitly passed. An explicitly approved handoff
(operator approval) records no pipeline-met criterion entry, even when that
evidence exists.

A task with any other criterion, unobserved evidence (`base_ci` is never
observed) or an unreadable report is skipped without recording a new
`landing_follow_up`.

Approving an unclaimed `review` task (`orbit task update <task-id> --approve`)
releases the hold, subject to the usual completion gates (an owed post-deploy
met record, applied mutation proposals). Approval is refused while a local run
still lists the task, and while an execution claim still protects it: a
handed-off claim, including a revoked one (see below), keeps the task's write
lock. A later handoff that reports every criterion met also releases the hold.

Approval applies only to eligible `review` tasks. An unclaimed `in-progress`
task can continue work; an eligible preserved `backlog` task can start work
with `orbit task update <task-id> --status in-progress`. A `blocked` task stays
blocked and cannot be approved. For an unclaimed `blocked` task, the refusal depends on
whether the newest report is readable:

- **Readable shortfall:** the refusal names a runnable route back to work.
  Moving from `blocked` to `in-progress` requires a non-empty, non-placeholder
  execution plan (`orbit task update <task-id> --status in-progress --plan
  "<plan>"`, or omit `--plan` when a real plan is already present).

  Moving to `backlog` without `--discard-candidate` preserves a published pull
  request only while it stays open at its recorded head with passing required
  checks. Once it has merged (or local preservation is refused), use
  `orbit task update <task-id> --status backlog --discard-candidate` instead.

  Changing status or clearing the plan leaves the unmet-criteria report active
  until a later handoff reports every criterion met (or the returned task
  reaches `review` and is approved).
- **Unreadable report:** settlement fails closed and returns only the
  unreadability reason (`held for review: <reason>`), without a recovery
  command.

A claimed handoff whose completion authority an operator revoked keeps its claim
`handed_off` and task in `review`; Approve is refused and revocation is final.
When exactly that handoff's PR merged into its landing branch outside Orbit,
`orbit task settle-merged <task-id>` settles it in one owner store write: claim
`revoked`, task `done`. It is refused while an owner landing job carries the
handoff or a merge intent is unresolved.

Revoked authority observes no evidence: any unmet or partial criterion
(including `owed_to: "merged"`) or unreadable report keeps the task in `review`.

If the landing only stopped, settlement reads the owed `merged`,
`required_checks` and `bubblewrap_tests` fresh, and an operator's approval of
the handoff accepts its readable shortfall. A refusal names what still
holds.

When the hold cannot clear, recover the claim instead: `orbit task recover-claim <claim-id> --phase
handed_off --status done --reason <reason> --request <key>` accepts the
shortfall (or an unreadable report); `--status blocked` or `--status backlog`
follows it up (or diagnoses an unreadable report).

When the PR will not merge, or a hold above refuses its settlement, recover
the claim to any status the lifecycle allows
from `review` (`blocked`, `backlog`, `archived`, `rejected`, or `review` to keep
it). Recovering a handed-off claim to `done` is also one write and keeps the
ordinary completion gates: execution summary, any owed post-deploy measurement
and applied mutation proposals; a refused target names the rule.

The dashboard's Recovery panel offers one **Recover claim** action with a status
picker of exactly those targets, a required reason and a confirmation; the owner
console's authority line names both steps. The command names the reason when
the task does not settle. Settlement starts no work, so another task's claim on
the same files does not refuse it.

History records `external_merge_settled` with a landing note naming the PR and
merge commit
([settle merged delivery PRs](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-33-settle-merged-delivery-prs.md#a-delivery-pull-request-merged-outside-orbit)).

Settling to `done` also closes the task's other open delivery and preservation PRs,
each with a `superseded by #N` comment naming the landing PR and a
`pull_request_closed` history entry. Closure keys on the author login
(`pr.delivery_authors`, else this machine's forge login), not on who opened the
PR. The tests above decide which PRs close.

So a PR opened by hand under the delivery login closes too. The landing PR
(`pull request #N` in its landing note), PRs under other logins or tasks
stay open. Branches are kept. Closure is best effort: a forge failure records a
warning; settlement stands. Check history and warnings before closing a stale PR
by hand.

If a follower's handoff was refused before its PR was recorded, and an operator
rebased and merged that PR, recover the stopped claim to `blocked` first, then
run one audited settlement in the owning checkout:

```bash
orbit task settle-merged <task-id> --recovered-claim <claim-id> --pull-request <number> --published-head <full-original-commit>
```

The original head is the follower's published candidate before the rebase: an
operator attestation when the refused handoff left no owner-held candidate;
existing candidate evidence must agree. The owner verifies the PR's delivery
branch, task identity and delivery author, merged head and merge commit, and the
original admission's landing branch.

Missing or expired receipts, later claims, live runs, dispatched landing
attempts, unresolved merge intents and owed post-deploy criteria refuse
settlement. History records `operator-rescued`, the operator-reported original
head, and the forge's merged head and merge commit. The task reaches `done`
without force; the claim stays `revoked`. The follower closes its pending
settlement on its next delivery, logs that once and stops retrying; the obsolete
head is not observed again.

When the work landed another way (a commit, or a PR that is not the task's
delivery PR), close the task instead of rerunning it. First confirm no run is
live on it and the merged commit meets its acceptance criteria. Then, as an
operator in the owning workspace's checkout:

```bash
export ORBIT_OPERATOR=1
orbit tool run orbit.task.update --input '{"id":"<task-id>","status":"in-progress","execution_summary":"<what landed: PR, commit, evidence>"}'
orbit tool run orbit.task.update --input '{"id":"<task-id>","status":"review"}'
orbit tool run orbit.task.update --input '{"id":"<task-id>","status":"done"}'
```

The `execution_summary` on the `blocked → in-progress` write makes it a close,
not a start. No work starts, so another run's execution claim on the same files
does not refuse it, and `--force` is unneeded. Add `plan` to that write if the
task has none. Operator capability comes from an interactive terminal or
`ORBIT_OPERATOR=1`; `ssh host '<command>'` has no terminal, so it needs the
variable.

Do not set `ORBIT_AGENT_*` or pass CLI `--model`: either makes the write an
agent's. Without the summary, from an agent, or without operator capability,
the write starts work, and while a claim overlaps that start is refused naming
the claim's task and run. The refusal covers the whole write: field edits sent
with it (a title, a plan, artifacts) do not persist, leaving nothing to inspect
or revert.

Send an edit on its own when it should land whether or not the start does.

The CLI subcommand also closes without `--force`:
`orbit task update <task-id> --status in-progress --execution-summary "<…>"`,
then `--status review` and `--status done`. From an agent shell
(`ORBIT_AGENT_*` or a managed run), its move into `in-progress` starts work like
the tool does and is refused, naming the claim's task and run, while another
run's claim overlaps. Keep `--force` for an edge the lifecycle refuses; it
records an override in task history.
