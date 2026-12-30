---
id: RB-13-perf-timing-protocol
type: runbook
summary: Produce hard-timing evidence for a perf task — frozen store fixture, exact release build pair, serial base/candidate/control runs — and attach it for review.
reader: "a contributor or agent producing hard-timing evidence for a performance task"
question: "how do I measure a performance change with the paired timing protocol and attach valid evidence?"
tags: [performance, development, validation]
paths: ["scripts/perf/**"]
related_features: []
related_artifacts: [ORB-26322, ORB-26395, ORB-25652, ORB-25672, ORB-25638, ORB-26617]
last_validated: 2026-11-22
created_date: 2026-11-21
---

# Measure a Perf Task With the Paired Timing Protocol

Snapshot a frozen store fixture to start producing comparable hard-timing evidence from paired release builds and serial runs. Use this protocol when acceptance criteria gate on a hard CLI or HTTP p95 bound; informational timings do not need it.

```sh
python3 -I scripts/perf/fixture.py snapshot --workspace <ws> \
  --out <scratch>/perf-<slug>/snapshot --git-metadata <checkout>
```

**On this page**

- [Check host, owner and safety rules](#check-host-owner-and-safety-rules)
- [Choose the baseline and candidate](#choose-the-baseline-and-candidate)
- [Run the paired timing protocol](#run-the-paired-timing-protocol)
- [Prepare and use a restored root by hand](#prepare-and-use-a-restored-root-by-hand)
- [Stay within command time budgets and IO limits](#stay-within-command-time-budgets-and-io-limits)
- [Read the protocol artifact schemas](#read-the-protocol-artifact-schemas)
- [Troubleshoot exit 2 refusals](#troubleshoot-exit-2-refusals)
- [Copy templates for perf briefs and auto-tasks](#copy-templates-for-perf-briefs-and-auto-tasks)
- [Related references](#related-references)

<a id="owner-host-and-safety"></a>

## Check host, owner and safety rules

This is the default evidence route accepted by the [task authoring guide](../../crates/orbit-core/assets/skills/orbit/references/task-authoring-contract.md) and **task-pilot** (the automated review that checks new briefs before work starts). Perf briefs cite this runbook instead of inventing a custom fixture, build or sampling procedure.

Four scripts under `scripts/perf/` run the protocol: three entry points plus `perf_common.py`, which owns the shared host guards.

| Script | What it does |
|---|---|
| `fixture.py snapshot` | Freezes one workspace of a store into a fixture, reading the source read-only. |
| `fixture.py restore` / `clean` | Creates or removes a disposable root (own `HOME` and workspace) from that fixture. |
| `fixture.py prepare` | Converges managed defaults and records envelope proofs on a restored root, untimed. |
| `build-pair.sh` | Builds the release `orbit` binary for baseline and candidate revisions, or an uncommitted working tree. |
| `paired.py` | Writes a bounded manifest summary, checks output parity, then times base, candidate and control. |
| `perf_common.py` | Owns the serial lane (`lane-exec`), disk gate (`disk-gate`) and empty-output check (`require-absent-or-empty`). |

Follow these safety boundaries on every run:

- **Host.** Run on the `ws_orbit` owner host (the machine class that measured ORB-25652 and ORB-25672), so timings stay comparable.
- **Owner.** The **implementing leaf** (the worker run executing the perf task) owns its serial run and holds the perf lane while building and sampling.
- **Live services untouched.** The run touches only restored fixture roots and the `orbit web serve` processes `paired.py` starts on them. It never touches the live store (`~/.orbit/orbit.db`), `orbit-web.service`, the scheduler or a **drain** (the background `orbit run auto` loop).
- **Live load.** A live drain shares the host. The **control arm** (a second copy of the base binary) absorbs host noise: noise widens control spread and yields `inconclusive`, never a false `pass`.
- **Read-only source.** `fixture.py snapshot` opens every source SQLite file via a `mode=ro` URI (`open_source_read_only` in `scripts/perf/fixture.py`) and copies other files by reading them. It never writes, write-locks, reconciles or signals a service.
- **No credentials.** Snapshot skips `.zprofile` and other shell profiles, `clock.env`, `*.env`, token, secret, credential and key files, plus `plugin-secrets/`, `ssh/` and `.gnupg/` trees anywhere. Copied `.git/config` drops remote URL userinfo, and the manifest counts skipped files.
- **Protected roots.** `restore`, `prepare` and `clean` refuse paths that are, resolve (through symlinks) under, or contain `~/.orbit` or any checkout `.orbit/` in `~/.orbit/workspaces.json` (the live workspace registry). A run worktree's `.orbit/state/worktrees/<run>/.orbit/tmp/` scratch directory is allowed.
- **Registry and clean guards.** `clean` refuses any directory `restore` did not create. An unreadable, malformed or non-object `~/.orbit/workspaces.json` refuses the run; only a missing file names no checkouts.
- **No network.** CLI samples run under `unshare --map-current-user --net` when unprivileged namespaces are allowed, and `paired-summary.json` records whether it did. HTTP servers listen on host loopback. Nothing starts an agent or contacts a provider.

<a id="serial-lane"></a>

### Serial lane

`build-pair.sh` and `paired.py` hold one host-wide `flock` lock (the **perf lane**) for their whole run. Two perf tasks never build or sample at once.

`build-pair.sh` invokes `scripts/perf/perf_common.py` (`lane-exec`, `disk-gate`, `require-absent-or-empty`) instead of duplicating those guards.

The lock sits at `$HOME/.orbit/cache/perf-lane/lane.lock` of the user's passwd home. It lives beside the [build budget](./RB-02-build-budget.md) locks, outside every store and state directory, and is writable inside Orbit's Linux activity sandbox (`/var/tmp` is read-only there).

Set `ORBIT_PERF_LANE_LOCK` to override the lock path; every perf run on a host must use the same path. While held, the lock file records its holder:

```json
{"entry": "paired.py", "host": "<host>", "pid": 58353, "run_id": "jrun-…", "started_at": "2026-11-21T09:54:42Z", "task_id": "ORB-…"}
```

A run that cannot take the lane within `--lane-wait` seconds (default `900`, or `ORBIT_PERF_LANE_WAIT_SECONDS`) exits 2 with `perf lane busy: <holder>`.

#### How drain admission serializes perf tasks

The drain treats the perf lane as an admission resource so a leaf does not spend implementation time only to find the lane busy.

- Tasks tagged `performance` or `perf-review` need the lane. (The `perf-review` **auto-task** — a scheduled task template — applies those tags to hard-timing tasks.) They wait while another tagged task is `in-progress`, carried by a live leaf, or in the same wave.
- A pull onto the same host waits on a live claim on that machine. When pulling on the owner host, it also waits on an owner-wave perf task still in `backlog` or a live local delivery carrying one.
- A perf task running on another machine does not hold this host's lane.
- Waiting tasks report `perf_lane_busy`. `orbit run readiness` and the drain pass name the lane and the holding task in `blocking_task_ids`. Admission resumes once that task leaves `in-progress` and no owner-local wave holds the lane.
- Other work is unaffected. A perf task without either tag is not serialized; an informational task carrying either tag waits for the lane too, costing only a wait.
- `--lane-wait` remains the second defense for runs outside the drain, such as an operator measurement or an explicit `orbit run ship`.

<a id="disk-gate-and-cleanup"></a>

### Disk gate and cleanup

Before creating a snapshot, restore root, pristine copy, builds directory or results directory, each script checks `df --output=pcent <parent>`. At `80%` or higher it creates nothing and exits 2 with the reading, citing RB-11 (`ws_constellation` runbooks).

For `--candidate-worktree`, `build-pair.sh` checks the filesystem holding the temporary index and objects (`TMPDIR`, or `/tmp` when unset) before creating them. It still checks the builds directory on its own filesystem, which may differ.

Each script removes its scratch directories on exit: exported sources, target directories and `paired.py`'s `.work/` (fixed root, pristine copy and control binary). On failure, each script removes its output directory too. A refused parity check keeps `parity.json`. A refusal handled by the fixture reset reporter during initialization or a later reset keeps both `parity.json` and `paired-summary.json` for diagnosis; refusals before that handler runs, such as the pristine-copy disk gate, can leave only stderr and no output directory. Pass `--keep` to retain separate full restores for debugging.

## Choose the baseline and candidate

Pick the two revisions before building:

- **Baseline.** Use the merge-base commit the task branch starts from. In a managed run this is the delivery's `base_sha`; otherwise run `git merge-base <task-branch> agent-main`.
- **Candidate during `implement_bundle`.** During `implement_bundle` (the workflow step that edits the checkout before the **delivery commit**), `HEAD` is still the pinned base. Pass `--candidate-worktree <checkout>` instead of `--candidate`.
- **Candidate after the delivery commit.** For a review rerun after the pipeline commits the candidate, pass `--candidate <commit>` with the reviewed final head.

With `--candidate-worktree <checkout>`, `build-pair.sh` snapshots tracked and untracked files (excluding ignored ones) into a temporary commit (`GIT_INDEX_FILE`, `ls-files --stage` into `update-index --index-info`, `git add --all`, `write-tree`, `commit-tree -p HEAD`). Its index and objects stay in a throwaway directory, leaving `HEAD`, index, files and git metadata untouched even when the git directory is read-only.

`provenance.json` names that snapshot commit and tree and sets `revisions.candidate.working_tree_snapshot` to `true`. `paired.py` times the binaries `build-pair.sh` writes and does not need a separate candidate commit. A clean worktree (or only ignored files) resolves to `HEAD`, triggering the equal-commit refusal if base is `HEAD`.

Both revisions build with the same command, profile and toolchain on the same host, recorded in `provenance.json`. `build-pair.sh` refuses the same commit twice and refuses byte-identical binaries (ORB-25652's first candidate silently reused the baseline binary).

The fixture's store schema must not be newer than the baseline binary understands. Snapshot a store the baseline can open; each arm migrates a copy that the harness resets from the pristine root before its observation or round.

For a historical comparison, record the source locator, capture date in UTC, manifest SHA-256 and both commits. Keep the complete private capture or a reconstruction recipe for both consumers. A digest alone cannot recover deleted files. Check each release on its own fresh restore with `fixture.py prepare` before measuring. If a release rejects the layout or task envelopes, stop. Never strip fields to force compatibility. If the original capture is unavailable, record the missing source and obtain the owner's agreement on the narrower comparison and what it can establish.

### Identical binaries

Do not pass the same commit twice to bypass the identical-binary refusal, and do not remove the check. Doing so makes the candidate silently measure the baseline.

When both release binaries share the same SHA-256, `build-pair.sh` exits 2 with `built identical binaries` and writes no pair. Scripts-only changes and other trees whose release build matches base hit this case.

Time the change only after an edit produces a different binary. Until then, use the diff plus these perf script tests as evidence:

```sh
python3 -I scripts/perf/test_paired_cli.py
python3 -I scripts/perf/test_fixture_cli.py
python3 -I scripts/perf/test_perf_common_cli.py
python3 -I scripts/perf/test_build_pair_worktree.py   # when build-pair.sh changes
```

<a id="procedure"></a>

## Run the paired timing protocol

Run every step from the repository root of the checkout that holds `scripts/perf/`. Define these placeholders before you start:

- `<slug>`: measurement name, such as `doctor-p95`.
- `<ws>`: workspace to freeze (registry id, name or storage id).
- `<scratch>`: the run's `$ORBIT_SCRATCH_DIR` (`.orbit/tmp/` in a **managed worktree** — the isolated checkout a managed run works in).

### 1. Freeze the fixture

Add `--git-metadata <checkout>` when the measured code reads Git state (`orbit doctor` does). Pass `--global-root <dir>` for a non-default global root (default `~/.orbit`), and `--exclude <path>` to omit a workspace `.orbit`-relative path.

```sh
python3 -I scripts/perf/fixture.py snapshot --workspace <ws> \
  --out <scratch>/perf-<slug>/snapshot --git-metadata <checkout>
```

The snapshot keeps the workspace's **task bundles** (each task's `task.yaml`, history, comments and artifacts) and its **task-index** rows (`~/.orbit/tasks/index.sqlite`). It also keeps retained job runs, run states, steps, audit events, routine fires, cursors, pauses and `.orbit/` state directories. `state/worktrees`, `state/logs` and `tmp` are excluded.

In the global store, rows of other workspaces are dropped. A row stays when `workspace_id` or `source_workspace` names this workspace or is `NULL`; tables without either column stay whole.

Check `state_distributions` in `snapshot-manifest.json` before relying on a snapshot. ORB-25652's first fixture omitted retained runs and routines, making probes read 1–33 ms against 300+ ms deployed.

For a linked reftable checkout, `snapshot` keeps the shared ref stack and reconstructs the selected `HEAD` and per-worktree refs in the standalone copy. Selected per-worktree reflog history is not retained.

The snapshot also copies `task_bundle_bindings` rows (and their `workspace_bindings` rows) for tasks another workspace registers that a kept relation targets, and nothing else of that workspace. These rows preserve target-registration metadata for cross-partition relations in the snapshot. Without them, `ws_orbit`'s 791 cross-partition relations appear dangling in the snapshot even though they resolve in the live store. A task-index rebuild can still index a dangling relation as written.

#### Index and bundle consistency

The task index and bundle tree are copied at different instants while drains write. A task updated in between can mismatch. For example, in ORB-26617, ORB-26596 had index `updated_at` `21:55:19.376518147Z` vs `task.yaml` `21:55:56.672174779Z`. One such row sends every task read of the restored root into a full bundle scan.

After copying, `snapshot` checks every copied `task_bundle_index` row for the workspace against its copied bundle:

1. Each task must have a `task_bundle_bindings` row, an index row and a bundle directory.
2. The row's `updated_at` must equal the top-level `updated_at` instant in `task.yaml` (the index spells UTC `+00:00`, the envelope `Z`).
3. For drifted tasks, `snapshot` re-copies all rows keyed by `task_id` or `source_task_id` from one `mode=ro` read transaction, then re-copies each bundle, for up to 5 rounds.

If any task still disagrees after 5 rounds, `snapshot` refuses, names up to 10 tasks and why (`ORB-2: index updated_at … != task.yaml updated_at …`), and removes partial output. `task_index_consistency` in the manifest records the outcome; a store without `task_bundle_index` records `checked: false` and the reason.

### 2. Build the release binary pair

This runs two cold release builds (about 15 minutes each on the owner host).

During `implement_bundle`, build the uncommitted candidate from the checkout:

```sh
scripts/perf/build-pair.sh --base <base-commit> --candidate-worktree <checkout> \
  --out <scratch>/perf-<slug>/builds
```

After the delivery commit, a review rerun names the committed head instead:

```sh
scripts/perf/build-pair.sh --base <base-commit> --candidate <candidate-commit> \
  --out <scratch>/perf-<slug>/builds
```

### 3. Run parity and timing

`paired.py` runs parity first, once per arm, and starts timing only if every arm matches.

For a CLI surface:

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
```

For an HTTP surface:

```sh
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

Repeat `--qualifying-task-count NAME=COUNT` for every qualifying-task count the acceptance criteria require. Record the observed count, not the threshold; the flag records evidence and does not alter any check.

#### Doctor parity masks

Mask only timing fields and the time or host text named for a route. Never pass `--parity-mask message`, which hides `message` on every row and defeats the parity check.

`orbit doctor --json` outputs a JSON array of rows (`check`, `duration_ms`, `status`, `message`, `remediation`). Mask `duration_ms` everywhere with `--parity-mask`, and mask `message` only on the four rows below. Those four drifted between arms on `ws_orbit` while every arm exited 0, because each checksum reset takes minutes.

| Row | Why `message` is masked |
|---|---|
| `disk-space` | Free space in GiB changes with host activity between arms. |
| `routine-freshness` | Time since last success moves during resets (`last succeeded 54m ago` vs `56m ago`). |
| `store-retention` | Count of rows older than 60 days shifts during resets (e.g. `17522` vs `17581`). |
| `provider-limits:muse` | Provider pressure changes (`x6.62` vs `x6.63`). Field is text after the last colon. |

`status`, `remediation` and `check` stay visible on masked rows, and all other rows stay whole. Any difference in an unmasked field refuses.

- `--parity-mask-row KEY=VALUE:FIELD` removes `FIELD` only from JSON array elements whose `KEY` equals `VALUE` as a JSON string. Repeat once per row, or comma-separate fields for the same row.
- `parity.json` records selectors in order in `row_masks`. A malformed value is a usage error.
- A selector matching no row in an arm's parity output refuses (`match` false, `observation_failures` names `row mask matched no row`), never a silent pass.
- When `--parity` is set, selectors must match that command's output. The HTTP body is masked where rows match, and a non-doctor HTTP body does not fail the selector by itself.
- Rows present in only one arm, or the same rows in a different order, still refuse.

#### Check doctor and grouped-board admission without timing

Use `--parity-only` to stop at the sampling gate. It runs the usual preparation, observations, masks and refusal checks for all three arms. A match exits 0 with the manifest summary and `parity.json`. There are no rounds, samples or timing verdict. Omit `--bound-ms` and use the same command for `--cli` and `--parity`. A small disposable workspace with review and proposed tasks can establish admission. Production timings still need the leaf's approved fixture and full protocol.

On a frozen store, review deliveries can age past a health threshold during restore. The standing-drain totals and grouped board risk timestamps can also drift across arms. To compare the state at capture completion, use `--snapshot-clock` with a trusted Linux libfaketime library and dynamically linked binaries. Supply the same option to any manual `fixture.py prepare`. Run the harness on host time, without `LD_PRELOAD` or `FAKETIME*` overrides.

The harness checks a child for frozen UTC wall time and advancing monotonic time. It gives the clock settings to the arm processes during preparation, parity, HTTP service and any authorized rounds. File timestamps and the harness timer retain their normal semantics. Timing includes preload overhead on every arm. Older manifests without a completion epoch support host time only. Taking a new snapshot of an old backup records today's capture time.

For example, set `SNAPSHOT`, `DIGEST`, `BUILDS`, `LIB` and `OUT` to the disposable snapshot directory, recorded manifest SHA-256, release pair directory, trusted `libfaketimeMT.so.1` path and a fresh scratch output directory. Run in Bash with Git metadata included in the capture.

```bash
set -e
printf '%s  %s\n' "$DIGEST" "$SNAPSHOT/snapshot-manifest.json" | sha256sum -c -
admit=(python3 -I scripts/perf/paired.py --builds "$BUILDS" --snapshot "$SNAPSHOT"
       --parity-only --reset-mode cached-checksum --snapshot-clock "$LIB"
       --parity 'doctor --json' --parity-mask duration_ms
       --parity-mask-row check=disk-space:message --parity-mask-row check=routine-freshness:message
       --parity-mask-row check=store-retention:message --parity-mask-row check=provider-limits:muse:message)
"${admit[@]}" --out "$OUT/doctor" --cli 'doctor --json'
"${admit[@]}" --out "$OUT/board" \
  --http '/api/tasks/all?status=in-progress,review,blocked,proposed,backlog&group=status&limit=25&status_limit=in-progress:200,review:200,blocked:200,proposed:200'
```

Verify the expected tasks appear in the returned sections. Keep the full standing-drain message and risk timestamps visible. A nonzero doctor exit, even identical across arms, disqualifies the fixture. Preserve the refusal and capture a healthy source. A later timing run repeats parity from scratch.

#### How `paired.py` runs and scores the arms

`paired.py` compares three arms on the same restored fixture:

| Arm | Binary | Role |
|---|---|---|
| `base` | Baseline binary from `build-pair.sh` | Reference timing |
| `candidate` | Candidate binary from `build-pair.sh` | Measured change |
| `control` | Copy of `base` at a second path | Measures unchanged-build spread |

- **Order.** Rounds interleave forward then reversed (`base candidate control`, then `control candidate base`, …). With two arms over three rounds this is ORB-25652's A B B A A B. Order is recorded.
- **Rounds.** Each round starts from the same restored state (fixed root reset from pristine copy, or a separate full restore with `--keep`). It discards `--warmup` runs, then takes `--samples` sequential samples at least `--gap-ms` apart, recording wall ms and exit status. Any nonzero exit or non-2xx HTTP status fails the run.
- **Prepare.** After every restore or reset, before each arm's parity check or round, that arm's binary runs `fixture.py`'s `PREPARE_COMMANDS` untimed under sample bounds: `orbit workspace sync`, then `orbit task list --json`. Nonzero exit or a bound hit refuses, naming arm and command. See [Envelope proofs and global defaults](#restored-fixtures-envelope-proofs-and-global-defaults). Runs are logged under `prepare` in `parity.json` and `paired-summary.json`.
- **CLI mode.** Times `<binary> <orbit args>` in the restored root.
- **HTTP mode.** Starts each arm's `orbit web serve --no-open --port 0` (ephemeral port) on its restored root. It waits for the address and a first answer, times paced GETs, then stops and reaps the server. Parity and timed GETs never follow redirects; a redirect fails the non-2xx check.
- **Process-group bounds.** Each parity or CLI sample runs as its own process-group leader with stdout drained. Passing `--command-timeout` seconds (default `300`) or `--output-limit-bytes` of stdout (default `16 MiB`) sends SIGTERM, then SIGKILL after 5 s grace, to the group and exits `2` naming arm and bound.
- **Group sweep and bound records.** Clean exits still sweep the process group so no descendant outlives it. Both bounds appear under `limits` in `parity.json` and under `protocol` in `paired-summary.json`.
- **Cancellation.** SIGTERM, SIGHUP or Ctrl-C stops the running arm command or `web serve` group, releases the lane, cleans up like a failed run and exits `128 + signal`. SIGKILL skips harness cleanup; the enclosing run's containment reclaims leftovers.
- **Host pressure.** `/proc/loadavg` and the count of Orbit-managed processes (carrying `ORBIT_MANAGED_RUN_CONTEXT`) are read before and after each round.

Parity checks obey these rules before sampling begins:

- `--parity` runs once per arm; in HTTP mode each arm's timed-path response body is compared too.
- A match requires a successful observation from every arm: `--parity` must exit `0`, and `--http` must return `2xx`.
- At least one observation must exist. Omitting `--parity` in CLI mode is a missing observation, not agreement. Passing an empty or whitespace-only `--parity` is a usage error. Identical nonzero exits are a failed probe, even when stdout is empty.
- JSON outputs are compared after removing `--parity-mask` fields (key names at any depth or dotted paths), applying `--parity-mask-row`, and replacing the root path with `<root>`. Repeat `--parity-mask` or list several names after one flag; `parity.json` records `masks` and `row_masks`.
- A missing observation, failed probe, unmatched row selector, bound hit or output difference fails parity. `paired.py` still writes `parity.json` with `match` false, exits `2` without sampling, and issues no bounded timing verdict.

Aggregation and verdicts:

- Per round, `paired.py` computes the nearest-rank p95 (ORB-25638): the `⌈0.95·n⌉`-th smallest sample.
- Per arm, it takes the median of that arm's round p95 values.
- Control spread is the larger of `range(control round p95s)` and `|median(control) − median(base)|`.

| Verdict | Condition | Meaning and exit status |
|---|---|---|
| `pass` | `candidate median ≤ bound − control spread` | Criterion met. Exits `0`. |
| `fail` | `candidate median > bound` | Measured failure. Exits `0`. |
| `inconclusive` | Otherwise (with `--bound-ms`) | Rerun with more `--rounds`; never pass. Exits `0`. |
| `informational` | No `--bound-ms` supplied | Informational timing only. Exits `0`. |

Any refusal exits `2`.

### 4. Attach and verify the evidence

`paired.py` writes `results/snapshot-manifest-summary.json` within the 1,048,576-byte artifact limit. It records the full manifest's host path, byte size, SHA-256, file count, supplied qualifying-task counts, snapshot id and base/candidate revision ids. The full `snapshot/snapshot-manifest.json` stays on the host for restore and is not attached; its digest in the summary identifies it.

Always create a fresh `evidence` directory before splitting so old parts cannot mix into the handoff. Split each of the five attachable files into numbered 1 MiB parts, verify the host manifest digest, attach under `performance/<slug>/`, and cite the paths in the execution summary:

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

To verify the handoff, download all parts and checksums into an empty directory, reconstruct each file, and check its SHA-256 (shown for the summary). Confirm its manifest digest matches the host-side manifest before cleaning up the fixture:

```sh
cat snapshot-manifest-summary.json.part-* > snapshot-manifest-summary.json
sha256sum -c snapshot-manifest-summary.json.sha256
```

### 5. Clean up

Confirm every artifact is attached and verified before running `rm -rf`. This deletes the snapshot, builds, results and evidence directories under `<scratch>/perf-<slug>`. (Remove any root left by `fixture.py restore` with `fixture.py clean --into <dir>`.)

```sh
rm -rf <scratch>/perf-<slug>
```

## Prepare and use a restored root by hand

<a id="restored-fixtures-envelope-proofs-and-global-defaults"></a>

### Envelope proofs and global defaults

A restored root must match the state of a live host running the binary under test, or timing measures a cold path live never takes (ORB-26617). `fixture.py prepare` and every `paired.py` restore or reset run two untimed commands with the arm's binary before timing.

#### 1. Global-default convergence (`orbit workspace sync`)

The snapshot copies live `~/.orbit/resources`, whose **managed defaults** (shipped Orbit templates and activities) match whichever binary last converged the host. A binary shipping different defaults can read them as stale or invalid. For example, a 0.52.0 `activities/task_pilot.yaml` disallowing a removed tool withdraws that activity and fails doctor's `artifacts-activities` check.

`orbit doctor` opens read-only and never reconciles defaults; on a live host `orbit update` runs `workspace sync`. Running `orbit workspace sync` per arm compares converged states while preserving locally edited managed files.

#### 2. Envelope proofs (`orbit task list --json`)

The task registry's `task_envelope_stamps` rows let listings skip parsing unchanged `task.yaml` files by matching `size:mtime:device:inode`. Restored files get new inodes and mtimes, voiding every copied proof. Read-only `orbit doctor` never records new proofs, so each listing re-parsed all ~15k envelopes.

`orbit task list --json` is a writable listing whose freshness scan re-proves each envelope against its index row and stores the proof. A `paired.py` reset copies back only checksum-changed files, so unchanged envelopes keep the inodes their proofs name.

`prepare` writes only inside the restored root. The snapshot stays read-only toward the live store; neither step touches live state.

<a id="use-a-restored-root-by-hand"></a>

### Use a restored root by hand

`fixture.py restore --snapshot <snapshot-dir> --into <dir>` verifies every file's size and SHA-256 against the manifest (refusing unlisted files) before copying. It creates `<dir>/home` (global root `<dir>/home/.orbit`) and `<dir>/checkout` (workspace root `<dir>/checkout/.orbit`, plus `.git` when snapshotted).

`restore` rewrites source absolute paths in the copied registry, configs, generation and layout records, task records and databases. It runs one pass over every source path, so a root restored inside scratch is not rewritten twice. Verified task-artifact blobs under `artifacts/files/` stay byte-for-byte intact so bundle manifest digest checks still pass.

`restore` prints the isolated shell environment to use:

```sh
export HOME="<dir>/home"
export USERPROFILE="<dir>/home"
export XDG_CONFIG_HOME="<dir>/home/.config"
export GIT_CEILING_DIRECTORIES="<dir>"
cd "<dir>/checkout"
# workspace selector: --workspace <name>  (registry id <id>)
```

Unset every inherited `ORBIT_*` and `GIT_*` variable before running `orbit` there, as `paired.py` does. Do not set `ORBIT_ROOT` or pass `--root`. An explicit root pins one directory as both workspace and global root (`resolve_orbit_roots` in `crates/orbit-runtime/src/base/path/resolve.rs`), hiding the fixture's global store and task bundles.

Instead, Orbit resolves the workspace from the initialized `.orbit/` in the working directory (resolution step 3, ahead of linked-worktree discovery) and the global root from `HOME`. `restore` refuses a root whose `.orbit/config.yaml` does not name the fixture workspace, preventing fallthrough to an enclosing checkout.

Before timing a binary in a manually restored root, prepare it with that binary (prints each command's exit status and wall time):

```sh
python3 -I scripts/perf/fixture.py prepare --into <dir> --binary <orbit>
```

## Stay within command time budgets and IO limits

<a id="per-command-time-budget"></a>

### Per-command time budget

A managed leaf runs each protocol command in the foreground and waits for it. The process ends with the command; a result collected later is not evidence.

Plan each command against a 60-minute cap. A live-sized `ws_orbit` doctor run once exceeded it: restoring the 33 GB snapshot took 38 minutes because `rewrite_database` scanned the 17 GB store once per text column. Restore plus parity took 43 minutes, and nine further resets pushed `paired.py` past 60 minutes. `rewrite_database` now updates all columns of a table in one `UPDATE`, scanning once per table.

A command started via `proc.spawn` (Orbit's subprocess tool) inside an activity is also clamped to the activity's remaining budget and at most 45 minutes (`PROC_SPAWN_MAX_TIMEOUT_MINUTES`). Size each command for the cap that applies. Keep `fixture.py snapshot`, `build-pair.sh` and `paired.py` as separate commands so each gets the full cap.

`paired.py` is one process that restores once, checks parity on every arm, then runs all rounds. The timing verdict requires `--rounds 3 --samples 10 --warmup 1`. When that invocation cannot finish inside the cap:

1. Leave the snapshot and builds directory in place so the next command reuses them.
2. Time one standalone restore before spending the cap on a run that cannot finish:

   ```sh
   python3 -I scripts/perf/fixture.py restore \
     --snapshot <scratch>/perf-<slug>/snapshot \
     --into <scratch>/perf-<slug>/restore-probe
   ```

   Record the wall time, then clean the probe with `python3 -I scripts/perf/fixture.py clean --into <scratch>/perf-<slug>/restore-probe`. `paired.py` restores again into its own work directory; the probe only shows whether the rewrite still dominates.
3. If restore alone leaves no room for parity and nine round resets, do not start `paired.py` under the agent cap. Never shrink `--rounds`, `--samples` or masks to make it fit.
4. Record the restore wall time and note that no verdict was produced. An operator runs that same `paired.py` command on the `ws_orbit` owner host, outside the agent cap, against the snapshot and builds in scratch and attaches the artifacts.

<a id="fixture-io-and-drain-admission"></a>

### Fixture IO and drain admission

A paired run verifies the complete snapshot, restores and path-rewrites once into `<results>/.work/root` (`<results>` is `--out`), and saves a pristine copy at `<results>/.work/pristine`. That first restore serves the first parity observation without a reset.

Every later parity observation and round resets `<results>/.work/root` synchronously from `<results>/.work/pristine`. The default `--reset-mode checksum` uses `rsync -aX --checksum --delete`. Rsync checksums both trees, copies changed files, removes added entries and restores extended attributes. Each reset finishes before the next arm starts.

`--reset-mode cached-checksum` opts into caching SHA-256 digests of the pristine copy once. Each reset hashes matching-size files in the fixed root. Rsync transfers the files whose bytes differ, then reconciles the full tree for missing or differently sized files, additions and metadata. Before starting the next arm, the harness checks paths, modes, ownership, nanosecond mtimes, extended attributes, content and unchanged file inodes against the baseline and pre-reset root. It reuses the pre-reset digest where the file identity and stat fingerprint still match. This includes SQLite files and their sidecars.

The cached mode requires readable regular files and directories in the initial restore, Python xattr support and rsync with xattrs, nanosecond mtime comparison and NUL-delimited file lists. The pristine tree is private to the harness and must stay immutable. The harness refuses traversal across filesystem devices and rejects hard-linked regular files in cached mode. Arm processes must be stopped before reset, with no other writers. A capability or verification failure refuses the whole run and records the attempted mode and reason in both reports. Start a new run in a fresh output directory with the default checksum mode for the strict fallback. One run always uses one strategy.

Disposable block snapshots and reflink copies were evaluated as alternatives. They depend on filesystem or volume support, and replacing the fixed tree with a clone does not preserve the device and inode identities in warmed envelope proofs. File-by-file reflinking would still need to identify changed files and reconcile deletions and metadata. The cached mode keeps the existing root and uses rsync for that reconciliation. Quick checks based only on size and mtime would miss equal-size, equal-mtime writes. The evaluation used synthetic fixtures and deterministic I/O counts.

Setup and checksum scans still generate heavy disk IO on live-sized fixtures alongside other host activity. In November 2026, a 3 × 10 `doctor` CLI run on a 33.4 GB, 547,840-file `ws_orbit` snapshot took about 62 minutes. That run used binaries `dcd16ce91` and `2c38e9f8` with `paired.py` from `agent-main` `a1082a9f`. One-minute IO-full readings peaked at 27.54%, with two consecutive readings at or above 20%. These host-dependent figures are not a guarantee.

With `--keep`, each parity observation and round gets its own full restore (`root-parity-<arm>` or `root-<arm>-<round>` under `<results>/.work/`), kept for diagnosis at higher IO cost. `--keep` and `--reset-mode` are mutually exclusive.

The protocol does not exempt its IO or change drain throttle thresholds, which are fixed rather than settings. Monitor `/proc/pressure/io` and schedule or investigate runs that sustain pressure.

Orbit's IO hold reads Linux `/proc/pressure/io` `full avg60` (the share of the last minute in which every runnable task stalled on disk I/O). The reading is host-wide, while admission is decided per drain from its effective `workflow.resource_throttle.enabled` setting (on by default; workspace overrides apply per workspace).

A drain with throttling off gets an empty verdict without sampling. It is never held, even while another workspace's drain on the same host is held. The hold stops only new admissions; running work continues.

| Phase | Trigger | Effect |
|---|---|---|
| **Start** | Reading ≥ `20%` (`critical` immediately) sustained across the 10 s window (`RESOURCE_SUSTAIN_WINDOW` in `crates/orbit-runtime/src/host/resource/mod.rs`). | Hold starts at the first reading ≥ 10 s after window open (by observation time). Below `20%` before then restarts the window. |
| **Reset** | Sample older than 15 s, invalid reading (outside 0–100) or gap > 15 s between samples. | Resets the sustain window and drops any hold. |
| **Clear** | Readings ≥ `10%` keep the hold; first reading < `10%` clears it. | Clears the IO hold immediately, with no sustain window needed. |

Clearing the IO hold lifts only that hold. Admission still waits on other held resources (memory, CPU and disk each hold on their own marks, listed in `resource_throttle.resources`). It also waits on the perf lane (`perf_lane_busy`), file locks, dependencies, workspace claims and, under **auto-concurrency `enforce`** (forecast-based concurrency gating), forecast capacity. A drain can stay idle after IO drops below 10%.

<a id="artifact-schemas"></a>

## Read the protocol artifact schemas

The five attached protocol artifacts are JSON objects with `"schemaVersion": 1` and a `kind`. The full `snapshot-manifest.json` stays on the host and is not attached.

### `snapshot-manifest-summary.json`

`kind: orbit-perf-snapshot-manifest-summary`. `paired.py` refuses to write this summary if it exceeds 1,048,576 bytes.

| Field | Meaning |
|---|---|
| `manifest.path_on_host`, `size_bytes`, `sha256`, `file_count` | Host path and integrity summary for the full manifest kept in the snapshot directory. |
| `qualifying_task_counts` | Observed counts supplied with repeated `--qualifying-task-count NAME=COUNT` flags. |
| `snapshot.id`, `epoch`, `source_workspace` | Snapshot id (`workspace:epoch:first-16-manifest-sha256`), source workspace and epoch. |
| `revisions.base`, `candidate` | Full commit ids from `provenance.json`. |

### `snapshot-manifest.json`

`kind: orbit-perf-snapshot`. Stays on the host for restore and local verification; attach its bounded summary instead.

| Field | Meaning |
|---|---|
| `source` | `selector`, `registry_id`, `name`, `storage_id`, `global_root`, `home`, `repo_root` and `orbit_dir`. |
| `source_access` | Statement that every SQLite source opened `mode=ro` and nothing wrote to or signalled it. |
| `snapshot_epoch`, `snapshot_at` | When the snapshot was taken (Unix seconds, UTC). |
| `snapshot_completed_epoch` | UTC Unix seconds after file inventory. Required for clock replay. |
| `workspace_keys` | Workspace identifiers whose rows were kept. |
| `databases` | Per database: `method` (`filtered-copy-single-read-transaction` or `online-backup-api`), `filtered`, `scope_columns`, `kept_whole` and `tables` (row counts). |
| `state_distributions` | `job_runs_by_state`, `job_run_steps_by_state`, `routine_fires_by_state`, `routine_fires_by_routine`, `routine_cursors`, `routine_pauses`. |
| `git_metadata` | `null`, or the checkout, per-worktree Git dir and Git common dir copied. |
| `task_index_consistency` | `checked`; when true: `tasks`, `drifted` (first disagreements and `reason`), `reconcile_rounds`, `foreign_relation_target_bindings`; when false: `reason`. |
| `excluded` | Counts of credential-like and non-regular files skipped, plus excluded workspace paths. |
| `files` | Every copied file: `path`, `size` and `sha256`. |

The global store and task index are copied table by table inside one read transaction of a `mode=ro` connection. SQLite's online backup API would copy every page (17 GB for the shared store), and append-only triggers refuse the deletes a backup would then need. Workspace databases are copied whole with the online backup API.

### `provenance.json`

`kind: orbit-perf-build-pair`.

| Field | Meaning |
|---|---|
| `revisions.base`, `revisions.candidate` | Each holds `commit`, `tree`, `working_tree_snapshot`, `binary`, `binary_sha256`, `cargo_config_sha256` and `cargo_lock_sha256` (plus `role`). |
| `requested` | Requested `base`, `candidate` and `candidate_worktree`. |
| `profile`, `features`, `cargo_command` | Build profile, features and exact Cargo command. |
| `build_stub` | `true` only for the `ORBIT_PERF_BUILD_PAIR_STUB` test hook; never a real measurement. |
| `source_export`, `cargo_target_dir` | How sources were exported and target directory isolation. |
| `rustc_vv`, `cargo_version`, `rustc_wrapper` | Compiler version output, Cargo version and wrapper setting. |
| `codegen_env` | `RUSTFLAGS`, wrapper, target, C toolchain and `CARGO_PROFILE_RELEASE_*` values (`null` when unset). |
| `host`, `machine_id`, `created_at` | Hostname, machine id and UTC timestamp. |

`working_tree_snapshot` is `true` only for a `--candidate-worktree` build whose tree differed from `HEAD`. `commit` and `tree` record that temporary snapshot commit, which is not stored in the checkout.

### `parity.json`

`kind: orbit-perf-parity`.

| Field | Meaning |
|---|---|
| `command`, `http_path` | `--parity` string (`null` if omitted) and HTTP path (`null` in CLI mode). |
| `parity_only`, `binary_sha256` | Whether the run stops at parity and the verified digest for each arm. |
| `clock` | Mode `host` (default) or `snapshot` with `epoch` and `library_sha256`. Also in the timing summary and manual prepare output. |
| `masks`, `row_masks` | `--parity-mask` names and ordered `--parity-mask-row` selectors. |
| `limits` | `command_timeout_seconds` and `output_limit_bytes`. |
| `fixture_reset` | Requested mode (or `null`), effective `mode`, selection or refusal `reason`, `setup_bytes_hashed` and per-reset `runs`. |
| `prepare` | Prepare `commands` and per-root `runs` (`arm`, `label`, `command`, `exit`, `ms`). |
| `match`, `differing_arms` | `match` is `true` only when `observation_failures` and `differing_arms` are both empty. |
| `observation_failures` | Map of arm to failure reason; empty when every arm succeeded. |
| `arms.<arm>` | `command` (`exit`, `output`) when `--parity` ran; `http` (`status`, `body`, or `error`) in HTTP mode. |

Each normalized output is `{format: json|text, value}` after masking. A parity command that hit a bound records `exit: null`, `stopped` (naming the flag) and `bound` (`name`, `value`) instead of `output`.

A CLI run without `--parity` leaves every arm record empty (a missing observation). An HTTP-only run without `--parity` has `command: null` and arm records holding `http` alone.

Reset records name the target `label` and report `status`, `bytes_hashed`, `files_copied` and `entries_deleted`. The byte proxy counts logical file bytes hashed for selection and verification. For checksum rsync, it counts sender regular-file bytes plus matching-size receiver regular-file bytes. It excludes transfer checksums, filesystem caching and the initial restore. Cached setup hashes both initial trees once and reports that count separately. Copy and deletion counts come from rsync's itemized regular-file transfers and deleted entries. Full restores have no reset records.

### `raw.json`

`kind: orbit-perf-raw`. Contains `surface` and `samples` — one entry per sample, including warmups: `arm`, `round`, `index`, `warmup`, `ms` and `exit`.

### `paired-summary.json`

`kind: orbit-perf-paired-summary`.

| Field | Meaning |
|---|---|
| `surface`, `protocol` | Measured surface and protocol settings (`rounds`, `samples`, `warmup`, `gap_ms`, `aggregation`, plus command limits). |
| `round_order`, `revisions`, `binary_sha256` | Interleaved arm order, base/candidate revision metadata and per-arm binary digests. |
| `prepare` | Same shape as `parity.json`, covering both parity and round roots. |
| `fixture_reset` | Same shape as `parity.json`, covering both parity and round resets. |
| `snapshot` | `path`, `snapshot_epoch`, `source_workspace` and `manifest_summary`. |
| `round_p95_ms`, `median_p95_ms` | Per-round nearest-rank p95s and per-arm median p95s. |
| `control_spread_ms` | `value`, `control_range` and `control_vs_base`. |
| `candidate_minus_base_ms`, `bound_ms`, `verdict`, `reason` | Delta, configured bound, verdict and human-readable reason. |
| `network`, `host_pressure` | Network isolation (`isolated`, `method` or `reason`) and per-round `before`/`after` `loadavg` and `orbit_leaf_processes`. |
| `lane`, `host`, `machine_id` | Perf lane holder record, hostname and machine id. |

When reset initialization or a later reset is refused inside the fixture reset reporter, `paired-summary.json` records `verdict: refused`, the reason and the reset evidence. In those cases `parity.json` also includes the reset attempts up to the refusal. Earlier setup refusals before the reporter runs, including the pristine-copy disk gate on the first parity restore, do not produce these reports; see [Disk gate and cleanup](#disk-gate-and-cleanup) for output cleanup.

<a id="refusals"></a>

## Troubleshoot exit 2 refusals

Every protocol refusal prints a single error line and exits `2`.

| Exit 2 message | Cause | Fix |
|---|---|---|
| `refusing to restore into … live Orbit root …` | Target is, resolves under or contains `~/.orbit` or a registered `.orbit/`. | Restore under the run's scratch directory. |
| `cannot read … workspaces.json: …`, `… workspaces.json is not valid JSON …`, `… workspaces.json is not a registry object`, or `… workspaces.json: checkouts …` (`restore`, `prepare`, `clean`) | `~/.orbit/workspaces.json` cannot be read or parsed, or `checkouts` is not a list of objects naming `orbit_dir`. | Repair the live registry ([RB-17](./RB-17-state-and-backup.md)). Do not delete it to bypass refusal: a missing file protects no `.orbit/`. |
| `… failed digest verification, refusing to restore: …` | A snapshot file changed, disappeared or was added after snapshotting. | Take a fresh snapshot. |
| `workspace … has no initialized identity: …` (`snapshot`) | The registered checkout's `.orbit/config.yaml` is missing or names no `workspace_id`. | Run `orbit workspace init --force` on that checkout, then snapshot again. |
| `snapshot … records no workspace identity …` (`restore`) | Snapshot came from an identity-less source. | Take a fresh snapshot of an initialized workspace. |
| `task index and bundles still disagree after <n> re-copy rounds …` (`snapshot`) | A task kept changing between copies, or the source itself is drifted. | Retake when drains are quieter; if the same task persists, run `orbit doctor` on the source. |
| `<arm> prepare … for <label> exited <n> …` (`paired.py`) or `preparing the restored root with <binary> failed …` (`fixture.py`) | That binary failed to converge defaults or list tasks on the restored root. | Reproduce with `fixture.py restore`, then `fixture.py prepare --binary <it>`, and inspect stderr. |
| `… built identical binaries …` | Both release binaries have the same SHA-256 (e.g. a scripts-only change). | Do not time that pair; see [Identical binaries](#identical-binaries) for the script-test evidence route. |
| `parity mismatch between arms … (… row mask matched no row: …)` | A `--parity-mask-row` selector matched no array row in a succeeding arm. | Name a row that arm emits, or drop the selector. A miss refuses; it never passes. |
| `paired.py: error: argument --parity-mask-row: expected KEY=VALUE:FIELD …` | Value is malformed (missing `=`, missing field after last `:`, empty part or whitespace). | Pass `KEY=VALUE:FIELD` (e.g. `check=disk-space:message`); colons stay in `VALUE` and `FIELD` follows the last colon. |
| `base and candidate resolve to the same commit …` | Same commit passed twice, or `--candidate-worktree` has no non-ignored uncommitted changes and base equals `HEAD`. | Check revision selectors, or make the working-tree change first. |
| `--candidate-worktree must be the checkout root …` | `--candidate-worktree` points to a subdirectory of the checkout. | Pass the root path named in the error (`git rev-parse --show-toplevel`). |
| `parity mismatch between arms …` | An arm lacked a valid observation, hit a command bound or differed after masking. | Read `parity.json` (`observation_failures`, `differing_arms`); see [Parity mismatch details](#parity-mismatch-details). |
| `paired.py: error: argument --parity: takes an orbit command …` | `--parity` passed empty or whitespace-only. | Pass the command, or omit `--parity`. |
| `paired.py: error: argument --parity: not a valid shell-quoted orbit command …` | `--parity` has an unmatched quote or trailing backslash. | Quote the whole command in one value, e.g. `--parity 'doctor --json'`. |
| `<arm> round <r> sample <i> timed out after <n> s …` | A timed sample stalled past `--command-timeout` (a parity stall is in the `parity mismatch …` row). | Find why it hangs on the fixture, or raise `--command-timeout` for a genuinely slow surface. |
| `<arm> round <r> sample <i> wrote more than <n> bytes of stdout …` | A timed sample passed `--output-limit-bytes` (a parity overflow is in the `parity mismatch …` row). | Pick a smaller probe, or raise `--output-limit-bytes`. |
| `perf lane busy: <holder>` | Another perf run holds the lane. | Wait for it, or raise `--lane-wait`. |
| `disk gate: … at or above 80% …` | The parent filesystem is too full. | Free space per RB-11 (`ws_constellation` runbooks), then rerun. |

### Parity mismatch details

`parity mismatch between arms …` fires for any of these causes:

- Missing `--parity` in CLI mode, a parity command exiting nonzero, or an HTTP probe returning non-2xx.
- A `--parity-mask-row` selector matching no row in an arm.
- A parity command hitting `--command-timeout` or `--output-limit-bytes` (reported in the parenthetical as `<arm>: timed out after <n> s …` or `<arm>: wrote more than <n> bytes …`).
- Arm outputs differing after masking.

Inspect `parity.json` (`observation_failures` and `differing_arms`). Fix the probe or the behavior change, or mask only a timing field or the named time/host fields in [Doctor parity masks](#doctor-parity-masks).

## Copy templates for perf briefs and auto-tasks

<a id="measurement-protocol-paragraph-for-a-perf-brief"></a>

### Measurement protocol paragraph for a perf brief

Paste this into the perf brief and fill the slots:

```markdown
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
```

<a id="replacement-filing-text-for-the-perf-review-auto-task"></a>

### Replacement Filing text for the `perf-review` auto-task

The `ws_orbit` `perf-review` auto-task template's `## Filing` section should read as below. Applying it to the live definition is an operator step after this runbook lands.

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

## Related references

- [Task authoring guide: timing criteria](../../crates/orbit-core/assets/skills/orbit/references/task-authoring-contract.md)
- [Build budget](./RB-02-build-budget.md) — the admission `build-pair.sh` builds under.
- [Inventory and protect Orbit state](./RB-17-state-and-backup.md) — live registry and state recovery.
- [Soak-test dashboard memory](./RB-21-web-memory-soak.md) — a synthetic-fixture harness for memory, not timing.
