---
id: RB-46-binary-swap-handover
type: runbook
summary: Hand running agent steps, MCP servers, dashboards and drains over to a replaced `orbit` binary, and check admission with `orbit update --contract` and `--preflight`.
reader: "an operator replacing the installed `orbit` while agent steps, MCP servers, dashboards or drains are running"
question: "which running processes can wait or hand over during a binary swap, and which must I stop?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**", "crates/orbit-common/src/fs/generation/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
created_date: 2026-12-10
---

# Hand Over Running Processes During a Binary Swap

Before replacing Orbit, let short commands finish, keep eligible MCP stdio sessions connected, and stop the processes the update refuses. Start here if Orbit clients are still running or a step reports `[upgrade_pending]`.

```sh
orbit update --preflight --json
```

**On this page**

- [In-flight agent steps during a binary swap](#in-flight-agent-steps-during-a-binary-swap)
- [See when a replaced process hands over](#see-when-a-replaced-process-hands-over)
- [Check admission before installing](#check-admission-before-installing)
- [Check which update paths hand over](#check-which-update-paths-hand-over)
- [Resolve root and lock refusals](#resolve-root-and-lock-refusals)
- [Diagnose a stopped clock or worker](#diagnose-a-stopped-clock-or-worker)
- [Roll out beside executable-generation-v1 processes](#roll-out-beside-executable-generation-v1-processes)

The probe tests **admission**, Orbit's check that live processes allow the update to proceed.
If it reports a live MCP stdio server and you have the replacement, [probe with that binary](#probe-with-the-replacement-binary) before closing the client.
For other named holders, see [what to stop](#decide-which-process-must-stop).
For backups, installation and verification, follow [Upgrade Orbit Safely](./RB-20-upgrades.md).

## In-flight agent steps during a binary swap

To avoid stopping a step, let long steps finish first or install when no [drain](./RB-37-follower-drain.md) is live. A drain coordinates a batch of task runs.

A pipeline worker can yield only between steps. When `~/.orbit/bin/orbit` is replaced, the running step continues. The agent's own commands resolve the installed path and use the new binary.

A **generation switch** changes the executable compatibility record that governs access to Orbit state. A command in an Orbit-managed activity can neither start nor wait for that switch. An upgrade holds admission when the command would switch to a newer generation, a switch is pending, or an updater or takeover holds the lock. The command receives a typed refusal immediately:

```text
upgrade admission refused: [upgrade_pending] a generation switch is pending: …; …
This command runs inside an Orbit-managed activity, which never starts or waits on a
generation switch. Stop the step and report blocker kind `upgrade_pending` …
```

The step ends with `upgrade_pending` if the agent reports an upgrade blocker or step recovery identifies one. This applies to reviewers too. Blocker kinds include `upgrade_pending`, `upgrade_admission_refused` and `orbit.generation_switch_pending`.

Orbit treats this as a step-boundary interruption. It skips task-blocker handling, retry, step recovery and final recovery for that outcome.

### See what happens to the run and its changes

A **candidate** here is the run's Git work for the task. A **claimed leaf** is a run a follower executes for the owner, the host that controls the task queue. See [distributed drain claims](./RB-38-claim-recovery.md).

**Claimed leaf.** Orbit releases the claim with `failure=transient` and carries the candidate on the release. If a PR leaf already published an unchanged head, the release names it as published and creates no extra ref. Orbit attempts to push an unpublished tip or a tip past that head to `refs/orbit/candidates/<task-id>/<run-id>` first.

An ordinary `upgrade_pending` release carries neither `provider_limit` nor `owner_busy`. It counts toward the owner's claim-release budget of two budgeted releases within 24 hours. It also counts toward the task's upgrade readmission budget, which covers owner runs too and has no time window.

| What the claim spends | Claim and task outcome |
| --- | --- |
| Both budgets have room | Claim `revoked`, `last_event` `upgrade_pending_requeued`. Task returns to the owner's `backlog`. |
| Third budgeted claim release within 24 hours | Claim `failed`, task `blocked`, `last_event` `claim_release_budget_exhausted`. |
| Third upgrade refusal of the readmission episode | Claim `failed`, task `blocked`, `last_event` `upgrade_readmission_exhausted`. If both budgets run out, `release.budget_exhausted: true` also records the claim cutoff. |

When both budgets have room, the next claim resumes a committed candidate if [placement allows it](#find-the-host-that-can-resume-the-candidate). The leaf's crew, its executor configuration, sits out the rest of the drain window as it does after any transient release. A claim-budget-only block keeps the task out of the queue until an operator returns it to `backlog`. Both outcomes keep committed candidates in `claim_candidate_kept`.

To identify a claim-budget-only block on the owner:

1. Show the task. Replace `<task-id>` with the blocked task's ID. Agents can use `orbit.task.show`.

   ```sh
   orbit task show <task-id>
   ```

   Look for `blocked` and the history event `claim_release_budget_exhausted`. Its note starts `release budget exhausted (2 in 24h): …`.

   The system comment starts `Blocked: follower drains released this claim … times within 24h for failures that were not the candidate's, and it failed again.` It lists each counted release's timestamp, failure class and reason.

2. Check the settlement, the owner's record of how the claim ended.

   ```sh
   orbit run settlements --json
   ```

   Look for `phase` `failed` and `last_event` `claim_release_budget_exhausted`. The stored claim inspection also shows `release.budget_exhausted: true`.

**Owner `task_pr_pipeline` run.** The failure handoff commits what the agent left and attempts to push `refs/orbit/candidates/<task-id>/<run-id>` to `origin`. It opens no PR. The run ends `held` with `upgrade_pending`, and its `task_gate_pipeline` and `task_auto_pipeline` parent success guards pass.

Owner runs spend only the readmission budget. Within that budget, finalization returns the task to `backlog` with `upgrade_pending_requeued`. The next run resumes the candidate after the upgrade settles.

### Check whether Orbit can start the task again

The **upgrade readmission episode** starts at the task's last move to `review` or `done`, or at an operator reset. The owner counts qualifying refusals by run or claim, so a replayed finalization or duplicate settlement counts once. Different refusal kinds, hosts and builds all count together. Requeues, passing probes and time leave the episode open.

| What the owner sees | What it does |
| --- | --- |
| First or second refusal | Returns the task to `backlog` under `upgrade_pending_requeued`, subject to other holds. The note reads `automatic attempt <n> of 3`. |
| Upgrade still pending, live processes incompatible, or compatibility unknown | Defers admission. A follower pulling work cannot get the task. |
| Third refusal | Blocks the task with its candidate kept under `upgrade_readmission_exhausted`. A fourth worker cannot start. The history note names the attempts, candidate, blocker, last progress and next action. |

An unreadable waiting-upgrade record or an installed binary that cannot report its compatibility leaves compatibility unknown. Check for `reason: "upgrade_pending"` in:

```sh
orbit run readiness --json
```

For the third refusal, `orbit attention` reports the task once as a `blocked` item. If that claimed release also hits the 2-in-24h cutoff, the readmission event owns the block and the release records `budget_exhausted: true`. Those releases stay out of the next claim-release window after the reset. A stricter hold on another release, such as a blocking failure class, an operator requirement or a placement conflict, still applies.

### Requeue a task blocked by upgrade readmission

1. Confirm the upgrade has settled.

   ```sh
   orbit doctor
   ```

2. As the operator, requeue the task. Replace `<task-id>` with its ID and `<why>` with the reason for restarting it. Use this requeue to reset the episode. Other ways out of `blocked` leave the budget spent, and the next refusal blocks the task again.

   ```sh
   orbit task requeue <task-id> --reason '<why>'
   ```

3. Look for `upgrade_readmission_reset` in task history. It names you, the earlier attempts and your reason. This starts a new episode.

The requeue checks compatibility again. A pending upgrade, incompatible live processes or inability to verify compatibility makes it refuse without writing anything. A resident cycle, an unattended operator routine, cannot requeue a task blocked this way.

For a claim-release-budget-only cutoff, an operator returns the task to `backlog`. That action records no `upgrade_readmission_reset` and leaves any exhausted readmission episode spent.

### Find the host that can resume the candidate

A push refusal still leaves the run held. It keeps the candidate only on the host that held it. Check the record for the kind of run:

| Run | Where to look |
| --- | --- |
| Owner `task_pr_pipeline` | The task's `candidate_held` event and `## Orbit upgrade` comment. Only this run writes them. |
| Claimed leaf | The owner's `claim_candidate_kept` event, written when the release settles. |

For a claimed leaf, use the `claim_candidate_kept` note to identify the outcome:

| Note | What Orbit kept |
| --- | --- |
| `durable at <ref>` | A Git ref pushed to `origin`. |
| A pull request, with neither `durable at` nor `only on` | The leaf's published head, reused without another ref. |
| `only on <machine> (pushing it failed: <diagnostic>)` | A commit on the holding host. |

A durable candidate resumes on any host after the upgrade settles. The owner run's `candidate_held` event carries the `durable_ref`. For a claimed leaf, read the ref after `durable at`.

A host-local candidate resumes only on the holding host, while its repository still has the commit. A run or claim on another host starts the task afresh. The owner run's note reads `host-local: <diagnostic>`, and its `machine_id` identifies the holding host when available. The claimed leaf's note reads `only on <machine>`.

Placement relies on the recorded durable ref. A manual push of a host-local commit to `origin` leaves it resumable only on the holding host.

### Find edits from a claimed PR leaf stopped before commit

The pipeline commits before it prepares or synchronizes the branch. Check the leaf run's `claim_candidate_carry` failure-hook output if it stopped before that commit.

| Worktree outcome | Hook output |
| --- | --- |
| Preservable uncommitted edits | `carry: durable`, or `carry: failed` on push refusal, with `partial: true` and the partial commit's head. |
| Protected or non-regular path, or unmerged changes | `carry: failed` with a `reason` and no branch or head. |
| No edits | `carry: none` with `the leaf left no uncommitted candidate` and no branch or head. |

For preservable edits, the hook makes one commit titled `Partial implementation candidate [<task-id>]` with an `Orbit-Partial-Candidate-Run` trailer. It leaves the branch, index and files in place. The owner keeps its head in `claim_candidate_kept`. The note records `durable at` or `only on`, followed by `stopped at <step>`.

For refused edits, the hook stops before it writes anything. Check its `reason` in this order:

| Check | Refusal |
| --- | --- |
| Unmerged edits | `task worktree '<path>' has unresolved merge conflicts`, before any path check. |
| Untracked protected path | `task delivery refused protected untracked paths: [...]` while listing candidate paths. Any file type marked `??` in `git status` can trigger it. Staging that path takes it out of this listing, where the next check still applies. |
| Other protected or non-regular paths | `partial candidate refused protected or non-regular paths: [...]` for remaining protected or irregular paths, including staged or modified paths. |

The release failure passes the refusal reason to the owner. Refused and empty snapshots have no prepared or synchronized head and write no `claim_candidate_kept`. Read `carry` and `reason` for those cases.

A kept entry from a pre-commit stop always names a `Partial implementation candidate` head. Other kept heads come from leaves that reached the commit step. A claimed-local leaf (`task_claimed_local_pipeline`) runs no pre-commit hook and keeps a candidate only from its own commit.

### Tell upgrade contention from ordinary startup contention

The **authority** is the root whose locks coordinate access to shared Orbit state. Its compatibility record lists the identities already admitted. Startups that fit this record hold admission shared and can run concurrently.

A join that reseeds or widens the compatibility record, takes over or waits for a switch takes admission exclusively, as does `orbit update`. The waiter publishes a locked record in `.generation-admission-waiters/`. New shared admissions yield until the existing ones drain, so an envelope-widening startup can progress under traffic.

A successful or timed-out waiter withdraws its record, and a crash releases its lock. Read permission is enough to detect a live waiter. A participant that cannot publish a record relies on the admission lock alone.

| Message | What happened |
| --- | --- |
| `an upgrade is pending (a generation switch is pending: ...)` | A switch is pending. An unrelated join is refused within about a second. |
| `an upgrade is in progress` | An update or takeover holds the generation exclusively. A new join is refused within about a second. |
| `admission stayed contended by other starting Orbit processes ..., with no upgrade pending` | Other startups held admission for `ORBIT_UPGRADE_QUIESCE_SECS`. Retry the command. |

<a id="handing-a-long-lived-process-over-to-a-replaced-executable"></a>

## See when a replaced process hands over

`orbit mcp serve`, the dashboard and drain coordinators detect when an installer renames a new binary over the one they started from. This is how `install.sh`, Homebrew and `orbit update` install. At an idle boundary they ask the installed binary for its `update --contract`.

If the replacement speaks `compatibility-generation-v2` and offers the required resume capability, the process replaces its running image in place. The dashboard needs only the v2 contract. The new image joins the authority like any other startup. An incompatible replacement follows the normal quiesce wait, when processes stop at safe points so the newer build can migrate state.

| Process | When it hands over | What survives |
| --- | --- | --- |
| `orbit mcp serve` | When no request is in flight. | The PID, stdio pipes and MCP session. `mcp-stdio-v1` carries initialization parameters and unread input so the client can keep using the session. |
| Dashboard | After draining requests. | The same address. The browser can stay open. |
| Drain coordinator | Between admission passes. | `drain-adopt-v1` adopts the same run ID, owner PID and window from checkpoints. Running leaves finish on the images they started with. |

A completed probe that refuses the candidate, for an older contract or missing capability, is logged once. The old image continues until exit or another change to the installation. When a probe times out, the process tries again at the next idle boundary. The first exec of an executable may take longer while the OS assesses it.

The `mcp listen` TCP listener and one-shot commands stay on their starting image until they finish.

### Check why an MCP session has not moved

Lifecycle checks run even while the stdio server waits for the client's first initialize request. An idle, uninitialized session can refresh during an already-current update. The client can initialize normally when ready.

An accepted request that arrives as the server stops reading gets an answer before handover. Malformed or dropped transport messages whose errors omit the request ID never count as in flight.

A buffered partial line over 32 KiB defers handover. The old image keeps reading and serving the client, then tries again at an idle boundary.

<a id="--contract-and---preflight"></a>

## Check admission before installing

Use the contract to see what a binary supports and preflight to see what the live processes allow.

### Read the binary's contract

```sh
orbit update --contract --json
```

This reports protocol support without opening state. The `compatibility` object describes the binary's state versions and the earliest versions that can still read or write them. See [version ledgers](./RB-48-version-ledgers-and-migrations.md). Example:

```json
{
  "schema_version": 1,
  "contract": "executable-generation-v1",
  "contracts": ["executable-generation-v1", "compatibility-generation-v2"],
  "admission_contract": "compatibility-generation-v2",
  "compatibility": {
    "store_schema": {"version": 111, "writer_floor": 111, "reader_floor": 108},
    "task_registry": {"version": 3, "writer_floor": 0, "reader_floor": 0},
    "workspace_layout": {"version": 12, "writer_floor": 12, "reader_floor": 12},
    "features": {"automation": 5, "local_pull": 1, "review": 4},
    "feature_floors": {
      "automation": {"version": 4, "name": "release_stale_source_failures"},
      "local_pull": {"version": 1, "name": "pending_requests_and_unique_leaves"},
      "review": {"version": 4, "name": "reconciliation_landed_delivery_binding"}
    }
  },
  "resume": ["mcp-stdio-v1", "drain-adopt-v1"]
}
```

Every v2 binary still reports `contract: executable-generation-v1` for older updaters. `admission_contract` is the protocol the binary uses for admission. The supported updater requires the candidate's contract before installation and refuses missing or incompatible protocols, including a downgrade to an unprotected build.

### Read the preflight result

```sh
orbit update --preflight --json
```

Preflight is an observation for wrappers. It reserves nothing, opens no runtime, migrates no store, downloads nothing and changes no binary or managed resource. It takes the same OS locks, in the same authority order, as the update:

| Order | Authority | How it is selected |
| --- | --- | --- |
| 1 | The invocation's root, shown as `global_root` | `--root`, then `ORBIT_ROOT`, then the host-global root, normally `~/.orbit/`. Managed children retain their supplied registry root for global state. |
| 2 | The host-global root, when distinct | Clients started without an override, including persistent `orbit mcp serve` processes, join this root. |
| 3 | The initialized workspace whose state the update would bring up to date, when distinct | An initialized `--root` or `ORBIT_ROOT` selects it. Otherwise preflight includes an initialized workspace discovered from the working directory, when one exists. |

For a regular `orbit update`, a root override leaves the executable target at the running executable, normally `~/.orbit/bin/orbit` for a managed install. The local-candidate command uses its explicit installation target.

Preflight also checks an override as an authority before it becomes a workspace. `--preflight` works on that path before `orbit workspace init`. `orbit update` without `--preflight` refuses an uninitialized explicit root before it brings workspace state up to date. Different spellings of the same directory count once.

Exit 0 lists distinct roots in `admission_roots`. Example, with the binary's `compatibility` object abbreviated:

```json
{
  "schema_version": 1,
  "admitted": true,
  "reservation": false,
  "contract": "executable-generation-v1",
  "admission_contract": "compatibility-generation-v2",
  "compatibility": {},
  "quiesce_timeout_secs": 120,
  "global_root": "/srv/project",
  "admission_roots": ["/srv/project", "/home/operator/.orbit"],
  "candidate": null,
  "handover": []
}
```

**Stop before installation** if preflight exits 1 with `upgrade admission refused`. The refusal names the authority. With `--json`, the CLI writes its normal JSON error envelope to stderr. Leave the installation and stores alone until you have cleared the refusal.

### Decide which process must stop

The probe and `orbit update` take exclusive admission on each authority. No other Orbit process can join that authority while they hold admission.

| Holder | Admission decision |
| --- | --- |
| One-shot command or clock tick | Polls for it to finish, up to `ORBIT_UPGRADE_QUIESCE_SECS` (default 120 seconds, maximum one day). After that the refusal says `still running after waiting <N>s for them to finish`. |
| Long-lived `mcp serve`, `mcp listen`, dashboard, drain or pipeline worker | Refuses immediately unless the holder qualifies for handover or in-place refresh. |
| Unregistered holder, such as a v1 build or a sandboxed child unable to write to the root | Refuses after a short lock check. Admission cannot name its role or ask it to hand over. |

While admission waits for short-lived commands, another Orbit process queues behind it. Once the update holds the generation exclusively, the new process can be refused with `an upgrade is in progress`.

A registered process that is exiting renames its locked entry to `<record>.releasing` until it releases `.generation.lock`. Admission waits for it instead of treating it as an unregistered holder.

A refusal gives the PID, role, start time and remedy for each listed holder:

| Role on the refusal | What to do |
| --- | --- |
| One-shot command | Let it finish. |
| Clock tick | Let it finish or run `orbit clock disable`. |
| MCP stdio server that cannot hand over or refresh | Close its MCP client. |
| `mcp listen` or dashboard | Stop it and restart it after the update. |
| Drain or pipeline worker | Let the run finish or cancel it. |

Example refusal for a handover-capable server when there is no replacement candidate:

```text
upgrade admission refused: Orbit clients or commands are still running: pid 3772 (mcp serve,
started 2026-10-07T06:14:52Z) — it hands over (mcp-stdio-v1) only to a candidate renamed over
the executable, which `orbit update` (a newer release) and `orbit update --local-candidate`
admit and then install; nothing is renamed here, so close its MCP client to proceed without
one; and any processes that did not register (…); leave the installation and stores
unchanged. …
```

A bare `orbit update --preflight` without `--candidate` does not request a refresh or rename an executable. An update whose target is already installed can refresh a holder that runs the installed digest and compatibility identity and registers the resume contract. It lists those holders in `same_generation` and refuses other long-lived holders.

### Probe with the replacement binary

Replace `<path>` with the executable the installer will rename over the installed binary.

```sh
orbit update --preflight --candidate <path>
```

Preflight asks the candidate for its `update --contract` and refuses it if it cannot report `compatibility-generation-v2`. An `orbit mcp serve` with pollable stdin registers `mcp-stdio-v1`. If the candidate reports that capability, admission lists the server in `handover`, ready to replace its running image when the candidate is installed. Example excerpt:

```json
{
  "schema_version": 1,
  "admitted": true,
  "reservation": false,
  "candidate": "/srv/build/orbit",
  "handover": [
    {"pid": 3772, "role": "mcp_serve", "started_at": "2026-10-07T06:14:52Z", "resume": "mcp-stdio-v1"}
  ]
}
```

Without `--candidate`, `handover` is empty and such a server blocks the probe. A server on a regular file or `/dev/null`, a `--mode remote` proxy, or a build that predates registration cannot take this handover path. The probe also refuses live `mcp listen`, dashboard and drain holders.

This probe reserves nothing and installs nothing.

<a id="which-update-paths-hand-over"></a>

## Check which update paths hand over

| Path | Live handover-capable `mcp serve` |
| --- | --- |
| `orbit update`, `orbit update --version <v>` installing a different release | Admitted, then handed over. |
| `orbit update --local-candidate … --install-target …` installing different bytes | Admitted, then handed over. |
| Either command re-run with its target already installed | In-place handover if the holder runs the installed digest and identity and has a resume capability. Listed in `same_generation`. Otherwise refused. |
| `orbit update --preflight` | Refused. This probe renames nothing. |
| `orbit update --preflight --candidate <path>` | Named in `handover`. This probe only observes. |
| Raw copy or rename by another installer that replaces the running image | Hands over without updater admission, backup, pinning or bringing state up to date. |

Both installing paths stage and verify the candidate before taking admission with its `update --contract` resume capabilities. They report the admitted processes in `handover` in JSON or on a `handover:` line in text.

After renaming the candidate over the executable, the update keeps admission exclusive while those processes finish requests and re-exec into it. Once each releases the old generation, the update pins the candidate's generation with the reported identity. Pinning records the generation for later joins.

During this handover wait, new Orbit processes queue. Once admission opens, the resumed processes join the pinned generation with the same session, PID and stdio pipes. Compatible builds can join after the updater releases admission.

### Recover an update that timed out after replacing the binary

The handover wait is bounded by `ORBIT_UPGRADE_QUIESCE_SECS`. A session hands over after it answers its in-flight requests. A request waiting for a new Orbit command to join cannot finish during the wait.

If a server outlasts the bound, the update exits `4` with `outcome: needs_recovery` and `did not hand over to it within <N>s`. This means the executable is already replaced and the update stopped before pinning the candidate or bringing workspace state up to date.

1. Close the named MCP clients.
2. Re-run the same update to finish bringing state up to date. See [Resolve an Upgrade Refusal or an Interrupted Update](./RB-45-upgrade-refusal-and-recovery.md).

`--check` checks release availability only. Use preflight for admission.

## Resolve root and lock refusals

Each authority's `.generation.lock` must be writable. `orbit update` checks before replacing anything. A read-only mount for `~/.orbit` or a generation record owned by another user makes `orbit update --root <scratch>` refuse up front with `the record cannot be written from here`. The binary stays in place.

An isolated `HOME=` relocates `~/.orbit` and the host-global authority with it. The in-process MCP roundtrip fixtures use that isolation.

A root override isolates state. For example, an unpinned read-only `~/.orbit` in an agent-executor or Cowork sandbox cannot block `orbit --root <scratch> init`, which joins only its resolved root. `orbit update` and `--preflight` also check the host-global root. Without a resolvable home, `orbit update` refuses because it cannot observe that authority.

A process with read-only access to the admission files can join a compatible generation. A read-only command can join even if it cannot record itself in the compatibility record. A takeover that needs a write refuses with `the record cannot be written from here` and leaves the record intact.

On macOS, a managed child with `ORBIT_REGISTRY_ROOT` joins the parent's host authority and keeps its global stores there, even if `ORBIT_ROOT` points to shared workspace data. Workspace selection, operator and agent capability, remote caller and managed-run checks still apply after admission.

### Identify the binary Orbit is admitting

On Linux, Orbit hashes `/proc/self/exe`, including when the running inode has been deleted. On macOS, the native Mach-O image UUID must match the loaded image before Orbit hashes the open descriptor.

Hashing the whole binary dominates short commands. Orbit caches the digest in `.generation-image-digest.json`, a disposable file that is safe to delete. Its key contains device, inode, size, mtime and ctime. A rewrite or replacement changes the key and triggers a rehash.

Orbit never caches an image modified in the last two seconds, so a rewrite in the same timestamp tick cannot reuse a stale entry. A read-only participant reads the cache without writing it and leaves the root byte-identical. A writer that creates the root records its digest after admission, so commands after the first `workspace init` can reuse it.

### Keep admission locks in place

**Never unlink** `.generation.lock`, `.generation-admission.lock`, `.generation-compat.json`, `.generation-pending.json`, `.generation-participants/` or live records under `.generation-admission-waiters/` to force admission. Keep them in the authority root and exclude them from lock-file garbage collection.

OS locks release on exit, crash or exec. An MCP stdio server explicitly releases its generation guard before handover. Its registration remains visible as releasing until the generation lock is free, regardless of descriptor close order. The next admission collects unlocked participant records left behind by an exited process.

## Diagnose a stopped clock or worker

### Check whether the clock can run

A writing `orbit clock tick` waits for the next scheduled attempt when a pinned v1 generation or a pending switch holds it back. Once admitted again, it logs one dated hold summary.

An outright refusal stops scheduled routines and worktree garbage collection on that host until the incompatible processes exit or yield. This happens when a breaking migration's quiesce wait expires or when the tick uses an older incompatible binary.

In table (plain) mode, each refused tick writes `clock tick refused by upgrade admission (N tick(s) in a row since …)` and its reason to stderr. In `json` and `ndjson` modes that plain-text banner is suppressed, so stderr contains only the single JSON error object; the refusal is still logged and recorded, and the `clock-unit` row in `orbit doctor` reports the run of refused ticks and the latest reason until a tick runs again.

### Check how a claimed worker's exit was recorded

For a claimed worker that exited without recorded cancellation, check which path finalized it. The supervisor observes the worker exit. Stale-owner reconciliation checks for a worker that died before its run was settled.

| Evidence at finalization | Run state | Counts as failure? |
| --- | --- | --- |
| Supervisor finalizes a running worker's non-signal crash | `failed`, without `worker_terminated` | Yes |
| Stale-owner reconciliation finalizes the dead worker first without a host-manager signal | `interrupted` with `worker_terminated` | Yes |
| A terminating signal from `systemd`, such as a restart or shutdown, is available at finalization | `held` with `operator_stopped` | Outside the failure query |

If reconciliation finalized first, a later supervisor record of the `systemd` sender leaves the interruption in place. Unknown senders, signals from other commands and memory or task-limit breaches still count as failures. See [Diagnose and cancel stuck or orphaned runs](./RB-25-orphaned-and-stuck-runs.md).

### Read worker provenance

The worker writes bounded, redacted lifecycle receipts to its `.worker.log`. These record entry time, process and parent start identities, entry scope, and whether the application returned or unwound, including returned errors. The supervisor writes the reaped process status there before it attempts the exit audit.

Reconciliation reads bounded head and tail windows of the log. It appends matching receipts and any captured signal-sender evidence under `worker provenance:`. This evidence remains available if the submitting process exited or the audit write failed. It leaves settlement, failure accounting and the finish-time rule unchanged.

An application return records only that the application returned. An abrupt kill or host loss without a reap or caught signal leaves the exit status unknown. The entry receipt can still identify the worker and parent.

<a id="rollout-beside-executable-generation-v1-processes"></a>

## Roll out beside executable-generation-v1 processes

V1 builds admit by executable digest alone and never write `.generation-compat.json`. V1 and v2 share `.generation.lock`.

| Situation | Admission result |
| --- | --- |
| A v1 holder meets a v2 writer with a different digest | Refuses immediately with `another executable generation is still running (this command writes; …)`. V1 holders never yield. |
| A v1 holder meets a v2 read-only command | Admits it when its store schema matches the store, as in v1. |
| V2 takes an idle authority | Records the digest for v1 readers of the lock and its compatibility identity. A v1 process with a different digest is refused by the digest check. |
| V1 takes an idle authority | Rewrites the digest, invalidating the v2 compatibility record. V2 newcomers follow v1 rules until the authority is idle again. |

`orbit update` expects `contract: executable-generation-v1` from the candidate. It records `compatibility` only if the candidate also reports `admission_contract: compatibility-generation-v2`.

### Make the first protected upgrade

Processes older than generation admission do not participate. Restarting a desktop window alone gives no evidence that its backend exited.

1. Quiesce every old backend, including unmanaged or pinned executables, before installing.
2. Install using the [upgrade procedure](./RB-20-upgrades.md).
3. Reconnect to the same configured authority.

Apply the normal schema and layout compatibility checks to any downgrade. See [Run an Older Binary Against a Newer Workspace](./RB-49-older-binary-newer-workspace.md).
