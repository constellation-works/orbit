---
title: Operator Attention — Decisions
owner: claude
created_date: 2026-11-01
updated_date: 2026-12-31
last_validated: 2026-11-28
status: Draft
feature: operator-attention
doc_role: decisions
type: design
summary: "Decisions for orbit attention: derived view not inbox, stateless cursor, fingerprint scope, source-bound read rights, explicit caller polling, fan-out exception, blindness reporting, folding, a required hold reason, deliberate holds as items, hold prose wrapping in full"
tags: [operator-attention]
paths: ["crates/orbit-core/src/app/attention/**", "crates/orbit-mcp/src/federated/**"]
related_features: [operator-attention, federated-mcp, human-decision-channel]
related_artifacts: [ORB-21164, ORB-25277, ORB-29623]
---

# Operator Attention — Decisions

Non-obvious decisions for [orbit attention](./1_overview.md), recorded by title. Rejected
alternatives are named in each entry. Task references carry provenance. See
[CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions) for the admission rule and the required
`Cost:` line. Code anchors name the proposed locations from [2_design.md §3](./2_design.md#3-placement-in-the-code);
slices confirm them.

## Attention is derived on read, not persisted as an inbox

**Recorded:** 2026-11 · [ORB-21164]

### Context

Operator-waiting work is spread across stores that already record it. A feed needs resolve,
ordering and "what changed" semantics. The tempting shape is an inbox: write an item when a
condition arises, mark it done when it clears, and let readers page it.

### Decision

When a surface aggregates facts that other stores own, derive it from those stores on every
read; do not copy the facts into a new store. `orbit.attention` has no item table, no
acknowledgement table and no cursor table.

Rejected:

- **A persisted inbox** written at event time. It needs every producer to remember to write
  and to close an item, so any missed close leaves a permanent false positive and any missed
  write a silent gap. It is a second system of record for each condition.
- **Event-bus subscription** feeding a store. Orbit has no event bus by design
  ([human-decision-channel](../human-decision-channel/1_overview.md)), and a store fed by one
  inherits the inbox's drift.
- **A cached snapshot refreshed on a schedule.** It is an inbox with a delay, and it returns
  resolved items until the next refresh.

### Consequences

- An item disappears when its source condition does, with no producer cooperation.
- A new surface (the dashboard) reads the same pure derivation.
- Cost: every call recomputes, there is no history of past items, and onset times exist only
  where a source records them. Acknowledge and snooze, which need state, are a separate
  decision ([3_vision.md](./3_vision.md#1-open-questions)).

## The delta cursor is stateless and carries what the caller has seen

**Recorded:** 2026-11 · [ORB-21164]
**Code anchors:** `crates/orbit-common/src/governance/attention/cursor.rs::encode_attention_cursor`, `crates/orbit-common/src/governance/attention/cursor.rs::decode_attention_cursor`

### Context

A caller needs only new or changed items on a later explicit read, without making the feed stateful.

### Decision

The cursor is an opaque token holding a set of hashes of the `(id, fingerprint)` pairs the
caller was shown, plus an issue time. Any process can read or mint one; Orbit stores nothing.
An unusable cursor (expired, malformed, unknown version) returns the full list, flagged, and
is never an error.

Rejected:

- **A server-side cursor or per-consumer acknowledgement table.** It is persisted state with
  its own garbage collection, cross-host replication problem and per-session identity, to
  answer a question the caller can carry itself.
- **A timestamp cursor** (`--since <time>`). It misses an item that changed in place
  (re-piloted with a new warning, a request re-raised) and depends on clocks agreeing across
  hosts.
- **A whole-list ETag.** It says "something changed" but cannot say which items.

### Consequences

- Cursors work across processes, restarts and hosts; sessions are independent by holding
  their own.
- Failing toward the full list means a caller can see an item twice but cannot miss one.
- Cost: a cursor grows with the list (up to about 10 KB), it cannot report resolved items
  (hashes do not decode to ids), and a consumer that wants a resolved feed must diff two full
  lists itself.

## The fingerprint covers state and severity, never wording or time

**Recorded:** 2026-11 · [ORB-21164]
**Code anchors:** `crates/orbit-common/src/governance/attention/cursor.rs::attention_fingerprint`

### Context

"Changed" must mean "worth telling the reader again". Hashing the rendered item would re-inject
on every wording tweak and every `age_seconds` tick; hashing nothing but identity would never
re-inject a worsening item.

### Decision

The fingerprint hashes `{id, severity, per-kind state}`. State is a discriminator the source
already records (a pilot receipt's operation id, a run id, a claim's phase and diagnostics).
`severity` is included on purpose so age or an imminent expiry re-surfaces an item once.

Rejected:

- **Hash of the full item.** Churns on text and time.
- **A source-maintained revision counter.** Needs every source to grow one.
- **Identity only.** An item that got worse stays silent.

### Consequences

- Passing time is silent except through severity thresholds, which are deliberate nudges.
- Cost: every kind must name a state discriminator, and a source change that does not move the
  discriminator (an edited message under the same receipt) is invisible to deltas. New kinds
  carry a fingerprint definition or do not ship.

## A derived view never widens who may read its sources

**Recorded:** 2026-11 · [ORB-21164]

### Context

Some sources are operator-gated reads (`orbit.workflow.run.list`, `orbit.drain.claims`); others
are open to agents (`orbit.task.list`, `orbit.decision.list`). A combined tool could be gated
whole, which hides the task-level kinds from the orchestrators who need them, or run with
elevated rights, which hands them the gated reads.

### Decision

An aggregate shows an item only if the caller could have read its source directly. The tool
admits `Agent` and `Operator` sessions; each kind enforces its own source's capability and, when
refused, reports `degraded` with code `capability` for that kind. A new tool that combines
sources applies the same rule.

Rejected:

- **Operator-only tool.** Orchestrators would lose the feed.
- **Tool-level elevation** so the aggregate can read everything. An aggregate is the easiest
  place to leak a gated read, and the audit trail would credit the read to the tool.

### Consequences

- An agent session sees fewer kinds, and sees that it does.
- Cost: results differ by session capability, so two readers' lists are not interchangeable,
  and a consumer must surface `degraded`.

## Orbit ships the feed without a session hook

**Recorded:** 2026-11 · [ORB-21164]

### Context

The owner's final direction is explicit reads with a delta cursor. The session hook was dropped and [ORB-21165] is archived.

### Decision

Orbit provides the tool, CLI, filters and [cursor protocol](./specs/attention-cursor.md#caller-polling-protocol). No session hook, automation, notification, install command or live configuration change is authorized. The archived hook is neither a prerequisite nor a fifth slice.

Rejected:

- **An Orbit-shipped session hook** or `orbit attention install-hook`. It hard-codes one
  consumer's lifecycle events and state into core.
- **Consumer-flavoured kinds** (an "orchestrator-assignment-stale" kind). Those are one
  consumer's notion of attention; kinds must be conditions Orbit's own records define.

### Consequences

- Any harness (Claude, Codex, a cron job, a chat bot) can drive the same feed.
- Cost: each consumer writes a few lines and must follow the protocol; Orbit's only lever is
  documenting it well.

## Fan-out is a named exception in the federated mux

**Recorded:** 2026-11 · [ORB-21164]
**Code anchors:** `crates/orbit-mcp/src/federated/attention_aggregate.rs`

### Context

[federated-mcp](../federated-mcp/2_design.md) routes each workspace-scoped call to the one
destination a host-qualified selector names, and treats a bare call as `unknown_selector`. One
call from a follower covering the owner's workspaces needs the mux to call several
destinations and merge. Its non-goals exclude silent merging of host-local state.

### Decision

A tool the contract names as a fan-out read may be called without a selector; the mux calls
every in-scope destination in parallel and merges, attributing each item to its host and
surfacing every failure. `orbit.attention` is the only such tool in v1. The destination is
authoritative for what it reports: an owner reports task-level kinds, a replica reports only
its own runs and health, and no caller substitutes a replica's copy for an unreachable owner.

Rejected:

- **Client-only fan-out**, leaving MCP callers to loop over selectors. It works for the CLI,
  but an agent session would spend a call per workspace and each agent would re-implement the
  merge and the unreachable-host handling.
- **A global tool reading follower replicas.** It reports stale replica task state as current.
- **An owner-side central aggregator** that followers push to. It adds a write path and a
  store, which decision one rules out.

### Consequences

- One call covers the fleet, with hosts visible on every item.
- Cost: the mux gains its first merging behaviour, so federated-mcp's "no aggregate" wording
  is amended with this exception; the exception must stay one named tool unless a new decision
  widens it.
- A later repair keeps `host`, `all`, and `workspace` (including a host-qualified selector) on
  that fleet read. A session binding routes to one checkout only when the call names none of
  those. An owner of a named workspace who was not a destination is `degraded`, and an empty
  message names the hosts and workspaces actually read. See
  [attention-federation](./specs/attention-federation.md).

## An aggregate that cannot see a source says so

**Recorded:** 2026-11 · [ORB-21164]

### Context

The motivating failure is things going unnoticed. An empty list that really means "the owner
was unreachable" would be worse than no tool.

### Decision

When a source, kind or host cannot be read, the response says so in `degraded` and the
empty-result message does not claim all-clear. An unreachable destination is also an item
(`host_unhealthy`) so it can be seen, sorted and filtered like any other. `degraded` is not
filterable by kind: excluding `host_unhealthy` hides the item but never the fact of blindness.
The same rule applies to any later feed Orbit builds over several sources.

Rejected:

- **Omit what cannot be read** and log it. This is the silent gap the feature exists to close.
- **Fail the whole call** when any source fails. One flaky host would blank the list for the
  rest of the fleet.

### Consequences

- The operator sees the fleet's blind spots in the same place as its problems.
- Cost: a flaky link produces recurring `host_unhealthy` and `degraded` noise, and consumers
  must handle a non-empty `degraded` beside real items.

## Open decision requests fold into the item they decide

**Recorded:** 2026-11 · [ORB-21164]
**Code anchors:** `crates/orbit-core/src/app/attention/source/read.rs::derive_task_attention_items`

### Context

A pilot hold, an escalated block and a settled review each can carry an open decision request.
Listing the hold and its request as two rows double-counts one waiting condition and makes
`--kind` answers depend on whether the decision channel is enabled.

### Decision

Fold a request into the item of the state it decides; show it as `refs.decision_id` and
`expires_at` and make its answers the item's `next`. `decision_open` lists only requests with
no subject item (`agent_request`, `proposed_approval`). When the request expires or is
superseded, the subject item remains with a decision-free `next`.

Rejected:

- **One row per source record**, the plain union. It is simpler but doubles rows and changes
  counts when the decision channel is toggled.
- **Dropping the subject item** when a request exists. It would hide the hold's own reason
  when the request expires unanswered.

### Consequences

- Counts mean "things waiting", independent of which mechanism holds them.
- Cost: `--kind decision_open` does not list every open request; `orbit decision list` stays
  the complete list of requests, and a reader who wants requests by gate uses it.

## A shell waits on attention only through a grant its own session mints

**Recorded:** 2026-11 · [ORB-25277]
**Code anchors:** `crates/orbit-core/src/app/attention/wait.rs::wait_for_attention_delta`, `crates/orbit-core/src/app/attention/wait_grant.rs::AttentionWaitScope`, `crates/orbit-core/src/app/attention/wait_grant.rs::with_wait_grant`, `crates/orbit-core/src/app/attention/wait.rs::wait_with_grant`, `crates/orbit-core/src/app/attention/mod.rs::exec`, `crates/orbit-cli/src/command/attention.rs`

### Context

A formation's watcher must learn that nothing changed without a model turn, which means a shell
process blocking on the delta. A shell resolves as `local-cli` or `unknown` and holds no
capability, so `orbit attention` and `orbit tool run orbit.attention` are refused there, and the
refusal is right: attention lists what waits on an operator, and any local process reading it is
the leak [a derived view must not widen](#a-derived-view-never-widens-who-may-read-its-sources).
The owner owns which caller may wait. This records the conservative choice the implementation took;
it stays open to his revision.

### Decision

A session that already holds `agent` or `operator` mints a short-lived read grant for the shell it
spawns: `orbit.attention` with `wait_grant: true` returns a `wait_grant` object whose token the
session exports as `ORBIT_ATTENTION_WAIT_TOKEN`. `orbit attention wait --since <cursor>` presents
that token and is the only way a shell without a capability reads attention.

- **Authority is narrower than the minting session's.** A grant covers one thing: attention reads
  of the workspaces that read named, with `agent` capability, for two hours. An operator session
  cannot lend operator kinds; `run_failed`, `run_stuck`, `claim_stale` and `host_unhealthy` stay
  `degraded` with code `capability`. It authorizes no write and no other tool.
- **Only a trusted seam mints.** Minting is refused unless the session's capabilities were asserted
  by a trusted seam (an MCP session or a run-stamped context). `orbit tool run` asserts none, so a
  shell cannot mint its own, and the federated aggregator, `host` and `candidate_read` are refused.
- **The shell without a grant is refused.** A missing, malformed, unknown or expired token is
  `capability_denied`, as is `all`, `host`, or a workspace the grant does not name.
- **A selector is not a capability.** A shell holding none is refused `orbit attention` with or
  without `--workspace`, `--host` or `--all`; the CLI refuses it with `capability_denied` before the
  federated read, which would otherwise attribute the call to an agent session and return task-level
  items. A caller holding `agent` or `operator` still reads federated attention.
- **Stateless cursor, local grant.** The grant is one private file per token under the global root
  holding the SHA-256 of the token, the workspace ids and names, and the expiry; expired files are
  pruned on the next mint. The delta itself still uses the stateless cursor from the read that
  minted the grant.
- **Outcomes are distinct and never clean by default.** `orbit attention wait` exits `0` with the
  changed items and next cursor, `3` on timeout, `4` when the `degraded` set changed against the
  first read of the wait, and `5` when the final read before the deadline failed, even after earlier reads
  succeeded. A timeout still returns the current `degraded` entries and
  `all_sources_readable`, so an unreadable source is never
  reported as clean.

Rejected:

- **Letting any local process or `orbit tool run --model` read attention.** It turns the operator
  wait list into a world-readable file on the machine.
- **A flag-carried token.** It would appear in the process list; the environment variable does not.
- **A grant that copies the minting session's capabilities.** An operator session would hand
  runtime and host-health reads to any process holding the token.
- **A server-side wait.** A held MCP call spends the session's turn, which is the cost this removes.
- **A persistent cross-session wait token.** It outlives the session whose authority it borrows.

### Consequences

- A watcher session mints once per two hours and polls from its shell at no model cost.
- Cost: a same-user local process that can read the token, or write a grant file itself, can read
  agent-readable attention; the grant makes a read deliberate and auditable, it does not defend
  against a hostile process under the same OS user, the same limit as `ORBIT_OPERATOR`.
- Cost: the grant is host-local, so a wait covers workspaces on the host that minted it and never
  fans out; the `degraded` baseline is the wait's own first read, so a change between the minting
  read and that first read is not reported.
- Cost: each poll recomputes the derivation (15 seconds apart by default, 5 at the minimum).

## A hold can state its reason, and no-drain remains optional

**Recorded:** 2026-11 · [ORB-29623]

### Context

`no-drain` keeps a backlog task out of every automatic drain and says nothing about why. A
session that will run a task itself adds it. So does a session that wants work to wait for
something Orbit cannot see, and so does a session acting from habit. When the session ends the
tag stays, and a reader cannot tell a hold that still matters from one nobody remembers. On
2026-11-27 ready tasks sat idle for hours for that reason.

### Decision

A task tagged `no-drain` may carry an optional hold record: a reason, a release condition in
words, the writer and the time ([task-hold](./specs/task-hold.md)). ORB-29656 shipped the
optional `hold` input; tag-only writes that add or retain `no-drain` without a hold remain
accepted for legacy compatibility. The tag stays the switch that admission reads; the record
only explains it. Tasks without a record remain held with no reason recorded. The planned
refusal of `no-drain` without a hold (ORB-29662) was dropped after the owner rejected it on
2026-11-28 as unnecessary.

Rejected:

- **A comment convention.** It needs no build, and it is what failed: nothing asks for the
  comment, a feed cannot find it among other comments, and an agent in a hurry skips it.
- **A hold field or status in place of the tag.** Every admission path, drain-window
  approval, the resident guard and follower admission read the tag, and stored tasks carry
  it. Replacing it migrates all of them to gain nothing the record does not already give.
- **A release condition Orbit evaluates.** A date is already `not_before` and a task is
  already a dependency. What remains is a condition only a person or a session can judge, and
  a field Orbit pretends to check would be a second, weaker dependency system.

### Consequences

- A leftover tag is visible as one: it has no reason, or a reason whose writer and date show
  it is stale.
- Admission is unchanged, so nothing about dispatch can regress with the record.
- Cost: tasks without a recorded reason remain on the feed as unexplained holds, and a reader
  must judge whether the tag still applies.
- Cost: when a writer supplies a hold, the tag and record are kept in step by the write path.
- Cost: when a hold is supplied, Orbit checks that a reason is present, never that it is true
  or still current.

## A deliberate hold is an attention item too

**Recorded:** 2026-11 · [ORB-29623]

### Context

Attention lists what waits on an operator. A task held on purpose is not waiting on anyone,
which argues for listing only the holds with no reason. But a reason can go stale as easily
as a tag: the session that wrote it closes, or the thing it waited for happens, and nothing
removes the hold. Orbit cannot tell, because the release condition is text.

### Decision

Every backlog task that only `no-drain` keeps out of a drain is one `held_ready` item once it
has been in that state for two hours, whether or not its hold states a reason. A stated hold
is `low` and never rises. A hold with no reason is `medium` and rises with age. Tasks that
are not ready, and `proposed` tasks, are never items.

Rejected:

- **Only unexplained holds.** A stale reason would hide the task for good, which is today's
  problem with one more step.
- **Every tagged task.** A held task that could not run anyway (an unfinished dependency, a
  future `not_before`) costs nothing by being held, and listing it buries the ones that do.
- **Raising a stated hold with age.** The point of stating a reason is that the hold is
  wanted. A hold that climbs to `high` on its own trains its owner to restate it, not to
  release it.
- **A configurable bound.** The feed's thresholds are fixed so that two operators' lists mean
  the same thing ([2_design.md §5](./2_design.md#5-configuration)).

### Consequences

- The set of ready-but-held tasks is always on the list, so no hold is forgotten silently.
- A reader separates the two cases by severity: `--kind held_ready --severity medium` is the
  unexplained ones.
- Cost: a workspace that holds many tasks on purpose carries that many standing `low` items
  until each is released, and a reader of the unfiltered list has to look past them.
- Cost: the item judges only the tag. Releasing a hold does not promise the task starts,
  because a footprint conflict or host routing can still make a drain wait on it.

## Hold prose wraps in full on the dashboard

**Recorded:** 2026-12-31 · [ORB-44742]

### Context

ORB-30070 clamped a hold's reason and release condition to one line behind a Show full hold
control. On 2026-12-30 an operator reading ORB-44046 (review) saw the Hold card cut the reason
at "required check is abs…" and had to click to read the two-sentence reason that says why the
task is held.

### Decision

The reason and the release condition are body prose. Each wraps onto as many lines as it needs
and shows in full in the Hold card by default, with no collapse control. The setter and the
time stay beneath them. This supersedes only ORB-30070's collapsed-by-default requirement for
hold prose. Its single display of each text and the Readiness row's admission-only role are
unchanged.

This is a deviation from `STD-07@22 §R14`, which says a status line fits on one line and that
longer text, "such as a reason", is collapsed by default behind a "show full" control. Hold
prose is explanatory body content, not a status line, so the one-line rule does not apply to
it, and the collapse sentence is waived for it. The waiver is listed in `canon.toml`.

Nothing else changes: stored hold data, the one-line input rule, admission, tags and
`orbit run readiness` keep their current behaviour.

Rejected:

- **Keep the collapse and show a longer line.** Truncation still hides the text at phone width,
  and the operator asked for the whole reason without a click.

Consequences:

- Cost: a long hold makes the Hold card taller; the detail grows with its text.
- Cost: `STD-07 §R14` is waived for hold prose only. Other collapsed text stays under R14.

## Task References

- [ORB-21164] — recorded the attention design decisions
- [ORB-21165] — archived session-hook proposal
- [ORB-25277] — shell wait on an attention delta through a session-minted grant
- [ORB-29623] — an optional hold reason for `no-drain`, and deliberate holds as attention items
- [ORB-29656] — shipped the optional hold input while tag-only writes remain accepted
- [ORB-29662] — dropped the proposed refusal of `no-drain` writes without a hold
- [ORB-44742] — hold prose wraps in full on the dashboard, a waiver of STD-07 §R14 for it

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
