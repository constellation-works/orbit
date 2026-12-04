---
id: RB-13-perf-timing-protocol
type: runbook
summary: Produce hard-timing evidence for a perf task — frozen store fixture, exact release build pair, serial base/candidate/control runs — and attach it for review.
tags: [performance, development, validation]
paths: ["scripts/perf/**"]
related_features: []
related_artifacts: [ORB-26322, ORB-26395, ORB-25652, ORB-25672, ORB-25638, ORB-26617]
last_validated: 2026-11-22
---

# Measure a Perf Task With the Paired Timing Protocol

Use this when a task's acceptance criteria gate on a hard timing number (a p95 bound for a
CLI command or an HTTP route). It is the default evidence route the task authoring guide
and task-pilot's hard-timing check accept, so a perf brief cites this runbook instead of
inventing a fixture, build and sampling procedure. Informational timings do not need it.

The protocol has four scripts under `scripts/perf/`:

| Script | Does |
|---|---|
| `fixture.py snapshot` | Freezes one workspace of a store into a fixture, reading the source read-only. |
| `fixture.py restore` / `clean` | Makes / removes a disposable root (own `HOME` and workspace) from that fixture. |
| `fixture.py prepare` | Converges a restored root's managed defaults and records its envelope proofs with one binary, untimed. |
| `build-pair.sh` | Builds the release `orbit` binary for the baseline and the candidate revision, or for an uncommitted working tree. |
| `paired.py` | Writes a bounded snapshot-manifest summary, checks output parity, then times base, candidate and an unchanged-build control. |

## Owner, host and safety

- **Host.** The run happens on the ws_orbit owner host (currently dk-server-2, which
  measured ORB-25652 and ORB-25672), so timings compare against the same machine class.
- **Owner.** The implementing leaf of the perf task owns its serial run. It holds the
  perf lane (below) while it builds and samples, and touches only restored fixture roots
  and the `orbit web serve` processes `paired.py` starts on them. It never touches the live
  store, `orbit-web.service`, the scheduler or a drain.
- **Live load.** A live drain shares the host. The control arm absorbs that: a noisy host
  widens the control spread and yields `inconclusive`, never a false `pass`.
- **Read-only source.** `fixture.py snapshot` opens every source SQLite file through a
  `mode=ro` URI connection (`open_source_read_only` in `scripts/perf/fixture.py`) and
  copies other files by reading them. It never writes to, write-locks or reconciles the
  store, and never starts or signals a service.
- **No credentials.** The snapshot copies no credential or env file: `.zprofile` and other
  shell profiles, `clock.env`, `*.env`, token, secret, credential and key files, and
  `plugin-secrets/`, `ssh/` and `.gnupg/` trees are skipped wherever they sit, and a copied
  `.git/config` loses any userinfo in its remote URLs. The manifest counts what was skipped.
- **Protected roots.** `restore`, `prepare` and `clean` refuse a target that is, resolves (through
  symlinks) under, or contains the live global root (`~/.orbit`) or any checkout `.orbit/`
  the live registry names. A run worktree's own scratch, `.orbit/state/worktrees/<run>/.orbit/tmp/`,
  is allowed. `clean` also refuses a directory that `restore` did not create. A registry that
  exists but is unreadable, malformed, or not a registry object refuses the run; it never reads
  as naming no checkouts. Only a missing `~/.orbit/workspaces.json` names none.
- **No network.** CLI-mode samples run under `unshare --map-current-user --net` when the
  host allows unprivileged namespaces, and `paired-summary.json` records whether it did.
  HTTP-mode servers stay on host loopback so the harness can reach them. Nothing in the
  protocol starts an agent, so no provider is contacted.

### Serial lane

`build-pair.sh` and `paired.py` hold one host-wide `flock` lane for their whole run, so two
perf tasks never build or sample at once. `scripts/perf/perf_common.py` owns the lane, the disk gate and the empty-output check;
`build-pair.sh` calls it (`lane-exec`, `disk-gate`, `require-absent-or-empty`) rather than repeating them. The lock is
`$HOME/.orbit/cache/perf-lane/lane.lock` of the user's passwd home. It sits beside the
build budget's locks, outside every store and state directory, and is writable from
Orbit's Linux activity sandbox (`/var/tmp` is read-only there). `ORBIT_PERF_LANE_LOCK`
overrides it; every perf run on a host must use the same path. While held, the file names
its holder:

```json
{"entry": "paired.py", "host": "<host>", "pid": 58353, "run_id": "jrun-…", "started_at": "2026-11-21T09:54:42Z", "task_id": "ORB-…"}
```

**Admission serialises perf tasks.** The drain treats the lane as an admission resource so
a leaf never burns implementation time only to find the lane taken. A backlog task tagged
`performance` or `perf-review` (the tags the `perf-review` auto-task files for a hard
timing criterion) is not admitted while another task with either tag is `in-progress` or
carried by a live leaf, nor beside one in the same admission wave. A pull onto the same
host waits the same way: a live claim on that machine, and — when the pull is on the
owner host — an owner-wave perf task still in `backlog` or a live local delivery carrying
one. A perf task on another machine does not hold this host's lane. It waits as
`perf_lane_busy`; `orbit run readiness` and the drain's pass name the lane and the task
holding it (`blocking_task_ids`), and the task starts once that task leaves `in-progress`
and no owner-local wave still holds the lane. Other work is unaffected. A perf task filed
without either tag is not serialised, and a perf task that is only informational is
serialised too, which costs a wait and nothing else. `--lane-wait` stays as the second
defence for runs outside the drain (an operator's measurement, an explicit `orbit run ship`).

A run that cannot take the lane within `--lane-wait` seconds (default 900, or
`ORBIT_PERF_LANE_WAIT_SECONDS`) exits 2 with `perf lane busy: <holder>`.

### Fixture IO and drain admission

A paired run verifies the complete snapshot and performs one full restore and path
rewrite into a fixed root (`<results>/.work/root`, where `<results>` is the `--out`
directory), then keeps a pristine copy of that restored root (`<results>/.work/pristine`).
That first restore is the starting state of the first parity observation and is not
reset. Every later parity observation and sampling round, for every arm, synchronously
resets the fixed root from the pristine copy with `rsync -aX --checksum --delete`
(preserving and restoring extended attributes
as well as file contents); rsync is required on the host. Checksumming reads both copies,
while only changed files are copied and newly created files are deleted. Setup and
checksum scans can still cause substantial disk IO for a live-sized fixture, and
other host activity also contributes to pressure. For example, the 33.4 GB,
547,840-file `ws_orbit` snapshot on dk-server-2 took about 62 minutes for a 3 × 10
`doctor` CLI run in November 2026. That run used Orbit binaries from `dcd16ce91` and
`2c38e9f8` with `paired.py` from current `agent-main` revision `a1082a9f`; its
one-minute IO-full readings peaked at 27.54%, with two consecutive readings at or
above 20%. These host-dependent figures are not a guarantee. No reset overlaps
sampling. With `--keep`, each parity observation and round instead gets its own full
restore, labelled `root-parity-<arm>` or `root-<arm>-<round>` under `<results>/.work/`
and retained for diagnosis at more IO cost.
This run does not exempt its IO or change those thresholds, which are fixed rather than
settings. Monitor `/proc/pressure/io` and schedule or investigate runs that sustain
pressure.

The IO hold reads Linux `/proc/pressure/io` `full avg60`, the share of the last minute in
which every runnable task was stalled on disk I/O. The IO signal is host-wide, so every
drain on the host sees the same reading. Admission is decided per drain, though: each
drain consults its own effective `workflow.resource_throttle.enabled` setting (on by
default; a workspace override applies to that workspace's admissions). A drain whose
effective setting is off gets an empty verdict without sampling, so this signal never
holds it, even while a drain in another workspace on the same host is held. The hold
stops only new admissions: running work continues.

- **Start.** A reading at or above 20% is `critical` at once, but it holds admission only
  once readings have stayed at or above 20% across the 10-second sustain window
  (`RESOURCE_SUSTAIN_WINDOW` in `crates/orbit-runtime/src/host/resource/mod.rs`). The window
  opens at the first such reading, and the hold starts at the first reading at least 10
  seconds later, timed by each sample's observation time. A reading below 20% before then
  restarts the window.
- **Reset.** A sample older than 15 seconds, an invalid reading (outside 0–100) or a gap of
  more than 15 seconds between samples resets the window and drops any hold.
- **Clear.** While held, readings at or above 10% keep the hold. The first reading below 10%
  clears it at once, with no sustain needed.

Clearing the IO hold lifts only that hold. Admission still waits for every other constraint:
the other held resources (memory, CPU and disk each hold on their own marks, and
`resource_throttle.resources` names each one), the perf lane above (`perf_lane_busy`), file
locks, dependencies and workspace claims, and, under auto-concurrency `enforce`, forecast
capacity. A drain can stay idle after the IO reading falls below 10%.

### Disk gate and cleanup

Before creating a snapshot, restore root, pristine copy, builds dir or results dir, each
script reads `df --output=pcent <parent>`. At 80% or more it creates nothing and exits 2
with the reading, citing RB-11 (ws_constellation runbooks). For `--candidate-worktree`,
`build-pair.sh` reads that percentage for the filesystem that will hold the temporary
index and objects (`TMPDIR`, or `/tmp` when unset) and refuses before creating them.
The builds directory is still checked on its own filesystem before it is created. Those
two parents can be different filesystems. Each script removes the scratch it made
when it exits (exported sources and target dirs; `paired.py`'s `.work/`, holding the
fixed root, pristine copy and control binary) and removes its output directory too when
it fails. A refused parity check keeps `parity.json` for diagnosis. `--keep` keeps
everything for debugging.

## Choose the baseline and candidate

- **Baseline** is the merge-base the task branch starts from, by commit id. In a managed
  run this is the delivery's `base_sha`; otherwise `git merge-base <task-branch> agent-main`.
- **Candidate during `implement_bundle`** is the uncommitted working tree. HEAD is still
  the pinned base, so pass `--candidate-worktree <checkout>` instead of a candidate
  commit. The script snapshots tracked and untracked files, excluding ignored ones,
  into a temporary commit (`GIT_INDEX_FILE`, `ls-files --stage` into `update-index --index-info`,
  `git add --all`, `write-tree`, `commit-tree -p HEAD`). The snapshot's objects and index live in a
  throwaway directory, so the checkout's HEAD, index, files and git metadata stay
  untouched, including when that git dir is read-only. `provenance.json` names that
  commit and tree and sets `revisions.candidate.working_tree_snapshot` to true.
  A worktree with no such changes resolves to HEAD, and the equal-commit refusal
  fires when the base is that same commit.
- **Candidate after the delivery commit** (a review rerun) is the reviewed final head,
  passed as `--candidate <commit>`.
- Both build with the same command, profile and toolchain on the same host;
  `provenance.json` proves it. `build-pair.sh` refuses the same commit twice, and refuses
  two revisions that produce byte-identical binaries (ORB-25652's first candidate silently
  reused the baseline binary). `paired.py` times the binaries this script writes; it does
  not need a separate candidate commit when the build was a working-tree snapshot.
- **Identical binaries.** The refusal in `build-pair.sh` stays: when the two release
  binaries have the same sha256 it exits 2 with `built identical binaries` and does not
  write a pair. A scripts-only change, or any other tree whose release build matches the
  base, is that case. Time it only after a change that produces a different binary.
  Until then the evidence is the diff plus the perf script tests
  (`python3 -I scripts/perf/test_paired_cli.py`,
  `python3 -I scripts/perf/test_fixture_cli.py`,
  `python3 -I scripts/perf/test_perf_common_cli.py`, and
  `python3 -I scripts/perf/test_build_pair_worktree.py` when `build-pair.sh` itself
  changes). Do not pass the same commit twice to get past the refusal, and do not
  delete the check: the candidate would silently measure the baseline.
- The fixture's store schema and task bundle files (including fields in `task.yaml`)
  must be readable by the baseline binary. Snapshot a store the baseline can open;
  each arm migrates a copy that the harness resets from the pristine root before its
  observation or round. A historical bisect needs a snapshot from a revision whose
  store schema and task bundles both binaries can read; otherwise a prepare failure
  can reflect fixture incompatibility rather than behavior from the revision under test.

### Per-command time budget

A managed leaf runs each protocol command in the foreground and waits for it. The
process ends with the command. A result collected later is not evidence.

Plan each command against a 60-minute cap. That is the cap a live-sized ws_orbit
doctor run exceeded: restore of the 33 GB snapshot took 38 minutes because
`rewrite_database` scanned the 17 GB store once per text column, restore plus parity
took 43 minutes, and the nine further checksum resets of a 3×10 run pushed that
single `paired.py` command past 60 minutes. `rewrite_database` now rewrites every
column of a table in one `UPDATE`, so the store is scanned once per table.

A command started with `proc.spawn` inside an activity is also clamped to the
activity's remaining budget and to at most 45 minutes
(`PROC_SPAWN_MAX_TIMEOUT_MINUTES`). Size the command for the cap that applies.
`fixture.py snapshot`, `build-pair.sh` and `paired.py` are already separate
commands; leave them that way so each one can use the full cap.

`paired.py` is one process. It restores once, checks parity on every arm, then runs
the rounds. The timing verdict is the invocation that uses `--rounds 3 --samples 10
--warmup 1`. When that invocation cannot finish inside the cap:

1. Leave the snapshot and the builds directory in place. The next command reuses them.
2. Time one restore on its own before spending the cap on a run that cannot finish.
   `python3 -I scripts/perf/fixture.py restore --snapshot <scratch>/perf-<slug>/snapshot
   --into <scratch>/perf-<slug>/restore-probe`, record the wall time, then
   `fixture.py clean --into` that probe. `paired.py` restores again into its own
   work directory; the probe only shows whether the rewrite still dominates.
3. If restore alone leaves no room for parity and the nine round resets, do not
   start the protocol `paired.py` under the agent command cap, and do not shrink
   `--rounds`, `--samples` or the masks to make it fit. Record the restore wall
   time and that the verdict was not produced. An operator runs that same
   `paired.py` command on the ws_orbit owner host (dk-server-2), outside the agent
   command cap, against the snapshot and builds already in scratch, and attaches
   the protocol artifacts.

## Procedure

Placeholders: `<slug>` names the measurement (for example `doctor-p95`); `<ws>` is the
workspace to freeze (registry id, name or storage id); `<scratch>` is the run's
`$ORBIT_SCRATCH_DIR` (`.orbit/tmp/` in a managed worktree). Run every step from the
repository root of the checkout that holds these scripts.

1. Freeze the fixture. Add `--git-metadata <checkout>` when the measured code reads Git
   state (doctor does). `--global-root <dir>` selects a different source global root
   (default `~/.orbit`); `--exclude <path>` leaves a workspace `.orbit`-relative path out.

   ```sh
   python3 -I scripts/perf/fixture.py snapshot --workspace <ws> \
     --out <scratch>/perf-<slug>/snapshot --git-metadata <checkout>
   ```

   The fixture keeps the workspace's task bundles with history, comments and artifacts,
   its task-index rows, its retained job runs, run states, steps and audit events, its
   routine fires, cursors and pauses, and its `.orbit/` state directories
   (`state/worktrees`, `state/logs` and `tmp` excluded). Rows of other workspaces are
   dropped: in the global store a row stays when its `workspace_id` or `source_workspace`
   names this workspace or is NULL, and tables without either column are kept whole.
   ORB-25652's first fixture left out retained runs and routines, so its probes read 1–33 ms
   against 300+ ms deployed; check `state_distributions` in the manifest before you rely on
   a snapshot. For a linked reftable checkout, the snapshot retains the shared ref
   stack and reconstructs the selected HEAD and per-worktree refs in the standalone
   copy; selected per-worktree reflog history is not retained.

   The snapshot also binds, from the source index, every task another workspace
   registers that a kept relation targets (and that workspace's `workspace_bindings`
   row), and nothing else of it. A relation target resolves when any workspace binds
   it; without those rows ws_orbit's 791 relations into another partition read as
   dangling, and doctor's `task-relations` row reported them as blocking an index
   rebuild, which live does not.

   **Index and bundle consistency.** The task index and the bundle tree are copied at
   different instants while drains write, so a task written in between can have an
   index row from one moment and a bundle from another (ORB-26617: ORB-26596's copied
   row said `updated_at` 21:55:19.376518147Z, its copied `task.yaml` 21:55:56.672174779Z).
   One such row sends every task read of the restored root to a full bundle scan. After
   copying, `snapshot` compares every copied `task_bundle_index` row of the workspace with
   its copied bundle: each task needs a `task_bundle_bindings` row, an index row and a
   bundle directory, and the row's `updated_at` must be the same instant as the
   `task.yaml` top-level `updated_at` (the index spells UTC `+00:00`, the envelope `Z`).
   Each drifted task's rows (every table keyed by `task_id` or `source_task_id`) are then
   re-copied from one read transaction of the `mode=ro` source, and its bundle after
   them, for up to 5 rounds. A task that still disagrees refuses the snapshot, naming up
   to 10 tasks and why (`ORB-2: index updated_at … != task.yaml updated_at …`), and the
   partial output is removed. The manifest's `task_index_consistency` records the result.
   A store without a `task_bundle_index` table records `checked: false` and why.

2. Build the pair (two cold release builds; about 15 minutes each on the owner host).
   During `implement_bundle`, build the uncommitted candidate from the checkout:

   ```sh
   scripts/perf/build-pair.sh --base <base-commit> --candidate-worktree <checkout> \
     --out <scratch>/perf-<slug>/builds
   ```

   After the delivery commit, a review rerun can name that head instead:

   ```sh
   scripts/perf/build-pair.sh --base <base-commit> --candidate <candidate-commit> \
     --out <scratch>/perf-<slug>/builds
   ```

3. Run parity and timing in one call. Parity runs first, once per arm, and the timing
   starts only if every arm matches:

   ```sh
   # CLI surface
   python3 -I scripts/perf/paired.py --builds <scratch>/perf-<slug>/builds \
     --snapshot <scratch>/perf-<slug>/snapshot --out <scratch>/perf-<slug>/results \
     --cli 'doctor --json' --parity 'doctor --json' --parity-mask duration_ms \
     --parity-mask-row check=disk-space:message \
     --parity-mask-row check=routine-freshness:message \
     --parity-mask-row check=store-retention:message \
     --parity-mask-row 'check=provider-limits:muse:message' \
     --rounds 3 --samples 10 --warmup 1 --gap-ms 250 --bound-ms <n> \
     --qualifying-task-count '<check>=<observed-count>'

   # HTTP surface
   python3 -I scripts/perf/paired.py --builds <scratch>/perf-<slug>/builds \
     --snapshot <scratch>/perf-<slug>/snapshot --out <scratch>/perf-<slug>/results \
     --http '/api/residents?all=true' --parity 'doctor --json' --parity-mask duration_ms \
     --parity-mask-row check=disk-space:message \
     --parity-mask-row check=routine-freshness:message \
     --parity-mask-row check=store-retention:message \
     --parity-mask-row 'check=provider-limits:muse:message' \
     --rounds 3 --samples 10 --bound-ms <n> \
     --qualifying-task-count '<check>=<observed-count>'
   ```

   **Doctor parity masks.** `orbit doctor --json` is a JSON array of rows (`check`,
   `duration_ms`, `status`, `message`, `remediation`). Mask only `duration_ms` on
   every row, plus `message` on the four rows whose text is time or host state.
   Those four drifted between arms on the ws_orbit fixture while every arm exited 0,
   because each checksum reset takes minutes:

   | Row | Why `message` is masked |
   |---|---|
   | `disk-space` | Free space in GiB. It changes with the host between arms. |
   | `routine-freshness` | How long ago the routine last succeeded (`last succeeded 54m ago` against `56m ago`). The clock moves during the resets. |
   | `store-retention` | How many rows are older than 60 days (`17522` against `17581`). The window moves while a reset runs. |
   | `provider-limits:muse` | Provider pressure (`x6.62` against `x6.63`). The check name contains a colon, so the field is the text after the last colon. |

   `duration_ms` is the check's own elapsed time, removed everywhere with
   `--parity-mask`. `status`, `remediation` and `check` stay visible on the masked
   rows, and every other row stays whole. A difference in an unmasked field refuses.

   `--parity-mask-row KEY=VALUE:FIELD` removes FIELD only from JSON array elements
   whose KEY equals VALUE, compared as a JSON string. Repeat it once per row.
   Comma-separate fields to drop more than one from the same row. `parity.json`
   records the selectors, in order, in `row_masks`. A selector that matches no row
   in an arm's parity output refuses (`match` false, and `observation_failures`
   names `row mask matched no row`). That is a refusal, not a silent pass. A value
   that is not a selector is a usage error. When `--parity` is set, the selector
   has to match that command's output. The HTTP body is still masked where a row
   matches, and a body that is not the doctor array does not by itself fail the
   selector. Rows present in one arm only, or the same rows in a different order,
   still refuse. `--parity-mask` still removes a field name or dotted path from
   every object; masking `message` that way hides every row and is not this route.

   Repeat `--qualifying-task-count NAME=COUNT` for every qualifying-task count the
   acceptance criteria ask you to check. Record the observed count, not the threshold;
   the flag records evidence and does not change or apply any measurement check.

   What happens:

   - **Arms.** `base`, `candidate`, and `control`: the base binary copied to a second
     path, so the spread of an unchanged build is measured rather than assumed.
   - **Order.** Rounds interleave forward then reversed (`base candidate control`, then
     `control candidate base`, …): with two arms over three rounds this is ORB-25652's
     A B B A A B. The order is recorded.
   - **Rounds.** Every round starts from the same restored state (see Fixture IO and drain
     admission): its arm's fixed root is reset from the pristine copy, or `--keep` gives it a
     separate full restore. It discards `--warmup` runs, then takes `--samples` sequential
     samples at least `--gap-ms` apart, recording wall ms and exit status. A nonzero exit (or
     a non-2xx HTTP status) fails the run.
   - **Prepare.** After every restore or reset, before the arm's parity observation or
     round, the arm's own binary runs `fixture.py`'s `PREPARE_COMMANDS` on the root,
     untimed and under the same bounds as a sample: `orbit workspace sync`, then
     `orbit task list --json`. A nonzero exit or a bound hit refuses the run naming the arm
     and command, with a redacted tail of the bounded combined output. The failed run is
     recorded in `prepare.runs`; successful runs have no output field. See [Restored
     fixtures: envelope proofs and global defaults](#restored-fixtures-envelope-proofs-and-global-defaults).
     Successful runs appear under `prepare` in both reports; when preparation fails,
     `parity.json` preserves the attempted run.
   - **CLI mode** times `<binary> <orbit args>` in the restored root.
   - **Bounds.** Every parity and CLI sample command runs as the leader of its own
     process group, with its stdout drained while it runs. One that runs past
     `--command-timeout` seconds (default 300) or writes more than
     `--output-limit-bytes` of stdout (default 16 MiB) gets SIGTERM, then SIGKILL after a
     5 s grace, across its whole group, and the run exits 2 naming the arm and the bound.
     A command that exits cleanly still has its group swept, so no descendant outlives
     it. Both bounds are recorded under `limits` in `parity.json` and in the
     `protocol` of `paired-summary.json`. A parity command that hits a bound is that
     arm's failed observation: `parity.json` is still written, with `match` false, and
     the run exits 2 without sampling.
   - **Cancellation.** SIGTERM, SIGHUP or Ctrl-C stops the running arm command or
     `web serve` group, releases the lane, cleans up as a failed run does and exits
     128 + the signal number. SIGKILL of the harness skips that cleanup; the enclosing
     run's containment reclaims what it leaves.
   - **HTTP mode** starts each arm's own `orbit web serve --no-open --port 0` (an
     ephemeral port) on its restored root, waits for its address and a first answer, times
     paced GETs of the path, then stops and reaps the server. Parity and timed GETs
     do not follow redirects: the requested path's status and body are the response,
     and a redirect fails the non-2xx check.
   - **Parity.** `--parity` runs once per arm before sampling; in HTTP mode each arm's
     response body for the timed path is compared too. A match requires a successful
     observation from every arm. When `--parity` is set, that command must exit 0 on
     every arm. When `--http` is set, that probe must return a 2xx status. At least one
     of those observations has to be present, so omitting `--parity` in CLI mode is a
     missing observation, not an agreement. An explicit `--parity` with no command words
     (an empty value, or only spaces) is a usage error, so it cannot stand in for an
     omitted one. Identical non-zero exits are a failed probe,
     not a match, even when stdout is empty on every arm. JSON outputs are compared after
     the `--parity-mask` fields (key names at any depth, or dotted paths) are removed,
     `--parity-mask-row` has removed the named fields from the array rows it selects,
     and the root path is replaced by `<root>`. Repeat `--parity-mask` or list several names
     after one occurrence; `parity.json` records every name in `masks` and every row
     selector, in order, in `row_masks`. A row selector that matches no row is a refusal
     (`match` false), the same outcome as a difference. The doctor set is
     under Doctor parity masks in this procedure.
     A missing observation, a failed probe, a parity command that hit a bound, or a difference writes `parity.json` with `match` false and exits 2 without sampling, so no bounded timing
     verdict is issued. Mask only timing fields and the time or host text named for a
     route; a mask that hides a behaviour change defeats the check.
   - **Host pressure.** `/proc/loadavg` and the number of Orbit-managed processes (those
     carrying `ORBIT_MANAGED_RUN_CONTEXT`) are read before and after each round.
   - **Aggregation.** Per round, the nearest-rank p95 (ORB-25638): the ⌈0.95·n⌉-th
     smallest sample. Per arm, the median of its round p95s. The control spread is the
     larger of the range of the control's round p95s and |median(control) − median(base)|.
   - **Verdict** (with `--bound-ms`): `pass` only when the candidate median ≤ bound −
     control spread; `fail` when the candidate median is over the bound; `inconclusive`
     otherwise, which means rerun with more `--rounds`. Without a bound the verdict is
     `informational`. The exit status is 0 for any verdict; refusals exit 2.

4. Attach the evidence under `performance/<slug>/` and cite the paths in the
   execution summary. `paired.py` writes `results/snapshot-manifest-summary.json`, a
   summary no larger than the 1,048,576-byte artifact limit. It records the full manifest's
   host path, byte size, SHA-256, file count, supplied qualifying-task counts, snapshot id
   and base/candidate revision ids. The full `snapshot/snapshot-manifest.json` remains on
   the host for restore and is not attached; its digest in the summary identifies it.
   Split each of the five attachable files into numbered parts when needed so every
   attachment fits, including large raw sample files. Use a fresh evidence directory so
   old parts cannot be mixed into the handoff.

   ```sh
   set -e
   cd <scratch>/perf-<slug>
   mkdir evidence
   for f in results/snapshot-manifest-summary.json builds/provenance.json results/parity.json \
            results/raw.json results/paired-summary.json; do
     name=$(basename "$f")
     (cd "$(dirname "$f")" && sha256sum "$name") > "evidence/$name.sha256"
     split -b 1048576 -d -a 6 "$f" "evidence/$name.part-"
   done
   test "$(sha256sum snapshot/snapshot-manifest.json | cut -d' ' -f1)" = \
     "$(jq -r '.manifest.sha256' results/snapshot-manifest-summary.json)"
   for f in evidence/*; do
     orbit tool run orbit.task.artifact --input "{\"action\":\"put\",\"id\":\"<task-id>\",
       \"source_path\":\"<scratch>/perf-<slug>/$f\",\"path\":\"performance/<slug>/$(basename "$f")\"}"
   done
   ```

   To verify the handoff, download all parts and checksums into an empty directory,
   then reconstruct and check each file as below (shown for the summary). Its digest
   must also match the host-side manifest before the fixture is cleaned up.

   ```sh
   cat snapshot-manifest-summary.json.part-* > snapshot-manifest-summary.json
   sha256sum -c snapshot-manifest-summary.json.sha256
   ```

5. Clean up. The snapshot and builds dirs are plain directories the run created; remove
   them once attached (a root left by `fixture.py restore` is removed with
   `fixture.py clean --into <dir>`):

   ```sh
   rm -rf <scratch>/perf-<slug>
   ```

### Restored fixtures: envelope proofs and global defaults

A restored root must be in the state a live host running the binary under test is in,
or the timing measures a path live never takes (ORB-26617). Two things a copy cannot
carry are put back by the binary itself, which `fixture.py prepare` and every
`paired.py` restore or reset do before timing:

- **Envelope proofs.** The task registry's `task_envelope_stamps` rows let a listing
  skip parsing a `task.yaml` whose file still reports the recorded
  `size:mtime:device:inode` stamp. Restored files have new inodes and mtimes, so every
  copied proof is void, and read-only `orbit doctor` never records new ones: each of its
  listings re-parsed all ~15k envelopes. The second prepare command,
  `orbit task list --json`, is a writable listing whose freshness scan re-proves each
  envelope against its index row and records the proof for the restored file, as a live
  writer does. A `paired.py` reset copies back only files whose checksum changed, so an
  unchanged envelope keeps the inode its proof names.
- **Global-default convergence.** The snapshot copies the live `~/.orbit/resources`,
  whose managed defaults were written by whichever binary last converged the live host.
  A binary that ships different defaults can read them as stale or invalid (a 0.52.0
  `activities/task_pilot.yaml` that still disallows a tool a later binary removed
  withdraws that activity, and doctor's `artifacts-activities` row is an error). Doctor
  opens read-only and never reconciles defaults; on a live host `orbit update` runs
  `workspace sync` with the new binary. The first prepare command is that
  `orbit workspace sync`, run by each arm's binary on its own root, so parity and timing
  compare converged states. A managed file the source edited locally stays preserved,
  as live sync preserves it.

Prepare writes only inside the restored root. The snapshot stays read-only toward the
live store; neither step runs there.

### Use a restored root by hand

`fixture.py restore --snapshot <snapshot-dir> --into <dir>` verifies every file's size and
SHA-256 against the manifest (and refuses unlisted files) before it copies anything. It
lays out `<dir>/home` (the fixture's global root is `<dir>/home/.orbit`) and
`<dir>/checkout` (workspace root `<dir>/checkout/.orbit`, plus `.git` when the snapshot has
Git metadata), rewrites the source's absolute paths in the copied registry, configs,
generation and layout records, task records and databases to the new location, in one
pass over every source path, so a root restored under the source home or checkout (a
run's scratch dir) is not rewritten twice. It leaves verified task-artifact blobs under
`artifacts/files/` byte-for-byte as snapshotted (a rewritten blob fails the bundle's
manifest check; a read checks each blob's size and SHA-256), and prints the env:

```sh
export HOME="<dir>/home"
export USERPROFILE="<dir>/home"
export XDG_CONFIG_HOME="<dir>/home/.config"
export GIT_CEILING_DIRECTORIES="<dir>"
cd "<dir>/checkout"
# workspace selector: --workspace <name>  (registry id <id>)
```

Before timing a binary in it, prepare the root with that binary (see above). It runs
in the restored env and prints each command's exit and wall time:

```sh
python3 -I scripts/perf/fixture.py prepare --into <dir> --binary <orbit>
```

Unset every inherited `ORBIT_*` and `GIT_*` variable first, as `paired.py` does. The
restored env deliberately sets no `ORBIT_ROOT`: an explicit `ORBIT_ROOT` (or `--root`)
pins one directory as both the workspace and the global root (`resolve_orbit_roots` in
`crates/orbit-runtime/src/base/path/resolve.rs`), so the fixture's global store and task bundles
would not be found. The workspace resolves instead from the initialized `.orbit/` in the
working directory (resolution step 3, ahead of linked-worktree discovery), and the global
root from `HOME`; `restore` refuses a root whose `.orbit/config.yaml` does not name the
fixture workspace, so resolution cannot fall through to an enclosing checkout.

## Artifact schemas

The five attached protocol artifacts are JSON objects with `"schemaVersion": 1` and a
`kind`. The full snapshot manifest stays on the host and is not one of the attachments.

**`snapshot-manifest-summary.json`** (`kind: orbit-perf-snapshot-manifest-summary`):

| Field | Meaning |
|---|---|
| `manifest.path_on_host`, `size_bytes`, `sha256`, `file_count` | Host path and integrity summary for the full manifest, which remains in the snapshot directory |
| `qualifying_task_counts` | Observed counts supplied with repeated `--qualifying-task-count NAME=COUNT` arguments |
| `snapshot.id`, `epoch`, `source_workspace` | Snapshot identifier derived from workspace id, snapshot epoch and the first 16 manifest-digest characters, plus its source and epoch |
| `revisions.base`, `candidate` | Full commit ids from `provenance.json` |

The paired harness refuses to write this summary if it exceeds 1,048,576 bytes.

**`snapshot-manifest.json`** (`kind: orbit-perf-snapshot`):

This full manifest stays on the host for restore and local verification; attach its
bounded summary instead.

| Field | Meaning |
|---|---|
| `source` | `selector`, `registry_id`, `name`, `storage_id`, `global_root`, `home`, `repo_root`, `orbit_dir` of the source |
| `source_access` | Statement that every SQLite source was opened `mode=ro` and nothing wrote to or signalled it |
| `snapshot_epoch`, `snapshot_at` | When the snapshot was taken (Unix seconds, UTC) |
| `workspace_keys` | Workspace identifiers rows were kept for |
| `databases` | Per copied database: `method` (`filtered-copy-single-read-transaction` or `online-backup-api`), `filtered`, `scope_columns`, `kept_whole`, and `tables` (row count per table) |
| `state_distributions` | `job_runs_by_state`, `job_run_steps_by_state`, `routine_fires_by_state`, `routine_fires_by_routine`, `routine_cursors`, `routine_pauses` |
| `git_metadata` | `null`, or the checkout, per-worktree Git dir and Git common dir copied |
| `task_index_consistency` | `checked`; when true, `tasks` (index rows compared), `drifted` (each task first found disagreeing, with `reason`), `reconcile_rounds` and `foreign_relation_target_bindings` (bindings kept for relation targets another workspace registers); when false, `reason` |
| `excluded` | Counts of credential-like and non-regular files skipped, and the excluded workspace paths |
| `files` | Every copied file: `path`, `size`, `sha256` |

The global store and task index are copied table by table inside one read transaction of a
`mode=ro` connection, because the online backup API copies every page (17 GB for the shared
store) and its append-only triggers refuse the deletes a backup would then need. Workspace
databases are copied whole with the online backup API.

**`provenance.json`** (`kind: orbit-perf-build-pair`): `revisions.base` and
`revisions.candidate` (each `commit`, `tree`, `working_tree_snapshot`, `binary`,
`binary_sha256`, `cargo_config_sha256`, `cargo_lock_sha256`), `requested` (`base`,
`candidate`, `candidate_worktree`), `profile`, `features`, `cargo_command`,
`build_stub`, `source_export`, `cargo_target_dir`, `rustc_vv`, `cargo_version`,
`codegen_env` (RUSTFLAGS, wrapper, target, C toolchain and `CARGO_PROFILE_RELEASE_*`
values; `null` when unset), `rustc_wrapper`, `host`, `machine_id`, `created_at`.
`working_tree_snapshot` is true only on a candidate built from `--candidate-worktree`
whose tree differed from HEAD; `commit` and `tree` are that snapshot. The snapshot
commit is not stored in the checkout. `build_stub` is true only for the
`ORBIT_PERF_BUILD_PAIR_STUB` test hook and is never a measurement.

**`parity.json`** (`kind: orbit-perf-parity`): `command`, `http_path`, `masks`, `row_masks`, `match`,
`differing_arms`, `observation_failures` (arm to why that arm has no successful
observation; empty when every arm succeeded), and `arms.<arm>`. The top-level `command` is
the `--parity` string, or `null` when no parity command was given. An arm record holds
`command` (`exit`, `output`) only when `--parity` was supplied, and `http` (`status` and
`body`, or `error` when the request failed) only in HTTP mode. A parity command that hit
a bound has `exit` null, `stopped` (the reason, naming the flag) and `bound` (`name` and
`value`) in place of `output`. So a CLI run without
`--parity` leaves every arm record empty, which is a missing observation; an HTTP-only run
without `--parity` has `command: null` and arm records holding `http` alone. Each output is
`{format: json|text, value}` after masking. `match` is true only when `observation_failures`
and `differing_arms` are both empty. `prepare` holds the prepare `commands` and one `runs`
entry per attempted prepared root (`arm`, `label`, `command`, `exit`, `ms`). A failed
entry may also carry its redacted `output` tail; a timeout or output-limit entry has
`exit: null`, `stopped` and the corresponding `bound`. Successful entries omit `output`.

**`raw.json`** (`kind: orbit-perf-raw`): `surface` and `samples`, one entry per sample
including warmups: `arm`, `round`, `index`, `warmup`, `ms`, `exit`.

**`paired-summary.json`** (`kind: orbit-perf-paired-summary`): `surface`, `protocol`
(rounds, samples, warmup, gap_ms, aggregation), `round_order`, `revisions`,
`binary_sha256` per arm, `prepare` (as in `parity.json`, covering the rounds too),
`snapshot` (path, epoch, source workspace,
manifest-summary path), `round_p95_ms` and
`median_p95_ms` per arm, `control_spread_ms` (`value`, `control_range`,
`control_vs_base`), `candidate_minus_base_ms`, `bound_ms`, `verdict`, `reason`, `network`
(`isolated` and `method` or `reason`), `host_pressure` (per round `before`/`after`
`loadavg` and `orbit_leaf_processes`), `lane` (the holder record), `host`, `machine_id`.

## Measurement protocol paragraph for a perf brief

Paste this into the brief and fill the slots:

> **Measurement protocol.** Evidence follows `docs/runbooks/RB-13-perf-timing-protocol.md` on the
> ws_orbit owner host; the implementing leaf owns the serial run and holds the perf lane.
> Fixture: `scripts/perf/fixture.py snapshot --workspace ws_orbit --git-metadata <checkout>
> --out <scratch>/perf-<slug>/snapshot` taken at the start of the run. `paired.py` restores
> it into one fixed root and resets that root from a pristine copy before every later arm
> observation and round (`--keep` gives each observation and round its own full restore, for
> diagnosis). Builds during `implement_bundle` (HEAD is still the pinned base; the
> candidate is uncommitted):
> `scripts/perf/build-pair.sh --base <merge-base commit> --candidate-worktree <checkout>
> --out <scratch>/perf-<slug>/builds`.
> That snapshots the working tree without moving HEAD, the index or files, and
> provenance marks the snapshot commit and tree. A rerun after the delivery commit
> uses `--candidate <reviewed final head>` in place of `--candidate-worktree <checkout>`,
> with the same `--base` and `--out`.
> Measurement: `scripts/perf/paired.py --builds <scratch>/perf-<slug>/builds
> --snapshot <scratch>/perf-<slug>/snapshot --out <scratch>/perf-<slug>/results
> --<SURFACE: cli|http> '<COMMAND OR PATH>' --parity
> '<PARITY COMMAND>' --parity-mask <MASK FIELDS> --parity-mask-row <KEY=VALUE:FIELD>
> --rounds 3 --samples 10 --warmup 1 --gap-ms 250
> --bound-ms <BOUND> --qualifying-task-count <CHECK>=<OBSERVED-COUNT>`: base, candidate and unchanged-build control arms in balanced
> interleaved rounds, per-round nearest-rank p95, per-arm median of round p95s, control
> spread = max(control range, |control − base|). The criterion passes only on verdict
> `pass` (candidate median ≤ bound − control spread); `inconclusive` means rerun with more
> rounds, never pass. Repeat `--parity-mask-row` once per row whose field must be hidden,
> or leave it out. For `doctor --json`, `<MASK FIELDS>` is only `duration_ms`, and the row
> selectors are `check=disk-space:message`, `check=routine-freshness:message`,
> `check=store-retention:message` and `check=provider-limits:muse:message` (quote the last
> one; the check name contains a colon). Do not mask `message` on every row. Repeat the
> qualifying-task-count flag for each observed count in the
> criterion. Attach the parts and checksums for `snapshot-manifest-summary.json`,
> `provenance.json`, `parity.json`, `raw.json` and `paired-summary.json` under
> `performance/<SLUG>/` and cite those paths in
> the execution summary.

## Replacement Filing text for the `perf-review` auto-task

The ws_orbit `perf-review` auto-task template's `## Filing` section should read as below.
Applying it to the live definition is an operator step after this runbook lands.

```markdown
## Filing

One task per root cause, not per symptom (one slow query behind three endpoints is
one task). Each filed task: `type: bug` for a regression, `feature` for a hot spot;
`tags: ["performance", "perf-review"]`; `complexity` medium, or hard when the fix
crosses crates or changes a store schema or index; `context_files` with verified
`file:` selectors for the code you traced the cost to. The description carries the
measured numbers (before, and the previous pass for a regression), the reproduction
command, the suspected cause with code pointers, and a concrete target. Acceptance
criteria are observable and no behaviour changes.

For a hard timing criterion, use the paired timing protocol in
`docs/runbooks/RB-13-perf-timing-protocol.md` as the evidence route: paste its "Measurement
protocol" paragraph into the description and fill its slots (surface `cli` or `http`,
the command or GET path, the parity command, mask fields and any row selectors, the bound in ms, and the
artifact slug). Set the bound so the target holds with margin over the unchanged-build
control spread this pass measured; when no stable bound is known yet, make the timing
informational and gate on a deterministic proxy (query, request or payload counts)
instead. The implementing leaf runs the protocol on the ws_orbit owner host against the
candidate and baseline it builds itself; never require numbers from the deployed
service, a live drain, or after a deploy; the operator confirms those after deploy.
Tasks land in `proposed`. Do not approve them.
```

## Refusals

| Exit 2 message | Cause | Fix |
|---|---|---|
| `refusing to restore into … live Orbit root …` | Target is, resolves under or contains `~/.orbit` or a registered `.orbit/` | Restore under the run's scratch dir |
| `cannot read … workspaces.json: …`, `… workspaces.json is not valid JSON …`, `… workspaces.json is not a registry object`, or `… workspaces.json: checkouts …` (restore, prepare, clean) | `~/.orbit/workspaces.json` exists but cannot be read or parsed, or its `checkouts` is not a list of objects each naming an `orbit_dir` | Repair the live registry so it reads as a valid registry (see [state-and-backup](RB-17-state-and-backup.md)). Do not delete it to get past the refusal: a missing file names no checkouts, so no `.orbit/` is protected |
| `… failed digest verification, refusing to restore: …` | A snapshot file was changed, removed or added after the snapshot | Take a fresh snapshot |
| `workspace … has no initialized identity: …` (snapshot) | The registered checkout's `.orbit/config.yaml` is missing or names no `workspace_id` | Initialize that checkout with `orbit workspace init --force`, then snapshot again |
| `snapshot … records no workspace identity …` (restore) | The snapshot was taken from an identity-less source | Take a fresh snapshot of an initialized workspace |
| `task index and bundles still disagree after <n> re-copy rounds …` (snapshot) | A task's index row and bundle kept changing between copies, or the source itself disagrees | Take the snapshot again when drains are quieter; if the same task persists, it is drifted on the source (`orbit doctor` there) |
| `<arm> prepare … for <label> exited <n> …` (paired.py) or `preparing the restored root with <binary> failed …` (fixture.py) | That binary could not converge or list the restored root | Reproduce with `fixture.py restore`, then `fixture.py prepare --binary <it>`, and read its stderr |
| `… built identical binaries …` | The two release binaries have the same sha256. A scripts-only change is this case. The refusal stays | Do not time that pair. Evidence is the diff plus `python3 -I scripts/perf/test_paired_cli.py`, `python3 -I scripts/perf/test_fixture_cli.py` and `python3 -I scripts/perf/test_perf_common_cli.py`, plus `python3 -I scripts/perf/test_build_pair_worktree.py` when `build-pair.sh` changes. A binary change needs revisions whose content differs |
| `parity mismatch between arms … (… row mask matched no row: …)` | A `--parity-mask-row` selector matched no array row in an arm that otherwise succeeded | Name a row that arm emits, or drop the selector. A miss refuses; it does not pass |
| `paired.py: error: argument --parity-mask-row: expected KEY=VALUE:FIELD …` | The value is not a selector (no `=`, no field after the last colon, an empty piece, or whitespace) | Pass a selector such as `--parity-mask-row check=disk-space:message`. A colon inside the value stays; the field is the text after the last colon |
| `base and candidate resolve to the same commit …` | Same commit given twice, or `--candidate-worktree` on a checkout with no uncommitted changes (ignored files do not count) and a base that is that HEAD | Check the revision selectors, or make the working-tree change first |
| `--candidate-worktree must be the checkout root …` | `--candidate-worktree` names a subdirectory of the checkout | Pass the root path the message names (`git rev-parse --show-toplevel`) |
| `parity mismatch between arms …` | An arm has no successful observation (missing `--parity` in CLI mode, a probe that did not exit 0 / return 2xx, a row selector that matched no row, or a parity command that hit `--command-timeout` or `--output-limit-bytes`, named in the parenthetical as `<arm>: timed out after <n> s …` or `<arm>: wrote more than <n> bytes …`), or outputs differ after masking | Read `parity.json` (`observation_failures` and `differing_arms`); fix the probe or the behaviour change, or mask only a timing field or a time or host field on the rows the procedure names |
| `paired.py: error: argument --parity: takes an orbit command …` | `--parity` given with no command words (an empty variable, say, or whitespace only) | Pass the command, or leave `--parity` out |
| `paired.py: error: argument --parity: not a valid shell-quoted orbit command …` | `--parity` has an unmatched quote or a trailing backslash | Quote the whole command in one value, e.g. `--parity 'doctor --json'` |
| `<arm> round <r> sample <i> timed out after <n> s …` | A timed sample command stalled past `--command-timeout` (a parity command's stall is in the `parity mismatch …` row) | Find why it hangs on the fixture, or raise `--command-timeout` for a genuinely slow surface |
| `<arm> round <r> sample <i> wrote more than <n> bytes of stdout …` | A timed sample command's output passed `--output-limit-bytes` (a parity command's overflow is in the `parity mismatch …` row) | Pick a smaller probe, or raise `--output-limit-bytes` |
| `perf lane busy: <holder>` | Another perf run holds the lane | Wait for it, or raise `--lane-wait` |
| `disk gate: … at or above 80% …` | The parent filesystem is too full | Free space per RB-11, then rerun |

## Related references

- [Task authoring guide: timing criteria](../../crates/orbit-core/assets/skills/orbit/references/task-authoring-contract.md)
- [Build budget](./RB-02-build-budget.md) — the admission `build-pair.sh` builds under.
- [Soak-test dashboard memory](./RB-21-web-memory-soak.md) — a synthetic-fixture harness for memory, not timing.
