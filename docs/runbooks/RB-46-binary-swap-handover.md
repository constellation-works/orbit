---
id: RB-46-binary-swap-handover
type: runbook
summary: Hand running agent steps, MCP servers, dashboards and drains over to a replaced `orbit` binary, and check admission with `orbit update --contract` and `--preflight`.
reader: "an operator replacing the installed `orbit` while agent steps, MCP servers, dashboards or drains are running"
question: "which running processes does a binary swap wait for, hand over or refuse, and what do I stop first?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**", "crates/orbit-common/src/fs/generation/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Hand Over Running Processes During a Binary Swap

This part covers what happens to running agent steps and long-lived Orbit processes when the installed `orbit` is replaced, and how to probe admission before an update. It is part of [Upgrade Orbit Safely](./RB-20-upgrades.md); the ordinary procedure, with the backup and verification steps, stays there.

## In-flight agent steps during a binary swap

A pipeline worker yields only at a step boundary, so an agent step that is running
when `~/.orbit/bin/orbit` is replaced keeps going. The agent's own `orbit` commands
resolve to the installed path and so to the **new** binary. A command inside an
Orbit-managed activity never records a pending switch or waits behind one, because
the worker it runs under can yield only when the step ends. Whenever an upgrade
holds admission (a newer generation it would switch to, a pending switch, an update
or takeover), the command is refused at once with a typed refusal:

```text
upgrade admission refused: [upgrade_pending] a generation switch is pending: …; …
This command runs inside an Orbit-managed activity, which never starts or waits on a
generation switch. Stop the step and report blocker kind `upgrade_pending` …
```

The step then ends on `upgrade_pending`, not as a task blocker. That happens when the
agent reports a blocker whose kind names an upgrade refusal (`upgrade_pending`,
`upgrade_admission_refused`, `orbit.generation_switch_pending` and the like; any agent
step, reviewers included), or when step recovery declares one. It is not retried, and
neither step recovery nor final recovery runs. The run settles like a step-boundary
interrupt:

- **Claimed leaf:** the claim is released as `failure=transient` with the candidate
  on the release. A claimed PR leaf that already published its head reuses it: an
  unchanged published head needs no extra ref and the release names it as
  published. A tip past that head, or an unpublished tip, is pushed to a durable
  ref first (`refs/orbit/candidates/<task-id>/<run-id>`). An ordinary
  `upgrade_pending` refusal carries neither `provider_limit` nor `owner_busy`, so
  the owner counts the claim against its separate **claim-release budget** (2
  budgeted claimed releases within 24 hours). Owner runs do not spend this
  budget. The same refusal also counts in the shared upgrade-readmission episode
  below, which has no time window and also includes owner runs:
  - *Within both limits* (fewer than 2 prior budgeted releases in 24 hours and
    this is not the episode's third refusal): the claim
    ends in phase `revoked` (`last_event` `upgrade_pending_requeued`), the task
    returns to the owner's `backlog`, any committed candidate is kept
    (`claim_candidate_kept`), and its next claim resumes the candidate under the
    placement rule below. As with any transient release, the leaf's crew sits
    out the rest of that drain's window.
  - *Claim-release budget exhausted without readmission exhaustion* (the 3rd
    budgeted release within 24 hours): the owner does **not** return the task to
    `backlog`; instead it fails the claim and moves the task to `blocked`, so no
    next claim can start until an operator returns it to `backlog` (any committed
    candidate is still kept in `claim_candidate_kept`). Identify this blocked state
    on the owner (`orbit task show <task-id>` or `orbit.task.show`, and
    `orbit run settlements --json`):
    - task `status` `blocked` with a `claim_release_budget_exhausted` history
      event whose `note` starts `release budget exhausted (2 in 24h): …`;
    - a system comment starting `Blocked: follower drains released this claim …
      times within 24h for failures that were not the candidate's, and it failed
      again.` listing every counted release's timestamp, failure class and reason;
      and
    - on the settlement/claim record, `phase` `failed` and `last_event`
      `claim_release_budget_exhausted` (`release.budget_exhausted: true` in the
      stored claim inspection). If this same release is also the episode's
      third refusal, the readmission breaker takes precedence: task history and
      claim `last_event` use `upgrade_readmission_exhausted`, while
      `release.budget_exhausted: true` records the claim-budget cutoff.
- **Owner `task_pr_pipeline` run:** the failure handoff commits what the agent left and
  pushes it to its durable ref, `refs/orbit/candidates/<task-id>/<run-id>`, on `origin`.
  It opens no PR. The run ends `held` (`upgrade_pending`), not `failed`, and its
  `task_gate_pipeline` and `task_auto_pipeline` parents pass their success guards. An owner
  run spends no claim release budget: run finalization returns the task to the backlog
  (`upgrade_pending_requeued`), and the next run resumes the candidate once the upgrade
  settles, within the readmission budget below.

**Upgrade readmission budget.** The owner bounds automatic readmission after upgrade
refusals per task, whichever host ran the attempt. Owner runs and claimed releases
both count, keyed by run or claim, so a replayed finalization or duplicate settlement
counts once. An episode starts at the task's last move to `review` or `done` or at an
operator reset. A requeue, a passing probe, waiting or time does not end it, and
alternating refusal kinds, hosts or builds all count toward the same limit.

- The first two refusals in an episode return the task to the backlog
  (`upgrade_pending_requeued`, whose note reads `automatic attempt <n> of 3`).
- While an upgrade is still waiting to switch the store generation, live Orbit
  processes still refuse the upgraded binary, or that compatibility cannot be
  observed (a waiting upgrade's record that is unreadable, an installed `orbit` that
  does not report its compatibility), admission defers the task: `orbit run readiness --json` reports
  `reason: "upgrade_pending"`, and a follower's pull is not given it.
- The third refusal blocks the task with its candidate kept
  (`upgrade_readmission_exhausted`), so no fourth worker starts. Its note names the
  attempts, the candidate, the blocker, the last progress and the next action, and
  `orbit attention` reports it once as a `blocked` item. When that same claimed
  release also spends the 2-in-24h release budget, the task is still blocked once
  under that event and the release records the budget cutoff
  (`budget_exhausted: true`). Those releases do not fill the next claim-release
  window after the operator reset. A stricter hold on another release — a failure
  class that blocks or needs an operator, or a placement conflict — still applies.

To continue, confirm the upgrade has settled (`orbit doctor`), then run
`orbit task requeue <task-id> --reason '<why>'`. The requeue rechecks the same
compatibility. While an upgrade is pending, live processes still refuse the upgraded
binary, or that cannot be observed, it is refused and nothing is written. Otherwise it
records an `upgrade_readmission_reset` history entry naming you, the earlier
attempts and your reason, and starts a new episode. A resident cycle cannot requeue
such a task. Any other way out of `blocked` leaves the episode spent, so the next
refusal blocks the task again at once. A claimed release can also exhaust the
separate 2-in-24h claim-release budget above. An operator returns that task to
`backlog` after its cutoff; this does not write `upgrade_readmission_reset` or
reset an exhausted readmission episode.

**Which host resumes a refused candidate.** The push can be refused. The hold still
succeeds, and the candidate then exists only on the host that held it. The history
entry that records it depends on who held the candidate:

- **Owner run:** the task's `candidate_held` entry, plus the `## Orbit upgrade`
  comment. Only an owner `task_pr_pipeline` run writes them.
- **Claimed leaf:** the owner's task history carries a `claim_candidate_kept` entry,
  written when the claim's release settles, and no `candidate_held` entry or
  `## Orbit upgrade` comment. Its note tells the cases apart:
  `durable at <ref>` (pushed); neither `durable at` nor `only on` (the leaf's own
  published head, reused without a new ref; it names the pull request); or
  `only on <machine> (pushing it failed: <diagnostic>)` (carry rejected, kept on
  that host).

  A claimed PR leaf that the upgrade stopped before its normal commit step (the
  pipeline commits before it prepares or synchronizes the branch) gives one of three
  outcomes. The `claim_candidate_carry` failure-hook output on the leaf run tells them
  apart; the owner's task history does not, because only the first writes an entry:
  - *Preservable edits* (uncommitted changes in the leaf's worktree): the failure hook
    commits them as one partial commit titled `Partial implementation candidate
    [<task-id>]`, with an `Orbit-Partial-Candidate-Run` trailer, and reports `carry:
    durable` (or `failed` when pushing it was rejected) with `partial: true`. The commit
    moves no branch, index or file. The entry names that commit's head. Its note reads
    `durable at` or `only on` as above (the placement), then `stopped at <step>`.
  - *Refused edits* (a protected or non-regular path, or unmerged changes): the hook
    stops before writing anything, so the edits are not preserved. It reports `carry:
    failed` with a `reason` and no branch or head. Three refusals apply, and the
    `reason` names which one stopped it. Unmerged edits give `task worktree '<path>' has
    unresolved merge conflicts` and that check runs before the path checks. An untracked
    protected path (`??` in `git status`) is refused first, whatever its file type, while
    the candidate paths are listed: the reason contains `task delivery refused protected
    untracked paths: [...]`. Staging that path removes it from that listing, so the next
    refusal applies instead. Other protected or non-regular paths (staged or modified, or
    irregular) give `partial candidate refused protected or non-regular paths: [...]`.
    All three refusals report no branch or head and write no `claim_candidate_kept`
    entry. The reason also reaches the owner in the claim's release failure.
  - *No edits*: the hook makes no commit and reports `carry: none` with the reason
    `the leaf left no uncommitted candidate`, and no branch or head.

  Refused and empty snapshots leave the owner no head to keep. The hook names neither
  branch nor SHA, and no synchronized or prepared head exists yet, so the release
  writes no `claim_candidate_kept` entry for either. Their absence is not a missing
  record: read the carry `carry`/`reason` instead. A kept entry from a pre-commit stop
  therefore always names a `Partial implementation candidate` head. A head that is
  not one belongs to a leaf that stopped after its commit step, which is outside this
  case. A claimed-local leaf (`task_claimed_local_pipeline`) runs no pre-commit hook and
  keeps a candidate only from its own commit, so an upgrade that stops it before that
  commit records no entry.

Placement:

- A durable candidate resumes on any host once the upgrade settles. An owner hold's
  `candidate_held` entry carries its `durable_ref`; a claimed leaf's note names it
  after `durable at`.
- A host-local candidate resumes only on the holding host, and only while that
  host's repository still has the commit. A run or claim on any other host starts
  the task afresh. An owner hold's note reads `host-local: <diagnostic>`, and its
  `machine_id` names the holding machine when the host has an identity. A claimed
  leaf's note reads `only on <machine>`. Pushing the commit to `origin` by hand does
  not make it resumable elsewhere, because placement reads the recorded durable ref.

An owner `task_pr_pipeline` run ends `held` (`upgrade_pending`) and spends no
claim-release budget: its first two qualifying upgrade refusals return the task to
`backlog` under `upgrade_pending_requeued`, and its third blocks it under
`upgrade_readmission_exhausted`. A claimed refusal follows those same
readmission events and may also spend the separate 2-in-24h claim-release
budget. A claim-release-budget-only block uses `claim_release_budget_exhausted`;
when both limits are exhausted on the same release, the readmission event owns
the task hold and the claim records the budget cutoff. To avoid stopping a step
at all, let long steps finish before installing, or install while no drain is
live.

Ordinary startups whose identities the recorded envelope already admits join under
**shared** admission, so any number of
concurrent commands, workers and clients start side by side. Only a join that must
change the authority (reseed it, widen the envelope, take over, or wait for a switch)
and `orbit update` take admission exclusively. An exclusive waiter publishes a locked
record under `.generation-admission-waiters/` before waiting. New shared admissions
yield while that waiter is live, so existing admissions drain and an envelope-widening
startup progresses even while more compatible startups arrive. Dropping the waiter
(success or timeout) withdraws its record; a crash releases its lock, so an abandoned
record cannot block admission. Observing waiters requires only read permission; a
participant unable to publish a record retains lock-only admission.
A process that finds admission held by
an upgrade is refused within about a second rather than queued: `an upgrade is pending
(a generation switch is pending: ...)` for a switch, or `an upgrade is in progress` for
an update or takeover. One held only by other startups waits up to
`ORBIT_UPGRADE_QUIESCE_SECS`, then is refused with `admission stayed contended by other
starting Orbit processes ..., with no upgrade pending`, which is safe to retry.

## Handing a long-lived process over to a replaced executable

`orbit mcp serve`, the dashboard, and drain coordinators notice when the installed
executable they were started from is replaced (write beside it, rename over it — the
way `install.sh`, Homebrew and `orbit update` install). At an idle boundary they ask
the installed binary for its `update --contract` and, when it speaks
`compatibility-generation-v2` and the resume capability they need, re-exec it in place:

- `orbit mcp serve` hands over once no request is in flight. The pid, stdio pipes and
  MCP session survive — the client does not re-initialize — because the new image
  receives the initialize parameters and any unread input (`mcp-stdio-v1`).
  Lifecycle checks also run while the server waits for the client's first
  initialize request. An idle, not-yet-initialized session can refresh during an
  already-current recovery without client traffic; the client initializes normally
  when it is ready.
  A request that arrives while the server stops reading is answered first, and the
  session is then handed over rather than closed.
  Only requests accepted by the MCP transport count as in flight; malformed or
  dropped messages cannot prevent handover when their errors omit the request id.
  A buffered partial line larger than 32 KiB defers handover: the current image
  keeps reading and serving the client, then retries at a later idle boundary.
- The dashboard drains, then execs the new image on the same address without
  reopening a browser.
- A drain coordinator (`drain-adopt-v1`) execs between admission passes and **adopts**
  its own run: same run id, owner pid and window, resuming from its checkpoints.
  Running leaves stay on the image they started with and finish normally.

The new image joins the authority like any newcomer, so an incompatible replacement
triggers the quiesce wait above instead. A candidate that cannot take over (older
contract, missing capability) is logged once, and the process keeps running the
replaced image until it exits; it is not probed again until the installation changes.
A candidate that does not answer within the probe bound (the first exec of a new
executable can be held while the OS assesses it) is not remembered as a refusal: the
process asks again at the next idle boundary. The `mcp listen` TCP listener and one-shot commands
are not handed over; they finish on the image they started with.

## `--contract` and `--preflight`

`orbit update --contract --json` reports protocol support without opening state:

```json
{"schema_version":1,"contract":"executable-generation-v1","contracts":["executable-generation-v1","compatibility-generation-v2"],"admission_contract":"compatibility-generation-v2","compatibility":{"store_schema":{"version":53,"writer_floor":38,"reader_floor":38},"task_registry":{"version":1,"writer_floor":0,"reader_floor":0},"workspace_layout":{"version":3,"writer_floor":3,"reader_floor":3},"features":{"automation":5,"local_pull":1,"review":4},"feature_floors":{"automation":{"version":4,"name":"release_stale_source_failures"},"local_pull":{"version":1,"name":"pending_requests_and_unique_leaves"},"review":{"version":4,"name":"reconciliation_landed_delivery_binding"}}},"resume":["mcp-stdio-v1","drain-adopt-v1"]}
```

`contract` stays `executable-generation-v1` because every v2 binary still honours it
(see [Rollout beside executable-generation-v1 processes](#rollout-beside-executable-generation-v1-processes));
`admission_contract` is the protocol it admits by. The supported updater requires
this response from a candidate before installation; a missing or incompatible
protocol refuses, including a downgrade to an unprotected build.

`orbit update --preflight --json` is the wrapper-facing admission probe. It
opens no runtime, migrates no store, downloads nothing, and changes no binary
or managed resource. It uses OS locks under every generation authority the
invocation can be refused by, in the order the update takes them:

1. The invocation's own resolution — `--root`, then `ORBIT_ROOT`, otherwise the
   host-global root (normally `~/.orbit/`; managed children retain their
   supplied registry root). This is the authority this process would pin as a
   client, and it is reported as `global_root`.
2. The host-global root as well, whenever a `--root` / `ORBIT_ROOT` override
   named something else. A root override does not move what `orbit update`
   replaces: the executable is the running one (`~/.orbit/bin/orbit` for a
   managed install), and every client started *without* an override — including
   persistent `orbit mcp serve` processes — joins the host-global root.
3. The initialized workspace that convergence would use, when that directory
   is a different authority. An initialized `--root` / `ORBIT_ROOT` selects it. An
   override that is not yet an initialized workspace is still probed as a
   generation root: `--preflight` does not require `orbit workspace init` on
   that path, and it includes a workspace discovered from the working directory
   when one exists. `orbit update` without `--preflight` still refuses that
   uninitialized explicit root before it converges. Spellings of the same
   directory are one authority.

Every distinct authority is listed in `admission_roots`, and a refusal names
the authority it came from. Exit 0 returns:

```json
{"schema_version":1,"admitted":true,"reservation":false,"contract":"executable-generation-v1","admission_contract":"compatibility-generation-v2","compatibility":{…},"quiesce_timeout_secs":120,"global_root":"/srv/project","admission_roots":["/srv/project","/home/operator/.orbit"]}
```

Exit 1 with `upgrade admission refused` on stderr means stop before installation;
`--json` emits the CLI's normal JSON error envelope on stderr. This is an observation,
**not a reservation**.

Both the probe and `orbit update` take each authority's admission exclusively, so no
Orbit process joins behind them, and then treat each live participant by its role:

- A **one-shot command** or **clock tick** finishes on its own. Admission waits for it,
  polling, up to `ORBIT_UPGRADE_QUIESCE_SECS` (default 120, at most one day); past that
  it refuses with `still running after waiting <N>s for them to finish` and names it.
  While admission waits, a new Orbit process queues behind it, and refuses as an
  upgrade in progress once the update holds the generation.
- A **long-lived** process — `mcp serve`, `mcp listen`, the dashboard, a drain or pipeline
  worker — refuses at once unless it is eligible for the update's handover or in-place
  refresh path. A compatible `mcp serve` can hand over to a candidate that replaces the
  executable (below). When the target is already installed, a participant already running
  that executable's digest and compatibility identity can refresh in place if it supports
  the resume contract; the report lists it in `same_generation` (see the table below).
- A holder that **never registered** (an `executable-generation-v1` binary, or a
  sandboxed child that cannot write the root) refuses at once: it cannot be named by
  role or asked to hand over. A registered process keeps its record, renamed to
  `<record>.releasing` and still locked, until it has released `.generation.lock`, so
  admission waits for one that is exiting instead of mistaking it for an unregistered
  holder.

Each refusal names every blocker by pid, role and start time with the remedy for its
role — let a command finish; let a tick finish or `orbit clock pause`; close the MCP
client of a server that cannot hand over or refresh in place; stop and restart `mcp listen`
or the dashboard; let a run finish or cancel it — for example:

```text
upgrade admission refused: Orbit clients or commands are still running: pid 3772 (mcp serve,
started 2026-10-07T06:14:52Z) — it hands over (mcp-stdio-v1) only to a candidate renamed over
the executable, which `orbit update` (a newer release) and `orbit update --local-candidate`
admit and then install; nothing is renamed here, so close its MCP client to proceed without
one; and any processes that did not register (…); leave the installation and stores
unchanged. …
```

The quoted no-candidate clause applies when a handover-capable `mcp serve` is refused
without a handover candidate. A bare `orbit update --preflight` without `--candidate` is
one such path: it does not request refresh, and no executable is renamed. An update whose
target is already installed takes a different path: it refreshes a holder already running
the installed digest and compatibility identity when that holder supports the resume
contract; incompatible or nonresumable holders are refused. The installing updates above
admit a compatible server and hand it over to the replacement candidate.

**Candidate-aware preflight.** `orbit update --preflight --candidate <path>` observes the
admission an update that renames `<path>` over the executable would take. It first asks the
candidate for its `update --contract` (refusing a candidate that does not report
`compatibility-generation-v2`). A stdio `orbit mcp serve` whose stdin can be polled
registers that it hands over with `mcp-stdio-v1`; when the candidate reports that
capability, the server is admitted beside and listed in `handover`, the processes that
re-exec into the candidate once it is renamed into place:

```json
{"schema_version":1,"admitted":true,"reservation":false,"candidate":"/srv/build/orbit","handover":[{"pid":3772,"role":"mcp_serve","started_at":"2026-10-07T06:14:52Z","resume":"mcp-stdio-v1"}],…}
```

Without `--candidate`, `handover` is empty and such a server refuses like any other
long-lived process. A server whose stdin cannot be polled (a regular file,
`/dev/null`), a `--mode remote` proxy, and a build that predates this registration do
not hand over and still refuse, as do `mcp listen`, the dashboard and drains. Like the
plain probe, this is an observation that reserves nothing and installs nothing.

### Which update paths hand over

| Path | Live handover-capable `mcp serve` |
|------|-----------------------------------|
| `orbit update`, `orbit update --version <v>` installing a different release | Admitted and handed over |
| `orbit update --local-candidate … --install-target …` installing different bytes | Admitted and handed over |
| Either of the above when the target is already installed (the convergence re-run) | Handed over in place when it already runs the installed executable digest and identity and has a resume capability (listed in `same_generation`); otherwise refused: nothing is renamed |
| `orbit update --preflight` | Refused: nothing is renamed |
| `orbit update --preflight --candidate <path>` | Named in `handover`; observation only |
| A raw copy or rename by another installer | Hands over, but without admission, backup, pin or convergence |

The two installing paths stage and verify the candidate first, then take admission
with what its `update --contract` reports in `resume`. They list each process admitted
that way in the report's `handover` array (and a `handover:` line in the text report),
rename the candidate over the executable, and keep admission exclusive while those
processes reach an idle point and re-exec into it. Only once each has released the
replaced generation do they pin the candidate's generation (with its reported identity,
so compatible builds may join once it releases) and release admission. The resumed
processes join that pinned generation; the session, pid and stdio pipes survive. While
the update waits, new Orbit processes queue behind it rather than refuse.

The wait is bounded by `ORBIT_UPGRADE_QUIESCE_SECS`. A session that is still answering a
request hands over once it is idle; a request that itself waits on a new Orbit command
cannot finish until the bound expires. If a process has not handed over by then, the
executable is already replaced, so the update exits `4` with `outcome: needs_recovery`:
`did not hand over to it within <N>s`, nothing pinned or converged. Close the named MCP
clients and re-run the same update to converge. `--check` only checks release
availability and is not an admission probe.

Admission also requires each authority's `.generation.lock` to be *writable*, and
`orbit update` checks that before anything is replaced. An
authority that can never record a takeover — a `~/.orbit` on a read-only mount, or one
whose record another user owns — refuses `orbit update --root <scratch>` up front with
`the record cannot be written from here`, rather than replacing the binary and
returning `needs_recovery`.

Isolated `HOME=` relocates `~/.orbit` itself, which is what in-process MCP roundtrip
fixtures use, and it moves the host-global authority with it. A root override protects
*state*, not host-binary replacement: a read-only unpinned `~/.orbit` (the agent-executor
/ Cowork sandbox) cannot block `orbit --root <scratch> init`, because that invocation
joins only its own resolved root. `orbit update` and `--preflight` admit against the
host-global root too, and an environment with no resolvable home has no host-global
authority to observe, so `orbit update` refuses there rather than replacing blind.

A participant that can only read the admission files — a read-only mount, or a
sandboxed child denied writes under its authority root — still joins a compatible
generation, and a read-only command joins even when it cannot record itself in the
envelope. It can never record a takeover: a switch it would need is refused with `the
record cannot be written from here`, leaving the record intact. On macOS, a managed
child with `ORBIT_REGISTRY_ROOT` joins its parent's host authority and keeps global
stores on that registry even if it sets `ORBIT_ROOT` to select shared workspace data.

Admission grants no permission: workspace selection, operator/agent capability,
remote caller and managed-run checks all still run. On Linux the executable digest
comes from `/proc/self/exe`, including a deleted running inode; on macOS the native
Mach-O image UUID must match the loaded image before the opened descriptor is hashed.
Hashing a whole binary dominates a short command, so the digest is remembered in
`.generation-image-digest.json` (a disposable cache, safe to delete) keyed by the
image's device, inode, size, mtime and ctime. Any rewrite or replacement changes the
key and is re-hashed; an image modified within the last two seconds is never
recorded, so a same-tick rewrite cannot alias an earlier entry. A read-only
participant reads the cache but never writes it, so a read-only join leaves the
root byte-identical. A writer whose join creates the root records its digest once
that join is admitted, so commands after the first `workspace init` reuse it.
OS locks release on exit, crash, or exec. An MCP stdio server explicitly releases its
generation guard before handing over: its registration stays visible as releasing
until the generation lock is free, regardless of the OS descriptor close order.
Never unlink `.generation.lock`, `.generation-admission.lock`,
`.generation-compat.json`, `.generation-pending.json`, `.generation-participants/`
or live records under `.generation-admission-waiters/`
to force admission. Keep them in the authoritative root and out of lock-file garbage
collection. A participant record left by a process that exited without cleanup is
unlocked, and the next admission collects it.

A new writing `orbit clock tick` held back behind another live generation — a v1
generation is still pinned, or a switch is pending — logs one dated hold summary and
runs again once admitted. A tick refused outright, because a breaking migration
cannot run beside the live processes (the quiesce wait expired, or the tick is the
older binary), stops scheduled routines and worktree GC on that host until those
processes exit. Every such tick says so on stderr (`clock tick refused by upgrade
admission (N tick(s) in a row since …)`), followed by the refusal, and `orbit doctor`'s
`clock-unit` row reports an error naming the run of refused ticks and the latest
refusal until a tick runs again. A claimed worker that exits without a
recorded cancellation has a failure state that depends on which path finalizes
it. When the supervisor finalizes a running worker's
non-signal crash exit, the run is `failed` without `worker_terminated`. When
stale-owner reconciliation finalizes the dead worker first, it records
`interrupted` with `worker_terminated`. Both states count as failures. A
recorded terminating signal from `systemd` — a service restart or host
shutdown — is `held` with `operator_stopped` and is outside the failure query
when that exit evidence is available before finalization. If reconciliation
finalizes first, it keeps the interruption even if the supervisor later
records the `systemd` sender. Unknown senders, signals from other commands,
and memory or task-limit breaches remain failures.

Workers also write bounded, redacted lifecycle receipts to their existing
`.worker.log`: entry time, process and parent start identities, entry scope,
and application return or unwind (including a returned error). The supervisor
writes its reaped status there before attempting the exit audit. Reconciliation
reads bounded head and tail windows of that log and appends matching receipts
and captured signal-sender evidence under `worker provenance:`. This keeps
diagnostics available when the submitting process has exited or the audit write
failed. Log evidence is diagnostic only; it does not change settlement state,
failure accounting, or the finish-time rule. An application return is not a
process exit. With neither a reap nor a caught signal, an abrupt kill or host
loss still has no observed exit status; the entry receipt identifies the worker
and its parent without inventing a cause.

## Rollout beside executable-generation-v1 processes

Processes from builds that predate this contract admit by executable digest alone,
and never write `.generation-compat.json`. The two protocols share
`.generation.lock`, so during a rollout:

- While a v1 process holds the authority, a v2 **writer** with a different digest is
  refused at once (`another executable generation is still running (this command
  writes; …)`), exactly as v1 would
  refuse it — v1 processes do not yield, so waiting would only delay the refusal.
  A v2 **read-only** command joins a v1 generation when its store schema equals the
  store's, as v1 read-only joins did.
- A v2 process that takes an idle authority records both the digest (for v1) and its
  identity. A v1 process with another digest is then refused by the digest check, as
  before; a v1 process that takes an idle authority rewrites the digest, which
  invalidates the v2 envelope, and later v2 newcomers fall back to the v1 rules until
  the authority is idle again.
- `orbit update` keeps speaking v1 to the updater: the candidate must report
  `contract: executable-generation-v1`, and its `compatibility` is recorded only when
  it also reports `admission_contract: compatibility-generation-v2`.

**Bootstrap limitation:** processes from before generation admission existed at all
do not participate. Before the first protected upgrade, quiesce every such backend
(including unmanaged or pinned executables), install, and reconnect using the same
configured authority. Restarting a desktop window is not evidence that its backend
exited. Admission is not a downgrade waiver: normal schema and layout compatibility
checks stay in force.
