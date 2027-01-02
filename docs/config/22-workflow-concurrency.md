---
type: context
summary: "How to let tasks overlap on a file, hold work while the host is busy, and let the clock start drains."
reader: "an operator controlling concurrent task admission, host resource throttling, and clock-started drains"
question: "how do I control file overlap, host load throttling, and clock-started drains?"
created_date: 2026-12-10
---

# Workflow concurrency, throttling, and drains

Control file overlap with `workflow.unlocked_context_paths` and `workflow.generated_paths`, throttle admission under host pressure with `[workflow.resource_throttle]`, and let the clock start drains with `[workflow.standing_drain]`.

Here a footprint is a task's declared `context_files`, a drain is an `orbit run auto` delivery run, and the owner is the host holding task records while followers pull work. See [Workflow configuration](03-workflow.md#terms-on-this-page) for core workflow terms.

**On this page**

- [Let tasks overlap on a file](#let-tasks-overlap-on-a-file)
- [Hold work while the host is busy](#hold-work-while-the-host-is-busy)
- [Let the clock start drains](#let-the-clock-start-drains)

## Let tasks overlap on a file

Two tasks whose footprints overlap normally cannot run together. The second waits for the first. That holds for a local drain wave, a pull admission, a reservation and a claim.

| Key | Default | What it does |
|---|---|---|
| `workflow.unlocked_context_paths` | `["**/*.md"]` | Path globs whose `context_files` entries take no context lock. |
| `workflow.generated_paths` | `{}` | Generated files, as path glob = regenerate command. They take no context lock, and conflict recovery regenerates a matching conflict instead of merging it. |

<a id="unlocked-context-paths"></a>

### Unlocked context paths

`workflow.unlocked_context_paths` lists workspace-relative globs. `*` matches within one path component and `**` spans components. So `**/*.md` is every Markdown file, and `docs/**` is everything under `docs/`. A leading `!` keeps what it matches locked, wherever it stands in the list. A [generated path](#generated-paths-are-regenerated-not-merged) counts as listed unless a `!` pattern matches it.

A `context_files` entry whose path matches stays in the task's context, and the agent still receives it. It takes no context lock.

Every check that admits or defers work on a footprint reads this one rule: local drain waves, readiness, backlog admission, `orbit task eligible`, lock reservations, owner pull admission, execution claims and the work-start guard. So two tasks that share only a design doc, beside their own code, run together. Landing reconciles the text by merge and conflict recovery.

The value is read when an Orbit process opens the workspace.

#### A task made only of unlocked paths still locks

A task whose every entry matches, such as a rewrite of one document, still locks them all. Two rewrites of one file are where a merge can silently produce contradictory text.

A mixed task touching that file is not held back by the rewrite, since it does not request the file.

The same holds for a task that lists only generated paths, or only one registration file such as `mod.rs`.

#### Folders and selectors with no path

- A `symbol:` selector follows its file.
- A `dir:` selector takes no lock only when one entry covers everything below the folder. Write `docs/**` to free `docs/`; a plain `docs` does not. The folder still locks when a `!` pattern could match something inside it.
- `module:` and `command:` selectors have no path, so they always lock.

#### What to leave out of the list

Leave build and CI definitions (`Makefile`, `.github/workflows/*.yml`) and code out of the list. They define the gates, so a bad merge there breaks every delivery.

`[]` locks every entry except the generated paths. To lock one of those too, add it with a leading `!`.

Good candidates are files that merge cleanly, such as append-only `mod.rs` registration lists. An unlocked path trades prevention for repair: two tasks may both change it, and the second to land resolves the conflict through `base_conflict`, a rebase or a landing repair.

The list also decides which repairs get the shorter `workflow.unlocked_path_validation_commands`, where generated paths do not count. See [revalidating an unlocked-path repair](05-workflow-validation.md#revalidating-an-unlocked-path-repair).

#### Claims from another host

- A follower's claim keeps its full declared footprint on record. The owner compares it under the same rule, so an unlocked path in it holds back nothing unless the whole claim is unlocked.
- Drain admission and readiness defer a task the claim does hold back as `context_lock_conflict`, naming the claim's task and run, until the claim settles.
- A claim on known `no-diff-expected` work holds only its own task. Drain admission and the work-start guard both apply this exemption.
- A missing or unsettled holder is treated as ordinary.
- The owner's setting decides. A follower never sends its own.

#### Files you reserve by hand

A reservation made with `orbit task locks reserve --file` holds exactly the files you name, unlocked ones included. Another reservation by hand that names one of them is refused, and so is a task made only of unlocked paths that needs it. A mixed task does not lock the file, so it does not wait.

#### Check what a drain admitted

For a local drain wave, `orbit run events <run-id> --type admission.footprint --json` shows each admitted task's effective selectors. It also shows whether its wave footprint check ran.

A resumed publication can bypass that check. It is recorded as `skipped`. Audit-write failures are logged as warnings.

<a id="footprint-lock-modes"></a>

### Move `workflow.lock_modes` to unlocked paths

`[[workflow.lock_modes]]` was a second, regex-based list of paths tasks could share. It is removed: Orbit ignores the table with a warning, and `orbit config get` and `set` refuse it. Until you move them, its `shared` paths lock unless `workflow.unlocked_context_paths` or `workflow.generated_paths` also lists them, so fewer tasks run in parallel.

`orbit doctor --fix-retired-config-keys` moves a workspace's `shared` entries to `workflow.unlocked_context_paths` in one write and backs up the file first. It adds to the list in force, so nothing that was unlocked becomes locked. Entries that are only `exclusive` are deleted, since every path locks by default.

It moves only patterns that name exact paths, such as `^src/lib\.rs$` or `^scripts/(ci/)?check\.sh$`. If such a path is a folder, the folder stays locked until you write the entry as `folder/**`. In every other case it changes no file and says why:

| What it finds | What to do |
|---|---|
| A pattern that matches an open set of paths, such as `(^\|/)mod\.rs$` | List the glob yourself, here `**/mod.rs`. |
| `shared` and `exclusive` entries together | List the shared paths, and each exception with a leading `!`. |
| `workflow.unlocked_path_validation_commands` is set | Decide whether those paths may get the shorter validation too, then list them. |
| A `!` pattern that covers one of the paths | Decide which of the two you want. |
| The table is in the global `config.toml` | List the paths in each workspace that needs them. A workspace that sets its own list does not inherit the global one. |

Then delete the table and rerun the command.

#### While some hosts run an older Orbit

The owner decides for its followers, so upgrade the owner first. Versions that still read `workflow.lock_modes` differ in three ways:

- An older owner that still has the table lets two tasks made only of shared paths run together. It makes a mixed task wait for a claim or a reservation on an unlocked path.
- An older Orbit ignores the meaning of a leading `!`: it takes `!docs/critical.md` as a file name, so that file stays unlocked there.
- An older Orbit refuses `!**/critical.md` as an invalid glob and does not load the config file. Add `!` entries only after every host that reads the file is upgraded. The repair never adds one.

<a id="generated-paths-are-regenerated-not-merged"></a>

### Generated paths are regenerated, not merged

`workflow.generated_paths` maps a generated file's path glob to the command that rebuilds it. The default is empty: the agent resolves every conflict.

```toml
[workflow.generated_paths]
"docs/INDEX.md" = "make docs-index"
"docs/design/FEATURES.md" = "make docs-index"
```

#### What conflict recovery does

When a stopped rebase conflicts on a matching path, the conflict recovery agent is told not to hand-merge it. Its input lists the path under `regenerated_paths`.

After the agent has resolved the other files and exits, the host continuation does these steps.

1. It takes the upstream side of the file, or the replayed side when upstream deleted it.
2. It runs each distinct command once in the checkout, with the validation environment, for at most ten minutes.
3. It stages the output with the rest of the resolution.

Other files the command rewrites join the continued commit. The certified continuation lists the regenerated paths.

#### What fails the repair

A command that exits non-zero, times out, leaves conflict markers in the file, or changes HEAD, the branch or the index fails the repair. The stopped rebase then goes to the failure handoff, as any refused continuation does.


<a id="workflowresource_throttle--host-pressure"></a>

## Hold work while the host is busy

`[workflow.resource_throttle]` holds new admission while the host is under pressure. Running work is never cancelled.

CPU, memory, disk I/O (Linux) or a watched filesystem can reach its high mark and stay there. Admission that uses those thresholds is held until the reading falls below the resume mark.

Drain, ship and readiness behavior is in the [host resource pressure runbook](../runbooks/RB-42-host-shutdown-and-pressure.md#host-resource-pressure).

### Set the marks

| Key | Default | What it does |
|---|---|---|
| `workflow.resource_throttle.enabled` | `true` | **Advanced.** Enable the throttle verdict. `false` restores unthrottled admission. Telemetry and severity are still reported. |
| `workflow.resource_throttle.cpu_source` | `"load"` | CPU signal: `load` or `utilization`. See [the CPU source](#choose-the-cpu-source). |
| `workflow.resource_throttle.cpu_high_percent` | `90` | CPU high-water mark. |
| `workflow.resource_throttle.cpu_resume_percent` | `85` | Resume below this CPU percentage. |
| `workflow.resource_throttle.memory_high_percent` | `90` | Memory high-water mark. |
| `workflow.resource_throttle.memory_resume_percent` | `85` | Resume below this memory percentage. |
| `workflow.resource_throttle.disk_high_percent` | `90` | High-water mark for each watched filesystem. |
| `workflow.resource_throttle.disk_resume_percent` | `85` | Resume below this filesystem percentage. |

- Percentages are integers from `1` to `100`. Each resume mark must be below its high mark.
- The global `memory_high_percent` must stay above auto-concurrency's fixed 75% memory limit, since both memory thresholds count non-reclaimable memory.

### What stays running while CPU is held

A local drain may still admit eligible CPU-light auto-tasks while CPU alone is held and reserved slots remain. Memory, disk and I/O pressure also hold CPU-light work. Pull drains do not use the budget.

A local drain still starts up to 2 `no-diff-expected` auto-tasks, such as reviews and curation, while CPU is the only held resource. Auto-tasks that build or run the product by design, such as `qa-sweep` and `qa-full-sweep`, are excluded: while CPU is held, they are not admitted from this budget.

The 2-task limit and the I/O marks below were the keys `cpu_light_leaves`, `io_full_high_percent` and `io_full_resume_percent` until they were removed. Those keys are now ordinary unknown settings.

### Disk I/O pressure

On Linux, disk I/O stall is the `full avg60` reading in `/proc/pressure/io`. It is the share of the last minute in which every runnable task was stalled on I/O.

- It throttles at 20% and resumes below 10%. These marks are fixed.
- Hosts without pressure stall information, such as macOS and kernels without PSI, are not gated. They report no I/O reading.
- A held reading reads `io full` in readiness and in the drain's last pass.

#### Why disk I/O uses full, not some

The CPU, memory and filesystem-space marks cannot see disk bandwidth. A host whose storage saturates before its CPU keeps admitting deliveries into I/O contention.

`some` counts time when at least one task waits on I/O, which a healthy build host does constantly. `full` counts time when no runnable task could make progress. It rises only when the disk, not one slow process, is the bottleneck.

`avg60` smooths bursts such as a single link step. The ten-second sustain window below still applies.

A 47% `full avg60` on a single NVMe running a dozen validating deliveries is the saturation this guards. The fixed 20% and 10% marks hold new admissions well before that, and release once the backlog drains.

On storage that sustains more concurrent builds, lower the drain ceiling instead. The mark guards admission only. Running deliveries are never cancelled or paused.

### Choose the CPU source

`cpu_source` picks how CPU pressure is read.

- `load` is the default. On Linux it is `/proc/loadavg` divided by online CPUs. It includes the run queue and I/O wait, and can exceed 100%.
- `utilization` uses the same busy tick accounting as auto-concurrency, whose own CPU threshold measures forecast utilization.
- On macOS, Mach utilization is used for either choice.

#### How utilization is sampled

Utilization measures the interval between fresh samples, normally five seconds during admission. It has the same ten-second sustain window and high and resume marks as load mode.

On Linux, utilization is unknown, and fails open until a usable pair arrives, after any of these:

- the first sample;
- a missing counter, or a counter reset;
- a CPU-count change;
- a gap over fifteen seconds.

It never falls back to load. I/O pressure remains independently gated by `io full`.

#### Where the CPU source shows

Readiness reports `capacity.resource_cpu_source` in JSON and a CPU source line in text. It does so while admission is healthy and while the throttle is disabled. `orbit doctor --check resource-throttle` reports the effective source as well.

### How a verdict is reached

Below the resume mark a resource is `ok`. Between resume and high it is `elevated`. At or above high it is `critical`.

- A resource is held once its high readings span ten seconds, and it stays held until it is below resume.
- Repeated reads of one cached sample do not count. A gap over fifteen seconds restarts the window.
- A sample that is unavailable, invalid, future-dated or older than fifteen seconds is `unknown`. That releases the resource's hold, so the throttle fails open.

Readiness, `orbit run show`, `orbit run auto`, MCP and the dashboard Drain card name the held resource, value, threshold and since-when.

### Where readings come from

Readings are usage estimates, not OS memory-pressure classes. They are cached two seconds. They are read from procfs, Mach/sysctl and statvfs (via fs2), never a subprocess.

| Resource | Linux | macOS |
|---|---|---|
| CPU | `load`: one-minute load ÷ online CPUs × 100. `utilization`: busy `/proc/stat` tick deltas, excluding idle and I/O wait. | Busy fraction of aggregate Mach CPU tick deltas. See [macOS CPU baselines](#macos-cpu-baselines). |
| Memory | `(MemTotal - MemAvailable) / MemTotal` | Physical memory minus free and reclaimable inactive pages. Compressed and wired memory count as used. |
| Disk | `(total - available) / total`, with space available to the current user. | Same. |

For disk, Orbit reads each checkout's filesystem, `.orbit/state/worktrees` (or its nearest existing ancestor) and the global Orbit root (`~/.orbit` or the serving root override).

On macOS, speculative pages are already free, and purgeable pages overlap other categories. See Apple's [VM](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/vm_statistics.h) and [host CPU](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/host_info.h) statistics.

#### macOS CPU baselines

A fresh process reuses a CPU tick window from the host's shared pressure history when its baseline is at most fifteen seconds old. Without a usable baseline it waits about 1.1 seconds and reads again. That crosses the kernel's shared statistics cache window.

[XNU caches host statistics after a shared query quota is reached](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/host.c). So identical CPU tick counters do not mean zero utilization.

The shared history retains both ends of the last measured window. Repeated kernel counters reuse a real delta without refreshing the baseline's timestamp.

Missing, stale or future-dated baselines require a new sampling pair across the one-second cache window. Orbit does not poll or raise the query rate. A failed native read remains `unknown` with reason `unavailable`.

### Scheduled host shutdown

A scheduled host shutdown is a separate hold. It stands new unattended work down only when the schedule is 180 minutes away or sooner. So a reboot set for tomorrow does not idle the host all day.

Readiness still names a later schedule. See [scheduled host shutdown](../runbooks/RB-42-host-shutdown-and-pressure.md#scheduled-host-shutdown-or-reboot).

### Workspace overrides

A workspace override applies only to that workspace's admission.

- Workspaces with identical high and resume marks share each resource's hysteresis history. CPU history also requires the same source.
- Different marks or CPU sources keep independent sustain windows and holds against the same host readings.
- The host dashboard uses the serving machine's global values, read when its monitor first opens. Restart it after changing them.

### Read the host report

`GET /api/host/resources` reports one `disk` object: the highest known percentage, severity and path. It is `null` when none is known. A disk hold names only the highest held path, though every watched path takes part in admission.

- The endpoint covers every active registered local checkout, whatever `?workspace=` says, or with none. It never covers remote hosts.
- It returns severity, sample time and age, thresholds, verdict and reason.
- It carries `provider_limits`, the same live readings as readiness's `provider_limits`, for the dashboard's top bar. They are read through the default workspace's effective config for thresholds and crew coverage.
- It also carries additive `provider_pressures` (from the top bar's pressure view, which merges `shares_default_login` and excludes Antigravity Claude and GPT windows before choosing bar pressure) and `crew_pressures` arrays. See [usage pressure](20-provider-limits.md#usage-pressure-draws).
- These fields are `null` when no workspace can be opened or the store cannot be read.

### See it on the dashboard

The rail foot's host block shows the selected host's readings ([UI design §6](../design/user-interface/2_design.md#6-top-level-navigation)).

- `load` is CPU as a multiple of online cores. It is `cpu`, a busy percentage, when `cpu_source = "utilization"`.
- `mem` and `disk` are shown, and an `io` row on hosts that report disk I/O pressure.
- Each shows severity and held resources.
- The block polls every five seconds. It marks aging data unknown even while a request is pending.

The top bar shows one warning chip only while a reading is elevated or worse.

**Settings › Machine** shows the enable switch and each resource's high and resume marks, with source, live reading, severity and verdict.

- It has six marks for CPU, memory and disk.
- On Linux hosts that report disk I/O pressure it adds an `io` row with its fixed 20% and 10% marks. These cannot be edited.
- Its edits share the topic pages' `PUT /api/config/keys/{key}` validation. They write the **global** file by default, because this host's readings and admission read global settings.
- A workspace override is marked, and wins for that workspace's runtimes.


<a id="workflowstanding_drain--the-opt-in-drain-keeper"></a>

## Let the clock start drains

`[workflow.standing_drain]` is the opt-in drain keeper. When enabled, the owner host's clock tick submits one bounded `workspace_auto_pipeline` drain, through the same path as `orbit run auto`. It does so only when all of these hold.

- No drain is pending, running or held.
- `backlog` or `proposed` work is waiting.
- The workspace's drain intent is `on`.

```toml
[workflow.standing_drain]
enabled = false
window = "24h"
# concurrency = 5            (unset: the drain job's default)
complete = false
approve_proposed = false
auto_fix = false
min_resubmit_interval = "10m"
max_failed_resubmits = 3
```

| Key | Default | What it does |
|---|---|---|
| `workflow.standing_drain.enabled` | `false` | Lets the owner host's clock tick submit keeper drains. `false` on every workspace and host: nothing is submitted and no keeper attention item appears. |
| `workflow.standing_drain.window` | `"24h"` | **Advanced.** Window of each keeper drain (`1m`–`24h`), the `run auto --for` value. |
| `workflow.standing_drain.concurrency` | unset | **Advanced.** Worker ceiling of each keeper drain (`1`–`64`). Unset uses the drain job's default of 5, as `run auto` without `--concurrency` does. |
| `workflow.standing_drain.complete` | `false` | **Advanced.** Keeper drains land shipped tasks and mark them `done`, as `run auto --complete` does. |
| `workflow.standing_drain.approve_proposed` | `false` | **Advanced.** Keeper drains approve `proposed` tasks that pass the task pilot, as `run auto --approve-proposed` does. |
| `workflow.standing_drain.auto_fix` | `false` | **Advanced.** Keeper drains repair failing checks and conflicts on their pull requests, as `run auto --auto-fix` does. |
| `workflow.standing_drain.min_resubmit_interval` | `"10m"` | **Advanced.** Least time from the newest drain's end to the keeper's next submission (`1m`–`24h`). |
| `workflow.standing_drain.max_failed_resubmits` | `3` | **Advanced.** Crash breaker threshold (`1`–`100`). See [the crash breaker](#the-crash-breaker). |

The forecast mode of a keeper drain stays `machine.auto_concurrency.mode`.

### Who may turn it on

**Setting `enabled` and `approve_proposed` is the operator's (the owner's) decision**, as creating a routine is. `enabled` lets the clock start drains with nobody present. `approve_proposed` lets those drains approve work.

No agent session sets them. No session sets `enabled = true` on a live host for a test. QA runs under a disposable home.

Orbit has no operator-only class of config key, so this is a rule, not something the config layer enforces.

### When the keeper stops and starts

The keeper never resumes a pause. A hand stop, `orbit run auto --stop` or the dashboard's Stop, records the intent `paused`. Only a hand start, from the CLI, dashboard or MCP, sets it back to `on`.

- A workspace whose intent was never recorded (`off`) is not acted on either.
- A window end or a crashed drain does not pause. The keeper resubmits after `min_resubmit_interval`.
- Settings are re-read each tick, so turning `enabled` off stops the keeper at its next tick.
- A replica checkout never submits.

### The crash breaker

Once `max_failed_resubmits` keeper drains end `failed` or `interrupted` within one hour of each other, the keeper submits nothing. An upgrade interruption does not count. The breaker stays open however much time passes, until a person starts a drain. A later pause preserves that reset, so only keeper failures created after the latest hand start count. For paused records created before this reset was stored, the view can only use the last hour of history.

### What a keeper drain may do

The keeper admits no task. The drain it submits goes through the unchanged admission ladder. Its flags come from these keys and never from the last run.

### How to see the keeper

- Its submissions are recorded as the keeper's: trigger routine and actor `standing-drain-keeper`.
- Each leaves a `drain.keeper.submit` audit event with the effective window, concurrency, `complete`, `approve_proposed` and `auto_fix`.
- A skip leaves `drain.keeper.skip` with its `reason`, when the reason differs from the keeper's previous decision.
- While it is enabled, `orbit run readiness`, `orbit doctor --check standing-drain` and the attention kinds `drain_paused` and `drain_breaker_open` report it. `drain_paused` means paused over 12 hours with work waiting.

Operation: [distributed-drain runbook](../runbooks/RB-41-standing-drain.md#standing-drain-keeper-phase-2).
