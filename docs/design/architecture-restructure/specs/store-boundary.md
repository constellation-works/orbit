---
type: design
summary: "The task commit protocol, execution claims, task store, journal rows and bulk maintenance form separate units in orbit-store."
tags: ["architecture-restructure", "orbit-store"]
last_validated: 2026-12-23
created_date: 2026-12-05
---

# Spec: Splitting the store's task boundary

> **Built.** All six slices are implemented. The original design was written for the
> operator on 2026-12-05 against Orbit at `84e4645141` [ORB-32340]. It extends
> [2_design.md §7](../2_design.md#7-store), which named `boundary/` as "the one protocol
> that writes two stores".

`crates/orbit-store/src/boundary/` keeps the commit protocol and nothing else. The task
record's store becomes `task/`, the execution-claim rules become `claim/`, the journal's
rows and the bundle store join `repository/`, and bulk maintenance joins `migrate/task/`.
The units import in one direction. No behaviour and no persisted byte changes.

## Why This Exists

Before the split, `boundary/` held 72 files and 21,446 lines, close to the size of `repository/` (23,925).
It held five things:

| What | Files in `boundary/` | Lines |
|---|---|---|
| The commit protocol: sections, commit, apply, recovery | `coordination/{boundary,commit,apply,journal_commit,mod}.rs` | 2,039 |
| The journal's rows | `journal/` | 749 |
| The task record's store, `TaskV2Store`, and its bundle store | `v2/`, `operations.rs`, `v2_bundle.rs` | 8,054 |
| Execution-claim rules: admission, selection, handoff, landing, lifecycle, repair, owner wave, perf lane | the rest of `coordination/` | 9,464 |
| Bulk maintenance | `import.rs`, `reindex.rs`, `restore.rs` | 1,081 |

Three things follow from that.

- **The name covers a tenth of the unit.** STD-02 R43 asks that a unit say what it owns.
- **The parts import each other, and nothing checks it.**
  - `repository/task_document.rs`, `task_history.rs` and `task_artifact.rs` hold an
    `Arc<TaskV2Store>` and forward to it; `repository/task_reservation` holds the
    `TaskCommitBoundary`. `boundary/` imports `repository::task_index`,
    `task_reservation` and `friction`. So `boundary` and `repository` form a cycle
    (STD-02 R39).
  - Before the split, the protocol, claim rules and task store in `boundary/` each
    called the other two ([Edges](#edges-to-cut)).
  - `scripts/architecture/check-dependency-direction.sh` forbids `boundary` only from importing
    `migrate`, and `scripts/architecture/check-architecture-map.py` does not read the `imports`
    clause of an architecture row.
- **The store used to decide.** Before slice 6, every claim rule was an inherent method
  of `TaskCommitBoundary`; `TaskCoordination` now owns those rules. §7 says a rule moves
  to the app that owns the operation and the store keeps the record methods (STD-02 R40).
  [orbit-core's decisions](../../orbit-core/4_decisions.md) record the operation-named
  store methods as a non-conformance, and
  [the commit boundary pattern](../../../design-patterns/task_commit_boundary.md) says
  the boundary stores a payload "without interpreting it". When this design was filed,
  no document said the rules belonged in the store.

## Target

```text
crates/orbit-store/src/
  contract/  fs/  driver/  store.rs  file_store.rs      unchanged
  repository/
    task_bundle/             a task's files and registry bindings: TaskBundleStoreV2
    task_commit_journal.rs   the journal's rows
    task_coordination.rs     the coordination rows
    executor_census.rs       the census rows
    task_index/  task_reservation/  ...                 unchanged
  boundary/                  the commit protocol: sections, commit, apply, recovery
  claim/                     execution claims: admission, selection, handoff, landing,
                             lifecycle, repair, owner wave, perf lane
  task/                      the task record: TaskV2Store, with its document, history,
                             artifact and reservation handles
  migrate/task/              gains import, restore and reindex
```

The top-level units import only earlier tiers, except `store`, `file_store` and `repository`, which form one tier and may import each other:

`contract < driver < {store, file_store, repository} < boundary < claim < task < migrate`

- **`repository/task_bundle/`** reads and writes a task's bundle files and its registry
  binding. It names neither the boundary nor a claim.
- **`boundary/`** serializes writers, records one decision in the journal and replays it.
  It interprets no coordination payload.
- **`claim/`** holds what an execution claim is and when one may change. It reaches the
  store only through `boundary/` and `repository/`.
- **`task/`** is the task record as a caller holds it. An ordinary task write enters the
  boundary and asks `claim/` whether a claim forbids it.
- **`migrate/task/`** holds the import, restore and reindex that only it calls today.

The crate's public names do not change: `TaskV2Store`, `TaskCommitBoundary`,
`TaskCoordination`, `AdmissionCall` and `admission_refusal` stay at the crate root.

## Edges to cut

These were the calls that ran against the target order. Slices 1–6 cut them so the gate
can enforce that order.

| Edge today | What | Cut by |
|---|---|---|
| protocol to task store | `next_sequence`, `tags_changed_event`, `pending_done_resolves`, `make_creation_grant` (`commit.rs`) | moving the four helpers to `repository/task_bundle/`; they build bundle events |
| claim rules to task store | `task_from_bundle`, `task_history_from_events`, `task_comment_from_row`, the two artifact-path helpers, `TaskIndexSelector`, `desktop::active_claim_reason` | moving the conversions to `repository/task_bundle/`; `active_claim_reason` moves to `claim/` |
| bundle store to protocol | `lock_timeout_hook::applied` (`v2_bundle.rs`) | the hook moves down with the bundle store |
| protocol to claim rules | `TaskCommitIntent` embeds `lifecycle::EvidenceIntent`; `commit.rs` calls `refuse_unscoped_claim_write` | the intent's type moves to `boundary/`, since the journal persists it; the call goes through a port that `boundary/` declares and `claim/` supplies (STD-02 R42) |
| claim rules to the protocol's private state | 116 uses of four private fields of `TaskCommitBoundary`, plus `Section`, `commit_locked_effects`, `recover_if_pending`, `flush_deferred_apply` and the row helpers | [slice 6](#slices) |
| `repository` to `boundary` | the three forwarding repositories and `TaskReservationRepository` | they move to `task/`; the reservation's SQL files stay in `repository/task_reservation/` |

The task store calling the protocol and the claim rules is with the order and stays:
`enter_ordinary`, `recover_if_pending`, `guard_ordinary_footprint`,
`refuse_unscoped_claim_write`, `protecting_claim_for_task` and `inspect_task_execution_claims`.

## Slices

Slices 1 to 5 move whole items and whole `impl` blocks. Slice 3 allows mechanical
module-path substitutions at existing qualified call sites. Visibility widens to
`pub(crate)` only where needed. Tests move with the code they exercise. Each slice adds the gate rule its units
can already meet and updates
`docs/architecture/orbit-store.md`, `crates/orbit-store/AGENTS.md` and the pattern page.

| # | Slice | Kind | What | About |
|---|---|---|---|---|
| 1 | Bulk maintenance (built) | move | `import.rs`, `restore.rs`, `reindex.rs` and three helpers of `boundary/mod.rs` to `migrate/task/` | 1,100 lines |
| 2 | Journal rows (built) | move | `journal/` to three `repository/` files | 750 |
| 3 | Bundle store (built) | move | Bundle storage, row helpers and index selection to `repository/task_bundle/`. Shared `coverage_witness`, `reject_reserved_artifact` and `review_report_history` to `claim/lifecycle/evidence.rs`. | 2,642 repository lines + 128 evidence lines |
| 4 | Task store (built) | move | `v2/`, `operations.rs`, the three forwarding repositories, `TaskReservationRepository` and the workspace backend builder to `task/`; `active_claim_reason` to `claim/admission/footprint.rs`. The coordination tests that drive `TaskV2Store` move to `task/tests/coordination/`. | 7,400 |
| 5 | Claim rules (built) | move | the rest of `coordination/` to `claim/`; the protocol's five files become `boundary/` | 9,500 |
| 6 | Claims as their own type (built) | change | `TaskCoordination` holds the boundary and owns the rules. The boundary exposes sections, record access and commit, and receives its commit and replay checks at construction. | 9 rule families |

Slice 1 uses nothing from the protocol or the task store, so it can go first and alone.
Slices 2 and 3 put what the protocol needs below it. Slice 4 depends on 3. Slice 5 gives
the units their names; after it the protocol still calls two claim methods and the claim
rules still read the protocol's fields, which slice 6 ends.

The slices touch the gate script and the architecture page, so they run one at a time.

## What this does not do

- **The rules stay in the store.** After slice 6 the claim rules are one unit with one
  way in, which is what moving them needs. Moving each family to the `orbit-core` unit
  that owns its operation is a programme of its own. The mechanism exists: `orbit-core`
  already passes rules into the boundary in four places (`AdmissionCall`'s three
  closures, the guard of `mutate_execution_claim_guarded`, `with_admission`, and
  `validation_hold`).
- **`TaskV2Store` keeps its 65-method facade.** `operations.rs` forwards 29 of them to
  the claim type. Callers can also use the claim handle supplied with the workspace.
- **The journal rows stay methods of `Store`.** `repository/` reaches a record through
  `Snapshot` and `Tx` elsewhere; these open their own transactions.
- **Files past 800 lines:** [ORB-37625] (`f7e87f404f`) split the task record's
  `task/updates.rs` and `task/listing.rs` into `task/update/` and `task/listing/`; [ORB-41252]
  split `repository/task_bundle/store.rs` and `claim/landing.rs` (which this project left whole;
  STD-02 R18) into `repository/task_bundle/store/` and `claim/landing/`; no file in any of the
  four is past 800 lines. At `657236426b`, `migrate/task/publish.rs` (932 lines) and
  `migrate/task/inspect.rs` (810 lines) are also past 800 lines; this spec records no decision
  for them.

## Checks before a slice is filed

Each is an assumption this spec makes and did not verify.

- **Function bodies were not read.** The mapping comes from module headers, sizes,
  import lines and two read-only surveys of entry points and callers. "Decides" rests
  on sampled lines of each rule file.
- **`TaskReservationRepository` can leave its SQL behind.** It holds the boundary and
  calls `enter_ordinary` and `frozen_claim_conflicts`; the protocol imports
  `reserve_files_in_tx`. Whether `mod.rs` (329 lines)
  splits cleanly along that line was not checked.
- **The bundle repository has no upward call.** Slice 3 verified the conversions and
  selector use bundle data, contract types and registry operations.
- **The port covers decision and replay.** The same claim rules guard ordinary
  writes and commits. The decision also needs evidence preparation and
  failure-receipt stamping inside its SQLite transaction. Recovery
  uses the installed checks to apply persisted evidence.
- **Field visibility.** Slice 5 widened the boundary fields temporarily. Slice 6 made
  every field private and added record operations for the rules.
- **Lock order and replay are untouched by a move.** The protocol takes the host lock
  before the partition lock and replays from the journal. The design survey did not
  compile or run the moves.

## Choices for the operator

1. **Names (settled).** `claim/` owns execution claims and `task/` owns the task record and its handles.
2. **Delivery order (settled).** Slice 5 moved the rules before slice 6 changed their receiver.
3. **Whether the rules move to `orbit-core` afterwards.** The alternative is a recorded
   deviation from STD-02 R40 saying the claim rules stay in the store, with the reason.
   **Open.** The table counts distinct boundary methods each family calls directly,
   including calls on another partition opened during selection. A call from one
   claim rule to another is counted in the family that actually calls the boundary.

| Rule family | Distinct boundary methods |
|---|---:|
| admission | 22 |
| branch observation | 7 |
| handoff | 12 |
| landing | 6 |
| lifecycle | 25 |
| owner wave | 9 |
| perf lane | 6 |
| repair | 3 |
| selection | 10 |

## Task References

- [ORB-32340] — the advisor record in which the operator asked for this design
- [ORB-28382] — named the task commit boundary as one module
- [ORB-28542] — routed the three coordination entry points through the boundary
- [ORB-32760] — deletes `compose/`, which builds the boundary and the task store
