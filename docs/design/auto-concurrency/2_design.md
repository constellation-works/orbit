---
title: Auto-concurrency — Design
type: design
owner: claude
created_date: 2026-10-11
updated_date: 2026-12-28
last_validated: 2026-11-04
status: Draft
feature: auto-concurrency
doc_role: design
summary: Shipped mechanism for predictive admission — per-task CPU and memory sampling from Linux worker scopes and the macOS process tree, resource profiles per workspace, work class and complexity, a host-wide load forecast with admission reservations, gap-fit admission under the existing throttle, and a shadow-first rollout.
tags: [auto-concurrency, drain, capacity, admission]
paths: ["crates/orbit-core/src/app/run/pipeline/worker/scope.rs", "crates/orbit-core/src/app/run/pipeline/worker/usage/sampler.rs", "crates/orbit-core/src/app/run/pipeline/worker/class_capture.rs", "crates/orbit-core/src/unit/admission/auto_admission.rs", "crates/orbit-core/src/unit/admission/gap_fit.rs", "crates/orbit-core/src/unit/workspace_auto/classify/**", "crates/orbit-core/src/unit/workspace_auto/limiter.rs", "crates/orbit-core/src/unit/pull_drain/refill/**", "crates/orbit-runtime/src/host/resource/**", "crates/orbit-store/src/repository/admission_load.rs", "crates/orbit-config/src/registry/settings/machine.rs", "crates/orbit-core/src/unit/distributed/work_fit.rs", "crates/orbit-store/src/contract/task/coordination/admission.rs"]
related_features: [auto-concurrency, distributed-drain]
related_artifacts: [ORB-15757, ORB-15774]
---

# Auto-concurrency — Design

> **Status: Shipped design; rollout steps 1 (Record, §2) and 2 (Profiles
> report, §3) are implemented, and so are the load forecast (§4), the host
> admission lock (§5.2), local-drain steps 3 and 4 (Shadow and Enforce),
> and pull-drain admission (§6). Local drains implement gap fit (§5.1) and
> the starvation guard (§5.3), and record each pass's forecast for the
> accuracy report (§8). macOS records the same minutes from the worker's
> process tree (rollout step 5).** §1 describes today's code and cites it,
> with `mode = off` still the default. §2 describes the recording that ships,
> §3 the profiles `orbit run profiles` reports, §4 and §5 the forecast and
> local admission, §6 pull admission, the `drain_last_pass`, `orbit run show`,
> `orbit run readiness` and `orbit run profiles --accuracy` rows of §7 the
> record and diagnostics a local pass exposes, and §8.1 the accuracy report.
> The per-drain mode controls of §7 are implemented. The dashboard Drain card
> shows that recorded forecast; its curves against measured load remain proposed.

This doc covers what admission does today (§1) and the shipped mechanism:

- sampling each task's resource use (§2);
- profiles (§3) and the load forecast (§4);
- the admission rule (§5) and pull drains (§6);
- surfaces (§7) and rollout (§8).

Open directions are in [3_vision.md](./3_vision.md), and the standing rules in
[4_decisions.md](./4_decisions.md).

## 1. Today

**Ceiling.** Each drain carries `max_active_leaf_runs`. It defaults to 5,
with a minimum of 1 and no maximum
(`crates/orbit-core/assets/jobs/workspace_auto_pipeline.yaml`). An operator
changes it live through one of two paths. The standalone resize path,
`orbit run concurrency <run> --set N` and the `orbit_workflow` action `auto`
resize action, calls `set_drain_worker_limit`
(`crates/orbit-core/src/app/run/record/worker_limit.rs`), which checks liveness
and writes the ceiling in its own transaction. The combined extension path,
`orbit run extend <run> --for <window> --concurrency N`, calls
`extend_drain_window`
(`crates/orbit-core/src/app/run/record/window_extension.rs`). That path writes
the new deadline and the new ceiling in one transaction, so they commit together
or not at all. The ceiling is validated before the transaction opens, so a
refused ceiling refuses the whole extension. The resize is audited under the
extension's request id. Lowering it only stops new admission; nothing is
cancelled.

**Occupancy is per workspace.** `occupancy()`
(`crates/orbit-runtime/src/stored/job_runs/pull.rs`) counts the
workspace's live leaves, including explicit `orbit run ship` deliveries.
Every occupancy query filters on `workspace_id`. No limit spans workspaces:
two workspaces draining on one host each take their full ceiling.

**Admission.** Each pass of `classify_workspace_auto_tasks`
(`workspace_auto/classify/`) does three things:

1. It computes free slots as the ceiling minus occupancy.
2. It applies the resource gate.
3. It walks the candidates in priority and age order through
   `select_admissions` (`admission/auto_admission.rs`), which adds each
   candidate to the wave unless it conflicts with a task already admitted.

A pass that dispatched re-lists at once. An idle pass sleeps 30 s when work is
waiting or the host is throttled, and 60 s otherwise. A pull drain instead
requests one claim per free slot from the owner, and the owner chooses the
task (`pull_drain/refill/request.rs`, `pull_drain/drain/refill_pass.rs`).

**The reactive guard.** The resource throttle (`runtime/host/resource/`)
samples host CPU, memory, disk and, on Linux, I/O every 5 s while admission is
being consulted, and stops 300 s after the last consult.

- **Hold.** It holds admission once a resource stays at or above its high
  mark for 10 s, and releases below the resume mark. A local drain may still
  admit eligible CPU-light tasks while CPU alone is held and reserved slots
  remain; memory, disk and I/O pressure hold them too. Pull drains do not use
  this CPU-light budget and request no new claims while throttled.
- **CPU-only pressure.** A local drain may still admit up to
  the remaining budget of two reserved slots for eligible CPU-light tasks
  (`admission/cpu_light.rs`).
- **Fail open.** Unknown readings never hold.
- **Shared state.** Every drain on the host reads one shared state file,
  `<global>/cache/host-resource-pressure.json`. It holds hysteresis state, not
  a time series. History is keyed by resource and its high/resume threshold
  pair: workspace throttle overrides affect that workspace's admission,
  while identical thresholds share sustain windows and holds. The schema-1
  envelope remains readable by older binaries, whose resource-only lookups
  start fresh; matching legacy history is carried forward on upgrade.

**Per-task resource accounting.** On Linux, a detached worker gets its own
transient systemd user scope, `orbit-worker-<run_id>-<nonce>.scope`
(`app/run/pipeline/worker/scope.rs`), when containment is enabled and the
cached scope-availability probe succeeds. `machine.worker_containment`
defaults to `warn`: `off` launches without a scope, and `warn` falls back to an
unscoped worker with a warning when the probe fails. A successful probe selects
the scoped launcher; if its later worker-specific request fails, Orbit reports
a worker startup failure and does not retry unscoped. `strict` (or
`--strict-worker-containment`) refuses to launch when the probe reports no
scope. Orbit reads the scope's `memory.events` and `pids.events` to tell a limit
breach from other failures. A Linux worker locates its own scope
(`WorkerScopeCgroup::of_current_process`) and records its CPU and memory per
minute (§2); without a scope, it starts no sampler and contributes no per-task
scope samples. For a live run with a recorded sample, forecast-enabled
admission uses its newest minute as current CPU and memory use, summed across
the delivery's live runs; local gap-fit and pull-drain work-fit consult that
forecast (§§4–6). macOS has no worker scopes and samples CPU and memory from the
worker's process tree instead (§2); strict containment refuses its launches
because no systemd scope is available.

**No-diff work skips workspace validation.** Owner-run pipelines skip
validation for a `no-diff-expected` task with a clean tree:
`task_pr_pipeline.yaml` gates its `validate` step on
`skipped_no_diff_expected`. The claimed pipeline takes a separate
`validate_no_diff` path, which runs no required workspace command or replay
of a sandbox-deferred gate. Both routes may still run commands required by
the task's own brief, such as product checks for a QA sweep. The implementer
instructions also exempt this tag from workspace gates. These claimed-route
and instruction changes address [ORB-15764] and [ORB-15765]. The CPU-light
admission rule excludes build-heavy QA sweeps declared by
`auto_task_builds_by_design` [ORB-15766].

**History.** Each host keeps one SQLite database, `~/.orbit/orbit.db`, shared
by its workspaces. The `job_runs` table holds each run's start, end and host.
The task id is in `input_json`, and complexity is in the task index. The
`run_resource_minutes` and `host_resource_minutes` tables hold per-minute
CPU and memory history, kept by count as well as age (§2).

## 2. Sampling each task

A worker samples **its own** scope, so attribution is exact and no central
sampler is needed.

Implemented in `app/run/pipeline/worker/usage/sampler.rs` (minute
aggregator) and `worker/usage/tree.rs` (macOS process tree), with the work
class in `worker/class_capture.rs`, the host reads in
`runtime/host/resource/usage.rs`, and the macOS walk in
`orbit-common/src/process/ancestry.rs`.

- **What.** Every 5 s, a background thread in a delivery run's worker reads
  its scope's `cpu.stat` `usage_usec` and memory. CPU is measured in cores
  (CPU time over wall time).
- **Memory is non-reclaimable bytes:** `memory.current − file + shmem` from
  `memory.stat`. `memory.current` also counts page cache charged to the
  scope, which the kernel can drop. `file` includes tmpfs and shared memory,
  which it cannot, so `shmem` is added back; box tests use tmpfs. Live
  dk-server-1 scopes on 2026-10-12 had 25–68% of `memory.current` in `file`:
  across 8 scopes `memory.current` summed to 25.7 GB against 15.5 GB of anon
  on a 27 GB host.
- **Granularity.** Samples are aggregated per minute since the worker
  started: mean cores and maximum memory for that minute. Maximum, because a
  rustc or linker peak that lasts a few seconds is what triggers the OOM
  killer. A minute is written as soon as it ends, and the last, partial
  minute when the run ends. CPU counter deltas belong to the interval between
  readings, and are credited before completed minutes are written. An interval
  crossing one or more boundaries is split proportionally by wall time,
  conserving its total CPU time; intra-interval activity is not observable.
  Memory and sample counts remain point readings in the minute containing
  their timestamp, so a minute crossed without a reading has no memory peak
  observation and zero samples.
- **Storage.** Each minute is a row of `run_resource_minutes` in `orbit.db`,
  keyed by workspace, run id and minute index. It also carries the task id,
  the minute's start, the delivery's admission time, work class, complexity
  and a `resumed` marker. A worker that restarts a run continues after the
  minutes already recorded. The newest minute is also how admission learns
  each running task's current use (§4).
- **Work class, once per delivery.** The first submission of a delivery
  pipeline that names one task records its class (§3.1), complexity and
  admission time under the run input's `resource_class` key; every child run
  of the delivery naming the same task inherits it, so a tag edit mid-delivery
  changes nothing. A fresh submission always recaptures it. A claimed leaf is
  created by the pull store, so its worker captures the class at start, from
  the local task and the receipt's complexity.
- **One delivery, several runs.** A local delivery is a chain of runs:
  `task_auto_pipeline`, then `task_gate_pipeline`, then `task_pr_pipeline`. A
  pull delivery is one `task_claimed_pr_pipeline`. Each run samples itself.
  A delivery's series is the per-minute sum over all runs of that task.
  Minutes are counted from the moment the drain admitted it, which is the
  admitted run's `created_at`.
- **Exclusions.** Resumed or retried deliveries restart their clock part way
  through, so they are kept out of profiles. They still count toward the
  current load. Rows are marked `resumed` for a resume or replay submission,
  a retry run, an adopted run, a run resuming checkpoints or a carried
  candidate (`resume_candidate`, `claim_repair`), and a run an earlier worker
  already sampled.
- **Retention.** Rows past 30 days are pruned, whatever
  `retention.runs_days` says, except what the count-based readers still
  need. A run minute stays while its delivery is among the newest
  200 deliveries of its (workspace, work class,
  complexity) key. An admission forecast stays while it is among the newest
  10,000, and a host minute while it is no older than the oldest kept
  forecast's minute. A month with no deliveries therefore leaves the
  profiles and the accuracy report as they were. `orbit gc runs --apply`,
  and so the `store-gc` routine, prunes them host-wide and reports the
  count it kept (`kept_newest`).
- **Crew model and version.** Each run minute records the crew model the
  run was assembled for and the Orbit version that sampled it
  (`crew_model`, `orbit_version`, migration v68). Older minutes have
  neither; a minute without a crew model reads the run's
  `job_runs.crew_model`. Profiles key on the crew model; the version is
  for reference only.
- **macOS process tree.** macOS has no scopes. Every 5 s the worker sums
  its own process tree and the orphans it adopts below (`SessionTree` and
  `TreeCpuAccount` in `ancestry.rs`). A process's total is its own CPU plus the CPU of the
  children it has waited for (`ri_child_user_time` and
  `ri_child_system_time`, which carry what those children had reaped in
  turn). CPU time is the non-negative growth of the total of each process
  seen in both samples, plus the whole total of a process that appeared
  since the previous sample. A short-lived compiler, linker or test process
  that starts and is reaped between samples is charged through its parent's
  reaped total. One a sample saw alive arrives in its parent's reaped total
  too, so each process that left the tree is looked up again by pid and
  start time. If it is gone, it exited: its last observed total becomes owed
  by the member that listed it, or, when that member exited as well, by the
  nearest ancestor still in the tree, since a reaped process's total carries
  what it had reaped. Growth of the owing member's reaped total pays the
  debt instead of being charged, so the sampled child is counted once and a
  reap that lands samples later (the walk reads a parent before its
  children) is still matched. If it is alive under the same parent, the walk
  missed it and it stays tracked. If it is alive under another parent, it
  was reparented away: its last CPU total stays tracked without a parent or
  debt. If a later sample adopts it as an orphan after a missed snapshot,
  only growth since that total is charged, so its lifetime is not charged
  twice. No CPU is charged while it is absent from the snapshots. An exited
  process nobody has waited for stays listed and
  readable as a zombie, so one that left the walk was reaped before the walk
  reached it, and a reap by its owner shows in the owner's reaped total in
  that sample or at the owner's next sighting. A debt settles only at those
  two sightings, and whatever is left is dropped. Each climb restarts the
  window, so a nested reap that lands a sample later one level up is still
  matched. Some debts are never paid, because the descendant was reaped
  outside the tree: its parent exited without waiting for it (a tool timeout
  kills a build, the shell under the agent dies and the agent reaps it, and
  `launchd` reaps the build; or a dropped child handle whose parent exits
  after it), its parent sets `SA_NOCLDWAIT`, or it was reparented and exited
  within one interval. Until the window closes, such a debt absorbs the
  owner's unrelated reaped growth, so the tree undercounts by at most that
  growth over two sightings, and never by more than the debt.
  The first sample is a baseline, so a worker's lifetime before that does
  not land in the first minute. Each process is charged only
  when its start time and parent read the same before and after its usage
  read, and while the parent that listed it still has the same start time.
  A reused or reparented pid is left out of that sample. Memory is the sum of
  `ri_phys_footprint` (`proc_pid_rusage`), the non-reclaimable footprint, not
  resident size: resident size counts file-backed and shared pages and would
  overstate the tree the way `memory.current` does. A tree that cannot be
  read (a sandbox denial, for example) skips that sample and leaves the
  worker's run outcome unchanged.
- **macOS orphans.** Parent links lose a descendant once launchd adopts it:
  a build still running after the tool shell that started it exits, or a
  compile server a short-lived client started. Such an orphan keeps its
  session, since `setsid` is the only way out of one and no process can join
  one. The worker calls `setsid` at spawn, and an agent's tool shell starts
  its own session inside the tree, so each sample also walks launchd's
  children in a session that the root or a sampled member leads
  (`SessionTree` in `ancestry.rs`), with their descendants. An adopted
  orphan has no parent in the sample, so its growth is charged and its exit
  creates no debt. A session stays owned while a sample finds one of its
  members, so an orphan whose session leader has exited is still adopted;
  macOS allocates pids in order and never reuses a live session's id.
  Minutes sampled this way carry `macos-mach-ns-v3` (§3.3).
- **Measured macOS attribution.** `native_tree_attributes_a_build_like_workload`
  (§8) runs a workload under a re-executed worker that leads its own
  session and samples every 5 s: three wrapper-plus-compiler jobs, a 0.2 s
  client whose compile server outlives it, and a shell that exits under a
  2 s build. Each workload process reports its own `getrusage` CPU. Four
  runs on the 14-core Mac (2026-10-18) gave 19.2 CPU-s of workload; the
  session tree recorded 17.2 (89.6%) and parent links alone 12.4 (64.5%).
  Parent links captured the tree-shaped build in full (12.4 of 12.4) and
  missed the server and the orphaned build; the session tree added the
  server (4.8 of 4.8). The 2 s orphan started and was reaped by launchd
  between two samples, so neither walk saw it. Host-wide non-idle CPU over
  the same 10 s was 70–96 CPU-s, because other deliveries were running; on a
  shared host it does not isolate what the workload caused outside its tree.
  The worker's tree misses:
  - an orphan's CPU after the last sample that saw it, since launchd reaps
    it, and an orphan that lives entirely between two samples;
  - a process that starts its own session after leaving the tree (a daemon
    that forks and calls `setsid`), everything it starts, and a session
    whose leader and members all ran between two samples;
  - work that system services do on a delivery's behalf, for example
    Spotlight indexing new files, code-signing and malware checks of each
    newly linked binary, file-system events, and kernel time for I/O and
    memory compression. These services are not in any worker's session,
    and many cannot be read at all: on this Mac, 276 of 742 processes
    refused `proc_pid_rusage` to a process running as the Orbit user;
  - Orbit work outside a delivery run's worker, such as the drain itself
    and runs of non-delivery jobs.

  Every one of these lands in the forecast's flat baseline (§4).
- **No scope, no samples, on Linux.** A Linux worker without a scope
  records nothing: containment disabled, or no user manager. That host stays
  on today's admission (§5.4) until it has samples.

Workers also keep a host series, `host_resource_minutes`, holding host CPU
and memory per wall-clock minute in the same units, using the shared
`runtime/host/resource/usage.rs` reader for history and forecast baselines.
Linux measures busy cores from `/proc/stat` tick deltas (excluding idle and
iowait, without double-counting guest), and `MemTotal − MemAvailable` bytes.
The reader resolves the proc root, opens the fixed `stat` and `meminfo` leaves
read-only without following leaf symlinks, and checks each opened descriptor is
a regular file before reading it with a 1 MiB bound. Injected fixture roots keep this
contract: a symlinked or non-regular leaf yields an unknown host sample.
It does not use `/proc/loadavg`, which the throttle reads by default: load counts the run queue and runs
far past 100% (load 36 on 15 cores at about 95% utilization on dk-server-1).
Each worker offers every wall-clock minute it observed whole, and the first
insert for that minute wins. Busy and total tick deltas are split across
wall-clock boundaries by the same elapsed-time rule as worker CPU, including
intervals spanning multiple minutes. The initial host minute is omitted unless
a preceding reading covers its beginning; the final partial minute is omitted.
Profiles do not need it. It is the forecast baseline's settled
minute (§4) and the ground truth for checking the forecast (§8).

On macOS the reader uses `host_statistics(HOST_CPU_LOAD_INFO)` for the
host-wide user, system, idle and nice tick counters. Each 32-bit counter's
wrapping delta is computed separately; busy is user + system + nice, and
utilization in cores is `busy_delta / total_delta × online_CPU_count`.
`sysconf(_SC_NPROCESSORS_ONLN)` supplies the actual online CPU count. No tick
advance means unknown CPU, not zero; a failed CPU, VM or capacity read means
an unknown host sample. The admission probe waits at least 1.1 seconds outside
the admission lock for its initial/recent baseline, crossing XNU's one-second
statistics cache. Worker history samples every five seconds and applies the
same tick deltas. A changed CPU count invalidates the interval.

Native memory is `hw.memsize − min(hw.memsize, (free_count + inactive_count)
× sysconf(_SC_PAGESIZE))`, in bytes, from `host_statistics64(HOST_VM_INFO64)`
and `sysctlbyname("hw.memsize")`. The kernel sets the returned count to the
`vm_statistics64` revision it filled, which can be shorter than userspace
`HOST_VM_INFO64_COUNT`; a successful count that covers `inactive_count` is a
real reading, and a failed call stays unknown. This is the throttle's existing
estimate of non-reclaimable physical memory: free includes speculative pages,
inactive is treated as reclaimable, and purgeable overlaps active/inactive so
is not subtracted again. Compressed physical storage remains in used memory; logical
uncompressed pages and swap are not added. This estimate is not Activity
Monitor's Memory Used or the sum of worker footprints. Both native users
release each acquired Mach host send right. See Apple's
[host statistics implementation](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/host.c)
and [VM statistics definition](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/vm_statistics.h).
Explicit injected proc roots still read only their fixture files on every OS;
a missing fixture never falls back to the live host.

## 3. Profiles

### 3.1 Work class

Complexity says how big a task is, not what kind of work it does. A review
or audit task reads and reports. It neither compiles nor runs tests. A code
change does both, and its size scales with complexity. Averaging the two
together would describe neither. Profiles are therefore keyed by **work
class** first:

| Work class | Derived from | Profile key |
|---|---|---|
| `auto-task:<template>` | the task's `auto-task:` tag | `(host, workspace, template)`; a recurring template does the same job every time, so complexity adds nothing |
| `no-diff` | the `no-diff-expected` tag | `(host, workspace, no-diff, complexity)` |
| `change` | everything else | `(host, workspace, change, complexity)` |

The template is the most specific key, so it wins. A template whose tasks
carry `no-diff-expected` falls back to `no-diff`, and any other template
falls back to `change`.

The class is read from the task's tags at admission and stored with the
delivery's samples, so a later tag edit does not move history between
profiles. A template's base class is not stored: it comes from whether the
newest delivery's task in the profile's window carries `no-diff-expected` in
the host's task index.

### 3.2 No-diff work should not build by default

The work class is a grouping key, not a promise about cost: a `no-diff`
profile is measured like any other. A no-diff task that compiles or runs
workspace tests outside its brief's requirements is a defect in the pipeline
or the task's instructions. It is not a cost to learn. Its profile makes the
defect visible. A task-specific product check, such as a QA sweep, remains
part of that task's workload.

`orbit run profiles` flags every `no-diff` profile, and every template
profile whose tasks are no-diff, that shows build-like load: more than one
core sustained for two minutes. It names the deliveries behind the flag.
With the claimed no-diff pipeline skipping workspace validation, a clean
claimed review should not create build-like load (§1). A no-diff delivery
that does sustain build-like load remains flagged. Templates that build by
design are exempt from the flag through one
declaration, `auto_task_builds_by_design` (`qa-sweep` and `qa-full-sweep`,
in `orbit-types/src/workflow/auto_task/definition.rs`), which the CPU-light
rule shares. The
existing CPU-light admission rule (`is_cpu_light` in
`admission/cpu_light.rs`) trusts no-diff-expected only together with an
auto-task tag. Its note: "an operator's claim about the diff, not about the
work". Profiles need no such trust, because they record what the work
actually used.

### 3.3 The profile

Worker minutes now carry nullable `cpu_accounting` provenance. New Linux
minutes use `linux-cgroup-v1`; new Mac minutes use `macos-mach-ns-v3`,
which adds orphans adopted through their session (§2) to the reaped
descendants that `macos-mach-ns-v2` already counted. Stored `v2` minutes
stay as they are and their deliveries stay eligible: they counted every
process in the tree the same way and only missed orphans.
The Mac sampler converts each process's own and reaped-children user plus
system Mach absolute ticks using the host's `mach_timebase_info` ratio, with
wide integer arithmetic, and combines them across samples as §2 describes.
An unavailable/zero timebase or a result beyond `u64` invalidates the
sample, preserving the unreadable-tree behavior. Mac minutes stamped
`macos-mach-ns-v1` counted only the own CPU of processes alive at a sample
and missed reaped descendants, under-measuring a building delivery several
times over, so profiles exclude their deliveries on every platform. Every
Mac delivery recorded before this change carries `macos-mach-ns-v1` or no
provenance, so the exclusion empties every Mac profile at upgrade: Mac
admission starts cold, as on a host without profiles (§5.4), and profiles
return only as `macos-mach-ns-v2` or later deliveries accumulate.
Apple's [fill_task_rusage implementation](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/bsd_kern.c)
copies task power totals into these counters; their units must not be assumed
to be nanoseconds. For example, a 125/3 host needs its actual ratio.

The bounded native calibrations live in the existing `orbit-common` test
binary and are ignored by recurring gates. Run the first explicitly with
`./scripts/build-budget.py -- cargo test -p orbit-common --lib process::tests::ancestry::native_cpu_time_agrees_with_getrusage -- --ignored --exact --nocapture`.
It isolates one process, targets 250 ms of single-thread wall time, and compares
the public tree's own CPU delta with `getrusage(RUSAGE_SELF)`. The documented
tolerance is 5% plus 5 ms for sequential readings, with at least 100 ms of CPU
work required. Its JSON output retains the actual timebase, raw tick delta,
corrected nanoseconds, reference delta and error.
`native_tree_cpu_counts_reaped_descendants_once`, run the same way, checks
reaped descendants: an isolated sampler samples its tree every 250 ms around
a child that runs 24 sequential grandchildren of about 100 ms each, then
around a 1 s child sampled alive at least twice. After each reap, the tree
CPU beyond the sampler's own must be within 10% plus 20 ms of
`getrusage(RUSAGE_CHILDREN)`. Its JSON output records both and the sample
counts.

The additive storage migration leaves every historical counter and its
nullable provenance unchanged. On Mac, profiles exclude the entire delivery
if any minute lacks recognized provenance, including otherwise valid sibling
runs. Unknown and superseded (`macos-mach-ns-v1`) provenance is excluded on
every platform; `macos-mach-ns-v2` stays eligible. Legacy unmarked
Linux minutes remain eligible on Linux because their cgroup units did not
change. This compatibility rule supports host-local history; importing
unmarked Mac history into a Linux store is unsupported. Raw minute reads
continue to expose excluded evidence. There is no backfill, historical
relabeling, or universal multiplier: old Mac timebases were not recorded,
so those deliveries age out under the existing retention and corrected
deliveries rebuild the profile window. Already recorded forecasts remain
historical evidence. This changes profile inputs only; admission mode and
the shadow rollout remain unchanged.

A **resource profile** for one key is built from that key's most recent
completed deliveries: the last 50 (fixed since [ORB-22808]), however old. Crew
model is a profile dimension, not a filter:

- Each delivery carries the crew model its runs named. A key has one
  **crew profile** per crew model, over the last 50 of that
  model's deliveries, and the key's own profile, the **union** over every
  crew model. Deliveries that recorded no crew model count only toward the
  union.
- Crews are drawn per complexity from weighted pools, so one key mixes
  models. An earlier rule (ORB-19199) kept only the deliveries of the
  newest delivery's crew model and Orbit version; a profile shrank to
  whichever crew finished last, and every release dropped it to
  `min_profile_deliveries`. That rule is retired (ORB-19264).
- The Orbit version is recorded on each delivery but never narrows a
  window: a routine release does not change what a delivery costs. Should
  a version ever need a reset, it is an explicit operator action, not a
  side effect of a version bump.
- A class-wide fallback profile (the fallback chain below) unions every
  delivery of its keys, across crew models.
- Each profile reports `delivery_count`, `crew_model` (the model a crew
  profile holds, `null` for a union) and `crews`: per crew model, the
  window's deliveries it ran (`deliveries`) and the size of its own crew
  profile of the key (`profile_deliveries`, `null` without one). The
  union's crew count is the length of `crews`. These replace the retired
  `regime`, `prior_regime_deliveries` and `excluded_prior_regime` fields of
  `GET /api/resource-profiles` and `orbit run profiles --json`, which are
  removed outright rather than kept for a release: their meaning no longer
  exists, and the Resources view, their only consumer, ships with the
  change.

**Which crew a lookup uses.** Step 0 of the fallback chain reads the crew
profile for the lookup's crew model while it has at least
`min_profile_deliveries`, then the union:

- Admission and the backlog forecast price a task by its assigned crew
  (`task.crew`, set when the crew is drawn at creation or repair), resolved
  to its model through the configured `[crews.*]`, which the runtime hands
  the profile set (`ProfileSet::crew_models`); the pure lookup never loads
  config. A task without an assigned crew runs `workflow.default_crew` or a
  later draw, and a crew name that is not configured has no model, so both
  take the union.
- A running delivery uses the crew model its run minutes recorded; before
  its first minute it takes the union.
- A reservation does not record the crew model, so it is priced by the
  union until its run exists. Recording it would need a new
  `admission_reservations` column, which the short reservation life does
  not justify.
- A pull drain's work-fit request carries no task, so the owner's offered
  work is priced by the union.

Retention keeps what these windows read: per key, the newest 200
deliveries by admission and the newest eligible ones by
finish, and the same count per key and crew model, so one model's
deliveries never push another's history out.

The window has no age cap. `PROFILE_HISTORY_DAYS` (30) once kept a profile
to the last 30 days; it is retired, because a month without deliveries
then emptied every profile and admission fell back to its least specific
estimate exactly when the host resumed. Count bounds staleness instead, and
count-aware retention keeps the deliveries the windows read.

For each minute `m` since admission, the profile holds:

| Field | Meaning |
|---|---|
| `alive(m)` | fraction of deliveries still running at minute `m` |
| `cpu(m)` | mean cores used at `m`, over the deliveries alive at `m` |
| `mem(m)` | 90th-percentile memory at `m`, over the deliveries alive at `m` |
| `mem_mean(m)`, `mem_sd(m)` | mean and standard deviation of that memory |

CPU uses the mean and memory uses a tail estimate because the costs
differ. Too much CPU only slows everyone down. Too much memory kills a
process. The memory mean and spread give a calibrated tail estimate of summed
memory: the mean plus an empirical multiplier of 2.6 standard deviations,
floored by the largest survival-weighted profile p90, with flat memory added
afterward and no p90-sum ceiling (§4.1), rather than adding percentiles.

`alive` gives the duration distribution. The candidate's **horizon** `H` is
the minute at which `alive` falls below 0.1, the 90th-percentile duration,
capped at 120 minutes.

Implemented in `runtime/host/resource/profile/` (`build.rs`, `lookup.rs`,
`cache.rs`) and read through `Host::resource_profiles` and
`resource_profile_for`:

- **Delivery.** The runs of one task sharing one `delivery_admitted_at`. Its
  series sums their minutes, each placed at its whole minutes since that
  admission, and it is alive until its last run's `finished_at`.
  Per-delivery minute arrays (`cpu`, `memory`), `ProfileDelivery.minutes`,
  and the profile's `series` are capped at `horizon_cap_minutes + 1` points
  (`0..=horizon_cap_minutes`): only sample minutes beyond the cap (offset
  greater than `horizon_cap_minutes`) are discarded, and `ran` is clamped
  to `horizon_cap_minutes + 1` minutes, so `alive` remains accurate through
  the capped horizon. A delivery
  with a resumed run, a live run, or a run whose `job_runs` row is gone is
  left out.
- **Spread.** Each minute also keeps the standard deviation of CPU and memory
  over the deliveries alive then. A profile's spread is the summed deviation
  over the summed mean before the horizon, for CPU and memory: near 0 means
  the deliveries agree, near 1 or above that one minute's mean says little.
- **Per-delivery peaks.** Each delivery's peak is its highest single minute
  of cores and of memory, over its whole series — itself capped at
  `horizon_cap_minutes + 1` points (`0..=horizon_cap_minutes`), so minutes
  beyond the cap contribute to no peak. The profile reports the
  nearest-rank p50 and p90 of those peaks as `delivery_peak_cpu` and
  `delivery_peak_memory_bytes` (`{p50, p90}`). Nearest rank is the
  `ceil(n · p)`-th smallest value, the same rule as a minute's memory
  percentile: one delivery reports that peak for both, and two report the
  lower as p50 and the higher as p90. `orbit run profiles` prints them as
  CPU_P50, CPU_P90, MEM_P50 and MEM_P90. Averaging deliveries minute by
  minute blurs peaks that fall at different times, so PEAK_CPU (the highest
  per-minute mean before the horizon) can be several times lower; a
  2026-10-16 to 2026-10-18 read of dk-server-2 had change/hard at 2.4 mean
  cores against delivery peaks of p50 5.7 and p90 9.8. A profile with fewer
  deliveries than `min_profile_deliveries` is still rendered, with whatever
  quantiles those deliveries allow. The forecast keeps using the per-minute
  mean and memory percentile; these columns are for sizing ceilings and
  build budgets.
- **Heaviest** means the most expected core-minutes before the horizon,
  `Σ cpu(m)·alive(m)`, then the highest memory peak.
- **Caching.** Profiles change when a delivery finishes or a template's
  `no-diff-expected` tag is edited, so they are cached in memory across passes
  and runtime clones, not just for the pass. Each read runs a freshness probe
  over the sampled runs, returning the newest `finished_at` and count of
  finished sampled runs, and rebuilds when it, the `[machine.auto_concurrency]`
  bounds, the crew-model map [ORB-19546], or the `no-diff-expected` tags of
  the cached templates change [ORB-19555]; a tag edit finishes no run, so each read re-reads those
  tags. A sampled
  run counts from its first recorded minute, so a run whose minute zero was
  never recorded still changes the key when it finishes [ORB-19545]. Pruning changes the
  count when a run's last minute row goes; removing its earlier rows leaves the
  count unchanged. The probe scans every retained minute row, so a read runs
  it only when the store's `delivery_runs_stamp` counter moved since the cached
  answer [ORB-19463]; triggers bump that counter on a run's first or last minute row and on
  an insert, delete, re-key or `finished_at` change of a sampled run's
  `job_runs` row. A rebuild re-reads minutes only where they moved: the cache
  keeps the runs its last build read, with each sampled run's shape (its
  minute-row count and last minute index, read from the primary key, and its
  `job_runs` row), and the next build re-reads the minutes of a run only when
  its shape changed. A worker writes each minute index once, past any an
  earlier worker of the run wrote, and retention only deletes, so an unchanged
  shape means unchanged minutes. The first build, and one where more than half
  of the runs moved, read every row in one scan [ORB-21826]. The dashboard's
  read also keeps each workspace's encoded profiles with the cached set, so a
  hit does not re-encode them.
  Only profiles are cached: the forecast's live inputs (running deliveries,
  reservations, baseline) are read fresh every pass.

A key with fewer than 10 deliveries falls back along this chain, stopping at
the first key that has enough. Each lookup reports which step answered:

0. the key itself: the lookup's crew profile (`crew`) when it names a crew
   model, then the union (`exact`);
1. drop complexity: `(host, workspace, class)`;
2. for a template, its base class: `no-diff` or `change` in the same
   workspace, rolling up both template and non-template deliveries of that
   base class;
3. the heaviest profile of the same class on the host (for a template, of
   its base class), including template profiles with that base class;
4. the heaviest profile on the host, so unknown work is assumed expensive;
   when every profile is sparse, the heaviest sparse one;
5. no profile at all, only on a host with no profiles: today's admission.

The chain never crosses from `no-diff` to `change` until step 4. A new review
task borrows another review profile before it is assumed to build.

**Evaluation of finer keys and phases (2026-10-18).** Crew and cost-heavy
tags remain candidates for child keys, with fixed `n/(n+10)` shrinkage to
the existing parent; QA templates already have their own work class.
Phase alignment would additionally need a measured cold/warm setup label,
an agent-phase curve and duration distribution with the same backoff, and
validation keyed by the required command set and diff-derived affected
crates. The host-local replay below found insufficient preserved forecast
inputs to compare these options; it does not justify changing these profiles
([§4.2](#42-crew-bias-and-phase-replay)).

## 4. The load forecast

The forecast covers minutes `t = 0 … H` from now, for CPU and memory
separately.

```
F(t) = B + Σ over running deliveries i of P_i(a_i + t) · alive_i(a_i + t) / alive_i(a_i)
         + Σ over reservations r of P_r(a_r + t) · alive_r(a_r + t) / alive_r(a_r)
```

- **Running deliveries.** A running delivery `i` has age `a_i` and profile
  `P_i`. Its expected load at `a_i + t` is scaled by the chance it is still
  running then, given it is running now. A delivery older than its profile's
  last minute contributes its current measured use, held flat.
- **Baseline `B`.** The load that isn't from tasks, such as an IDE or a
  manual build, held flat over the horizon. The host and the deliveries are
  measured over the same window: the newest recorded host minute minus what
  the runs used in that minute, floored by the live reading over the
  trailing minute. Only with no recent host minute is it the live reading
  minus the deliveries' measured use now.
- **Host-wide.** The sum runs over live leaves of **every** workspace on the
  host: the `job_runs` table without the workspace filter. Pinned drains,
  explicit `orbit run ship` deliveries and before-landing reviews are all
  included.
- **Reservations.** An admission that has been decided but whose run does not
  exist yet is a reservation (§5.2). It has age `a_r`, the whole minutes since
  it was written, and is priced like a running delivery of that age, so a
  reservation a pass keeps does not restart at minute 0. A task holds one
  reservation (§5.2).
- **Memory sums use a calibrated tail estimate.** Profiled deliveries and
  reservations use their mean plus an empirical multiplier of 2.6 standard
  deviations, floored by their largest survival-weighted profile p90, with
  no p90-sum ceiling. Flat memory is added afterward (§4.1).

Implemented in `runtime/host/resource/forecast/` (`build.rs`, `host_load.rs`,
`memory.rs`) and built only under the host admission lock (§5.2):

- **Running set.** Live (`pending`, `running`, `retrying`) runs of the
  delivery jobs (`runtime/host/resource/delivery.rs`) in every workspace,
  grouped per workspace and task. A delivery's class and admission time come
  from its run input's `resource_class`, else its newest minute; a run with
  neither is assumed to be `change` work admitted when the run was created.
  `a_i` is whole minutes since admission. A delivery's current use is the sum
  of its live runs' newest minutes.
- **Flat tail.** A delivery past its profile's last minute, or with no
  profile at all, contributes its current use at every minute.
- **Baseline** (`baseline.rs`). The lock also reads the last
  `BASELINE_HISTORY_MINUTES` (5) of `host_resource_minutes` and of every
  workspace's `run_resource_minutes`, with each run's `finished_at`.
  - *Settled minute.* The newest recorded host minute that ended at most
    3 minutes ago and that every still-recording run covers: each live run's
    newest minute reaches its end, and no live run without a minute had
    started by then. A run is still recording while its newest minute ended,
    or it started without one, within the last 90 s; past that its next
    minute is not waited for. From the minute's CPU mean and memory peak,
    every run minute overlapping it, live or finished, is subtracted in
    proportion to the seconds it covered. A run minute covers from its start
    for its sample count times the 5 s sample interval, at most 60 s, and
    never past its run's `finished_at`: a run at 4 cores that ended 5 s into
    its last minute subtracts about 0.3 cores for that minute, not 3.3. A
    250 ms spike in the live reading does not move this value.
  - *Live floor.* So load that began after the settled minute is not
    invisible, `B` is the larger of the settled value and a live value. CPU
    uses the probe's sustained reading: busy cores since the newest reading
    it keeps that is 60 to 120 s old (one is kept every 5 s or more), minus
    the run minutes over that window, each live run's newest minute extended
    to now. A spike moves it by its length over the window's, 250 ms in 60 s
    at most. It needs a reading that old in the same process, so a drain that
    admits at least every two minutes has one, and a one-off command does
    not: there `B` is the settled value. Memory uses the live reading minus
    the running deliveries' current use. The settled minute ends at most
    about three minutes before now, the bound on how late `B` sees new load
    with no floor.
  - *No settled minute.* No worker recorded one lately (with no delivery
    running, or without worker containment on Linux), or a run blocks every
    recent one: `B` is the live reading over the probe's short window, at
    least 250 ms for Linux/proc fixtures or 1.1 s for macOS, minus the
    running deliveries' current use, as before. The first call waits before
    taking the lock.
  - *Delivery with no minute yet.* Its profile is added in full while the
    live reading already holds its startup load. The live values subtract its
    profile's expected use at its age: over the part of the sustained window
    it was running, else in proportion to the share of its first minute that
    has elapsed, so one created a moment ago subtracts almost nothing. Where
    a settled minute exists it ended before such a delivery started, so the
    subtraction can at most bring `B` down to the settled value: it is capped
    at what the host grew by since. A run that never records (no containment)
    stays in the settled value, as an unmeasured load.

  Memory uses the shared native accounting described in §2. `B` never goes
  below zero. An unreadable host, or no settled minute with a CPU reading
  that saw no ticks since the previous one, leaves that baseline unknown, and
  the series counts it as zero. The forecast reports the host minute `B` was
  measured over as `baseline_minute`.
- **Output.** `HostLoadForecast`: the CPU (cores) and memory (bytes) series
  for `t = 0 … 120` minutes, each with its baseline and its peak and
  minute, plus the running deliveries and reservations with the profile step
  that described each, and the profiles a caller looks candidates up in.

### 4.1 Summed memory

Each delivery's `mem(m)` is its own 90th percentile. Adding those for `N`
deliveries forecasts the case where every one of them is at its 90th
percentile at once, which is far rarer than one in ten, so the over-statement
grows with `N`. On dk-server-1 on 2026-10-17, four deliveries measured
4.4 GiB on average and 9.4 GiB at most, against a sum of percentiles of about
15.6 GiB for five or six, and admission was held at the 75% memory limit
with 24 GiB available.

At minute `t`, each profiled delivery or reservation `i`, still running with
chance `s_i` (`alive_i(a_i + t) / alive_i(a_i)` for a running delivery,
`alive_r(a_r + t) / alive_r(a_r)` for a reservation, `alive(t)` for a candidate), contributes its percentile
`p_i = mem_i · s_i`, its mean `μ_i = mem_mean_i · s_i`, and the variance of
"running with chance `s_i`, then drawn from that minute's deliveries":
`v_i = s_i · mem_sd_i² + s_i · (1 − s_i) · mem_mean_i²`. Treating the
deliveries' memory as independent, their summed variance gives

```
F_mem(t) = B + held flat + max(Σ μ_i + 2.6 · sqrt(Σ v_i), max p_i)
```

in whole bytes. The p90 sum is recorded for replay but does not cap the
estimate: survival weighting can make that sum smaller than the tail.
The baseline and deliveries held at their measured use are flat bytes added
after the maximum. A pending pull counts the combination of one alternative per request that maximizes
the whole estimate (§5.2). The multiplier is empirical, not a normal p95 or a
guarantee. A replay on dk-server-2 of 2,898 recorded pairs through 2026-12-28
06:59 UTC gave under-rates 1.6%, 3.0%, 3.7%, 4.8% at +5, +10, +20, +30
minutes. Mean over-forecast was 11.50, 10.14, 6.72, 4.12 GiB respectively.
The recorded admissions shape the observed load, so this does not predict
what different admission decisions would have produced.

**Historical evaluation of the previous formula.** Chosen by replaying the recorded forecast/actual pairs of
dk-server-1's store (`orbit run profiles --accuracy`) on 2026-10-17: each
recorded point kept its baseline and other terms, and the sum of the
replayed profiled deliveries' percentiles was swapped for the clamped
normal-model estimate. The replay rebuilt profiles from the deliveries
finished before each forecast
and reconstructed the recorded forecasts with a median residual of
−0.09 GiB. In the enforce cohort, the only one with two or more profiled
deliveries in a forecast, the +5m mean memory over-forecast fell from
+6.34 GiB to +4.01 GiB, its worst from +18.5 GiB to +9.8 GiB, and
under-forecast minutes stayed at 8.3%. `z = 1.282`, the sum's 90th
percentile, under-forecast 8.7% at +5m but 14.7% at +10m against 10.0%.
The earlier shadow cohort rarely had two profiled deliveries at once and
barely moves: +1.01 GiB and 25.0% under at +5m, before and after.

### 4.2 Crew, bias and phase replay

**Evaluation (2026-10-18): insufficient data; reject adoption pending a
qualifying replay.** A read-only transaction on the executing host
**dk-server-2**, `~/.orbit/orbit.db`, selected the preceding 30 days at
`2026-10-18T19:08:03Z`. It contained 378 forecast rows, from October 13–18,
on a 32-core host. Only 23 preserved both their baseline and covered
deliveries; 355 legacy rows have neither. Current host readings,
reservations and task tags cannot recover those historical inputs. Inferring
a baseline by subtracting a fitted delivery term from the recorded forecast
would not independently check reconstruction, so those rows were excluded
from comparative replay.

For the 23 preserved rows, the scratch replay rebuilt profiles using only
deliveries finished **before** each forecast, with the existing 30-day,
last-50 window, 10-delivery fallback threshold, minute aggregation,
conditional survival and §4.1 bounded memory estimate. It retained the saved
baseline and flat terms. Median signed and absolute reconstruction
residuals were **0 cores and 0 GiB at every offset** (maximum absolute
CPU residual below `2e-15` cores; memory exactly equal). Reserved-task
class labels came from their subsequently persisted admission records;
resource observations from unfinished/future deliveries never trained a
profile. Template base classes used the current task index, which is not a
historical tag snapshot; exact agreement on this small subset does not
certify reconstruction of legacy rows.

Pairing uses the host minute at `floor(forecast_at) + offset` only after
that minute ended. Errors below are forecast minus measured; each metric
cell is **mean error / MAE / under-forecast percentage**, in cores for CPU
and GiB for memory. Raw recorded pairs are descriptive context, not a
replayed baseline for variant scoring.

| Recorded context | Pairs | CPU | Memory |
|---|---:|---:|---:|
| +5m | 372 | +0.21 / 3.76 / 47.04% | +4.19 / 4.49 / 12.90% |
| +10m | 368 | -0.26 / 4.13 / 49.46% | +3.88 / 4.31 / 12.77% |
| +20m | 365 | -1.74 / 4.40 / 59.73% | +2.34 / 3.30 / 26.58% |
| +30m | 358 | -2.76 / 5.00 / 65.64% | +0.59 / 2.96 / 44.97% |

| Replayed diagnostic subset | Pairs | CPU | Memory |
|---|---:|---:|---:|
| +5m | 19 | +1.29 / 2.14 / 36.84% | +1.77 / 2.34 / 21.05% |
| +10m | 19 | +1.00 / 2.91 / 31.58% | +1.63 / 1.97 / 15.79% |
| +20m | 19 | -0.81 / 2.47 / 63.16% | +1.15 / 2.83 / 42.11% |
| +30m | 16 | -1.45 / 2.50 / 68.75% | +0.36 / 2.36 / 37.50% |

Thus the eligible paired counts are **19 / 19 / 19 / 16**, below the
required **150** at every offset. No variant was fitted, scored or ranked:

| Option | CPU and memory mean error / MAE / under-rate at +5/+10/+20/+30m | Child keys using parent |
|---|---|---|
| (a) Resolved execution crew plus cost-heavy tags, with backoff | Not estimable on a qualifying replay cohort | Not evaluated |
| (b) Causal per-horizon CPU correction; memory unchanged | Not estimable on a qualifying replay cohort | Not applicable |
| (c) Phase-aligned setup / agent / validate | Not estimable on a qualifying replay cohort | Not evaluated |
| Best combination | Not selected; no qualifying comparison | Not evaluated |

The unchanged diagnostic baseline made 57 delivery lookups: 46 exact and
11 falling back to the same-workspace parent, across 3 distinct child keys.
These are baseline lookup counts, not results for the proposed child keys.
Joining sampled runs by `(workspace, run_id)` to `job_runs.resolved_crew`
found one distinct resolved crew in 584 of 592 completed, non-resumed,
CPU-eligible deliveries and no resolved crew in 8; parent/wrapper rows with
null crew were not mistaken for a different execution crew. A future
crew/tag replay must also preserve admission-time cost-heavy tags rather
than assuming today's tags applied historically.

For the phase audit, a worker-minute row was attributed only when its
entire sampled interval lay inside a named step of that delivery's sibling
runs: `worktree`, `implement_one` or `validate`. Mixed and unmatched
intervals were excluded, not assigned from their CPU shape. Of 51,467
minute rows, 19,398 lay within the agent step and 14,840 within validate;
**17,229 (33.48%) could not be attributed** by this conservative rule.
No whole sampled interval lay inside worktree creation. This is an audit
of recorded step intervals, not a completed three-phase model: the first
build and cold/warm target state are not separately established, and no
command-set / diff-derived affected-crate join or agent duration model was
fitted. Parent-run waiting and boundary intervals remain among the exclusions.
Reviewer `review.baseline_commands` were not counted as per-delivery
validation commands.

The fixed candidate protocol for a later qualifying replay is a
`(workspace, class, complexity, resolved crew, sorted security/ui tags)`
child key (QA templates stay in class), shrunk by `n/(n+10)` to its current
parent; no free regression over sparse cells. A CPU-only correction could
use one EWMA per offset (`alpha=0.1`, initialized at zero), subtracting the
estimated signed error and flooring CPU at zero. An error becomes eligible
only after its target minute has ended **before** the next forecast; memory
receives no bias correction. Phase replay would project remaining validate
load for a live validate step, or remaining agent load followed by validate
for a live agent step, with setup separated by measured cache state. These
are unscored protocols, not implementation recommendations.

Adoption requires at least 10% lower CPU MAE at **both +10m and +20m**,
no more than **+2 percentage points** CPU under-rate at **any** offset,
and no increase in memory under-rate. None of these comparative conditions
can be established here. Memory's deliberate conservatism remains intact;
no admission, profile or forecast behavior changes. The replay script and
its unrounded JSON output are task artifacts named
`evaluation/forecast-replay.py` and `evaluation/forecast-replay-output.json`.
Collect at least 150 paired forecasts with preserved replay inputs, and
establish the missing phase/key labels, before reconsidering adoption.

#### Evaluation (2026-10-25): variant (b) not adopted under the fixed protocol

The replay was rerun on dk-server-2 over the forecast rows that have kept
their replay inputs since 2026-10-18, under the protocol above. It read
`~/.orbit/orbit.db` read-only, with `--report-at 2026-10-25T01:42:00Z` and
`--since 2026-10-18T00:00:00Z`. The forecasts cover 2026-10-18T00:05:29Z to
2026-10-25T01:39:03Z. The script is the ORB-16778 replay script with two
additions: a `--since` filter, and variant (b) scoring as specified above
(one EWMA of signed CPU error per offset, alpha 0.1, starting at zero; an
error is eligible only after its target minute has ended before the next
forecast; corrected CPU is clamped at zero; memory is unchanged).

- **Rows.** 1,824 forecast rows, of which 1,717 have complete inputs; the
  other 107 are legacy rows without them. All complete rows are in enforce
  mode on the 32-core host. None is unsupported. 1,695 completed, non-resumed
  deliveries train the profiles.
- **Lookups.** 10,997 exact, 782 parent and 4 heaviest-class, across 29
  distinct keys.
- **Reconstruction.** Median residual 0 cores and 0 GiB at every offset. The
  largest absolute residual is 0.21 cores (CPU) and 1.26 GiB (memory).
  Scoring (b) on the recorded forecasts of the same rows agrees with the
  table below to within 0.1 in each cell's unit.
- **Limitation.** As on 2026-10-18, template base classes use the current
  task index, not a historical tag snapshot. Variants (a) and (c), and their
  combination, were not scored.

Errors are forecast minus measured, in cores. Each cell is mean error / MAE
/ under-forecast share.

| Offset | Pairs | Baseline mean / MAE / under | Corrected mean / MAE / under | MAE change | Under change |
|---|---:|---|---|---:|---:|
| +5m | 1,559 | +3.24 / 4.78 / 29.4% | +0.18 / 2.83 / 46.2% | −40.7% | +16.8 pp |
| +10m | 1,642 | +6.74 / 8.73 / 36.9% | +0.27 / 3.22 / 47.1% | −63.1% | +10.2 pp |
| +20m | 1,485 | +1.77 / 4.70 / 41.3% | +0.35 / 3.71 / 45.2% | −21.1% | +3.8 pp |
| +30m | 1,407 | −0.84 / 3.37 / 59.6% | +0.24 / 3.69 / 44.2% | +9.5% | −15.4 pp |

The 2026-10-18 adoption criteria, applied to this window:

- At least 150 pairs at every offset: **met** (1,407 to 1,642 pairs).
- At least 10% lower CPU MAE at both +10m and +20m: **met** (−63.1% and
  −21.1%).
- No more than +2 pp CPU under-rate at any offset: **not met** (+16.8, +10.2
  and +3.8 pp at +5m, +10m and +20m).
- No increase in memory under-rate: **met** (memory is unchanged).

**Verdict: not adopted under the fixed protocol.**

**Observation.** The mean CPU error changed sign at +10m and +20m. On the
2026-10-18 recorded context it was −0.26 and −1.74 cores (forecast below
measured); in this window's replayed baseline it is +6.74 and +1.77 cores. At
+5m (+0.21 to +3.24) and +30m (−2.76 to −0.84) the sign did not change. These
are different row sets, so the comparison is of signs, not sizes. The 19-pair
2026-10-18 replayed subset is too small to read a sign from: it gives +1.00 at
+10m and −0.81 at +20m.

**Interpretation.** The +2 pp under-rate guard rules out removing an
over-forecast bias. A forecast with no bias is under about half the time, so
any correction that removes an over-forecast raises the under-rate. The guard
was written when the bias ran the other way.

**Artifacts.** The task artifacts of ORB-18010 are
`evaluation/2026-10-25/forecast-replay-b.py` (the replay script) and
`evaluation/2026-10-25/forecast-replay-b-output.json` (the unrounded output).

#### Operator decision (2026-10-25)

The owner approved this change to the CPU criterion in chat on 2026-10-25. It
supersedes the +2 pp CPU under-rate guard in the 2026-10-18 text above.
Nothing is implemented or scored under it yet.

1. **CPU targets zero bias.** The safety margin belongs in
   `machine.auto_concurrency.admit_cpu_percent`, not in forecast bias. Memory
   is unchanged and stays conservative (§4.1).
2. **Tail guards replace the +2 pp guard**, at every offset (+5m, +10m, +20m
   and +30m):
   - the 90th percentile of CPU under-forecast size (measured minus forecast,
     counting only under-forecasts) is no larger than the baseline's;
   - the share of minutes under-forecast by more than 4 cores (12% of the
     32-core host) is not increased.
3. **The error criterion stays:** at least 10% lower CPU MAE at both +10m and
   +20m. A 9.5% higher MAE at +30m is accepted.
4. **The new criteria are fixed in advance.** They are scored only on
   forecasts from 2026-10-25T01:42Z onward, with at least 150 pairs per offset
   (about a week of drains). The 2026-10-18 to 2026-10-25 cohort cannot confirm
   them, since they were chosen after seeing it.
5. **Shadow before enforce.** A future implementation records the corrected
   CPU beside the current forecast. Before enforcing, check CPU throttle passes
   and whether `admit_cpu_percent` needs lowering: removing the over-forecast
   takes away roughly 3–7 cores of margin that nobody set, at short horizons.

Variant (b) is not yet adopted. It stays pending that scoring, and the
2026-10-25 verdict above stands.

## 5. Admission

### 5.1 Gap fit

`select_admissions` already walks candidates in priority order and builds the
wave one task at a time. Gap fit adds one more check per candidate. The
candidate, with profile `P_c` and horizon `H_c`, joins the wave only if, for
every `t` in `0 … H_c`:

```
F_cpu(t) + P_c.cpu(t) · alive_c(t) ≤ admit_cpu_percent    × host cores
F_mem(t) with P_c added under §4.1's calibrated tail estimate ≤ 75%    × host memory
```

The candidate joins §4.1's calibrated tail estimate as one more delivery with
`s_c = alive_c(t)`. Alone, with profile mean `μ_c(t)`, standard deviation
`σ_c(t)` and p90 `q90_c(t)`, its memory forecast is

```
max(s_c · μ_c(t) + 2.6 · sqrt(s_c · σ_c(t)² + s_c · (1 − s_c) · μ_c(t)²),
    s_c · q90_c(t))
```

before flat memory is added. This includes survival variance and uses the
survival-weighted p90 as a floor, as it does when fitting the candidate over
an existing forecast.

When a candidate is admitted, its profile is added to `F` before the next
candidate is checked. One pass can therefore admit several tasks, each
counting the ones before it. When a candidate does not fit, it is recorded
with the minute and resource that failed, for example `cpu 94% at +6m`, and
the walk continues: a smaller task may fit the gap.

**Idle host.** While `F` holds no running delivery and no reservation, and
the pass has admitted nothing yet, a candidate that does not fit is admitted
anyway. Nothing on the host would make room for it by finishing, so a
refusal would last for good: a profile larger than a threshold on its own, as
a pessimistic fallback of §3 often is, or one pushed over only by the
baseline `B`, would never fit. Once admitted it counts in `F` like any other,
so the next candidate in the pass is judged against it.

Every existing gate still applies, and gap fit only removes candidates:

- the drain's maximum concurrency;
- conflicts between tasks admitted together;
- the footprint guard;
- provider limits and crew exclusions, including this host's crew outages: one
  local leaf failing `provider_unavailable` keeps every later candidate off that
  crew on this host until its backoff ends ([ORB-16379]), so a pass with an
  expired login draws another pool crew or waits instead of failing each queued
  task on it in turn.

**The resource throttle stays the backstop.** When it holds, the forecast
cannot admit work through it: memory, disk and I/O pressure stop admission,
while a local drain may still admit eligible CPU-light tasks only when CPU
alone is held and reserved slots remain. Pull drains do not use this budget
and request no new claims while throttled. This is what makes it safe to admit
into a host that is busy now but forecast to be quiet when the task's load
arrives. If the forecast is wrong, real pressure stops further admission.

Default thresholds are CPU 90% and memory 75%. The memory threshold must stay
below the throttle's memory high mark (90%), so forecast admission and the
throttle do not fight each other. The CPU threshold is forecast utilization
of the host's cores; the throttle's CPU mark is a Linux load average, which
counts the run queue and can exceed 100%, so the two are not compared.

Implemented for local and pull drains, with local passes in `admission/gap_fit.rs`, over
`HostLoadForecast::gap` (`runtime/host/resource/forecast/fit.rs`):

- **Where.** `select_admissions` asks gap fit about each candidate that
  passed the ceiling, the footprint guard and the conflict checks. A
  candidate it refuses is recorded by gap fit, not as a deferral, and the
  walk continues.
- **Modes.** `off` builds no forecast. `shadow` builds it and selects the wave
  with gap fit under the host lock, records that, writes no reservation, and
  admits the wave `off` selects. `enforce` admits the gap-fit wave and
  reserves each task it admitted in the same lock; a candidate the owner-wave
  admission section refuses afterwards starts no run, so the pass releases
  its reservation once the section has decided. Left to the five-minute
  expiry, a candidate refused every pass would stack a reservation per pass
  onto the forecast.
- **No lock without a choice.** A pass with no free slot, because of the
  ceiling or the throttle, or with no candidate, builds no forecast and takes
  no lock.
- **Lookup.** A candidate's profile is looked up by its work class from its
  tags now, its complexity, and `no-diff-expected` for a template's base
  class.
- **Unmeasured host.** A host whose cores or memory cannot be read has no
  threshold to fit under, so every candidate fits, as on a host with no
  profiles.
- **Idle host.** `ForecastGap::fit` applies the idle-host rule for local and
  pull drains alike (§6). An admitted candidate, profiled or not, ends the
  idle state for the rest of the pass.
- **Record.** `drain_last_pass.admission_forecast` holds the mode, the CPU
  and memory peaks of the forecast before the pass admitted, as values and
  percentages of the host, its first hour as `series` (CPU and memory
  percentages of the host at minute 0 and the highest minute of each
  following 5-minute bucket to +60m, 13 points; absent when the host could
  not be measured, and fewer points for a horizon under an hour), the
  admitted and skipped candidates with their
  profile source, and each skip's resource, minute, percentage and detail
  (`cpu 94% at +6m`). In `enforce` a skip is also a `gap_fit` deferral in
  `deferred`. A candidate the idle-host rule admitted carries `idle_host`:
  its first miss and whether its profile made it alone or only with the
  baseline, e.g. `cpu 125% at +3m on its own; admitted on an idle host`.
- **Waiting.** A pass whose candidates gap fit refused still has a pending
  backlog, so it sleeps `poll_sleep_seconds`. The forecast is per minute, so
  no gap it shows opens sooner than that poll.

### 5.2 Serializing drains on one host

Two drains on one host must not fill the same gap. Each takes a host lock
(an `IMMEDIATE` transaction on `orbit.db`) for this sequence:

1. Build the forecast.
2. Decide the admissions.
3. Write `admission_reservations` for the admitted capacity, holding the task
   id (or `pending:<request_id>` for a pull), profile keys and time.
4. Release the lock.

A reservation leaves the forecast once its run exists in `job_runs`, when the
pass that wrote it releases it because the admission section refused its
task, when a later decision reserves the same task, or after five minutes if
dispatch failed. The lock covers only computation over local
tables, so it is held for milliseconds.

Implemented as `Host::admit_against_forecast`, inside `Store::write`
over `Tx::admission_load()`:

- **One entry point.** The caller passes its decision. It gets the forecast
  and returns its own outcome and the tasks it admitted, each with the profile
  lookup key it chose. The decision runs while `orbit.db` is locked for
  writing, so it must not call the store, the network or a subprocess.
- **Fresh reads.** Each call reads the running set, the reservations and the
  host load inside the transaction. Only profiles come from the profile cache,
  read before the lock.
- **Reservations.** Rows of `admission_reservations` (store schema v47) hold
  the workspace, task id, work class, complexity, base class and time. A
  reservation's run is a delivery run in its workspace that names its task and
  was created at or after the reservation. Rows older than five minutes are
  deleted when the next lock is taken. A pending pull holds the alternatives
  in its final admissible set under one `pending:<request_id>` key. Its CPU
  contribution is the maximum at each minute across those alternatives, and
  its memory the worst combination of one alternative per pending request under
  §4.1's calibrated tail estimate (empirical multiplier 2.6, floored at the
  largest survival-weighted profile p90, flat memory added afterward, no
  p90-sum ceiling), recalculated when fitting a candidate:
  exactly one task can be granted. This covers different CPU and memory
  peaks without assuming one profile dominates both.
- **One reservation per task.** Writing a decision's reservations replaces
  any row already held for the same workspace and task, so passes that
  re-admit a task do not stack copies; the rows one decision writes for one
  key, a pending pull's alternatives, are all kept. The forecast prices a
  reservation at its age since `reserved_at`.
- **Exchange and release.** The store can remove reservation keys, read the
  remaining load and write replacements in one host transaction. A returned
  claim replaces its pending key with the task's precise key before creating
  a leaf; the queued leaf inherits that profile key and clock. Idle, confirmed
  refusal, and abandonment/cancellation remove pending capacity. No host
  write transaction spans an owner call.

### 5.3 Starvation

A gap that small tasks keep filling can block a heavy task forever. When the
first candidate in priority order has failed gap fit for longer than
30 minutes, the drain admits nothing else until that
candidate fits.

The head waits only on running deliveries and reservations: a candidate is
refused only while `F` holds one (§5.1, idle host). Deliveries end and
reservations expire, so a head too large for the thresholds, even one larger
on its own, is admitted on the first pass after the host has neither. Work
behind it is then judged against its reservation, not held by the guard.

Implemented with the head as the first candidate gap fit judges in a pass, so
one a lock or the footprint guard holds back is not the head. Its
`failing_since` is carried in `drain_last_pass.admission_forecast.head` from
pass to pass while it keeps failing, and through passes that judge no head
while it is still pending. A head that fits, or leaves the backlog, ends the
wait. Smarter backfilling is an open question
([3_vision.md §1](./3_vision.md#1-open-questions)).

**Stuck head.** A protected head can still idle a drain for a long time when
its miss never improves: a memory profile near the limit on a host whose
baseline `B` stays high, or a stale `heaviest_*` fallback profile. The drain
reports such a head ([ORB-15894]); it does not bypass it, and nothing about admission
changes.

- **Miss.** Each pass that judges the head records its miss in
  `head.miss`: the profile source and key (`change/medium`), the failing
  resource, minute and percentage, and that resource's baseline `B` as a
  share of the host. Passes that judge no head carry it.
- **Stall.** From the first protected pass, `head.stall` counts consecutive
  protected passes against a reference miss. A pass whose miss improves on
  the reference (another resource fails, it fails at a later minute, or by at
  least one percentage point less, so baseline noise does not count) becomes
  the new reference and the count starts again from one.
- **Stuck.** Once the count reaches 20 (about ten
  minutes at the default 30-second poll, after the 30-minute wait), the stall
  is `stuck`. An `enforce` drain files one friction (tag `automation`) naming
  the drain, the head task, its profile source and key, the miss and the
  baseline, and keeps its id in `stall.friction_id`; a `dedupe-key` line keyed
  on the drain, the head and the stall's start keeps a retried pass from
  filing twice. The drain persists the pass and stall start before filing,
  then saves the returned friction id. If the first write fails, reporting
  waits for a later pass without changing admissions; if the id write fails,
  retry reuses the durable stall start. This also covers a one-pass threshold
  and progress resets, while a later distinct stall gets its own friction.
  `shadow` records the stall without filing, since it holds nothing.
- **While it lasts.** `orbit run show` and `orbit run readiness` print a
  `Stuck head:` line from the recorded pass. A head that improves, fits or
  leaves the backlog drops its stall and the line with it; the friction stays
  as the incident's record.

### 5.4 Without profiles

A host with no profiles admits exactly as today, under the throttle. Profile
gaps for individual keys are covered by the fallback chain in §3, which
assumes the worst, so the forecast never treats unknown work as free.

## 6. Pull drains

Implemented in `unit/distributed/work_fit.rs` and the pull refill
(`unit/pull_drain/refill/request.rs`); the owner's filter is in the store's admission selection.

A follower does not pick its task; the owner does. So the follower cannot run
gap fit on a specific candidate. Instead, before every request, under the host
admission lock (§5.2):

1. The follower gap-fits (§5.1) every kind of work it could be granted
   against its forecast, each priced by its profile through the fallback chain
   of §3, by the local drain's rule, idle host included: while the forecast
   holds no running delivery or reservation, every kind fits:
   - each work class `no-diff` and `change` with each complexity, unset
     included;
   - each `auto-task:` template this workspace has a profile of on this host;
   - a template with no profile on this host, once for each base class
     (`no-diff`, `change`). Its exact key has no profile, so every such
     template prices alike, by the fallback chain from its base class (§3),
     exactly as its returned claim is reserved.
2. Under `mode = enforce` the request carries the fits as `admissible` on its
   `orbit.task.pull` request: `(work class, complexity)` keys, the names of
   the profiled templates that fit (`templates`) and of those that do not
   (`unfit_templates`), and the base classes under which an unprofiled
   template fits (`unprofiled_template_classes`). When nothing fits, the
   drain sends no request, records `forecast_no_headroom` as its refusal, and
   polls again. The request identity is allocated before the fit. In the
   same transaction as the decision, pending capacity is reserved for the
   final admissible set (§5.2), before the decision lock is released or the
   owner is contacted.
3. The owner skips a ready or repair candidate outside the list. A template
   task is inside it when its template is in `templates`, and outside it
   when its template is in `unfit_templates`. A template named in neither
   has no profile on the executor, so it is inside the list when its base
   class (`no-diff` for a task tagged `no-diff-expected`, otherwise
   `change`) is in `unprofiled_template_classes` [ORB-16608]. Any other
   task is inside it when its work class and complexity are. Each skipped
   task is returned in the receipt's `capacity_unavailable`, which the
   follower records among its excluded backlog as `capacity_unavailable`.
4. A claim that returns atomically replaces the placeholder on the follower
   with precise task capacity, keyed by the class of this replica's copy of
   the task. This happens before leaf creation, not after bind or launch.
   The leaf inherits that key and admission clock, and replaces the task
   reservation in the forecast immediately, even before its worker starts.
   Idle and confirmed refusals delete the placeholder. If local allocation
   fails or has no free slot, the unsent placeholder is deleted too.
5. A lost reply or an undecodable/unknown owner outcome retains the pending
   capacity until recovery or the five-minute TTL. Every carried unanswered
   request must reacquire/refresh capacity under the host lock before being
   re-sent with its original identity and admissible set. If the set no longer
   fits, it waits without sending or executing work. If a reply arrives after
   the TTL and another admitter filled the gap, the returned claim remains
   recorded but unlaunched until precise capacity fits. The owner is never
   unclaimed merely because the host has to wait. Confirmed cancellation or
   abandonment releases the placeholder; an unavailable owner leaves it to
   recovery/TTL.

Each request is one candidate against a fresh forecast. The drain records the
last fit as `pull_admission_fit` on its run state: the mode, whether it was
sent, the work that fits, and the minute and resource each unfit kind would
exceed, for example `change/hard: cpu 94% at +6m`.

`mode = shadow` computes and records the same fit, with `sent` false, and
requests as with `off`, writing no pending placeholder. Its returned claims
are reserved before leaf creation, so shadow forecasts count them; shadow
admission remains unchanged. With `off`, on a host with no profiles, or when the host's load cannot
be read, nothing is computed and the request carries no list; the owner then
selects as before.

The new field changes the distributed-drain protocol fingerprint, so an owner
on another binary refuses the pull as before. The same holds for the
`unfit_templates` and `unprofiled_template_classes` fields: an owner that
read an unlisted template as unfit and a follower that omits only unprofiled
templates would disagree, so builds on either side of the change refuse each
other's pulls as `protocol_skew` instead.

A pass bounds its requests by the drain's live ceiling, an operator's
`orbit run concurrency` included. The forecast alone did not make the
submitted-ceiling quirk moot, because a drain with `off` forecasts nothing.

Limitations:

- A template this host has never run in the workspace is priced by its base
  class, not by its own load, until this host has a profile of it.
- The owner classifies a task by its own tags, and the follower reserves it
  by its replica's. A replica that lacks the task reserves it as `change`.

## 7. Surfaces and configuration

| Surface | Shipped change |
|---|---|
| Machine config | Host defaults in `[machine.auto_concurrency]`, registered in `crates/orbit-config/src/registry/settings/table/` (cross-field checks in `crates/orbit-config/src/registry/settings/machine.rs` and `crates/orbit-config/src/registry/settings/snapshot.rs`): `mode` (`off` / `shadow` / `enforce`, default `off`), `admit_cpu_percent` (90, forecast utilization as a percentage of host cores), `min_profile_deliveries` (10). [ORB-22808] fixed the rest at their former defaults: forecast non-reclaimable memory at most 75% of host memory, a 50-delivery profile window, a 120-minute horizon, a 30-minute head wait and 20 stuck passes (§5.3); `admit_memory_percent`, `profile_window`, `horizon_cap_minutes`, `head_max_wait_minutes` and `head_stuck_passes` were deprecated and ignored until 2026-12-08 and are now ordinary unknown settings. The 75% memory limit stays below the global `workflow.resource_throttle.memory_high_percent`; CPU utilization is not compared with the throttle's CPU percentage because the default Linux throttle CPU source is load-based and can exceed 100%. `workflow.resource_throttle.cpu_source = "utilization"` selects busy tick accounting for the throttle with independent high/resume marks. |
| `drain_last_pass` | Implemented for local drains (§5.1): an `admission_forecast` block with the peak forecast over the horizon, admitted and skipped candidates with the failing minute and resource and their profile source, and whether the head is being protected, with its miss and, once protected, its stall (§5.3) |
| `drain_pass_counters` | Implemented for local and pull drains: cumulative per-drain counters on the run state that say why each admission pass admitted nothing. Every counted pass adds one to `passes` and to exactly one of `outcomes`, the first that applies. A local pass is `admitted` (it started work), `held` (an operator stop or a scheduled host shutdown), `throttle` (host pressure), `no_candidate` (an empty or wholly excluded backlog), `ceiling_full` (no free slot; no forecast is built or recorded), `gap_fit_held` (enforce gap fit held every candidate) or `deferred` (every candidate deferred on a lock or footprint); a pass deferred because the store was locked (`lock_busy`) is `failed`. A pull pass with its admission window open takes the first outcome that applies in this precedence: `admitted` -> `failed` (the pass errored) -> `held` (the failure breaker's `pass_failures` or a non-forecast refusal code such as `circuit_open`) -> `throttle` -> `gap_fit_held` (`forecast_no_headroom`, judged before a slot is allocated or when a carried request or claim cannot reacquire forecast capacity) -> `ceiling_full` -> `no_candidate` (the owner answered idle) -> `held` (`admissions_stopped` for an observed stop/cancel, then `reconciliation_held` for another pending reconciliation); settle-only, cancelling and protocol-skew passes are not counted. `held_by_reason` and `throttle_by_resource` (`cpu`, `memory`, `io`, `disk`) split those two outcomes; `waiting_by_reason` counts the passes in which at least one task waited for a reason (a backlog exclusion, a deferral, `gap_fit`, or an idle owner's reasons), so its entries overlap. `since` and `last_counted_at` bound the counted passes. Resume copies the checkpoint, so the counters cover the drain's whole lineage. |
| `orbit run show` | Implemented: an `Admission:` line from the recorded pass, e.g. `forecast — skipped heavy candidate (cpu 94% at +6m)`, with candidate titles, shadow decisions labelled hypothetical, and a protected head named by the starvation guard; a `Stuck head:` line while that head is stuck (§5.3). After an idle pass, it names the last built forecast's timestamp, decisions and peaks, and says the current pass built none. JSON preserves `pipeline_state.drain_last_pass.admission_forecast` and retains built history in `pipeline_state.drain_last_forecast`. The Auto-concurrency section adds an `Admission passes:` line from `drain_pass_counters`, e.g. `12 passes since 2026-10-18 07:00Z: ceiling_full 7 (58%), admitted 3 (25%), held 2 (17%); held by circuit_open 2; waiting: context_lock_conflict in 9 (75%)`, and JSON carries `pipeline_state.drain_pass_counters`. |
| `orbit run readiness` | Implemented: the last pass's host forecast peaks, headroom below the current admission thresholds, each judged candidate's profile source and wait, and a stuck head (§5.3). JSON adds `capacity.admission_forecast` and `tasks[].admission_forecast` for the current pass, plus `capacity.last_admission_forecast` for retained built history. Idle passes show that history without changing eligibility; without either recorded block, output is unchanged. See [observing admission](../../config/02-machine.md#observe-forecast-admission). |
| `orbit run profiles` | Implemented: the profiles per workspace, work class and complexity: deliveries (sparse below `min_profile_deliveries`), horizon, peak CPU and memory and when they occur, the nearest-rank p50 and p90 of each delivery's single-minute peak CPU and memory (CPU_P50, CPU_P90, MEM_P50, MEM_P90; these stay high when peaks fall in different minutes, unlike the mean-series peak, and a sparse profile still shows them; §3.3), and the CPU and memory spread. Flags no-diff profiles with build-like load and names the deliveries behind each flag (§3.2). `--json` includes `delivery_peak_cpu` and `delivery_peak_memory_bytes` (`p50`, `p90`) with the full series |
| `orbit run profiles --accuracy` | Implemented (§8.1): composable forecast-time `--since`, exact `--drain` and recorded `--mode` cohorts; mature measured pairs, pending and missing counts per offset, with missing split into unsampled (no delivery live), partial (a delivery overlapped the minute but none saw it whole) and gap (a delivery ran for the whole minute and wrote no host row); shadow decisions and enforce admissions, gap-fit holds and pull holds per drain; each drain's limiter shares from `drain_pass_counters`. `--json` includes the effective selection, raw pairs and `limiters`. Default `--accuracy` text output prints the 7-column summary (`OFFSET`, `PAIRS`, `CPU_MEAN_ERR (cores)`, `CPU_MAE (cores)`, `CPU_UNDER (%)`, `MEM_MEAN_ERR (GiB)`, `MEM_UNDER (%)`); maturity breakdowns (`PENDING`, `MISSING`, `UNSAMPLED`, `PARTIAL`, `GAP`), `MEM_MAE`, worst misses and `ATTR_*` columns require `--wide` |
| Per-drain mode | Implemented for local drains: CLI `--auto-concurrency off|shadow|enforce`, registered MCP `orbit.workflow` action `auto` start `auto_concurrency`, and dashboard HTTP start `auto_concurrency` all use Core submission. At durable admission, `input.auto_concurrency_source` records explicit or configured mode. Explicit overrides survive resume/restart; configured local and pull drains follow the host mode on the next admission pass. Each pass snapshots `[machine.auto_concurrency]` and effective `workflow.provider_limit_*` policy, with global/workspace config mtimes caching resolution. Changes to mode, thresholds, profile bounds or provider overrides need no restart. Invalid config warns and retains both last-known-good policies until a valid edit. Running leaves continue. Throttle, ceilings and accuracy lineage retain their existing behavior. Stop/resize and explicit pull overrides are refused before effects. |
| Dashboard | Implemented: the Start card offers no per-window admission-mode picker and sends no mode override, so admission uses the host-configured mode. Its receipt shows the durable effective mode; the live window shows its current effective mode. Explicit overrides remain supported by the CLI, MCP and HTTP start interfaces described above. The Tasks-dock Drain card shows the recorded forecast from readiness as compact peak meters against the current admit thresholds, with its time and mode; timing, amount and headroom stay in each peak row's tooltip, while the first-hour sparkline is hidden in the dock and the meter is shown whether or not `series` is recorded. A live built forecast shows its current-pass decisions in present tense (`Admitted`, `Held`, `Starvation guard protects`; shadow `Would admit` and `Would hold`, labelled hypothetical). A retained forecast is shown as **Last forecast** history with time, mode and peaks only and no decision list: no window-ended note when that drain has ended and shared occupancy (`active_leaf_runs`) is zero; `window ended · other work running` when it is above zero, and `window ended` when it is unknown. A pass with no current decisions and no retained history says `no forecast this pass`; when a retained forecast exists and the current pass decided nothing, the retained block stands alone with no heading, while current-pass decisions, when present, appear under that heading above the retained block. The persisted `task_statuses` and `series` fields still exist on the recorded forecast even though the retained dock summary does not list them. Analytics › Resources (`GET /api/resource-profiles`) charts the selected workspace's profiles on the host per work class, complexities overlaid: mean CPU with a ±1 sd band, p90 and mean memory and the alive share against minutes since admission, in cores and GiB or percent of host with the admit thresholds ([user interface](../user-interface/2_design.md#5b-analytics--resources)). Its history selector counts deliveries, never days: admission's fixed 50-delivery `profile_window` default, the last 200, or **Last 1,000** retained completed deliveries per kind (`?last=<n>|all`, 1 to 1,000; `all` is a compatibility alias for 1,000, not all retained history), each profile naming its delivery count and its crew models (`crews`: each model's share of the window and the size of its own crew profile). The API discloses the effective per-key `delivery_limit` and selectable `max_last` (1,000); admission itself always uses the fixed 50-delivery default window, while `?last=` only widens the charted history to an explicit 1–1,000 selection. Forecast curves against measured load with running tasks stacked remain future work. |

`max_active_leaf_runs` keeps its meaning: the operator's ceiling, enforced
first.

## 8. Rollout

1. **Record.** Add per-task sampling and the host minute series. No change to
   admission. Profiles need a few days of deliveries.
2. **Profiles report.** `orbit run profiles`. It shows whether profiles are
   stable enough to forecast with: how spread out each minute is, how
   spikes line up across deliveries, and the p50 and p90 of each delivery's
   own single-minute peak beside the averaged peak (§3.3). It also flags
   no-diff work that builds (§3.2), so those defects get fixed before
   profiles absorb them.
3. **Shadow.** `mode = shadow` computes forecasts and decisions every pass
   and records them, but admits as today. A report compares each forecast at
   +5, +10, +20 and +30 minutes with the measured host series, and the
   shadow decisions with what admission actually did.
4. **Enforce** on dk-server-1 first, a follower with the smallest blast
   radius, then on dk-server-2.
5. **macOS.** Implemented: a sampler sums CPU time and `ri_phys_footprint`
   over the worker's process tree, using
   `orbit-common/src/process/ancestry.rs`, and writes the same
   `run_resource_minutes` rows as the Linux scope sampler. The Mac admits
   as today until those rows exist; recording does not change admission.

### Native macOS verification

Run `scripts/build-budget.py -- cargo test -p orbit-runtime --lib
host::resource::tests::usage -- --nocapture` on macOS. The native row
reads real host ticks beyond the cache window, asserts finite core utilization,
a positive CPU count and coherent memory byte totals, and checks failed Mach
calls return unknown. The same matrix covers proc fixtures and independent
Mach counter rollover without generating host load. Existing sampler and pull
forecast/accuracy suites cover shared deltas and unchanged shadow admission.

For operational verification after the candidate is installed through the
normal delivery process, retain public `orbit run profiles --json`,
`orbit run show <pull-drain> --no-reconcile --json`, and
`orbit run profiles --accuracy --json` output from the native Mac workspace.
With eligible profiles carrying recognized CPU accounting provenance and
the existing shadow configuration, an ordinary real pull request should
record `pull_admission_fit` and forecast points; keep existing ceilings and
policy. Let real delivery workers sample
through complete host minutes and the earliest recorded offset (+5 minutes),
then retain a fresh accuracy report with measured pairs. A unit/fixture pass,
a worker-only measurement, or forecasts with no paired host minutes does not
satisfy this operational verification. New native Mac worker minutes carry
`macos-mach-ns-v3` provenance, which counts reaped descendants and adopted
orphans. Historical unmarked and `macos-mach-ns-v1` Mac minutes remain
stored but their deliveries are excluded from profiles; `macos-mach-ns-v2`
minutes remain stored and eligible. Neither change rescales, backfills or
relabels stored minutes.

To measure how much of a delivery-shaped workload the worker's tree
captures, run `scripts/build-budget.py -- cargo test -p orbit-core --lib
app::run::pipeline::worker::tests::usage::tree::native_tree_attributes_a_build_like_workload
-- --ignored --exact --nocapture` on macOS. It prints one JSON line with the
workload's own CPU by component, what the session tree and parent links
alone recorded, and host-wide non-idle CPU over the same window, and it
asserts that the session tree captured 85–110% of the workload (§2 records
the measured figures).
Linux eligibility and raw history retention remain unchanged.

### 8.1 The accuracy report

Implemented for local and pull drains, with local passes in `workspace_auto/classify/` (recording),
`runtime/host/resource/forecast/record.rs` (the recorded points) and
`runtime/host/resource/accuracy/report.rs` (the report), read through
`Host::forecast_accuracy` and shown by
`orbit run profiles --accuracy`:

- **Record.** Every pass under `shadow` or `enforce` that built a forecast
  writes one `admission_forecasts` row (introduced in store schema v48): the drain's
  workspace and run, the forecast time, the mode, the host's cores and
  memory, and the forecast at +5, +10, +20 and +30 minutes for CPU and
  memory. An offset past the 120-minute horizon is not recorded. The row also
  holds the tasks the pass admitted after the pull admission section, and
  the tasks gap fit admitted and skipped; under `shadow` those differ. A
  pass that built no forecast, because no slot or candidate was free, and
  every pass with `mode = off`, records nothing. Recording is best effort,
  like `drain_last_pass`. Store schema v53 adds nullable
  `baseline_cpu_cores`, `baseline_memory_bytes` and `covered_deliveries_json`.
  New rows save the baseline actually counted (zero when unreadable) and
  workspace-scoped deliveries: running deliveries with their admission time
  and live run ids, outstanding reservations, and tasks this pass actually
  admitted, including a returned pull claim. Historical rows remain null;
  attribution is never reconstructed from today's baseline or running set.
- **Memory terms.** Each recorded point also keeps, in `memory_terms`, what
  its `memory_bytes` was computed from (§4.1), in bytes: `flat` (baseline plus
  deliveries held at measured use), `mean_sum` (`Σ μ_i`), `variance_sum`
  (`Σ v_i`, in bytes²), `p90_sum` (`Σ p_i`) and `p90_max` (`max p_i`). They
  live inside the point's `points_json`, so the schema does not change and an
  older binary ignores them. Points recorded without them still load and pair;
  their terms are absent (`null` in report pairs), never zero.
- **What is forecast.** The recorded value is `F(t)` plus each task the
  pass actually admitted, counted as a reservation counts: the
  load the forecast expects given what admission did. Under `shadow` that is
  the `off` wave, not the gap-fit wave. A baseline that could not be read
  counts as zero, as it did for admission.
- **Pairs.** A point forecast at `forecast_at` for `+n` pairs with the
  `host_resource_minutes` row of the minute `forecast_at` truncated to the
  minute, plus `n`, only once that target minute has fully ended. One
  `report_at` snapshot bounds the forecasts and determines maturity for
  every point. Until `minute_at + 1 minute <= report_at`, the point is
  **pending**, even if a partial measured row already exists. After that
  boundary it is **missing** if no row exists, otherwise **paired**.
  `missing` is `unsampled` plus `partial` plus `gap`. `unsampled` is an ended
  minute with no host row and no delivery run live: host minutes are written
  only by delivery workers, so an idle drain's forecast has nothing to pair
  with. `partial` is an ended minute with no host row that a delivery
  overlapped, but that no delivery was running for the whole of. The sampler
  writes a host row only for a minute a worker saw whole — already running
  before the minute began, and still running when it ended — so the minute
  a delivery starts in and the minute it finishes in are partial unless
  another worker covered them whole. That is not a sampling defect. `gap`
  is an ended minute with no host row while a delivery was running for the
  whole minute, so the sampler should have written a row. The drain's own
  run and a run that never started are not deliveries. A run that finishes
  exactly as the minute starts, or starts exactly as the minute ends, does
  not cover it. A live delivery in a paired or still-pending minute does
  not move that point. Per offset, paired + pending + missing equals the
  selected recorded point count; the compatible `unmeasured` field is
  pending + missing. Default text prints only the 7-column summary (`OFFSET`, `PAIRS`,
  `CPU_MEAN_ERR (cores)`, `CPU_MAE (cores)`, `CPU_UNDER (%)`,
  `MEM_MEAN_ERR (GiB)`, `MEM_UNDER (%)`), with no maturity breakdown;
  `--wide` text keeps `PAIRS`, `PENDING`, `MISSING` and the error columns,
  and adds `UNSAMPLED`, `PARTIAL` and `GAP`. JSON adds `unsampled`,
  `partial` and `gap`.
  A completed minute with a row is usable regardless of sample count; this
  report does not certify sampling completeness.
- **Errors**, per offset and for CPU (cores) and memory (bytes): the mean
  and mean absolute error (MAE) of forecast minus measured, the share of pairs
  under-forecast, and the worst miss with its minute and drain. Existing
  `cpu` and `memory` JSON summaries and text columns remain raw comparisons
  with the whole host, including load admitted after the forecast.
  Default summary text shows raw `CPU_MAE`; raw `MEM_MAE` and the
  worst-miss (`CPU_WORST`, `MEM_WORST`) columns appear only with `--wide`.
- **Attributed errors** compare the same forecast with its saved baseline
  plus only the covered deliveries' measured `run_resource_minutes` load.
  Later admissions and changes to non-delivery host load are excluded.
  JSON adds `attributed_cpu` and `attributed_memory`, with `mean_error`,
  `mean_absolute_error`, `under_rate` and `worst_miss`; `--wide` text adds
  `ATTR_PAIRS`, `ATTR_CPU_MEAN_ERR`, `ATTR_CPU_MAE`, `ATTR_CPU_UNDER`,
  `ATTR_CPU_WORST` and the corresponding `ATTR_MEM_*` columns beside the
  raw columns. Default summary text omits the `ATTR_*` columns.
  `attributed_paired` / `ATTR_PAIRS` counts only mature host pairs whose
  forecast has all three attribution fields; legacy rows still form raw
  pairs but contribute no attributed errors. No attributed pairs means null
  summaries (text `-`). JSON pairs also carry nullable
  `attributed_cpu_cores` and `attributed_memory_bytes` for the comparator.
  Worker minutes are aligned to UTC host minutes by elapsed overlap,
  bounded by sample count at the worker sampling interval, the next worker
  minute and any recorded run finish. Memory uses the same overlap-weighted
  sum of measured peaks, not a synchronized instantaneous host peak.
  Already running deliveries include known runs and continuations sharing
  their admission timestamp. Reservations and this pass's admissions resolve
  to the first measured admission at or after their recorded reservation
  time, excluding later re-admissions of that task. Workspace/run identity
  prevents collisions and double counting. Missing worker measurements add
  no observed load, so attributed pairs certify metadata availability, not
  sampling completeness; retain raw pairs and investigate sparse measurements
  before tuning thresholds.
- **By covered deliveries.** Each offset's
  `attributed_memory_by_covered_deliveries` splits its attributed pairs by
  how many deliveries the forecast covered: `covered_deliveries`, `paired`
  and `under_rate`, fewest first. The `paired` counts sum to
  `attributed_paired`. It is in `--accuracy --json` and
  `GET /api/diagnostics/resource_forecast`; the text tables omit it. The
  count includes every covered delivery, also one held at its measured use
  or without a profile, which adds to `flat` or nothing rather than to the
  other terms.
- **Replaying a memory formula.** Read `pairs` from
  `orbit run profiles --accuracy --json` and keep those with both
  `memory_terms` and `attributed_memory_bytes`. First apply the formula in use when the point was recorded and check that
  it returns `forecast_memory_bytes`. The current formula is
  `flat + max(mean_sum + 2.6 · sqrt(max(variance_sum, 0)), p90_max)`;
  the older formula used 1.645 and capped the maximum at `p90_sum`.
  Round to whole bytes and floor at zero. Then apply the candidate
  formula to the same terms; a pair is under-forecast when its result is below
  `attributed_memory_bytes`. Compare both formulas on that same set of pairs,
  per `offset_minutes` and `covered_deliveries`, with the mean over-forecast
  beside the under-rate, since a higher forecast buys fewer misses with fewer
  admissions. A candidate can use only these five sums and the covered count:
  anything needing each delivery's own values, such as `Σ σ_i` for fully
  correlated deliveries, cannot be replayed. The measured load also reflects
  what the recorded formula admitted; a replay does not show what another
  formula would have admitted.
- **Shadow decisions**, per drain, over its `shadow` passes: the distinct
  tasks it admitted, those gap fit would have held, and those gap fit would
  have admitted in a pass that did not. Those columns stay on shadow passes.
- **Enforce decisions**, per drain, over its local `enforce` passes: the
  distinct tasks it admitted (`ENFORCE_ADMITTED` / `enforce_admitted`) and
  the distinct tasks gap fit held (`GAP_HELD` / `gap_held`, from
  `fit_skipped`). A task held on one pass and admitted on another counts in
  both. Enforce pull requests held because no work fit are `PULL_HELD` /
  `pull_held`. Existing shadow JSON fields are unchanged.
- **Selection and retention.** Without filters the report reads the newest
  5,000 forecasts of every drain and recorded mode, whatever their age, so
  a break between drains never empties it. `--last <N>` selects the newest
  `N` forecasts instead; the effective `since` is then the oldest selected
  forecast. Optional `--since` selects forecasts at or after an RFC3339
  timestamp (every one of them, unless `--last` also caps the count); `--drain` matches an exact
  drain run id and `--mode shadow|enforce` matches the stored mode. Supplied
  filters intersect, applying equally to forecasts, pairs, errors and local
  or pull decisions. Forecasts after `report_at` are excluded. Text echoes
  both time bounds, drain and mode (`all` when unrestricted). JSON retains
  `since`, `forecasts`, `offsets`, `drains` and `pairs`, adding `report_at`,
  effective `selection` (`since`, `drain`, `mode`; null means unrestricted),
  and per-offset `pending`, `missing`, `unsampled`, `partial` and `gap`. Empty cohorts have zero counts,
  empty pairs and drains, and null error summaries. Invalid timestamps,
  modes, empty drain ids and a since later than report time are rejected;
  selectors require `--accuracy`. Rows are pruned with the resource history
  by `orbit gc runs --apply` after 30 days, whatever `retention.runs_days`
  says, except the newest 10,000 forecasts and the host minutes they need.
  The dashboard's accuracy figures read the default selection. An earlier explicit since can read older surviving rows, but cannot
  restore pruned history. The report reads evidence without changing it.
- **Attribution limits.** Forecast rows record mode and drain, but do not
  attest source revision, build-budget settings or admission thresholds.
  A time/drain cohort is an operator selection, not proof of a homogeneous
  generation; configuration can change within it. No absent historical
  metadata is inferred or backfilled. Per-task resource profiles have a
  separate delivery population: sparse samples and wide spread remain
  limitations even when a selected host-forecast cohort has many pairs.
  See the [operator runbook](../../runbooks/RB-09-forecast-accuracy.md) for cohort
  collection. Live post-deploy evaluation and tuning remain separate work.
- **Pull drains** record one row per request forecast in shadow or enforce,
  including forecasts whose request was held. Store schema v50 adds a nullable
  pull decision alongside local task decisions: whether the request was sent
  and whether no kind of work fit (`forecast_no_headroom`). A returned claim
  is added to the original forecast with the same lookup as
  `pulled_claim_reservation`, before the next request is forecast. The accuracy
  report pairs these points identically to local passes. Per drain,
  `PULL_REQUESTS` counts pull forecasts, `PULL_SENT` counts requests sent
  (including idle or failed attempts), and `PULL_WOULD_HOLD` counts shadow
  requests enforce would have held, including ones that returned no claim.
  `PULL_HELD` counts the same `forecast_no_headroom` outcome on enforce
  requests. Pull request counts are separate from the distinct local-task
  `WOULD_HOLD`, `WOULD_ADD` and `GAP_HELD` sets.
- **Limiters**, per drain, from its `drain_pass_counters` (§7), joined in
  `unit/workspace_auto/limiter.rs`: `PASSES`, then each outcome's share of
  those passes with its count (`ADMITTED`, `FAILED`, `HELD`, `THROTTLE`,
  `NO_CANDIDATE`, `CEILING_FULL`, `GAP_FIT_HELD`, `DEFERRED`), which sum to
  100%, and `DETAIL`: held passes by reason, throttled passes by resource,
  and each waiting reason's overlapping share. JSON `limiters[]` carries
  `workspace_id`, `run_id`, the `counters`, every outcome's share in
  `shares` and `waiting_shares`. The drains are those with a selected
  forecast and, without `--mode`, this workspace's local and pull drains
  created by `report_at` and not finished before `since`, matching
  `--drain`. A drain that has counted no pass is left out. The counters
  cover the drain's whole lineage, not the selected forecast window.

## 9. Concerns & Honest Limitations

- **Averaging blurs spikes.** Tasks of one class and complexity differ in
  length, so the validation build lands at different minutes. A per-minute average of
  misaligned spikes is a lower, wider hump. The forecast then underestimates
  peaks and overestimates how long moderate load lasts. The calibrated memory
  tail estimate and throttle backstop absorb part of this. Profiles aligned
  to pipeline steps instead of minutes would fix it
  ([3_vision.md §1](./3_vision.md#1-open-questions), question 1). The
  profiles report in step 2 shows how bad it is before anything enforces.
- **Summed memory assumes independence.** The calibrated tail estimate in §4.1
  (mean plus an empirical multiplier of 2.6 standard deviations, flat memory
  added afterward, no p90-sum ceiling) assumes deliveries' memory is
  independent. Deliveries that peak together, such as validation builds started
  in the same minute, can exceed it; the floor at the largest survival-weighted
  profile p90 and the throttle backstop limit the miss.
- **Labels are coarse.** Complexity is set at filing or by the task pilot,
  and is sometimes wrong. A code change filed without its real size, or a
  task that writes code while tagged `no-diff-expected`, carries the wrong
  profile until the outlier ages out of the window.
- **The baseline is assumed flat.** Load that isn't from tasks, such as a
  manual build or an IDE indexing, can change during the horizon.
- **Only CPU and memory.** Disk I/O and fsync stalls (the Mac), provider
  rate limits and base-branch conflicts are not forecast. The disk throttle,
  provider-limit exclusions and the conflict and footprint checks still
  apply.
- **Profiles are per host and need warm-up.** A new host, workspace, class
  or complexity is admitted pessimistically, borrowing the heaviest profile
  of its class, until it has 10 deliveries.
- **Linux scopes, macOS process tree.** macOS has no worker scopes and
  samples the worker's process tree instead. A tree the sandbox will not
  let the worker read adds no sample. With `machine.worker_containment = "off"`,
  Linux records nothing either.
- **Throughput is not measured.** The design fills headroom under the
  thresholds. It does not check that more concurrency lands more work. When
  the bottleneck is something else, such as conflicts or review, it fills
  the host anyway, up to the operator's maximum.
- **Starvation guard is crude.** Once the head is protected, a drain admits
  nothing else until the running deliveries and reservations it waits on are
  gone. Other drains on the host are not held by it, so while they keep
  admitting, its wait has no bound. A head whose miss stops improving is
  reported as stuck (§5.3), not admitted.
- **An idle host admits whatever comes first.** The idle-host rule admits a
  candidate larger than the thresholds, and judges one without the baseline
  `B`, which includes memory used outside Orbit. Such a delivery can push the
  host past the thresholds; the resource throttle is the backstop.
- **Thresholds are guesses.** 90% CPU and 75% memory are starting points.
  The shadow report is where they get tuned.

## Task References

- [ORB-15757] — authored this proposal.
- [ORB-15764] — filed to stop claimed `no-diff-expected` deliveries from
  running the owner's required validation.
- [ORB-15765] — filed to stop instructing `no-diff-expected` tasks to run
  workspace gates.
- [ORB-15766] — filed to stop counting build-heavy QA sweeps as CPU-light.
- [ORB-15774] — gap-fit admission for pull drains (§6).
- [ORB-15894] — reports a protected head whose miss stops improving (§5.3).
- [ORB-16379] — scoped provider-unavailable holds to the host whose login
  failed (§5).
- [ORB-16608] — enabled pull-drain forecast fit to offer an auto-task
  template the executor has no profile for when its base-class fallback
  fits, allowing the owner to admit it while still refusing profiled
  templates that do not fit (§6).
- [ORB-16778] — evaluated crew/tag profile keys, per-horizon CPU bias
  correction and phase-aligned profiles (§4.2).
- [ORB-18010] — recorded the 2026-10-25 CPU bias-correction replay in
  §4.2.
- [ORB-19199] — implemented count-based windows for forecasts, resource profiles
  and other per-task analytics.
- [ORB-19264] — replaced the newest-crew and Orbit-version profile regime
  with per-crew profiles and a union fallback.
- [ORB-19463] — reduced repeated resource-profile freshness-probe work.
- [ORB-19545] — fixed cache freshness for sampled runs without minute zero.
- [ORB-19546] — documented the crew-model map as a profile-cache rebuild trigger.
- [ORB-19555] — refreshed cached template classes when `no-diff-expected`
  tags change.
- [ORB-21826] — bounded resource-profile refresh request tails and re-read
  only changed runs during a rebuild, falling back to one full ordered scan
  when more than half of the runs changed.
- [ORB-22808] — fixed the remaining auto-concurrency bounds at their former defaults and deprecated their keys

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
