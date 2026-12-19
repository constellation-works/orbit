# Auto-tasks: delivery consumers

## Delivery consumers: stalls, automatic replay, and reset

A `deliveries_landed` definition (the shipped `delivery-code-review`) is not on
a clock: it watches a branch, records which landings it examined, and mints an
examination task when the debt is due. That recorded position ("observed
commit X") is what a rewritten history breaks.

With an `origin` remote the consumer observes `origin/<branch>`, not the local
branch. Each pass fetches that one ref, leaving worktree, index and local
branch untouched, so a remote merge is seen even if the checkout was not
fast-forwarded. A failed fetch defers as `source_fetch_failed` (retried) and
never falls back to the local ref.

`orbit doctor`'s `review` row names the observed commit and remote-tracking
head, and is not ok while the cursor trails that head past the batch's
`max_wait_minutes`. With no remote it watches `refs/heads/<branch>`. Doctor
compares the remote-tracking ref already in the checkout; it does not fetch.

### A rewritten history is proved, or it stalls

When the observed commit is unreachable from the configured branch head, the
evaluator runs a replay proof: every observed commit must map onto a commit on
the new head with the same `.orbit` tree and parent-relative patch.

- **Proof succeeds** (a content-preserving rebase or amend): the consumer
  reconciles in that tick under an audit record attributed to
  `system:automation`, keeping every obligation. One friction makes the rewrite
  visible; the next tick observes normally. Nothing to do.
- **Proof fails** (a commit dropped, squashed away, or its debt no longer
  identifiable): the consumer **stalls**. Evaluation suspends and one friction
  lists the unmapped obligations. While it stays stalled, every pass returns
  the `stalled: history_diverged` diagnostic, but a default `orbit clock tick`
  does not print it: the default output filters out the consumer's `delivery`
  row. `orbit clock tick --json`, `--verbose` or `--dry-run` does show the
  reason.

A normal (non-dry-run) tick can still clear this stall by itself. When the
observed commit is again an ancestor of the branch head — the rewrite was
undone, or the branch grew back over the orphaned revision — the tick clears
the stall marker, writes no recovery audit record (the retained debt is
unchanged), and that same pass goes on to observe normally.

A dry-run tick reports the stall but never clears it. While the observed
commit remains unreachable from the head, no tick clears it: manual recovery
(below) is needed — `recover --replay-history` when the proof can verify the
rewrite, otherwise `reset`.

Frictions are deduped per rewrite, so repeated ticks and the sibling consumer
on the same branch share one record.

Find stalled consumers with `orbit doctor` (the `automation-consumers` row) or
`orbit auto-task recover <name>`, whose stall reason names the cause. A
`history_diverged` stall is logged at `warn` immediately (`orbit log tail
--level warn`), while a stall for any other reason is logged at `warn` only
after it has persisted past 60 minutes.

### Clearing a stall

Two commands clear it manually; both write an audit record:

```bash
# Retain every obligation: reconcile a rewrite the proof can verify.
orbit auto-task recover delivery-code-review --replay-history          # preview
orbit auto-task recover delivery-code-review --replay-history --reason "<why>"

# Forget the debt: re-baseline at the current branch head.
orbit auto-task reset delivery-code-review                            # preview
orbit auto-task reset delivery-code-review --reason "<why>"
```

Prefer `recover`. Use `reset` only when no recovery can repair the consumer:
the rewrite destroyed the debt's identity, or the state predates the recorded
trigger and `recover` refuses it as `coverage_unverifiable`.

### What `reset` does

`reset` is the only operation that discards coverage debt, so it previews until
given `--reason`. The preview prints the consumer key, its generation,
everything to be forgotten (pending deliveries and commits, unresolved
evidence, waived and excluded landings, accepted receipts), any executing
action, and the re-baseline head. Read it before authorizing.

An apply writes one `reset` recovery record (who, when, why, previous
epoch/generation, forgotten inventory, new baseline), drops the consumer state,
and deletes the forgotten batches' `refs/orbit/automation/<digest>/*` pins. The
next tick reports `baselined` at the branch head. Landings before that baseline
are never examined; the record is their only trace.

It refuses while an action is executing unless `--force` (the admitted task is
abandoned, not cancelled), and refuses a state-member consumer. Never hand-edit
the `automation_consumers` row: that leaves no audit record.

Automation frictions are tagged `automation`, plus `history-diverged` for a
rewritten history. Both ship in the default vocabulary. A missing
`tags.yaml` under `.orbit/frictions/` is seeded with the defaults. When a valid file
already exists, loads leave it untouched and add any missing defaults to the
in-memory taxonomy; the existing YAML does not show those defaults until an
operator saves them.
