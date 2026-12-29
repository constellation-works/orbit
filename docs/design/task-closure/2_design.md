---
title: Task Closure — Design
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-28
last_validated: 2026-12-24
status: Accepted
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
landed on the base. It says what landed, not what is there now: a later revert reopens
nothing. The second is about completeness. The change is already merged when it is
asked, so holding the task changes nothing on the base. It only hides the task's dependents and
waits for a hand.

## 2. The facts and the comparison

Orbit compares five facts. Each has one source.

| Fact | Read from | Compared with |
|---|---|---|
| **Approved head** | the approval on record for the task ([§3](#3-who-approves)) | nothing; it is the reference |
| **Merged head** | the forge: the pull request's head when it merged | the approved head, by the first comparison |
| **Landed tree** | Git, after a fetch: the tree of the merge commit the forge reports | the merged head, by the second comparison |
| **Base** | the forge: the pull request's base branch | the task's delivery branch (the base branch of its run, else of the workspace), and the base the approval names |
| **Who merged** | Orbit's own merge record when Orbit sent the merge; else the forge's login | nothing in this design; it is written on the close |

**Two comparisons.** With `A` the approved head, `H` the merged head and `M` the merge commit:

1. *From the approved head to the merged head.* `H` is `A`. Or `H` reaches `A` along its first
   parents, and every commit on the way is a merge of two parents whose other parent was on the
   base before the landing and whose tree is exactly the clean merge of the two. That is a
   refresh from the base and nothing else.
2. *From the merged head to the base.* `M` is on the fetched base branch, and

   ```text
   git rev-parse M^{tree}   equals   git merge-tree --write-tree H M^
   ```

   The landing added nothing to the merged head.

Both must hold. No working tree is touched. "On the base before the landing" means an ancestor
of `M^`, the commit the landing was put on.

`M^` stands for the base only when a landing made `M`. Before a landing the base cannot hold
the approved head, so two shapes say that no landing did:

- `M` is the merged head itself: the base was moved forward to the head. The task closes
  only when `H` is `A`.
- `M` is another commit and `M^` already holds `A`. The task stays open, whatever `H` is.
  No landing a forge makes has that shape: a squash and a merge commit sit on the old tip of
  the base, and a rebase landing makes new commits.

One comparison of the landed tree with the approved head would not do. A rebase landing puts
the pull request's own earlier commits under `M`, and a commit added after the approval would
then count as base. With two comparisons no commit of the pull request is taken for the base.

| How it landed | Result |
|---|---|
| A squash, a merge commit or a rebase landing of the approved head | closes |
| The same after one or more refreshes from the base by a merge | closes |
| One more commit after the approved head, a repair or a conflict resolved by hand, by any landing method | open, `head_differs` |
| Another head than the approved one | open, `head_differs` |
| A head refreshed by a rebase, or a commit and its revert after the approved head | open, `head_differs`. The content is the approved one; the first comparison cannot show it |
| A landing that added content of its own to the merged head | open, `tree_differs` |
| The merge commit is the merged head itself: the base was moved forward to the head | closes only when the merged head is the approved head; else open, `head_differs` |
| The merge commit is another commit, and its first parent already holds the approved head | open, `base_unknown`, also when the merged head is the approved head |

Each row was replayed with plain Git on a toy repository
([§12](#12-how-the-counts-were-made)). The forge was not tried.

- The comparisons are about content, not history. They say that the landing put the approved
  change on the base and nothing more. They do not say that it builds, or that anybody may
  approve it.
- The first comparison shows the approved head plus merges of commits that are in the merge
  commit's first parent. That is "plus merges of the base" as far as the first parent is the
  base: Orbit does not see the base's tip from before the landing itself.
- They do not see a commit that somebody pushed straight to the base, beside any pull request.
  That commit is no task's delivery, and a merge of it into the head reads as a refresh.
  Whether it can happen is decided by the forge's rules for the base branch.

**Both comparisons exist already.** `verify_merged_base_refresh`
(`crates/orbit-engine/src/executor/automation/vcs/checks/base_update.rs`) makes the second with
`merge_delivers_head` and the first with `verified_base_update`, for a run's publication whose
pull request merged at another head. The design gives them one reference, the approved head of
[§3](#3-who-approves), and uses them in every route (step 4). The landing session makes the
second comparison by hand after every merge by hand: about 60 squash merges since 2026-12-22,
equal every time (its own account).

The check of the merged result before landing, designed under
[vcs-domain](../vcs-domain/1_overview.md), compares the same two trees as the second
comparison. There is one helper for both. Whoever builds second uses the first one's.

**Who merged is recorded, not judged.** Orbit does not read who merged today; its forge types
have no such field (`crates/orbit-runtime/src/host/forge/forge_type.rs`). Where agents and the
operator work through one forge account, the login cannot tell them apart. An approval is
therefore never inferred from a merge. A host with separate forge accounts could later let a
named merger count ([§6](#6-steps), after step 4).

**The rule against weak proof stays.** A comment, a pull request number, a branch name, passing
checks or an equal tree is never authority. The approval is the authority. The comparisons only
show that the approved head is what landed.

## 3. Who approves

An approval is one record: task and the digest of its description and criteria, repository, base
branch, head commit, who approved, with what authority, and when. The task closes when an
approval and a merge exist and both comparisons hold.

**An approval after the merge is the operator's alone.** An approval written after the merge
names the merged head, so the comparisons hold by construction and prove nothing by themselves.
What counts then is who approves. So a link by a session counts only when the forge itself
answers, at the moment the link is written, that the pull request is open and that its head is
the named one. Orbit records that answer with the link. The times of the link and of the merge
are compared as a second line only; where the two clocks differ, the doubt is `not_approved`.
A link a session writes later is kept on record and leaves the same doubt. After the merge only
the operator's own approval may name what landed: the merged head, or the merge commit when the
landing itself added content.

| Delivery | Approved head | Approved by |
|---|---|---|
| Published by a run, in a workspace that reviews before landing | the final candidate of the accepted review certificate | Orbit's review gate |
| Published by a run that may complete, with no review configured | the published head | the run, under the completion it was started with |
| Published by a run that was told to stop at review | the head the operator answered for, or landed through Orbit | the operator ([§10](#10-choices-for-the-operator), choice 4) |
| A follower's handoff the owner accepted | the accepted candidate | the owner's acceptance |
| Built by hand | the head named in the link, recorded before the merge | whoever linked it: the operator, or a session the host lets link (step 1) |
| Any of these, when a `completion.hold` rule matches its diff | the head the operator answered for | the operator |

Three of these exist today as separate records: the certificate, the publication and the link.
The design gives them one reading. What is new is the last row as a record, the widening of the
fifth, and the third: today a task whose run was told to stop at review closes on its published
head when the pull request merges, and no approval is on record. A run that has no right to
complete does not approve its own head.

**A hold is decided on the real diff.** Today hold rules are decided on a delivery Orbit made.
A pull request built by hand has none, so the owner answers the same question elsewhere. Under
this design the rules are decided on the diff of the pull request that closes the task, as
`pr_complete` decides them for a run.

**A merge by hand releases no hold on its own.** A merge made outside Orbit is not an approval.
Without the security review described next, the task
stays open after it while an operator decision is open, while a completion hold is recorded, or
while a `completion.hold` rule matches the merged diff, whether a run delivered the pull request,
a claim since released or recovered did, or nothing Orbit ran did. A blocked task's triage
question is the one decision that does not count: it asks how to get the task going again, which
the merge answers. The write that closes the task
asks all three, so no route without a handoff passes them by. A follower's stopped or revoked
handoff is held the same way on its accepted diff, whether or not its report owes anything. The
operator's standing approval of the handoff releases the recorded hold and the rules, except that
a rule still holds an approved handoff that owes something. An approval given or withdrawn while
the merge is read refuses that pass. The owner landing job asks the same before it completes a
delivery somebody else merged or landed, and asks the decision and the recorded hold again right
before a merge or fast-forward of its own. The land tool and owner auto-landing ask all three
before they send a merge, for every task the delivery run carried
([review settings](../../config/11-review.md#holds-on-other-routes)).

**The one exception: a security review of the merged head.** A merge by hand releases a
completion hold, recorded or matched by a rule, when all of these hold:

- the newest independent review verdict on exactly the merged head accepts it and says it was a
  security review;
- that verdict was recorded before the merge;
- Orbit sent no merge of the pull request. A merge request the forge refused or never received is
  the only trace that proves this; where the records leave it open, Orbit sent the merge.

The task then closes without a command, and its close record names the reviewer and the head and
says that the pull request was merged on GitHub by a person who is not known. Otherwise the hold
stays, and the one refusal entry says what is missing: no security review, a review of another
head, only the author's review, a later request for changes, a review recorded after the merge, or
Orbit's own merge. Open decisions, execution claims, unmet and post-deploy criteria hold as before.

A follower's handed-off delivery keeps its claim, and a claim refuses a verdict. One write is
admitted: a security verdict by someone other than the author, once the owner landing has
stopped, on the accepted head or that head brought up to its base. It records the comment and the
verdict and changes no status, lease, claim, authority or criterion.

The limit is that GitHub names an account and no person. Any merge by hand of the reviewed version
closes the task, whoever made it. "Security review" is the reviewer's own statement: Orbit checks
that the reviewer is recorded apart from the author, not how they read the change. A review
certificate does not count, since it never says it looked at security, and a comment is no review.
The rule covers only the pull request the task already takes as its delivery. A task whose
recorded delivery is another, closed pull request stays with the operator.

**What the linked route asks.** A link the operator makes themself, in their own name, names a
head and is their approval of it, written before or after the merge. So it answers a matching
rule. It does not answer a recorded hold or an open decision. A link an agent writes answers none
of the three, whether it comes from a session the host serves with operator authority or from one
`machine.delivery.agent_link` admits. Such a task waits for the operator's approval, as does one
whose link records no actor, which is nobody's.

**An approval names what was read.** Between the first reading and the merge the head changed in
about 14 of the first 23 hand-built tasks (the landing session's estimate): findings were
repaired and the base was merged in. It never changed between the last reading and the merge. So
the link is written at the last reading. From step 4 on, a refresh from the base after that
keeps the approval, because the first comparison holds. A repair does not. In step 1 the merged
head must be the linked head itself, as today, and a refresh after the link needs a new link
before the merge.

**A link moves only by an act.** A second link replaces the first, and both stay on record. A
session's link never replaces an operator's: an operator's link is the operator's approval of a
head, and a session's link is no approval, so replacing it would take the operator's approval
back on a session's word. For the same reason an agent's link from a served session changes
nothing when it names the head the operator linked themself. A session replaces a session's link, and the operator replaces
either. A link from inside a run is refused, so no run approves its own work.

**What a link by a session is not.** Today a link gives no right to merge and is no review.
That stays. A session's link does not count:

- in place of a review, where the workspace reviews before the pull request or before landing,
  where the task carries the tag that asks for a security review, or where its run was admitted
  under review. The doubt is `approval_insufficient`. In step 1 only Orbit's certificate for
  that head meets a required review when a merge settles the task; the operator may separately
  approve a task that is in review, and an approval of one head that settlement reads is step 3.
  On the owner host no workspace reviews by timing today (the second reader's reading), so this
  holds none of the listed tasks;
- over a hold rule that matches the diff, a hold recorded on the task, or an open decision;
- over a delivery Orbit recorded itself: a session cannot name another head for a task whose
  run published one;
- when it is written by a managed run, a routine or Orbit's own writer;
- as leave to merge.

**What a link by a session proves.** It proves which head was named, by which session and model,
before the merge, and that this head is what landed. It does not prove that a second pair of
eyes read it: Orbit cannot tell two sessions of one model apart beyond what they report. The
record says so in its authority field.

## 4. When a fact is missing

A doubt leaves the task in its status. It is recorded once for each task, merge commit and
reason, and it is an expected outcome with a code, never an execution failure.

| Doubt | Code | The record names | What ends it |
|---|---|---|---|
| The pull request merged and no approval that counts names a head. A session's link written after the merge does not count | `not_approved` | the merged head, and who may approve it | the operator's approval of the merged head |
| An approval exists and a higher one is needed: a hold rule matches the diff, a hold is recorded on the task, a decision is open, or a session's link stands where a review is required | `approval_insufficient` | the rule and its match, the hold, the decision, or the review that is required | the operator's approval of that head; where a review is required, also Orbit's certificate for it |
| The task changed after the approval: its description or criteria, or it was sent back or shelved | `approval_stale` | both digests, or the change of status | a new approval |
| The merged head is not the approved head and does not reach it by clean merges of the base | `head_differs` | approved head, merged head, and the first commit on the way that is no clean merge of the base | the operator's approval of the merged head, after reading the difference |
| The landed tree is not the clean merge of the merged head | `tree_differs` | merged head, merge commit, and up to 20 differing paths | the operator's approval of the merge commit, after reading the difference |
| A tree cannot be computed: an object is missing, a computed merge conflicts, or the merge commit has no parent | `tree_unknown` | what could not be read | a later pass that can read it, or the operator's approval of what landed |
| The merge commit's first parent already holds the approved head, so it does not stand for the base before the landing | `base_unknown` | the merge commit and its first parent | the operator's approval of the merge commit, after reading what lies under it |
| The reported merge commit is not on the fetched base branch | `merge_not_on_base` | the merge commit and the branch | a later pass that finds it there, or the operator |
| It merged into another branch than the task's delivery branch | `wrong_base` | both branches | the operator |
| The pull request on record was closed without a merge | `delivery_closed` | the pull request | a new link or a new publication |

Three states are not doubts and write nothing to the task's history:

- The task has no pull request on record. `settle-merged` says how to record one.
- The pull request is open.
- A run of the task's own is still at work. It closes the task.

A forge that cannot be read is a failure of the pass and is retried. It says nothing about the
task. The same holds for anything a session's link is held to that cannot be read just now: the
pull request's commits, the task's records, its review certificate. A diff that was fetched and
still cannot be listed is a doubt instead: a `paths` rule holds on it, as it does for a run.

**Which task a merge may close.** One that waits for its delivery. For a linked pull request
that is a task in progress, in review or blocked, as today. Every other route keeps the
statuses it accepts today; this design widens none.

**More than one pull request.** What counts is the current pull request of each delivery: the
newest link and the newest publication. One that was replaced is history and raises no
`delivery_closed`. Each current one is compared with its own approval, and the task closes
when every current one has merged and holds. Today the newest one decides
(`external_merge/candidate/landing.rs:299-311` and `external_merge/manual_link.rs:300-305`,
the second reader's reading).

**What must stay open.** Four cases, each a scenario for the builder. Each fails when its rule
is left out.

| # | The case | Must give | Without the rule |
|---|---|---|---|
| 1 | A session links a pull request after it merged and names the merged head | open, `not_approved`; the link stays on record | the merged head is compared with itself, and the task closes |
| 2 | The approved head and one more commit land by a rebase merge | open, `head_differs` | the commit lies under the merge commit, counts as base, and the task closes |
| 3 | A session links the head of a task that carries the security-review tag, in a workspace that reviews before landing, and that head merges | open, `approval_insufficient` | the link stands in place of the review, and the task closes |
| 4 | A run that was told to stop at review publishes a head; the pull request merges at that head and no approval is on record | open, `not_approved` | the run's own publication counts as the approval, and the task closes |

**The reason must reach the task.** [ORB-40319] found a refusal that was not recorded for
hours. A doubt under this design is written in whatever state the task is. [ORB-40919] found a
proven head mismatch recorded as an unexpected execution failure. Every doubt in the table is a
typed refusal that diagnostics counts as expected.

## 5. What is not met

A criterion that is still owed never holds the close. What happens to it depends on what can
end it.

**Counted first.** From 2026-12-10 to 2026-12-24, 182 tasks on the owner host carry a report
that names a criterion: 208 criteria.

| The newest report says | Criteria | Tasks | Tasks still owing it after Orbit's own reading |
|---|---|---|---|
| partly met, and names nothing that could prove the rest | 108 | 97 | 97 |
| partly met, owed to the required checks | 69 | 63 | 13 |
| partly met, owed to base CI | 14 | 13 | 13 |
| unmet | 10 | 9 | 9 |
| partly met, owed to the merge | 6 | 6 | 0 |
| partly met, owed to the sandbox tests | 1 | 1 | 0 |

A task can name two kinds. Orbit's own reading cleared 52 of the 182 tasks; 130 still owed
something. One follow-up for each of those is 130 new tasks in two weeks, and the heap would
move, not shrink. So the rule goes by kind.

| Kind | At the close | Afterwards | In the two weeks |
|---|---|---|---|
| Owed to evidence Orbit can read: required checks, sandbox tests, the merge, base CI | closes | Orbit reads the evidence on a later pass and records the criterion met. Red, or nothing to read a day after the merge: one follow-up | at most 26 follow-ups |
| Unmet | closes | one follow-up, filed at the close ([ORB-37981]) | 9 follow-ups |
| Owed to a person's act: an approval, a right the run does not have | closes | one question to that person, raised at the close. No task | not counted: reported today as partly met with nothing named |
| Partly met, nothing named | closes, with the limit on the close record | judged after the close; a follow-up only where the judgement names one ([§10](#10-choices-for-the-operator), choice 3) | 97 tasks |
| A report that cannot be read | closes | one follow-up, which says the report was unreadable and lists every criterion as unchecked | not counted |

**Evidence Orbit can read.** Today a step that observes owed evidence on the landed head
records the criterion met, and until then the task is held. In the two weeks that cleared all 7
tasks owed to the merge or the sandbox tests and 50 of the 63 owed to the required checks. It
cleared none of the 13 owed to base CI; [ORB-39797] asks how that proof is made. Under this
design the reading stays and the hold goes. The pass that settles merges reads the required
checks, the sandbox tests and base CI on the merge commit for as long as a criterion is owed
to them. No worker is started, with a worktree and a model, to read a result Orbit can read. A
red result, or none a day after the merge, files the follow-up. A day is a first value.

**A person's act.** A criterion only a person can meet, such as an approval or a write that
needs the operator's right, is no work for a worker. It becomes one question to that person
through the decision channel, at the close. The report needs a word for it: a new value of
`owed_to`. Today such a criterion is reported as partly met with nothing named.

**Partly met, nothing named.** This is the largest kind. 64 of its reasons were read for this
design.

| What the reason says | Of 64 |
|---|---|
| A check the criterion names was not run, or ran narrower: a workspace rule forbids it, the host cannot run it, or a look at the UI was not made | 28 |
| The result differs from the letter of the criterion: something is left, a limit is exceeded, data is missing, prose was not read again | 28 |
| It waits for a person's act or a right the run does not have | 5 |
| It waits for evidence that comes with the delivery, and names none | 3 |

About half name nothing a worker could do, so a follow-up for each is the wrong rule. The task
closes with the limit on its close record. The limit then goes to the acceptance of a shortfall
that exists today (`app/resident/shortfall.rs`), where a resident judges each limit and names a
follow-up task or none. It was used on 25 tasks in the two weeks. Today that judgement holds
the task; here it comes after the close.

**Who judges, and by when.** The resident that holds the right to accept a shortfall in the
task's workspace, within a day of the close. A task whose tags keep its shortfall with the
operator goes to him as one question at the close, and so does every limit in a workspace where
no resident holds the right. A limit that nobody has judged after a day becomes that question
too, so none lies unseen. A day is a first value.

**The follow-up.** One task for each closed task, in the same workspace. It carries the owed
criteria as its acceptance criteria, each with the implementer's reason. It carries a typed
relation to the source task and names the merged pull request. The source task says it in its
own close text, for example "closed, 3 criteria moved to" and the follow-up's number, so the
author of a dependent sees it. A repeated pass files no second one: the follow-up is keyed on
the source task and the merge commit. It lands as `proposed`, like any filed task.

**No chains.** A follow-up never makes a third task. What a follow-up itself leaves unmet or
partly met when it closes becomes one question to the operator that names both tasks.

**What must not make a task.** Three cases, each a scenario for the builder. Each fails when
its rule is left out.

| # | The case | Must give | Without the rule |
|---|---|---|---|
| 5 | A task closes with one criterion partly met that names nothing which could prove the rest | closed, the limit on the close record, no new task, one judgement due within a day | a follow-up for each: 97 tasks in two weeks, about half with nothing a worker could do |
| 6 | A task closes with a criterion owed to base CI, and base CI on the merge commit is green an hour later | closed at the merge; Orbit's own pass records the criterion met; no task and no worker. Red, or nothing after a day: one follow-up | the task is held, or a worker is started to read a result Orbit can read |
| 7 | A follow-up closes and leaves one of its criteria partly met; another criterion names an approval only the operator can give | one question to the operator for each, the first naming both tasks; no third task | a chain of follow-ups, and a task no worker can finish |

**What this ends.** No route refuses a merge or a close because of a criterion. The
unmet-criteria hold and its override go. The reading of owed evidence and the acceptance of a
shortfall stay, and both come after the close.

**Its cost.** The dependents of the closed task become eligible although a criterion is open.
The code they build on is merged either way. The judgement of 97 limits in two weeks is about
seven a day.

## 6. Steps

Shortest first. Each step works without the next.

| # | Step | Removes | Changes |
|---|---|---|---|
| 1 | **A hand-built pull request is named once.** The session that hands the task over links the open pull request and the head it read, before the merge. The link has room for where the reading stands, a comment or a report on the task: named, not verified. The existing settlement of a linked delivery closes the task when that head has merged. The hold rules are decided on the linked diff. | 24 of the 30 listed tasks; four of the nine to ten writes for each hand-built task | Who links: today the operator only. A host setting, off by default, lets identified agent sessions link. The link records who and with what authority. Deciding the hold rules on the linked diff is new code. Until step 3 a match is ended by the operator's own link |
| 2 | **What is not met no longer holds the close** ([§5](#5-what-is-not-met)). Orbit reads owed evidence itself, a person's act becomes a question, an unmet criterion becomes a follow-up, and a limit is judged after the close. | 2 of the 30; the hold on a criterion, recorded on 99 tasks in two weeks | [ORB-37981] as decided for `unmet`; the other kinds by what can end them |
| 3 | **An approval names a head.** A held landing raises one decision request for the pull request and head, also for a hand-built one. The operator's answer is the approval. Orbit then merges and closes; if that head already merged, it closes. The operator's approval after the merge names the merged head and closes on the comparison. | 4 of the 30; the second act on every held task; the approval given in a chat | The approval becomes a record. A decision request for a landing exists today only for a handoff Orbit delivered |
| 4 | **One comparison in every route.** Every route that closes a task with a pull request on record uses the comparisons of [§2](#2-the-facts-and-the-comparison) and the reasons of [§4](#4-when-a-fact-is-missing). | no further class of hand work | removes the parts of [§7](#7-what-can-go). A merged head that is not the approved one leaves the task open, also when the operator repaired and merged it himself: he approves the merged head, one act. A task whose run was told to stop at review closes on his approval, not on the publication ([§10](#10-choices-for-the-operator), choice 4) |

Steps 1 and 2 are the shortest version that removes hand work. Step 1 changes who may link and
decides the hold rules on the linked diff; the rest is the code that runs today, which needs
the merged head to be the linked head itself. So the first comparison is not used before
step 4, and nothing in steps 1 to 3 depends on it. Step 2 is a decision already taken for
`unmet`; for a limit it needs choice 3 of [§10](#10-choices-for-the-operator).

**After step 4, if wanted.**

- Orbit's review gate reviews a linked head, so a hand-built delivery gets the same certificate
  as a run's. Today no command reviews a hand-opened pull request.
- A host with separate forge accounts names the mergers whose merge counts as an approval.
- A second reader the operator names approves a head that was repaired after its reading.
- Post-deploy criteria follow the rule of [§5](#5-what-is-not-met).

**Every step waits for the operator.** Each edits `crates/orbit-core/src/app/task/external_merge/**`,
the one path of the task app under the security review rule. Step 1 also changes who links,
which is the operator's decision whatever the path.

## 7. What can go

Each part goes in the step that replaces it, as its own change.

| Today's part | Where | Goes with | Replaced by |
|---|---|---|---|
| The unmet-criteria hold on a merged task and its override when the operator merged | `external_merge/candidate/landing.rs:439-513`, `external_merge/handoff.rs:137-175` | step 2 | the rule of [§5](#5-what-is-not-met). The reading of owed evidence and the acceptance of a shortfall stay, after the close |
| The refusal of a settlement because a criterion owed to base CI names no proof | `external_merge/base_ci_scope.rs` (125 lines) | step 2 | a criterion that names no proof is read against all of base CI |
| The refusal of `land` and auto-land before a merge because of a criterion | `external_merge/land.rs`, `external_merge/auto_land.rs` | step 2 | nothing: a criterion no longer blocks a merge |
| The merge and the approval as two acts on a held task | `docs/config/11-review.md`, "Release a held task" | step 3 | one answer |
| The match of every candidate against the 100 most recent merges | `external_merge/entry.rs:28` | step 4 | a read of each recorded pull request |
| Reading required checks again after the merge, with the recovery of a skipped close run | `external_merge/interrupted.rs:140-165` | step 4 | nothing in closing, where the forge enforces the required checks for whoever merges: checks gate the merge, and a red base is the CI sweep's subject. Elsewhere the reading stays |
| Three refusal codes and free text | `external_merge/refusal.rs:15-35` | step 4 | the ten codes of [§4](#4-when-a-fact-is-missing) |

The proof of a clean refresh from the base stays. It is the first comparison of
[§2](#2-the-facts-and-the-comparison).

The settlement code is 9,134 lines in 21 files, its tests 11,743 lines in 12 files with 128
scenario rows, and its runbook 478 lines. How many of those lines go was not estimated. The
routes of a follower's handoff were not read for this design ([§11](#11-concerns--honest-limitations)).

## 8. The five tasks

| Task | What it asks | Here |
|---|---|---|
| [ORB-39798] | A governed way to close when the merged head was repaired by hand | An approval of the head that merged ([§3](#3-who-approves)), then the comparison. Step 3 |
| [ORB-37981] | An unmet criterion closes the task and becomes a follow-up | [§5](#5-what-is-not-met), as decided for `unmet`; the other kinds by what can end them. Step 2 |
| [ORB-39797] | Proof of a criterion owed to base CI on the merge commit | The task closes; Orbit reads base CI on the merge commit afterwards, and files a follow-up only when it is red or missing after a day. Step 2 |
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
| A question for a person's act | that person, through the decision channel | one for each criterion owed to a person, and one for what a follow-up leaves |

By the count of [§5](#5-what-is-not-met), in two weeks on one host: 9 follow-ups at the close,
at most 26 more where evidence is red or missing after a day, and those the judgement of a
limit names.

## 10. Choices for the operator

Decided on 2026-12-24: the operator approved the recommended answer to each of the five. Each
step still waits for the operator's yes before it lands.

1. **The rule.** A merge closes a task on the comparison with an approved head, and a criterion
   never holds the close. Recommended. Its price comes with step 4: a pull request the operator
   repairs by hand and then merges closes its task only when he also approves the merged head.
2. **Who links a hand-built pull request.** There are two answers, each with its price.
   - *A session the host names may link.* Price: the approved head of a hand-built delivery is
     then named by an agent session and not by the operator, and Orbit does not check that the
     named pull request is the task's work: the record of who named it is all the owner has.
     The link counts only when it was recorded before the merge, and never in place of a
     required review, a hold or an open decision ([§3](#3-who-approves)). Gain: the hand closes
     end, and every close carries its comparison.
   - *Only the operator links, as today.* Price: each hand-built pull request needs the
     operator once, or its close stays a close by hand with no comparison on record. A landing
     session served with full operator authority can link too, but that authority is far
     wider than linking.

   Recommended: the first, by a host setting that is off by default.
3. **What happens to a criterion that is partly met and names nothing.** 97 tasks in two
   weeks. [ORB-37981] is written for `unmet` only. There are three answers.
   - *A follow-up for each, like `unmet`.* Price: 97 new tasks in two weeks, about half of them
     with nothing a worker could do.
   - *The limit stays on the closed task and is judged after the close*, by the acceptance of a
     shortfall that exists. Price: about seven judgements a day by a resident; no hold and no
     worker. A follow-up is filed only where the judgement names one.
   - *Held for one answer, as today.* Price: 97 holds in two weeks. Step 3 makes each one act
     and not two.

   Recommended: the second.
4. **A run that was told to stop at review.** Its task waits in review for the operator. There
   are two answers, and the choice takes effect with step 4.
   - *The task closes on the operator's approval of a head*: his answer to the landing's
     request (step 3), which also sends the merge, or his landing through Orbit. Price: a
     merge on the forge's own page closes nothing until he also approves the merged head. That
     is one more act there, and none when he answers in Orbit.
   - *The task closes on the published head when the pull request merges, as today.* Price:
     the close has no approval on record, and the forge's login cannot say who merged.

   Recommended: the first.
5. **Removal.** Recommended: each old part goes in the step that replaces it, not in a later
   cleanup.

## 11. Concerns & Honest Limitations

- **Nothing was run.** The settlement of a linked delivery was read, not exercised. It also
  demands proof of the required checks on the merged head. A documentation-only pull request
  has its required checks skipped, not passed. Step 1 has to count a check that the
  repository's own path rule skipped as proved, or every such pull request stays a close by
  hand: 5 of the 30 listed (the landing session's count). How often the proof refuses another
  hand-built pull request is unknown; step 1 has to measure it on its first tasks.
- **The routes of a follower's handoff were not read.** They keep their own checks in steps 1
  to 3. Step 4 needs its own reading of them before it is filed.
- **The count of calls is a floor**, as said in the overview: one command, one host.
- **The comparisons need the objects.** The approved head, the merged head and the merge commit
  must be fetched into the owner's repository. A computed merge that conflicts gives
  `tree_unknown`, not a close.
- **The forge was not tried.** The comparisons were replayed on a toy repository. That a rebase
  landing makes new commits and reports the last of them as the merge commit, and what the
  forge reports when the base is moved forward by a push, are assumptions. Every merge
  counted here was a squash.
- **A head refreshed by a rebase stays open** though its content is the approved one. A
  comparison of trees in place of the chain of merges would admit it. It was tried on the toy
  repository and is not proposed, because no listed task needed it. A head that was refreshed
  from the base and then moved onto the base by a fast-forward stays open too. That costs
  nothing where every landing is a squash.
- **A link by a session is weaker than a review.** [§3](#3-who-approves) says what it proves.
- **A dependent may start on work with an open criterion.** The code it builds on is merged
  either way.
- **The count of [§5](#5-what-is-not-met) is two weeks on one host.** The reading of the 64
  reasons is one reader's, from the first 215 characters of each.
- **24 of the 64 reasons name a check that a workspace rule forbids or the host cannot run.**
  Such a criterion is best refused when the task is written; [ORB-41386] takes that up.

## 12. How the counts were made

- **Calls of `settle-merged`:** rows of the audit log on the owner host with command `task` and
  subcommand `settle-merged`, 2026-12-10 to 2026-12-24, by outcome.
- **The 30 tasks:** the task numbers in the comments on [ORB-39798] up to 2026-12-24 08:01 UTC,
  classed by what each comment says.
- **Reports of criteria:** the newest `unmet_criteria_reported` event of each task on the owner
  host, in all workspaces, dated 2026-12-10 to 2026-12-24. "Still owing" takes off the criteria
  that an `unmet_criteria_met_by_pipeline` event of the same run names.
- **Reasons read:** the 64 reasons of criteria partly met with nothing named, in one workspace,
  from tasks without the security tag.
- **Landing shapes:** nineteen ways a head can land, each built in a toy repository with git
  2.56.1, and both comparisons replayed on it with plain Git commands. The forge's `base.sha`
  was read on six merged pull requests and is not the merge commit's first parent, so the
  first parent is read from Git.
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
- [ORB-41386] — takes up criteria that name a check the workspace's own rules forbid

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
