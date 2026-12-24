---
type: design
summary: "Spec: Check the Merged Result Before Landing"
tags: ["vcs-domain", "landing"]
last_validated: 2026-12-24
created_date: 2026-12-24
---

# Spec: Check the Merged Result Before Landing

**Status: draft, nothing built.** Hosted checks run on a pull request's own branch. Two
pull requests that are green alone can break the base branch together. This spec has Orbit
build the combination just before it merges, and gives a person who merges by hand the
same check.

## What was seen

On `agent-main` between 2026-12-23T00:34Z and 2026-12-24T07:16Z:

| Fact | Count |
| --- | --- |
| Landings | 300, about one every six minutes |
| Duration of a full CI run | 13 minutes at the median, 18 at p90 |
| Base runs replaced by a newer push before they finished | 163 of 300 |
| Landings merged by hand | about 60, one in five |

The base broke twice in one evening. #16106 and #16102 each compiled alone and not
together, and their repair #16144 and #16145 then added the same field twice. The first
break came from two hand merges, the second from a hand merge followed by one of Orbit's.
A check that only Orbit's landing makes would have missed the first.

## The check

One operation, **merged-result check**, with one implementation and two callers. Its input
is a pull request, the exact head `H` and the base tip `T`.

1. **Need.** If `H` already contains `T`, the hosted checks ran on the result. If every
   path that changed on the base since the merge base matches
   `workflow.unlocked_context_paths`, the combination changes nothing that builds. Both
   answer `not_needed` and name the reason.
2. **Tree.** `git merge-tree --write-tree T H` gives the tree a merge would land. A
   conflict is the existing landing conflict.
3. **Build.** The tree is checked out in a worktree of its own and
   `workflow.merged_result_commands` run there, in order. The first failure ends it.
4. **Receipt.** `T`, `H`, the tree, the command list, the sandbox, start, end and outcome
   are stored with the log. A later request for the same tree and command list reuses a
   passing receipt.

| Outcome | Meaning | What follows |
| --- | --- | --- |
| `passed`, `not_needed` | The combination builds | The merge may go on, for this `T` only |
| `failed` | The combination does not build and `T` alone does | No merge |
| `base_red` | `T` alone does not build either | The existing red-base hold; the pull request is not blamed |
| `not_run` | No sandbox, no space, time over, host busy | No merge, and no statement about the change |

An empty command list keeps today's behavior. Orbit ships no default, as with
`workflow.post_sync_check_commands`: that check covers a branch Orbit has rebased, and this
one covers the base that moved afterwards.

### The commands run confined

Build scripts and procedural macros of the merged code run during a compile. They get
nothing a worker's build does not get:

- They run in Orbit's offline build sandbox on both platforms. The child reads the
  checked-out tree, the toolchain and the dependency cache. It writes only the check's
  build folder.
- It has no network, no credentials and a constructed environment. The cache is filled
  before, by a separate fetch that runs no code of the tree. A dependency that is missing
  ends the check as `not_run`.
- **There is no fallback.** A host that cannot apply the sandbox answers `not_run`. The
  check never runs with the rights of the owner or of the person who asked.

The commands come from the configuration of the owner, never from the tree under check.

## Orbit's own landing

Owner landing, native completion and the batch merge all reread the base just before they
record a merge intent. The check belongs there, behind that one read, so no route can
forget it.

- The receipt is valid for one `T`. If the last read shows another tip, the check runs
  again, at most three times in one attempt. Then the attempt waits.
- After the merge, the landed tree is compared with the checked one. A difference is
  recorded and raised as attention; it means something else landed in between.
- `failed` stops as a repairable refusal. The existing repair brings the base into the
  branch, where the hosted checks show the same error and the repair agent can work on it.

### Waiting is visible and ends

Checks of one repository run one after another, the oldest handoff first, inside the
host's build budget. While a landing waits or builds, it carries the typed waiting gate
`merged_result_pending` with its reason (`queued`, `building`, `host_busy`,
`sandbox_unavailable`), its place in the queue and the time it began. The task, the
dashboard and `orbit attention` show it as waiting.

After `workflow.merged_result_wait_limit` (default two hours) the item changes to one that
waits for the operator and says what stood in the way. It offers to wait on or to stop the
landing. It does not offer to merge unchecked.

## A merge by hand

```sh
orbit landing check <pull-request>...
orbit landing merge <pull-request> --head <sha>
```

`check` writes nothing to the forge. It prints the outcome, the head, the tip and the tree.
With several numbers it builds them together, in the order given.

`merge` takes one exact head. It confirms that the head is unchanged and the required
checks are green, runs the check on the tip of that moment, sends one merge pinned to that
head and compares the landed tree. If the tip moves meanwhile it starts over, with the same
limit of three.

**Neither verb grants a right to merge.** A pull request that belongs to an Orbit delivery
goes through the same authorization as `orbit.workflow.land`; holds stay holds. For any
other, the caller's own forge credential decides, as it does for `gh pr merge`. A forge
bypass is never used. An agent that may not merge today cannot merge with this verb.

Until these verbs exist, whoever merges by hand compiles the merge on the current tip
first and compares the landed tree afterwards.

## Cost

A warm `cargo check --workspace --all-targets` of this repository takes one to three
minutes on a free machine. That is the experience of about a dozen hand merges, not a
measurement; slice 1 measures it on the owner host. At 230 landings a day it adds up to
between four and twelve hours of building. Three things keep that bearable: one build
folder per repository that stays warm, the shared build budget, and no build when only
documents moved.

If landings wait longer than they do today at the median, the next step is one check for
several waiting landings together, not a second build at the same time.

## What it does not catch

Two changes that compile together and fail a test together. None was seen in the measured
window. The base's own CI still finds one afterwards.

## Alternatives

- **Require branches to be up to date.** Each landing outdates every other branch, and
  each then needs 13 to 18 minutes. That allows 80 to 110 landings a day.
- **The forge's merge queue.** It tests the real combination with the full suite. It also
  refuses the direct merge Orbit sends, so landing would become "enqueue, wait, learn that
  it was thrown out" in the most sensitive code there is. Every landing would wait for one
  more full run. It stays the next step if test failures between changes begin to appear.
- **The same commands with the owner's rights.** Simpler, and wrong: the merged code would
  run beside the owner's credentials.

## Slices

| Slice | What lands | Changes how something is merged |
| --- | --- | --- |
| 1 | The check, its sandbox, receipt and `orbit landing check`; the measurement | No |
| 2 | `orbit landing merge` | Yes, for a merge by hand |
| 3 | The check in owner landing and native completion, the waiting gate, the limit | Yes, when commands are configured |
| 4 | The batch merge and the check for several landings together | Yes, when commands are configured |

Slices 2 to 4 change how code is merged and slice 1 runs merged code. Each needs a
security review and the operator's approval before it lands.

### Proof each slice needs

- The two breaks of that evening, rebuilt as fixtures: each half passes alone, the
  combination is `failed`, and no merge is sent.
- A build script in the merged tree tries to read a credential, to reach the network and
  to write outside the build folder. All three fail.
- Without a sandbox the outcome is `not_run`, and nothing of the tree has run.
- The tip moves during the build: no merge on the old receipt, and a fourth move waits.
- A red base blames no pull request.
- With no commands configured, every landing route sends the same requests as before.
