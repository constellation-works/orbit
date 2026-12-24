---
title: Task Closure — Design
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-23
last_validated: 2026-12-23
status: Draft
feature: task-closure
doc_role: design
type: design
summary: "The facts Orbit compares before a merge closes a task, who may approve a head, the typed reasons a task stays open, the follow-up for what is not met, four ordered steps, and which of today's parts each step removes"
tags: [task-closure, delivery, review-gate]
paths: ["crates/orbit-core/src/app/task/external_merge/**"]
related_features: [review-gate, activity-job, human-decision-channel, distributed-drain, operator-act]
related_artifacts: [ORB-39798, ORB-40319, ORB-40919, ORB-39797, ORB-37981]
---

# Task Closure — Design

This page says how a task closes after its pull request merged: which facts are compared, who
may approve, what happens when a fact is missing, and in which steps today's code gets there.
It proposes; nothing is built. Whether the merged result builds is a neighbouring question,
designed under [vcs-domain](../vcs-domain/1_overview.md). Post-deploy
criteria are left as they are.

Code was read at `d196525d06` (agent-main, 2026-12-24 UTC). Figures are measured unless a
sentence says estimate.

## 1. Two questions, kept apart

Closing a task after a merge answers two questions. Today they are answered together, route by
route, and either one can hold the task.

| Question | Decides | When the answer is no |
|---|---|---|
| Is what landed what was approved? | whether the task closes | the task stays open with one typed reason ([§4](#4-when-a-fact-is-missing)) |
| Is everything the task asked for met? | nothing about the close | what is owed becomes one follow-up task ([§5](#5-what-is-not-met)) |

The first question is about integrity: a closed task is Orbit's statement that the approved work
is on the base. The second is about completeness. The change is already merged when it is
asked, so holding the task changes nothing on the base. It only hides the task's dependents and
waits for a hand.

## 2. The facts and the comparison

Orbit compares four facts. Each has one source.

| Fact | Read from | Compared with |
|---|---|---|
| **Approved head** | the approval on record for the task ([§3](#3-who-approves)) | nothing; it is the reference |
| **Base** | the forge: the pull request's base branch | the task's delivery branch (the base branch of its run, else of the workspace), and the base the approval names |
| **Landed tree** | Git, after a fetch: the tree of the merge commit the forge reports | the tree Git computes when it merges the approved head onto the merge commit's first parent |
| **Who merged** | Orbit's own merge record when Orbit sent the merge; else the forge's login | nothing in this design; it is written on the close |

**The comparison.** With `M` the merge commit and `H` the approved head:

```text
git rev-parse M^{tree}   equals   git merge-tree --write-tree H M^
```

`M^` is the commit the change really landed on, so the comparison also holds when something else
landed in between. `M` must be on the fetched base branch. No working tree is touched.

- It holds for a squash, a merge commit and a pull request whose head was refreshed from its
  base: none of them adds content of its own.
- It fails for a repair, a resolved conflict or any other commit after the approved head. That
  content is new and needs an approval of its own.
- It says what landed. It does not say that it builds or that anybody may approve it.

**The comparison exists already.** `merge_delivers_head`
(`crates/orbit-engine/src/executor/automation/vcs/checks/base_update.rs:351`) makes exactly this
check. It is called only inside the proof of a clean base refresh, which first walks the head's
first-parent chain and requires every commit to be a two-parent merge of the base. The chain
proof refuses a head that reached the same tree another way. The landing session's practice is the
tree comparison alone, done by hand for every hand-built task.

**Who merged is recorded, not judged.** Orbit does not read who merged today; its forge types
have no such field (`crates/orbit-runtime/src/host/forge/forge_type.rs`). Where agents and the
operator work through one forge account, the login cannot tell them apart. An approval is
therefore never inferred from a merge. A host with separate forge accounts could later let a
named merger count ([§6](#6-steps), after step 4).

**The rule against weak proof stays.** A comment, a pull request number, a branch name, passing
checks or an equal tree is never authority. The approval is the authority. The comparison only
shows that the approved head is what landed.

## 3. Who approves

An approval is one record: task and the digest of its description and criteria, repository, base
branch, head commit, who approved, with what authority, and when. It may be written before the
merge or after it. The task closes when both exist and the comparison holds.

| Delivery | Approved head | Approved by |
|---|---|---|
| Published by a run, in a workspace that reviews before landing | the final candidate of the accepted review certificate | Orbit's review gate |
| Published by a run, with no review configured | the published head | the run, under the completion it was started with |
| A follower's handoff the owner accepted | the accepted candidate | the owner's acceptance |
| Built by hand | the head named in the link | whoever linked it: the operator, or a session the host lets link (step 1) |
| Any of these, when a `completion.hold` rule matches its diff | the head the operator answered for | the operator |

Three of these exist today as separate records: the certificate, the publication and the link.
The design gives them one reading. What is new is the last row as a record, and the widening of
the fourth.

**A hold is decided on the real diff.** Today hold rules are decided on a delivery Orbit made.
A pull request built by hand has none, so the owner answers the same question elsewhere. Under
this design the rules are decided on the diff of the pull request that closes the task, as
`pr_complete` decides them for a run.

**An approval names what was read.** Between the first reading and the merge the head changed in
about 14 of the 23 hand-built tasks (the landing session's estimate): findings were repaired and the
base was merged in. It never changed between the last reading and the merge. So the link is
written at the last reading. A refresh from the base after that keeps the approval, because the
comparison still holds. A repair does not.

**What a link by a session proves.** It proves which head was named, by which session and model,
and that this head is what landed. It does not prove that a second pair of eyes read it: Orbit
cannot tell two sessions of one model apart beyond what they report. The record says so in its
authority field.

## 4. When a fact is missing

A doubt leaves the task in its status. It is recorded once for each task, merge commit and
reason, and it is an expected outcome with a code, never an execution failure.

| Doubt | Code | The record names | What ends it |
|---|---|---|---|
| The pull request merged and no approval names a head | `not_approved` | the merged head, and who may approve it | an approval of the merged head |
| An approval exists, and the diff needs a higher one | `approval_insufficient` | the hold rule and its match | the operator's approval of that head |
| The task's description or criteria changed after the approval | `approval_stale` | both digests | a new approval |
| The landed tree differs from the computed merge | `tree_differs` | approved head, merged head, merge commit, and up to 20 differing paths | an approval of the merged head, by someone who read the difference |
| The trees cannot be computed: an object is missing, or the computed merge conflicts | `tree_unknown` | what could not be read | a later pass that can read it, or an approval of the merged head |
| It merged into another branch than the task's delivery branch | `wrong_base` | both branches | the operator |

Three states are not doubts and write nothing to the task's history:

- The task has no pull request on record. `settle-merged` says how to record one.
- The pull request is not merged.
- A run of the task's own is still at work. It closes the task.

A forge that cannot be read is a failure of the pass and is retried. It says nothing about the
task.

**The reason must reach the task.** [ORB-40319] found a refusal that was not recorded for
hours. A doubt under this design is written in whatever state the task is. [ORB-40919] found a
proven head mismatch recorded as an unexpected execution failure. Every row above is a typed
refusal that diagnostics counts as expected.

## 5. What is not met

The operator decided on 17 December that an unmet criterion closes the task and becomes a
follow-up ([ORB-37981]). This design applies that to everything a criterion still owes when the
merge is verified.

| The handoff reported | At the close |
|---|---|
| every criterion met, or no report | nothing more |
| `partial`, owed to `merged` | met by the merge |
| `partial`, owed to evidence Orbit read for this merge (`required_checks`, `bubblewrap_tests`) | met, as today |
| `partial`, owed to evidence nobody read (`base_ci`, or checks with no proof for this merge) | goes to the follow-up |
| `partial` with no `owed_to`, or `unmet` | goes to the follow-up |
| a report that cannot be read | goes to the follow-up, which says the report was unreadable and lists every criterion as unchecked |

**The follow-up.** One task for each closed task, in the same workspace. It carries the owed
criteria as its acceptance criteria, each with the implementer's reason. It is related to the
source task and names the merged pull request. The source task's history names it. A repeated
pass files no second one: the follow-up is keyed on the source task and the merge commit. It
lands as `proposed`, like any filed task.

**What this ends.** No route refuses a merge or a close because of a criterion. The questions
"which evidence proves which part" and "who may accept a shortfall" leave the closing path.
[ORB-39797] asks how a criterion owed to base CI is proved on the merge commit. Here that
criterion becomes the follow-up's criterion, and whoever takes the follow-up reads base CI.

**Its cost.** The dependents of the closed task become eligible although a criterion is open.
The code they build on is merged either way.

## 6. Steps

Shortest first. Each step works without the next.

| # | Step | Removes | Changes |
|---|---|---|---|
| 1 | **A hand-built pull request is named once.** The session that hands the task over links the pull request and the head it read. The existing settlement of a linked delivery closes the task when that head has merged. The hold rules are decided on the linked diff. | 23 of the 29 listed tasks; four of the nine to ten writes for each hand-built task | Who links: today the operator only. A host setting, off by default, lets identified agent sessions link. The link records who and with what authority |
| 2 | **What is not met becomes a follow-up** ([§5](#5-what-is-not-met)). | 2 of the 29 | [ORB-37981], widened from `unmet` to everything still owed |
| 3 | **An approval names a head.** A held landing raises one decision request for the pull request and head, also for a hand-built one. The operator's answer is the approval. Orbit then merges and closes; if that head already merged, it closes. An approval after the merge names the merged head and closes on the comparison. | 4 of the 29; the second act on every held task; the approval given in a chat | The approval becomes a record. A decision request for a landing exists today only for a handoff Orbit delivered |
| 4 | **One comparison in every route.** Every route that closes a task with a pull request on record uses the comparison of [§2](#2-the-facts-and-the-comparison) and the reasons of [§4](#4-when-a-fact-is-missing). | no further class of hand work | removes the parts of [§7](#7-what-can-go) |

Steps 1 and 2 are the shortest version that removes hand work. Step 1 changes who may do one
thing and is otherwise the code that runs today. Step 2 is a decision already taken.

**After step 4, if wanted.**

- Orbit's review gate reviews a linked head, so a hand-built delivery gets the same certificate
  as a run's. Today no command reviews a hand-opened pull request.
- A host with separate forge accounts names the mergers whose merge counts as an approval.
- Post-deploy criteria follow the rule of [§5](#5-what-is-not-met).

**Every step waits for the operator.** Each edits `crates/orbit-core/src/app/task/external_merge/**`,
the one path of the task app under the security review rule. Step 1 also changes who links,
which is the operator's decision whatever the path.

## 7. What can go

Each part goes in the step that replaces it, as its own change.

| Today's part | Where | Goes with | Replaced by |
|---|---|---|---|
| The unmet-criteria hold on a merged task, its override when the operator merged, and the acceptance of a shortfall | `external_merge/candidate/landing.rs:439-513`, `external_merge/handoff.rs:137-175`, `app/resident/shortfall.rs` | step 2 | the follow-up |
| The base CI scope text and its refusal | `external_merge/base_ci_scope.rs` (125 lines) | step 2 | the follow-up's criterion |
| The refusal of `land` and auto-land before a merge because of a criterion | `external_merge/land.rs`, `external_merge/auto_land.rs` | step 2 | nothing: a criterion no longer blocks a merge |
| The merge and the approval as two acts on a held task | `docs/config/11-review.md`, "Release a held task" | step 3 | one answer |
| The chain proof of a base refresh: every commit a two-parent merge of the base | `orbit-engine/.../vcs/checks/base_update.rs:46-103` | step 4 | the comparison, which is its last step |
| The match of every candidate against the 100 most recent merges | `external_merge/entry.rs:28` | step 4 | a read of each recorded pull request |
| Reading required checks again after the merge, with the recovery of a skipped close run | `external_merge/interrupted.rs:140-165` | step 4 | nothing in closing: checks gate the merge, and a red base is the CI sweep's subject |
| Three refusal codes and free text | `external_merge/refusal.rs:15-35` | step 4 | the six codes of [§4](#4-when-a-fact-is-missing) |

The settlement code is 9,134 lines in 21 files, its tests 11,743 lines in 12 files with 128
scenario rows, and its runbook 478 lines. How many of those lines go was not estimated. The
routes of a follower's handoff were not read for this design ([§11](#11-concerns--honest-limitations)).

## 8. The five tasks

| Task | What it asks | Here |
|---|---|---|
| [ORB-39798] | A governed way to close when the merged head was repaired by hand | An approval of the head that merged ([§3](#3-who-approves)), then the comparison. Step 3 |
| [ORB-37981] | An unmet criterion closes the task and becomes a follow-up | [§5](#5-what-is-not-met), widened. Step 2 |
| [ORB-39797] | Proof of a criterion owed to base CI on the merge commit | The criterion goes to the follow-up; closing reads no base CI. Step 2 |
| [ORB-40319] | A refusal was not recorded for hours | A doubt is written in whatever state the task is ([§4](#4-when-a-fact-is-missing)). Step 4, or alone as the bug it is |
| [ORB-40919] | A head mismatch is recorded as an unexpected failure | Every doubt is a typed, expected refusal. Step 4, or alone |

[ORB-40319] and [ORB-40919] are small and stand on their own. Nothing here needs them to wait.

## 9. New records

| Record | Who reads it, and for what | Size |
|---|---|---|
| The approval | the closing pass, to compare; the operator, to see who approved which head | one for each approved head of a task; a few hundred bytes |
| The close | whoever asks why a task is done: pull request, approved head, approval, merged head, merge commit, first parent, who merged | one for each task; replaces today's landing note |
| A doubt | the operator, through `orbit attention`; the next pass, to not repeat it | one for each task, merge commit and reason; a pass that finds the same doubt writes nothing |
| The follow-up task | whoever takes it | at most one for each closed task and merge |

How many follow-ups a week this files was not counted.

## 10. Choices for the operator

1. **The rule.** A merge closes a task on the comparison with an approved head, and a criterion
   never holds the close. Recommended.
2. **Who links a hand-built pull request.** There are two answers, each with its price.
   - *A session the host names may link.* Price: the approved head of a hand-built delivery is
     then named by an agent session and not by the operator. The record says so, and a hold
     rule that matches the diff still needs the operator's answer. Gain: the hand closes end,
     and every close carries its comparison.
   - *Only the operator links, as today.* Price: each hand-built pull request needs the
     operator once, or its close stays a close by hand with no comparison on record. A landing
     session served with full operator authority can link too, but that authority is far
     wider than linking.

   Recommended: the first, by a host setting that is off by default.
3. **Whether "not met" includes "partly met".** [ORB-37981] is written for `unmet` only.
   Recommended: yes, one rule for both, as in [§5](#5-what-is-not-met).
4. **Removal.** Recommended: each old part goes in the step that replaces it, not in a later
   cleanup.

## 11. Concerns & Honest Limitations

- **Nothing was run.** The settlement of a linked delivery was read, not exercised. It also
  demands proof of the required checks on the merged head. How often that refuses a hand-built
  pull request is unknown; step 1 has to measure it on its first tasks.
- **The routes of a follower's handoff were not read.** They keep their own checks in steps 1
  to 3. Step 4 needs its own reading of them before it is filed.
- **The count of calls is a floor**, as said in the overview: one command, one host.
- **The comparison needs the objects.** The approved head and the merge commit must be fetched
  into the owner's repository. A computed merge that conflicts gives `tree_unknown`, not a close.
  A rebase merge was not tried.
- **A link by a session is weaker than a review.** [§3](#3-who-approves) says what it proves.
- **Follow-ups are new tasks.** Their number was not counted, and a dependent may start on work
  with an open criterion.

## 12. How the counts were made

- **Calls of `settle-merged`:** rows of the audit log on the owner host with command `task` and
  subcommand `settle-merged`, 2026-12-10 to 2026-12-24, by outcome.
- **The 29 tasks:** the task numbers in the comments on [ORB-39798], classed by what each
  comment says.
- **Routes and sizes:** read from the code at `d196525d06` by a subagent, and checked by hand
  where this page relies on it: the comparison helper and where hold rules are decided.
- **Writes for each hand-built task, and how often a head changed:** the landing session's own
  account. The second is an estimate.

## Task References

- [ORB-39798] — asks for a governed way to close a task whose merged head was repaired by hand; holds the list of hand closes
- [ORB-37981] — records the operator's decision that an unmet criterion becomes a follow-up task
- [ORB-39797] — asks how a criterion owed to base CI is proved after the merge
- [ORB-40319] — reports a refusal that was not recorded for hours
- [ORB-40919] — reports that a head mismatch is recorded as an unexpected failure

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
