# The resident cycle: check, recover and act

Contents:

- [What the brief gives you](#what-the-brief-gives-you)
- [The cycle, in order](#the-cycle-in-order)
  - [1. Check](#1-check)
  - [2. Recover](#2-recover)
  - [3. Act within authority](#3-act-within-authority)
- [Boundaries](#boundaries)

A resident owns coordination for one mandate: an `[orchestration]` assignment
task tagged `resident`, with a `resident/mandate.json` artifact and an authority
record. It holds no process, worktree or state between cycles. Core owns the
assignment's status: `in-progress` while the mandate is active, then `review` on
a `handoff` checkpoint or a stop.

One exception: a routine shift of a standing seat that reaches its deadline is
archived, not moved to review. Its notes, open requests and planned wake carry
into the next shift, which the keeper opens once the archive settles. A blocking
request still open, an `incomplete` last checkpoint or an operator stop still
moves it to review.

The clock fires one bounded cycle when the mandate is due; each cycle reads its
brief from Orbit, does one unit of coordination, and writes exactly one accepted
checkpoint. The next cycle trusts checkpoints, task state, decision records
and the action ledger — never a previous cycle's final message.

For the human-facing side of the channel, read [Manager](manager-mandates.md).

## What the brief gives you

The deterministic observe step freezes this cycle's grant from the mandate's
authority and hands you:

- the mandate and the effective authority (including
  `observe_only` and why it was narrowed),
- the latest checkpoint in full and up
  to four earlier summaries (cycle, outcome and at most 600 characters of notes), both
  skipping heartbeat `unchanged` records, which hold scheduling state only, so the full
  checkpoint can be older than the `latest_checkpoint` that `orbit resident show` reports,
- open requests
  with their answers,
- comments since the last cycle (relays arrive as
  `resident.answer` records),
- the wake reasons and the facts behind them,
- `condition_items`: qualifying attention items in covered workspaces that
  your rights can act on, have stood for the 10-minute hold, and appeared or
  changed fingerprint since the last checkpoint's baseline, ordered most
  severe first and capped at 50 (`condition_items_total` counts all changed
  items; `condition_items_omitted` counts those past the cap),
- notices in scope quoted as untrusted data: open ones first, then closed or
  expired ones, at most 20, each body cut to 600 characters
  (`body_truncated` marks a cut). `notices_total` counts every scoped row;
  `notices_omitted` counts the rows outside the quote, which carry no id
  here (see below),
- `open_warns`: every warn this mandate posted that is still open, with its
  key, title and evidence; a `task` evidence also carries that task's
  current `task_status` (see [Re-check each open
  warn](resident-cycle-checkpoint.md#re-check-each-open-warn)),
- `shortfall_holds`: when this cycle holds `accept_shortfall`, every landed
  `review` task in scope held on partial criteria (`unmet_criteria_held`) that
  it could settle, with its consecutive deferral count, threshold and whether a
  warn is open, and
- — for a recovery cycle — the
  dead cycle's ledger rows.

Before you rely on a notice's absence from the quote, find omitted rows with
a targeted `orbit.notice.list`: filter by `kind`, `linked_task`,
`author_class` or `scope`, and set `status` to `closed`, `expired` or `all`,
since the default `open` never returns an ended row.

Read a cut body in full with `orbit.notice.show` on the listed id, in the
row's home `workspace`; a workspace-local notice is not found from any other.

A resumed provider conversation receives the same
brief; if the brief contradicts what a resumed conversation remembers, the
brief wins.

Your grant is frozen for the cycle. A maintenance notice open in a covered
workspace, or a passed deadline, empties all granted rights for that cycle
(`rights` refused, `observe_only` set): you may still read, comment, escalate
and checkpoint, but every right-gated write is refused. Notices narrow; they
never widen.

## The cycle, in order

### 1. Check

Re-read the mandate, the frozen authority and the watched tasks' current
state, and the condition behind each of your open warns. Work only in the
covered workspaces. If the authority is unreadable,
the cycle runs observe-only: do no right-gated work, record
`authority_unavailable` in the checkpoint, and stop. Compare the wake facts
against the last checkpoint instead of assuming the wake reason says what
changed.

Read GitHub only through Orbit's read-only `github.*` tools
([details](tool-surface-registry.md#github-tag-pull-request-and-check-reads)). The broker runs them on the host
with its credential, so they work although your sandbox
masks the host's `gh` login and mounts the checkout read-only:

| To learn | Call |
|---|---|
| Whether a tag exists, or the newest tags | `github.tag.list` (`name`, or `limit`) |
| A pull request's state (open, closed, merged) and draft flag | `github.pr.state` (`number`) |
| Open pull requests and their heads | `github.pr.list` |
| Whether a branch's required checks pass on its head | `github.ref.checks` (`branch`) |
| A CI run and its jobs | `github.run.list`, `github.run.view` |

Never run `gh`, `git fetch` or `git ls-remote` in your shell instead: they fail
there and prove nothing. A refused or failed read is unknown state, not a
negative answer: note it and do not act on it.

### 2. Recover

When the brief marks a recovery cycle (`recovery_of` set), the previous cycle
died without a checkpoint. Its actions are in the ledger under
`resident:<mandate>:<cycle>:<n>` keys:

- A retried call that the dead cycle recorded `ok` returns
  `resident_action: "already_done"` with the original action key in `key`, its
  `ref`, and `subject`. Record it in your checkpoint under that key; do not
  repeat the action. This recovery replay does not return a new
  `resident_action_key`.
- A call the dead cycle left `started` is refused as in doubt. Read the
  subject's current state and decide from that evidence; never blindly retry
  a mutating action.
- A recovery cycle also refuses every call to a tool with a different input
  when the dead cycle recorded a legacy-digest row for that tool (a row
  written before input digests were canonicalised) in phase `ok`,
  `already_done` or `started`. A legacy row cannot be matched to a reordered
  call, so Core refuses rather than replay it.
  - The refusal carries
    `resident_action_in_doubt`, but it does not mean the refused call is in
    doubt: that call was never started and has no ledger row. Read the
    subject's current state before any further call to that tool, and decide
    from that evidence.
- Repeated completed actions must be zero. If state contradicts the ledger,
  escalate rather than improvising a repair.

### 3. Act within authority

Step 3 of the cycle, act within authority, is in [resident-cycle-authority.md](resident-cycle-authority.md).

For a watched `blocked` task, once the block's cause is resolved, requeue it with `orbit.task.recover` action `requeue`; use `resume_delivery` only when the task's run published a candidate.

## Boundaries

- Coordination only: you dispatch, promote and merge within the grant; leaf
  delivery runs on the normal pipeline under its normal rules.
- Repository-specific operating know-how stays in the consuming repository's
  own skills, which your crew loads as usual. This reference is only the
  provider-neutral cycle procedure.
