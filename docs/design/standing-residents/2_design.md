---
title: Standing Residents — Design
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-23
status: Accepted
feature: standing-residents
doc_role: design
type: design
summary: "Seats, the shift keeper, default rights, the handoff between shifts, condition wakes read from attention items, the hold, the heartbeat and sweep split, and the would-wake log"
tags: [standing-residents, resident-orchestrator, standing-drain, operator-attention, routines]
related_features: [resident-orchestrator, standing-drain, operator-attention, routines]
related_artifacts: [ORB-32037, ORB-32065, ORB-32066, ORB-32067, ORB-32068, ORB-32069]
---

# Standing Residents — Design

This doc proposes how a workspace keeps a resident at all times and how that resident is woken. It changes nothing about what a resident is: a `resident_cycle_pipeline` run on the owner host, guarded by its mandate's rights ([resident-orchestrator/2_design.md](../resident-orchestrator/2_design.md)). Every slice is built: the would-wake log (§8), condition wakes and the 10-minute hold (§6), sweep cadence (§7), default rights (§4), seats and the shift keeper (§1, §2, §10), shift handoff (§3), and the seats dashboard (§10). The former peer-review feature ([resident consensus](../_archived/resident-consensus/1_overview.md)) was removed in v0.62.0 ([ORB-38938]); residents act within their granted rights, and config set, auto-task add/update and store GC go through act requests ([operator act](../operator-act/1_overview.md)).

## 1. Seats

A seat is configuration: one workspace and the crew its residents run on. Each workspace names its own crew, so the group can mix models.

```toml
[resident]
seats          = { orbit = "opus", formation = "sol@high", scribe = "sonnet" }
shift_start    = "07:00"
default_rights = ["dispatch", "promote", "merge", "refresh", "recover", "promote_held", "answer_triage", "plugin_upgrade"]
```

| Key | Rule |
|---|---|
| `seats` | One entry per seat: the workspace, then the crew for that workspace's shifts. The workspace must be owned by this host. The crew is any crew reference Orbit accepts, an effort included (`sol@high`) |
| `shift_start` | Local time of day (`HH:MM`, default `"07:00"`) the first seat's shift starts. Each following seat, in workspace-name order, starts one hour later, so the group loses at most one seat at a time |
| `default_rights` | §4 |

- **The seat's name is its workspace.** It is the seat's identity in every record.
- **Why a table and not `crew@workspace` strings.** `@` already joins a crew to its effort in every crew reference (`opus@high`), so `opus@orbit` would read as an effort. Keying by workspace also makes two seats on one workspace impossible to write.
- **One workspace per seat.** A mandate can cover several workspaces, and a seat does not. Nothing in the plan needs it, and a hand-opened mandate still can.
- **One live mandate per seat.** A second is refused. A seated mandate opens only in its seat's workspace; anywhere else it is refused, and reads report it invalid.
- **A seat is not a mandate.** Rights, the action ledger, checkpoints and the wake baseline stay on the mandate, as today. The seat adds one field to the mandate artifact, `seat`, and a keeper-opened mandate carries it. Its goal is fixed: keep the workspace delivering, and hand off what is open.
- **A hand-opened mandate is unchanged.** A mandate with no `seat` behaves exactly as it does now, and may run beside the seats.
- **Cadence is not per seat.** Every seat takes the defaults of §7. A seat that needs its own is a reason to add a longer form later, not now.

## 2. The keeper

The keeper is modelled on the [standing-drain](../standing-drain/1_overview.md) keeper. It runs on the owner's clock tick and is off until the operator enables it.

On each tick, for each seat, it opens a shift when all of these hold:

- `resident.keeper.enabled` is set, and the seat is not paused;
- the seat has no live mandate, or its live mandate is a keeper opening whose grant or opening audit has not finished;
- the seat's last mandate did not end by a human stop. A stopped seat stays empty until the operator resumes it.

Opening a shift is the three writes of today's dashboard start flow ([resident-orchestrator/2_design.md §4.1](../resident-orchestrator/2_design.md#41-creation)): the tagged assignment, `resident/mandate.json` built from the seat, and the grant. Each opening is recorded as `resident.keeper.open` with the seat, the mandate and the rights applied.

A tick can attach the mandate and then fail or stop before the grant or opening audit. The next tick finishes that same opening: it applies the current authorized rights if needed, records `resident.keeper.open`, and does not publish another mandate. Rights are granted only when the current authorization witness is valid; a grant that already landed is not written again. When the grant or audit cannot be written, the seat stays incomplete and `resident_stalled` names the failure until a later tick finishes the opening or the operator pauses the seat.

**The keeper grants nothing of its own.** The rights come from `resident.default_rights` (§4). When that key is empty the shift opens observe-only, which Orbit already allows.

## 3. Shift change

| Moment | Rule |
|---|---|
| The deadline passes | Orbit's existing rule: the owner sweep stops the mandate. A live cycle may checkpoint and finalize, and cannot exercise delivery rights after the deadline |
| The handoff | The final checkpoint and execution summary, as today |
| Where the handoff goes | To the next shift's first brief, and to one line of `orbit resident digest`. A routine deadline handoff archives the assignment with its execution summary |
| When it does wait | The handoff carries an open blocking request, the shift ended `incomplete`, or the operator stopped it. Then it moves to `review`, as today |
| The next shift's first brief | The usual brief rebuilt from Orbit state, plus the last shift's handoff notes, its open decision requests and its planned wakes |
| Open decision requests | Their references stay on the old assignment. The decisions stay answerable on the tasks that hold them. The new shift's wake digest includes their answers, keyed by seat |
| Tasks the old shift acted on | Carried into the new shift's watched set, up to the existing cap of 200 |

A seat's routine deadline handoff raises no `review_waiting` item. The keeper waits for the outgoing assignment to settle before opening its successor. The first brief includes `shift_handoff` with the execution summary and latest recorded notes and planned wake. Later briefs include inherited decision answers with the usual requests. The new shift schedules its own wakes.

## 4. Default rights

`resident.default_rights` lists the rights a keeper-opened shift starts with.

- **Only the operator sets it.** Setting or widening the key follows the widening rule of [mandate-and-authority](../resident-orchestrator/specs/mandate-and-authority.md#widening): it applies at once only from the human at a terminal. Any other caller raises one `resident_authority` decision request, which the human answers. Narrowing is free.
- **The grant names its source.** A shift's authority record carries `via: default_rights` with the configuration revision and the human who set it.
- **It covers seats only.** A hand-opened mandate still gets its rights through a grant.

This keeps the recorded decision "Narrowing is free, widening needs the human" ([resident-orchestrator/4_decisions.md](../resident-orchestrator/4_decisions.md#narrowing-is-free-widening-needs-the-human)): a person chose the rights once, in a record, and the keeper only applies that choice.

## 5. What wakes a resident today

A mandate is due when its wake digest changed, the heartbeat elapsed, its sweep elapsed or a control action asked, always subject to the cadence floor ([resident-orchestrator/2_design.md §4.2 and §4.3](../resident-orchestrator/2_design.md#42-fires)). Its planned `next_wake` is a reason of its own only when the latest cycle's own checkpoint plan, clamped between the cadence floor and the heartbeat, falls strictly before the heartbeat; with no usable checkpoint of its own (none, or one that ended `incomplete`) the heartbeat is the planned check. A plan clamped to the heartbeat adds no reason, so that heartbeat can take the unchanged skip when its guards pass ([§7](#7-floor-heartbeat-and-sweep)).

| In the digest | Not in the digest |
|---|---|
| The mandate and its authority | A task the drain dispatched that is now blocked |
| Answers to its own decision requests and the preceding shift's open requests | A failed or stuck run it did not start |
| Tasks it dispatched, filed or was told to watch | Red CI on the base branch |
| Notices in its workspaces | A pull request waiting to land |
| New comments on its assignment | A new proposed task |

The resident design names the gap and one way to fill it: a workspace may add condition-triggered routines that call `orbit resident control wake` ([§4.2](../resident-orchestrator/2_design.md#42-fires)). This design fills it in the due check itself (§9 compares the two).

## 6. Condition wakes

Three reasons start a cycle. A wake the resident plans itself (`next_wake`) is unchanged.

| Reason | Wakes on | How fast |
|---|---|---|
| Addressed | An answer to its own request, a relay, a change to its mandate or authority, a request it must read | The floor |
| Condition | An attention item in a covered workspace, of a kind one of its rights can act on, appears or changes | The hold, then the floor |
| Sweep | Nothing. A full look on a long period | The period |

**Rights choose the kinds.** A resident is woken only for what it could act on, so there is no list to maintain. Confirmed against each right's tools in `resident_guard` ([mandate-and-authority](../resident-orchestrator/specs/mandate-and-authority.md#rights--tools)):

| Right | Tools it grants | Attention kinds that wake |
|---|---|---|
| `dispatch` | `orbit.workflow` `ship`, `orbit.task.recover` `repilot` / `requeue`, `orbit.task.update` to `in-progress` | `blocked`, `pilot_warning`, `pilot_hold` (`pilot_assessment_stale` only) |
| `recover` | `orbit.task.recover` `resume_delivery` / `recover_claim`, `orbit.drain.claims` (read) | `blocked`, `claim_stale` (`claimed` or `running` phase only, not while `detail.run_alive`), `review_delivery_stalled` (`conflict` only), `review_waiting` (quota-held `delivery_hold` only) |
| `refresh` | `orbit.workflow` `refresh` | `review_delivery_stalled` (`failed_checks` or `landing_stopped`) |
| `merge` | `orbit.workflow` `land`, `orbit.task.update` to `done` (no open PR) | `review_waiting` (`approval` only), `review_delivery_stalled` (`landing_stopped` with `base_green: true`) |
| `answer_triage` | `orbit.decision.answer` (final-recovery `block_triage`, low-risk, recommended) | `blocked` with folded `block_triage` (`refs.decision_id`, no `detail.plugin`), or unfolded `decision_open` (`gate: block_triage`) |
| `promote`, `promote_held` | `orbit.task.update` to `backlog`, `orbit.task.add` in `backlog` | none today (`proposed` tasks are not an attention kind; `promote_held` refuses holds and warnings) |
| `plugin_upgrade` | none | none |
| `accept_shortfall` | `orbit.task.update` to `done` with `accept_shortfall` (a landed task held on partly met criteria) | `review_waiting` (`waiting_on: "unmet_criteria_held"` with `partial_only: true`, `landed: true` and `excluded: false`) |
| `archive_superseded` | `orbit.task.update` to `archived` with `archive_superseded` (a queued task the base branch already resolved) | none today (no attention kind names superseded work) |

Every line was checked against the right's tools ([ORB-32065]), correcting the initial name-based draft: `run_failed` and `run_stuck` stay out because `orbit.run.resume` is operator-only and `recover_claim` refuses live runs; `delivery_stale_base` and `ci_red` stay out of `refresh` because `orbit.workflow` `refresh` merges the base branch into a task's PR head and cannot reconcile the owner checkout or fix red base CI; and `pilot_warning` plus stale `pilot_hold` move from `promote`/`promote_held` to `dispatch` (`repilot`). Kinds that wait on the human (`decision_open` on other gates, `host_unhealthy`, `drain_paused`, `drain_breaker_open`, `routine_tripped`, `held_ready`, `provider_limit_wait`, `review_waiting` on `review_budget` or `completion_hold`, non-stale `pilot_hold`) wake nobody.

**The items.** Each qualifying attention item that has stood for the hold becomes a wake item `attention:<kind>:<subject>` whose value is the item's fingerprint ([attention-item](../operator-attention/specs/attention-item.md)), joining the wake digest beside the items it has. `<subject>` is `<workspace_id>:<id>` (using `decision_id` for `decision_open`, `claim_id` for `claim_stale`, `task_id` for task-scoped kinds, or `item.id` as fallback, omitting the workspace prefix only when empty) so multi-workspace mandates never collide on identical local ids. A condition item appearing or changing fingerprint wakes the mandate (`digest_changed`); a condition item clearing does not wake on its own and does not force an unchanged heartbeat to start a model cycle.

**The checkpoint stays the cursor.** The baseline rule is unchanged: observe records the items in the cycle's grant, and the due check compares against the baseline of the last checkpoint's cycle. An item the resident saw and chose to leave does not wake it again until its fingerprint changes. A failed, degraded, truncated or unresolved-workspace read cannot show a condition cleared, so the due check carries every condition of the last baseline that the read did not return into the new grant and snapshot; the next complete read then compares against what the resident already saw.

**The hold.** A live drain clears much of what it raises, through retries and auto-fix. A condition item counts only once it has stood for the 10-minute hold (`item.since + 10 minutes <= now`, one constant for every kind; items with `since: null` never pass the hold). Kinds that already require an age before emitting an item (such as timed `review_delivery_stalled` at 30 minutes) already exceed `since + 10 minutes` when they qualify, while immediate kinds wait the full 10 minutes from onset.

**Why it woke reaches the cycle.** The brief carries the changed held condition items under `condition_items` (each entry naming `wake_item`, `id`, `kind`, `severity`, `workspace`, `refs`, `since`, `reason` and `fingerprint`), with `condition_items_total` and `condition_items_omitted`, so the cycle starts on the item and does not rediscover it. `brief.wake` keeps `{reasons, digest}` unchanged so checkpoint records remain valid.

**Size** (STD-08 R1). About 60 bytes per condition item in the grant (`wake_items`). Both the grant's condition items and `brief.condition_items` are capped at 50 items per mandate (about 3 KB in the grant), ordered by severity descending, then `since` ascending, then `id`. Above the cap the brief carries the 50 most severe changed items and `condition_items_omitted` counts the rest. A separate cycle history snapshot retains all observed held condition keys and fingerprints for comparison at the next checkpoint, including those omitted from the grant. Older cycles without a snapshot fall back to their grant's baseline.

**`ci_red` and `review_delivery_stalled` are forge reads.** Every other attention kind in the table is a store read. The due check must not make a network call on every tick: its attention read takes both from cache only, with no `gh` call and no provider quota. `ci_red` is also left unselected when no right in the table maps to it. Whenever `ci_red` is read through that path, it reads only the result the attention projection last cached, and the refresh rate of that cache is the wake latency for red CI. The rate is not sized here. Whenever `review_delivery_stalled` is read through that path, it reads only the forge's last cached review-delivery observation for that pull request, including one older than the freshness window a live read uses. The cache is shared by runtimes in one process and holds at most 1,024 observations, evicting the oldest observation when a new entry needs space. Reads of one pull request that finish out of order keep the observation whose provider read began last: an earlier read neither replaces it nor renews its freshness. A cache miss emits no item and no provider call. A live attention read still refreshes that observation, and that refresh rate is the wake latency for a stalled review delivery.

## 7. Floor, heartbeat and sweep

Standing seats separate the minimum interval between published cycles, the heartbeat due check, and the just-in-case attention sweep. The heartbeat becomes due from the latest cycle publication, or from task creation before the first cycle. The separate `resident_stalled` signal uses the latest checkpoint comment timestamp, or task creation before the first checkpoint, and reports a stall after twice the heartbeat without a checkpoint. It also reports a stall when the last three checkpoints are all `incomplete` or when the workspace's resident cycle routine is disabled. For tracked cycles with a matching model-launch event, the sweep uses the latest recorded launch time. A tracked cycle without a launch event is excluded, as is an untracked cycle with an unchanged checkpoint; only an untracked cycle without an unchanged checkpoint contributes its publication time as a historical fallback. If no eligible model-cycle time exists, the sweep clock falls back to task creation time.

| Setting | Job and due reference | Starts a model | Seat keeper starting value |
|---|---|---|---|
| Floor | Minimum time between cycle publications; measured from the latest publication | — | 10 min |
| Hold | How long a condition stands before it counts | — | 10 min |
| Heartbeat | Liveness due check uses the latest cycle publication (task creation before the first cycle) | No, when nothing changed (as today) | 60 min |
| Sweep | Just-in-case attention look; measured from the latest recorded model launch for tracked cycles | Yes when due alone; a coincident sweep can skip only with an unchanged watch baseline, a complete matching attention read and clear skip guards | 360 min (6 h) |

- **Adopted starting values (2026-12-13).** After 128 `ws_orbit` `resident.wake.would` records across eight shifts (Dec 6–13), the starting values of 10-minute floor, 10-minute hold (`since + hold`), 60-minute heartbeat and 360-minute sweep were adopted on [ORB-32066].
- **The seat keeper's cadence defaults are floor 10, heartbeat 60 and sweep 360 minutes.** Hold is a separate 10-minute condition threshold, not a cadence value. `sweep_minutes` is the third field of the mandate's `cadence`, beside `floor_minutes` and `heartbeat_minutes`. A hand-opened mandate may set its own cadence. As built (ORB-32067), sweep is optional and must be at least `floor_minutes`; unset means no sweep. A tracked model launch advances the sweep clock; an unchanged heartbeat cycle publishes a fresh cycle but records no model launch, so it does not advance that clock.
- **A busy seat is bounded by the floor,** as today: one model cycle per floor interval, which sees everything that accumulated.
- **Daily counts are schedule-dependent estimates, not fixed costs.** For example, assume no independent wake, clear skip guards, complete unchanged attention, eligible checks every 10 minutes, a 60-minute heartbeat, a first cycle published at minute 0 and its actual model launch recorded at minute 1. At minute 360 the heartbeat is due but the launch is only 359 minutes old, so the unchanged heartbeat check skips the model and publishes a cycle. The sweep is then due at minute 370, when the 10-minute floor is also met. If each sweep cycle launches one minute after publication and plans its next check at the heartbeat, this schedule has sweep-only model starts at minutes 370, 740 and 1110, plus 23 unchanged heartbeat records before minute 1440. Different tick alignment, launch delay, independent wakes and coincident due checks change these counts.
- **A coincident heartbeat and sweep may still publish an unchanged cycle without starting a model** only when the watch baseline and complete attention read are unchanged and the skip guards pass. That publication moves the heartbeat and floor references, but without a recorded model launch it leaves the sweep reference in place; the next eligible check can therefore remain sweep-due. Otherwise the coincident sweep starts a model.

## 8. Measure first: the would-wake log

The first slice ([ORB-32065]) wakes nobody. At each live due check of an active mandate, Orbit computes the qualifying attention items for its covered workspaces from the verified right-to-kind mapping (§6) and records a `resident.wake.would` audit event carrying the items (capped at 50) whenever the set of item fingerprints differs from the last recorded one. Recording the event starts no cycle, changes no due decision and adds no wake item to any brief. `orbit resident show <mandate> --json` reports the total count and the 10 most recent would-wake events with their items under `would_wake`.

A few days of that record beside the hourly cycles answer three questions before the rule is switched on:

- how many wakes a day the rule gives per workspace;
- which hourly cycles acted on something the rule did not flag, which is the list of kinds or signals it is missing;
- how long conditions stand before clearing by themselves, which sets the hold.

## 9. Other homes for the trigger

| | A. The due check reads attention (this design) | B. An external watch process | C. Condition-triggered routines |
|---|---|---|---|
| What it is | Condition items in the wake digest | A long-running reader whose probes read attention and CI, and call `orbit resident control wake` on a new item | One routine per condition, a predicate over workspace state, whose action wakes the resident |
| Built today | The due check, the baseline, the floor, attention items with fingerprints | The `wake` control action, open to agents and runners | Predicates over task and workspace state ([condition-triggers](../condition-triggers/1_overview.md), phases 1 and 2) |
| To build | The items, the hold, the sweep | A process on the owner host and something to keep it alive | An action that wakes: a routine's action is a catalog job today. One definition per kind per workspace |
| Why it woke reaches the cycle | As wake items | As the wake's `--reason` text | As B |
| Cursor | The resident's checkpoint | The watcher's own memory of what it reported | The trigger's edge state |
| Tuning | Rights choose the kinds; a change to the mapping is an Orbit change | A probe is a script | A routine edit |
| Running parts | The clock tick | One more process | The clock tick |

A is chosen because the wake belongs with the cursor. B and C each keep a second record of what was already reported, and that record can disagree with the resident's checkpoint about an item the resident chose to leave. A also adds no process, in line with "Residents ride the clock: no resident daemon" ([resident-orchestrator/4_decisions.md](../resident-orchestrator/4_decisions.md#residents-ride-the-clock-no-resident-daemon)).

B keeps one advantage: a probe can read anything a shell can, so a signal Orbit does not model needs no Orbit release. That path stays open under A, because `orbit resident control wake` already exists. It is the right tool for signals Orbit cannot see, and the wrong one for signals Orbit already computes.

## 10. Surfaces

| Surface | Change |
|---|---|
| Configuration | `resident.seats`, `resident.shift_start`, `resident.default_rights`, `resident.keeper.enabled` |
| `orbit resident list` and `show` | The seat, and for a seat with no live mandate, why (between shifts, including a wait for the outgoing shift's handoff, paused, stopped) |
| `orbit resident control pause` and `resume` | Accept a seat as well as a mandate. Pausing a seat stops the keeper opening its next shift |
| `orbit resident digest` | One line per shift handoff |
| Dashboard Residents view | Seats as the top level. Each row names the workspace and shows the live shift's status and next wake, or why the seat is empty. Opening a seat shows that shift's existing controls and recent handoff checkpoints. A mandate with no seat stays in the list as before ([ORB-32071], built) |
| `orbit attention` | `resident_stalled` also covers a seat the keeper could not fill, including an opening awaiting its grant or audit |

## 11. The drain side

The standing-drain keeper is built and off by default, and enabling it is the operator's ([standing-drain/1_overview.md](../standing-drain/1_overview.md)). A resident cannot start a drain. One gap bears on running all day: the deploy hold of that design is not built, so after a deploy the drain keeper stays idle until someone starts a drain. A standing resident does not close that gap and should not: starting a drain stays an operator act.

## 12. Slices and verification

| # | Slice | Shows |
|---|---|---|
| 1 | The would-wake log ([ORB-32065], built) | Wakes a day the rule would give, beside the hourly cycles |
| 2 | Condition items and the hold ([ORB-32066], built); sweep ([ORB-32067], built) | Reaction time, and model minutes per seat per day |
| 3 | `resident.default_rights` ([ORB-32068], key & authority grant built; keeper shift opening is Slice 4) | A mandate opened with rights and no per-mandate decision |
| 4 | Seats and the keeper ([ORB-32069], built); dashboard seats view ([ORB-32071], built) | Days with no mandate opened by hand |
| 5 | The handoff to the next shift ([ORB-32070], built) | Days with no handoff reviewed by hand |

| Result | Check |
|---|---|
| A condition wakes its resident | A task the drain blocked in a covered workspace starts a cycle within the hold plus the floor, and the brief names the item |
| Drain churn does not | A run that fails and is retried successfully inside the hold starts no cycle |
| The checkpoint is the cursor | An item the resident checkpointed and left starts no second cycle until its fingerprint changes |
| Rights choose the kinds | A mandate without `merge` is not woken by `review_waiting` |
| The sweep runs | A sweep due alone starts a model cycle. When it coincides with the heartbeat, an unchanged watch baseline and complete qualifying attention read matching the last complete digest can record `unchanged`, if no other wake or skip guard applies. An incomplete, degraded, truncated or unresolved-workspace read starts a model cycle and keeps the last complete digest. Between sweeps an unchanged heartbeat starts none when its skip guards pass |
| The keeper grants only the key | With `resident.default_rights` empty, a keeper-opened shift is observe-only |
| Only the human widens the key | Adding a right to `resident.default_rights` from any caller other than the human at a terminal raises a `resident_authority` request and changes nothing (Orbit has no `orbit.config.set` MCP tool) |
| One mandate per seat | Opening a second mandate on a filled seat is refused |
| An interrupted opening is finished or reported | A tick that attaches the mandate and fails before the grant or audit does not publish a second mandate. A later tick finishes the same opening without repeating a landed grant, or `resident_stalled` names the incomplete shift. The keeper records the opening in its own `resident/keeper-opening.json` row, so a deadline narrowing that rewrites the mandate leaves it recognisable as that opening; a hand-opened mandate never carries the row |
| A stopped seat stays stopped | After `orbit resident control stop`, the keeper opens no shift until the seat is resumed |
| A routine handoff does not wait | A shift that ends at its deadline with no blocking request closes, and its notes are in the next shift's brief |

## 13. Concerns & Honest Limitations

- **A wake is only as good as attention.** A condition Orbit does not compute as an attention item wakes nobody until the sweep.
- **The right-to-kind mapping is limited to attention kinds.** It was verified against each right's tools in [ORB-32065], so no right wakes on an item its tools cannot act on, though conditions with no attention kind today (such as a new ordinary `proposed` task for `promote`) stay invisible until the sweep or a signal covers them.
- **Why each past model cycle started was not read.** The cycle counts in the overview come from the run store. The wake reasons on each checkpoint were not read, so this design cannot say how many past cycles the new rule would have started sooner, later or not at all. Slice 1 exists to answer that.
- **The starting cadence rests on simulation, not live condition cycles.** The 10/10/60/360-minute values were chosen from 128 `ws_orbit` `resident.wake.would` records across eight shifts and may still need tuning once live condition wakes run across seats.
- **Attention read at every tick has a cost** that is not sized. The projection is built for the dashboard, not for a per-tick read per mandate.
- **A daily handoff that nobody reads can hide drift.** The digest line is the only routine view of a shift. If shifts degrade slowly, nothing in this design notices. [Resident metrics](../resident-orchestrator/2_design.md#9-metrics-that-gate-widening) are the existing answer.
- **A seat can be empty.** Between shifts, or when a mandate stalls, the workspace has no resident. `resident_stalled` reports it.
- **Default rights remove a daily confirmation.** Today each mandate's rights pass in front of the human once. With the key, a mistake in it applies to every shift until someone reads the configuration.
- **One owner host.** A seat is a workspace its host owns. Seats on two hosts are two groups.

## Task References

- [ORB-32037] — wrote this design
- [ORB-32065] — built the would-wake log (`resident.wake.would`), `orbit resident show` reporting, cache-only `ci_red` due reads, and verified the §6 right-to-kind table against each right's tools
- [ORB-32067] — built `cadence.sweep_minutes`
- [ORB-32066] — built condition wakes (`attention:<kind>:<workspace>:<subject>` wake items in `wake_items`), the 10-minute hold (`since + 10m <= now`), single-read reuse across due, would-wake and sweep checks, and the 50-item severity-ordered `condition_items` brief projection with `condition_items_total` and `condition_items_omitted`
- [ORB-32068] — built `resident.default_rights` (`Vec<ResidentRight>`), caller-gated config widening via `resident_authority` on a `someday` holder task tagged `resident-default-rights`, revisioned witness state, and `grant_resident_authority_from_default_rights` (`via: default_rights` with `config_revision` and human author)
- [ORB-32069] — built `resident.seats`, `resident.shift_start` (default `"07:00"`), `resident.keeper.enabled`, `ResidentMandate.seat` with one-live-mandate-per-seat enforcement, the owner-clock shift keeper recording `resident.keeper.open`, seat `pause`/`resume` and human-stop persistence, `orbit resident list`/`show` seat reporting (including empty-seat reasons), and `resident_stalled` attention for unfilled seats
- [ORB-32070] — built shift handoff
- [ORB-32071] — built the Residents view with seats as the top level: workspace, live shift status and next wake or the empty-seat reason, the current shift's existing controls, recent handoff checkpoints, and unseated mandates listed as before
- [ORB-38938] — removed resident consensus in favour of the act route

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
