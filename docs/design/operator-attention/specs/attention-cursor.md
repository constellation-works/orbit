---
type: design
summary: "Spec: attention fingerprints and the stateless --since cursor: format, delta semantics, validity, expiry and the caller polling protocol"
last_validated: 2026-11-27
title: Spec — Attention fingerprint and cursor
owner: claude
status: Draft
feature: operator-attention
tags: [operator-attention, spec]
related_features: [operator-attention]
related_artifacts: [ORB-21164, ORB-21165, ORB-25277]
created_date: 2026-11-01
---

# Spec: Attention fingerprint and cursor

Each item carries a **fingerprint** that changes only when the item materially changes. The
response carries a **cursor**: an opaque, self-contained token recording which `(item,
fingerprint)` pairs the caller has already been shown. Passing it back as `--since` returns
only items that are new or changed. The cursor is stateless: Orbit stores nothing, any process
can mint or read one, and a cursor that cannot be used degrades to the full list with a flag.

## Why This Exists

A caller making repeated explicit reads needs "what is new since the prior read". The system must not grow an
inbox, acknowledgement table or per-session store to answer it
([4_decisions.md](../4_decisions.md#the-delta-cursor-is-stateless-and-carries-what-the-caller-has-seen)).

## Fingerprint

`fingerprint = "fp_" + first 16 hex of SHA-256(canonical JSON of material)`, where `material`
is `{id, severity, state}` and `state` is the kind's discriminator below. Canonical JSON means
sorted keys and no insignificant whitespace.

| Kind | `state` (changes ⇒ the item is "changed") |
|---|---|
| `pilot_warning` | operation id of the latest pilot receipt, sorted finding kinds and texts, and whether the task is operator-held (`held`: auto-approval opt-out tag or a `hold` record) |
| `pilot_hold` | hold classification, the hold's history operation id, the folded decision request id |
| `blocked` | `blocked_at`, `basis`, the escalation comment's time, the folded decision request id |
| `decision_open` | request id (a re-raised request is a new item) |
| `act_open` | request id, as `request_id` and `decision_id`, plus `act` when the request carries one |
| `act_failed` | request id, as `request_id` and `decision_id`, plus `act` when the request carries one |
| `review_waiting` | `waiting_on` and the settling review's id, or for a hold the run id, the delivery code or completion rule, and the matched value |
| `review_delivery_stalled` | PR number, current head, blocker and reason, whether the base is green, and optional `run_id` and `run_state` |
| `merge_settlement_refused` | refusal code, PR number, merged head SHA and refusal reason, and optional `operator_act` (present on a `settlement_refused` item with an operator step standing against it) |
| `run_failed` | run id and state |
| `run_stuck` | run id, whether the cause is a dead owner, memory pressure or the wall-clock bound, owner liveness, and the current step id, status and source |
| `claim_stale` | claim id, phase, the set of diagnostics that hold and whether the bound run is known to be alive |
| `delivery_stale_base` | the detail object: base, ahead/behind counts, owner and origin commit ids, owner-only commits, and tracked changes |
| `ci_red` | per workflow: `workflow`, failing run's `run_id`, `conclusion`, and optional `os_stranded_repair` task id |
| `friction_untriaged` | friction id |
| `host_unhealthy` | the sorted failing check ids and reachability state |
| `notice_open` | `revision`, effective `status`, and `severity` |
| `resident_stalled` | stalled mandate: `stall`, `last_checkpoint_at`, `cycle_routine_disabled`, and `cycle_routine_name`; unfilled seat (`detail.kind` `seat_unfilled`): `seat` and `stall` |
| `routine_tripped` | `tripped_at` and `trips` |
| `drain_paused` | the pause's `since` |
| `drain_breaker_open` | the newest failure's `since` |
| `held_ready` | `hold_recorded`, `set_at`, and `hold_digest` (digest of `[reason, until]`) |
| `provider_limit_wait` | `crew`, `resets_at`, and `host` |
| `final_recovery_wait` | `after`, `reason`, and `expires_at` |
| `parked_lock` | holder `status`, `parked_as`, and `blocked` task ids |

The fingerprint never covers `since`, `age_seconds`, `generated_at`, the `expires_at`
countdown, the wording or truncation of `reason`, or list position. Two consequences follow:

- Time passing changes nothing, **except** that `severity` is part of the material, so an item
  that ages from `medium` to `high`, or whose decision request enters its final 6 hours,
  re-surfaces once. That re-surfacing is deliberate: the item got worse.
- Re-wording a source message in a later Orbit release does not re-inject every item.

`id` is part of `material`, so equal states on different items never collide.

## Cursor format

```
atc1.<base64url, unpadded>
```

The decoded bytes are: one version byte (`0x01`), `issued_at` as a big-endian `u64` of Unix
seconds, a big-endian `u16` count `n`, then `n` entries of 8 bytes each. Each entry is the
first 8 bytes of `SHA-256(id || 0x00 || fingerprint)` for one item the caller has seen.
`n` is at most 1000, so a cursor is at most about 10.7 KB of text, within argv and
environment limits.

The cursor is not signed and not secret. It contains only hashes, and tampering can only change
what the *caller itself* is shown; it grants nothing and reads nothing. The prefix `atc1`
names the format version; a future change mints `atc2`.

## Delta semantics

Given a cursor with seen-set `S` and the call's filtered, ordered matching items `M`:

1. `returned = [item ∈ M where hash(item.id, item.fingerprint) ∉ S]`, then `--limit` applies.
2. `counts.unchanged = |M| − |returned before limit|`. Delta mode says "No new or changed
   items (N unchanged)" rather than "Nothing needs attention", so quiet and clear stay
   distinguishable.
3. The **next cursor's** set is `{hash(item) : item ∈ M and (hash(item) ∈ S or item was
   returned)}`. Unchanged items stay; items that resolved drop out; items cut by `--limit` stay
   unseen, so the next call returns them. An item that resolves and later returns with the same
   fingerprint is new again.
4. When `degraded` or `acknowledged` is non-empty, the next cursor also carries forward every hash of the cursor
   supplied, so a flapping host or a skipped source does not make its items re-surface as new
   each time it recovers. Carried hashes age out with the cursor's TTL or when a clean pass
   follows.
5. If the set would exceed 1000 entries, the lowest-severity, newest items are left out of the
   cursor and re-surface; `cursor.truncated: true` says so.
6. Resolved items are not reported. The cursor holds hashes, which cannot be turned back into
   ids. A consumer that wants "this was resolved" compares two full lists itself
   ([3_vision.md §1](../3_vision.md#1-open-questions)).

Filters apply before the cursor. A cursor minted under one filter set and used under another
is valid: items outside the first filter simply were not seen and appear as new, which is
correct for a caller that has not been shown them.

## Validity and expiry

- A cursor is valid for 24 hours after `issued_at`. Every
  response mints a fresh cursor with a fresh `issued_at`, so a caller that reads at least daily
  never expires; expiry measures the *gap* between calls.
- Validity is judged by the process that serves the call, against its own clock. An
  `issued_at` more than 5 minutes in the future is `invalid`.
- An unusable cursor is **never an error**. The call returns the full filtered list with
  `cursor.status` set, and mints a fresh cursor:

| `cursor.status` | Cause | Result |
|---|---|---|
| `none` | no `--since` supplied | full list |
| `accepted` | decoded and within TTL | delta list |
| `expired` | past 24 hours | full list, flagged |
| `invalid` | not `atc` prefixed, bad base64, wrong length, future `issued_at` | full list, flagged |
| `unsupported` | a version this build does not read | full list, flagged |

  Falling back to the full list is the safe direction: a consumer may see an item twice but
  never misses one. A full-list response with a non-`none`, non-`accepted` status is what a
  caller shows with a "list restarted" note.

## Caller polling protocol

The owner dropped the session hook. [ORB-21165] is archived and is not a dependency or deliverable. A caller may explicitly poll:

1. Call `orbit attention <scope + filters> --json` and retain `cursor.next`.
2. Pass that token as `--since` on a later explicit read. Replace it with the new `cursor.next`.
3. On `expired`, `invalid` or `unsupported`, treat the response as a restarted full list.
4. If the command fails, keep the old cursor. Always show `degraded`; empty with unread sources is not all-clear.

No polling schedule, session hook, notification or live configuration change is installed by this contract.

### Waiting from a shell without a model turn

A session spends a turn per poll. To spend none ([ORB-25277]), mint a wait grant on a read and block in the shell
([decision](../4_decisions.md#a-shell-waits-on-attention-only-through-a-grant-its-own-session-mints)):

1. In the session, call `orbit.attention` with `wait_grant: true` (and the scope and filters of
   the watch). Keep `cursor.next` and `wait_grant.token`.
2. In the shell, export the token as `ORBIT_ATTENTION_WAIT_TOKEN` and run
   `orbit attention wait --since <cursor.next> --workspace <ws> --timeout 30m`.
3. The wait polls the same derivation and prints the envelope, the next cursor and a `wait` record
   when the delta is non-empty (exit `0`), the `degraded` set differs from its first read (exit
   `4`), or the timeout passes with no change (exit `3`). No additional poll starts once the wait
   deadline passes, but a read started before it can finish afterward and return a delta (exit `0`),
   a changed `degraded` set (exit `4`), or an error (exit `5`). Its ordinary workspace read timeout
   is independent of the remaining wait budget. If the final read fails, it prints no envelope and
   the `wait` record carries the error. Exit `5` covers
   both every read failing and only the last one failing after earlier reads succeeded, so it is
   not proof that every poll failed. A timeout still lists `degraded`; it is not all-clear while any
   entry remains.
   An entry is identified by its scope, kind, code and optional stable `subject` identity (not its
   free-text diagnostic `message`). Per-workflow `ci_red` missing-history entries set `subject` to
   the stable workflow key, so a change in which workflows are degraded ends the wait with exit
   `4` while repeated workspace-level provider failures with changing diagnostic text keep polling.

A shell with no grant, an expired grant or a scope outside the grant is refused with
`capability_denied`. A workspace outside the grant is refused whether it is named in `filters.workspace`
or only in a workspace-scoped `degraded` entry. A workspace is reported only in `degraded` when it
timed out before any selected source answered; when a selected source had answered, the timed-out
workspace is also named in `filters.workspace`, beside its `source_timeout` entries for the unanswered kinds.

## Cost

A call recomputes selected task sources from one metadata index pass, hydrating only relevant nonterminal tasks. Kind selection skips unrelated source predicates. Source timings are logged at `orbit.attention=debug` in microseconds; they include a separate `task_index` bucket. Later runtime and provider slices consume the shared source deadline and cache fields.

On 2026-11-02, one sequential observation of the real claimed Orbit workspace through the installed owner-facing CLI measured the following public read boundaries (wall clock, including process startup and routing). These are boundary costs, not candidate derivation benchmarks:

| Read boundary | Seconds | Result |
|---|---:|---|
| Proposed/backlog task listing for pilot holds | 0.322 | passed |
| Blocked task listing | 0.320 | passed |
| Review task listing | 0.318 | passed |
| Pilot-warning filtered listing | 0.280 | unavailable: the installed version lacks the filter; slice 1 restores the existing residual’s public wiring |
| Effective open decisions | 0.080 | unavailable: `owner_route_unavailable` on this claimed worker’s nested owner route; the granted MCP call independently returned the same refusal in 0.040 seconds |

Evidence is attached as `attention-source-costs.json` and the corresponding per-source records. Full per-source candidate timings on the live owner remain unmeasured: candidate binaries are permitted only in disposable homes, and this worker cannot reach the effective decision source. No substituted replica or synthetic load was used. The disposable-workspace boundary checks validate behavior without claiming live-owner latency.

[ORB-21164] specified the fingerprint and cursor.

## Task References

- [ORB-21164] — specified the fingerprint and cursor
- [ORB-21165] — archived session-hook proposal
- [ORB-25277] — shell wait through a session-minted grant

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
