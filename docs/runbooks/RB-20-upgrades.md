---
id: RB-20-upgrades
type: runbook
summary: Install a new Orbit release with `orbit update`, then review, apply, and verify workspace-layout and store-schema migrations safely, including what an older binary may still do with a newer workspace.
tags: [operations, upgrades, migrations, recovery]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**", "crates/orbit-common/src/fs/generation/**", "crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**", "crates/orbit-common/src/storage/compatibility.rs"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Upgrade Orbit Safely

Use this runbook to replace an Orbit binary that may introduce workspace-layout or
store-schema migrations.

## Upgrade with `orbit update`

```sh
orbit update --check              # is a newer release published? exits 3 when yes
orbit update                      # install the newest published release
orbit update --version 0.19.0     # install one exact release
orbit update --allow-downgrade --version 0.18.0
orbit update --json               # machine-readable report
```

`--check` exits `0` with `outcome: already_current` when the resolved release is
equal to or older than the running version. This includes a prerelease newer than
the latest stable release, or a mirror whose published version lags the installed
one. Only a newer target reports `outcome: update_available` and exits `3`.
The check downloads no release archive and does not converge workspace state.

`orbit update` does the whole upgrade in one defined order:

1. Resolve the target version — the newest published release, or the one `--version` names.
2. Refuse an installation Orbit's own installer does not own. An npm, Homebrew, `cargo
   install`, or checkout build is reported with the command that *does* upgrade it, before
   anything is downloaded. A Homebrew install names the fully qualified canonical formula,
   `constellation-works/tap/orbit`, rather than an ambiguous `brew upgrade orbit`. A machine
   that still has the retired `danieljhkim/tap/orbit` formula installed gets a tested migration
   sequence instead — uninstall the legacy formula, then install the canonical one — because the
   two conflict rather than coexisting; a canonical-only install gets the ordinary qualified
   upgrade.
3. Take the exclusive install-directory lock so two updates cannot interleave.
4. Re-read the installed binary's version under that lock, and on Linux resolve a replaced
   running inode (`/path/to/orbit (deleted)`) back to the live install path. Equal, newer,
   and older installed versions are decided from that evidence — a writer that started on
   an older snapshot cannot overwrite a newer install that finished while it was discovering
   a release. `--check` stays read-only and does not take the lock.
5. Download the release archive, authenticate the checksum manifest against the trusted
   release signing keys, compare the archive's SHA-256, and extract its single `orbit` member
   into a staging file beside the installed one. Run the staged executable's `--version`
   and require it to match the requested release, and its `update --contract`, before
   copying a backup or replacing anything. A mislabeled release, failed version probe, or
   unparseable version is refused with the installed executable untouched. Each
   `--version` and `update --contract` probe is killed after
   `ORBIT_UPDATE_PROBE_TIMEOUT_SECS` seconds (default 30). The probes run before
   admission, so a candidate that hangs fails the update without ever holding an
   authority: other Orbit commands keep running meanwhile.
6. Acquire generation admission against the same resolved authorities `--preflight` uses —
   waiting up to `ORBIT_UPGRADE_QUIESCE_SECS` for one-shot commands and clock ticks to
   finish, admitting beside a live process that hands over to the staged release, and
   refusing while any other long-lived Orbit process is live (see
   [`--contract` and `--preflight`](#--contract-and---preflight) and
   [Which update paths hand over](#which-update-paths-hand-over)). An update whose target
   is already installed renames nothing, so it takes this admission before converging
   and nothing hands over to a new image. A long-lived process already running exactly
   the installed executable digest and compatibility identity, with a resume capability,
   is admitted instead and listed in the report's `same_generation`: the update records a
   pending refresh, the process hands over in place to the executable it already runs at
   its next idle boundary (its session continues), and the update re-pins only once it
   holds the generation exclusively. A shared lock cannot say who holds it, so that
   exclusive hold is what proves no unregistered client stands behind the registered
   ones: a hold that outlasts them refuses the re-run as an unregistered client.
7. Copy the current executable to `<orbit>.previous`, then swap the staged file in with one
   atomic same-directory rename, and confirm the installed binary reports the requested
   version. If it does not, the previous executable is copied into a complete sibling staging
   file and atomically renamed over the replacement, so concurrent launches see either the
   complete replacement or the complete previous executable; the retained backup is not consumed
   and no workspace state is touched. If the restore fails too, the error reports both the
   verification and restore failures, identifies the rejected candidate still installed, and
   names the retained backup. Restore that backup before retrying the update. This also applies
   to local-candidate updates. Then wait for the processes admitted to hand over to
   re-exec into the installed release, and pin its generation.
8. Run `orbit migrate --confirm`, then `orbit workspace sync` — **using the newly installed
   binary**, in the selected workspace. Orbit passes the resolved root to both subprocesses;
   an explicit `--root` remains authoritative even when `ORBIT_ROOT` names another workspace.
   Only the new binary carries the migrations and managed asset definitions for the version
   being installed. When a layout migration is pending, `migrate --confirm` holds admission
   exclusively on every other authority that has used the workspace (see
   [The authority that protects a workspace](#the-authority-that-protects-a-workspace)).
   The update's own pin on such an authority registers no participant, so that fence could
   not tell it from an unknown client. Immediately before the step the update therefore
   takes that fence itself on exactly those authorities: it takes admission exclusively
   (nothing joins from then on), releases its pin and takes the generation lock
   exclusively, judging every other holder as the migration would. A live long-lived
   client or a holder that never registered refuses the step before it runs; the pin is
   restored. The fence is then lent to the `migrate --confirm` child: it inherits both lock
   descriptors (named in `ORBIT_LENT_GENERATION_FENCE`) and adopts them only once the kernel
   proves they are that authority's lock files and that they hold the locks exclusively;
   anything else falls back to an ordinary fence, which refuses against the held admission.
   Once the child exits, the update confirms it still holds both locks and pins the
   candidate again before releasing admission, so the authority stays protected through
   `workspace sync` and `clock repair` too. The report's `migration_fenced` lists those
   authorities. A pin that cannot be taken again fails the step, since convergence would
   continue unprotected there. The pin on the authority the migration runs under stays
   through every step. Descriptor lending is Unix-only; elsewhere the update keeps every
   pin and the migration refuses against it, so finish it as
   [Recovery and resumption](#recovery-and-resumption) describes.
9. Run `orbit clock repair`, again as the newly installed binary. The launchd/systemd sweep
   unit embeds an absolute program path, so an install that lands somewhere else — Homebrew
   to `~/.orbit/bin`, say — leaves the unit invoking a binary that may no longer exist. The
   step rewrites the unit to the installed binary and re-registers it, and the update report
   carries the line it printed. A unit that already names this binary is left untouched; a
   paused clock is corrected on disk but not resumed.

Migration runs before managed-asset sync because a layout migration can move the directories
those assets live in. The clock unit is converged last, and only after the workspace steps
succeed: a clock re-armed against a half-migrated workspace would just fail every minute.
Unlike the first two, it is host state, so it runs even outside an initialized workspace.

`install.sh` runs the same `orbit clock repair` after it installs the binary, so a host that
moves between install locations (Homebrew or `cargo install` to `~/.orbit/bin`) does not need
`orbit update` to notice. A binary installed by a package manager that runs neither — `brew
upgrade`, `cargo install` — still needs one `orbit clock repair` by hand; `orbit doctor`'s
`clock-unit` row and a hand-run `orbit sweep` both name it.

Everything before the swap fails with nothing changed. After the swap the command never
reports success on an incomplete upgrade. Installed verification failures return an error
describing whether rollback succeeded. Failures during generation pinning or convergence
exit `4` with `outcome: needs_recovery` and name the step that failed.

### Upgrade admission: compatibility generations

Every participating Orbit process — a one-shot command, `orbit mcp serve` (stdio,
the TCP listener, the local part of a federated mux, destination-side SSH servers),
the dashboard, a clock tick, and every pipeline worker — joins its **generation
authority** before runtime bootstrap and holds that membership until it exits.
Admission follows `compatibility-generation-v2`: it asks whether the binaries'
*state versions* are compatible, not whether their executables are identical.

Each binary is compiled with a **compatibility identity**, which `orbit update
--contract` reports:

- the store schema, task registry and workspace layout ledgers, each as the newest
  version the binary migrates to plus two floors — the newest migration an older binary cannot
  keep **writing** through, and the newest one it cannot **read** (see
  [Run an older binary against a newer workspace](#run-an-older-binary-against-a-newer-workspace)
  for how migrations are classified);
- every feature schema (automation, review, local pull) at its frozen final version,
  plus its newest **breaking** migration. A feature migration is declared additive,
  data-only (a one-time rewrite of existing rows into a shape older binaries already
  read and write, with no table or column change) or breaking; see
  [Feature schemas](#feature-schemas).

The authority records the envelope of every identity admitted since it last had no
participant in `.generation-compat.json`, and each live process registers a
record — pid, role, access, digest, identity and start time — under
`.generation-participants/`, once however many stores and checkouts it opens. The next joiner replaces that envelope when it can
take `.generation.lock` exclusively, which happens only after every previous
holder has exited. An exited process does not stay in the envelope, and it does
not make a process that is still running yield. A newcomer is admitted beside
the live processes when:

- every live reader can read what the newcomer migrates to, and it can read theirs;
- the oldest live writer keeps writing correctly through the newcomer's migrations;
- when the newcomer writes, it keeps writing correctly through theirs;
- for each feature schema, no breaking migration lies between the live versions and
  the newcomer's.

So a new build with the **same schema, layout and feature schemas** runs task, clock,
`migrate` and `workspace sync` commands while older `mcp serve`, dashboard and drain
processes stay up. A build that adds only **additive** migrations migrates the store
while they are live, and the older processes keep reading *and writing* it. The same
holds for a build whose newer feature migrations are all additive or data-only: it
applies them beside an older drain instead of waiting for it. Builds from before
feature migrations declared compatibility compare feature versions exactly, so such a
build stays refused beside a newer feature schema. Distinct executables share the
authority; identical copies trivially do.

#### The authority that protects a workspace

The generation authority is chosen from `--root`, `ORBIT_ROOT` or the home directory
(`~/.orbit`), while the workspace `.orbit` is discovered from the working directory.
An explicit root resolves the way the runtime opens it: a directory whose `.orbit/` is
an initialized workspace (`--root <checkout>`, or `--root ..` from inside `.orbit/`)
joins that `.orbit/` authority, not the directory itself. An explicit root that is a
git working tree but neither an Orbit root nor the parent of one is refused before
anything is written there, naming the `<checkout>/.orbit` to pass instead; any other
uninitialized directory stays its own authority so `orbit init --root <new>` can create
it. The two can still disagree. A process with a fresh home, run from an uninitialized directory
inside a live checkout, joins an empty authority but discovers that checkout. So can a
process whose `--root` names the workspace data directory itself, or one whose home
merely registered the same checkout. The workspace layout is the one part of a
compatibility identity that belongs to the workspace, so a pending layout migration is
admitted only under the authority whose participants use the workspace:

- A workspace records that authority's canonical path in
  `.orbit/state/generation-authority.json`. Only two things write it: the first open of
  a workspace that no layout-versioned Orbit has stamped records its creator, and
  `orbit migrate --adopt-authority` records the authority it runs under. An open never
  records anything otherwise. Neither does a registered open, the data directory used as
  its own explicit root, or an open of a current layout. Each of those is just as true
  of an unrelated authority. A record is never replaced.
- A pending layout migration under any other authority is refused before bootstrap
  writes anything to the workspace. The refusal reads `upgrade admission refused:
  workspace '<path>' has a pending layout upgrade (vN to vM) but its clients are
  protected by generation authority '<A>', not this process's '<B>'`.
- A workspace that recorded nothing refuses every pending layout migration, from
  every authority including its own, with `it has recorded no generation authority`.
  This applies, for example, to a workspace last opened by an older binary, or to a data
  directory used as its own `--root`. Adopt it as described below. An unreadable or
  malformed record also refuses, and Orbit never rewrites it.
- Every opening authority is also listed in `.orbit/state/generation-authorities.json`.
  A pending migration under the recorded authority additionally holds admission on every
  other listed authority. It is refused, naming that authority, while one of that
  authority's long-lived clients is live (`which has also used this workspace, still has
  clients this process's authority cannot protect`). Short-lived commands are waited
  for. Stop those clients and re-run; this authority cannot wait for them.
- The guard applies only when a layout migration is pending. Opening a current
  workspace, or joining read-only beside a foreign generation, never consults the record.
  Registered followers, managed children (which use the dispatching host's registry
  authority) and a fresh explicit-root data directory record or match their own authority
  and keep working.

To recover from a refusal that names a recorded authority, run the command under that
authority: the same home directory, `--root` or `ORBIT_ROOT`. Admission there waits for
incompatible clients to quiesce, as described below. Do not delete the record, the
ledger, the layout marker or admission files, and do not point a scratch home at a live
checkout. Retrying from a fresh home does not help: releasing the other authority's
clients does not authorize a process that does not protect the workspace.

##### Adopt a workspace that recorded no authority

When the refusal says the workspace `has recorded no generation authority`, Orbit
cannot tell which authority's clients use it. Adopt it explicitly:

1. Stop every Orbit process that uses the workspace, under every home directory,
   `--root` and `ORBIT_ROOT`: `mcp serve` sessions, the dashboard, drains and clock
   ticks. Adoption refuses rather than restarting any of them.
2. Under the authority those clients use, run:

   ```sh
   orbit migrate --adopt-authority ~/.orbit        # home authority, from the checkout
   orbit --root /srv/orbit migrate --adopt-authority /srv/orbit   # explicit-root data directory
   ```

   `PATH` must name the authority the command runs under, and that authority must have
   registered the checkout or be the workspace data directory itself.
3. Re-run the refused command, or `orbit migrate --confirm`. The migration is then
   admitted under the recorded authority, and still waits for its incompatible clients.

Adoption holds admission exclusively on its own authority, on every authority in the
workspace's ledger, and on the data directory when it has served as an authority. It
writes the record only while none of their long-lived clients is live, and it refuses
by naming the participant otherwise. It is refused, and changes nothing, when:

- `PATH` names a different authority from the one the command runs under;
- that authority neither registered the checkout nor is its data directory;
- any authority it fences has a live long-lived client;
- the workspace already records another authority, or its record or ledger is unreadable
  or malformed; or
- another authority opens the workspace while the adoption is fencing.

Re-running an adoption that already landed, for example after a lost reply, reports
`recorded: false` and changes nothing. The record carries `recorded_by`: the method
(`created` or `adopted`), the evidence, time, PID, executable and layout version. It is
the audit trail of who claimed the workspace.

Binaries from before the ledger leave no entry in it, so adoption cannot fence an
authority that only such binaries have used. Step 1 covers them: stop them yourself
before adopting. Adoption never makes an unverifiable claim true. It only records a
claim that the authority's registration and a fenced, quiescent moment support.

#### A build that is not the installed orbit

Admission protects only processes that are live, and a short-lived CLI command rarely
is. A development, candidate or QA build run under the operator's home opens the same
global store, and from a run worktree the same primary workspace `.orbit`, as the
installed binary. With nobody live it could apply a breaking migration, and every later
installed command on the host would be refused as "behind" although no deploy was missed.

So before a process that is not the installed executable applies a workspace layout or
store schema migration that older writers cannot keep, it asks the installed `orbit` in the
managed install directory (`$ORBIT_INSTALL_DIR`, default `~/.orbit/bin`) for its
compatibility through `orbit update --contract --json`. When the installed binary would lose
the state, the build refuses before writing anything:

```text
error: execution failed: upgrade admission refused: '<checkout>/target/debug/orbit' is not
the installed orbit '~/.orbit/bin/orbit' and would migrate the workspace layout at
'<primary>/.orbit' from v4 past v5, which the installed orbit cannot keep using: it supports
workspace layout v4. Nothing was changed. Run development and QA builds under a disposable
home with their own workspace, or install this build first with
`orbit update --local-candidate` so the installed orbit applies the migration
```

- Additive migrations and a fresh workspace or store (version 0) are never refused, and
  neither is the installed executable itself, however it is reached.
- When an `orbit` exists in the managed install directory but does not report its compatibility in time,
  nothing is refused and the open logs a warning instead. With no `orbit` there (as on a Homebrew,
  npm or `cargo install` host, or in a disposable QA home), nothing is refused and this guard logs
  no compatibility warning because there is no executable to query.
- Run QA builds against their own home and workspace
  ([Manual QA from a managed lane](../development/qa.md#manual-qa-from-a-managed-lane)), or
  deploy the build ([Deploy a locally built candidate](#deploy-a-locally-built-candidate-pinned-to-a-source-commit)),
  after which the installed binary applies the migration.

Each layout advance also records the executable that applied it in
`.orbit/state/layout.writer`, so an older binary refused by that layout names it (see
[Breaking-newer, or unclassified](#breaking-newer-or-unclassified-still-refused)).

#### A migration older processes cannot keep: the quiesce wait

A newer **writing** command whose migrations the live processes cannot keep (a
read-compatible or breaking migration beyond them) does not fail at once:

1. It records a **pending generation switch** in `.generation-pending.json` naming
   itself, its target identity and a deadline, and waits — `ORBIT_UPGRADE_QUIESCE_SECS`
   seconds, default 120.
2. While the switch is pending, no new process of the old generation is admitted;
   each is refused with `a generation switch is pending: pid N (role) is waiting until
   <deadline> to migrate to <identity>`. A command of the switch's own target identity
   waits behind it instead.
3. Live processes yield at their next safe point:
   - `orbit mcp serve` finishes its in-flight requests and exits (stdio closes; the
     client reconnects against the new generation);
   - the dashboard drains its connections and exits;
   - a pipeline worker completes its current top-level step, checkpoints it, records
     its run **`interrupted`** with error code `upgrade_quiesce` — not failed — and
     exits. Once the generation settles, the clock tick sweep resumes it
     automatically at most once from that checkpoint (`orbit job resume <run_id>`
     remains available for manual continuation). The clock resumes only runs the
     current upgrade interrupted — within the last 30 minutes. It skips a run
     interrupted by an earlier upgrade, a drain whose window has elapsed or whose
     admissions were stopped, and a run
     superseded by a newer run of the same drain or routine. Each resume and skip
     is recorded once as a `pipeline.run.upgrade_resume` audit event with its
     reason, and a run with a recorded decision is not reconsidered.
     A claimed leaf on a follower is the
     exception: generic resume refuses it, so recover its claim on the owner and let a
     drain re-admit it. A drain coordinator yields between admission passes and admits
     no new leaves meanwhile; its already running leaves yield at their own step boundaries.
4. Once every participant is gone the switch takes the authority, records its own
   identity, and runs.

If the bound expires first, the command is refused and names every blocker:

```text
upgrade admission refused: a breaking migration is waiting (store schema: a live writer at
version 32 predates migration v33, which older writers do not keep), and these Orbit
processes did not yield within 120s: pid 41822 (drain, started 2026-09-27T21:33:02Z),
pid 40211 (mcp serve, started 2026-09-27T20:01:15Z), and any processes that did not
register (executable-generation-v1 binaries, or sandboxed children that cannot write the
Orbit root); leave the installation and stores unchanged. …
```

Quiesce those through their owners (or let long steps finish) and retry. An **older**
binary never displaces newer processes: it is refused as incompatible, and a
read-only command whose readers would break is refused the same way.

#### In-flight agent steps during a binary swap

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

#### Handing a long-lived process over to a replaced executable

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

#### `--contract` and `--preflight`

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

##### Which update paths hand over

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

#### Rollout beside executable-generation-v1 processes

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

### Recovery and resumption

Re-running the update is the resume. At the installed version it skips the replacement and
re-runs the same idempotent convergence steps, so a run that failed at `migrate --confirm`,
`workspace sync`, or `clock repair` is finished by running it again — or by running that one
command directly and reading its diagnostics. A bare `orbit update` resolves the newest published
release, so it resumes only when that release is the installed one. The recovery output for a
published release names the exact command instead: `orbit update --version <installed>`, plus
`--allow-downgrade` when the run replaced a newer binary with an older one. `clock repair` fails when the unit manager
refuses to reload the rewritten unit; it names the `launchctl`/`systemctl` command to run. When `--root` or `ORBIT_ROOT` selected the workspace, recovery output
includes that root explicitly, so retrying from a different checkout does not silently switch the
workspace being repaired.

A re-run at the installed version hands a live process that already runs the installed
executable digest and compatibility identity over in place, so finishing convergence after a
standalone `orbit migrate --confirm` needs no session shutdown when every live client is that
build and understands the in-place refresh (sessions started by a build that predates it keep
holding, and the re-run refuses after `ORBIT_UPGRADE_QUIESCE_SECS`). A re-run still refuses,
naming them, while other long-lived processes or unregistered holders are live: stop those
and retry. When `migrate --confirm` fails because the update could not fence another
authority that has used the workspace, its detail names that authority and its live
clients; stop them and re-run the update. Do not delete admission files, records or
markers to get past a refusal.

The outgoing executable stays at `<orbit>.previous`. Restoring it is safe when the state it
must open is newer only by additive migrations — it keeps reading and writing — or by
read-compatible ones — it serves reads and refuses writes — and refused when a breaking
migration separates the two. See
[Run an older binary against a newer workspace](#run-an-older-binary-against-a-newer-workspace).
`orbit gc deployments` never removes it; see
[Reclaim old deployments and backups](#reclaim-old-deployments-and-backups).

Without a root override, `orbit update` converges **the workspace you run it from**. `ORBIT_ROOT`
selects an environment-only override, while an explicit `--root` takes precedence over it. Run
the update (or `orbit migrate --confirm` and `orbit workspace sync`) for each other registered
workspace after upgrading, and restart long-lived Orbit services and pipeline workers so newly
dispatched agents inherit the replacement build.

### Downgrades

A release older than the **currently installed** binary — re-read under the update lock, not
the version the running process started with — is refused unless `--allow-downgrade` is passed.
Even then, the staged older binary must be able to open this workspace's state — `orbit update`
runs its `migrate --dry-run --json` *before* replacing anything and requires an
explicit up-to-date report with matching current/supported layout and schema versions.
Missing reports and forward-compatible success (newer state the older binary could still
open) both refuse replacement.

### Release mirrors

`ORBIT_UPDATE_RELEASE_DIR` points `orbit update` at a local mirror instead of GitHub Releases,
for air-gapped or staged rollouts. The layout is `latest-version.txt` plus
`v<version>/{orbit-<target>.tar.gz,orbit-checksums.txt,orbit-checksums.txt.sig}`. Signature and
checksum verification are unchanged — a mirror does not lower the bar. `ORBIT_INSTALL_REPO`
selects a different GitHub repository, as it does for `install.sh`.

`orbit update` verifies the manifest with the compiled release trust set unless
`ORBIT_RELEASE_TRUSTED_KEYS_FILE` is set and
`ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1`. Records are the same
`id|not_after|revoked_at|public_key_path` lines `install.sh` reads: blank lines and
`#` comments are ignored, and a relative public-key path is resolved next to the
record file. A key whose signature matches is rejected when `revoked_at` is set,
even if `not_after` is still in the future. `orbit update` does not honor
`ORBIT_RELEASE_PUBLIC_KEY_FILE` by itself; setting it together with the trust file
is an error. Without the acknowledged file, only the compiled keys verify.

Both HTTP releases and local mirrors limit each input before buffering it: latest-release
metadata to 256 KiB, mirror `latest-version.txt` to 64 KiB, the checksum manifest to 1 MiB,
its detached signature to 16 KiB, and the compressed archive to 256 MiB. An input over its
limit fails before the installed executable is replaced, including when an HTTP server omits
`Content-Length`. The extracted executable has a separate 256 MiB limit.

### Deploy a locally built candidate pinned to a source commit

When a fix must reach a host before it is released, install a build of an exact
source commit through the same guarded replacement instead of copying a binary over
the installed one. `--preflight` followed by a raw copy is not an install: it gives up
admission between the probe and the copy, keeps no backup and converges nothing.

```sh
set -eu
SHA='replace-with-the-full-40-or-64-hex-commit'
WORKSPACE='/absolute/path/to/the-intended-workspace'
test -z "$(git status --porcelain)" # start in a clean Orbit source checkout
git fetch --all
git cat-file -e "$SHA^{commit}"
git checkout --detach "$SHA"
test "$(git rev-parse HEAD)" = "$SHA"
test -z "$(git status --porcelain)"
cargo build --release --locked -p orbit-cli
C="$(pwd -P)/target/release/orbit"
"$C" update --local-candidate "$C" --source-commit "$SHA" \
  --write-candidate-manifest ~/orbit-candidate-"$SHA".json
# Stop clients that cannot hand over (see below), then run from the intended workspace so
# discovery and convergence use that workspace rather than the source checkout.
cd "$WORKSPACE"
"$C" update --local-candidate "$C" --candidate-manifest ~/orbit-candidate-"$SHA".json \
  --source-commit "$SHA" --install-target ~/.orbit/bin/orbit --json
```

**Trust is `operator_attested`.** The manifest records what the operator asserts — the
source commit — beside what Orbit can compute: the candidate's SHA-256 and its target
triple read from the executable header. Orbit cannot prove the bytes were built from
that commit, so the report says `trust: operator_attested`, `signed_release: false`, and
gives each field's evidence (`operator_attested`, `computed_from_accepted_bytes`,
`executable_header`). Build from a clean checkout of the pinned commit and keep your own
build evidence. Each platform builds its own candidate: two hosts on the same commit
share source, not bytes. The release path, its signature verification and trusted keys
are unchanged; a local candidate never satisfies them.

The manifest (`kind: orbit-local-candidate`, `schema_version: 1`) is written once —
an existing path is never overwritten — and abbreviated commits are refused.

**Bootstrap.** Run the *candidate's* `orbit update`, not the installed one: an installed
build that predates `--local-candidate` cannot install it, and the candidate never
assumes it is the install target. `--install-target` is required and names the managed
executable (`~/.orbit/bin/orbit`, or `$ORBIT_INSTALL_DIR/orbit`). It is refused when
it is not named `orbit`, is a symbolic link or not a regular file, is not owned by the
invoking user, or is owned by a package manager (npm, Homebrew, `cargo install`, a
checkout build) or an unknown install. Its identity (device and inode) is re-checked
under the update lock and again immediately before the swap.

Then the ordinary update order applies, with the candidate in place of a download:

1. Inspect the install target, then acquire the install-directory lock.
2. Stream the candidate into the staging file beside the target (1 GiB limit) and hash
   the staged copy. Those are the accepted bytes: replacing or rewriting the candidate
   path afterwards does not change what is installed.
3. Require the manifest's commit to equal `--source-commit`, its digest and target to
   equal the accepted bytes, and the target to match the installation. A candidate
   rebuilt after its manifest was written is refused.
4. Require the staged candidate's admission contract and version, and apply the
   [downgrade](#downgrades) rules with `--allow-downgrade`. An **equal** version with a
   different digest is a replacement, not `already_current`.
5. Acquire generation admission for the invocation, host-global, and selected workspace
   roots (each distinct authority is locked). A live process that hands over to the
   staged candidate is admitted beside and listed in `handover`; any other live
   long-lived client on any of them refuses the update. Workspace discovery follows the
   current directory independently of `HOME`: run from the intended workspace, and for
   isolated smoke checks use an isolated checkout as well as isolated `HOME` and install
   target. The JSON report's `workspace_root` and `admission_roots` show the selected
   workspace and every authority held through convergence.
6. Back up to `<orbit>.previous`, swap atomically, confirm the installed digest and
   version, wait for the admitted processes to hand over, pin the candidate's
   generation, then run the convergence steps as the installed candidate. Before a
   pending layout migration the pins on the authorities it fences become its fence, lent
   to `migrate --confirm` and pinned again after it (`migration_fenced`), as for a release
   update.

Every refusal before step 6 leaves the executable, its backup, the generation record
and every store untouched.

**Clients.** A clock tick or one-shot command in flight is waited for (see
[`--contract` and `--preflight`](#--contract-and---preflight)). An idle stdio `orbit mcp
serve` whose stdin can be polled hands over to the installed candidate and keeps its
session (see [Which update paths hand over](#which-update-paths-hand-over)). Other live
processes — the dashboard, drain coordinators, `mcp listen`, a stdio server that cannot
hand over — make the update refuse with `upgrade admission refused`; they keep running
on the installed build and a claimed run is not interrupted or reset. Stop them (stop
the dashboard, let or cancel drains finish, close the MCP client of a server that cannot
hand over and confirm the backend exited), run the update, and reconnect: they start
from the installed candidate.

**Replay and recovery.** Re-running the same command once the target already holds the
accepted digest skips replacement, re-pins and re-runs convergence (`outcome:
already_current`); that is how an interrupted run finishes. A live session already
running the accepted bytes and identity, such as one that handed over in the first run or
started from the installed candidate since, hands over in place to the same bytes, stays
connected and is listed in `same_generation`; a session of other bytes, one that reports another identity, or a
holder that never registered still refuses the re-run. A failure after the swap
exits `4` with `outcome: needs_recovery`; the recovery text and
`local_candidate.retry_command` carry the exact command, including `--root` when one
selected the workspace. The report also lists `admission_roots`, the before and after
installed digests, and `release_source: local candidate (operator_attested, not a
signed release)`.

## Understand the version ledgers

Workspace layout version 10 adds the resident consensus checkpoint format.
Older binaries cannot read checkpoints carrying no-approval decisions or
interpret quorum requests reliably. Upgrade every host that can access a
shared workspace before opening it with the new binary. The migration
records the compatibility floor and preserves existing records.

Workspace layout version 9 fences older clients because they cannot preserve
skipped-step checkpoint markers. Older writers drop the marker, and older
readers restore a skipped step's null as an output on resume, changing
downstream template behavior. The layout fence protects the workspace; the
marker field itself is not necessarily rejected by older binaries. Before any
host opens or migrates a shared workspace to version 9, update every host that
can access it and keep older clients stopped. Follow the coordinated rollout
in [Workspaces on multiple hosts](../../crates/orbit-core/assets/skills/orbit-setup/references/multi-host-operations.md#upgrading-a-workspace-together).

Two ledgers guard `.orbit/` state and auto-apply on workspace open:

At the implementation level, the store-schema ledger applies inside
`Store::open`, while the workspace-layout registry applies during runtime
pre-flight. Opening a runtime therefore applies pending entries in both
ledgers. The `orbit migrate` inspection path avoids opening the runtime so it
can report pending entries before `--confirm` applies them.

- **Workspace layout:** `.orbit/state/layout.version` plus an ordered migration registry in
  `crates/orbit-store/src/migrate/layout/`. A missing marker means a pre-versioning workspace and is adopted
  as v1. Upgraders serialize on `state/layout.lock`.
- **Store schema:** the `schema_meta` ledger table inside `orbit.db`, backed by
  `crates/orbit-store/src/driver/sqlite/host/schema/` and the shared engine in
  `crates/orbit-common/src/storage/sqlite/ledger/`. Each migration and its ledger
  row commit in one transaction.

Each ledger also carries a compatibility record written by whichever binary applied the
last migration — `.orbit/state/layout.compat` and the `migration.compat` row in
`schema_meta`. That record is what lets a binary older than the workspace decide whether
it may still read it; see
[Run an older binary against a newer workspace](#run-an-older-binary-against-a-newer-workspace).
Both files are Orbit-owned state: read them for diagnosis, never edit them.

### The task registry ledger

The host task registry, `~/.orbit/tasks/index.sqlite` (or the configured global
root), is a separate SQLite file with a ledger of its own, run by the same engine
as the store schema: its own `schema_meta` ledger rows and `migration.compat`
record, and an append-only registry (`schema/mod.rs`) in
`crates/orbit-store/src/driver/sqlite/task_index/`. A writable open
applies pending registry migrations; a newer registry is decided from its record
exactly like the store — additive-newer stays writable, read-compatible-newer opens
read-only (the writer connection is held `query_only`), and breaking-newer is
refused, naming the migration this binary lacks.

Registry v1, `registry_baseline`, is the pre-ledger v5 format together with the
`task_action_keys` table and the `task_envelope_stamps` cache (which records which
`task.yaml` files already match the index; a stale or missing stamp costs one
re-parse, and `orbit task reindex` leaves stamps to the next listing). Before the
ledger, the registry was versioned only by `PRAGMA user_version` 5 plus additive
setup on every writable open, and envelope stamps were created the first time a
listing recorded one. A registry at `user_version` 5 or below, or a recognized v6
(see below), **adopts** the ledger on its first writable open: v1 is idempotent over
every shipped shape, keeps every row, and is recorded in the same transaction. A
registry still without a ledger stays readable read-only when it is at version 5
with action keys; missing action keys need one writable open first.

`user_version` stays as a fence for binaries from before the ledger, which read
nothing else (they accept version 5 with the action-keys column):

- it stays **5** while every registry migration is additive, so those binaries keep
  reading and writing an adopted registry;
- the first registry migration that is not additive sets it to **7**, so those
  binaries refuse the registry outright — they cannot read the record, so even a
  read-compatible change locks them out rather than holding them read-only. It is
  never set to 6, which they may recover.

Ledger-aware binaries ignore `user_version` once a registry has a ledger. Upgrade
admission compares the registry ledger like the store schema (`task_registry` in
`orbit update --contract`); a process recorded by a binary from before the ledger
counts as knowing no registry migration, so a newcomer that carries a non-additive
registry migration is refused beside it. `orbit migrate` reports workspace layout and
store-schema migrations only, not the task registry.

### Recover a task registry marked version 6

A previous build marked the additive action-keys table as registry v6, causing v5
readers to fail even on ordinary workspace/task access. A build containing the repair
recognizes the shipped compatible v6 columns, keys, indexes, and allocation
constraints, then restores the v5 marker in a transaction. In a ledger-aware build
this recovery is part of adoption: the recognized v6 adopts the ledger through
registry v1, which sets the marker back to 5. Existing task data, allocator state,
and permanent action reservations remain intact. Repeated or concurrent recovery is
safe. Unknown schema versions or unrecognized v6 shapes remain refused; recovery
never means discarding tables or task data.

Executable upgrade and database recovery are separate steps. An already-installed
old executable does not learn a future migration. Install a build containing this
repair through its owning install channel, then invoke **that exact executable**
to open the registry. No manual SQL or registry reset is needed. `orbit migrate`
reports workspace layout and store-schema migrations; its dry-run report is not
an inventory of task-registry migrations.

For mixed macOS installations, inspect the paths before rollout:

```sh
type -a orbit
command -v orbit
ls -l /opt/homebrew/bin/orbit
/opt/homebrew/bin/orbit --version
~/.cargo/bin/orbit --version
```

For example, `/opt/homebrew/bin/orbit` may still point to
`Cellar/orbit/0.19.0` while `~/.cargo/bin/orbit` is a different checkout build.
Building the latter does not upgrade Homebrew or change shell command selection.
A version string alone may not distinguish two checkout builds; confirm the
selected executable was built from a revision containing the repair. Upgrade
Homebrew through Homebrew when a release containing the fix is available, or use
an explicitly selected, validated repaired build under the rollout owner's direction.

Quiesce the build that writes v6 and take a consistent backup of the registry
and canonical bundles using [the state inventory](./RB-17-state-and-backup.md). Then
open through the repaired build on that host, for example:

```sh
/path/to/repaired/orbit workspace list
/path/to/repaired/orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
```

After this supported open has recovered a compatible v6 registry, a v5 reader
can again read its existing workspaces and tasks. Before that open, an old v5
executable still refuses v6. Do not keep the defective v6 writer running: it can
raise the marker again. Align `PATH`, any explicit `ORBIT_BIN`, MCP/service
launch paths, and restarted workers with the intended executable. Other host
store/layout/host-config compatibility guards still apply; registry recovery is
not a guarantee that every older release can read every other store.

If recovery is refused, use the reported database and executable paths to check
which installation is running. Upgrade the selected executable or escalate the
unrecognized format to the rollout owner; never lower `user_version` manually.
This repair's automated fixtures run on Linux. macOS Homebrew/PATH behavior and
live host rollout require verification on the affected Mac by the rollout owner.

## Back up before a major upgrade

Stop or quiesce independently managed Orbit processes, then create consistent backups:

```sh
cp -a <workspace>/.orbit <workspace>/.orbit.bak
sqlite3 ~/.orbit/orbit.db "VACUUM INTO '/backups/orbit.db'"
```

See [Inventory and protect Orbit state](./RB-17-state-and-backup.md) for WAL-safe alternatives and
the complete authoritative-state inventory.

## Reclaim old deployments and backups

Deploys leave copies behind in the Orbit home that no other GC class removes: build
directories under `~/.orbit/deployments/` (sources, `target/`, candidates, logs), copies
of replaced executables in `~/.orbit/bin/`, and store copies such as
`~/.orbit/orbit.db.bak-<date>`. After an upgrade is verified, apply the retention with
`orbit gc deployments`. It only reports until you pass `--confirm`:

```sh
orbit gc deployments                    # every entry, its bytes, and whether it is kept or would be removed
orbit gc deployments --keep 1           # report with a tighter retention
orbit gc deployments --confirm          # remove what the report lists as would_remove
orbit gc deployments --confirm --json   # the same, with removed paths and bytes as JSON
```

The retention is:

- **Three classes, each counted separately.** A deployment is any top-level entry of
  `~/.orbit/deployments/`. An executable backup is a regular file in `~/.orbit/bin/`
  whose name carries a `.bak`, `.before-`, `.pre-`, `.stale` or `-stale-` marker, such as
  `orbit.bak-<date>` or `orbit-graph.stale-<date>`. A store backup is any
  `~/.orbit/orbit.db.bak*` entry together with its appended `-wal` and `-shm`
  sidecars. These files count as one backup and share a retention decision,
  including when only the sidecars remain. Each path and its bytes are still
  reported separately. The installed executables, other tools in `bin/`,
  and the live `orbit.db` with its `-wal` and `-shm` files are never candidates.
- **Keep the newest N of each class**, `--keep` (default 2, at least 1), ordered by the
  newest modification time of anything inside the entry or store-backup set.
- **Always keep the rollback target.** Every `<executable>.previous`, which `orbit update`
  writes as the outgoing executable (see [Recovery and resumption](#recovery-and-resumption)),
  is reported as `rollback_target`. A deployment directory whose `orbit-local-candidate`
  manifest (see [Deploy a locally built candidate](#deploy-a-locally-built-candidate-pinned-to-a-source-commit))
  names the SHA-256 of the installed `orbit` is kept as `installed_candidate`, and one
  naming `orbit.previous` as `rollback_candidate`. Pinned entries do not count toward
  `--keep`.

Each entry reports its class, path, action (`kept`, `would_remove` or `removed`), reason
and bytes; the summary totals reclaimable, reclaimed and kept bytes. Measurement finishes
before anything is removed. Removal goes through descriptors pinned to each directory and
never follows a link: a symbolic link is unlinked, never its target, and a symlinked
`deployments/` or `bin/` is refused. `--confirm` needs operator authority, like the other
GC classes.

Leave a store backup you still need for recovery outside `~/.orbit`, for example under the
`/backups` path above, or raise `--keep` until that recovery is over.

## Review and apply migrations

```sh
orbit migrate --dry-run    # list pending without applying; exit 1 when any are pending
orbit migrate              # same safe inspection default
orbit migrate --confirm    # open the workspace, auto-apply, and report
orbit migrate --json       # machine-readable inspection report
orbit migrate --backfill-diff-stats [--limit N]  # apply, then record landed diff stats
orbit migrate --backfill-task-crews  # apply, then set task.crew from each task's latest delivery (run or claimed-leaf settlement)
orbit migrate --backfill-dispatch-effort  # apply, then record the launch effort of agent invocations that predate dispatch identities
orbit migrate --backfill-claimed-effort  # on a pull follower: apply, then report to the owner the effort and model of claimed leaves it settled without them
```

Example dry run on a pre-upgrade workspace:

```text
$ orbit migrate --dry-run
│ COMPONENT          CURRENT   SUPPORTED │
│ workspace layout   0         3         │
│ store schema       0         17        │
Pending migrations:
  layout v1 (baseline) — adopt the versioned .orbit/ layout (records the current shape; changes nothing)
  layout v2 (archive-friction-tasks) — rewrite removed friction statuses as archived
  layout v3 (remove-task-checkout-projections) — remove verified legacy .orbit/tasks symlinks without following them or touching canonical task bundles
  schema v1 (baseline) through schema v20 (invocations_ts_index)
error: execution failed: 3 migration(s) pending; run `orbit migrate --confirm` to apply
```

Bare `orbit migrate` and the compatibility-explicit `--dry-run` form inspect without opening
the runtime. Applying pending migrations always requires `--confirm`; the command never prompts
or reads stdin.

`--backfill-diff-stats` applies pending migrations like `--confirm`, then records the
lines added and deleted for done tasks that landed before Orbit recorded them, newest
first, until it has recorded `--limit` tasks (default 500, at most 5000). It diffs each
landed commit against its first parent in the local checkout and never fetches: a task
whose landed commit is not available locally is counted as unresolvable and skipped, and
one with no recorded landing is counted separately. A rerun records only what is still
missing, and the report says how many tasks remain past the limit. The rows feed
Analytics › Metrics › Lines changed.

`--backfill-task-crews` applies pending migrations like `--confirm`, then sets each task's
crew from its latest delivery: the newer of its latest local delivery run and its latest
claimed-leaf settlement (a tie uses the run). A run's crew comes from its `crew_selection`,
or, for claimed-leaf work, the selection frozen in pipeline state; a settlement uses its
recorded crew. Terminal tasks are included. Each change records
`crew_source: backfill:admission` and a `crew_assigned` history entry; the report names the
workspace, how many tasks had a selection and which changed. Run it on the owner, once,
after upgrading to a build that writes admission crews back. A rerun changes nothing.

`--backfill-dispatch-effort` applies pending migrations like `--confirm`, then gives each agent
invocation of the workspace that has no dispatch identity (those that completed before Orbit
recorded one at dispatch, 2026-10-31) the reasoning effort its launch rendered. It reads the
effort from the redacted argv of the run's `cli.invocation.started` audit event for the same
model, launched within a minute of the invocation's end minus its duration: `--effort X`,
`--reasoning-effort X` or `model_reasoning_effort="X"`, and the provider default when the argv
carries no effort flag. An invocation with no matching launch, or whose matching launches
disagree or carry an unreadable effort, leaves its stored identity unrecorded (stays `unknown`
in the store). On scorecards, effort is never taken from bare crew configuration, but an explicit
crew label (`<crew>@<effort>`) serves as a final read-time fallback when no recorded identity
exists. The crew recorded is the run's resolved crew for the run's executor invocation
and absent otherwise. Each backfilled identity carries a `backfill` provenance (source event
type, matched event ids, time recorded) in its stored record. Existing identities are never
changed, so a rerun changes nothing. Run it on any host, owner or follower, against its own
store; attempts a follower ran have no invocation on the owner.

A run whose invocation never completed has no invocation to carry an identity. The same command records one row per `cli.invocation.started` event of that run, stamped with the event's time, when the launch's causal links name its step (its parent `activity.started`, whose parent is the `step.started`; a run-level activity such as `final_recovery` by its own name) or, without them, exactly one `step.started`/`step.finished` interval contains the launch, and the event names a provider. Each launch is its own row. A dispatch-time row already covering that launch — the same run, step, provider and model, within a minute of the closest launch, including one whose effort cannot be read — is left as it is, so a record written at dispatch is not duplicated. An unreadable launch can own that row and is never given an inferred effort; a later readable launch of the same step is recorded from its own evidence. A rerun records nothing new. The report says how many launch records it wrote and how many launches it left unrecorded because neither causal links nor a single step interval proved them, because the launch named no provider, or because that launch's recorded effort and argv disagreed or its effort could not be read. `orbit migrate --backfill-dispatch-effort --json` prints the same counts. Run it on each host against that host's own store after upgrading.

`--backfill-claimed-effort` runs on a pull follower. It applies pending migrations like
`--confirm`, then reports to the owner the reasoning effort and implementing model of each
claimed leaf this host settled, so the owner's agent scorecards stop counting attempts settled
before followers reported them as `effort unknown` or `model unknown`. It reads each leaf's
effort, and the model of the same record, from this host's own store by the rule a settlement
reports: the leaf run's main implementing invocation, else its latest matching launch record. Run `--backfill-dispatch-effort` on the follower first when its
invocations predate dispatch identities. The owner records a report only for a claim this
machine ran, for the leaf run bound to it, including a claim that settled before the owner
kept settlement records, and never overwrites an effort or model it holds: the same value is
already held, and a different one is refused and counted as a conflict. Nothing
changes on the follower, and a rerun records nothing new. The report counts each claim by
outcome (`recorded`, `replayed`, `conflict`, `effort_unknown`, `no_leaf_run`,
`owner_unsupported`, `refused`, `owner_unreachable`); `--json` prints them under
`claimed_effort_backfill` with a row per claim, plus `models_recorded`, `models_replayed` and
`models_owner_unsupported`. An owner on a build without the report refuses it unread
(`owner_unsupported`): upgrade the owner and run it again. An owner that predates the model
report records the effort and ignores the model (`models_owner_unsupported`); upgrade it and run
again. Attempts stay `effort unknown` on the owner when this follower holds no matching
invocation or launch record of the leaf, no longer holds its run record, or the follower never
runs this backfill (unless an explicit `<crew>@<effort>` label supplies the effort on scorecards).

Before applying layout v3, pause admissions and stop every older Orbit process
that can write tasks. Install the new binary, apply or trigger the workspace
upgrade, and only then restart workers. Older binaries still contain the
retired projection writer and can recreate links while they remain running.

## Run an older binary against a newer workspace

A binary older than the workspace no longer fails every command on the version number
alone. Each migration declares what it means for a binary that does not have it, and
the binary that applies a migration records that classification beside the version it
stamps — `state/layout.compat` for the layout, the `migration.compat` row in
`schema_meta` for the database:

- **additive** — it only adds state an older binary can both read *and keep writing
  through its own code paths*: new tables no existing row depends on, nullable or
  defaulted columns, indexes an older writer cannot violate, files it never touches.
  Rows the older binary writes afterwards stay correct for the newer one.
- **read-compatible** — an older binary still reads the result correctly, but its
  writes would not be: a `NOT NULL` column without a default, a constraint or trigger
  its statements could trip, a projection or journal the newer binary keeps in step
  with rows an older writer would not update, or a backfill an older writer would write
  back in the old shape.
- **breaking** — it removes, renames, or reinterprets state older binaries use.

An older binary reads the record and takes one of three paths. The same
classification decides upgrade admission: only additive migrations let older processes
keep writing beside a newer one (see
[Upgrade admission](#upgrade-admission-compatibility-generations)). The contract is
described in [docs/design/state-compatibility](../design/state-compatibility/2_design.md).

### Additive-newer: reads and writes

When every migration above the binary's supported version is additive, the workspace
opens normally and the older binary keeps reading and writing it. It never migrates or
restamps the newer state. `orbit migrate` reports the case as a successful inspection:

```text
forward-compatible: store schema version 33 is newer than this binary's supported
version 32, but only by migrations older writers keep; opened for reads and writes

This workspace is newer than this binary, by migrations older writers keep writing
through: commands read and write it as usual.
```

`--json` reports it under `forward_compatible` with `"writable": true`.

### v0.54.0 to v0.55.0 host store

The v0.54.0 host store supports schema 95. Opening it with v0.55.0 applies
schemas 96, 97 and 98, reaching schema 98. All three migrations are declared
additive: they add a derived cache table and nullable plugin digest and audit
provenance columns. The v0.55.0 compatibility record declares these changes
safe for older readers and writers; v0.54.0 evaluates that record when opening
the newer store and can read and write it without migrating it back. The frozen
v0.55.0 release note's “96 to 98” and “one-way for older builds” wording is
incorrect for this host-store schema upgrade.

This declaration covers the store schema only, not every shared release
surface. In v0.55.0, older binaries also reject new task history fields, task
envelopes carrying `context_creation_sealed_at`, source repair bindings carrying
`retained_patch`, host files with offline marks, and plugin manifests with pages.
Clear offline marks before a downgrade and keep hosts aligned before using the
other new records or plugin pages. See the v0.55.0 release notes for the full
set of independent compatibility limits.

### Read-compatible-newer: unaudited CLI reads

When nothing breaking sits above the binary's supported version but at least one
read-compatible migration does, the workspace opens **read-only**. `orbit task list`,
`orbit task show`, `orbit run history`, and `orbit search` work; every write is refused
with its own diagnostic, and the older binary never migrates, restamps, or otherwise
rewrites the newer state:

```text
error: schema migration failed: cannot open a write transaction: this orbit binary
supports store schema version 20 and the store records version 21, so it was opened
read-only; reads are served normally — upgrade orbit to write to this store
```

`orbit migrate` (and `--dry-run`) report this as a successful inspection and name it:

```text
forward-compatible: store schema version 21 is newer than this binary's supported
version 20, but only by read-compatible migrations; opened read-only

This workspace is newer than this binary, by read-compatible migrations: read-only
commands work and writes are refused. Upgrade orbit to write to it.
```

MCP `tools/call` is **not** an unaudited read: even `orbit.workspace.list` must write
its durable audit event. An old process with a read-only newer store is therefore not a
usable MCP authority, even when `orbit task show` works at the CLI. Audit events are
writes, so a read-only command records no audit row and prints a `failed to write audit
event` warning. This differs from a compatible foreign executable generation
whose store schema exactly matches the reader: native CLI and tool-dispatch
audit events can append to that existing database through a separate,
migration-free connection while operational state handles remain read-only.

The workspace layout has no single write choke point, so it cannot be held read-only:
a read-compatible layout migration the binary lacks refuses the workspace like a breaking
one. Records written by a binary from before writers were classified carry no
read-compatible list; an older binary then opens a newer store read-only and a newer
layout for writes, exactly as it did before.

### Feature schemas

Automation, review and local pull once kept their own ledgers in the
`feature_schema_meta` table, applied the first time each feature store opened. Store
migration v49 (`absorb_feature_ledgers`) runs each of them to its final version
(automation v5, review v4, local pull v1) when the store opens, and they are frozen
there: a later change to one of those tables is an ordinary store migration. v49 is
additive, so a binary from before it keeps opening the store for reads and writes.

The feature rows stay, and so does the `feature.compat.<feature>` row of `schema_meta`
that records each feature migration's class (additive, data-only or breaking), because
binaries from before v49 still run their own feature open. That open applies nothing
to a feature already at the version the binary supports. A binary older than a feature
schema keeps opening it when every newer migration is additive or data-only; otherwise
it refuses, naming the first breaking migration it lacks:

```text
error: feature schema 'automation' version 6 is newer than the newest version this binary
supports (5), and migration v6 (…) is a breaking change this binary does not have;
upgrade orbit to open this feature schema
```

A feature schema advanced by a binary from before these records refuses older binaries
as before.

### Breaking-newer, or unclassified: still refused

A breaking migration the binary lacks refuses the open, now naming that migration:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 4, newer
than the newest version this orbit binary ('~/.orbit/bin/orbit') supports (3); migration v4
(relocate-run-state) is a breaking change this binary does not have; layout version 4 was
written by '<checkout>/target/debug/orbit'; upgrade orbit to open this workspace
```

The `was written by` clause appears when the binary that advanced the layout recorded
itself in `.orbit/state/layout.writer`. When it names a build other than an installed
release, such as a candidate build in a run worktree, the refused binary was not missed by
a deploy: that build advanced the shared workspace ahead of it.

State written **before** this contract shipped carries no compatibility record, and so
does state whose record is stale (a crash between stamping the version and writing the
record) or unreadable. All three refuse with the reason named, exactly as every newer
version did previously:

```text
error: schema migration failed: workspace '….orbit' has .orbit layout version 99, newer
than the newest version this orbit binary supports (3); it records no forward-compatibility
metadata, so this binary cannot tell whether the newer migrations are additive; upgrade
orbit to open this workspace
```

In every refusing case the remedy is the same as before: upgrade the binary that is
reporting it — through its own install channel — and re-run. Never hand-edit
`layout.version`, `layout.compat` or `layout.writer`, and never delete the record to force an open: that
converts a refusal into a binary operating on state it cannot interpret.

## Lexical search migration

Search now uses SQLite FTS5 BM25 only. `orbit semantic` (install, uninstall,
stats, index), `orbit search --hybrid`, `orbit search similar`, and the
`orbit.semantic.*` tools are removed. `orbit.search` rejects `semantic` and
`hybrid` inputs. Use distinctive query terms and `orbit search reindex` to
rebuild task chunks after imports or restores.

The search database retains its `state/semantic.db` filename so existing
backup and sandbox paths still work. On the first writable open, Orbit preserves
`chunks` and `corpus_fts`, migrates older inline FTS tables, drops the obsolete
`embeddings` table and its indexes plus `id_allocations`, and runs `VACUUM` to
reclaim disk space. Read-only opens do not migrate. Task create/update/delete
maintain chunks synchronously; `orbit doctor` reports `search-index` counts.

Stop older Orbit writers and upgrade/restart MCP, dashboard, and pipeline
processes together. The index migration is forward-only; older binaries must
not write the migrated database. Align PATH and explicit `ORBIT_BIN` settings
with the installed release before restarting those processes.

The `orbit-search-companion` binary and downloaded models are no longer used
or shipped. After stopping old processes, inspect `~/.orbit/embed/`, then
manually remove that dedicated directory (including `bin/`, `models/`, and the
active-model file) to reclaim the former model downloads. This does not affect
task records or the lexical index. No automatic deletion of that global
directory is performed.

Legacy `[semantic]` configuration and `search.model` are ordinary unknown
settings. Loading ignores them with the generic unknown-key warning; delete
them from config.toml. `orbit doctor` names the file, and `orbit doctor
--fix-retired-config-keys` backs it up and removes the unknown table with the
other unknown paths. `orbit config get` and `set` report an unknown key. The
runtime no longer honors `ORBIT_SEARCH_COMPANION*` environment overrides.

## Job run state migration (schema v38)

Store schema v38 (`job_run_states`) moves every run's pipeline state out of
`job_runs` into a 1:1 side table and drops the old column, so run listings no
longer read each checkpoint's overflow pages. It is breaking: older binaries
read the dropped column, so a newer writer waits for them to quiesce (see
[the quiesce wait](#a-migration-older-processes-cannot-keep-the-quiesce-wait)).

- **Duration.** About 18 s per GB of pipeline state on SSD storage, roughly
  40 s for a 2.3 GB `job_runs`, longer when its pages are cold. The open that
  applies it holds the store write lock throughout; another process opening the
  store meanwhile gives up after the 5 s busy timeout with a SQLite contention
  error and succeeds once the migration commits.
- **Disk.** The move runs in one transaction, so the WAL grows by about the
  size of the moved state before it is checkpointed. Keep at least that much
  free space beside `orbit.db`. The database file itself barely grows.
- **Interruption.** An interrupted migration rolls back to v37 with every state
  still in `job_runs`; the next store open starts it again.
- **Freelist.** The `orbit.store.sqlite` log line `moved job run pipeline state
  into job_run_states` reports `moved_runs`, `elapsed_ms` and `freelist_bytes`.
  The freelist left behind is small (about one 64-run batch); reclaiming it
  takes `VACUUM`, which needs exclusive access and is never run automatically.

## Job run recency indexes (schema v39)

Store schema v39 adds two expression indexes on `job_runs`, keyed by workspace
(and state) and the run's recency, `COALESCE(finished_at, started_at,
created_at)`. Recency-ordered run pages, such as the dashboard's all-workspace
Recent Runs, then read only their page instead of sorting every run in the
workspace. The migration is additive: older binaries keep reading and writing,
so it waits for nothing. Building the indexes reads `job_runs` once while the
opening process holds the store write lock, which takes well under a second for
tens of thousands of runs.

## Provider limit observations (schema v40)

Store schema v40 adds the `provider_limit_observations` table, where a run
records the usage limit its provider reported: one row per provider, model and
window (see [what a usage-limit failure records](../config/07-crew-recovery.md#what-a-usage-limit-failure-records-on-this-host)). The
migration is additive: it creates an empty table and rewrites nothing, so
older binaries keep reading and writing and it waits for nothing.

## Provider usage-window readings (schema v41)

Store schema v41 adds `used_percent`, `window_minutes` and `gating` (default 1)
to `provider_limit_observations`. After every Codex or Claude run, the run
records the provider's own usage-window readings there, with source `event`.
The migration is additive: it adds nullable or defaulted columns and rewrites
nothing, so older binaries keep writing and it waits for nothing. An older
binary that updates an existing row leaves these columns from the earlier
reading, so trust them only on a row whose `source` is `event`. An older binary
cannot read a row whose `source` is `event`.

## Invocation provider (schema v42)

Store schema v42 adds a nullable `provider` column to `invocations`, recording the provider
alongside the agent identity. The migration is additive, so older binaries keep inserting and
it waits for nothing.

## V2 audit event window index (schema v43)

Store schema v43 adds an index over v2 audit event type and timestamp for windowed reads such as
the policy-denial summary. It is index-only, so older binaries keep reading and writing and it
waits for nothing.

## Crew memory and audit session model (schemas v87-v88)

Store schemas v87 (`crew_memory`) and v88 (`audit_session_model`) raise the store schema from 86
to 88 in the v0.48.0 release. Both migrations are classified Additive in the migration registry
(`crates/orbit-store/src/driver/sqlite/host/schema/mod.rs`): v87 adds new crew-memory
tables no existing row depends on, and v88 adds a nullable MCP session-model column that leaves
existing rows NULL and is not part of `role`. An older binary that supports schema 86 therefore
opens schema-88 state for reads *and* writes through the forward-compatibility record
(`migration.compat`): when every migration above its supported version is Additive,
`evaluate_newer_database` (`crates/orbit-common/src/storage/sqlite/ledger/compatibility.rs`)
returns a writable forward-compatible open, and the older binary applies no migration to the newer
state (see [Additive-newer: reads and writes](#additive-newer-reads-and-writes)). Upgrading the
store to 88 alone does not force older binaries to refuse it.

The separate, real incompatibility in the same release is the optional `memory` capture on
`CapturedExperiment` (`crates/orbit-types/src/workflow/experiments.rs`). The struct uses
`deny_unknown_fields`, and `memory` is `Option<...>` omitted from the wire when `None`
(`skip_serializing_if`); an older consumer therefore keeps accepting tasks and receipts without
the field but rejects one carrying a populated memory block. The field need not exist in every
task or receipt, so memory-free traffic stays compatible across versions.

Crew memory retirement first preserved the three v87 tables and their append-only triggers; store
schema v105 (`remove_crew_memory`) then drops `crew_memory_revisions`, `crew_memory_proposals` and
`crew_memory_events` with their indexes and triggers. The triggers guard `UPDATE` and `DELETE` only, so
`DROP TABLE` is not blocked. The step is breaking: an older binary that still reads those tables fails on
a v105 store. Rows are not copied by the migration; archive them first (the operator exported each
host's rows to JSONL under `~/.orbit/archive/2026-12-06-cleanup/`). A backup taken before v105 still holds
the rows. The optional memory member of old receipts and experiment arms stays readable as opaque historical
data. New arms cannot select it. Readout schema 2 omits the memory-specific strata and dreaming costs.
Conclusion events keep their recorded readout. The frozen v0.48.0 changelog entry overstates the database
refusal; per the RELEASING.md fix-forward policy it is left untouched, and this runbook is the
maintained correction.

## Task reservation active-row indexes (schema v89)

Store schema v89 adds two partial indexes on `task_reservations`:
`(workspace_id, expires_at) WHERE released_at IS NULL` and
`(workspace_orbit_dir, expires_at) WHERE released_at IS NULL`. Active lock,
lease and claim reads use them. The migration is index-only, so older binaries
keep reading and writing and it waits for nothing.

## Execution-claim indexes (schema v90)

Store schema v90 adds partial expression indexes on coordination rows: one by
claim task, one over claims whose phase still protects a footprint (`claimed`,
`running`, `handed_off`, `repair_pending`), and three on lifecycle rows (claim
task, admission run, and bound leaf run). Task writes and footprint checks use
them. The migration is index-only, so older binaries keep reading and writing
and it waits for nothing.

## Context creation grants across upgrades and rollback

A task may authorize creation of specific missing context files. A revision-bound
bundle written before the envelope seal was introduced remains readable by a newer
writer; a maintained update carries its grant forward and seals the new revision.

Stop older writers and upgrade all Orbit processes together. The older task envelope
codec rejects the new `context_creation_sealed_at` field as unknown, so an older
binary cannot read or rewrite a sealed bundle through that codec. Rolling back the
binary alone can therefore make affected tasks unreadable. Restore a consistent backup
from before the upgrade if rollback is required; do not remove the seal to force an
older binary to open a task. If a seal is lost independently after a maintained write,
the carried history grant no longer matches the envelope revision and resolves as
void. A newer writer will not reuse it. After restoring the newer binary, inspect the
task's context and explicitly reauthorize any missing selectors that still need to be
created using `orbit task update` with `--allow-missing-context` and `--context`
for the complete intended selector list. The list replaces the previous scope, so
include selectors that should remain. Do not edit the bundle or history to restore
authorization; review the scope before granting it again.

## Verify the upgrade

`orbit update` performs steps 1–3 below for the workspace it runs in. Do the same by hand when
a package manager owns the binary, and run steps 2–5 in every other registered workspace:

1. Replace or upgrade the binary. Running `orbit init` (the install step) also creates, in every
   registered workspace on the host, each shipped routine and auto-task that is absent there, and
   prints what it created per workspace. It is create-only: existing definitions are not
   refreshed, retired, or rewritten, so step 3 still converges those. `orbit update` converges only
   the workspace it runs in and does not run this pass for the others.
2. Run `orbit migrate` (or `orbit migrate --dry-run`) to review pending layout/store changes,
   then `orbit migrate --confirm` to apply them.
3. Run `orbit workspace sync` to apply the provenance-safe managed-artifact actions. Operator
   edits, user-authored name collisions, and existing routine `name`/`hosts` bindings are
   preserved and reported with their paths. A routine that differs from a template a prior
   release shipped only in the settings Orbit's own surfaces change — `enabled`, the retired
   `hosts:` key — is not an operator edit: it retires or refreshes (keeping its `enabled`
   setting) so the upgrade converges without moving files by hand. `orbit workspace sync
   --check` reviews the same actions read-only and exits nonzero when managed artifacts need
   convergence. Diagnostics that belong to no single action — a provenance manifest Orbit could
   not write because the catalog is read-only or permission-denied, or untracked legacy YAML left
   in place — are listed as warnings (the `warnings` array in `--json`), and the run reports
   that artifacts are not fully converged. A `migrated` action under a skipped manifest write
   says its provenance was not recorded; make the catalog writable and rerun the sync.
4. Run `orbit doctor` and require all relevant checks to pass.
5. Restart any independently managed dashboard process after swapping the binary.

These commands are intentionally independent. `workspace sync` converges local definitions
embedded in the installed binary; it does not install a newer binary, pull a repository, sync
another host, or run general layout/store migrations. `workspace init` remains the one-time
registration/bootstrap operation, while `doctor` diagnoses health and performs only its named,
narrow repairs.

Agent subprocesses inherit an `ORBIT_BIN` pinned to the Orbit executable that dispatched
them, and that executable's directory is placed first on their `PATH`. An operator-set
`ORBIT_BIN` takes precedence. After replacing `~/.orbit/bin/orbit`, restart long-lived Orbit
services and pipeline workers so newly dispatched agents inherit the replacement build. Verify
both the explicit path and the ordinary command resolve the same tool-capable binary:

```sh
~/.orbit/bin/orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
command -v orbit
orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
```

If `~/.orbit/config.toml` uses settings newer than an installed binary supports, upgrade and
restart that binary. Never edit `schema_version` downward to bypass the guard.

See [Check Orbit health](./RB-10-health-checks.md) for `orbit doctor` and dashboard-readiness
semantics. If verification fails, stop writers and restore the backups before further recovery.
