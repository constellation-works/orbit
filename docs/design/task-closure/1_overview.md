---
title: Task Closure — Overview
id: DS-88
owner: claude
created_date: 2026-12-23
updated_date: 2026-12-23
last_validated: 2026-12-23
status: Draft
stage: designing
next: "The operator decides the rule and its first two steps; nothing is filed before that."
feature: task-closure
doc_role: overview
type: design
summary: "A task closes when its pull request has merged and the landed tree is the approved head merged onto the base; an approval names a head, a doubt leaves the task open with one typed reason, and what a criterion still owes becomes a follow-up task"
tags: [task-closure, delivery, review-gate]
paths: ["crates/orbit-core/src/app/task/external_merge/**"]
related_features: [review-gate, activity-job, human-decision-channel, distributed-drain, operator-act]
related_artifacts: [ORB-39798, ORB-40319, ORB-40919, ORB-39797, ORB-37981]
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
- 29 tasks from two days are listed on [ORB-39798]: closed by hand, or left open because
  nothing could close them. 23 of them were built by hand.
- A close by hand records no comparison of what was approved and what landed, so nobody can
  read later that it was right. The proof is a sentence somebody typed on the task.
- A held task needs two acts, the merge and the approval. The approval names no head. In the two
  recorded cases it was given in a chat, and Orbit has no trace of it.

**The rule.** Closing answers two questions and keeps them apart.

1. *Is what landed what was approved?* Orbit compares the tree of the merge commit with the tree
   Git computes when it merges the approved head onto the commit it landed on. Equal: the task
   closes. A doubt leaves it open, with one typed reason.
2. *Is everything the task asked for met?* This never decides the close. What a criterion still
   owes becomes one follow-up task, as the operator decided on 17 December ([ORB-37981]).

**The steps.**

1. A pull request built by hand is named once, at handoff, with its head. Its merge then closes
   the task. Today only the operator names it.
2. What is not met becomes a follow-up task.
3. An approval names a head. A held landing is answered once, in Orbit, and the merge of that
   head closes the task. Approving a head that already merged closes it too.
4. Every route that closes from a merge uses the same comparison and the same reasons. The parts
   this replaces are removed.

Steps 1 and 2 are the shortest version. They cover 25 of the 29 listed tasks. Step 3 covers
the other four.

**One recommendation.** Approve the rule and steps 1 and 2. Step 1 needs one decision that is
the operator's alone: whether a session may name a hand-built pull request, or only he. Every
step edits a path under the security rule, so each waits for the operator's yes and an
independent reader.

## 1. Motivation

**The command that settles a merge seldom closes a task.** From 2026-12-10 to 2026-12-24
`orbit task settle-merged` was called 89 times on the owner host, in all workspaces, and closed
a task 7 times. The count holds only what somebody tried by hand, on one host.

**Then a person closes, or nobody can.** The 29 task numbers on [ORB-39798] are from 23 and
24 December.

| Kind | Tasks | What happened |
|---|---|---|
| Built by hand | 23 | Orbit knew no pull request for the task, so the session that landed it closed the task by hand |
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
runbook of 478 lines. The comparison this design is built on already exists as one helper, used
in a single proof. The design asks for one comparison in every route.

## 2. Core Concepts

- **Delivery.** The pull request that carries a task's work, on record with the task. A run
  records the one it publishes. A pull request built by hand is recorded by a link.
- **Approved head.** The commit somebody with the right to approve has approved for this task.
  It is a record: task, repository, base branch, head, who approved, and with what authority.
- **Landed tree.** The tree of the commit the forge reports as the merge.
- **The comparison.** The landed tree equals the tree Git computes when it merges the approved
  head onto the merge commit's first parent. It says what landed. It is never the authority.
- **Doubt.** A fact is missing or differs. The task stays open and one typed reason says why.
- **Follow-up.** One task that carries what the closed task's criteria still owe.

## 3. At a Glance

| Concern | Where | Task |
|---|---|---|
| The two questions | [design §1](2_design.md#1-two-questions-kept-apart) | |
| The facts compared, and how | [design §2](2_design.md#2-the-facts-and-the-comparison) | [ORB-39798] |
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
