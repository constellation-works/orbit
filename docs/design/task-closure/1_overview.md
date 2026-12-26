---
title: Task Closure — Overview
id: DS-88
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-24
last_validated: 2026-12-24
status: Accepted
stage: designing
next: "ORB-41497 builds step 1; ORB-37981 and ORB-41498 build step 2."
feature: task-closure
doc_role: overview
type: design
summary: "A task closes when its pull request has merged and what landed is the approved head, refreshed from the base at most; an approval names a head, a doubt leaves the task open with one typed reason, and what a criterion still owes is settled after the close"
tags: [task-closure, delivery, review-gate]
paths: ["crates/orbit-core/src/app/task/external_merge/**"]
related_features: [review-gate, activity-job, human-decision-channel, distributed-drain, operator-act]
related_artifacts: [ORB-39798, ORB-40319, ORB-40919, ORB-39797, ORB-37981, ORB-41497, ORB-41498]
---

# Task Closure — Overview

A task closes when its pull request has merged and what landed is what was approved. Orbit makes
that comparison itself, from one approval that names a head and one merge. This design joins five
open tasks about work that stayed open after its merge. Nothing in it is built.

## In one screen

**What is wrong today.** A merged pull request often does not close its task, and a person
closes it by hand.

- From 10 to 24 December `orbit task settle-merged` was called 89 times and closed a task 7
  times.
- 30 tasks from two days are listed on [ORB-39798]: closed by hand, or left open because
  nothing could close them. 24 of them were built by hand.
- A close by hand records no comparison of what was approved and what landed, so nobody can
  read later that it was right. The proof is a sentence somebody typed on the task.
- A held task needs two acts, the merge and the approval. The approval names no head. In the two
  recorded cases it was given in a chat, and Orbit has no trace of it.

**The rule.** Closing answers two questions and keeps them apart.

1. *Is what landed what was approved?* Orbit checks two things with Git: the head that merged
   is the approved head, refreshed from the base at most, and the landing added nothing to it.
   Both hold: the task closes. A doubt leaves it open, with one typed reason.
2. *Is everything the task asked for met?* This never decides the close. Evidence Orbit can
   read, it reads itself afterwards. A person's act becomes a question to that person. An unmet
   criterion becomes one follow-up task, as the operator decided on 17 December ([ORB-37981]).

**The steps.**

1. A pull request built by hand is named once, at handoff and before the merge, with the head
   that was read. Its merge then closes the task. Today only the operator names it.
2. What is not met no longer holds the close. A follow-up for everything still owed would be
   130 new tasks in two weeks. By kind it is 9, and at most 26 more when evidence is red or
   missing.
3. An approval names a head. A held landing is answered once, in Orbit, and the merge of that
   head closes the task. After the merge only the operator's own approval names the merged head.
4. Every route that closes from a merge uses the same comparisons and the same reasons. The
   parts this replaces are removed. A task whose run was told to stop at review then closes on
   the operator's approval and not on the run's own publication, if he chooses so.

Steps 1 and 2 are the shortest version. They cover 26 of the 30 listed tasks. Step 3 covers
the other four.

**Decided on 2026-12-24.** The operator approved the design with the recommended answer to each
[choice](2_design.md#10-choices-for-the-operator); steps 1 and 2 come first. The recommendation read:

**One recommendation.** Approve the rule and steps 1 and 2. Step 1 needs one decision that is
the operator's alone: whether a session may name a hand-built pull request, or only he. Step 2
needs one more: what happens to a criterion that is partly met and names nothing that could
prove the rest (97 tasks in two weeks). Recommended is a judgement after the close, not a task
for each. Every step edits a path under the security rule, so each waits for the operator's yes
and an independent reader.

## 1. Motivation

**The command that settles a merge seldom closes a task.** From 2026-12-10 to 2026-12-24
`orbit task settle-merged` was called 89 times on the owner host, in all workspaces, and closed
a task 7 times. The count holds only what somebody tried by hand, on one host.

**Then a person closes, or nobody can.** The 30 task numbers on [ORB-39798] are from 23 and
24 December.

| Kind | Tasks | What happened |
|---|---|---|
| Built by hand | 24 | Orbit knew no pull request for the task, so the session that landed it closed the task by hand |
| Repaired by hand after the reviewed head | 3 | The merged head carried a commit no record covers; one of the three is still open |
| Approved, and still held | 3 | A completion hold or a partly met criterion kept the task open after the approval |

**A close by hand leaves no proof.** It records no comparison of what was approved and what
landed. The landing session does the comparison itself and writes the result as prose: the exact
head, the merge commit, and that the landed tree equals the computed merge. Its account of one
hand-built task is nine to ten Orbit writes, four of which repeat what Orbit could read from the
pull request.

**A hold has no answer on record for a hand-built pull request.** Hold rules are decided on a
delivery Orbit made. A pull request built by hand has none, so the owner answers the same
question elsewhere, and the answer names no head.

**The machinery is large.** About eighteen routes reach `done`. The settlement code under
`app/task/external_merge/` is 21 files and 9,134 lines, with 11,743 lines of tests and a
runbook of 478 lines. The two comparisons this design is built on exist already, used for one
kind of delivery. The design asks for them in every route.

## 2. Core Concepts

- **Delivery.** The pull request that carries a task's work, on record with the task. A run
  records the one it publishes. A pull request built by hand is recorded by a link.
- **Approved head.** The commit somebody with the right to approve has approved for this task.
  It is a record: task, repository, base branch, head, who approved, and with what authority.
- **Merged head.** The head of the pull request when it merged, as the forge reports it.
- **Landed tree.** The tree of the commit the forge reports as the merge.
- **The comparisons.** The merged head is the approved head or reaches it by clean merges of
  the base. The landed tree equals the tree Git computes when it merges the merged head onto
  the merge commit's first parent. They say what landed. They are never the authority.
- **Doubt.** A fact is missing or differs. The task stays open and one typed reason says why.
- **Follow-up.** One task that carries the criteria a closed task left unmet. It never makes
  a third task.

## 3. At a Glance

| Concern | Where | Task |
|---|---|---|
| The two questions | [design §1](2_design.md#1-two-questions-kept-apart) | |
| The facts compared, and how | [design §2](2_design.md#2-the-facts-and-the-comparison) | [ORB-39798] |
| The cases that must stay open, and those that must not make a task | [design §4](2_design.md#4-when-a-fact-is-missing), [design §5](2_design.md#5-what-is-not-met) | |
| Who approves which delivery | [design §3](2_design.md#3-who-approves) | [ORB-39798] |
| What happens when a fact is missing | [design §4](2_design.md#4-when-a-fact-is-missing) | [ORB-40319], [ORB-40919] |
| What is not met | [design §5](2_design.md#5-what-is-not-met) | [ORB-37981], [ORB-39797] |
| The steps, shortest first | [design §6](2_design.md#6-steps) | |
| What of today's parts can go | [design §7](2_design.md#7-what-can-go) | |
| The operator's choices | [design §10](2_design.md#10-choices-for-the-operator) | |

## Task References

- [ORB-39798] — asks for a governed way to close a task whose merged head was repaired by hand; holds the list of hand closes
- [ORB-37981] — records the operator's decision that an unmet criterion becomes a follow-up task
- [ORB-39797] — asks how a criterion owed to base CI is proved after the merge
- [ORB-40319] — reports a refusal that was not recorded for hours
- [ORB-40919] — reports that a head mismatch is recorded as an unexpected failure

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
