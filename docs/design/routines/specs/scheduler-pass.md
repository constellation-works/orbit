---
type: design
summary: "How a scheduler pass is timed, ordered and cut short so that no routine slot is lost to slow maintenance, and where the forecast and index repair go; slices 1, 3, 4 and 7 built, 2 measured, 5 and 6 not approved"
last_validated: 2026-12-28
title: Spec — Scheduler pass
owner: claude
status: Accepted
feature: routines
tags: [routines, scheduler, performance, spec]
related_features: [routines, auto-tasks, backlog-forecast, task-artifacts]
related_artifacts: [ORB-40365, ORB-40838, ORB-40855, ORB-40854, ORB-42507, ORB-14181, ORB-12237]
created_date: 2026-12-22
updated_date: 2026-12-28
---

# Spec: Scheduler pass

A pass of `orbit clock tick` evaluates cron routines first, because only they can lose a
slot. Everything else is done in turns, one workspace at a time. No turn starts once the
pass is old enough to endanger the next slot, and the next pass resumes at the workspace
that was due. Every pass prints where its time went.

**Approval.** The operator approved slices 1 to 4 of the [build split](#7-build-split) on
2026-12-22 and slice 7 on 2026-12-28, for the steps `routines` and `blocked_recovery` only.
Both are recorded on [ORB-40365]. Slices 5 and 6 are not approved; they are looked at again
if a pass defers a workspace.

Built are slice 1, the timing line in §1 [ORB-40838], slice 3, the forecast run in §4
[ORB-40855], slice 4, the index repair in §5 [ORB-40854], and slice 7, the
[fixed cost of two steps](#8-the-fixed-cost-of-two-steps) [ORB-42507]. Slice 2 is measured.
Nothing else here is built. Statements about current behavior in §2 to §6 were checked at
`cc55a9dd65`, before slices 3, 4 and 7.

## Why This Exists

Measured from the scheduler's own log on one Linux host with 14 owner workspaces, 116
routines and 374 auto-tasks, over 5,100 passes from 2026-12-19 to 2026-12-22 (v0.62.0 at
the end).

| Passes | Count | CPU, median | Wall time, median | Peak memory, median |
|---|---|---|---|---|
| All | 5,100 | 17 s | 27 s | 277 MB |
| Peak memory over 1.2 GB, a sign of a forecast | 160 | 40 s | 57 s | 1,741 MB |
| 120 s or longer | 66 | 23 s | 182 s | 819 MB |

- **Long passes lose slots.** A slot stays natural for two clock intervals, 120 s by
  default. If no pass starts in that time, `missed_run: skip` records the slot as skipped.
  Of 92 slots skipped in these four days, 19 fell in the gap behind a long pass. The other 73
  are today's rules at work: 66 belong to one routine that was off for almost six days and
  got a skip row for each missed slot when it came back, 3 to workspaces whose configuration
  did not load, and 4 to a stopped clock.
- **Long passes wait.** CPU is 16% of their wall time. Only 18 of the 66 look like forecast
  passes, so moving the forecast is not enough.
- **One wait is known.** Lock holds over 2 s explain 2,283 s of the 13,256 s that those 66
  passes took. Of that, 1,482 s went to deleting the reader's own record beside the lock, a
  single small file. Why this is slow, and what the rest waits for, is not known.
- **The order cannot be fair.** Every pass visits workspaces in registry order and runs one
  phase over all of them before the next. A cut always hits the same workspaces and phases.

## 1. The Timing Line

In table and plain modes, every pass prints one line on standard output as it ends, whatever
else it reports; the machine modes differ (see JSON below). An example with invented numbers:

```text
clock tick timing: 164.2s wall, 13.3s cpu, 0.4s lock wait, 71.0s lock records; 3 deferred; slowest workspace orbit 38.2s; slowest step auto_tasks in orbit 21.4s; steps wall/cpu: discovery 1.9/0.8, routines 9.8/3.1, auto_tasks 60.3/4.0, ..., other 0.3/0.1
```

- **Why standard output.** The default log filter is `warn` for both standard error and the
  JSONL feed, so an info event would never be seen. The output already reaches the journal on
  Linux and `sweep.log` on macOS.
- **Steps.** Each existing step has a fixed name, including discovery, routine collection and
  the settling of open fires.
  Steps under 0.1 s are added up as `other`. The line stays under 1 KB, or about 1 MB a day.
- **CPU** is the growth of `getrusage` for the process and its reaped children. The gap
  between wall and CPU shows which step waits.
- **Lock wait** comes from the existing `lock_wait::measure`. **Lock records** is the time
  spent creating and deleting holder records, counted the same way.
- **JSON.** `clock tick --json` carries the same data as `timing`, and each routine row gains
  `elapsed_ms`. The slowest workspace includes its routines. A pass that fails before it has a
  report, in `json` or `ndjson` mode, writes nothing to standard output, so it prints no line;
  its error is one JSON object on standard error. A pass that exits 1 with a report keeps the
  report on standard output and writes no error object.
- **Limit.** A pass that systemd kills prints nothing. The existing "still waiting" lock
  warning is then the only trace.

The shared walk (`each_workspace_in_tick`) measures most steps; the rest are measured where
they are called. Nothing else changes, so this lands first and alone.

## 2. The Order of a Pass

| Part | Contents | May be deferred |
|---|---|---|
| Start | Discovery, collection, clock environment, expiry of resident mandates, host shutdown check | No |
| Cron routines | Settling open fires, then every cron routine of every workspace | Only by the five-minute deadline |
| Host step | Provider usage refresh | Only by the five-minute deadline |
| Workspace turns | For one workspace: settlement and landing, delivery and state routines, auto-tasks, then keepers, recovery, the forecast check and baseline holds, in today's order | Yes |

Mandate expiry stays ahead of routines because it decides whether a resident cycle may
start. During a shutdown hold, the turns run only the steps that run under a hold today. A
replica checkout takes its turn with the steps it has today.

A pass that is cut now leaves whole workspaces for later, not some phases of all of them. In
exchange, a settlement can reach another workspace's state routine or notice one pass later.

**Settling open fires** reads one run per open fire, normally at most one per routine, and
checks the five-minute deadline between two of them. One that waits on a slow workspace still
delays every cron routine behind it. It is therefore a step of its own in the timing line,
and section 7 says what to do if it proves slow.

**The provider usage refresh** runs in every pass, also when the cron routines took longer
than the turn limit, so it cannot starve. It stays small: one read per account at most every
five minutes, with a time limit of 5 s.

**Turn limit.** No new turn starts once the pass is older than one and a half clock
intervals on Linux and half an interval on macOS: 90 s and 30 s by default. Section 6 gives
the reason for the difference. `orbit-clock` supplies the limit, because it owns both units.
A turn that has started runs to its end or to the five-minute deadline. At least one turn
starts in every pass that is still within that deadline. Being deferred by the turn limit is
normal: it is counted in the timing line and does not make the pass exit nonzero. In these
four days on Linux, 113 passes (2.2%) were older than 90 s.

## 3. Deferred Workspaces

What is due stays where it is recorded now: routine and auto-task cursors, automation
checkpoints and task state. The scheduler adds one hint, the workspace whose turn comes next.

- **Format:** `state/sweep-resume.json` under the global root, holding one workspace ID. It
  is written under the sweep lock with `atomic_write_text_volatile`, which does not wait for
  the disk.
- **Written when a turn starts,** naming the next workspace in registry order, whether or not
  that one is open now. If it opens before the next pass, it keeps its place. A killed pass or
  a hanging workspace cannot hold back the others.
- **Read once per pass.** Both the cron routines and the turns start at that workspace and
  wrap around. If the five-minute deadline cuts the cron routines, the hint names the first
  workspace that was not evaluated.
- **Named workspace not open in this pass,** because it is inactive or failed to load: start
  at the next one in registry order that is open. The hint never waits for a workspace.
- **Missing, unreadable or no longer registered:** start at the first workspace. Only the
  order changes.
- **Shutdown hold:** the hint moves as usual. Work the hold kept back is still due in its own
  record and gets its turn once the hold ends.
- **A dry run or a pass limited to one workspace** neither reads nor writes it.

A list of deferred workspaces was rejected: it is a second record of what is due, and a
killed pass never writes it. Starting at a workspace chosen by the clock needs no file but
does not put deferred workspaces first. Ordering by the oldest cursor covers only routines.

## 4. The Hourly Forecast

The pass checks only whether the hourly slot is due, as now. It then submits one detached
run of a new one-step job that computes and stores the forecast, following
`run_baseline_hold_tick`.

- A pass starts at most one forecast run, and none while one is live on the host. One
  forecast can use 1.8 GB.
- A workspace is due when it has open work, no forecast stored in the last hour and no
  forecast run submitted in the last hour. The run history supplies the last fact, so a
  failing forecast is retried hourly, not every minute.
- The store's transaction still refuses a second forecast for the same hour.
- Only an owner submits forecasts, as now; a follower never does. A host with a paused clock
  has no passes and submits none, but reading the forecast still fills a free hour.
- The pass submits none during a shutdown hold. A run that is already live is not stopped by
  the hold; if the shutdown kills it, only that hour's forecast is missing.

This adds about 300 runs a day on the measured host, which has 1,200 to 3,000 today.

## 5. An Index Repair That Cannot Succeed

**Built** [ORB-40854]. The next paragraph describes the behavior before it.

A task index rebuild is refused as a whole when one relation names a missing task whose ID
prefix is known locally. Reads then scan every bundle. The gate that stops repeated attempts
[ORB-14181] lives in memory, and every pass is a new process, so every pass tries again.

**The rebuild accepts such a relation and indexes it as written.** The index becomes
complete, reads stop scanning, and the pass has nothing left to repair.

- **Readers already cope.** Relations to an unknown prefix are indexed this way today, and
  the table has no foreign key. The parent filter compares IDs, the cycle walk finds no
  further edge, and the defect query uses a left join.
- **Reported in one place.** `orbit doctor` already lists each missing target from the task
  files. Its text no longer says that reads are slow.
- **Every rebuild path changes together.** The check leaves `validate_replacement_relations`,
  which serves the whole-workspace rebuild and `replace_task_indexes`. `orbit task reindex`
  then stops failing on such a relation, and an edit of other fields on that task updates its
  index row instead of leaving it stale.
- **Writes stay strict.** Creating or editing a relation to a missing task is refused as
  now, and import keeps its own check before writing.
- **Restore has its own check.** It preflights relations before it moves or registers
  anything, so a refused restore changes nothing and a rollback no longer fails on a
  missing target that was there before. The preflight covers only the bundles the restore
  will add — an identical retry preflights nothing that is already present, and nothing
  at all when no bundle is left to add — and it refuses only an unresolved target under a
  known prefix (one this registry has issued, or one a bundle being added carries). A
  foreign-prefix target may dangle and is indexed as written, and a missing target on a
  task already in the destination is not the restore's to refuse.
- **A cycle is still refused.** A missing target only leaves a relation without an answer. A
  cycle makes every answer about order wrong, and the check on later writes assumes that the
  stored relations have none. Deleting a task cannot create one.
- **The gate stays** for a busy store, a cycle and other failures.

Saving the gate's memory on disk was rejected. It adds a record that can go stale, and reads
would still scan.

## 6. Proof

**No routine fires twice.** `record_fire_intent` inserts the fire and moves the cursor in one
transaction, and `UNIQUE(routine_name, slot, attempt)` refuses a second one. Neither depends
on the order, the pass or the hint. If a pass dies between the intent and the dispatch, the
intent is closed as an error and is not fired again, as now. Delivery and state routines
keep their checkpoints. Auto-tasks keep their cursor lock.

**No slot is lost to deferred work.** The cursor moves only when a slot is fired or recorded
as skipped, so a deferred routine keeps its slot. A pass judges what is due by the time it
started, so a slot that comes due during a pass is left to the next one. That pass must start
within two intervals of the slot. How long the current pass may take for that depends on when
the platform starts the next one. At the default interval of 60 s:

| | Linux, systemd | macOS, launchd |
|---|---|---|
| Unit setting | `OnUnitActiveSec=60s`, `AccuracySec=5s` | `StartInterval` 60 |
| Next pass starts | When a pass over 60 s ends, at most 5 s later | 60 s after the last one ends |
| Measured | Within 0.01 s after 225 passes over 65 s | 60 s after the end, within 0.2 s, for 7 passes of 1 to 14 s |
| A pass must end within | 115 s | 60 s |
| Turn limit | 90 s | 30 s |
| Left for the last turn | 25 s | 30 s |

The launchd manual says only that an interval which falls in a running job is missed. No macOS
pass over 60 s was observed, so slice 6 checks one before it relies on this column.

This is not an absolute guarantee: a cron part or a single turn that runs longer still loses
a `skip` slot. The slot is then recorded as skipped under today's rule, never dropped
silently, and the timing line names the step. On macOS, any pass over 60 s already risks this
today.

| Test | Shows |
|---|---|
| Two passes in a row, the first cut by the turn limit | The deferred workspace is served first; nothing is served twice before everything is served once |
| A slow turn in one workspace, and a `skip` routine due in another | The routine fires for its slot in the next pass |
| A turn that ends its pass abruptly | The next pass starts at the workspace after it |
| The turn limit for each platform's unit, at 60 s and 300 s | It follows the interval and the platform |
| `skip` and `catch_up_once` across a deferral | One natural fire, or one make-up fire |
| Two passes with one missing relation target | The second pass reads no bundle in full |
| A due forecast | The pass submits one run, computes nothing, and submits no second one |

The existing sweep tests pass unchanged. The store tests that use a missing target as their
example of a refused rebuild need another cause, such as a relation cycle.

## 7. Build Split

Each slice lands by itself.

| Slice | Contents | Needs | Approval |
|---|---|---|---|
| 1 | Timing line and `timing` in JSON | — | Approved; built [ORB-40838] |
| 2 | One quiet and one busy hour of scheduled passes measured on the same host, recorded on [ORB-40365] | 1, released | Approved; measured [ORB-40365] |
| 3 | Forecast in its own run | 1 | Approved; built [ORB-40855] |
| 4 | Index accepts a missing target | 1 | Approved; built [ORB-40854] |
| 5 | Cron routines first, then workspace turns, without a turn limit | 2 | Not approved; looked at again if a pass defers a workspace |
| 6 | Turn limit and resume hint | 5 | Not approved; looked at again if a pass defers a workspace |
| 7 | The largest remaining cost that slice 2 shows: the fixed work of `routines` and `blocked_recovery` | 2 | Approved for these two steps; built [ORB-42507] |

Slices 1, 5 and 6 update [orbit-clock](../../../architecture/orbit-clock.md) and
[RB-10](../../../runbooks/RB-10-health-checks.md). Slice 3 updates the forecast design.
Slice 4 updates RB-10, [task bundles](../../task-artifacts/specs/task-bundle-v2.md) and
[state compatibility](../../state-compatibility/2_design.md).

**How slice 2 gets its data.** The scheduled pass prints the timing line only once a release
with slice 1 is installed, and the operator decides when that is. Slices 3 and 4 do not wait
for it. A dry pass of a built binary, `orbit clock tick --dry-run`, gives a partial answer
sooner:

- It shows discovery, collection and the evaluation of routines and auto-tasks, with their
  CPU. That may already explain most of an ordinary pass.
- It does not show maintenance, settling, submissions or the forecast, which a dry pass
  leaves out. It says little about long passes, which depend on the load of the moment.
- It must be built from the installed release plus slice 1. A build of `agent-main` can carry
  a newer store schema and would migrate the live store.
- It holds the sweep lock while it runs, so the scheduled pass stands aside. Run it on a quiet
  host and not close to a slot.

**What slice 2 could change**

| If the long passes spend their time in | Then |
|---|---|
| Turns | Slices 5 and 6 as written |
| Lock records | Slice 7 comes before 5: keep one record per process and lock, not one per read |
| Settling open fires | Before the cron routines, settle only the fires of routines with a due slot or a retry; settle the rest in the turns |
| Other cron work | Slices 5 and 6 cannot save the slot. Find that step first |
| Discovery | Open a workspace only when its turn comes, in place of all at the start |
| One turn longer than the time left for it | Lower the turn limit, or split that turn's slowest step |

**What slice 2 showed.** 420 scheduled passes on one host, 2026-12-24 15:30 to 23:03 local
time. The median pass used 19.6 s CPU and 31 s wall, also with nothing due.

| Step | CPU, median |
|---|---|
| `routines` | 6.1 s |
| `blocked_recovery` | 4.2 s |
| `auto_tasks` | 2.6 s |
| `external_merges` | 2.2 s |
| `mandate_expiry` | 1.5 s |
| Each other step | Under 1 s |

This is fixed work, repeated for every workspace in every pass. The target of 5 s CPU for a
pass with nothing due is not promised: slice 7 covers two of these steps, and the others
still read every task.

## 8. The Fixed Cost of Two Steps

**Built** [ORB-42507]. `routines` and `blocked_recovery` read what can still change, not what
is finished. What a pass decides, and when, stays as it was.

- **Open tasks.** Both steps check the index only against the files of tasks whose indexed
  status is open. A status, decision or blocked listing never needs the others.
- **Blocked tasks** are read once per pass and shared between the recheck and the recovery
  decision, and read again before dispatch only when the recheck settled a task (or failed),
  or when settling an undecided recovery run recorded a decision. Each settlement still reads
  its task under the write lock.
- **Recovery runs** are read only when a blocked episode has no decision yet. Leftover
  checkouts are found by walking the checkouts on disk.
- **The breaker** reads the three newest fires of a routine, and twenty only when skipped
  fires among them leave the streak undecided. For a state, delivery or condition routine it
  looks only among the 200 newest runs of the job.
- **The preparation branch** is fetched once per pass, checkout and branch, not once per state
  routine. A failed fetch still falls back to the local head.

**Limits.**

- A task whose reopening did not reach the index stays invisible to these two steps until a
  listing of all tasks repairs the row. Other steps of the same pass make one.
- The breaker of a state, delivery or condition routine no longer sees a run once 200 newer
  runs of the same job exist. A routine that fails rarely on a job which other triggers use
  often may therefore not trip.

## Task References

- [ORB-12237] — combined routine and auto-task evaluation in one host pass.
- [ORB-14181] — reported missing relation targets and limited failed index repairs within a process.
- [ORB-40365] — asks for a cheap pass with nothing due and for deferred workspaces to go first.
- [ORB-40838] — built slice 1: the timing line on every pass and `timing` in `clock tick --json`.
- [ORB-40855] — built slice 3: the hourly forecast in a run of its own.
- [ORB-40854] — built slice 4: an index rebuild accepts a relation to a missing task.
- [ORB-42507] — built slice 7: `routines` and `blocked_recovery` no longer read finished tasks and runs.
