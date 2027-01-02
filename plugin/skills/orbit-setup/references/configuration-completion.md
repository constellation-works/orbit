# Configuration: completion holds and distributed-drain completion

## Contents

- [Completion holds](#completion-holds)
- [Distributed-drain completion policy](#distributed-drain-completion-policy)

## Completion holds

`--complete` (`orbit run ship --complete`, `orbit run auto --complete`, the
dashboard and the desktop drain) merges each task's PR and moves it to `done`
unattended; under `workflow.distributed_completion = "done"` an owner lands
claimed leaves the same way. `[[completion.hold]]` rules keep a risky task in
`review` instead. A rule only lowers `done` to `review`, never grants
completion; a run without `--complete` is unchanged.

Each rule sets at least one of:

- `paths` — globs matched against the files the delivery actually changes
  (the PR diff, or the local/claimed candidate's diff against its base; `!`
  excludes), never the task's declared context files;
- `complexity_at_least` — `low`, `medium`, `hard` or `xhard`;
- `types` — `feature`, `bug`, `refactor`, `chore`;
- `tags` — task tags, case-insensitive;

plus an optional `name` label. A rule holds when any field matches; the first
matching rule in order is recorded. Put rules in the workspace config
(`<workspace>/.orbit/config.toml`) of the owner that runs `--complete`.
`completion.hold` is an array, so a workspace list replaces the global list:
restate any global rules you want to keep, or a workspace with no rules of its
own inherits the global list.

`workflow.approval_hold_tags` (default `["security", "security-review",
"breaking-change"]`) holds only `proposed` tasks before work starts. A tag
added during a run needs a `[[completion.hold]]` rule to keep the task in
`review` before merge.

Example (replace the paths with your repository's):

```toml
[[completion.hold]]
name = "breaking-change"
tags = ["breaking-change"]

[[completion.hold]]
name = "ci-workflows"
paths = [".github/workflows/**"]

[[completion.hold]]
name = "release-and-installers"
paths = ["install.sh", "RELEASING.md", "scripts/release*", "packaging/**"]

[[completion.hold]]
name = "store-migrations"
paths = ["**/migrations/**", "**/migration/**", "db/schema.sql"]

[[completion.hold]]
name = "sandbox-and-credentials"
paths = ["src/sandbox/**", "src/auth/**", "**/secrets.rs", "!**/*.md"]

[[completion.hold]]
name = "xhard"
complexity_at_least = "xhard"
```

A held run leaves the PR open and ready and the task in `review`, as without
`--complete` (with `--auto-fix` it still watches and repairs the PR but never
merges). A held local (`--mode local`) candidate is not merged onto the base
or pushed, and a held owner landing under
`workflow.distributed_completion = "done"` stops before merging or
fast-forwarding; both leave the task in `review`. Under the `review` policy
nothing is held: a person already approved it.

The task gets a comment naming the rule, and a `completion_held` history entry
whose note reads like
`held for review: paths .github/workflows/** matched .github/workflows/ci.yml (rule ci-workflows)`;
`orbit task show` prints `Completion Hold:` (JSON `completion_hold`), the
dashboard shows it under **Held for review**, and the run's `complete_pr` step
succeeds with the task in `held_task_ids`. Approve it like any review task:
merge the PR, then `orbit task update <id> --approve`.

An owner-landing hold on a claimed leaf is the exception: the Overview
**Held for review** row is hidden only while the current stopped landing is
the run named by the hold and Delivery shows that same hold as held for a
person. If approval is withdrawn, Delivery shows the withdrawal and Overview
keeps the current completion hold under **Held for review**, even when the
stopped landing and hold name the same run. The independent task-history entry
remains visible in either case.

A held claimed leaf (an owner landing under
`workflow.distributed_completion = "done"`) ends its run `held`
(`delivery_completion_held`), not `failed`. The open claim prevents task approval with
`--approve`.

For a held pull request from a follower or the owner's own single-task delivery
authorized to finish, the operator can choose **Approve and merge** in
**Delivery** or **For you**. The approval pins the pull request, its
repository, the head commit, the source branch, the base branch name and the
shown hold, and records the base commit it was built on.

It survives a moved base branch. Required checks, review, conflicts, open
decisions, task holds, every other match (checked against the change since the
recorded base commit) and the final base read before sending still apply, and
Orbit never updates the approved branch.

Before sending, Orbit reads the task again (tags, type, complexity, open
decisions and task holds) against the current `completion.hold` rules reloaded
from configuration; a rule added or changed while a landing attempt waits for
checks stops the merge when it matches, and an unreadable configuration stops
the landing before the merge request.

Other settings of the running attempt stay as they were at its start. A
changed head or base branch name needs a new approval. You can withdraw
approval in **Delivery** until Orbit sends the merge request.

The owner sweep picks up approved owner deliveries across restarts, keeps the
approval usable when a merge is provably not sent or the final base read sees a
concurrent base move, directs you to merge on GitHub if GitHub refuses the
merge, and waits for confirmation if a merge reply is lost.

After a manual merge, run `orbit task settle-merged <id>`. For a claimed local candidate, or if settlement refuses, run:

```bash
orbit task recover-claim <claim-id> --phase handed_off --status done --reason <reason> --request <key>
```

Once the merge is verified, a recorded completion hold or matching rule does not refuse
`settle-merged`: it is recorded as `merged_past_hold`, with no such record when the handoff is
operator-approved. An open operator decision does refuse it, even when the report owes nothing
and even when the handoff is operator-approved, until the decision is answered.

The claim ID is in the task's `pulled_by` history entry. A new recovery to
`done` requires a landing already on record: a landing record in the task's
history, a linked pull request merged into its landing branch, or a commit on
that branch, as last fetched, that names the task. Merge or land first when
the task should close on that evidence. Recovery to `done` is refused when
nothing landed or the branch or forge could not be read.

A task that delivers no change is the exception and recovers to `done` without
a landing: one tagged `no-diff-expected`, `orchestration`, `resident` or
`act-request`, a human crew's decision or act request, a plugin request, or a
workspace checkout that is not a git repository. To close a refused task that
lands nothing, recover the claim to `review`, then run:

```bash
orbit task update <id> --status done --lands-nothing <reason>
```

`lands_nothing` is the same field on `orbit.task.update`. Task history keeps
the reason, and the field is refused when a landing is found. Retrying the
landing holds again until the candidate or the rules change; do not resume
the held run.

Unreadable changed files are held by any rule with `paths`. No-diff and
already-landed completions have no diff, so only complexity, type and tag
rules apply. The `task_complete` transition also refuses a task matching a
complexity, type or tag rule, so no route reaches `done` past it. For an owner
landing, the rules come from the owner's workspace config.

Loading fails on an unknown key, an empty rule, a blank name, glob or tag, a
glob that is not a confined relative path, an exclude-only `paths`, an unknown
type, or a complexity outside the four levels (`unassessed` refused too).

Errors found after a rule decodes name its 1-based position
(`completion.hold[2]`): empty rule, blank name/glob/tag, bad glob, exclude-only
`paths`, `complexity_at_least = "unassessed"`. Schema errors (unknown key,
unknown complexity or type value) name only `completion.hold` and the bad field
or value. Verify with `orbit config get completion.hold` and `orbit config
keys`.

## Distributed-drain completion policy

`workflow.distributed_completion` sets how far the owner takes an accepted
distributed-drain handoff: `review` (default) or `done`; anything else fails
config load. The owner's own configuration always governs: admission captures
it into the claim, acceptance records it as the handoff's authorization, and
landing rechecks it before merging. A follower cannot grant itself this
authority, and nothing it sends changes what the owner requires.

| Value | Behavior |
|---|---|
| `review` | Every accepted handoff waits for an operator's **Approve for landing** on the owner's dashboard before anything lands. |
| `done` | Acceptance authorizes the handoff and the owner's landing pipeline merges and completes it, as `--complete` does for owner tasks. |

Set it in the owner's workspace, from its registered checkout:

```bash
orbit config set workflow.distributed_completion done
```

Stay on the default until the drain and landing path are routinely clean, then
opt in one workspace at a time.

Each owner runtime reads the key when it opens: after changing it, restart
`orbit web serve`, any active drain, and any running landing worker's owner
process (a running landing worker keeps its value until it finishes), then
verify with `orbit config get workflow.distributed_completion`.

Revert by writing `review`; since landing rechecks the key, this stops
owner-policy-authorized handoffs not yet landed, but not one an operator
already approved (it lands through the operator authorization path). Claims
admitted before opting in keep their `review` contract and still need
**Approve for landing**.

`done` changes only who authorizes completion. Every gate captured at
admission still holds: the owner's required validation commands, any review
gate, and owed post-deploy criteria (a handoff with outstanding post-deploy
measurements settles in `review` until an operator records each criterion
met). For execution mechanics, see
[Distributed drain](../../orbit/references/setup/distributed-drain-setup.md).

A report whose only partial is owed to `bubblewrap_tests` is eligible for
native pre-merge candidate selection, as are reports whose partials are owed
only to `required_checks` or `merged`. That eligibility does not mean the PR
is ready to merge. Before requesting a merge, Orbit verifies hosted Linux
evidence for every named test on the current head; absent or stale evidence,
or a pass that omits a named test, prevents the merge (direct landing refuses
and auto-landing skips the candidate).

For a claimed PR handoff without operator approval, the same preflight also
settles a readable newest report that owes `bubblewrap_tests` as if the
anticipated evidence were observed: the verified Bubblewrap coverage, `merged`
and `required_checks`. Any criterion that settlement would still hold refuses
the merge, so an `unmet` criterion, a `partial` without `owed_to`, or one owed
to `base_ci` stops it.

That refusal comes before any merge intent is recorded or merge sent: the pull
request stays open, and it writes no `unmet_criteria_held` entry. The post-merge
hold below is separate and applies only after a merge has landed. Operator
approval skips the preflight (see below).

The owner also reads the newest unmet-criteria report when it lands a claimed
leaf under `workflow.distributed_completion = "done"`. On a claimed PR
landing (ordinary or intent reconciliation), the owner attaches observed
post-handoff evidence: `merged`, and `required_checks` when owed and a fresh
read shows every required check passed on the merged head (a skipped or
neutral check counts only when complete history shows it never failed there).

It also attaches `bubblewrap_tests` when owed and hosted Linux evidence
proves the named deferred tests on the exact merged head with all required
checks explicitly passed. `base_ci` is never observed.

Each `partial` owed to observed evidence is recorded met in
`unmet_criteria_met_by_pipeline` instead of holding. When every reported
criterion is met this way, the task reaches `done` unless an independent hold
such as an outstanding post-deploy measurement still applies.

Outside that preflight, any remaining `unmet` criterion, `partial` without
`owed_to`, `partial` owed to unobserved or unreadable evidence (`base_ci`,
absent or malformed `post_handoff_evidence`, or non-PR local, no-diff and
already-landed owner landings), or unreadable newest report does not stop the
merge: the owner lands the candidate and leaves the task in `review` with
`unmet_criteria_held` naming only the remaining criteria or unreadability.

The preflight does not read an unreadable report, so that report follows this
path. If the evidence observed after a merge falls short of the anticipated
evidence, the same post-merge hold applies.

An operator's approval of the handoff (`review` policy or **Approve for landing**)
accepts a readable shortfall: it is exempt from the unmet-criteria hold and
writes no `unmet_criteria_met_by_pipeline` entry, while outstanding
post-deploy measurements still hold completion in `review`. It also skips
the Bubblewrap preflight, though the merge still waits for the forge to
report the pull request mergeable and for any owed hosted check to pass.

It does not accept an unreadable newest report: approving a handoff whose
newest report cannot be read says so on the approval (the report cannot be
read, with the unreadability reason), the change may still land, and after
the merge the task stays in `review` under an `unmet_criteria_held` entry
naming the unreadable report until a person resolves it.

Verify the readback and the effective layer:

```bash
orbit config get workflow.distributed_completion
orbit config get --scope workspace workflow.distributed_completion
orbit config show
orbit config show --all
```

`orbit config show` labels configured rows `workspace` or `global` and
unconfigured rows `default`, without file paths: see the `Layers (later wins)`
banner, or `orbit config show --json` for per-key path provenance. A workspace
value overrides the global one. `orbit config show --scope workspace` shows
one file's values without the other layer.
